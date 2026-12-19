//! Entries of a tree that this device ignores, and how they stay out of every disk operation
//! without being dropped from the server's tree.
//!
//! The rule itself is [`hangar_drive_protocol::name::is_ignored`]: the built-in ignore list,
//! the reserved directory [`RESERVED_ROOT_DIR`] and the Git directory [`GIT_DIR`], both at every
//! depth. The scan never adds such an entry to the local tree, and the executor never writes one.
//!
//! A tree from the server can still hold them: a device of version 0.1.0 synced `.git`, so its
//! commits carry the repository, and the synced tree of a device that ran that version holds it
//! as well. Devices before version 0.3.0 synced a `.hangar-drive` below the root (the data of an
//! earlier sync root inside the folder) in the same way. Their absence from the scan must never
//! read as a local delete, because an older device would carry that delete out and remove its
//! real `.git`, or the files of that folder on the server. So the planner takes
//! the ignored entries of the synced tree as present and unchanged ([`with_ignored_of`]): the
//! merged tree keeps the server's version of them, the commit carries them over as they are,
//! and the executor leaves them alone ([`ignored_items`] goes into its skip set). They leave the
//! tree only with a directory above them that the person deletes, which is a delete of
//! everything below it on every device (ADR 0001, amendment "Git repositories are never
//! synced").
//!
//! A directory this device excludes from the folder ([`crate::exclusions`], a generated
//! `node_modules` and the like) is an ignored entry in exactly the same way: every function
//! here takes the folder's rule ([`Excluded`]) next to the built-in list. So is an entry the
//! folder's ignore file matches ([`crate::ignore_file`]), found by its path from the root down,
//! and an entry off the list of the folder's profile ([`crate::profiled`], ADR 0003, section 6).
//! A move off that list is no move into an ignored entry here ([`leaving_for_ignored`]): no
//! honest device makes one, so the entry stays on this disk and the apply names it as "cannot
//! sync" instead.
//!
//! [`GIT_DIR`]: hangar_drive_protocol::name::GIT_DIR
//! [`RESERVED_ROOT_DIR`]: hangar_drive_protocol::name::RESERVED_ROOT_DIR

use std::collections::BTreeSet;

use hangar_drive_protocol::ids::ItemId;
use hangar_drive_protocol::name::{is_git_dir, is_ignored, is_reserved_dir};
use hangar_drive_protocol::profile::FolderProfile;

use crate::exclusions::Excluded;
use crate::ignore_file::ignored_tops;
use crate::tree::{Node, Tree, ROOT};

/// Whether `node` is ignored by its own name or place: the ignore list or an excluded
/// directory (the ignore file and the profile are matched by path, see [`ignored_items`]).
pub(crate) fn ignored_node(node: &Node, rule: &Excluded) -> bool {
    is_ignored(&node.name, node.parent == ROOT) || rule.matches(&node.parent, &node.name)
}

/// The topmost items of `tree` the folder's ignore file matches; below an entry ignored for
/// another reason the walk does not go, since everything there is ignored already.
fn file_tops(tree: &Tree, rule: &Excluded) -> Vec<ItemId> {
    match rule.file() {
        Some(file) => ignored_tops(tree, file, |node| ignored_node(node, rule)),
        None => Vec::new(),
    }
}

/// Every item of `tree` with an ignored name, at an excluded place or matched by the ignore
/// file, and everything below it.
pub fn ignored_items(tree: &Tree, rule: &Excluded) -> BTreeSet<ItemId> {
    let mut out = BTreeSet::new();
    for (id, node) in tree.iter() {
        if ignored_node(node, rule) && !out.contains(id) {
            out.extend(tree.subtree(id));
        }
    }
    for top in file_tops(tree, rule) {
        out.extend(tree.subtree(&top));
    }
    for top in profile_tops(tree, rule) {
        if !out.contains(&top) {
            out.extend(tree.subtree(&top));
        }
    }
    out
}

/// The topmost items of `tree` off the list of the folder's profile ([`crate::profiled`]). Only
/// those off the list: an entry beyond a limit of the profile is held item by item, since its
/// verdict depends on its size and its siblings and can differ between the trees of one round.
fn profile_tops(tree: &Tree, rule: &Excluded) -> BTreeSet<ItemId> {
    if rule.profile() == FolderProfile::Plain {
        return BTreeSet::new();
    }
    crate::profiled::cut(tree, rule.profile(), &|node| ignored_node(node, rule)).excluded
}

/// Whether `node` has a name an older version synced and this one ignores: `.git` at every
/// depth (version 0.1.0) and the reserved directory below the root (before 0.3.0). The trees of
/// older devices hold them as a matter of course, so they are no "cannot sync" notice. The
/// reserved directory at the root was never synced; one in a tree comes from a client that
/// breaks the name rules.
pub fn synced_by_older_versions(node: &Node) -> bool {
    is_git_dir(&node.name) || (node.parent != ROOT && is_reserved_dir(&node.name))
}

/// The items `disk` holds under a name this device syncs that `target` places on or below a
/// Git directory or a reserved directory below the root ([`synced_by_older_versions`]): an
/// older device renamed a real directory to `.git` or `.hangar-drive`, or moved an entry into
/// one. This device never writes below them, so they leave its disk like an incoming delete,
/// and the target carries them over on the server as it does every ignored entry. Without this
/// the move would be planned and skipped in every round, and the folder would never be in sync.
/// `disk` never holds an ignored entry itself (the scan leaves them out and the planner removes
/// them), so the intersection is the whole rule.
///
/// Only those names, the excluded places and what the ignore file matches count: another
/// device syncs an excluded directory like any other, and a device of a version before the
/// ignore file syncs what it matches, so either may move an entry there. A move into another
/// ignored name (`desktop.ini`, `~$*`) can only come from a client that breaks the name rules;
/// it keeps its cannot-sync notice and the entry stays on the disk.
pub fn leaving_for_ignored(target: &Tree, disk: &Tree, rule: &Excluded) -> BTreeSet<ItemId> {
    let mut out = BTreeSet::new();
    for (id, node) in target.iter() {
        let leaves = synced_by_older_versions(node) || rule.matches(&node.parent, &node.name);
        if leaves && !out.contains(id) {
            out.extend(target.subtree(id).into_iter().filter(|s| disk.contains(s)));
        }
    }
    for top in file_tops(target, rule) {
        out.extend(
            target
                .subtree(&top)
                .into_iter()
                .filter(|s| disk.contains(s)),
        );
    }
    out
}

/// `tree` without these items.
pub fn without_items(tree: &Tree, items: &BTreeSet<ItemId>) -> Tree {
    Tree::from_nodes(
        tree.iter()
            .filter(|(id, _)| !items.contains(id))
            .map(|(id, n)| (*id, n.clone())),
    )
}

/// `tree` without its ignored entries ([`ignored_items`]): what the version history and the
/// views show.
pub fn without_ignored(tree: &Tree, rule: &Excluded) -> Tree {
    let ignored = ignored_items(tree, rule);
    if ignored.is_empty() {
        return tree.clone();
    }
    without_items(tree, &ignored)
}

/// Removes the ignored entries of `tree` in place.
pub fn remove_ignored(tree: &mut Tree, rule: &Excluded) {
    for id in ignored_items(tree, rule) {
        tree.remove(&id);
    }
}

/// Whether two trees hold the same items once their ignored entries are left out.
pub fn same_without_ignored(a: &Tree, b: &Tree, rule: &Excluded) -> bool {
    let (skip_a, skip_b) = (ignored_items(a, rule), ignored_items(b, rule));
    a.iter()
        .filter(|(id, _)| !skip_a.contains(id))
        .eq(b.iter().filter(|(id, _)| !skip_b.contains(id)))
}

/// `local` with the ignored subtrees of `base` put back, each whole and as `base` holds it,
/// where `local` still holds the directory above it (or it lies at the root). An ignored
/// subtree whose directory is gone from `local` stays out: deleting the directory deletes
/// everything below it. An item `local` holds already is never replaced.
pub fn with_ignored_of(local: &Tree, base: &Tree, rule: &Excluded) -> Tree {
    let ignored = ignored_items(base, rule);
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

/// The items of `base` that were ignored there, that this disk does not hold, and that `target`
/// places where this device syncs: another device moved them out of an excluded directory. Each
/// with everything of `base` below it that this disk does not hold either.
///
/// This device is about to get them as new files, so they leave the base before the apply. The
/// base follows each directory as it comes down, and an entry of it whose directory is here
/// already while its own file still waits (a full disk, a cut download, a crash) is ignored no
/// more: its absence would read as a delete by the person and go out to every device.
pub fn leaving_ignored(
    base: &Tree,
    target: &Tree,
    local: &Tree,
    rule: &Excluded,
) -> BTreeSet<ItemId> {
    let mut out = BTreeSet::new();
    let ignored_base = ignored_items(base, rule);
    if ignored_base.is_empty() {
        return out;
    }
    let ignored_target = ignored_items(target, rule);
    for id in &ignored_base {
        if target.contains(id) && !ignored_target.contains(id) && !out.contains(id) {
            out.extend(base.subtree(id));
        }
    }
    out.retain(|id| !local.contains(id));
    out
}

/// `target` with its own ignored entries replaced by those of `current` (the server's tree),
/// for a tree a person's action publishes (a restore, an undo): an old version of `.git` never
/// comes back through the history, and the one on the server is never dropped by it.
pub fn carry_ignored(target: &Tree, current: &Tree, rule: &Excluded) -> Tree {
    let mut out = target.clone();
    remove_ignored(&mut out, rule);
    with_ignored_of(&out, current, rule)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tree::tests::{file, id};

    fn none() -> Excluded {
        Excluded::none()
    }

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
        let got = ignored_items(&t, &none());
        let want: BTreeSet<ItemId> = [id(2), id(3), id(4), id(5), id(7)].into();
        assert_eq!(got, want);
        let shown = without_ignored(&t, &none());
        let ids: Vec<ItemId> = shown.ids().copied().collect();
        assert_eq!(ids, vec![id(1), id(6)]);
        let mut stripped = t.clone();
        remove_ignored(&mut stripped, &none());
        assert!(same_without_ignored(&stripped, &t, &none()));
        assert!(same_without_ignored(&t, &shown, &none()));
    }

    #[test]
    fn leaving_are_the_entries_the_disk_holds_that_the_target_moves_into_git() {
        let target = repo();
        // The disk holds repo/ with a.txt, and still holds hooks/ (id 4) and pre-commit (id 5)
        // under a real name: another device moved them into `.git`.
        let mut disk = without_ignored(&target, &none());
        disk.insert(id(4), Node::dir(id(1), "hooks"));
        disk.insert(id(5), Node::file(id(4), "pre-commit", file(5)));
        let want: BTreeSet<ItemId> = [id(4), id(5)].into();
        assert_eq!(leaving_for_ignored(&target, &disk, &none()), want);
        // What only the target holds below `.git` is no concern of the disk.
        assert!(
            leaving_for_ignored(&target, &without_ignored(&target, &none()), &none()).is_empty()
        );
        // A file the disk holds that the target renames to another ignored name stays.
        let mut thumbs = target.clone();
        thumbs.insert(id(6), Node::file(id(1), "Thumbs.db", file(6)));
        assert!(
            leaving_for_ignored(&thumbs, &without_ignored(&target, &none()), &none()).is_empty()
        );
    }

    #[test]
    fn same_without_ignored_still_sees_other_changes() {
        let a = repo();
        let mut b = repo();
        b.insert(id(3), Node::file(id(2), "config", file(30)));
        assert!(same_without_ignored(&a, &b, &none()));
        b.insert(id(6), Node::file(id(1), "a.txt", file(60)));
        assert!(!same_without_ignored(&a, &b, &none()));
    }

    #[test]
    fn the_scan_view_gets_the_git_entries_of_the_base_back_where_their_directory_is() {
        let base = repo();
        // The scan: everything but the ignored entries.
        let local = without_ignored(&base, &none());
        let back = with_ignored_of(&local, &base, &none());
        assert_eq!(
            back.iter().collect::<Vec<_>>(),
            base.iter().collect::<Vec<_>>()
        );
        // The person deleted `repo/`: its `.git` goes with it, the root `.GIT` stays.
        let mut gone = local.clone();
        gone.remove(&id(6));
        gone.remove(&id(1));
        let back = with_ignored_of(&gone, &base, &none());
        let ids: Vec<ItemId> = back.ids().copied().collect();
        assert_eq!(ids, vec![id(7)]);
        // An item the disk holds is never replaced by the base's version.
        let mut moved = local.clone();
        moved.insert(id(7), Node::file(id(1), "renamed", file(70)));
        let back = with_ignored_of(&moved, &base, &none());
        assert_eq!(back.get(&id(7)).map(|n| n.name.as_str()), Some("renamed"));
    }

    #[test]
    fn a_published_restore_keeps_the_current_git_entries_and_drops_old_ones() {
        let current = repo();
        let mut old = repo();
        old.insert(id(3), Node::file(id(2), "config", file(33)));
        old.insert(id(8), Node::file(id(2), "ORIG_HEAD", file(8)));
        old.remove(&id(5));
        let out = carry_ignored(&old, &current, &none());
        assert_eq!(
            out.iter().collect::<Vec<_>>(),
            current.iter().collect::<Vec<_>>()
        );
        // A restore to a state without `repo/` brings no `.git` below it.
        let mut before = Tree::new();
        before.insert(id(9), Node::file(ROOT, "b.txt", file(9)));
        let out = carry_ignored(&before, &current, &none());
        let ids: BTreeSet<ItemId> = out.ids().copied().collect();
        assert_eq!(ids, [id(7), id(9)].into());
    }

    #[test]
    fn an_excluded_place_is_ignored_like_git_and_never_reads_as_deleted() {
        use crate::exclusions::Place;
        // `repo/node_modules/pkg/index.js`, excluded on this device.
        let mut base = repo();
        base.insert(id(20), Node::dir(id(1), "node_modules"));
        base.insert(id(21), Node::dir(id(20), "pkg"));
        base.insert(id(22), Node::file(id(21), "index.js", file(22)));
        let rule = Excluded::of([&Place {
            parent: id(1),
            name: "node_modules".into(),
        }]);
        let ignored = ignored_items(&base, &rule);
        assert!([id(20), id(21), id(22), id(2)]
            .iter()
            .all(|i| ignored.contains(i)));
        assert!(!ignored.contains(&id(6)));
        // The scan leaves it out; the plan's view puts the base's version back, so nothing is
        // a local delete.
        let local = without_ignored(&base, &rule);
        assert!(!local.contains(&id(20)));
        let back = with_ignored_of(&local, &base, &rule);
        assert_eq!(back.get(&id(22)), base.get(&id(22)));
        // Another device moves `a.txt` into the excluded directory: it leaves this disk.
        let mut target = base.clone();
        target.insert(id(6), Node::file(id(21), "a.txt", file(6)));
        let leaving = leaving_for_ignored(&target, &local, &rule);
        assert_eq!(leaving, [id(6)].into());
        // Without the rule the same tree keeps the directory in view.
        assert!(without_ignored(&base, &none()).contains(&id(20)));
    }

    // Security review 2026-12-03: the data of an earlier sync root below this one
    // (`old/.hangar-drive/` with its marker and quarantine) is ignored like `.git`. What an
    // older device uploaded of it stays on the server: its absence from the scan is no delete.
    #[test]
    fn a_reserved_directory_below_the_root_is_ignored_and_never_reads_as_deleted() {
        let mut base = Tree::new();
        base.insert(id(1), Node::dir(ROOT, "old"));
        base.insert(id(2), Node::dir(id(1), ".hangar-drive"));
        base.insert(id(3), Node::file(id(2), "marker", file(3)));
        base.insert(id(4), Node::dir(id(2), "trash"));
        base.insert(id(5), Node::file(id(4), "deleted.txt", file(5)));
        base.insert(id(6), Node::file(id(1), "a.txt", file(6)));
        let ignored = ignored_items(&base, &none());
        let want: BTreeSet<ItemId> = [id(2), id(3), id(4), id(5)].into();
        assert_eq!(ignored, want);
        let local = without_ignored(&base, &none());
        assert_eq!(local.ids().copied().collect::<Vec<_>>(), [id(1), id(6)]);
        let back = with_ignored_of(&local, &base, &none());
        assert_eq!(
            back.iter().collect::<Vec<_>>(),
            base.iter().collect::<Vec<_>>()
        );
        // An older device moves `a.txt` into it: it leaves this disk, as with `.git`.
        let mut target = base.clone();
        target.insert(id(6), Node::file(id(4), "a.txt", file(6)));
        assert_eq!(
            leaving_for_ignored(&target, &local, &none()),
            [id(6)].into()
        );
        // Older devices synced it below the root, so it is no "cannot sync" notice there; at
        // the root no device ever synced it.
        assert!(base.get(&id(2)).is_some_and(synced_by_older_versions));
        assert!(!synced_by_older_versions(&Node::dir(ROOT, ".hangar-drive")));
        assert!(synced_by_older_versions(&Node::dir(ROOT, ".git")));
    }
}
