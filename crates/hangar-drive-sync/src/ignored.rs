//! Entries of a tree that this device ignores, and how they stay out of every disk operation
//! without being dropped from the server's tree.
//!
//! The rule itself is [`hangar_drive_protocol::name::is_ignored`]: the built-in ignore list,
//! the reserved directory at the root and the Git directory [`GIT_DIR`] at every depth. The
//! scan never adds such an entry to the local tree, and the executor never writes one.
//!
//! A tree from the server can still hold them: a device of version 0.1.0 synced `.git`, so its
//! commits carry the repository, and the synced tree of a device that ran that version holds it
//! as well. Their absence from the scan must never read as a local delete, because a device of
//! version 0.1.0 would carry that delete out and remove its real `.git`. So the planner takes
//! the ignored entries of the synced tree as present and unchanged ([`with_ignored_of`]): the
//! merged tree keeps the server's version of them, the commit carries them over as they are,
//! and the executor leaves them alone ([`ignored_items`] goes into its skip set). They leave the
//! tree only with a directory above them that the person deletes, which is a delete of
//! everything below it on every device (ADR 0001, amendment "Git repositories are never
//! synced").
//!
//! [`GIT_DIR`]: hangar_drive_protocol::name::GIT_DIR

use std::collections::BTreeSet;

use hangar_drive_protocol::ids::ItemId;
use hangar_drive_protocol::name::is_ignored;

use crate::tree::{Node, Tree, ROOT};

fn ignored_node(node: &Node) -> bool {
    is_ignored(&node.name, node.parent == ROOT)
}

/// Every item of `tree` with an ignored name, and everything below it.
pub fn ignored_items(tree: &Tree) -> BTreeSet<ItemId> {
    let mut out = BTreeSet::new();
    for (id, node) in tree.iter() {
        if ignored_node(node) && !out.contains(id) {
            out.extend(tree.subtree(id));
        }
    }
    out
}

/// `tree` without its ignored entries ([`ignored_items`]): what the version history and the
/// views show.
pub fn without_ignored(tree: &Tree) -> Tree {
    let ignored = ignored_items(tree);
    if ignored.is_empty() {
        return tree.clone();
    }
    Tree::from_nodes(
        tree.iter()
            .filter(|(id, _)| !ignored.contains(id))
            .map(|(id, n)| (*id, n.clone())),
    )
}

/// Removes the ignored entries of `tree` in place.
pub fn remove_ignored(tree: &mut Tree) {
    for id in ignored_items(tree) {
        tree.remove(&id);
    }
}

/// Whether two trees hold the same items once their ignored entries are left out.
pub fn same_without_ignored(a: &Tree, b: &Tree) -> bool {
    let (skip_a, skip_b) = (ignored_items(a), ignored_items(b));
    a.iter()
        .filter(|(id, _)| !skip_a.contains(id))
        .eq(b.iter().filter(|(id, _)| !skip_b.contains(id)))
}

/// `local` with the ignored subtrees of `base` put back, each whole and as `base` holds it,
/// where `local` still holds the directory above it (or it lies at the root). An ignored
/// subtree whose directory is gone from `local` stays out: deleting the directory deletes
/// everything below it. An item `local` holds already is never replaced.
pub fn with_ignored_of(local: &Tree, base: &Tree) -> Tree {
    let ignored = ignored_items(base);
    if ignored.is_empty() {
        return local.clone();
    }
    let mut out = local.clone();
    for id in &ignored {
        let Some(node) = base.get(id) else {
            continue;
        };
        // Only the topmost ignored entry of a chain; the subtree brings the rest.
        let topmost = node.parent == ROOT || !ignored.contains(&node.parent);
        if !topmost || out.contains(id) {
            continue;
        }
        let parent_held = node.parent == ROOT || out.get(&node.parent).is_some_and(Node::is_dir);
        if !parent_held {
            continue;
        }
        for sub in base.subtree(id) {
            if out.contains(&sub) {
                continue;
            }
            if let Some(n) = base.get(&sub) {
                out.insert(sub, n.clone());
            }
        }
    }
    out
}

/// `target` with its own ignored entries replaced by those of `current` (the server's tree),
/// for a tree a person's action publishes (a restore, an undo): an old version of `.git` never
/// comes back through the history, and the one on the server is never dropped by it.
pub fn carry_ignored(target: &Tree, current: &Tree) -> Tree {
    let mut out = target.clone();
    remove_ignored(&mut out);
    with_ignored_of(&out, current)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tree::tests::{file, id};

    /// `repo/` with `repo/.git/config`, `repo/.git/hooks/pre-commit`, `repo/a.txt`, and a
    /// `.git` file (a worktree pointer) at the root.
    fn repo() -> Tree {
        let mut t = Tree::new();
        t.insert(id(1), Node::dir(ROOT, "repo"));
        t.insert(id(2), Node::dir(id(1), ".git"));
        t.insert(id(3), Node::file(id(2), "config", file(3)));
        t.insert(id(4), Node::dir(id(2), "hooks"));
        t.insert(id(5), Node::file(id(4), "pre-commit", file(5)));
        t.insert(id(6), Node::file(id(1), "a.txt", file(6)));
        t.insert(id(7), Node::file(ROOT, ".GIT", file(7)));
        t
    }

    #[test]
    fn ignored_items_are_the_git_entries_with_everything_below() {
        let t = repo();
        let got = ignored_items(&t);
        let want: BTreeSet<ItemId> = [id(2), id(3), id(4), id(5), id(7)].into();
        assert_eq!(got, want);
        let shown = without_ignored(&t);
        let ids: Vec<ItemId> = shown.ids().copied().collect();
        assert_eq!(ids, vec![id(1), id(6)]);
        let mut stripped = t.clone();
        remove_ignored(&mut stripped);
        assert!(same_without_ignored(&stripped, &t));
        assert!(same_without_ignored(&t, &shown));
    }

    #[test]
    fn same_without_ignored_still_sees_other_changes() {
        let a = repo();
        let mut b = repo();
        b.insert(id(3), Node::file(id(2), "config", file(30)));
        assert!(same_without_ignored(&a, &b));
        b.insert(id(6), Node::file(id(1), "a.txt", file(60)));
        assert!(!same_without_ignored(&a, &b));
    }

    #[test]
    fn the_scan_view_gets_the_git_entries_of_the_base_back_where_their_directory_is() {
        let base = repo();
        // The scan: everything but the ignored entries.
        let local = without_ignored(&base);
        let back = with_ignored_of(&local, &base);
        assert_eq!(
            back.iter().collect::<Vec<_>>(),
            base.iter().collect::<Vec<_>>()
        );
        // The person deleted `repo/`: its `.git` goes with it, the root `.GIT` stays.
        let mut gone = local.clone();
        gone.remove(&id(6));
        gone.remove(&id(1));
        let back = with_ignored_of(&gone, &base);
        let ids: Vec<ItemId> = back.ids().copied().collect();
        assert_eq!(ids, vec![id(7)]);
        // An item the disk holds is never replaced by the base's version.
        let mut moved = local.clone();
        moved.insert(id(7), Node::file(id(1), "renamed", file(70)));
        let back = with_ignored_of(&moved, &base);
        assert_eq!(back.get(&id(7)).map(|n| n.name.as_str()), Some("renamed"));
    }

    #[test]
    fn a_published_restore_keeps_the_current_git_entries_and_drops_old_ones() {
        let current = repo();
        let mut old = repo();
        old.insert(id(3), Node::file(id(2), "config", file(33)));
        old.insert(id(8), Node::file(id(2), "ORIG_HEAD", file(8)));
        old.remove(&id(5));
        let out = carry_ignored(&old, &current);
        assert_eq!(
            out.iter().collect::<Vec<_>>(),
            current.iter().collect::<Vec<_>>()
        );
        // A restore to a state without `repo/` brings no `.git` below it.
        let mut before = Tree::new();
        before.insert(id(9), Node::file(ROOT, "b.txt", file(9)));
        let out = carry_ignored(&before, &current);
        let ids: BTreeSet<ItemId> = out.ids().copied().collect();
        assert_eq!(ids, [id(7), id(9)].into());
    }
}
