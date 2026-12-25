//! The planner: one pure step from the three trees to what the folder does next.
//!
//! The merged tree `P = merge3(synced, remote, local)` is the target of both sides. If it
//! differs from the remote tree, the device publishes it; then the disk is brought to it by the
//! executor ([`crate::apply`]). The order is fixed: publish first, so a local version that loses
//! a merge is in a commit (the side commit or the merged tree) before the disk changes, and
//! only then the disk.
//!
//! Three guards change the local input, two of ADR 0001, section 5, and one of its amendment
//! "suspicious local changes":
//!
//! - **Delayed deletes:** a local delete younger than the delay is not propagated yet; the
//!   planner takes the item as present (its synced version) and never touches it on disk.
//! - **Mass delete:** above the threshold the engine holds every local delete of the round the
//!   same way, until the person decides; "restore" then recreates the items on disk.
//! - **Suspicious changes:** a local change that looks encrypted (ADR 0001, amendment
//!   "suspicious local changes") is held on its own: the planner takes the item as its synced
//!   version, or as absent when the base lacks it, so nothing of it is published, and the
//!   executor leaves the file on disk as it is. The rest of the folder syncs on.
//!
//! Entries on the ignore list (`.git` above all) that the synced tree holds are taken as present
//! and unchanged as well, and the executor never touches an ignored entry of `P`
//! ([`crate::ignored`]): the scan leaves them out, and that must never read as a delete.
//!
//! A fourth guard works on the remote input, for deletes another device made (ADR 0001,
//! amendment "incoming mass deletes"): [`hold_deletes`] decides when the folder keeps them on
//! this disk until the person decides, and the folder leaves those items to the executor's skip
//! set. The same rule over the long window also guards this device's own deletes, so a slow
//! delete below the per round threshold adds up.

use std::collections::{BTreeMap, BTreeSet};

use hangar_drive_protocol::ids::ItemId;

use crate::exclusions::Excluded;
use crate::ignored::{ignored_items, leaving_for_ignored, remove_ignored, with_ignored_of};
use crate::merge::{merge3_with, ConflictCopy, CopyReason, ItemIds, MergeLabels, Rekey};
use crate::names::{conflict_label, first_free_within, NameLimit};
use crate::tree::{ContentKey, Node, Tree, ROOT};

/// The deletes of one round from which the engine asks the person first (ADR 0001, section 5;
/// Nextcloud's default).
pub const MASS_DELETE_THRESHOLD: usize = 100;

/// Incoming file deletes within the window from which the person is always asked, whatever
/// the share of the folder (ADR 0001, amendment "incoming mass deletes").
pub const INCOMING_DELETE_ALWAYS: u64 = 1000;
/// The fewest incoming file deletes within the window that ask at all: a folder of fewer files
/// never asks, and tidying up a few files never interrupts.
pub const INCOMING_DELETE_MIN: u64 = 100;
/// From this share of the folder's files (in percent), at least [`INCOMING_DELETE_MIN`] of them,
/// incoming deletes are held.
pub const INCOMING_DELETE_PERCENT: u64 = 25;

/// Whether `deleted` file deletes within a window, of a folder that held `files` files before
/// it, wait for the person: at least [`INCOMING_DELETE_ALWAYS`], or at least
/// [`INCOMING_DELETE_MIN`] and at least [`INCOMING_DELETE_PERCENT`] percent of the files. Moves,
/// directories and files that only just arrived are not counted by the caller, and `files` is
/// the fewest the folder held over the window, so files added before a delete do not dilute
/// it (security review M3).
pub fn hold_deletes(deleted: u64, files: u64) -> bool {
    deleted >= INCOMING_DELETE_ALWAYS
        || (deleted >= INCOMING_DELETE_MIN
            && deleted.saturating_mul(100) >= files.saturating_mul(INCOMING_DELETE_PERCENT))
}

/// What the planner reads.
#[derive(Debug, Clone, Copy)]
pub struct PlanInput<'a> {
    /// The tree of the verified server head.
    pub remote: &'a Tree,
    /// The merge base.
    pub synced: &'a Tree,
    /// The disk.
    pub local: &'a Tree,
    /// Local deletes not propagated yet: taken as present, never touched on disk.
    pub delayed: &'a BTreeSet<ItemId>,
    /// Local deletes the person undid: taken as present and recreated on disk.
    pub restore: &'a BTreeSet<ItemId>,
    /// The directories this device excludes ([`crate::exclusions`]): ignored entries like
    /// `.git`.
    pub excluded: &'a Excluded,
    /// Local changes held back (ADR 0001, amendment "suspicious local changes"): taken as their
    /// synced version, or as absent when the base lacks them; the disk keeps what it holds.
    pub suspended: &'a BTreeSet<ItemId>,
}

/// The local items a plan holds back as too large for the folder's profile
/// ([`crate::profiled`]): those of `local` that are beyond a size or count limit in the local
/// input of the merge (`local` with the ignored entries of `synced` put back), each with what
/// lies below it, and the directories that hold nothing else that syncs
/// ([`crate::profiled::local_holds`]). They are held like a change that looks encrypted: taken
/// as their synced version, or left out when the base lacks them, and left alone on the disk.
pub fn profile_holds(local: &Tree, synced: &Tree, rule: &Excluded) -> BTreeSet<ItemId> {
    if rule.profile() == hangar_drive_protocol::profile::FolderProfile::Plain {
        return BTreeSet::new();
    }
    let view = with_ignored_of(local, synced, rule);
    let never_syncs = ignored_items(&view, rule);
    crate::profiled::local_holds(
        &view,
        rule.profile(),
        &|node| crate::ignored::ignored_node(node, rule),
        &never_syncs,
    )
    .into_iter()
    .filter(|id| local.contains(id))
    .collect()
}

/// One planned round.
#[derive(Debug, Clone)]
pub struct Plan {
    /// The target tree `P`.
    pub merged: Tree,
    /// What the disk holds now, under the merged item IDs: the executor's starting point.
    pub disk: Tree,
    /// Local items that `P` knows under another ID.
    pub rekeys: Vec<Rekey>,
    /// Conflict copies.
    pub copies: Vec<ConflictCopy>,
    /// Local moves the remote side overrode.
    pub dropped_local_moves: usize,
    /// `P` differs from the remote tree, or a local version of an index file was dropped
    /// ([`Self::dropped_index_versions`]): publish it.
    pub publish: bool,
    /// Local versions of index files of the profile the merge replaced without a copy, each as
    /// its item and its local content ([`crate::merge::MergeOutcome::dropped_index_versions`]).
    pub dropped_index_versions: Vec<(ItemId, ContentKey)>,
    /// Items `P` drops because of a local delete.
    pub local_deletes: Vec<ItemId>,
    /// Items the executor must not touch.
    pub skip: BTreeSet<ItemId>,
    /// Local items held back as too large for the folder's profile ([`profile_holds`]); also in
    /// [`Self::skip`].
    pub profile_held: BTreeSet<ItemId>,
}

/// The local tree with these synced items put back, with their missing parents.
fn with_present(local: &Tree, synced: &Tree, ids: &BTreeSet<ItemId>) -> (Tree, BTreeSet<ItemId>) {
    let mut out = local.clone();
    let mut inserted = BTreeSet::new();
    for id in ids {
        let mut at = *id;
        while at != ROOT && !out.contains(&at) {
            let Some(node) = synced.get(&at) else {
                break;
            };
            out.insert(at, node.clone());
            inserted.insert(at);
            at = node.parent;
        }
    }
    (out, inserted)
}

/// The local tree with these items as the base has them: replaced by their synced version
/// (with missing parents put back), or removed when the base lacks them. Returns the parents
/// put back only for them.
fn as_synced(local: &Tree, synced: &Tree, ids: &BTreeSet<ItemId>) -> (Tree, BTreeSet<ItemId>) {
    let mut out = local.clone();
    let mut parents = BTreeSet::new();
    // A directory the base lacks leaves once nothing is left below it: a scope beyond the count
    // limit of a profile is held with everything in it ([`profile_holds`]), and an empty one
    // must not go out either. Changes that look encrypted are files only.
    let mut new_dirs: Vec<(usize, ItemId)> = Vec::new();
    for id in ids {
        let Some(node) = synced.get(id) else {
            match out.get(id) {
                Some(n) if n.is_dir() => new_dirs.push((out.depth(id), *id)),
                Some(_) => {
                    out.remove(id);
                }
                None => {}
            }
            continue;
        };
        out.insert(*id, node.clone());
        let mut at = node.parent;
        while at != ROOT && !out.contains(&at) {
            let Some(parent) = synced.get(&at) else {
                break;
            };
            out.insert(at, parent.clone());
            parents.insert(at);
            at = parent.parent;
        }
    }
    // Deepest first, so a directory below another goes before the one above it is looked at.
    new_dirs.sort_unstable_by(|a, b| b.cmp(a));
    for (_, id) in new_dirs {
        if out.children(&id).next().is_none() {
            out.remove(&id);
        }
    }
    (out, parents)
}

/// The local input of a merge against `base` with what [`plan`] holds back: the `present`
/// items (items to restore, delayed and held deletes, the originals the new copies that look
/// encrypted were made from) are taken as present, so their deletes do not go out, and the
/// `suspended` items as `base` has them. Also returns the items put back only for that, which
/// the disk does not hold ([`keep_held_on_disk`] takes them out of the merge's disk again).
pub(crate) fn hold_back(
    local: &Tree,
    base: &Tree,
    present: &BTreeSet<ItemId>,
    suspended: &BTreeSet<ItemId>,
) -> (Tree, BTreeSet<ItemId>) {
    let (local, mut put_back) = with_present(local, base, present);
    let (local, parents) = as_synced(&local, base, suspended);
    put_back.extend(parents);
    (local, put_back)
}

/// Brings the disk side of a merge's output (`merge3`'s `local`, under the merged IDs) back to
/// what the disk really holds at the held items: an item put back only for the merge leaves it,
/// and a `suspended` item gets its node of `real` (under the merged ID of its parent), or leaves
/// it when the disk lacks it. The executor starts from this and leaves those items alone.
pub(crate) fn keep_held_on_disk(
    disk: &mut Tree,
    real: &Tree,
    put_back: &BTreeSet<ItemId>,
    suspended: &BTreeSet<ItemId>,
    rekeys: &[Rekey],
) {
    for id in put_back {
        disk.remove(id);
    }
    let rekeyed: BTreeMap<ItemId, ItemId> = rekeys.iter().map(|r| (r.from, r.to)).collect();
    for id in suspended {
        match real.get(id) {
            Some(node) => {
                let mut node = node.clone();
                if let Some(to) = rekeyed.get(&node.parent) {
                    node.parent = *to;
                }
                disk.insert(*id, node);
            }
            None => {
                disk.remove(id);
            }
        }
    }
}

/// The directories above the held items on the disk that `merged` no longer has, up to the
/// first one it keeps.
pub fn held_ancestors(disk: &Tree, merged: &Tree, held: &BTreeSet<ItemId>) -> BTreeSet<ItemId> {
    let mut out = BTreeSet::new();
    for id in held {
        let mut at = disk.get(id).map(|n| n.parent);
        while let Some(parent) = at {
            if parent == ROOT || merged.contains(&parent) || !out.insert(parent) {
                break;
            }
            at = disk.get(&parent).map(|n| n.parent);
        }
    }
    out
}

/// Keeps the local work among the items that leave the disk for a Git directory
/// ([`leaving_for_ignored`]): a file this disk holds that is new or changed since the base,
/// and every directory above it that leaves as well, stays at its place on the disk under a
/// new item ID, like a conflict copy. The merged tree gets the copies, and the old IDs keep the
/// server's version below `.git` (or leave the tree when the server never had them). So moving
/// a directory into `.git` takes no more from a disk than a remote delete would: the merge
/// rules keep a changed or new file over a delete (security review of the `.git` move, M1).
/// A copy whose name another entry took meanwhile gets a free conflict name, as the merge
/// gives a colliding loser; the disk follows by a rename. A change held back for looking
/// encrypted (`held`) is no local work to keep: a copy of it would publish exactly what the
/// hold keeps back. An item the server has elsewhere, outside every ignored directory, and that
/// this disk moved into a directory that leaves is no copy either: its move holds, into the
/// directory's copy, under its own ID. With a new ID the file came back at the server's place
/// next to itself (fault simulation with an excluded directory, seed 1538). Returns the rekeys
/// from the old to the new IDs and the conflict copies.
#[allow(clippy::too_many_arguments)]
fn keep_local_work(
    merged: &mut Tree,
    disk: &mut Tree,
    remote: &Tree,
    synced: &Tree,
    rule: &Excluded,
    held: &BTreeSet<ItemId>,
    labels: &MergeLabels<'_>,
    ids: &mut dyn ItemIds,
) -> (Vec<Rekey>, Vec<ConflictCopy>) {
    let leaving = leaving_for_ignored(merged, disk, rule);
    // A copy in a notes folder must stay a note (ADR 0003, section 6).
    let limit = NameLimit::of_profile(rule.profile());
    let mut kept: BTreeSet<ItemId> = leaving
        .iter()
        .filter(|id| !held.contains(id) && synced.get(id) != disk.get(id))
        .copied()
        .collect();
    // The directories above a kept item that leave too are kept, so the copy has its place.
    for id in kept.clone() {
        let mut at = disk.get(&id).map(|n| n.parent);
        while let Some(parent) = at {
            if parent == ROOT || !leaving.contains(&parent) || !kept.insert(parent) {
                break;
            }
            at = disk.get(&parent).map(|n| n.parent);
        }
    }
    if kept.is_empty() {
        return (Vec::new(), Vec::new());
    }
    let on_server_ignored = ignored_items(remote, rule);
    let moved_in: BTreeSet<ItemId> = kept
        .iter()
        .filter(|id| {
            remote.contains(id)
                && !on_server_ignored.contains(id)
                && match (merged.get(id), disk.get(id)) {
                    (Some(want), Some(have)) => {
                        want.parent == have.parent && kept.contains(&want.parent)
                    }
                    _ => false,
                }
        })
        .copied()
        .collect();
    let new_ids: BTreeMap<ItemId, ItemId> = kept
        .iter()
        .filter(|id| !moved_in.contains(id))
        .map(|id| (*id, ids.new_id_of(id)))
        .collect();
    let remap = |mut node: Node| {
        if let Some(parent) = new_ids.get(&node.parent) {
            node.parent = *parent;
        }
        node
    };
    // The old IDs first, so the names they held are free before the copies are placed.
    for old in new_ids.keys() {
        match remote.get(old) {
            Some(theirs) => merged.insert(*old, theirs.clone()),
            None => {
                merged.remove(old);
            }
        }
    }
    for id in &moved_in {
        if let Some(node) = merged.get(id).cloned() {
            merged.insert(*id, remap(node));
        }
    }
    let label = conflict_label(labels.words, labels.device, labels.date);
    let mut copies = Vec::new();
    // An old ID back at the server's place can meet a name this disk gave another entry once
    // the old one had left it (moved into a directory that now leaves, then the name reused):
    // the server's version keeps the name, as in the merge, and the other entry becomes the
    // copy (fault simulation with an excluded directory, seed 447: `é.txt` in NFC next to the
    // one in NFD, a tree that did not encode).
    for old in new_ids.keys() {
        let Some(theirs) = merged.get(old).cloned() else {
            continue;
        };
        for other in merged.colliding_children(&theirs.parent, &theirs.name, old) {
            if new_ids.contains_key(&other) {
                continue;
            }
            let Some(mut node) = merged.get(&other).cloned() else {
                continue;
            };
            let taken = |candidate: &str| {
                !merged
                    .colliding_children(&node.parent, candidate, &other)
                    .is_empty()
            };
            node.name = first_free_within(&node.name, &label, limit, &taken);
            merged.insert(other, node);
            copies.push(ConflictCopy {
                original: *old,
                copy: other,
                reason: CopyReason::Collision,
            });
        }
    }
    for (old, new) in &new_ids {
        let Some(node) = disk.remove(old) else {
            continue;
        };
        let node = remap(node);
        let mut placed = node.clone();
        // Copies below a copied directory keep their names, they were siblings on this disk,
        // unless two of them share a comparison key: a disk that tells normalization apart
        // (Linux) holds `é.txt` in NFC and NFD side by side, a tree never does (fault
        // simulation with an excluded directory, seed 447: the publish failed as unsorted).
        let below_copy = new_ids.values().any(|n| *n == node.parent);
        let others = merged.colliding_children(&node.parent, &node.name, new);
        if !below_copy || !others.is_empty() {
            if let Some(original) = others.first() {
                let taken = |candidate: &str| {
                    !merged
                        .colliding_children(&node.parent, candidate, new)
                        .is_empty()
                };
                placed.name = first_free_within(&node.name, &label, limit, &taken);
                copies.push(ConflictCopy {
                    original: *original,
                    copy: *new,
                    reason: CopyReason::Collision,
                });
            }
        }
        merged.insert(*new, placed);
        disk.insert(*new, node);
    }
    // What leaves from inside a kept directory leaves from the copy.
    let moved: Vec<(ItemId, Node)> = disk
        .iter()
        .filter(|(_, n)| new_ids.contains_key(&n.parent))
        .map(|(id, n)| (*id, remap(n.clone())))
        .collect();
    for (id, node) in moved {
        disk.insert(id, node);
    }
    let rekeys = new_ids
        .into_iter()
        .map(|(from, to)| Rekey { from, to })
        .collect();
    (rekeys, copies)
}

/// Plans one round (module docs).
pub fn plan(input: PlanInput<'_>, labels: &MergeLabels<'_>, ids: &mut dyn ItemIds) -> Plan {
    // Restored items first, so a parent both need is recreated rather than skipped.
    let (local, restored) = with_present(input.local, input.synced, input.restore);
    let (local, delayed) = with_present(&local, input.synced, input.delayed);
    // What is too large for the folder's profile is held like a change that looks encrypted
    // (ADR 0003, section 6: never uploaded); for a plain folder the set is empty.
    let profile_held = profile_holds(&local, input.synced, input.excluded);
    let held_set;
    let suspended: &BTreeSet<ItemId> = if profile_held.is_empty() {
        input.suspended
    } else {
        held_set = input
            .suspended
            .union(&profile_held)
            .copied()
            .collect::<BTreeSet<ItemId>>();
        &held_set
    };
    let input = PlanInput { suspended, ..input };
    let (local, suspended_parents) = as_synced(&local, input.synced, input.suspended);
    // Ignored entries the base holds (a `.git` a device of version 0.1.0 synced) are taken as
    // present and unchanged: the scan never sees them, and that must not read as a delete
    // (`crate::ignored`).
    let local = with_ignored_of(&local, input.synced, input.excluded);
    let out = merge3_with(
        input.synced,
        input.remote,
        &local,
        labels,
        input.excluded.profile(),
        ids,
    );
    let mut merged = out.tree;
    let mut rekeys = out.rekeys;
    // A join gives the local items the server's IDs: a place this device excludes under a
    // local directory is found under its new ID in the target as well, so the server's items
    // there are carried, not written into the excluded directory (they ended in "cannot sync"
    // before, acceptance review N3).
    let rule = input
        .excluded
        .rekeyed(rekeys.iter().map(|r| (r.from, r.to)));
    let mut disk = out.local;
    for id in restored.iter().chain(delayed.iter()) {
        disk.remove(id);
    }
    // A held change stays on the disk as it is: the executor starts from what the disk really
    // holds there and leaves it alone ([`Plan::skip`]); a parent the planner put back only for
    // it is not on the disk.
    keep_held_on_disk(
        &mut disk,
        input.local,
        &suspended_parents,
        input.suspended,
        &rekeys,
    );
    remove_ignored(&mut disk, &rule);
    let (kept, kept_copies) = keep_local_work(
        &mut merged,
        &mut disk,
        input.remote,
        input.synced,
        &rule,
        input.suspended,
        labels,
        ids,
    );
    rekeys.extend(kept);
    let mut copies = out.copies;
    copies.extend(kept_copies);
    disk.clear_dirty();
    let local_deletes = input
        .synced
        .iter()
        .filter(|(id, node)| {
            input.remote.get(id) == Some(*node) && !local.contains(id) && !merged.contains(id)
        })
        .map(|(id, _)| *id)
        .collect();
    // A parent put back only for a delayed child stays untouched as well, and so does every
    // ignored entry of the target: the executor never creates, replaces or deletes one. An item
    // the disk holds under a real name that the target moves into an ignored entry is the
    // exception: it leaves the disk ([`leaving_for_ignored`]).
    let leaving = leaving_for_ignored(&merged, &disk, &rule);
    let mut skip = delayed;
    skip.extend(input.suspended.iter().copied());
    skip.extend(suspended_parents.iter().copied());
    // A directory the target drops that holds a held change on the disk stays as well: its
    // delete could never finish, and it would be tried again in every round.
    skip.extend(held_ancestors(&disk, &merged, input.suspended));
    skip.extend(
        ignored_items(&merged, &rule)
            .into_iter()
            .filter(|id| !leaving.contains(id)),
    );
    // A directory deleted here that the target keeps for a held item comes back once something
    // else is to be written into it: left out, what another device adds there never arrived and
    // was tried again in every round.
    let mut back: BTreeSet<ItemId> = BTreeSet::new();
    if !suspended_parents.is_empty() {
        for (id, node) in merged.iter() {
            if skip.contains(id) || disk.contains(id) {
                continue;
            }
            let mut at = node.parent;
            while suspended_parents.contains(&at) && !input.suspended.contains(&at) {
                if !back.insert(at) {
                    break;
                }
                at = merged.get(&at).map_or(ROOT, |n| n.parent);
            }
        }
    }
    skip.retain(|id| !back.contains(id));
    Plan {
        // A local version of an index file the merge replaced without a copy goes out in the
        // side commit, even when the merged tree is the server's (ADR 0003, section 6).
        publish: merged != *input.remote || !out.dropped_index_versions.is_empty(),
        dropped_index_versions: out.dropped_index_versions,
        merged,
        disk,
        rekeys,
        copies,
        dropped_local_moves: out.dropped_local_moves,
        local_deletes,
        skip,
        profile_held,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ignored::without_ignored;
    use crate::names::LabelWords;
    use crate::tree::tests::{file, id};
    use crate::tree::{Node, NodeKind};

    struct Ids(u8);

    impl ItemIds for Ids {
        fn new_item_id(&mut self) -> ItemId {
            self.0 += 1;
            id(150 + self.0)
        }
    }

    fn labels(words: &LabelWords) -> MergeLabels<'_> {
        MergeLabels {
            words,
            device: "D",
            date: "2026-11-26",
        }
    }

    fn base() -> Tree {
        let mut t = Tree::new();
        t.insert(id(1), Node::dir(ROOT, "d"));
        t.insert(id(2), Node::file(id(1), "a", file(2)));
        t.insert(id(3), Node::file(ROOT, "b", file(3)));
        t
    }

    #[test]
    fn incoming_deletes_are_held_from_the_thresholds_on() {
        // A folder of fewer than 100 files never asks, even when everything goes.
        assert!(!hold_deletes(99, 99));
        assert!(hold_deletes(100, 100));
        // From 100 deletes, a quarter of the folder asks.
        assert!(!hold_deletes(100, 401));
        assert!(hold_deletes(100, 400));
        assert!(!hold_deletes(249, 1000));
        assert!(hold_deletes(250, 1000));
        // From 1000 deletes, the share does not matter.
        assert!(!hold_deletes(999, 100_000));
        assert!(hold_deletes(1000, 100_000));
        // Honest tidying up does not ask.
        assert!(!hold_deletes(20, 400));
        assert!(!hold_deletes(0, 0));
        // No overflow at the edge.
        assert!(hold_deletes(u64::MAX, u64::MAX));
    }

    #[test]
    fn in_sync_needs_nothing() {
        let t = base();
        let empty = BTreeSet::new();
        let words = LabelWords::default();
        let p = plan(
            PlanInput {
                remote: &t,
                synced: &t,
                local: &t,
                delayed: &empty,
                restore: &empty,
                excluded: &Excluded::none(),
                suspended: &empty,
            },
            &labels(&words),
            &mut Ids(0),
        );
        assert!(!p.publish);
        assert_eq!(p.merged, t);
        assert_eq!(p.disk, t);
    }

    #[test]
    fn delayed_deletes_are_not_published_and_not_touched() {
        let t = base();
        let mut local = t.clone();
        local.remove(&id(2));
        local.remove(&id(1));
        let delayed: BTreeSet<ItemId> = [id(2), id(1)].into();
        let empty = BTreeSet::new();
        let words = LabelWords::default();
        let p = plan(
            PlanInput {
                remote: &t,
                synced: &t,
                local: &local,
                delayed: &delayed,
                restore: &empty,
                excluded: &Excluded::none(),
                suspended: &empty,
            },
            &labels(&words),
            &mut Ids(0),
        );
        assert!(!p.publish);
        assert!(p.local_deletes.is_empty());
        assert!(p.skip.contains(&id(2)) && p.skip.contains(&id(1)));
        assert!(!p.disk.contains(&id(2)));
        // Once the delay is over the delete goes through.
        let p = plan(
            PlanInput {
                remote: &t,
                synced: &t,
                local: &local,
                delayed: &empty,
                restore: &empty,
                excluded: &Excluded::none(),
                suspended: &empty,
            },
            &labels(&words),
            &mut Ids(0),
        );
        assert!(p.publish);
        assert_eq!(p.local_deletes.len(), 2);
    }

    #[test]
    fn restore_recreates_held_deletes() {
        let t = base();
        let mut local = t.clone();
        local.remove(&id(3));
        let restore: BTreeSet<ItemId> = [id(3)].into();
        let empty = BTreeSet::new();
        let words = LabelWords::default();
        let p = plan(
            PlanInput {
                remote: &t,
                synced: &t,
                local: &local,
                delayed: &empty,
                restore: &restore,
                excluded: &Excluded::none(),
                suspended: &empty,
            },
            &labels(&words),
            &mut Ids(0),
        );
        assert!(!p.publish);
        assert!(p.skip.is_empty());
        assert!(p.merged.contains(&id(3)) && !p.disk.contains(&id(3)));
    }

    #[test]
    fn suspended_changes_are_held_on_their_own() {
        let t = base();
        let mut local = t.clone();
        // A changed file to hold, a new file to hold, and an ordinary change next to them.
        local.insert(id(2), Node::file(id(1), "a", file(42)));
        local.insert(id(5), Node::file(ROOT, "b.locked", file(5)));
        local.insert(id(6), Node::file(ROOT, "c", file(6)));
        let suspended: BTreeSet<ItemId> = [id(2), id(5)].into();
        let empty = BTreeSet::new();
        let words = LabelWords::default();
        let p = plan(
            PlanInput {
                remote: &t,
                synced: &t,
                local: &local,
                delayed: &empty,
                restore: &empty,
                excluded: &Excluded::none(),
                suspended: &suspended,
            },
            &labels(&words),
            &mut Ids(0),
        );
        assert!(p.publish, "the ordinary change goes out");
        assert_eq!(p.merged.get(&id(2)), t.get(&id(2)), "the synced version");
        assert!(!p.merged.contains(&id(5)), "the new file is left out");
        assert!(p.merged.contains(&id(6)));
        // The executor starts from the disk as it is and leaves both alone.
        assert_eq!(p.disk.get(&id(2)), local.get(&id(2)));
        assert_eq!(p.disk.get(&id(5)), local.get(&id(5)));
        assert!(p.skip.contains(&id(2)) && p.skip.contains(&id(5)));
        assert!(!p.skip.contains(&id(6)));
        assert!(p.local_deletes.is_empty());
        // A held file deleted afterwards is no delete either.
        local.remove(&id(2));
        let p = plan(
            PlanInput {
                remote: &t,
                synced: &t,
                local: &local,
                delayed: &empty,
                restore: &empty,
                excluded: &Excluded::none(),
                suspended: &suspended,
            },
            &labels(&words),
            &mut Ids(0),
        );
        assert!(p.local_deletes.is_empty());
        assert!(p.merged.contains(&id(2)) && !p.disk.contains(&id(2)));
    }

    fn plan_held(remote: &Tree, local: &Tree, held: &BTreeSet<ItemId>) -> Plan {
        let empty = BTreeSet::new();
        let words = LabelWords::default();
        plan(
            PlanInput {
                remote,
                synced: &base(),
                local,
                delayed: &empty,
                restore: &empty,
                excluded: &Excluded::none(),
                suspended: held,
            },
            &labels(&words),
            &mut Ids(0),
        )
    }

    #[test]
    fn a_held_change_moved_into_git_by_another_device_is_no_local_work_to_keep() {
        // Another device renamed `d/` to `.git` (version 0.1.0); `d/a` is held here.
        let mut remote = base();
        remote.insert(id(1), Node::dir(ROOT, ".git"));
        let mut local = base();
        local.insert(id(2), Node::file(id(1), "a", file(42)));
        let held: BTreeSet<ItemId> = [id(2)].into();
        let p = plan_held(&remote, &local, &held);
        assert!(p.copies.is_empty() && p.rekeys.is_empty(), "no copy of it");
        assert!(
            p.merged
                .iter()
                .all(|(_, n)| n.kind.file() != Some(&file(42))),
            "the held version is in no tree to publish"
        );
        assert!(p.skip.contains(&id(2)));
    }

    #[test]
    fn a_directory_another_device_deleted_stays_while_it_holds_a_held_change() {
        let mut remote = base();
        remote.remove(&id(2));
        remote.remove(&id(1));
        let mut local = base();
        local.insert(id(2), Node::file(id(1), "a", file(42)));
        let held: BTreeSet<ItemId> = [id(2)].into();
        let p = plan_held(&remote, &local, &held);
        assert!(!p.merged.contains(&id(1)) && !p.merged.contains(&id(2)));
        assert!(
            p.skip.contains(&id(1)),
            "the directory is not deleted under it"
        );
        assert!(p.skip.contains(&id(2)));
        assert_eq!(held_ancestors(&p.disk, &p.merged, &held), [id(1)].into());
    }

    // ADR 0003, section 6: a copy the plan makes to keep local work in a notes folder is cut to
    // 255 UTF-8 bytes like every other copy there, so it is a note again.
    #[test]
    fn a_kept_copy_in_a_notes_folder_fits_a_note_name() {
        use hangar_drive_protocol::profile::{
            is_note_name, FolderProfile, GENERAL_SCOPE, MAX_NOTE_NAME_BYTES,
        };
        let name = format!("{}.md", "\u{e4}".repeat(120));
        let mut synced = Tree::new();
        synced.insert(id(1), Node::dir(ROOT, GENERAL_SCOPE));
        synced.insert(id(2), Node::file(id(1), name.clone(), file(2)));
        // Changed here; another device moved it into a `.git` and put a new note at its name.
        let mut local = synced.clone();
        local.insert(id(2), Node::file(id(1), name.clone(), file(42)));
        let mut remote = synced.clone();
        remote.insert(id(3), Node::dir(id(1), ".git"));
        remote.insert(id(2), Node::file(id(3), name.clone(), file(2)));
        remote.insert(id(4), Node::file(id(1), name.clone(), file(4)));
        let empty = BTreeSet::new();
        let words = LabelWords::default();
        let excluded = Excluded::none().with_profile(FolderProfile::HangarNote1);
        let p = plan(
            PlanInput {
                remote: &remote,
                synced: &synced,
                local: &local,
                delayed: &empty,
                restore: &empty,
                excluded: &excluded,
                suspended: &empty,
            },
            &labels(&words),
            &mut Ids(0),
        );
        let copies: Vec<&Node> = p
            .copies
            .iter()
            .filter_map(|c| p.merged.get(&c.copy))
            .collect();
        assert_eq!(copies.len(), 1, "{:?}", p.copies);
        let copy = &copies[0].name;
        assert!(copy.len() <= MAX_NOTE_NAME_BYTES, "{} bytes", copy.len());
        assert!(is_note_name(copy), "{copy}");
    }

    /// `d/.git/config` and `d/.git/HEAD` in the base and on the server, as a device of version
    /// 0.1.0 synced them; the scan of a newer device never sees them.
    fn with_git() -> Tree {
        let mut t = base();
        t.insert(id(20), Node::dir(id(1), ".git"));
        t.insert(id(21), Node::file(id(20), "config", file(21)));
        t.insert(id(22), Node::file(id(20), "HEAD", file(22)));
        t
    }

    fn plan_of(remote: &Tree, synced: &Tree, local: &Tree) -> Plan {
        let empty = BTreeSet::new();
        let words = LabelWords::default();
        plan(
            PlanInput {
                remote,
                synced,
                local,
                delayed: &empty,
                restore: &empty,
                excluded: &Excluded::none(),
                suspended: &empty,
            },
            &labels(&words),
            &mut Ids(0),
        )
    }

    #[test]
    fn git_entries_the_scan_leaves_out_are_never_a_delete() {
        let t = with_git();
        let p = plan_of(&t, &t, &base());
        assert!(
            !p.publish,
            "nothing to publish: the .git entries are carried over"
        );
        assert_eq!(p.merged, t);
        assert!(p.local_deletes.is_empty());
        assert_eq!(p.disk, base(), "the executor's start never holds them");
        for n in [20, 21, 22] {
            assert!(p.skip.contains(&id(n)));
        }
    }

    #[test]
    fn git_entries_another_device_changes_are_never_applied() {
        let synced = with_git();
        // Changed, added and deleted on the server by an older device.
        let mut remote = with_git();
        remote.insert(id(21), Node::file(id(20), "config", file(41)));
        remote.insert(id(23), Node::file(id(20), "hooks-pre-commit", file(23)));
        remote.remove(&id(22));
        // And a new repository at the root, which this device never had.
        remote.insert(id(30), Node::dir(ROOT, ".git"));
        remote.insert(id(31), Node::file(id(30), "config", file(31)));
        let p = plan_of(&remote, &synced, &base());
        assert!(!p.publish, "the server's version stays as it is");
        assert_eq!(p.merged, remote);
        assert!(p.local_deletes.is_empty());
        assert_eq!(p.disk, base());
        for n in [20, 21, 23, 30, 31] {
            assert!(p.skip.contains(&id(n)), "{n} is never written");
        }
    }

    #[test]
    fn a_deleted_directory_takes_its_git_entries_along() {
        let t = with_git();
        let mut local = base();
        local.remove(&id(2));
        local.remove(&id(1));
        let p = plan_of(&t, &t, &local);
        assert!(p.publish);
        for n in [1, 2, 20, 21, 22] {
            assert!(!p.merged.contains(&id(n)), "{n} goes with d/");
        }
        assert!(p.merged.contains(&id(3)));
    }

    /// This disk moved a file the server has elsewhere into a directory another device moved
    /// into an excluded one: the copy of the directory holds the file itself, not a second one
    /// next to the server's (fault simulation with an excluded directory, seed 1538).
    #[test]
    fn a_file_moved_into_a_directory_that_leaves_is_kept_once() {
        use crate::exclusions::Place;
        let rule = Excluded::of([&Place {
            parent: id(1),
            name: "node_modules".into(),
        }]);
        let mut synced = Tree::new();
        synced.insert(id(1), Node::dir(ROOT, "web"));
        synced.insert(id(2), Node::dir(id(1), "node_modules"));
        synced.insert(id(3), Node::dir(id(1), "lib"));
        synced.insert(id(4), Node::file(id(3), "old.txt", file(4)));
        synced.insert(id(5), Node::file(ROOT, "x.txt", file(5)));
        let mut remote = synced.clone();
        remote.insert(id(3), Node::dir(id(2), "lib"));
        let mut local = without_ignored(&synced, &rule);
        local.insert(id(5), Node::file(id(3), "y.txt", file(5)));
        let words = LabelWords::default();
        let none = BTreeSet::new();
        let p = plan(
            PlanInput {
                remote: &remote,
                synced: &synced,
                local: &local,
                restore: &none,
                delayed: &none,
                suspended: &none,
                excluded: &rule,
            },
            &labels(&words),
            &mut Ids(0),
        );
        let holds: Vec<String> = p
            .merged
            .iter()
            .filter(|(_, n)| n.kind == NodeKind::File(file(5)))
            .filter_map(|(id, _)| p.merged.path_string(id))
            .collect();
        assert_eq!(holds, vec!["web/lib/y.txt".to_owned()]);
        assert!(p.merged.contains(&id(5)), "the file keeps its item");
        assert_eq!(p.disk.get(&id(5)), p.merged.get(&id(5)));
    }

    /// Fault simulation with an excluded directory, seed 447: a file this device moved into a
    /// directory another device moves into an excluded one, while a new file took its old name.
    /// Before, the target held the name twice and did not encode.
    #[test]
    fn a_file_moved_into_a_directory_that_leaves_never_meets_the_one_that_took_its_name() {
        use crate::exclusions::Place;
        let mut synced = Tree::new();
        synced.insert(id(1), Node::dir(ROOT, "p"));
        synced.insert(id(2), Node::file(ROOT, "a.txt", file(2)));
        synced.insert(id(3), Node::dir(ROOT, "node_modules"));
        // Another device moves `p` into the excluded `node_modules`.
        let mut remote = synced.clone();
        remote.insert(id(1), Node::dir(id(3), "p"));
        // Here `a.txt` went into `p`, and a new `a.txt` took its name at the root.
        let mut local = synced.clone();
        local.remove(&id(3));
        local.insert(id(2), Node::file(id(1), "a.txt", file(2)));
        local.insert(id(5), Node::file(ROOT, "a.txt", file(5)));
        let rule = Excluded::of([&Place {
            parent: ROOT,
            name: "node_modules".into(),
        }]);
        let empty = BTreeSet::new();
        let words = LabelWords::default();
        let p = plan(
            PlanInput {
                remote: &remote,
                synced: &synced,
                local: &local,
                delayed: &empty,
                restore: &empty,
                excluded: &rule,
                suspended: &empty,
            },
            &labels(&words),
            &mut Ids(0),
        );
        assert_eq!(p.merged.check(), Ok(()));
        // The moved file stays in the copy of `p` under its own ID, so nothing meets the new
        // `a.txt` at the root.
        assert_eq!(p.merged.path_string(&id(2)).as_deref(), Some("p/a.txt"));
        assert_eq!(p.merged.path_string(&id(5)).as_deref(), Some("a.txt"));
        assert!(p.copies.is_empty(), "{:?}", p.copies);
    }
}
