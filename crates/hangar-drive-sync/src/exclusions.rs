//! Directories one device leaves out of a folder: generated directories (`node_modules`, a
//! Cargo `target`, a Python virtual environment) that the scan recognises and the person
//! excludes after one question (ADR 0001, amendment "generated directories excluded per
//! device").
//!
//! The rule is this device's alone. It lives in the folder's local metadata
//! ([`crate::folder::FolderMeta::exclusions`]), never in a commit, a folder record or the
//! protocol, so no other device learns of it and none changes what it syncs. On this device an
//! excluded directory is handled exactly like a `.git` ([`crate::ignored`]): the scan never adds
//! it, the executor never writes, renames or deletes on or below it, and the server's items
//! under it are carried over unchanged, so excluding a directory, or deleting it here
//! afterwards, never reaches another device as a delete.
//!
//! **A place, not a path.** An exclusion names its directory by the item ID of the directory
//! that holds it and its own name ([`Place`]). Item IDs are the same on every device and survive
//! renames, so a project directory renamed here or on another device keeps its `node_modules`
//! excluded; a path would point at nothing after the rename, and the old directory would go
//! out as new content under its new place.
//!
//! **Only clear signals** ([`detect`]): a `CACHEDIR.TAG` with its standard signature (Cargo's
//! `target`, many caches), a `node_modules` next to a `package.json`, and a directory with the
//! layout of a virtual environment ([`python_env`], PEP 405). A directory named `build` or `dist`
//! is not one: people keep real work under those names.

use std::collections::BTreeSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use hangar_drive_protocol::ids::ItemId;
use hangar_drive_protocol::name::{is_ignored, CaseKeys};
use hangar_drive_protocol::object::EntryKind;
use hangar_drive_protocol::profile::{FolderProfile, Verdict};
use serde::{Deserialize, Serialize};

use crate::api::GeneratedFiles;
use crate::ignore_file::IgnoreRules;
use crate::names::case_keys;
use crate::ports::{DirLister, EntryType, FsError, ListEntry};
use crate::tree::{Tree, ROOT};

/// The name of a cache directory tag (<https://bford.info/cachedir/>).
pub const CACHEDIR_TAG: &str = "CACHEDIR.TAG";
/// The first bytes of a valid cache directory tag; a file of that name without them is no
/// signal, so a stray file cannot hide a directory.
pub const CACHEDIR_SIGNATURE: &[u8] = b"Signature: 8a477f597d28d172789f06886806bc55";
/// The file that marks a Python virtual environment (PEP 405).
pub const PYVENV_CFG: &str = "pyvenv.cfg";
/// The directory npm, pnpm and Yarn install packages into.
pub const NODE_MODULES: &str = "node_modules";
/// The manifest that has to sit next to a `node_modules` for it to count.
pub const PACKAGE_JSON: &str = "package.json";
/// The most open findings a folder keeps; more are found again by a later scan once some are
/// answered. A folder full of projects asks about a handful at a time, never about hundreds.
pub const MAX_OPEN: usize = 64;
/// The most exclusions a folder keeps, so the metadata stays small. Past it an answer to
/// exclude is refused ([`ExclusionsFull`]) and the finding stays open.
pub const MAX_EXCLUDED: usize = 1024;
/// The most places a folder remembers as kept; past it the first in their order is forgotten,
/// which only means it may be asked about again.
pub const MAX_KEPT: usize = 1024;
/// How long an exclusion whose directory no tree holds any more, and whose last path holds no
/// generated directory, is kept before it goes: what is left of a deleted project is covered
/// that long, then the rule does not outlive its reason.
pub const DANGLING_MS: i64 = 30 * 24 * 60 * 60 * 1000;
/// Entries a virtual environment holds besides `pyvenv.cfg` (venv on Linux, macOS and Windows,
/// and what tools put next to them). A directory with anything else is a project that made its
/// environment in place (`python -m venv .`), not a generated directory.
pub const PYTHON_ENV_ENTRIES: &[&str] = &[
    "bin",
    "Scripts",
    "lib",
    "Lib",
    "lib64",
    "include",
    "Include",
    "share",
    "etc",
    "pyvenv.cfg",
    ".gitignore",
    "CACHEDIR.TAG",
    ".lock",
];

/// Files counted below a generated directory for the list the person decides on; a larger
/// directory shows "more than".
pub const COUNT_LIMIT: u64 = 100_000;

/// Entries (directories and files) one listing of the open findings may read from the disk in
/// all ([`crate::folder::FolderSync::files_below`]).
pub const COUNT_BUDGET: u64 = 200_000;
/// How deep that count descends below a finding.
pub const COUNT_DEPTH: usize = 64;

/// How the files below one open finding are counted
/// ([`crate::folder::FolderSync::count_step`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CountStep {
    /// Known without the disk: the local tree's count ([`count_tree_files`]).
    Known(u64),
    /// Listed on the disk from this path below the root ([`count_files`]).
    Walk(Vec<String>),
    /// No number: no tree holds the directory above it, or the tree's count passed its bound.
    Unknown,
}

/// The files below directory `dir` of `tree`, at most `limit`, visiting at most `budget` items
/// on the way; `None` when the budget ran out first. Nothing is collected: a directory of a
/// hundred thousand files costs the engine thread no list of them, and a tree of many empty
/// directories no walk without a bound.
pub fn count_tree_files(tree: &Tree, dir: &ItemId, limit: u64, mut budget: u64) -> Option<u64> {
    let mut count = 0u64;
    let mut stack = vec![*dir];
    while let Some(at) = stack.pop() {
        for child in tree.children(&at) {
            if budget == 0 {
                return None;
            }
            budget -= 1;
            match tree.get(child) {
                Some(node) if node.is_dir() => stack.push(*child),
                Some(_) => count += 1,
                None => {}
            }
            if count >= limit {
                return Some(limit);
            }
        }
    }
    Some(count)
}

/// The regular files below `path` on the disk, at most [`COUNT_LIMIT`], as `list` names them:
/// it lists only, never follows a link, never enters an ignored entry and descends at most
/// [`COUNT_DEPTH`] levels. Every entry listed (directory or file) takes one from `budget`, and
/// every listing as many as the directories it opens on its way from the root (security review
/// L2), so a deep tree of few entries costs what it makes the disk do. `None`: the budget ran
/// out, or `stop` was set, before the end.
pub fn count_files(
    list: impl Fn(&[String]) -> Result<Vec<ListEntry>, FsError>,
    path: Vec<String>,
    budget: &mut u64,
    stop: &AtomicBool,
) -> Option<u64> {
    let mut count = 0u64;
    let mut dirs = vec![(path, 0usize)];
    while let Some((dir, depth)) = dirs.pop() {
        if stop.load(Ordering::Relaxed) {
            return None;
        }
        let opens = (dir.len() as u64).max(1);
        if *budget < opens {
            *budget = 0;
            return None;
        }
        *budget -= opens;
        let Ok(entries) = list(&dir) else {
            continue;
        };
        for entry in entries {
            if *budget == 0 {
                return None;
            }
            *budget -= 1;
            let Some(name) = entry.name else {
                continue;
            };
            if is_ignored(&name, false) {
                continue;
            }
            match entry.stat.kind {
                EntryType::File => count += 1,
                EntryType::Directory if depth < COUNT_DEPTH => {
                    let mut child = dir.clone();
                    child.push(name);
                    dirs.push((child, depth + 1));
                }
                _ => {}
            }
            if count >= COUNT_LIMIT {
                return Some(count);
            }
        }
    }
    Some(count)
}

/// Ends the file counts handed out for one folder ([`FileCountJob`]) when the folder goes
/// (stopped, removed, the account reset) or moves to another place (security review L2): the
/// engine keeps one per folder, and dropping or renewing it sets the flag every running count of
/// the folder checks before each listing.
#[derive(Debug, Default)]
pub struct CountStop(Arc<AtomicBool>);

impl CountStop {
    /// The flag a new count of the folder checks.
    pub fn flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.0)
    }

    /// Stops every count handed out so far; later ones get a new flag.
    pub fn renew(&mut self) {
        self.0.store(true, Ordering::Relaxed);
        self.0 = Arc::default();
    }
}

impl Drop for CountStop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

/// The file counts of a folder's open findings, taken from the engine in one short call
/// ([`crate::engine::EngineCore::generated_count`]) and run on a thread of the caller's
/// ([`Self::run`]): the walk of a large directory then neither waits for the engine thread,
/// which answers only between slices of work, nor holds it up. Every run reads at most
/// [`COUNT_BUDGET`] entries in all (security re-check N-new-1), lists only through the root's
/// [`DirLister`], which keeps every check of the engine's own listing, and ends once its folder
/// goes ([`CountStop`]).
pub struct FileCountJob {
    lister: Option<Arc<dyn DirLister>>,
    entries: Vec<(String, CountStep)>,
    stop: Arc<AtomicBool>,
}

impl std::fmt::Debug for FileCountJob {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FileCountJob")
            .field("lister", &self.lister.is_some())
            .field("entries", &self.entries)
            .field("stop", &self.stop)
            .finish()
    }
}

impl FileCountJob {
    /// A job over `entries` (finding ID and how to count it); without a `lister` a walk counts
    /// nothing, and once `stop` is set none lists any further.
    pub fn new(
        lister: Option<Arc<dyn DirLister>>,
        entries: Vec<(String, CountStep)>,
        stop: Arc<AtomicBool>,
    ) -> Self {
        Self {
            lister,
            entries,
            stop,
        }
    }

    /// Counts every finding in order, sharing one budget of [`COUNT_BUDGET`] entries.
    pub fn run(self) -> Vec<GeneratedFiles> {
        let mut budget = COUNT_BUDGET;
        let (lister, stop) = (self.lister, self.stop);
        self.entries
            .into_iter()
            .map(|(id, step)| {
                let files = match (step, &lister) {
                    (CountStep::Known(count), _) => Some(count),
                    (CountStep::Walk(path), Some(lister)) => {
                        count_files(|p| lister.list(p), path, &mut budget, &stop)
                    }
                    (CountStep::Walk(_), None) | (CountStep::Unknown, _) => None,
                };
                GeneratedFiles { id, files }
            })
            .collect()
    }
}

/// An answer to exclude that would pass [`MAX_EXCLUDED`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("a folder can exclude at most {MAX_EXCLUDED} directories")]
pub struct ExclusionsFull;

/// Why a directory counts as generated.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum GeneratedKind {
    /// It holds a valid `CACHEDIR.TAG` (Cargo's `target`, caches of other tools).
    CacheTag,
    /// A `node_modules` next to a `package.json`.
    NodeModules,
    /// A Python virtual environment: it holds a `pyvenv.cfg`.
    PythonEnv,
}

/// A directory by the item that holds it ([`ROOT`] for the top level) and its name.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct Place {
    /// The directory that holds it.
    pub parent: ItemId,
    /// Its name.
    pub name: String,
}

impl Place {
    /// The text the window passes back to name it: the parent's hex ID and the name.
    pub fn key(&self) -> String {
        format!("{}{}", self.parent.to_hex(), self.name)
    }

    /// Whether `key` ([`Self::key`]) names this place.
    pub fn is(&self, key: &str) -> bool {
        self.key() == key
    }

    /// Its path in `tree`; `None` when the tree does not hold its parent.
    pub fn path_in(&self, tree: &Tree) -> Option<Vec<String>> {
        let mut path = if self.parent == ROOT {
            Vec::new()
        } else {
            tree.path(&self.parent)?
        };
        path.push(self.name.clone());
        Some(path)
    }
}

/// A generated directory the scan found, waiting for the person's answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Finding {
    /// Where it is.
    pub place: Place,
    /// Why it counts as generated.
    pub kind: GeneratedKind,
    /// Held back until the answer: it was not synced yet, so it waits instead of going up (a
    /// fresh `node_modules` would otherwise upload tens of thousands of files while the
    /// question is open). A finding the folder synced already keeps syncing until the answer.
    pub held: bool,
}

/// A directory this device leaves out.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Exclusion {
    /// Where it is.
    pub place: Place,
    /// Why it counted as generated.
    pub kind: GeneratedKind,
    /// When the person excluded it.
    pub since_ms: i64,
    /// Its path as the last scan knew it. It stands in for the place while no tree holds the
    /// directory above it: another device deleted the project, and the directory stays on this
    /// disk with nothing but the excluded one in it, so it must not come back as new content.
    /// A scan that finds a generated directory at that path again binds the place to it.
    #[serde(default)]
    pub path: Vec<String>,
    /// The items of the directories in `path` the last scan knew, outermost first. While no tree
    /// holds the directory right above, the innermost one still known leads to the place: a
    /// directory further up renamed here or on another device takes what was left below it along,
    /// and the excluded directory went up from its new path (security review 2026-12-22, H2).
    #[serde(default)]
    pub above: Vec<ItemId>,
    /// The file ID of the directory itself. What was left around it is on no tree, so nothing
    /// else tells where it went when the person renames or moves that: the packages went up
    /// from the new path (review 2026-12-22, B1).
    #[serde(default)]
    pub dir_id: Option<u128>,
    /// Since when no tree holds the directory above it ([`DANGLING_MS`]).
    #[serde(default)]
    pub dangling_since: Option<i64>,
    /// Excluded without a question ([`Exclusions::exclude_open`]) and not yet acknowledged: the
    /// window names it in a quiet notice with "sync again" until the person has seen it.
    #[serde(default)]
    pub notice: bool,
}

/// The per device rule of one folder, stored with its local metadata.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Exclusions {
    /// Directories left out.
    #[serde(default)]
    pub excluded: Vec<Exclusion>,
    /// Findings waiting for the answer, oldest first.
    #[serde(default)]
    pub open: Vec<Finding>,
    /// Findings the person chose to keep syncing (or excluded and took back): never asked
    /// again, and nothing below them either.
    #[serde(default)]
    pub kept: BTreeSet<Place>,
}

impl Exclusions {
    /// The rule in effect now: every exclusion and every held finding.
    pub fn rule(&self) -> Excluded {
        let mut rule = Excluded::of(self.open.iter().filter(|f| f.held).map(|f| &f.place));
        for e in &self.excluded {
            rule.places.push((
                e.place.parent,
                e.place.name.clone(),
                case_keys(&e.place.name),
                Some(LastPlace {
                    path: e.path.clone(),
                    above: e.above.clone(),
                    dir_id: e.dir_id,
                }),
            ));
        }
        rule
    }

    /// Whether `place` is excluded, open or kept already: a scan that finds it again changes
    /// nothing.
    fn known(&self, place: &Place) -> bool {
        self.kept.contains(place)
            || self.excluded.iter().any(|e| e.place == *place)
            || self.open.iter().any(|f| f.place == *place)
    }

    /// Whether the directory at `place` syncs although it is generated: the person keeps it, or
    /// it synced before it was found and its question is still open.
    pub fn keeps_syncing(&self, place: &Place) -> bool {
        self.kept.contains(place) || self.open.iter().any(|f| !f.held && f.place == *place)
    }

    /// Notes a finding of the scan; returns whether it is new.
    pub fn note(&mut self, place: Place, kind: GeneratedKind, held: bool) -> bool {
        if self.known(&place) || self.open.len() >= MAX_OPEN {
            return false;
        }
        self.open.push(Finding { place, kind, held });
        true
    }

    /// Takes an open finding as kept without an answer: it came through the sync, not from this
    /// disk (`FolderSync::recheck_findings_against_remote`).
    pub fn release(&mut self, place: &Place) {
        if self.open.iter().any(|f| f.place == *place) {
            self.forget_open(place);
            self.keep(place.clone());
        }
    }

    /// Drops an open finding whose directory is gone.
    pub fn forget_open(&mut self, place: &Place) {
        self.open.retain(|f| f.place != *place);
    }

    /// The person's answer to the open findings named by `keys` ([`Place::key`]): excludes them
    /// or keeps syncing them. Returns the findings answered, so the caller can take what was
    /// synced off the local tree (excluded) or scan what was held (kept). Keys that name no
    /// open finding are left out: the window can only answer what the scan found.
    ///
    /// An answer to exclude that would pass [`MAX_EXCLUDED`] changes nothing and is refused: the
    /// findings stay open and are never taken as kept, since syncing them was not the answer.
    pub fn answer(
        &mut self,
        keys: &[String],
        exclude: bool,
        now_ms: i64,
    ) -> Result<Vec<Finding>, ExclusionsFull> {
        let named = self
            .open
            .iter()
            .filter(|f| keys.iter().any(|k| f.place.is(k)))
            .count();
        if exclude && self.excluded.len().saturating_add(named) > MAX_EXCLUDED {
            return Err(ExclusionsFull);
        }
        let (answered, open): (Vec<Finding>, Vec<Finding>) = std::mem::take(&mut self.open)
            .into_iter()
            .partition(|f| keys.iter().any(|k| f.place.is(k)));
        self.open = open;
        for f in &answered {
            if exclude {
                self.excluded.push(Exclusion {
                    place: f.place.clone(),
                    kind: f.kind,
                    since_ms: now_ms,
                    path: Vec::new(),
                    above: Vec::new(),
                    dir_id: None,
                    dangling_since: None,
                    notice: false,
                });
            } else {
                self.keep(f.place.clone());
            }
        }
        Ok(answered)
    }

    /// Excludes every open finding that never synced ([`Finding::held`]) without a question (the
    /// setting "exclude generated folders automatically"), each marked for the window's quiet
    /// notice ([`Exclusion::notice`]). A finding the folder synced already stays a question:
    /// its signal may come from another device, and a cache tag that device puts into a
    /// directory of the person's own work must never take it off this device's sync unasked
    /// (security review M2). Returns how many; a list that would pass [`MAX_EXCLUDED`] changes
    /// nothing, and the findings stay open as questions.
    pub fn exclude_open(&mut self, now_ms: i64) -> Result<usize, ExclusionsFull> {
        let keys: Vec<String> = self
            .open
            .iter()
            .filter(|f| f.held)
            .map(|f| f.place.key())
            .collect();
        if keys.is_empty() {
            return Ok(0);
        }
        let answered = self.answer(&keys, true, now_ms)?;
        for e in &mut self.excluded {
            if answered.iter().any(|f| f.place == e.place) {
                e.notice = true;
            }
        }
        Ok(answered.len())
    }

    /// The person has seen the quiet notice: no exclusion is named in it any more.
    pub fn acknowledge(&mut self) -> bool {
        let mut changed = false;
        for e in self.excluded.iter_mut().filter(|e| e.notice) {
            e.notice = false;
            changed = true;
        }
        changed
    }

    /// Remembers a kept place within [`MAX_KEPT`].
    fn keep(&mut self, place: Place) {
        while self.kept.len() >= MAX_KEPT {
            let Some(first) = self.kept.iter().next().cloned() else {
                break;
            };
            self.kept.remove(&first);
        }
        self.kept.insert(place);
    }

    /// Takes an exclusion back ("sync again"): it becomes kept, so it is not asked about again.
    pub fn include(&mut self, key: &str) -> Option<Exclusion> {
        let at = self.excluded.iter().position(|e| e.place.is(key))?;
        let gone = self.excluded.remove(at);
        // A crash in the middle of a rename leaves the place a second time ([`Self::follow`]).
        self.excluded.retain(|e| e.place != gone.place);
        self.keep(gone.place.clone());
        Some(gone)
    }

    /// Follows item IDs the merge gave the local items (a join takes the server's IDs).
    pub fn rekey(&mut self, from: &ItemId, to: ItemId) {
        let fix = |place: &mut Place| {
            if place.parent == *from {
                place.parent = to;
            }
        };
        for e in &mut self.excluded {
            fix(&mut e.place);
            for id in e.above.iter_mut().filter(|id| *id == from) {
                *id = to;
            }
        }
        self.open.iter_mut().for_each(|f| fix(&mut f.place));
        self.kept = std::mem::take(&mut self.kept)
            .into_iter()
            .map(|mut p| {
                fix(&mut p);
                p
            })
            .collect();
    }

    /// Drops every question and answer whose parent `exists` no longer knows: its directory
    /// went with it. An exclusion stays: it is the person's rule, and its last path keeps the
    /// directory out while it is still on this disk ([`Exclusion::path`]); the person takes it
    /// back in the folder's list.
    pub fn prune(&mut self, exists: impl Fn(&ItemId) -> bool) {
        let keep = |p: &Place| p.parent == ROOT || exists(&p.parent);
        self.open.retain(|f| keep(&f.place));
        self.kept.retain(keep);
    }

    /// After a scan: every exclusion whose parent `tree` holds takes its path from there. One
    /// whose parent no tree holds any more binds to the directory `dir_at` finds at its last
    /// path (the project made again at the same place), but only while the directory itself
    /// is there or `generated` still finds one of its kind. While the directory is there, its
    /// last path keeps it out of the scan and the apply anyway; a place left unbound had the
    /// plan take what another device moved into it for this disk's business, which the apply
    /// then refused for good (fault simulation with an excluded directory, seed 3680). One that
    /// stays unbound without a generated directory at its last path goes after [`DANGLING_MS`].
    pub fn refresh_paths(
        &mut self,
        tree: &Tree,
        known: impl Fn(&ItemId) -> bool,
        dir_at: impl Fn(&[String]) -> Option<ItemId>,
        generated: impl Fn(&[String], GeneratedKind) -> bool,
        dir_exists: impl Fn(&[String]) -> bool,
        now_ms: i64,
    ) {
        for e in &mut self.excluded {
            if e.place.path_in(tree).is_none() {
                e.path = last_path_in(tree, &e.path, &e.above);
            }
            let unbound = e.place.parent != ROOT && !known(&e.place.parent);
            let signal = || !e.path.is_empty() && generated(&e.path, e.kind);
            let still_there = !e.path.is_empty() && dir_exists(&e.path);
            if unbound && (still_there || signal()) {
                if let Some(id) = e.path.split_last().and_then(|(_, parent)| dir_at(parent)) {
                    e.place.parent = id;
                }
            }
            let bound = e.place.parent == ROOT || known(&e.place.parent);
            // The time runs only once nothing lies at the last path any more. What another
            // device's delete of the project left here (`web/node_modules` without its
            // `package.json`) stays covered for good: dropping the rule after the time would
            // have the next full scan upload all of it as new content (security re-check
            // M-new-1).
            if bound || still_there || signal() {
                e.dangling_since = None;
            } else if e.dangling_since.is_none() {
                e.dangling_since = Some(now_ms);
            }
            if let Some(path) = e.place.path_in(tree) {
                e.path = path;
            }
            e.above = (1..e.path.len())
                .map_while(|len| dir_at(&e.path[..len]))
                .collect();
        }
        // Two of one place are left by a crash in the middle of a rename.
        let mut seen: Vec<(Place, Vec<String>)> = Vec::new();
        self.excluded.retain(|e| {
            let twin = seen
                .iter()
                .any(|(place, path)| *place == e.place && same_path(path, &e.path));
            if !twin {
                seen.push((e.place.clone(), e.path.clone()));
            }
            !twin
        });
        self.excluded.retain(|e| {
            e.dangling_since
                .is_none_or(|since| now_ms.saturating_sub(since) < DANGLING_MS)
        });
    }

    /// The scan found the left over directory of `place` at `path`.
    pub(crate) fn moved_to(&mut self, place: &Place, path: &[String]) {
        for e in self.excluded.iter_mut().filter(|e| e.place == *place) {
            e.path = path.to_vec();
            e.above.clear();
        }
    }

    /// After [`Self::refresh_paths`]: notes the file ID of every excluded directory that is on the
    /// disk. One that a `full` scan did not find, and that was missing before it already, is
    /// gone, and so is its ID: a file system may give it to a new directory of the person's own,
    /// which must never be left out unasked. The first scan that misses it may have read the
    /// folder while the person moved it.
    pub(crate) fn note_dir_ids(
        &mut self,
        full: bool,
        now_ms: i64,
        dir_id: impl Fn(&[String]) -> Option<u128>,
    ) {
        for e in self.excluded.iter_mut().filter(|e| !e.path.is_empty()) {
            if let Some(id) = dir_id(&e.path) {
                e.dir_id = Some(id);
            } else if full && e.dangling_since.is_some_and(|since| since < now_ms) {
                e.dir_id = None;
            }
        }
    }

    /// Every exclusion whose last path lies below `from` counts at the same place below `to` as
    /// well, for a directory about to be renamed; [`Self::drop_below`] ends one of the two. A new
    /// spelling of the same name needs no second one: the paths are compared without their case.
    pub(crate) fn follow(&mut self, from: &[String], to: &[String]) {
        if same_path(from, to) {
            for e in &mut self.excluded {
                if lies_below(&e.path, from) {
                    e.path[..to.len()].clone_from_slice(to);
                }
            }
            return;
        }
        let mut also = Vec::new();
        for e in &self.excluded {
            if !lies_below(&e.path, from) {
                continue;
            }
            let mut there = e.clone();
            there.path = to.iter().chain(&e.path[from.len()..]).cloned().collect();
            if !self
                .excluded
                .iter()
                .any(|o| o.place == there.place && same_path(&o.path, &there.path))
            {
                also.push(there);
            }
        }
        self.excluded.extend(also);
    }

    /// Drops the exclusions whose last path lies below `path` and that have a twin elsewhere
    /// ([`Self::follow`]).
    pub(crate) fn drop_below(&mut self, path: &[String]) {
        let all = self.excluded.clone();
        self.excluded.retain(|e| {
            !lies_below(&e.path, path)
                || !all
                    .iter()
                    .any(|o| o.place == e.place && !lies_below(&o.path, path))
        });
    }

    /// Whether nothing is stored.
    pub fn is_empty(&self) -> bool {
        self.excluded.is_empty() && self.open.is_empty() && self.kept.is_empty()
    }
}

/// Whether two paths are the same place, their names compared as [`ExcludedPaths`] does.
fn same_path(a: &[String], b: &[String]) -> bool {
    a.len() == b.len()
        && a.iter()
            .zip(b)
            .all(|(a, b)| a == b || case_keys(a).collides(&case_keys(b)))
}

/// Where `path` leads in `tree` now: from the innermost of the directories `above` it that `tree`
/// still holds, or as it is when it holds none.
fn last_path_in(tree: &Tree, path: &[String], above: &[ItemId]) -> Vec<String> {
    for (at, id) in above.iter().enumerate().rev() {
        let Some(rest) = path.get(at + 1..) else {
            continue;
        };
        if tree.get(id).is_some_and(|n| n.is_dir()) {
            if let Some(mut now) = tree.path(id) {
                now.extend_from_slice(rest);
                return now;
            }
        }
    }
    path.to_vec()
}

/// The last known place of an exclusion ([`Exclusion::path`], [`Exclusion::above`]).
#[derive(Debug, Clone, Hash)]
struct LastPlace {
    path: Vec<String>,
    above: Vec<ItemId>,
    dir_id: Option<u128>,
}

/// An excluded directory whose directory above is on no tree ([`Excluded::left_over_in`]).
#[derive(Debug, Clone)]
pub struct LeftOver {
    /// The exclusion's place.
    pub place: Place,
    /// Where it was last.
    pub path: Vec<String>,
    /// Its file ID ([`Exclusion::dir_id`]).
    pub dir_id: Option<u128>,
}

impl LeftOver {
    /// Whether the directory `name` with the file ID `file_id` is this one. The name counts as
    /// well: some file systems give the ID of a deleted directory to a new one.
    pub fn is(&self, name: &str, file_id: Option<u128>) -> bool {
        self.dir_id.is_some()
            && self.dir_id == file_id
            && case_keys(&self.place.name).collides(&case_keys(name))
    }
}

/// Whether `path` lies below the directory `dir`, its names compared as [`ExcludedPaths`] does.
fn lies_below(path: &[String], dir: &[String]) -> bool {
    path.len() > dir.len()
        && dir
            .iter()
            .zip(path)
            .all(|(a, b)| case_keys(a).collides(&case_keys(b)))
}

/// The places a folder leaves out right now, ready for the per node checks of the trees and
/// the planner (`crate::ignored`).
#[derive(Debug, Clone, Default)]
pub struct Excluded {
    /// Parent, name, its case keys and, for an exclusion, its last known path
    /// ([`Exclusion::path`]).
    places: Vec<(ItemId, String, CaseKeys, Option<LastPlace>)>,
    /// The rules of the folder's ignore file ([`crate::ignore_file`]), matched by path.
    file: Option<Arc<IgnoreRules>>,
    /// The folder's profile ([`crate::profiled`]): what is off its list is ignored as well.
    profile: FolderProfile,
}

impl Excluded {
    /// Nothing excluded.
    pub fn none() -> Self {
        Self::default()
    }

    /// The same rule with each place also under the new ID of its parent: the merge of a join
    /// gives the local items the server's IDs, and the plan's target holds them under those
    /// before the folder takes the rekeys over.
    pub fn rekeyed(&self, rekeys: impl IntoIterator<Item = (ItemId, ItemId)>) -> Self {
        let mut out = self.clone();
        for (from, to) in rekeys {
            for (parent, name, keys, _) in &self.places {
                if *parent == from {
                    out.places.push((to, name.clone(), keys.clone(), None));
                }
            }
        }
        out
    }

    /// Exactly these places.
    pub fn of<'a>(places: impl IntoIterator<Item = &'a Place>) -> Self {
        Self {
            places: places
                .into_iter()
                .map(|p| (p.parent, p.name.clone(), case_keys(&p.name), None))
                .collect(),
            file: None,
            profile: FolderProfile::Plain,
        }
    }

    /// The same rule with the folder's profile: everything off its list is left out as well
    /// ([`crate::profiled`]).
    pub fn with_profile(mut self, profile: FolderProfile) -> Self {
        self.profile = profile;
        self
    }

    /// The folder's profile.
    pub fn profile(&self) -> FolderProfile {
        self.profile
    }

    /// The same rule with the folder's ignore file as well.
    pub fn with_file(mut self, file: Option<Arc<IgnoreRules>>) -> Self {
        self.file = file.filter(|f| !f.is_empty());
        self
    }

    /// The rules of the ignore file this rule holds, if any.
    pub fn file(&self) -> Option<&IgnoreRules> {
        self.file.as_deref()
    }

    /// Whether nothing is excluded.
    pub fn is_empty(&self) -> bool {
        self.places.is_empty() && self.file.is_none() && self.profile == FolderProfile::Plain
    }

    /// A hash of the places and the ignore file's rules, for caches of what the rule leaves
    /// out of a tree: one place swapped for another changes it, where the count of places would
    /// stay the same, and so does a rule of the ignore file that matches only what the server
    /// holds. The case keys follow from the names and are left out.
    pub fn fingerprint(&self) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut hasher = std::hash::DefaultHasher::new();
        self.places.len().hash(&mut hasher);
        for (parent, name, _, path) in &self.places {
            (parent, name, path).hash(&mut hasher);
        }
        self.file
            .as_deref()
            .map(IgnoreRules::digest)
            .hash(&mut hasher);
        self.profile.number().hash(&mut hasher);
        hasher.finish()
    }

    /// Whether the entry `name` of the directory `parent` is excluded. Names are compared with
    /// the case keys of the name policy, so a file system that folds case reaches no excluded
    /// directory under another spelling.
    pub fn matches(&self, parent: &ItemId, name: &str) -> bool {
        self.places
            .iter()
            .any(|(p, n, keys, _)| p == parent && (n == name || case_keys(name).collides(keys)))
    }

    /// The excluded directories of `tree` resolved to paths, for the checks that see only paths
    /// (the scan's walk, the executor's last guard, the watcher's reports). An exclusion whose
    /// parent `tree` does not hold counts at its last known path.
    pub fn paths_in(&self, tree: &Tree) -> ExcludedPaths {
        let mut out = ExcludedPaths {
            file: self.file.clone(),
            profile: self.profile,
            ..ExcludedPaths::default()
        };
        for (parent, name, _, last) in &self.places {
            let place = Place {
                parent: *parent,
                name: name.clone(),
            };
            match place.path_in(tree) {
                Some(path) => out.push(path),
                None => {
                    if let Some(last) = last {
                        out.push(last_path_in(tree, &last.path, &last.above));
                    }
                }
            }
        }
        out
    }

    /// The exclusions whose directory above `tree` does not hold: a scan that finds one of them,
    /// or a directory further up, at a new path has to follow ([`Exclusion::above`],
    /// [`Exclusion::dir_id`]).
    pub fn left_over_in(&self, tree: &Tree) -> Vec<LeftOver> {
        self.places
            .iter()
            .filter(|(parent, ..)| *parent != ROOT && !tree.contains(parent))
            .filter_map(|(parent, name, _, last)| {
                let last = last.as_ref()?;
                Some(LeftOver {
                    place: Place {
                        parent: *parent,
                        name: name.clone(),
                    },
                    path: last_path_in(tree, &last.path, &last.above),
                    dir_id: last.dir_id,
                })
            })
            .filter(|left| !left.path.is_empty())
            .collect()
    }
}

/// Excluded directories as paths below the root, with the folder's ignore file.
#[derive(Debug, Clone, Default)]
pub struct ExcludedPaths {
    paths: Vec<Vec<(String, CaseKeys)>>,
    file: Option<Arc<IgnoreRules>>,
    profile: FolderProfile,
}

impl ExcludedPaths {
    /// Adds a path.
    pub fn push(&mut self, path: Vec<String>) {
        let keyed = path
            .into_iter()
            .map(|n| {
                let k = case_keys(&n);
                (n, k)
            })
            .collect::<Vec<_>>();
        if !keyed.is_empty() && !self.paths.contains(&keyed) {
            self.paths.push(keyed);
        }
    }

    /// Adds every path of `other`, and its ignore file where this has none.
    pub fn extend(&mut self, other: ExcludedPaths) {
        for p in other.paths {
            if !self.paths.contains(&p) {
                self.paths.push(p);
            }
        }
        if self.file.is_none() {
            self.file = other.file;
        }
        if self.profile == FolderProfile::Plain {
            self.profile = other.profile;
        }
    }

    /// Whether nothing is excluded.
    pub fn is_empty(&self) -> bool {
        self.paths.is_empty() && self.file.is_none() && self.profile == FolderProfile::Plain
    }

    /// Whether `path` is an excluded directory or lies below one, or the ignore file covers it
    /// as a file or below a directory it matches. Where the caller knows the entry is a
    /// directory, [`Self::covers_entry`] also finds a pattern for directories only (`build/`);
    /// the scan must, so it leaves out exactly what the trees leave out ([`crate::ignored`]).
    ///
    /// The folder's profile ([`crate::profiled`]) is asked with the kind unknown here: `path`
    /// counts as off its list only when it is off as a file and as a directory, so a report of
    /// the watcher for a new scope directory is not dropped. Every check that knows the kind
    /// (the scan, the executor) asks [`Self::covers_entry`].
    pub fn covers(&self, path: &[String]) -> bool {
        self.covers_place(path)
            || self
                .file
                .as_deref()
                .is_some_and(|file| file.covers(path, false))
            || (self.off_profile(path, false) && self.off_profile(path, true))
    }

    /// [`Self::covers`] for an entry whose kind is known: `is_dir` tells whether `path` itself
    /// is a directory.
    pub fn covers_entry(&self, path: &[String], is_dir: bool) -> bool {
        self.covers_place(path)
            || self
                .file
                .as_deref()
                .is_some_and(|file| file.covers(path, is_dir))
            || self.off_profile(path, is_dir)
    }

    /// Whether the profile refuses a file of `size` bytes at `path`: off its list, below an
    /// entry off its list, or beyond its size limit. The executor's last guard before it writes
    /// a file (ADR 0003, section 6: nothing off the list is ever written).
    pub fn refuses_file(&self, path: &[String], size: u64) -> bool {
        self.profile != FolderProfile::Plain
            && (self.off_profile(path, false)
                || self.profile.verdict(path, EntryKind::File, size) != Verdict::Included)
    }

    /// Whether `path` is off the profile's list or lies below an entry off it; every entry
    /// above it is a directory, the last one a directory if `is_dir`. Sizes are not looked at
    /// here: they are no matter of a path.
    fn off_profile(&self, path: &[String], is_dir: bool) -> bool {
        if self.profile == FolderProfile::Plain || path.is_empty() {
            return false;
        }
        (1..=path.len()).any(|len| {
            let kind = if len < path.len() || is_dir {
                EntryKind::Directory
            } else {
                EntryKind::File
            };
            self.profile.verdict(&path[..len], kind, 0) == Verdict::Excluded
        })
    }

    /// Whether `path` is an excluded directory or lies below one. The case keys of a component
    /// of `path` are computed at most once, and only where its exact name differs; the executor
    /// asks for every operation and the watcher for every reported path.
    fn covers_place(&self, path: &[String]) -> bool {
        if self.paths.is_empty() {
            return false;
        }
        let mut keys: Vec<Option<CaseKeys>> = vec![None; path.len()];
        self.paths.iter().any(|p| {
            p.len() <= path.len()
                && p.iter()
                    .zip(path)
                    .enumerate()
                    .all(|(i, ((name, theirs), n))| {
                        name == n || keys[i].get_or_insert_with(|| case_keys(n)).collides(theirs)
                    })
        })
    }
}

/// What the scan knows of one directory when it decides whether it is generated.
#[derive(Debug, Clone, Copy)]
pub struct Listing<'a> {
    /// The directory's own name.
    pub name: &'a str,
    /// Whether its parent holds a regular file `package.json`.
    pub parent_has_package_json: bool,
    /// Whether it has the layout of a virtual environment ([`python_env`]).
    pub python_env: bool,
    /// Whether it holds a regular file `CACHEDIR.TAG`; its content is checked separately
    /// ([`is_cachedir_tag`]), only when the rest says nothing.
    pub has_cachedir_tag: bool,
}

/// Whether a directory is generated, and why (module docs). `tag_valid` reads the start of its
/// `CACHEDIR.TAG` and is called only when that file is there and nothing else decided.
pub fn detect(listing: Listing<'_>, tag_valid: impl FnOnce() -> bool) -> Option<GeneratedKind> {
    if listing.name == NODE_MODULES && listing.parent_has_package_json {
        return Some(GeneratedKind::NodeModules);
    }
    if listing.python_env {
        return Some(GeneratedKind::PythonEnv);
    }
    if listing.has_cachedir_tag && tag_valid() {
        return Some(GeneratedKind::CacheTag);
    }
    None
}

/// Whether a directory with these entries (name, is a directory) is a virtual environment: a
/// regular file `pyvenv.cfg`, a `bin` or `Scripts` directory, a `lib` or `Lib` directory, and
/// nothing but [`PYTHON_ENV_ENTRIES`]. `pyvenv.cfg` alone is no signal: `python -m venv .` in a
/// project puts it next to the project's own sources.
pub fn python_env<'a>(entries: impl IntoIterator<Item = (&'a str, bool)>) -> bool {
    let (mut cfg, mut bin, mut lib) = (false, false, false);
    for (name, is_dir) in entries {
        match (name, is_dir) {
            (PYVENV_CFG, false) => cfg = true,
            ("bin" | "Scripts", true) => bin = true,
            ("lib" | "Lib", true) => lib = true,
            (other, _) if PYTHON_ENV_ENTRIES.contains(&other) => {}
            _ => return false,
        }
    }
    cfg && bin && lib
}

/// Whether the first bytes of a `CACHEDIR.TAG` are the standard signature.
pub fn is_cachedir_tag(start: &[u8]) -> bool {
    start.starts_with(CACHEDIR_SIGNATURE)
}

/// The items of `tree` the rule leaves out: each excluded directory with everything below it.
pub fn excluded_items(tree: &Tree, rule: &Excluded) -> BTreeSet<ItemId> {
    let mut out = BTreeSet::new();
    if rule.is_empty() {
        return out;
    }
    for (parent, name, keys, _) in &rule.places {
        for child in tree.children(parent) {
            let hit = tree
                .get(child)
                .is_some_and(|n| n.name == *name || case_keys(&n.name).collides(keys));
            if hit && !out.contains(child) {
                out.extend(tree.subtree(child));
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tree::tests::{file, id};
    use crate::tree::Node;

    fn p(names: &[&str]) -> Vec<String> {
        names.iter().map(|s| (*s).to_owned()).collect()
    }

    fn place(parent: ItemId, name: &str) -> Place {
        Place {
            parent,
            name: name.into(),
        }
    }

    /// A root with `a/one.js`, `a/two.js` and `b/three.js`.
    fn counted_disk() -> Arc<crate::memory::MemFs> {
        let fs = Arc::new(crate::memory::MemFs::new(true));
        assert!(fs.user_mkdir(&p(&["a"])));
        assert!(fs.user_write(&p(&["a", "one.js"]), b"1"));
        assert!(fs.user_write(&p(&["a", "two.js"]), b"2"));
        assert!(fs.user_mkdir(&p(&["b"])));
        assert!(fs.user_write(&p(&["b", "three.js"]), b"3"));
        fs
    }

    #[test]
    fn a_count_job_runs_on_another_thread_and_shares_one_budget() {
        let fs = counted_disk();
        let lister: Arc<dyn DirLister> = Arc::new(Arc::clone(&fs));
        let job = FileCountJob::new(
            Some(lister),
            vec![
                ("tree".into(), CountStep::Known(7)),
                ("a".into(), CountStep::Walk(p(&["a"]))),
                ("gone".into(), CountStep::Unknown),
                ("b".into(), CountStep::Walk(p(&["b"]))),
            ],
            Arc::default(),
        );
        let counts = std::thread::spawn(move || job.run()).join().unwrap();
        let files: Vec<(&str, Option<u64>)> =
            counts.iter().map(|c| (c.id.as_str(), c.files)).collect();
        assert_eq!(
            files,
            [
                ("tree", Some(7)),
                ("a", Some(2)),
                ("gone", None),
                ("b", Some(1))
            ]
        );
    }

    #[test]
    fn the_fingerprint_changes_when_one_place_is_swapped_for_another() {
        let rule = |names: &[&str]| {
            Exclusions {
                excluded: names
                    .iter()
                    .map(|name| Exclusion {
                        place: place(id(1), name),
                        kind: GeneratedKind::NodeModules,
                        since_ms: 0,
                        path: p(&["web", name]),
                        above: Vec::new(),
                        dir_id: Some(u128::MAX - 7),
                        dangling_since: None,
                        notice: false,
                    })
                    .collect(),
                ..Exclusions::default()
            }
            .rule()
        };
        let before = rule(&["node_modules", "target"]).fingerprint();
        assert_eq!(before, rule(&["node_modules", "target"]).fingerprint());
        // The same count of places, one of them another: the storage overview's cache of the
        // folder's files must see the change (security review L2).
        assert_ne!(before, rule(&["node_modules", "dist"]).fingerprint());
        assert_ne!(before, rule(&["node_modules"]).fingerprint());
        assert_ne!(Excluded::none().fingerprint(), before);
        // A rule of the ignore file changes it too, also one that no place shares.
        let file = |text: &str| IgnoreRules::parse(text).map(Arc::new);
        let with = |text: &str| rule(&["node_modules", "target"]).with_file(file(text));
        assert_ne!(with("build/\n").fingerprint(), before);
        assert_ne!(
            with("build/\n").fingerprint(),
            with("dist/\n").fingerprint()
        );
        assert_eq!(
            with("build/\n").fingerprint(),
            with("build/\n").fingerprint()
        );
        // So does a rule of the global list, in the folder's rules as a first layer: the
        // storage overview's cache of a folder's largest files is walked again after it.
        let layered = |global: Option<&str>, own: Option<&str>| {
            rule(&["node_modules"])
                .with_file(IgnoreRules::parse_layers(global, own).map(Arc::new))
                .fingerprint()
        };
        assert_ne!(layered(Some("build/\n"), None), layered(None, None));
        assert_ne!(
            layered(Some("build/\n"), Some("dist/\n")),
            layered(Some("out/\n"), Some("dist/\n"))
        );
        assert_eq!(
            layered(Some("build/\n"), None),
            layered(Some("build/\n"), None)
        );
    }

    #[test]
    fn a_count_job_without_a_lister_counts_only_what_it_knows() {
        let job = FileCountJob::new(
            None,
            vec![
                ("tree".into(), CountStep::Known(3)),
                ("a".into(), CountStep::Walk(p(&["a"]))),
            ],
            Arc::default(),
        );
        let files: Vec<Option<u64>> = job.run().into_iter().map(|c| c.files).collect();
        assert_eq!(files, [Some(3), None]);
    }

    #[test]
    fn counting_stops_at_the_budget_and_never_enters_an_ignored_entry() {
        let fs = counted_disk();
        let go = AtomicBool::new(false);
        assert!(fs.user_mkdir(&p(&["a", ".git"])));
        assert!(fs.user_write(&p(&["a", ".git", "HEAD"]), b"ref"));
        let mut budget = COUNT_BUDGET;
        assert_eq!(
            count_files(|d| fs.list(d), p(&["a"]), &mut budget, &go),
            Some(2)
        );
        // One open for `a`, then `one.js`, `two.js` and `.git`; `HEAD` below `.git` was not
        // listed.
        assert_eq!(budget, COUNT_BUDGET - 4);
        let mut budget = 2;
        assert_eq!(
            count_files(|d| fs.list(d), p(&["a"]), &mut budget, &go),
            None
        );
        // A directory that is gone counts nothing and fails nothing.
        let mut budget = COUNT_BUDGET;
        assert_eq!(
            count_files(|d| fs.list(d), p(&["none"]), &mut budget, &go),
            Some(0)
        );
    }

    /// Security review L2: every listing costs as many as the directories it opens from the
    /// root, so a deep chain of empty directories ends at the budget, not at its bottom.
    #[test]
    fn a_deep_listing_pays_for_every_directory_on_its_way() {
        let fs = Arc::new(crate::memory::MemFs::new(true));
        let mut path = Vec::new();
        for level in 0..20 {
            path.push(format!("d{level}"));
            assert!(fs.user_mkdir(&path));
        }
        let go = AtomicBool::new(false);
        // Each of the 20 levels lists one directory entry, and level n opens n + 1 directories:
        // 20 entries and 210 opens in all.
        let mut budget = COUNT_BUDGET;
        assert_eq!(
            count_files(|d| fs.list(d), p(&["d0"]), &mut budget, &go),
            Some(0)
        );
        assert_eq!(COUNT_BUDGET - budget, 19 + 210);
        let mut budget = 100;
        assert_eq!(
            count_files(|d| fs.list(d), p(&["d0"]), &mut budget, &go),
            None
        );
        assert_eq!(budget, 0);
    }

    /// Security review L2: a count whose folder goes stops before its next listing.
    #[test]
    fn a_count_ends_when_its_folder_goes() {
        let fs = counted_disk();
        let mut stop = CountStop::default();
        let job = FileCountJob::new(
            Some(Arc::new(Arc::clone(&fs)) as Arc<dyn DirLister>),
            vec![
                ("tree".into(), CountStep::Known(4)),
                ("a".into(), CountStep::Walk(p(&["a"]))),
            ],
            stop.flag(),
        );
        // The folder moved: the job handed out before counts nothing more on the disk.
        stop.renew();
        let files: Vec<Option<u64>> = job.run().into_iter().map(|c| c.files).collect();
        assert_eq!(files, [Some(4), None]);
        // A new job of the folder runs, until the folder itself goes.
        let flag = stop.flag();
        assert!(!flag.load(Ordering::Relaxed));
        drop(stop);
        assert!(flag.load(Ordering::Relaxed));
    }

    /// Security review L1: the tree's count stops at its limit and at its budget of items
    /// visited, without collecting the subtree.
    #[test]
    fn the_tree_count_stops_at_its_limit_and_budget() {
        let mut t = Tree::new();
        t.insert(id(1), Node::dir(ROOT, "target"));
        t.insert(id(2), Node::dir(id(1), "debug"));
        for n in 0..10u8 {
            t.insert(id(10 + n), Node::file(id(2), format!("f{n}"), file(10 + n)));
        }
        assert_eq!(count_tree_files(&t, &id(1), 100, 100), Some(10));
        assert_eq!(count_tree_files(&t, &id(1), 3, 100), Some(3));
        // `debug` and three files visited, then the budget is gone.
        assert_eq!(count_tree_files(&t, &id(1), 100, 4), None);
        assert_eq!(count_tree_files(&t, &id(2), 100, 10), Some(10));
    }

    /// `web/` with `package.json`, `node_modules/left-pad/index.js` and `src/a.js`.
    fn project() -> Tree {
        let mut t = Tree::new();
        t.insert(id(1), Node::dir(ROOT, "web"));
        t.insert(id(2), Node::file(id(1), "package.json", file(2)));
        t.insert(id(3), Node::dir(id(1), "node_modules"));
        t.insert(id(4), Node::dir(id(3), "left-pad"));
        t.insert(id(5), Node::file(id(4), "index.js", file(5)));
        t.insert(id(6), Node::dir(id(1), "src"));
        t.insert(id(7), Node::file(id(6), "a.js", file(7)));
        t
    }

    #[test]
    fn only_clear_signals_count() {
        let base = Listing {
            name: "node_modules",
            parent_has_package_json: true,
            python_env: false,
            has_cachedir_tag: false,
        };
        assert_eq!(detect(base, || false), Some(GeneratedKind::NodeModules));
        // A `node_modules` without a manifest next to it is somebody's own directory.
        let alone = Listing {
            parent_has_package_json: false,
            ..base
        };
        assert_eq!(detect(alone, || panic!("no tag to read")), None);
        // Other names next to a manifest are not generated.
        let dist = Listing {
            name: "dist",
            ..base
        };
        assert_eq!(detect(dist, || false), None);
        let venv = Listing {
            name: ".venv",
            parent_has_package_json: false,
            python_env: true,
            has_cachedir_tag: false,
        };
        assert_eq!(detect(venv, || false), Some(GeneratedKind::PythonEnv));
        let target = Listing {
            name: "target",
            parent_has_package_json: false,
            python_env: false,
            has_cachedir_tag: true,
        };
        assert_eq!(detect(target, || true), Some(GeneratedKind::CacheTag));
        // A tag without the signature is no signal.
        assert_eq!(detect(target, || false), None);
        assert!(is_cachedir_tag(
            b"Signature: 8a477f597d28d172789f06886806bc55\n# created by cargo"
        ));
        assert!(!is_cachedir_tag(b"Signature: 0000"));
        assert!(!is_cachedir_tag(b""));
    }

    #[test]
    fn a_virtual_environment_needs_its_layout_and_nothing_of_a_project() {
        let venv = [
            ("pyvenv.cfg", false),
            ("bin", true),
            ("lib", true),
            ("include", true),
            (".gitignore", false),
        ];
        assert!(python_env(venv));
        // Windows names it `Scripts` and `Lib`.
        assert!(python_env([
            ("pyvenv.cfg", false),
            ("Scripts", true),
            ("Lib", true)
        ]));
        // `pyvenv.cfg` alone, or without `lib`, is no signal.
        assert!(!python_env([("pyvenv.cfg", false)]));
        assert!(!python_env([("pyvenv.cfg", false), ("bin", true)]));
        // `python -m venv .` in a project: its own sources sit next to `pyvenv.cfg`.
        let in_place = [
            ("pyvenv.cfg", false),
            ("bin", true),
            ("lib", true),
            ("main.py", false),
            ("README.md", false),
        ];
        assert!(!python_env(in_place));
        // A directory named `lib` file, not a directory, does not count.
        assert!(!python_env([
            ("pyvenv.cfg", false),
            ("bin", true),
            ("lib", false)
        ]));
    }

    #[test]
    fn the_rule_takes_the_directory_by_its_place_across_renames_and_case() {
        let tree = project();
        let rule = Excluded::of([&place(id(1), "node_modules")]);
        let want: BTreeSet<ItemId> = [id(3), id(4), id(5)].into();
        assert_eq!(excluded_items(&tree, &rule), want);
        // The project directory renamed: the place still names it.
        let mut renamed = tree.clone();
        renamed.insert(id(1), Node::dir(ROOT, "app"));
        assert_eq!(excluded_items(&renamed, &rule), want);
        let paths = rule.paths_in(&renamed);
        assert!(paths.covers(&["app".into(), "node_modules".into(), "x".into()]));
        assert!(!paths.covers(&["web".into(), "node_modules".into()]));
        // Another spelling on a disk that folds case is the same directory.
        assert!(rule.matches(&id(1), "Node_Modules"));
        assert!(paths.covers(&["APP".into(), "NODE_MODULES".into()]));
        // A sibling with a longer name is not below it.
        assert!(!paths.covers(&["app".into(), "node_modules2".into()]));
        assert!(!paths.covers(&["app".into()]));
        // Nothing excluded excludes nothing.
        assert!(excluded_items(&tree, &Excluded::none()).is_empty());
    }

    #[test]
    fn answers_move_findings_and_never_reach_unknown_places() {
        let mut ex = Exclusions::default();
        assert!(ex.note(
            place(id(1), "node_modules"),
            GeneratedKind::NodeModules,
            true
        ));
        assert!(ex.note(place(ROOT, "target"), GeneratedKind::CacheTag, false));
        // Found again: nothing changes.
        assert!(!ex.note(
            place(id(1), "node_modules"),
            GeneratedKind::NodeModules,
            true
        ));
        // Only the held finding is in the rule until the answer.
        assert!(ex.rule().matches(&id(1), "node_modules"));
        assert!(!ex.rule().matches(&ROOT, "target"));
        let nm = place(id(1), "node_modules").key();
        let target = place(ROOT, "target").key();
        let answered = ex.answer(&[nm.clone(), "made-up".into()], true, 7).unwrap();
        assert_eq!(answered.len(), 1);
        assert_eq!(ex.excluded.len(), 1);
        assert_eq!(ex.excluded[0].since_ms, 7);
        assert!(ex.rule().matches(&id(1), "node_modules"));
        let kept = ex.answer(&[target], false, 8).unwrap();
        assert_eq!(kept.len(), 1);
        assert!(ex.open.is_empty());
        assert!(ex.kept.contains(&place(ROOT, "target")));
        // A kept place is never asked about again.
        assert!(!ex.note(place(ROOT, "target"), GeneratedKind::CacheTag, false));
        // Taken back, the exclusion leaves the rule and is kept.
        assert!(ex.include("unknown").is_none());
        assert!(ex.include(&nm).is_some());
        assert!(!ex.rule().matches(&id(1), "node_modules"));
        assert!(ex.kept.contains(&place(id(1), "node_modules")));
    }

    #[test]
    fn rekeys_follow_the_parent_and_prune_drops_dangling_records() {
        let mut ex = Exclusions::default();
        ex.note(
            place(id(1), "node_modules"),
            GeneratedKind::NodeModules,
            true,
        );
        ex.answer(&[place(id(1), "node_modules").key()], true, 1)
            .unwrap();
        ex.note(place(id(2), ".venv"), GeneratedKind::PythonEnv, true);
        ex.kept.insert(place(id(1), "target"));
        ex.note(place(ROOT, "target"), GeneratedKind::CacheTag, true);
        ex.rekey(&id(1), id(9));
        assert_eq!(ex.excluded[0].place.parent, id(9));
        assert!(ex.kept.contains(&place(id(9), "target")));
        ex.prune(|i| *i == id(9));
        assert_eq!(ex.excluded.len(), 1);
        // An exclusion outlives its parent: it is the person's rule.
        ex.prune(|_| false);
        assert_eq!(ex.excluded.len(), 1);
        assert!(ex.kept.is_empty());
        // The open finding below the vanished id(2) is gone, the one at the root stays.
        assert_eq!(ex.open.len(), 1);
        assert_eq!(ex.open[0].place.parent, ROOT);
        ex.forget_open(&place(ROOT, "target"));
        assert!(ex.open.is_empty());
        assert!(!ex.is_empty());
    }

    #[test]
    fn an_exclusion_keeps_its_last_path_and_binds_to_a_directory_made_again_there() {
        let tree = project();
        let mut ex = Exclusions::default();
        ex.note(
            place(id(1), "node_modules"),
            GeneratedKind::NodeModules,
            false,
        );
        ex.answer(&[place(id(1), "node_modules").key()], true, 1)
            .unwrap();
        let yes = |_: &[String], _: GeneratedKind| true;
        let no = |_: &[String], _: GeneratedKind| false;
        let gone = |_: &[String]| false;
        ex.refresh_paths(&tree, |i| tree.contains(i), |_| None, yes, gone, 1);
        assert_eq!(ex.excluded[0].path, p(&["web", "node_modules"]));
        // Another device deleted `web/`: no tree holds it, the last path stands in.
        let empty = Tree::new();
        let paths = ex.rule().paths_in(&empty);
        assert!(paths.covers(&p(&["web", "node_modules", "x"])));
        ex.refresh_paths(&empty, |_| false, |_| None, yes, gone, 2);
        assert_eq!(ex.excluded[0].path, p(&["web", "node_modules"]));
        assert_eq!(ex.excluded[0].dangling_since, None, "still generated there");
        // A directory made at that place that is no generated one is not bound.
        let mut again = Tree::new();
        again.insert(id(40), Node::dir(ROOT, "web"));
        ex.refresh_paths(
            &again,
            |i| again.contains(i),
            |path| again.lookup(path),
            no,
            gone,
            3,
        );
        assert_eq!(ex.excluded[0].place.parent, id(1));
        assert_eq!(ex.excluded[0].dangling_since, Some(3));
        // Still nothing generated there a month on: the rule goes.
        let later = 3 + DANGLING_MS;
        ex.refresh_paths(
            &again,
            |i| again.contains(i),
            |path| again.lookup(path),
            no,
            gone,
            later,
        );
        assert!(ex.excluded.is_empty());
    }

    /// Security re-check M-new-1: what another device's delete of the project left here keeps
    /// its exclusion as long as the directory is there, however long that is.
    #[test]
    fn a_left_over_directory_keeps_its_exclusion_past_the_time() {
        let mut ex = Exclusions::default();
        ex.note(
            place(id(1), "node_modules"),
            GeneratedKind::NodeModules,
            false,
        );
        ex.answer(&[place(id(1), "node_modules").key()], true, 1)
            .unwrap();
        let tree = project();
        let no = |_: &[String], _: GeneratedKind| false;
        let there = |_: &[String]| true;
        ex.refresh_paths(&tree, |i| tree.contains(i), |_| None, no, there, 1);
        let empty = Tree::new();
        for at in [2, 2 + DANGLING_MS, 2 + 10 * DANGLING_MS] {
            ex.refresh_paths(&empty, |_| false, |_| None, no, there, at);
            assert_eq!(ex.excluded.len(), 1);
            assert_eq!(ex.excluded[0].dangling_since, None);
        }
    }

    #[test]
    fn a_project_made_again_with_its_packages_binds_the_exclusion() {
        let mut ex = Exclusions::default();
        ex.note(
            place(id(1), "node_modules"),
            GeneratedKind::NodeModules,
            false,
        );
        ex.answer(&[place(id(1), "node_modules").key()], true, 1)
            .unwrap();
        let tree = project();
        let yes = |_: &[String], _: GeneratedKind| true;
        let gone = |_: &[String]| false;
        ex.refresh_paths(&tree, |i| tree.contains(i), |_| None, yes, gone, 1);
        let mut again = Tree::new();
        again.insert(id(40), Node::dir(ROOT, "web"));
        ex.refresh_paths(
            &again,
            |i| again.contains(i),
            |path| again.lookup(path),
            yes,
            gone,
            2,
        );
        assert_eq!(ex.excluded[0].place.parent, id(40));
        assert!(ex.rule().matches(&id(40), "node_modules"));
    }

    /// The project came back under a new item without its `package.json`, and the directory is
    /// still on the disk: the plan must leave it out as the scan does.
    #[test]
    fn a_left_over_directory_binds_to_its_project_made_again_without_a_signal() {
        let mut ex = Exclusions::default();
        ex.note(
            place(id(1), "node_modules"),
            GeneratedKind::NodeModules,
            false,
        );
        ex.answer(&[place(id(1), "node_modules").key()], true, 1)
            .unwrap();
        let tree = project();
        let no = |_: &[String], _: GeneratedKind| false;
        let there = |_: &[String]| true;
        ex.refresh_paths(&tree, |i| tree.contains(i), |_| None, no, there, 1);
        let mut again = Tree::new();
        again.insert(id(40), Node::dir(ROOT, "web"));
        ex.refresh_paths(
            &again,
            |i| again.contains(i),
            |path| again.lookup(path),
            no,
            there,
            2,
        );
        assert!(ex.rule().matches(&id(40), "node_modules"));
    }

    #[test]
    fn an_exclusion_covers_both_places_while_its_directory_is_renamed() {
        let mut ex = Exclusions::default();
        ex.note(
            place(id(1), "node_modules"),
            GeneratedKind::NodeModules,
            false,
        );
        ex.answer(&[place(id(1), "node_modules").key()], true, 1)
            .unwrap();
        ex.excluded[0].path = p(&["web", "node_modules"]);
        let covers = |ex: &Exclusions, dir: &str| {
            ex.rule()
                .paths_in(&Tree::new())
                .covers(&p(&[dir, "node_modules", "x"]))
        };
        // A new spelling alone makes no second one.
        ex.follow(&p(&["web"]), &p(&["WEB"]));
        assert_eq!(ex.excluded.len(), 1);
        assert_eq!(ex.excluded[0].path, p(&["WEB", "node_modules"]));
        // Twice, as after a crash between the two steps.
        for _ in 0..2 {
            ex.follow(&p(&["WEB"]), &p(&["web 2"]));
            assert_eq!(ex.excluded.len(), 2);
            assert!(covers(&ex, "web") && covers(&ex, "web 2"));
        }
        let mut renamed = ex.clone();
        renamed.drop_below(&p(&["web"]));
        assert_eq!(renamed.excluded.len(), 1);
        assert!(!covers(&renamed, "web") && covers(&renamed, "web 2"));
        // The rename failed: only the old place is left.
        ex.drop_below(&p(&["web 2"]));
        assert_eq!(ex.excluded.len(), 1);
        assert!(covers(&ex, "web") && !covers(&ex, "web 2"));
        // Without a twin the person's rule stays.
        ex.drop_below(&p(&["web"]));
        assert_eq!(ex.excluded.len(), 1);
    }

    #[test]
    fn a_full_list_leaves_the_finding_open_and_never_takes_it_as_kept() {
        let mut ex = Exclusions::default();
        for i in 0..MAX_EXCLUDED {
            ex.excluded.push(Exclusion {
                place: place(ROOT, &format!("t{i}")),
                kind: GeneratedKind::CacheTag,
                since_ms: 0,
                path: Vec::new(),
                above: Vec::new(),
                dir_id: Some(u128::MAX - 7),
                dangling_since: None,
                notice: false,
            });
        }
        ex.note(place(ROOT, "one-more"), GeneratedKind::CacheTag, true);
        let key = place(ROOT, "one-more").key();
        assert_eq!(
            ex.answer(std::slice::from_ref(&key), true, 5),
            Err(ExclusionsFull)
        );
        assert_eq!(ex.open.len(), 1);
        assert!(ex.kept.is_empty());
        assert_eq!(ex.excluded.len(), MAX_EXCLUDED);
        // Keeping it still works.
        assert_eq!(ex.answer(&[key], false, 6).map(|a| a.len()), Ok(1));
        assert!(ex.kept.contains(&place(ROOT, "one-more")));
    }

    #[test]
    fn kept_places_are_bounded() {
        let mut ex = Exclusions::default();
        for i in 0..(MAX_KEPT + 3) {
            ex.note(place(ROOT, &format!("k{i}")), GeneratedKind::CacheTag, true);
            ex.answer(&[place(ROOT, &format!("k{i}")).key()], false, 0)
                .unwrap();
        }
        assert_eq!(ex.kept.len(), MAX_KEPT);
    }

    #[test]
    fn a_rekeyed_rule_also_names_the_new_parent() {
        let rule = Excluded::of([&place(id(1), "node_modules")]);
        let joined = rule.rekeyed([(id(1), id(9))]);
        assert!(joined.matches(&id(9), "node_modules"));
        assert!(joined.matches(&id(1), "node_modules"));
        assert!(!rule.matches(&id(9), "node_modules"));
    }

    #[test]
    fn covers_reads_each_component_once_and_still_folds_case() {
        let mut paths = ExcludedPaths::default();
        paths.push(p(&["web", "node_modules"]));
        paths.push(p(&["web", "target"]));
        paths.push(p(&["other"]));
        assert!(paths.covers(&p(&["WEB", "Target", "debug"])));
        assert!(!paths.covers(&p(&["WEB", "src"])));
        assert!(!ExcludedPaths::default().covers(&p(&["web"])));
    }

    #[test]
    fn open_findings_are_bounded() {
        let mut ex = Exclusions::default();
        for i in 0..(MAX_OPEN + 5) {
            ex.note(place(ROOT, &format!("t{i}")), GeneratedKind::CacheTag, true);
        }
        assert_eq!(ex.open.len(), MAX_OPEN);
    }

    #[test]
    fn stored_metadata_without_exclusions_loads() {
        let ex: Exclusions = serde_json::from_str("{}").unwrap();
        assert!(ex.is_empty());
        let round: Exclusions = serde_json::from_str(
            &serde_json::to_string(&Exclusions {
                excluded: vec![Exclusion {
                    place: place(id(3), "node_modules"),
                    kind: GeneratedKind::NodeModules,
                    since_ms: 5,
                    path: p(&["web", "node_modules"]),
                    above: Vec::new(),
                    dir_id: Some(u128::MAX - 7),
                    dangling_since: None,
                    notice: false,
                }],
                ..Exclusions::default()
            })
            .unwrap(),
        )
        .unwrap();
        assert_eq!(round.excluded.len(), 1);
    }
}
