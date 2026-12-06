//! A folder profile applied to the trees of the sync core (ADR 0003, section 6).
//!
//! [`FolderProfile::verdict`] and [`FolderProfile::beyond_count_limit`] decide entry by entry;
//! this module walks a whole tree with them and returns the topmost entries that are not part
//! of the folder ([`cut`]). Everything below such an entry is out with it.
//!
//! Two kinds of entries leave a profile folder, and the sync core treats them differently:
//!
//! - **Off the list** ([`Verdict::Excluded`]): `.lock`, `.writer.lock`, temporary files,
//!   `*.broken-<millis>`, `.handover.json`, the old `allgemein/` and anything else outside the
//!   layout. The verdict depends on the place and the kind only, so it is the same in every tree
//!   that holds the entry at that place. Such an entry is ignored exactly like a `.git`
//!   ([`crate::ignored`]): the scan never adds it, the server's version of it is carried over
//!   unchanged, and the executor never creates, writes or deletes it. [`Excluded`] carries the
//!   profile for that.
//! - **Too large for notes** ([`Verdict::TooLarge`] and the entries beyond a count limit): the
//!   verdict depends on a version's size and on the siblings, so the same item can be within
//!   the limits in one tree and beyond them in another (a note grown past 1 MiB on this disk,
//!   one more note on another device). They are held item by item instead: a local version
//!   beyond a limit is held back like a change that looks encrypted (the plan takes the synced
//!   version, or leaves a new entry out, and the disk keeps what it holds, [`local_holds`]), and
//!   an incoming one is never written ([`crate::folder::FolderSync`]'s apply). Both are named
//!   apart from the excluded ones, so the item state can say "too large for notes"
//!   (`tooLargeForNotes`) instead of "excluded".
//!
//! [`Excluded`]: crate::exclusions::Excluded

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};

use hangar_drive_protocol::ids::ItemId;
use hangar_drive_protocol::object::EntryKind;
use hangar_drive_protocol::profile::{FolderProfile, Verdict};

use crate::tree::{Node, Tree, ROOT};

/// The reason a scan notes for a local entry held back as too large for notes
/// ([`crate::folder::FolderMeta::not_synced`]); `listNotSynced` passes it on as it is.
pub const NOT_SYNCED_TOO_LARGE: &str = "tooLargeForNotes";
/// The cannot-sync reason of an incoming entry beyond a limit of the profile.
pub const CANNOT_SYNC_TOO_LARGE: &str = "too large for notes";
/// The cannot-sync reason of an incoming entry off the profile's list where this disk holds the
/// item under a name on the list (a move off the list by another device).
pub const CANNOT_SYNC_EXCLUDED: &str = "not part of the notes folder";

/// Whether a cannot-sync reason is one of the profile's: recomputed in every apply, so they are
/// dropped first.
pub fn is_profile_reason(reason: &str) -> bool {
    reason == CANNOT_SYNC_TOO_LARGE || reason == CANNOT_SYNC_EXCLUDED
}

/// The topmost entries of a tree that a profile leaves out ([`cut`]).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProfileCut {
    /// Off the profile's list.
    pub excluded: BTreeSet<ItemId>,
    /// On the list, but beyond a size or count limit.
    pub too_large: BTreeSet<ItemId>,
}

impl ProfileCut {
    /// Whether nothing is left out.
    pub fn is_empty(&self) -> bool {
        self.excluded.is_empty() && self.too_large.is_empty()
    }

    /// The items below the topmost too large entries, those entries included.
    pub fn too_large_items(&self, tree: &Tree) -> BTreeSet<ItemId> {
        subtrees(tree, &self.too_large)
    }

    /// The items below the topmost excluded entries, those entries included.
    pub fn excluded_items(&self, tree: &Tree) -> BTreeSet<ItemId> {
        subtrees(tree, &self.excluded)
    }
}

fn subtrees(tree: &Tree, tops: &BTreeSet<ItemId>) -> BTreeSet<ItemId> {
    let mut out = BTreeSet::new();
    for top in tops {
        if !out.contains(top) {
            out.extend(tree.subtree(top));
        }
    }
    out
}

/// The entries of `tree` that `profile` leaves out, topmost only (module docs). An entry `skip`
/// names (ignored for another reason: the ignore list, an excluded directory) is neither
/// reported nor counted, as it never reaches another device; nothing below it is looked at.
///
/// The count limits are decided per directory among the entries this tree holds that are
/// included by their own verdict, so every device with the same tree picks the same entries,
/// whatever the item IDs and the order of the tree.
pub fn cut(tree: &Tree, profile: FolderProfile, skip: &dyn Fn(&Node) -> bool) -> ProfileCut {
    let mut out = ProfileCut::default();
    if profile == FolderProfile::Plain {
        return out;
    }
    let mut dirs: Vec<(ItemId, Vec<String>)> = vec![(ROOT, Vec::new())];
    while let Some((dir, path)) = dirs.pop() {
        let children: Vec<(ItemId, &Node, Verdict)> = tree
            .children(&dir)
            .filter_map(|id| tree.get(id).map(|node| (*id, node)))
            .filter(|(_, node)| !skip(node))
            .map(|(id, node)| {
                let mut at = path.clone();
                at.push(node.name.clone());
                let (kind, size) = match node.kind.file() {
                    Some(version) => (EntryKind::File, version.size),
                    None => (EntryKind::Directory, 0),
                };
                (id, node, profile.verdict(&at, kind, size))
            })
            .collect();
        let entries: Vec<(&str, EntryKind, Verdict)> = children
            .iter()
            .map(|(_, node, verdict)| {
                let kind = if node.is_dir() {
                    EntryKind::Directory
                } else {
                    EntryKind::File
                };
                (node.name.as_str(), kind, *verdict)
            })
            .collect();
        let beyond: BTreeSet<&str> = profile
            .beyond_count_limit(&path, &entries)
            .into_iter()
            .collect();
        for (id, node, verdict) in &children {
            match verdict {
                Verdict::Excluded => {
                    out.excluded.insert(*id);
                }
                Verdict::TooLarge => {
                    out.too_large.insert(*id);
                }
                Verdict::Included if beyond.contains(node.name.as_str()) => {
                    out.too_large.insert(*id);
                }
                Verdict::Included if node.is_dir() => {
                    let mut at = path.clone();
                    at.push(node.name.clone());
                    dirs.push((*id, at));
                }
                Verdict::Included => {}
            }
        }
    }
    out
}

/// The items of the plan's local input that are too large for the profile ([`cut`]), each with
/// everything below it: the plan holds them back as it holds a change that looks encrypted.
///
/// A directory that holds such an item and nothing else that syncs (only held items and items
/// of `never_syncs`, the ignored ones) is held with it. Otherwise a scope another device deleted
/// would stay on this disk for a note too large to sync, the delete could never finish, and the
/// folder would never be in sync again; held, it stays on the disk as it is and goes nowhere. A
/// directory that holds only ignored entries is not held: it syncs as an empty one, as in every
/// folder.
pub fn local_holds(
    local: &Tree,
    profile: FolderProfile,
    skip: &dyn Fn(&Node) -> bool,
    never_syncs: &BTreeSet<ItemId>,
) -> BTreeSet<ItemId> {
    if profile == FolderProfile::Plain {
        return BTreeSet::new();
    }
    let mut held = cut(local, profile, skip).too_large_items(local);
    // The directories above a held item, deepest first, so a directory is looked at once
    // everything below it is decided.
    let mut above: BTreeSet<(Reverse<usize>, ItemId)> = BTreeSet::new();
    let queue =
        |above: &mut BTreeSet<(Reverse<usize>, ItemId)>, held: &BTreeSet<ItemId>, id: ItemId| {
            if let Some(parent) = local.get(&id).map(|node| node.parent) {
                if parent != ROOT && !held.contains(&parent) {
                    above.insert((Reverse(local.depth(&parent)), parent));
                }
            }
        };
    for id in &held {
        queue(&mut above, &held, *id);
    }
    while let Some((_, dir)) = above.pop_first() {
        let only_held = local
            .children(&dir)
            .all(|kid| held.contains(kid) || never_syncs.contains(kid));
        if only_held && held.insert(dir) {
            queue(&mut above, &held, dir);
        }
    }
    held
}

/// The paths of `items` in `tree`, joined with `/`, for the list of entries never synced.
pub fn paths_of(tree: &Tree, items: &BTreeSet<ItemId>) -> BTreeMap<ItemId, String> {
    items
        .iter()
        .filter_map(|id| tree.path_string(id).map(|p| (*id, p)))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tree::tests::{file, id};
    use crate::tree::FileVersion;
    use hangar_drive_protocol::profile::{
        GENERAL_SCOPE, MAX_NOTE_BYTES, MAX_SCOPES, MAX_SCOPE_NOTES, TRASH_DIR,
    };

    const SCOPE: &str = "3f2a9c0e5b7d41e8a6c4f0b2d9e1a7c3";
    const NOTES: FolderProfile = FolderProfile::HangarNote1;

    fn sized(n: u8, size: u64) -> FileVersion {
        FileVersion { size, ..file(n) }
    }

    fn none(_: &Node) -> bool {
        false
    }

    fn names(tree: &Tree, items: &BTreeSet<ItemId>) -> BTreeSet<String> {
        items.iter().filter_map(|i| tree.path_string(i)).collect()
    }

    /// The notes layout with everything the positive list keeps out next to it.
    fn layout() -> Tree {
        let mut t = Tree::new();
        t.insert(id(1), Node::dir(ROOT, GENERAL_SCOPE));
        t.insert(id(2), Node::file(id(1), "Plan.md", file(2)));
        t.insert(id(3), Node::file(id(1), "folder.json", file(3)));
        t.insert(id(4), Node::dir(id(1), TRASH_DIR));
        t.insert(id(5), Node::file(id(4), "1-Alt.md", file(5)));
        t.insert(id(6), Node::file(id(4), "trash.json", file(6)));
        // `.lock` as a file in one scope and as a directory in another, with an entry below.
        t.insert(id(7), Node::file(id(1), ".lock", file(7)));
        t.insert(id(8), Node::dir(ROOT, SCOPE));
        t.insert(id(9), Node::dir(id(8), ".lock"));
        t.insert(id(10), Node::file(id(9), "inner.md", file(10)));
        t.insert(id(11), Node::file(ROOT, ".writer.lock", file(11)));
        // Temporary files of both apps and of Drive.
        t.insert(id(12), Node::file(id(1), ".Plan.md.4242.0.tmp", file(12)));
        t.insert(id(13), Node::file(id(1), "Plan.md.tmp", file(13)));
        // Set-aside broken indexes and the old handover file.
        t.insert(
            id(14),
            Node::file(id(1), "folder.json.broken-1764240000000", file(14)),
        );
        t.insert(id(15), Node::file(id(4), "trash.json.broken-1", file(15)));
        t.insert(id(16), Node::file(ROOT, ".handover.json", file(16)));
        // The old General folder with a note in it.
        t.insert(id(17), Node::dir(ROOT, "allgemein"));
        t.insert(id(18), Node::file(id(17), "Alt.md", file(18)));
        t
    }

    #[test]
    fn the_plain_profile_cuts_nothing() {
        assert!(cut(&layout(), FolderProfile::Plain, &none).is_empty());
        assert!(local_holds(&layout(), FolderProfile::Plain, &none, &BTreeSet::new()).is_empty());
    }

    #[test]
    fn everything_off_the_layout_is_cut_at_its_top() {
        let t = layout();
        let c = cut(&t, NOTES, &none);
        assert!(c.too_large.is_empty());
        let want: BTreeSet<ItemId> = [7, 9, 11, 12, 13, 14, 15, 16, 17]
            .into_iter()
            .map(id)
            .collect();
        assert_eq!(c.excluded, want);
        // Below `.lock` and `allgemein` everything is out with them.
        let all = c.excluded_items(&t);
        assert!(all.contains(&id(10)) && all.contains(&id(18)));
        // The layout itself stays.
        for kept in [1, 2, 3, 4, 5, 6, 8] {
            assert!(!all.contains(&id(kept)), "{kept}");
        }
    }

    #[test]
    fn a_note_of_one_mib_and_one_byte_is_too_large() {
        let mut t = Tree::new();
        t.insert(id(1), Node::dir(ROOT, GENERAL_SCOPE));
        t.insert(
            id(2),
            Node::file(id(1), "Limit.md", sized(2, MAX_NOTE_BYTES)),
        );
        t.insert(
            id(3),
            Node::file(id(1), "Huge.md", sized(3, MAX_NOTE_BYTES + 1)),
        );
        let c = cut(&t, NOTES, &none);
        assert_eq!(c.too_large, [id(3)].into());
        assert!(c.excluded.is_empty());
        assert_eq!(
            local_holds(&t, NOTES, &none, &BTreeSet::new()),
            [id(3)].into()
        );
    }

    #[test]
    fn a_directory_that_holds_only_held_or_ignored_entries_is_held_with_them() {
        let mut t = Tree::new();
        // A scope with a note too large and a lock: held with the note.
        t.insert(id(1), Node::dir(ROOT, SCOPE));
        t.insert(
            id(2),
            Node::file(id(1), "Big.md", sized(2, MAX_NOTE_BYTES + 1)),
        );
        t.insert(id(3), Node::file(id(1), ".lock", file(3)));
        // Its trash with a note too large: held, and the scope above it as well.
        t.insert(id(4), Node::dir(id(1), TRASH_DIR));
        t.insert(
            id(5),
            Node::file(id(4), "1-Big.md", sized(5, MAX_NOTE_BYTES + 1)),
        );
        // `general` with a note too large and one that syncs: not held.
        t.insert(id(6), Node::dir(ROOT, GENERAL_SCOPE));
        t.insert(
            id(7),
            Node::file(id(6), "Big.md", sized(7, MAX_NOTE_BYTES + 1)),
        );
        t.insert(id(8), Node::file(id(6), "Plan.md", file(8)));
        // Another scope with only a lock: not held, it syncs as an empty scope.
        let other = ItemId::from_bytes([0x77; 16]);
        t.insert(other, Node::dir(ROOT, "00000000000000000000000000000000"));
        t.insert(id(9), Node::file(other, ".lock", file(9)));
        let never: BTreeSet<ItemId> = cut(&t, NOTES, &none).excluded_items(&t);
        let held = local_holds(&t, NOTES, &none, &never);
        assert_eq!(held, [1, 2, 4, 5, 7].into_iter().map(id).collect());
    }

    #[test]
    fn a_name_of_255_bytes_is_a_note_and_one_of_256_is_not() {
        let exact = format!("{}.md", "a".repeat(252));
        let longer = format!("{}.md", "a".repeat(253));
        let mut t = Tree::new();
        t.insert(id(1), Node::dir(ROOT, GENERAL_SCOPE));
        t.insert(id(2), Node::file(id(1), exact, file(2)));
        t.insert(id(3), Node::file(id(1), longer, file(3)));
        let c = cut(&t, NOTES, &none);
        assert_eq!(c.excluded, [id(3)].into());
        assert!(c.too_large.is_empty());
    }

    #[test]
    fn entries_ignored_for_another_reason_are_neither_reported_nor_counted() {
        let t = layout();
        let skip = |node: &Node| node.name == ".lock";
        let c = cut(&t, NOTES, &skip);
        assert!(!c.excluded.contains(&id(7)) && !c.excluded.contains(&id(9)));
        assert!(c.excluded.contains(&id(11)));
    }

    /// A tree of `n` notes in `general` as one device holds it: item IDs from `first`, inserted
    /// in the order `order` gives the note numbers.
    fn scope_of(n: usize, first: u32, order: impl Iterator<Item = usize>) -> Tree {
        let mut t = Tree::new();
        let dir = ItemId::from_bytes([0xee; 16]);
        t.insert(dir, Node::dir(ROOT, GENERAL_SCOPE));
        for (i, note) in order.enumerate() {
            let mut bytes = [0u8; 16];
            bytes[..4].copy_from_slice(&(first + i as u32).to_be_bytes());
            bytes[15] = 1;
            t.insert(
                ItemId::from_bytes(bytes),
                Node::file(dir, format!("n{note:05}.md"), file(1)),
            );
        }
        assert_eq!(t.len(), n + 1);
        t
    }

    #[test]
    fn two_devices_refuse_the_same_5001st_note() {
        let n = MAX_SCOPE_NOTES + 1;
        // The same names under other item IDs and in another order, as on a second device.
        let a = scope_of(n, 1, 0..n);
        let b = scope_of(n, 900_000, (0..n).rev());
        let refused = |t: &Tree| names(t, &cut(t, NOTES, &none).too_large);
        let want: BTreeSet<String> = [format!("{GENERAL_SCOPE}/n{:05}.md", n - 1)].into();
        assert_eq!(refused(&a), want);
        assert_eq!(refused(&b), want);
        // Exactly at the limit nothing is refused.
        let at = scope_of(n - 1, 1, 0..n - 1);
        assert!(cut(&at, NOTES, &none).is_empty());
    }

    #[test]
    fn two_devices_refuse_the_same_1001st_scope_with_everything_below() {
        let build = |forward: bool, first: u8| {
            let mut t = Tree::new();
            let order: Vec<usize> = if forward {
                (0..MAX_SCOPES).collect()
            } else {
                (0..MAX_SCOPES).rev().collect()
            };
            for (i, n) in order.into_iter().enumerate() {
                let mut bytes = [first; 16];
                bytes[..8].copy_from_slice(&(i as u64 + 1).to_be_bytes());
                let scope = ItemId::from_bytes(bytes);
                t.insert(scope, Node::dir(ROOT, format!("{n:032x}")));
                bytes[8] ^= 0xff;
                t.insert(
                    ItemId::from_bytes(bytes),
                    Node::file(scope, "Plan.md", file(1)),
                );
            }
            // `general` sorts after the hex keys but is always kept.
            t.insert(id(200), Node::dir(ROOT, GENERAL_SCOPE));
            t
        };
        let (a, b) = (build(true, 1), build(false, 2));
        for t in [&a, &b] {
            let c = cut(t, NOTES, &none);
            let want: BTreeSet<String> = [format!("{:032x}", MAX_SCOPES - 1)].into();
            assert_eq!(names(t, &c.too_large), want);
            // The scope goes with its note.
            assert_eq!(c.too_large_items(t).len(), 2);
            assert_eq!(local_holds(t, NOTES, &none, &BTreeSet::new()).len(), 2);
        }
    }

    #[test]
    fn a_trash_has_its_own_count() {
        let mut t = scope_of(MAX_SCOPE_NOTES, 1, 0..MAX_SCOPE_NOTES);
        let dir = ItemId::from_bytes([0xee; 16]);
        let trash = ItemId::from_bytes([0xef; 16]);
        t.insert(trash, Node::dir(dir, TRASH_DIR));
        t.insert(id(1), Node::file(trash, "1-n.md", file(1)));
        assert!(cut(&t, NOTES, &none).is_empty());
    }
}
