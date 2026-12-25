//! The new local tree at the end of a scan, built off the engine thread (ADR 0001, amendment
//! "large folders planned in steps").
//!
//! The end of a scan of 184,000 new files changed every item of the local tree and stored them
//! in one transaction: about 1 s on the engine thread. The tree is built here from a copy of the
//! old one and the scan's items, on a thread of its own ([`crate::plan_job::Job`]). The new items
//! that may be stored ahead ([`Built::ahead`]) the engine then writes to the index in short
//! transactions across rounds, before it takes the new tree; the rest goes with the save after
//! the scan as before.
//!
//! Stored ahead are only rows a crash may leave in the index on their own: new items whose
//! directory is in the stored tree or stored ahead before them (parents first), and whose name
//! no item of the old tree holds in that directory, by a key that folds case and normalization.
//! The index after any piece is the old tree plus new leaves and subtrees: no item without its
//! directory, no two items of one name in a directory. The full scan after a restart takes it
//! as the disk at the last scan, as any stored local tree.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use hangar_drive_protocol::ids::ItemId;
use hangar_drive_protocol::name::comparison_key;

use crate::ports::{EntryType, Stat};
use crate::tree::{FileVersion, NameIndex, Node, NodeKind, Tree, ROOT};

/// Everything the new local tree is built from.
#[derive(Debug, Clone)]
pub struct BuildRequest<'a> {
    /// The old local tree, changed into the new one.
    pub local: Tree,
    /// The merge base.
    pub synced: Cow<'a, Tree>,
    /// The file ID of each item at the last scan.
    pub file_ids: Cow<'a, BTreeMap<ItemId, u128>>,
    /// The items the scan found, parents first.
    pub items: Vec<(ItemId, Vec<String>, Stat)>,
    /// The item at each path.
    pub by_path: BTreeMap<Vec<String>, ItemId>,
    /// The version of each file of the new tree.
    pub versions: BTreeMap<ItemId, FileVersion>,
    /// The file IDs the hashes read, which win over the walk's.
    pub hashed_ids: BTreeMap<ItemId, u128>,
    /// Directories that could not be read: what the old tree knew below them stays.
    pub unreadable: Vec<Vec<String>>,
    /// Places where an entry that never syncs (a link, a cloud placeholder, a system file) is
    /// now: a synced item at such a place is held there with everything below it.
    pub occupied: Vec<Occupied>,
    /// The items the last scan held so: below a directory that cannot be read now they still
    /// are.
    pub held_before: BTreeSet<ItemId>,
    /// Files of the old tree that may never have landed on the disk: their row went to the
    /// index right before the write, and a crash came in between. Below an unreadable directory
    /// they count as the merge base has them, or not at all.
    pub unlanded: BTreeSet<ItemId>,
    /// Whether to name the new items that may be stored ahead ([`Built::ahead`]).
    pub ahead: bool,
    /// Items never stored ahead: the files that look encrypted, whose verdict the folder's
    /// metadata stores only with the save after the scan. A row of such a file stored ahead
    /// would be in the index without it after a crash, and the scan after the restart, which
    /// hashes only what changed since, would take the file as known and let it go out
    /// (security review of the stepwise planning, M2).
    pub held_back: BTreeSet<ItemId>,
}

/// A place where the scan found an entry that never syncs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Occupied {
    /// Its path.
    pub path: Vec<String>,
    /// Other spellings of its name under which this disk finds the same entry, as far as an
    /// item has them: a link `D` stands where the directory `d` was on a disk that does not
    /// tell case apart.
    pub spellings: Vec<String>,
}

/// The new local tree.
#[derive(Debug, Clone)]
pub struct Built {
    /// The tree; its changed rows ([`Tree::take_delta`]) leave out those of [`Self::ahead`].
    pub local: Tree,
    /// The file ID of each item.
    pub file_ids: BTreeMap<ItemId, u128>,
    /// The file IDs to store, `None` to delete; without those of [`Self::ahead`].
    pub file_ids_changed: Vec<(ItemId, Option<u128>)>,
    /// New items that may be stored before the tree is taken, parents first, with their file
    /// IDs (module docs).
    pub ahead: Vec<(ItemId, Node, Option<u128>)>,
    /// The items of the tree held at an occupied place, with everything below them.
    pub occupied: BTreeSet<ItemId>,
}

/// Builds the new local tree of `request`.
pub fn build(request: BuildRequest<'_>) -> Built {
    let BuildRequest {
        mut local,
        synced,
        file_ids: old_ids,
        items,
        by_path,
        versions,
        hashed_ids,
        unreadable,
        occupied,
        held_before,
        unlanded,
        ahead,
        held_back,
    } = request;
    // The new tree, as the changes against the old one: what the scan found keeps its node
    // where nothing changed, so a pass over a large folder compares its items instead of
    // building a second tree of them. `present` holds the items of the new tree, in the order
    // the scan found them (parents first).
    let mut present: HashSet<ItemId> = HashSet::with_capacity(items.len());
    let mut changed: Vec<(ItemId, Node)> = Vec::new();
    let mut file_ids = BTreeMap::new();
    for (item, path, stat) in &items {
        let Some((name, parent_path)) = path.split_last() else {
            continue;
        };
        let parent = if parent_path.is_empty() {
            ROOT
        } else {
            match by_path.get(parent_path) {
                Some(p) => *p,
                None => continue,
            }
        };
        let old = local.get(item);
        let conflict_of = old.and_then(|n| n.conflict_of);
        let kind = if stat.kind == EntryType::Directory {
            NodeKind::Directory
        } else {
            match versions.get(item) {
                Some(v) => NodeKind::File(*v),
                None => continue,
            }
        };
        if parent != ROOT && !present.contains(&parent) {
            continue;
        }
        present.insert(*item);
        let same = old.is_some_and(|n| {
            n.parent == parent && n.name == *name && n.kind == kind && n.conflict_of == conflict_of
        });
        if !same {
            changed.push((
                *item,
                Node {
                    parent,
                    name: name.clone(),
                    kind,
                    conflict_of,
                },
            ));
        }
        // The new ID of a replaced file counts as known only once its content was read. Noted
        // while the read waited (a locked file, a scan cut short), it made a file of the same
        // size and time pass as unchanged for good.
        let unread = (stat.kind == EntryType::File && stat.file_id.is_some())
            .then(|| old_ids.get(item).copied())
            .flatten();
        if let Some(f) = hashed_ids.get(item).copied().or(unread).or(stat.file_id) {
            file_ids.insert(*item, f);
        }
    }
    let mut still_held = BTreeSet::new();
    // A directory that could not be read keeps what the index knew below it, as it is.
    if !unreadable.is_empty() {
        let local_index = NameIndex::new(&local);
        for dir in &unreadable {
            // By the item the scan found there first: the directory above it may have been
            // renamed, so the old tree knows it at another path.
            if let Some(dir_id) = by_path
                .get(dir)
                .copied()
                .or_else(|| local_index.lookup(dir))
            {
                for id in local.subtree(&dir_id) {
                    if id == dir_id || present.contains(&id) {
                        continue;
                    }
                    if let Some(node) = local.get(&id) {
                        if unlanded.contains(&id) {
                            let Some(base) = synced.get(&id).filter(|b| !b.is_dir()) else {
                                continue;
                            };
                            let mut node = node.clone();
                            node.kind = base.kind;
                            changed.push((id, node));
                        }
                        present.insert(id);
                        if held_before.contains(&id) {
                            still_held.insert(id);
                        }
                        if let Some(f) = old_ids.get(&id) {
                            file_ids.insert(id, *f);
                        }
                    }
                }
            }
        }
    }
    let tops = if occupied.is_empty() {
        Vec::new()
    } else {
        Keeper {
            local: &local,
            synced: &synced,
            old_ids: &old_ids,
            present: &mut present,
            changed: &mut changed,
            file_ids: &mut file_ids,
        }
        .keep(&by_path, &occupied)
    };
    // Only a tree with nothing unsaved is the stored one the rows ahead are added to.
    let ahead = if ahead && !local.has_unsaved() {
        stored_ahead(&local, &changed, &file_ids, &held_back)
    } else {
        Vec::new()
    };
    let gone: Vec<ItemId> = local
        .ids()
        .filter(|id| !present.contains(*id))
        .copied()
        .collect();
    for id in gone {
        local.remove(&id);
    }
    for (id, node) in changed {
        local.insert(id, node);
    }
    local.mark_saved(ahead.iter().map(|(id, _, _)| id));
    // A synced item this scan did not find keeps its file ID while its delete waits, so the next
    // scan still knows it when it turns up at another place, unless an entry found now holds
    // that ID.
    let taken: BTreeSet<u128> = file_ids.values().copied().collect();
    for (id, f) in old_ids.iter() {
        if !present.contains(id) && synced.contains(id) && !taken.contains(f) {
            file_ids.insert(*id, *f);
        }
    }
    let stored: HashSet<ItemId> = ahead.iter().map(|(id, _, _)| *id).collect();
    let mut file_ids_changed = Vec::new();
    for (id, f) in &file_ids {
        if old_ids.get(id) != Some(f) && !stored.contains(id) {
            file_ids_changed.push((*id, Some(*f)));
        }
    }
    for id in old_ids.keys() {
        if !file_ids.contains_key(id) {
            file_ids_changed.push((*id, None));
        }
    }
    let occupied = tops
        .iter()
        .flat_map(|top| local.subtree(top))
        .chain(still_held)
        .collect();
    Built {
        local,
        file_ids,
        file_ids_changed,
        ahead,
        occupied,
    }
}

/// Adds to the new tree what the merge base knows at the occupied places: the entry there is not
/// gone, it cannot be synced for now.
struct Keeper<'a> {
    local: &'a Tree,
    synced: &'a Tree,
    old_ids: &'a BTreeMap<ItemId, u128>,
    present: &'a mut HashSet<ItemId>,
    changed: &'a mut Vec<(ItemId, Node)>,
    file_ids: &'a mut BTreeMap<ItemId, u128>,
}

impl Keeper<'_> {
    /// Keeps the items at the `occupied` places and returns the topmost of each.
    fn keep(
        &mut self,
        by_path: &BTreeMap<Vec<String>, ItemId>,
        occupied: &[Occupied],
    ) -> Vec<ItemId> {
        let (local, synced) = (self.local, self.synced);
        let local_index = NameIndex::new(local);
        let synced_index = NameIndex::new(synced);
        let mut tops = Vec::new();
        for place in occupied {
            let Some((name, parent_path)) = place.path.split_last() else {
                continue;
            };
            // By the item of the directory above, which may have been renamed in this very scan.
            let parent = if parent_path.is_empty() {
                Some(ROOT)
            } else {
                by_path.get(parent_path).copied()
            };
            let Some(parent) = parent else {
                continue;
            };
            let names: Vec<&String> = std::iter::once(name).chain(&place.spellings).collect();
            // A directory this scan did not list was taken from the index with what an earlier
            // scan kept in it.
            let mut path = place.path.clone();
            let carried = names.iter().find_map(|name| {
                path.pop();
                path.push((*name).clone());
                by_path.get(&path).copied()
            });
            if let Some(top) = carried {
                tops.push(top);
                continue;
            }
            // What the scan found elsewhere moved there, and what is missing below it was
            // deleted: only an item found nowhere is held. The old tree goes first; it may hold
            // a directory the base does not know yet with items of the base moved into it.
            let kept = names
                .iter()
                .filter_map(|name| local_index.child_exact(&parent, name))
                .find(|top| self.keep_known(top))
                .or_else(|| {
                    // One the old tree lost already, whose delete still waits, comes back.
                    names
                        .iter()
                        .filter_map(|name| synced_index.child_exact(&parent, name))
                        .find(|top| self.keep_lost(top))
                });
            tops.extend(kept);
        }
        tops
    }

    /// Keeps what the old tree holds of the base at and below `top`, with the directories on
    /// the way there; returns whether there is anything. New items nobody else has stay out:
    /// nothing tells what became of them.
    fn keep_known(&mut self, top: &ItemId) -> bool {
        let local = self.local;
        let mut below = Vec::new();
        let mut open = vec![*top];
        while let Some(id) = open.pop() {
            if !self.present.contains(&id) {
                below.push(id);
                open.extend(local.children(&id));
            }
        }
        // Children come after their directory, so from the end each one is settled first.
        let mut needed: HashSet<ItemId> = HashSet::new();
        for id in below.iter().rev() {
            if self.synced.contains(id) || needed.contains(id) {
                needed.insert(*id);
                if id != top {
                    needed.extend(local.get(id).map(|n| n.parent));
                }
            }
        }
        below.retain(|id| needed.contains(id));
        for id in &below {
            self.take(id);
        }
        for id in &below {
            self.keep_lost_below(id);
        }
        !below.is_empty()
    }

    /// Keeps `top` of the base, which the old tree lost, with what it lost below it.
    fn keep_lost(&mut self, top: &ItemId) -> bool {
        if self.present.contains(top) || self.local.contains(top) {
            return false;
        }
        let Some(node) = self.synced.get(top) else {
            return false;
        };
        self.changed.push((*top, node.clone()));
        self.take(top);
        self.keep_lost_below(top);
        true
    }

    /// Keeps what the base holds below `dir`, a kept item, and the old tree lost: a program that
    /// takes a directory over may remove its files one by one before the link is there.
    fn keep_lost_below(&mut self, dir: &ItemId) {
        let (local, synced) = (self.local, self.synced);
        let mut open = vec![*dir];
        while let Some(parent) = open.pop() {
            let mut names: HashSet<&str> = local
                .children(&parent)
                .filter(|id| self.present.contains(*id))
                .filter_map(|id| local.get(id))
                .map(|n| n.name.as_str())
                .collect();
            for id in synced.children(&parent) {
                let Some(node) = synced.get(id) else {
                    continue;
                };
                if self.present.contains(id)
                    || local.contains(id)
                    || !names.insert(node.name.as_str())
                {
                    continue;
                }
                self.changed.push((*id, node.clone()));
                self.take(id);
                open.push(*id);
            }
        }
    }

    fn take(&mut self, id: &ItemId) {
        self.present.insert(*id);
        if let Some(f) = self.old_ids.get(id) {
            self.file_ids.insert(*id, *f);
        }
    }
}

/// A name's key for the check against the old tree: its comparison key without case, so names
/// that one file system takes for one never meet in a directory of the stored tree.
fn loose_key(name: &str) -> String {
    comparison_key(name).to_lowercase()
}

/// The new items of `changed` that may be stored ahead of the tree (module docs), in order.
fn stored_ahead(
    old: &Tree,
    changed: &[(ItemId, Node)],
    file_ids: &BTreeMap<ItemId, u128>,
    held_back: &BTreeSet<ItemId>,
) -> Vec<(ItemId, Node, Option<u128>)> {
    let mut fresh: HashSet<ItemId> = HashSet::new();
    let mut names: HashMap<ItemId, HashSet<String>> = HashMap::new();
    let mut out = Vec::new();
    for (id, node) in changed {
        if old.contains(id) || held_back.contains(id) {
            continue;
        }
        let fits = if fresh.contains(&node.parent) {
            true
        } else if node.parent == ROOT || old.contains(&node.parent) {
            let held = names.entry(node.parent).or_insert_with(|| {
                old.children(&node.parent)
                    .filter_map(|c| old.get(c))
                    .map(|n| loose_key(&n.name))
                    .collect()
            });
            !held.contains(&loose_key(&node.name))
        } else {
            false
        };
        if fits {
            fresh.insert(*id);
            out.push((*id, node.clone(), file_ids.get(id).copied()));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(n: u8) -> ItemId {
        ItemId::from_bytes([n; 16])
    }

    fn stat(kind: EntryType) -> Stat {
        Stat {
            kind,
            size: 1,
            mtime_ms: 5,
            file_id: None,
            executable: false,
        }
    }

    fn version() -> FileVersion {
        FileVersion {
            size: 1,
            mtime_ms: 5,
            executable: false,
            content: crate::tree::ContentKey([3; 32]),
        }
    }

    fn path(parts: &[&str]) -> Vec<String> {
        parts.iter().map(|s| (*s).to_owned()).collect()
    }

    /// A new item stored ahead never sits next to an old item of the same name (folded) or
    /// below a directory not stored: the index after any piece is a valid tree.
    #[test]
    fn only_new_items_that_fit_the_stored_tree_go_ahead() {
        // Old: `A.txt` (moved to `b.txt` by the scan) and directory `d`.
        let old = Tree::from_nodes([
            (id(1), Node::file(ROOT, "A.txt", version())),
            (id(2), Node::dir(ROOT, "d")),
        ]);
        let items = vec![
            (id(2), path(&["d"]), stat(EntryType::Directory)),
            (id(1), path(&["b.txt"]), stat(EntryType::File)),
            (id(3), path(&["a.txt"]), stat(EntryType::File)),
            (id(4), path(&["n"]), stat(EntryType::Directory)),
            (id(5), path(&["d", "x.txt"]), stat(EntryType::File)),
            (id(6), path(&["n", "y.txt"]), stat(EntryType::File)),
        ];
        let by_path = items.iter().map(|(i, p, _)| (p.clone(), *i)).collect();
        let versions = [id(1), id(3), id(5), id(6)]
            .into_iter()
            .map(|i| (i, version()))
            .collect();
        let built = build(BuildRequest {
            local: old.clone(),
            synced: Cow::Owned(Tree::new()),
            file_ids: Cow::Owned(BTreeMap::new()),
            items,
            by_path,
            versions,
            hashed_ids: BTreeMap::new(),
            unreadable: Vec::new(),
            occupied: Vec::new(),
            held_before: BTreeSet::new(),
            unlanded: BTreeSet::new(),
            ahead: true,
            held_back: BTreeSet::new(),
        });
        let ahead: Vec<ItemId> = built.ahead.iter().map(|(i, _, _)| *i).collect();
        assert_eq!(
            ahead,
            vec![id(4), id(5), id(6)],
            "`a.txt` meets the old `A.txt`"
        );
        let mut local = built.local;
        let delta = local.take_delta();
        let rest: BTreeSet<ItemId> = delta.upsert.iter().map(|(i, _)| *i).collect();
        assert_eq!(
            rest,
            [id(1), id(3)].into_iter().collect(),
            "the rest goes after"
        );
        assert_eq!(local.len(), 6);
    }

    /// A new file held back (it looks encrypted) is never stored ahead: it goes with the save
    /// after the scan, which stores its verdict with it (security review of the stepwise
    /// planning, M2). Its neighbours go ahead as before.
    #[test]
    fn a_held_back_file_waits_for_the_save_after_the_scan() {
        let items = vec![
            (id(4), path(&["n"]), stat(EntryType::Directory)),
            (id(5), path(&["n", "a.docx.locked"]), stat(EntryType::File)),
            (id(6), path(&["n", "y.txt"]), stat(EntryType::File)),
        ];
        let by_path = items.iter().map(|(i, p, _)| (p.clone(), *i)).collect();
        let versions = [id(5), id(6)].into_iter().map(|i| (i, version())).collect();
        let built = build(BuildRequest {
            local: Tree::new(),
            synced: Cow::Owned(Tree::new()),
            file_ids: Cow::Owned(BTreeMap::new()),
            items,
            by_path,
            versions,
            hashed_ids: BTreeMap::new(),
            unreadable: Vec::new(),
            occupied: Vec::new(),
            held_before: BTreeSet::new(),
            unlanded: BTreeSet::new(),
            ahead: true,
            held_back: [id(5)].into_iter().collect(),
        });
        let ahead: Vec<ItemId> = built.ahead.iter().map(|(i, _, _)| *i).collect();
        assert_eq!(ahead, vec![id(4), id(6)]);
        let mut local = built.local;
        let rest: Vec<ItemId> = local.take_delta().upsert.iter().map(|(i, _)| *i).collect();
        assert_eq!(rest, vec![id(5)], "the held back file goes after");
    }
}
