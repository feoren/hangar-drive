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
    // A directory that could not be read keeps what the index knew below it, as it is.
    if !unreadable.is_empty() {
        let local_index = NameIndex::new(&local);
        for dir in &unreadable {
            if let Some(dir_id) = local_index.lookup(dir) {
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
                        if let Some(f) = old_ids.get(&id) {
                            file_ids.insert(id, *f);
                        }
                    }
                }
            }
        }
    }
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
    Built {
        local,
        file_ids,
        file_ids_changed,
        ahead,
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
