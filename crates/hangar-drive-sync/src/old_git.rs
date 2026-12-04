//! The `.git` entries devices of version 0.1.0 left in a folder's tree on the server, and how a
//! person removes them (ADR 0001, amendment "removing old Git data").
//!
//! Version 0.1.0 synced `.git` like any directory. Newer versions never sync or touch it
//! ([`crate::ignored`]): they carry the old entries over in every commit so that a device still
//! on 0.1.0 does not read their absence as a delete. So the entries stay on the server, count
//! toward the quota and the tree limit, and no window shows them.
//!
//! The server sees no names (end-to-end encryption), so only a device can find them. Removing
//! them is a person's decision, never automatic: it is an ordinary commit of the server's tree
//! without them ([`without_old_git`]), and their old versions expire with the retention like
//! every replaced version. Devices of version 0.2 or newer leave their real `.git` alone when the
//! entries go, because the executor never touches an ignored entry; a device still on 0.1.0
//! would carry the delete out on its disk, which is why the question warns about it and the
//! operator's minimum app version keeps such devices away.

use std::collections::BTreeSet;

use hangar_drive_protocol::ids::ItemId;
use hangar_drive_protocol::name::is_git_dir;

use crate::tree::{NodeKind, Tree};

/// How much the old `.git` entries of a tree hold.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct OldGit {
    /// Their files.
    pub files: u64,
    /// The sum of their files' sizes: an upper bound of what the server frees once their
    /// versions expire, since another file of the account may share their content.
    pub bytes: u64,
}

impl OldGit {
    /// Whether the tree holds none.
    pub fn is_empty(&self) -> bool {
        self.files == 0 && self.bytes == 0
    }
}

/// Every item of `tree` on or below a Git directory, at any depth.
pub fn old_git_items(tree: &Tree) -> BTreeSet<ItemId> {
    let mut out = BTreeSet::new();
    for (id, node) in tree.iter() {
        if is_git_dir(&node.name) && !out.contains(id) {
            out.extend(tree.subtree(id));
        }
    }
    out
}

/// The files and bytes of the old `.git` entries of `tree`.
pub fn old_git_stats(tree: &Tree) -> OldGit {
    let items = old_git_items(tree);
    let mut stats = OldGit::default();
    for id in &items {
        if let Some(NodeKind::File(version)) = tree.get(id).map(|n| &n.kind) {
            stats.files = stats.files.saturating_add(1);
            stats.bytes = stats.bytes.saturating_add(version.size);
        }
    }
    stats
}

/// `tree` without its old `.git` entries.
pub fn without_old_git(tree: &Tree) -> Tree {
    crate::ignored::without_items(tree, &old_git_items(tree))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tree::{ContentKey, FileVersion, Node, ROOT};

    fn id(n: u8) -> ItemId {
        ItemId::from_bytes([n; 16])
    }

    fn file(parent: ItemId, name: &str, size: u64) -> Node {
        Node::file(
            parent,
            name,
            FileVersion {
                size,
                mtime_ms: 0,
                executable: false,
                content: ContentKey([size as u8; 32]),
            },
        )
    }

    /// `a/.git/config`, `a/.git/hooks/pre-commit`, `a/x.txt`, `b/.GIT/HEAD` (a case variant),
    /// `c/.gitignore`.
    fn tree() -> Tree {
        Tree::from_nodes([
            (id(1), Node::dir(ROOT, "a")),
            (id(2), Node::dir(id(1), ".git")),
            (id(3), file(id(2), "config", 100)),
            (id(4), Node::dir(id(2), "hooks")),
            (id(5), file(id(4), "pre-commit", 20)),
            (id(6), file(id(1), "x.txt", 7)),
            (id(7), Node::dir(ROOT, "b")),
            (id(8), Node::dir(id(7), ".GIT")),
            (id(9), file(id(8), "HEAD", 3)),
            (id(10), Node::dir(ROOT, "c")),
            (id(11), file(id(10), ".gitignore", 5)),
        ])
    }

    #[test]
    fn finds_every_git_directory_with_everything_below_it() {
        let items = old_git_items(&tree());
        let expected: BTreeSet<ItemId> = [2, 3, 4, 5, 8, 9].into_iter().map(id).collect();
        assert_eq!(items, expected);
        assert_eq!(
            old_git_stats(&tree()),
            OldGit {
                files: 3,
                bytes: 123
            }
        );
    }

    #[test]
    fn the_tree_without_them_keeps_every_other_entry() {
        let rest = without_old_git(&tree());
        let ids: BTreeSet<ItemId> = rest.ids().copied().collect();
        let expected: BTreeSet<ItemId> = [1, 6, 7, 10, 11].into_iter().map(id).collect();
        assert_eq!(ids, expected);
        assert!(old_git_stats(&rest).is_empty());
    }

    #[test]
    fn a_tree_without_git_has_nothing_to_remove() {
        let plain = Tree::from_nodes([(id(1), Node::dir(ROOT, "a")), (id(2), file(id(1), "x", 4))]);
        assert!(old_git_items(&plain).is_empty());
        assert!(old_git_stats(&plain).is_empty());
        assert_eq!(without_old_git(&plain), plain);
    }
}
