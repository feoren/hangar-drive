//! Identifying the entries a scan's walk found (ADR 0001, amendment "large folders planned in
//! steps"): which item each entry is (moved, the item at its path, a new one) and which files
//! need hashing.
//!
//! A function of copies of the folder's trees and the walk's entries and nothing else, so the
//! engine runs it on a thread of its own ([`crate::plan_job::Job`]) while the engine thread
//! answers commands, and takes the result while the folder's state is still the one it was made
//! from. At 184,000 files it took 0.5 to 1.3 s in one piece on the engine thread. What needs the
//! file system, the index or the folder's state as it is now stays on the engine thread
//! ([`crate::folder`]): the check of a file ID found at two paths before, the store's look at
//! the chunk lists of changed files and the noting of generated directories after.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, VecDeque};

use hangar_drive_protocol::ids::{Generation, ItemId};

use crate::chunker::{HashJob, PartialHash};
use crate::exclusions::{ExcludedPaths, GeneratedKind, Place};
use crate::ports::{EntryType, HoldReason, Stat, TransferGate};
use crate::tree::{ContentKey, FileVersion, NameIndex, Node, Tree, ROOT};
use sha2::{Digest, Sha256};

/// Everything the identification reads. Borrowed where it runs on the engine thread, owned
/// (`'static`) where it runs on a thread of its own.
#[derive(Debug, Clone)]
pub struct IdentifyRequest<'a> {
    /// The local tree: the disk at the last scan.
    pub local: Cow<'a, Tree>,
    /// The merge base.
    pub synced: Cow<'a, Tree>,
    /// The tree of the verified server head.
    pub remote: Cow<'a, Tree>,
    /// The file ID of each item at the last scan.
    pub file_ids: Cow<'a, BTreeMap<ItemId, u128>>,
    /// The chunks of files hashed part way so far.
    pub partial_hashes: Cow<'a, BTreeMap<Vec<String>, PartialHash>>,
    /// Contents an upload could not seal: hashed again.
    pub rehash: Cow<'a, BTreeSet<ContentKey>>,
    /// The entries of the walk, held directories left out and stale hard links dropped; in any
    /// order.
    pub found: Vec<(Vec<String>, Stat)>,
    /// The generated directories the walk found, by path, and whether each waits for its
    /// answer.
    pub generated: Vec<(Vec<String>, GeneratedKind, bool)>,
    /// Files that waited since an earlier scan; hashed first.
    pub waited: BTreeSet<Vec<String>>,
    /// Whether the folder leaves anything out: then an excluded directory moved with the
    /// directory above it leaves the scan.
    pub excludes: bool,
    /// The excluded places and the findings held for their answer.
    pub places: Vec<Place>,
    /// The excluded directories at their paths in the local tree.
    pub excluded_paths: ExcludedPaths,
    /// The file system's modification time tolerance.
    pub tolerance: i64,
    /// The writable generation the hashes use.
    pub newest: Generation,
    /// Why large files wait right now, if they do.
    pub hold: Option<HoldReason>,
    /// Where the IDs of new items come from ([`ScanIds`]).
    pub seed: [u8; 32],
    /// The items the last scan held at the place of an entry that never syncs
    /// ([`crate::rebuild::Built::occupied`]).
    pub held: BTreeSet<ItemId>,
    /// Per found path the names of held items under which this disk finds the same entry: on a
    /// disk that does not tell case apart, a held `d` may come back as `D`.
    pub spellings: BTreeMap<Vec<String>, Vec<String>>,
}

/// What the identification found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Identified {
    /// The items, with path and metadata, in the order of their paths (shorter first).
    pub items: Vec<(ItemId, Vec<String>, Stat)>,
    /// The item at each path.
    pub by_path: BTreeMap<Vec<String>, ItemId>,
    /// The generated directories found, by the item that holds each, to note.
    pub notes: Vec<(Place, GeneratedKind, bool)>,
    /// The files to hash.
    pub jobs: Vec<HashJob>,
    /// Per job: its item, the version the local tree knows and the metadata found.
    pub job_items: Vec<(ItemId, Option<FileVersion>, Stat)>,
    /// Per job: the content of the previous version (or, for a join, of the remote file at
    /// the path) to compare with, before the index tells whether its chunk list is of an older
    /// generation; `None` for a job that compares with nothing.
    pub before: Vec<Option<ContentKey>>,
    /// Per job: whether the budget may leave it for the next scan.
    pub deferrable: Vec<bool>,
    /// The known versions of files not hashed.
    pub versions: BTreeMap<ItemId, FileVersion>,
    /// New files held back while large transfers wait.
    pub deferred: BTreeMap<Vec<String>, Stat>,
    /// Known files held back while large transfers wait, to look at again.
    pub recheck: BTreeSet<Vec<String>>,
    /// Why each held back file waits.
    pub held_up: BTreeMap<Vec<String>, HoldReason>,
    /// The jobs in the order to hash them.
    pub queue: VecDeque<usize>,
    /// The bytes left to hash.
    pub left: u64,
}

/// The IDs of a scan's new items: a prefix of 64 bits stretched from the scan's random seed, then
/// a counter of 32 bits, then 32 bits stretched from the seed and the counter.
///
/// The prefix and the counter keep one scan's new items next to each other and in the order
/// they are made in the index, whose rows are kept in the order of their item IDs: the end of a
/// scan stores them in pieces ([`crate::rebuild::Built::ahead`]), and a piece of IDs spread at
/// random touched a page of the index per row, 300 to 470 ms a piece of 4,096 while uploads ran
/// (own measurement, `docs/wiki/raw/2026-12-03-stepwise-planning-measurement.md`). The last 32
/// bits keep one ID from telling the next (security review of the stepwise planning, N3). All
/// 64 lower bits stretched from the seed would scatter the pieces again: 274 ms a piece of 4,096
/// at 184,000 items on an idle disk against 8 ms
/// (`measure_the_whole_tree_steps_of_a_large_first_sync` in `tests/perf_paths.rs`). Two scans
/// (of this device or another) share a prefix with a chance of 2^-64; an ID is never the root,
/// and one a tree holds already is skipped.
struct ScanIds {
    seed: [u8; 32],
    prefix: [u8; 8],
    counter: u64,
}

/// Separates the prefix and the lower halves from every other use of a seed.
const SCAN_ID_LABEL: &[u8] = b"hangar-drive/v1/scan-item-ids";

impl ScanIds {
    fn new(seed: [u8; 32]) -> Self {
        let digest: [u8; 32] = Sha256::new()
            .chain_update(SCAN_ID_LABEL)
            .chain_update(seed)
            .finalize()
            .into();
        let mut prefix = [0u8; 8];
        prefix.copy_from_slice(&digest[..8]);
        Self {
            seed,
            prefix,
            counter: 0,
        }
    }

    /// The lower half of the `counter`th ID: the counter's lower 32 bits, which keep the order,
    /// and 32 bits stretched from the seed like the prefix, which no other ID of the scan tells.
    fn lower(&self, counter: u64) -> [u8; 8] {
        let digest: [u8; 32] = Sha256::new()
            .chain_update(SCAN_ID_LABEL)
            .chain_update(self.seed)
            .chain_update(counter.to_be_bytes())
            .finalize()
            .into();
        let mut lower = [0u8; 8];
        // A folder holds at most 2^20 items (`codec::MAX_TREE_ITEMS`); a scan that made 2^32
        // would only lose the order past them, since the stretched bits come from the whole
        // counter.
        lower[..4].copy_from_slice(&(counter as u32).to_be_bytes());
        lower[4..].copy_from_slice(&digest[..4]);
        lower
    }

    fn next(&mut self) -> ItemId {
        loop {
            self.counter = self.counter.wrapping_add(1);
            let mut bytes = [0u8; 16];
            bytes[..8].copy_from_slice(&self.prefix);
            bytes[8..].copy_from_slice(&self.lower(self.counter));
            let id = ItemId::from_bytes(bytes);
            if id != ROOT {
                return id;
            }
        }
    }
}

/// What the disk surely held of `item`, whose row in the index says `version`, for a scan that
/// cannot read the file now. A row the server has as well and the synced tree does not may have
/// been stored right before a write that never landed (a crash in between): then it is the
/// version of the synced tree, or `None` where that has none. Kept as it was, the row counted as
/// synced, and whatever the disk really held went out over the other device's version without a
/// conflict copy (fault simulation with an excluded directory, seed 3522). A mistake costs
/// at most a spare conflict copy: a write over what the disk really has is refused until a scan
/// has read it.
pub fn landed_version(
    item: &ItemId,
    version: FileVersion,
    synced: &Tree,
    remote: &Tree,
) -> Option<FileVersion> {
    let of = |tree: &Tree| tree.get(item).and_then(|n| n.kind.file()).copied();
    let base = of(synced);
    if of(remote) == Some(version) {
        base
    } else {
        Some(version)
    }
}

/// Identifies the entries of `request` ([`IdentifyRequest`]).
pub fn identify(request: IdentifyRequest<'_>) -> Identified {
    let IdentifyRequest {
        local,
        synced,
        remote,
        file_ids,
        partial_hashes,
        rehash,
        mut found,
        generated,
        waited,
        excludes,
        places,
        excluded_paths,
        tolerance,
        newest,
        hold,
        seed,
        held,
        spellings,
    } = request;
    let (local, synced, remote) = (local.as_ref(), synced.as_ref(), remote.as_ref());
    let mut ids = ScanIds::new(seed);
    found.sort_by(|a, b| a.0.len().cmp(&b.0.len()).then(a.0.cmp(&b.0)));
    let local_index = NameIndex::new(local);
    let remote_index = std::cell::OnceCell::new();

    // An item known by its file ID is a move to its new path, unless the old path still holds
    // the same file ID (a second hard link).
    //
    // An item the synced tree holds and the local tree lost counts as well: a scan that read
    // the folder while the person moved an entry saw it at neither place and took it as
    // deleted (the delete waits for its delay). Found again under its file ID, it is the same
    // item moved; before, it became a delete plus a new item, so every other device downloaded
    // it again, held it twice until the delete went out and then put the old one in its
    // recycle bin (fault simulation, seed 58). A file counts only with the size and
    // modification time of its synced version, which a move keeps: a file ID the file system
    // gave to a new file after the delete (ADR 0001, section 7, "File IDs on Unix") does not
    // take over the old item's history.
    let lost_node = |item: &ItemId| -> Option<&Node> {
        if local.contains(item) {
            None
        } else {
            synced.get(item)
        }
    };
    // Lost items first, so an item of the local tree wins a file ID both hold: one the file
    // system gave again to a file that came in after the loss is that file's, not the lost
    // item's (map order by item ID would otherwise decide).
    let by_file_id: BTreeMap<u128, ItemId> = file_ids
        .iter()
        .filter(|(item, _)| lost_node(item).is_some())
        .chain(file_ids.iter().filter(|(item, _)| local.contains(item)))
        .map(|(item, id)| (*id, *item))
        .collect();
    let found_ids: BTreeMap<&[String], Option<u128>> = found
        .iter()
        .map(|(p, s)| (p.as_slice(), s.file_id))
        .collect();
    let mut claimed: BTreeSet<ItemId> = BTreeSet::new();
    let mut by_path: BTreeMap<Vec<String>, ItemId> = BTreeMap::new();
    let mut items: Vec<(ItemId, Vec<String>, Stat)> = Vec::with_capacity(found.len());
    // Per found entry: the item it moved from, the item of its ID.
    let mut by_ids: Vec<(Option<ItemId>, Option<ItemId>)> = Vec::with_capacity(found.len());
    for (path, stat) in &found {
        let is_dir = stat.kind == EntryType::Directory;
        let same_kind = |id: &ItemId| match (local.get(id), lost_node(id)) {
            (Some(n), _) => n.is_dir() == is_dir,
            (None, Some(n)) => match n.kind.file() {
                None => is_dir,
                Some(v) => {
                    !is_dir
                        && v.size == stat.size
                        && (v.mtime_ms - stat.mtime_ms).abs() <= tolerance
                }
            },
            (None, None) => false,
        };
        let by_id = stat
            .file_id
            .and_then(|f| by_file_id.get(&f))
            .copied()
            .filter(same_kind);
        let moved = by_id.filter(|x| {
            let old = local.path(x).unwrap_or_default();
            old != *path && found_ids.get(old.as_slice()).copied().flatten() != stat.file_id
        });
        by_ids.push((moved, by_id));
    }
    // Moves claim their items first, before any entry takes one by its path: a file renamed
    // with a new file written under its old name (how many editors keep a backup) is the item
    // moved plus a new item, whichever name comes first in the walk. Taken in path order, the
    // old name took the item by its path when it came first, and the moved file became a new
    // item: against the rule above, and together with a lost reply the next merge held the
    // moved content twice (fault simulation, seed 79).
    let mut chosen: Vec<Option<ItemId>> = Vec::with_capacity(found.len());
    for (moved, _) in &by_ids {
        let take = moved.filter(|id| claimed.insert(*id));
        chosen.push(take);
    }
    // The item at an entry's path, as the item of the directory above it has it: below a
    // directory that moved, the local tree still knows the entries at their old path. One made
    // again under its name there (packages installed anew, a file an editor replaced on saving)
    // has another file ID and was a new item before, next to the old one whose delete waits, so
    // it became a conflict copy. `relocated` are those directories by their new path; a
    // directory comes before what it holds.
    let mut relocated: BTreeMap<&[String], ItemId> = BTreeMap::new();
    // Per found entry: the item at its path, whether that is below a moved directory or a held
    // item back under another spelling, the item of its ID.
    type Candidates = (Option<ItemId>, bool, Option<ItemId>);
    let mut candidates: Vec<Candidates> = Vec::with_capacity(found.len());
    for ((path, stat), (pick, (_, by_id))) in found.iter().zip(chosen.iter().zip(&by_ids)) {
        let is_dir = stat.kind == EntryType::Directory;
        let same_kind = |id: &ItemId| local.get(id).is_some_and(|n| n.is_dir() == is_dir);
        let below_moved = path
            .split_last()
            .and_then(|(name, parent)| local_index.child(relocated.get(parent)?, name))
            .filter(same_kind)
            .filter(|id| !claimed.contains(id));
        let at_path = below_moved.or_else(|| local_index.lookup_exact(path).filter(same_kind));
        // A held item back under another spelling of its name is that item, renamed. Taken as
        // a new one, it left the held one behind as deleted on every device.
        let back = spellings
            .get(path)
            .filter(|_| at_path.is_none())
            .zip(path.split_last())
            .and_then(|(names, (_, dir))| {
                let parent = if dir.is_empty() {
                    ROOT
                } else {
                    (relocated.get(dir).copied()).or_else(|| local_index.lookup_exact(dir))?
                };
                names.iter().find_map(|name| {
                    let mut other = dir.to_vec();
                    other.push(name.clone());
                    local_index
                        .child_exact(&parent, name)
                        .filter(|_| !found_ids.contains_key(other.as_slice()))
                })
            })
            .filter(|id| held.contains(id) && same_kind(id) && !claimed.contains(id));
        // What lies below it is known at its old path, as below a moved directory.
        let elsewhere = below_moved.or(back);
        if is_dir {
            if let Some(item) = pick.or(elsewhere) {
                relocated.insert(path, item);
            }
        }
        candidates.push((at_path.or(back), elsewhere.is_some(), *by_id));
    }
    drop(relocated);
    // Then an entry that its path and its file ID both name: the path lookup falls back to the
    // comparison key, so on a disk that tells case or normalization apart a new name (`é.txt`
    // in NFD next to the synced one in NFC) took the synced item when it came first in the
    // walk, and the synced file became a new item (fault simulation, seed 1098).
    for (pick, (at_path, _, by_id)) in chosen.iter_mut().zip(&candidates) {
        if pick.is_none() && at_path.is_some() && at_path == by_id {
            *pick = at_path.filter(|id| claimed.insert(*id));
        }
    }
    // Then what lies below a moved directory, before an entry at the old path takes the item: a
    // new project under the old name holds the same names.
    for (pick, (at_path, below_moved, _)) in chosen.iter_mut().zip(&candidates) {
        if pick.is_none() && *below_moved {
            *pick = at_path.filter(|id| claimed.insert(*id));
        }
    }
    for ((path, stat), (pick, (at_path, _, by_id))) in
        found.iter().zip(chosen.into_iter().zip(&candidates))
    {
        let item = match pick.or_else(|| {
            [*at_path, *by_id]
                .into_iter()
                .flatten()
                .find(|id| claimed.insert(*id))
        }) {
            Some(id) => id,
            None => loop {
                // Never an ID the scan gave already, nor one of the trees: a new item.
                let id = ids.next();
                if !local.contains(&id)
                    && !synced.contains(&id)
                    && !remote.contains(&id)
                    && claimed.insert(id)
                {
                    break id;
                }
            },
        };
        by_path.insert(path.clone(), item);
        items.push((item, path.clone(), *stat));
    }
    drop(found_ids);
    drop(found);
    // An excluded directory whose directory above was renamed in this scan is at a new path the
    // walk did not know: it leaves the scan now, before anything is hashed.
    if excludes {
        let dirs_at: BTreeMap<ItemId, &Vec<String>> = items
            .iter()
            .filter(|(_, _, stat)| stat.kind == EntryType::Directory)
            .map(|(item, path, _)| (*item, path))
            .collect();
        let mut moved = ExcludedPaths::default();
        for place in &places {
            let Some(parent) = dirs_at.get(&place.parent) else {
                continue;
            };
            let mut path = (*parent).clone();
            path.push(place.name.clone());
            if !excluded_paths.covers(&path) {
                moved.push(path);
            }
        }
        if !moved.is_empty() {
            items.retain(|(_, path, _)| !moved.covers(path));
            by_path.retain(|path, _| !moved.covers(path));
        }
    }
    // The findings of the walk, by the item that holds each.
    let mut notes = Vec::new();
    let mut unanswered = ExcludedPaths::default();
    for (path, kind, mut held) in generated {
        let Some((name, parent_path)) = path.split_last() else {
            continue;
        };
        let parent = if parent_path.is_empty() {
            Some(ROOT)
        } else {
            by_path.get(parent_path).copied()
        };
        if let Some(parent) = parent {
            // The walk knows a directory without a known file ID only by its path. Where the
            // item there moved away and this one is new, the answer read for it belongs to the
            // moved one: the new directory waits for its own.
            let new = parent != ROOT && !local.contains(&parent) && !synced.contains(&parent);
            if !held && new && local_index.lookup_exact(parent_path).is_some() {
                held = true;
                unanswered.push(path.clone());
            }
            let place = Place {
                parent,
                name: name.clone(),
            };
            notes.push((place, kind, held));
        }
    }
    if !unanswered.is_empty() {
        items.retain(|(_, path, _)| !unanswered.covers(path));
        by_path.retain(|path, _| !unanswered.covers(path));
    }

    // Which files need hashing. An unchanged file whose chunks an upload could not seal
    // ([`crate::folder::FolderSync`]'s rehash set) is hashed again under the newest generation.
    // Large files wait for upload while the device's conditions ask for it: not hashed, the
    // known version (or none) stays meanwhile, and the next scan asks again. A hash that
    // started already goes on, as does one the synced or remote tree needs (leaving it out
    // would read as a local delete).
    let mut held_up = BTreeMap::new();
    let mut deferred = BTreeMap::new();
    let mut recheck = BTreeSet::new();
    let mut jobs = Vec::new();
    let mut job_items = Vec::new();
    let mut before_of: Vec<Option<ContentKey>> = Vec::new();
    let mut versions: BTreeMap<ItemId, FileVersion> = BTreeMap::new();
    // Per job: whether the budget may leave it for the next scan. A file the local tree knows
    // keeps its known version meanwhile; a new file stays out of the tree, which only delays
    // its upload. A file the synced or the remote tree knows (by item or, for a join, by path)
    // is always hashed: leaving it out would read as a local delete.
    let mut deferrable: Vec<bool> = Vec::new();
    for (item, path, stat) in &items {
        if stat.kind != EntryType::File {
            continue;
        }
        let prev = local.get(item).and_then(|n| n.kind.file()).copied();
        // A remote file at the same path does not keep a new file from waiting: the remote tree
        // may be older than the next pull, so `apply_plan` leaves every remote item at a
        // waiting path alone until the file is hashed (security review of the budget, H1).
        let may_wait = prev.is_some() || (!synced.contains(item) && !remote.contains(item));
        let same_id = file_ids.get(item).copied() == stat.file_id
            || stat.file_id.is_none()
            || !file_ids.contains_key(item);
        if let Some(v) = prev {
            if v.size == stat.size && (v.mtime_ms - stat.mtime_ms).abs() <= tolerance && same_id {
                if !rehash.contains(&v.content) {
                    versions.insert(*item, v);
                    continue;
                }
                jobs.push(HashJob {
                    path: path.clone(),
                    generation: newest,
                    compare: None,
                    pausable: may_wait,
                    resume: partial_hashes.get(path).cloned(),
                    plain_sha256: false,
                });
                job_items.push((*item, prev, *stat));
                before_of.push(None);
                deferrable.push(may_wait);
                continue;
            }
        }
        if let Some(reason) = TransferGate::holds(hold, stat.size) {
            if may_wait && !partial_hashes.contains_key(path) {
                if let Some(v) = prev.and_then(|v| landed_version(item, v, synced, remote)) {
                    versions.insert(*item, v);
                    recheck.insert(path.clone());
                } else {
                    deferred.insert(path.clone(), *stat);
                }
                held_up.insert(path.clone(), reason);
                continue;
            }
        }
        // A changed file, or a join, is always hashed under the newest generation: its chunk
        // IDs go to the server, and under an older generation a removed device could check
        // guesses of the new content against them (security review "chunk IDs of new content
        // under a generation a removed device knows"). Whether the content is still the
        // previous version's (or the remote file's) is told locally from the same read, under
        // that version's generation, once the index named it ([`Identified::before`]); those
        // IDs are never sent.
        let before = prev.map(|v| v.content).or_else(|| {
            // A join: the remote item at the same path.
            remote_index
                .get_or_init(|| NameIndex::new(remote))
                .lookup_exact(path)
                .and_then(|r| remote.get(&r))
                .and_then(|n| n.kind.file())
                .map(|v| v.content)
        });
        jobs.push(HashJob {
            path: path.clone(),
            generation: newest,
            compare: None,
            pausable: may_wait,
            resume: partial_hashes.get(path).cloned(),
            plain_sha256: false,
        });
        job_items.push((*item, prev, *stat));
        // A content an upload could not seal is hashed anew, not matched again.
        before_of.push(before.filter(|c| !rehash.contains(c)));
        deferrable.push(may_wait);
    }

    // Files that waited since an earlier scan go first: in path order a folder that keeps
    // changing (a log, a database) would fill the first batch, the only one a spent budget
    // still hashes, in every scan, and the files that wait would starve (LOW 3).
    let mut queue: VecDeque<usize> = (0..jobs.len()).collect();
    if !waited.is_empty() {
        queue
            .make_contiguous()
            .sort_by_key(|i| !waited.contains(&jobs[*i].path));
    }
    let left = job_items
        .iter()
        .fold(0u64, |sum, (_, _, stat)| sum.saturating_add(stat.size));
    Identified {
        items,
        by_path,
        notes,
        jobs,
        job_items,
        before: before_of,
        deferrable,
        versions,
        deferred,
        recheck,
        held_up,
        queue,
        left,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stat(kind: EntryType, size: u64, file_id: u128) -> Stat {
        Stat {
            kind,
            size,
            mtime_ms: 1_000,
            file_id: Some(file_id),
            executable: false,
        }
    }

    fn path(parts: &[&str]) -> Vec<String> {
        parts.iter().map(|s| (*s).to_owned()).collect()
    }

    fn request<'a>(local: &'a Tree, found: Vec<(Vec<String>, Stat)>) -> IdentifyRequest<'a> {
        IdentifyRequest {
            local: Cow::Borrowed(local),
            synced: Cow::Owned(Tree::new()),
            remote: Cow::Owned(Tree::new()),
            file_ids: Cow::Owned(BTreeMap::new()),
            partial_hashes: Cow::Owned(BTreeMap::new()),
            rehash: Cow::Owned(BTreeSet::new()),
            found,
            generated: Vec::new(),
            waited: BTreeSet::new(),
            excludes: false,
            places: Vec::new(),
            excluded_paths: ExcludedPaths::default(),
            tolerance: 0,
            newest: Generation(1),
            hold: None,
            seed: [7; 32],
            held: BTreeSet::new(),
            spellings: BTreeMap::new(),
        }
    }

    /// The same entries in any order are the same items, and every new file is a job.
    #[test]
    fn the_order_of_the_walk_does_not_change_the_items() {
        let local = Tree::new();
        let found = vec![
            (path(&["b"]), stat(EntryType::Directory, 0, 1)),
            (path(&["b", "x.txt"]), stat(EntryType::File, 3, 2)),
            (path(&["a.txt"]), stat(EntryType::File, 5, 3)),
        ];
        let mut reversed = found.clone();
        reversed.reverse();
        let one = identify(request(&local, found));
        let other = identify(request(&local, reversed));
        assert_eq!(one, other);
        assert_eq!(one.jobs.len(), 2);
        assert_eq!(one.left, 8);
        let ids: BTreeSet<ItemId> = one.items.iter().map(|(id, _, _)| *id).collect();
        assert_eq!(ids.len(), 3, "every entry is an item of its own");
        assert!(!ids.contains(&ROOT));
    }

    /// The new items of a scan share a prefix of their own per seed and come in the order they
    /// are made, so they are next to each other in the index; the last 32 bits of each ID are
    /// stretched from the seed and its number, so one ID does not tell the next (security
    /// review of the stepwise planning, N3). Distinct, never the root.
    #[test]
    fn a_scans_new_ids_share_a_prefix_and_end_in_bits_no_other_id_tells() {
        let seed = [1; 32];
        let mut one = ScanIds::new(seed);
        let first: Vec<ItemId> = (0..1000).map(|_| one.next()).collect();
        assert!(
            first.windows(2).all(|w| w[0] < w[1]),
            "in the order they are made"
        );
        assert!(first
            .iter()
            .all(|id| id.as_bytes()[..8] == first[0].as_bytes()[..8] && *id != ROOT));
        for (n, id) in (1u64..).zip(&first[..3]) {
            let digest: [u8; 32] = Sha256::new()
                .chain_update(SCAN_ID_LABEL)
                .chain_update(seed)
                .chain_update(n.to_be_bytes())
                .finalize()
                .into();
            assert_eq!(id.as_bytes()[8..12], (n as u32).to_be_bytes(), "ID {n}");
            assert_eq!(id.as_bytes()[12..], digest[..4], "ID {n}");
        }
        let tails: BTreeSet<[u8; 4]> = first
            .iter()
            .map(|id| id.as_bytes()[12..].try_into().unwrap_or_default())
            .collect();
        assert!(tails.len() > 990, "the last bits are not a counter");
        let mut other = ScanIds::new([2; 32]);
        assert_ne!(other.next().as_bytes()[..8], first[0].as_bytes()[..8]);
    }
}
