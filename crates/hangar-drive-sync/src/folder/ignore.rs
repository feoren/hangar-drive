//! The folder's side of its ignore file ([`crate::ignore_file`]) and of the generated
//! directories it excludes without a question: reading the file into the rules in effect,
//! making it once per folder, and settling the open findings before a plan.
//!
//! **When the rules change** (an edit here, a new version from another device, the file made or
//! deleted), the folder follows at once and scans in full:
//!
//! - what is ignored now leaves the local tree and its file IDs, as an excluded directory does;
//!   the base's version of it is carried over from then on, so nothing of it is deleted
//!   anywhere;
//! - what is no longer ignored leaves the base, each topmost entry with everything below it, so
//!   the next merge meets it and the disk's entries as new on both sides, the way a join does
//!   ("sync again" of an excluded directory): equal files are taken once, a file that differs is
//!   kept as a conflict copy, and nothing is deleted for it. Kept in the base, the base's items
//!   would read as deleted here (the disk's entries come back under new IDs), and an entry still
//!   ignored below them would lose its directory.
//!
//! **A change is never silent** (security review M1): the file comes from every device of the
//! account, so one hostile device could write `*` and stop every upload while it deletes on the
//! server. A change that takes files off the sync, or brings ignored ones back, is named in the
//! window until the person has seen it ([`IgnoreNotice`]), with the device that wrote it when
//! the timeline names exactly one; a change of another device is named also when it changes
//! nothing for the files there now (review R1: `/*` with a `!` line for every name at the root
//! stops every new file there). Files are counted in the base and in the local tree, so what
//! is not uploaded yet counts too. A change that came down from the server and would take many
//! files off the sync ([`hold_deletes`], summed over the changes of other devices within
//! [`LONG_DELETE_WINDOW_MS`] since the last native yes to a held one, reviews R2, R5), or a
//! pattern that matches practically everything ([`matches_everything`]), is not put in effect:
//! the old rules hold until the person decides ([`HeldIgnore`]). A change written on this disk
//! is the person's own (an editor, "Edit ignore list", a checkout) and holds at once; only the
//! apply of a version that came down marks the file as another device's
//! ([`IgnoreChange::from_server`]), and only as long as the disk holds the text that came down
//! or the one that waits (reviews R3, R4): a file saved unchanged, written again by another
//! program, or given a new time by another device stays that device's change.
//!
//! **The global list** ([`crate::global_ignore`]) is the first layer of the same rules. A change
//! of it is put in effect at the start of the next round ([`FolderSync::take_global_ignore`]) the
//! way a change of this disk's own file is, but at once and without a notice: it is a file of
//! this device alone, so no other device can have written it. The text in effect is stored with
//! the folder ([`super::FolderMeta::global_ignore_rules`]), so a change made while the app was
//! off is found and applied at the first round.
//!
//! **At most one change a minute** is put in effect ([`IGNORE_REAPPLY_MS`], security review N1):
//! each one scans in full and may join entries back with conflict copies, so a file that is
//! switched back and forth waits and the latest text holds once the minute is over.

use std::collections::BTreeSet;
use std::sync::Arc;

use hangar_drive_protocol::ids::{DeviceId, ItemId};
use serde::{Deserialize, Serialize};

use super::FolderSync;
use super::LONG_DELETE_WINDOW_MS;
use crate::exclusions::Excluded;
use crate::global_ignore::{GlobalIgnore, GlobalText};
use crate::ignore_file::{
    is_ignore_file_name, next_text, read_decides, tree_holds, DiskRead, IgnoreRules, IGNORE_FILE,
    MAX_BYTES,
};
use crate::ignored::ignored_items;
use crate::planner::{hold_deletes, Plan};
use crate::ports::{EntryType, Expect, FileSystem, FsError, Stat};
use crate::tree::{Tree, ROOT};

/// The shortest time between two changes of the rules put in effect (module docs).
pub const IGNORE_REAPPLY_MS: i64 = 60_000;

/// What the folder knows of the changes of its ignore file that the window shows or asks
/// about (module docs); stored with the folder.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct IgnoreChange {
    /// The text on this disk came down from the server, written by the apply of a plan: the
    /// next change read is another device's. Cleared once that change is in effect or settled.
    #[serde(default)]
    pub from_server: bool,
    /// The devices that wrote the commits the version came with (not this one).
    #[serde(default)]
    pub writers: BTreeSet<DeviceId>,
    /// A change in effect the person has not seen yet.
    #[serde(default)]
    pub notice: Option<IgnoreNotice>,
    /// A change of another device held back for the person's decision.
    #[serde(default)]
    pub held: Option<HeldIgnore>,
    /// Counts the held changes, binding an answer to the one the person saw.
    #[serde(default)]
    pub revision: u64,
    /// The text of the version that came down, taken at the first read after its apply: only a
    /// text that differs from it (and from the one held) is the person's own (review R4).
    #[serde(default)]
    pub downloaded: Option<DownloadedText>,
    /// The changes of other devices put in effect within the window, for its sum (review R2);
    /// only the end of the window or the native yes to a held change clears them (review R5).
    #[serde(default)]
    pub recent: Vec<IgnoreStep>,
}

/// The text of the ignore file a download wrote; `None`: no rules.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DownloadedText {
    pub text: Option<String>,
}

/// A change of another device put in effect: when, how many files it took off the sync, and how
/// many the folder synced before it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct IgnoreStep {
    pub at_ms: i64,
    pub files: u64,
    pub total: u64,
}

/// A change of the rules in effect, named in the window until the person has seen it; the
/// counts add up over the changes since.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct IgnoreNotice {
    /// Files of the base no longer synced.
    pub ignored: u64,
    /// Files ignored before that sync again, joined with what the disk holds (a file that
    /// differs is kept as a conflict copy).
    pub freed: u64,
    /// Another device changed the rules. With no files counted, the change only decides about
    /// files that come later.
    #[serde(default)]
    pub foreign: bool,
    /// Every part of the notice comes from the global list, not from a folder's own file: the
    /// window names the list in the settings and opens that one.
    #[serde(default)]
    pub global: bool,
    /// The device that wrote it, when exactly one did and it was not this one.
    pub device: Option<DeviceId>,
}

/// A change of another device that waits for the person: the old rules hold until then.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HeldIgnore {
    /// The text that would hold; `None`: no rules.
    pub text: Option<String>,
    /// Files of the base it would take off the sync.
    pub files: u64,
    /// One of its patterns matches practically everything.
    pub everything: bool,
    /// The device that wrote it, when exactly one did.
    pub device: Option<DeviceId>,
}

/// Whether `rules` match practically everything: a name nobody gives a file of their own, as a
/// file with an extension or as a directory, at the root (`*`, `*.*`, `*/`, `**`).
pub fn matches_everything(rules: &IgnoreRules) -> bool {
    const PROBE: &str = "zq-probe-7f3a";
    rules.covers(&[format!("{PROBE}.k9q")], false) || rules.covers(&[PROBE.to_owned()], true)
}

/// The ignore file's rules as this run of the folder holds them; not stored (the text in
/// effect is, [`super::FolderMeta::ignore_rules`]).
#[derive(Debug, Default)]
pub(super) struct IgnoreState {
    /// The compiled rules of the text in effect; `None` without rules.
    rules: Option<Arc<IgnoreRules>>,
    /// Size, modification time and file ID of the file when its text was last taken in: a file
    /// that shows the same is not read again in the next round.
    seen: Option<Stamp>,
    /// When the rules last changed in this run ([`IGNORE_REAPPLY_MS`]).
    applied_at: Option<i64>,
    /// A change waits for the minute to pass until then; the folder wants a round at that time.
    due: Option<i64>,
    /// Counts the changes of the rules in this run. Work begun on a thread from copies of the
    /// rules (a plan, a scan's identification) is taken only under the rules it began with:
    /// it is part of the keys of kept work, since a rule that matches only what the server
    /// holds changes none of the trees those keys compare.
    epoch: u64,
}

/// Size, modification time and file ID of the ignore file.
type Stamp = (u64, i64, Option<u128>);

impl IgnoreState {
    /// The state for the texts stored with the folder: its own ignore file and the global list.
    pub(super) fn of(folder: Option<&str>, global: Option<&str>) -> Self {
        Self {
            rules: layered(folder, global),
            ..Self::default()
        }
    }

    /// When a change that waits for the minute to pass is due ([`IGNORE_REAPPLY_MS`]).
    pub(super) fn due(&self) -> Option<i64> {
        self.due
    }

    /// The compiled rules in effect.
    pub(super) fn rules(&self) -> Option<Arc<IgnoreRules>> {
        self.rules.clone()
    }

    /// How often the rules changed in this run, for the keys of kept work.
    pub(super) fn epoch(&self) -> u64 {
        self.epoch
    }
}

/// The compiled rules of the global list and the folder's own file (the second after the
/// first); `None` when neither holds a text.
fn layered(folder: Option<&str>, global: Option<&str>) -> Option<Arc<IgnoreRules>> {
    if folder.is_none() && global.is_none() {
        return None;
    }
    IgnoreRules::parse_layers(global, folder).map(Arc::new)
}

/// The ignore file at the root of `fs`, read within [`MAX_BYTES`], with its stat.
fn read(fs: &dyn FileSystem) -> (DiskRead, Option<Stat>) {
    let path = [IGNORE_FILE.to_owned()];
    let stat = match fs.stat(&path) {
        Ok(Some(stat)) if stat.kind == EntryType::File => stat,
        Ok(_) => return (DiskRead::Missing, None),
        Err(_) => return (DiskRead::Failed, None),
    };
    let mut bytes = vec![0u8; MAX_BYTES.min(usize::try_from(stat.size).unwrap_or(MAX_BYTES)) + 1];
    let mut filled = 0;
    while filled < bytes.len() {
        match fs.read_at(&path, filled as u64, &mut bytes[filled..]) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(_) => return (DiskRead::Failed, None),
        }
    }
    bytes.truncate(filled);
    (DiskRead::Found(bytes), Some(stat))
}

/// The ignore file at the root of `tree` as a file version, any part of it (a new time alone
/// counts, review R4), if any.
fn ignore_version(tree: &Tree) -> Option<Option<crate::tree::FileVersion>> {
    tree.children(&ROOT)
        .filter_map(|c| tree.get(c))
        .find(|n| is_ignore_file_name(&n.name))
        .map(|n| n.kind.file().copied())
}

impl FolderSync {
    /// Takes the rules of the ignore file on this disk (module docs of
    /// [`crate::ignore_file`] and of this module): a change of this disk holds at once and asks
    /// for a full scan, one that came down from the server may wait for the person, and every
    /// change waits for the minute since the last one to pass.
    pub(super) fn refresh_ignore_rules(
        &mut self,
        fs: &dyn FileSystem,
        now_ms: i64,
        global: &GlobalIgnore,
    ) {
        self.take_global_ignore(global);
        let stamp = fs
            .stat(&[IGNORE_FILE.to_owned()])
            .ok()
            .flatten()
            .filter(|s| s.kind == EntryType::File)
            .map(|s| (s.size, s.mtime_ms, s.file_id));
        if stamp.is_some() && stamp == self.ignore.seen {
            return;
        }
        let (disk, stat) = read(fs);
        let stamp = stat.map(|s| (s.size, s.mtime_ms, s.file_id));
        let synced_holds = tree_holds(&self.synced);
        if !read_decides(&disk, synced_holds) {
            // No answer this time (a locked file, one an editor deletes and writes again, a
            // text that does not compile): read again next round, and settle nothing on it
            // (review R6), or a held change would come back as the person's own.
            return;
        }
        let next = next_text(disk, synced_holds, self.meta.ignore_rules.as_deref());
        self.own_write_over_download(&next);
        if next == self.meta.ignore_rules {
            // Back to the rules in effect (a held change written over, a download of the same
            // text): nothing waits any more.
            self.ignore.seen = stamp;
            self.ignore.due = None;
            self.settle_ignore_change();
            return;
        }
        let change = &self.meta.ignore_change;
        if change.held.as_ref().is_some_and(|h| h.text == next) {
            self.ignore.seen = stamp;
            return;
        }
        // Held before the minute is waited for (review R3): a large change of another device
        // waits for the person, not for the clock.
        if change.from_server {
            // Whether the text by itself matches everything is a question about the text; the
            // rules it would make with the global list are what the counts below compare.
            let everything = next
                .as_deref()
                .and_then(IgnoreRules::parse)
                .is_some_and(|rules| matches_everything(&rules));
            let rules = layered(next.as_deref(), self.meta.global_ignore_rules.as_deref());
            let before = self.excluded();
            let after = self.meta.exclusions.rule().with_file(rules);
            let (files, _) = change_counts(&self.synced, &self.local, &before, &after);
            let total = counted_files(&self.synced, &self.local, &before);
            let (sum, least) = self.recent_foreign(now_ms, files, total);
            if everything || (files > 0 && hold_deletes(sum, least)) {
                let device = self.single_writer();
                let change = &mut self.meta.ignore_change;
                change.revision = change.revision.saturating_add(1);
                change.held = Some(HeldIgnore {
                    text: next,
                    files,
                    everything,
                    device,
                });
                self.ignore.seen = stamp;
                self.ignore.due = None;
                return;
            }
            // A newer version of another device that does not wait replaces the one that did:
            // an answer to the older one changes nothing any more.
            let change = &mut self.meta.ignore_change;
            if change.held.take().is_some() {
                change.revision = change.revision.saturating_add(1);
            }
        }
        if self.ignore.due.is_some_and(|at| now_ms < at) {
            return;
        }
        self.ignore.due = None;
        if let Some(at) = self.ignore.applied_at {
            if now_ms >= at && now_ms - at < IGNORE_REAPPLY_MS {
                self.ignore.due = Some(at + IGNORE_REAPPLY_MS);
                return;
            }
        }
        self.ignore.seen = stamp;
        self.apply_ignore_text(next, now_ms);
    }

    /// A text written here over the version that came down is the person's own (reviews R3,
    /// R4): it is no other device's change any more, and one that waited is replaced by it. The
    /// text that came down, or the one that waits, stays the other device's however the file was
    /// written again (saved unchanged, a new time, another program).
    fn own_write_over_download(&mut self, next: &Option<String>) {
        let change = &mut self.meta.ignore_change;
        if !change.from_server {
            return;
        }
        let Some(downloaded) = &change.downloaded else {
            change.downloaded = Some(DownloadedText { text: next.clone() });
            return;
        };
        if downloaded.text == *next || change.held.as_ref().is_some_and(|h| h.text == *next) {
            return;
        }
        change.from_server = false;
        change.writers.clear();
        change.downloaded = None;
        if change.held.take().is_some() {
            change.revision = change.revision.saturating_add(1);
        }
    }

    /// The files the changes of other devices took off the sync within the window,
    /// with `files` of the next one, and the fewest files the folder synced over it, with
    /// `total` of now (review R2, as the delete question counts).
    fn recent_foreign(&mut self, now_ms: i64, files: u64, total: u64) -> (u64, u64) {
        let recent = &mut self.meta.ignore_change.recent;
        recent.retain(|s| (now_ms - s.at_ms).abs() < LONG_DELETE_WINDOW_MS);
        recent.iter().fold((files, total), |(sum, least), s| {
            (sum.saturating_add(s.files), least.min(s.total))
        })
    }

    /// Marks the next text of the ignore file as another device's when `p` writes a version of
    /// it that came down from the server (module docs), with the devices that wrote the commits
    /// since the last apply. Runs before the apply; stored with the folder, so a restart between
    /// the apply and the next read keeps the mark.
    pub(super) fn note_ignore_download(&mut self, p: &Plan, own: DeviceId) {
        if ignore_version(&p.merged) == ignore_version(&p.disk) {
            return;
        }
        let writers: Vec<DeviceId> = self
            .meta
            .timeline
            .get(self.applied_timeline..)
            .unwrap_or_default()
            .iter()
            .filter(|t| !t.side && t.device != own)
            .map(|t| t.device)
            .collect();
        let change = &mut self.meta.ignore_change;
        change.from_server = true;
        change.downloaded = None;
        change.writers.extend(writers);
    }

    /// The one device the pending version came from, if exactly one wrote it.
    fn single_writer(&self) -> Option<DeviceId> {
        match self.meta.ignore_change.writers.iter().collect::<Vec<_>>()[..] {
            [one] => Some(*one),
            _ => None,
        }
    }

    /// Nothing waits any more: the version read is in effect or the rules in effect came back.
    fn settle_ignore_change(&mut self) {
        let change = &mut self.meta.ignore_change;
        change.held = None;
        change.from_server = false;
        change.downloaded = None;
        change.writers.clear();
    }

    /// Puts `text` in effect and names the change in the window when it takes files off the
    /// sync or brings some back, and every change of another device (review R1).
    fn apply_ignore_text(&mut self, text: Option<String>, now_ms: i64) {
        let foreign = self.meta.ignore_change.from_server;
        let device = if foreign { self.single_writer() } else { None };
        let total = counted_files(&self.synced, &self.local, &self.excluded());
        let (ignored, freed) = self.set_ignore_text(text);
        self.ignore.applied_at = Some(now_ms);
        self.settle_ignore_change();
        if foreign {
            self.meta.ignore_change.recent.push(IgnoreStep {
                at_ms: now_ms,
                files: ignored,
                total,
            });
        }
        if ignored == 0 && freed == 0 && !foreign {
            return;
        }
        self.add_ignore_notice(ignored, freed, foreign, device, false);
    }

    /// Adds a change to the notice the window shows until the person has seen it; the counts add
    /// up over the changes since.
    fn add_ignore_notice(
        &mut self,
        ignored: u64,
        freed: u64,
        foreign: bool,
        device: Option<DeviceId>,
        global: bool,
    ) {
        let existed = self.meta.ignore_change.notice.is_some();
        let notice = self
            .meta
            .ignore_change
            .notice
            .get_or_insert_with(|| IgnoreNotice {
                device,
                global,
                ..IgnoreNotice::default()
            });
        // Several changes add up in one notice; it names the global list only when every part is.
        if existed {
            notice.global &= global;
        }
        notice.ignored = notice.ignored.saturating_add(ignored);
        notice.freed = notice.freed.saturating_add(freed);
        notice.foreign |= foreign;
        if notice.device != device {
            notice.device = None;
        }
    }

    /// The change of the ignore file the window names, if the person has not seen it yet.
    pub fn ignore_notice(&self) -> Option<&IgnoreNotice> {
        self.meta.ignore_change.notice.as_ref()
    }

    /// The change of another device that waits for the person, if any, with its revision.
    pub fn ignore_held(&self) -> Option<(&HeldIgnore, u64)> {
        let change = &self.meta.ignore_change;
        change.held.as_ref().map(|h| (h, change.revision))
    }

    /// The person has seen the change of the ignore file.
    pub fn acknowledge_ignore_change(
        &mut self,
        store: &mut dyn crate::ports::Store,
    ) -> Result<(), crate::error::SyncError> {
        // The sum of the window stays (review R5): only its end, or the native yes to a held
        // change, starts it again.
        if self.meta.ignore_change.notice.take().is_some() {
            self.save(store)?;
        }
        Ok(())
    }

    /// The person's decision on a held change of another device, bound to the `revision` the
    /// window showed: `accept` puts it in effect here, once the disk still holds its text;
    /// otherwise the rules in effect are written back into the file, as this device's own
    /// change that goes to every device (no file without rules is written as an empty one).
    /// Returns whether the decision applied; a change that moved on since, also on this disk
    /// (review R3), leaves everything as it is.
    pub fn resolve_ignore_held(
        &mut self,
        fs: &dyn FileSystem,
        accept: bool,
        revision: u64,
        now_ms: i64,
        store: &mut dyn crate::ports::Store,
    ) -> Result<bool, crate::error::SyncError> {
        let change = &self.meta.ignore_change;
        let Some(held) = change.held.clone().filter(|_| change.revision == revision) else {
            return Ok(false);
        };
        if accept {
            let (disk, stat) = read(fs);
            let now = next_text(
                disk,
                tree_holds(&self.synced),
                self.meta.ignore_rules.as_deref(),
            );
            if now != held.text {
                return Ok(false);
            }
            self.ignore.seen = stat.map(|s| (s.size, s.mtime_ms, s.file_id));
            self.ignore.due = None;
            self.apply_ignore_text(held.text, now_ms);
            // The person said yes natively to what the sum counted (review R5).
            self.meta.ignore_change.recent.clear();
        } else {
            let path = [IGNORE_FILE.to_owned()];
            let content = self
                .meta
                .ignore_rules
                .clone()
                .unwrap_or_default()
                .into_bytes();
            let replace = match fs.stat(&path) {
                Ok(Some(stat)) if stat.kind == EntryType::File => Some(Expect {
                    size: stat.size,
                    mtime_ms: stat.mtime_ms,
                    file_id: stat.file_id,
                }),
                Ok(None) => None,
                Ok(Some(_)) => {
                    return Err(crate::error::SyncError::Invalid(
                        "the ignore file is no regular file",
                    ))
                }
                Err(e) => return Err(e.into()),
            };
            let written = fs.write_atomic(
                &path,
                &mut |w| {
                    w.write_all(&content)
                        .map_err(|e| FsError::Io(e.to_string()))
                },
                now_ms,
                false,
                replace,
            )?;
            self.ignore.seen = Some((written.size, written.mtime_ms, written.file_id));
            self.settle_ignore_change();
            self.note_changes([path.to_vec()]);
        }
        self.save(store)?;
        Ok(true)
    }

    /// Takes the global list in ([`crate::global_ignore`]) when its text is not the one in effect
    /// for this folder: the same change as one of the folder's own file, except that the file
    /// belongs to this device alone, so nothing waits for the minute or for the person, and no
    /// notice names it (the person changed it in the settings). Like every change of the rules it
    /// ends kept work (`IgnoreState::epoch`), drops what is ignored now from the local tree and
    /// what is no longer ignored from the base, and asks for a full scan.
    ///
    /// A list the file cannot tell now ([`GlobalText::Unknown`]) changes nothing: the text stored
    /// with the folder holds, also after a restart. The first time a folder takes the list in
    /// (the update that brought it) and it takes files that synced before off the sync, one calm
    /// notice names the number (`ignoreChanged`, no question); later changes of the person's own
    /// list are not named back to them.
    fn take_global_ignore(&mut self, global: &GlobalIgnore) {
        let GlobalText::Known(text) = global.text() else {
            return;
        };
        if text.as_deref() == self.meta.global_ignore_rules.as_deref() {
            return;
        }
        let first = self.meta.global_ignore_rules.is_none();
        let folder = self.meta.ignore_rules.clone();
        let (ignored, _) = self.set_rule_texts(folder, text.map(|t| t.to_string()));
        if first && ignored > 0 {
            self.add_ignore_notice(ignored, 0, false, None, true);
        }
    }

    /// Asks for a full scan, and so for a round, when the global list changed since this folder
    /// took it in ([`Self::take_global_ignore`]): a quiet folder skips its rounds otherwise.
    pub fn note_global_ignore(&mut self, global: &GlobalIgnore) {
        if let GlobalText::Known(text) = global.text() {
            if text.as_deref() != self.meta.global_ignore_rules.as_deref() {
                self.request_full_scan();
            }
        }
    }

    /// Puts `text` in effect (module docs): the local tree drops what is ignored now, the base
    /// what is no longer ignored, and the next scan reads everything. Returns the files of the
    /// base no longer synced and those that sync again ([`change_counts`]).
    fn set_ignore_text(&mut self, text: Option<String>) -> (u64, u64) {
        let global = self.meta.global_ignore_rules.clone();
        self.set_rule_texts(text, global)
    }

    /// [`Self::set_ignore_text`] for both layers: the text of the folder's own file and the one
    /// of the global list.
    fn set_rule_texts(&mut self, folder: Option<String>, global: Option<String>) -> (u64, u64) {
        let before = self.excluded();
        self.ignore.rules = layered(folder.as_deref(), global.as_deref());
        self.ignore.epoch = self.ignore.epoch.wrapping_add(1);
        self.meta.ignore_rules = folder;
        self.meta.global_ignore_rules = global;
        let after = self.excluded();
        let counts = change_counts(&self.synced, &self.local, &before, &after);
        let freed = freed_items(&self.synced, &before, &after);
        for id in &freed {
            self.synced.remove(id);
            self.meta.deleted_seen.remove(id);
        }
        for id in ignored_items(&self.local, &after) {
            self.local.remove(&id);
            if self.file_ids.remove(&id).is_some() {
                self.file_ids_dirty.insert(id, None);
            }
        }
        self.request_full_scan();
        counts
    }

    /// After the scan and after the ignore file is made: open findings the ignore file covers
    /// are no question any more, nor is an exclusion made without a question that the person has
    /// not seen yet (the first round of a new folder finds `node_modules` before its file is
    /// there); with `auto` every other open finding is excluded without one, marked for the
    /// window's quiet notice. Returns whether anything changed. A full list of exclusions leaves
    /// them open as questions.
    pub(super) fn settle_findings(&mut self, auto: bool, now_ms: i64) -> bool {
        let mut changed = false;
        if let Some(rules) = self.ignore.rules() {
            let covers = |place: &crate::exclusions::Place| {
                self.place_path(place)
                    .is_some_and(|path| rules.covers(&path, true))
            };
            let covered: Vec<_> = self
                .meta
                .exclusions
                .open
                .iter()
                .filter(|f| covers(&f.place))
                .map(|f| f.place.clone())
                .collect();
            let unseen: Vec<_> = self
                .meta
                .exclusions
                .excluded
                .iter()
                .filter(|e| e.notice && covers(&e.place))
                .map(|e| e.place.clone())
                .collect();
            for place in covered {
                self.meta.exclusions.forget_open(&place);
                changed = true;
            }
            if !unseen.is_empty() {
                self.meta
                    .exclusions
                    .excluded
                    .retain(|e| !unseen.contains(&e.place));
                changed = true;
            }
        }
        if auto && !self.meta.exclusions.open.is_empty() {
            if let Ok(n) = self.meta.exclusions.exclude_open(now_ms) {
                if n > 0 {
                    self.drop_excluded_from_local();
                    changed = true;
                }
            }
        }
        changed
    }

    /// Excludes every open finding now (the setting was turned on); `Ok(0)` when none was open.
    pub fn exclude_findings(
        &mut self,
        now_ms: i64,
        store: &mut dyn crate::ports::Store,
    ) -> Result<usize, crate::error::SyncError> {
        // A full list of exclusions leaves the findings open as questions.
        let n = self
            .meta
            .exclusions
            .exclude_open(now_ms)
            .unwrap_or_default();
        if n > 0 {
            self.drop_excluded_from_local();
            self.save(store)?;
        }
        Ok(n)
    }

    /// The person has seen the quiet notice of the directories excluded without a question.
    pub fn acknowledge_excluded(
        &mut self,
        store: &mut dyn crate::ports::Store,
    ) -> Result<(), crate::error::SyncError> {
        if self.meta.exclusions.acknowledge() {
            self.save(store)?;
        }
        Ok(())
    }
}

/// The files of `synced` and of `local` (what this disk holds that the base does not yet, review
/// R1) that `after` ignores and `before` did not, and those `before` ignored and `after` does
/// not. An entry of both trees counts once.
fn change_counts(synced: &Tree, local: &Tree, before: &Excluded, after: &Excluded) -> (u64, u64) {
    let mut counts = (0, 0);
    for (tree, only_new) in [(synced, false), (local, true)] {
        let was = ignored_items(tree, before);
        let now = ignored_items(tree, after);
        let files = |ids: &mut dyn Iterator<Item = &ItemId>| {
            ids.filter(|id| !(only_new && synced.contains(id)))
                .filter(|id| tree.get(id).is_some_and(|n| !n.is_dir()))
                .count() as u64
        };
        counts.0 += files(&mut now.difference(&was));
        counts.1 += files(&mut was.difference(&now));
    }
    counts
}

/// The files of `synced` and `local` that `rule` does not ignore; an entry of both counts once.
fn counted_files(synced: &Tree, local: &Tree, rule: &Excluded) -> u64 {
    let mut count = 0;
    for (tree, only_new) in [(synced, false), (local, true)] {
        let ignored = ignored_items(tree, rule);
        count += tree
            .iter()
            .filter(|(id, n)| {
                !n.is_dir() && !ignored.contains(id) && !(only_new && synced.contains(id))
            })
            .count() as u64;
    }
    count
}

/// The items of `synced` that `before` ignored and `after` does not, each topmost one with
/// everything below it, also what is still ignored there.
fn freed_items(synced: &crate::tree::Tree, before: &Excluded, after: &Excluded) -> Vec<ItemId> {
    let was = ignored_items(synced, before);
    if was.is_empty() {
        return Vec::new();
    }
    let now = ignored_items(synced, after);
    let freed: BTreeSet<ItemId> = was.difference(&now).copied().collect();
    let mut out = BTreeSet::new();
    for id in &freed {
        let parent = synced.get(id).map(|n| n.parent);
        let topmost = parent.is_none_or(|p| !freed.contains(&p));
        if topmost {
            out.extend(synced.subtree(id));
        }
    }
    out.into_iter().collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tree::tests::{file, id};
    use crate::tree::{Node, Tree, ROOT};

    #[test]
    fn patterns_for_practically_everything_are_told_apart() {
        let all = |text: &str| matches_everything(&IgnoreRules::parse(text).expect("rules"));
        for text in ["*\n", "*.*\n", "*/\n", "**\n", "/*\n", "Thumbs.db\n*\n"] {
            assert!(all(text), "{text:?}");
        }
        for text in ["*.log\n", "node_modules/\n", "build/\n*.tmp\n", "# none\n"] {
            assert!(!all(text), "{text:?}");
        }
        assert!(!matches_everything(&IgnoreRules::global_defaults()));
    }

    #[test]
    fn what_is_no_longer_ignored_leaves_the_base_with_everything_below() {
        let mut synced = Tree::new();
        synced.insert(id(1), Node::dir(ROOT, "logs"));
        synced.insert(id(2), Node::file(id(1), "a.txt", file(2)));
        synced.insert(id(3), Node::file(id(1), "b.tmp", file(3)));
        synced.insert(id(4), Node::file(ROOT, "c.txt", file(4)));
        let rules = |text: &str| Excluded::none().with_file(IgnoreRules::parse(text).map(Arc::new));
        // `logs/` is taken back while `*.tmp` still holds: the whole directory leaves the base,
        // the ignored file below it too, so no entry of the base loses its directory.
        let mut freed = freed_items(&synced, &rules("logs/\n*.tmp\n"), &rules("*.tmp\n"));
        freed.sort();
        assert_eq!(freed, vec![id(1), id(2), id(3)]);
        // Counted as files, both ways.
        let empty = Tree::new();
        assert_eq!(
            change_counts(&synced, &empty, &rules("*.tmp\n"), &rules("logs/\n*.tmp\n")),
            (1, 0)
        );
        assert_eq!(
            change_counts(&synced, &empty, &rules("logs/\n"), &Excluded::none()),
            (0, 2)
        );
        assert_eq!(counted_files(&synced, &empty, &rules("logs/\n")), 1);
        // What this disk holds and the base does not yet counts too; an entry of both once.
        let mut local = synced.clone();
        local.insert(id(5), Node::file(ROOT, "neu.txt", file(5)));
        assert_eq!(
            change_counts(&synced, &local, &Excluded::none(), &rules("*.txt\n")),
            (3, 0)
        );
        assert_eq!(counted_files(&synced, &local, &Excluded::none()), 4);
        // Nothing freed, nothing leaves.
        assert!(freed_items(&synced, &rules("*.tmp\n"), &rules("*.tmp\n")).is_empty());
        assert!(freed_items(&synced, &Excluded::none(), &rules("logs/\n")).is_empty());
    }
}
