//! The state of each requested path of a notes folder (ADR 0003, section 8), the service behind
//! the local contract's `items/status`: the transport (step 4) parses the request and maps the
//! answer onto the wire, everything else is here.
//!
//! The state of a path, first rule that applies:
//!
//! | State | When |
//! | --- | --- |
//! | `notSynced` | not part of the folder: unknown, excluded, too large for notes, cannot sync here, not a file |
//! | `conflict` | the file is in a conflict group (original or copy) |
//! | `paused` | a change waits and cannot move: the person paused, a decision is open, or the scope lock is held |
//! | `offline` | a change waits and cannot move: the server is unreachable |
//! | `pending` | a change waits and will move by itself, or the hashes do not match yet |
//! | `synced` | the file on disk is the version in the synced tree, nothing waits for it, and the caller's hash matches the version Drive synced |
//!
//! - **Fresh on request:** every path is looked at through the file system port, which on the
//!   real root opens every directory from the root through handles; no content is read. A size,
//!   modification time or file ID other than the index's is a change that waits (`up`).
//! - **The hash:** the caller's SHA-256 goes through `HMAC(k_local, .)` and is compared in
//!   constant time with the MAC stored for the synced content ([`crate::content_mac`]). No
//!   answer ever holds a hash, and no hash is logged or kept.
//! - **Paths:** matched by the name policy, exact bytes first, else the NFC comparison key
//!   (ADR 0001, section 7), per component.
//! - **Requests:** at most [`MAX_ITEMS`]; one malformed path or hash, or a path asked for twice
//!   (by the name policy), fails the whole request, so a caller's bug shows instead of answering
//!   a part, and one request never tests more than one guess of a note's hash.
//! - **No look off the list:** a path off the profile's list or left out by the ignore rules or
//!   an exclusion answers `notSynced` `excluded` before the disk is looked at, whether an entry
//!   is there or not, so the status is no oracle for what else lies in the folder.

use std::collections::{BTreeMap, BTreeSet};

use hangar_drive_protocol::ids::{FolderId, ItemId};
use hangar_drive_protocol::name::{check_name, comparison_key, is_ignored_path};
use hangar_drive_protocol::object::EntryKind;
use hangar_drive_protocol::profile::{FolderProfile, Verdict};

use crate::content_mac::MacKey;
use crate::exclusions::Excluded;
use crate::folder::FolderState;
use crate::ports::{EntryType, FileSystem, Stat, Store, StoreError};
use crate::tree::{NameIndex, Node, Tree};

/// The most items of one request (ADR 0003, L4).
pub const MAX_ITEMS: usize = 256;
/// The longest path, in UTF-8 bytes.
pub const MAX_PATH_BYTES: usize = 1024;
/// The most components of a path.
pub const MAX_COMPONENTS: usize = 16;
/// The most other members of a conflict group an answer names.
pub const MAX_CONFLICT_WITH: usize = 16;

/// One requested item: a path relative to the folder, `/` as separator, and the SHA-256 of the
/// version the caller holds as 64 lowercase hex digits. The hash stays out of `Debug`.
#[derive(Clone, PartialEq, Eq)]
pub struct ItemQuery {
    /// The path.
    pub path: String,
    /// The SHA-256 of the caller's plaintext, lowercase hex.
    pub sha256: String,
}

impl std::fmt::Debug for ItemQuery {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ItemQuery")
            .field("path", &self.path)
            .finish_non_exhaustive()
    }
}

/// Which way a waiting change moves.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    /// From this device to the server.
    Up,
    /// From the server to this device.
    Down,
    /// Both.
    Both,
}

impl Direction {
    fn of(up: bool, down: bool) -> Option<Self> {
        match (up, down) {
            (true, true) => Some(Self::Both),
            (true, false) => Some(Self::Up),
            (false, true) => Some(Self::Down),
            (false, false) => None,
        }
    }

    fn includes_down(self) -> bool {
        matches!(self, Self::Down | Self::Both)
    }
}

/// Why a waiting change cannot move ([`ItemState::Paused`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PauseReason {
    /// The person paused syncing, or this folder.
    Paused,
    /// A decision of the person is open: the folder stopped, or the item is held for a question
    /// (mass delete, incoming delete, a file that looks encrypted).
    NeedsAttention,
    /// The scope lock of the item's scope is held by another program (ADR 0003, section 7).
    Locked,
}

/// Why a path is not part of the folder ([`ItemState::NotSynced`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NotSyncedReason {
    /// Drive knows no entry at the path, neither in its trees nor on the disk.
    Unknown,
    /// Off the profile's list, or left out by the ignore rules or an exclusion.
    Excluded,
    /// Beyond a limit of the profile.
    TooLargeForNotes,
    /// Cannot be synced on this device (ADR 0001, section 7).
    CannotSync,
    /// A directory, a link or another entry that is no regular file.
    NotAFile,
}

/// The state of one path (module docs). Never holds a hash.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ItemState {
    /// The file on disk is the synced version, nothing waits, and the caller's hash matches.
    Synced,
    /// A change waits and will move by itself; without a direction, only the hashes do not
    /// match yet.
    Pending {
        /// Which way, if a change waits.
        direction: Option<Direction>,
    },
    /// A change waits and cannot move: the server is unreachable.
    Offline {
        /// Which way.
        direction: Direction,
    },
    /// A change waits and cannot move.
    Paused {
        /// Why.
        reason: PauseReason,
        /// Which way.
        direction: Direction,
    },
    /// The file is in a conflict group.
    Conflict {
        /// The paths of the other members, at most [`MAX_CONFLICT_WITH`].
        with: Vec<String>,
    },
    /// Not part of the folder.
    NotSynced(NotSyncedReason),
}

/// The answer for one requested item: its path as requested, and its state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ItemStatus {
    /// The path as the request named it.
    pub path: String,
    /// The state.
    pub state: ItemState,
}

/// Why a request was refused as a whole.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ItemStatusError {
    /// More than [`MAX_ITEMS`] items.
    #[error("more than {MAX_ITEMS} items")]
    TooMany,
    /// The item at this index has a path outside the rule.
    #[error("item {0} has an invalid path")]
    InvalidPath(usize),
    /// The item at this index has a hash that is not 64 lowercase hex digits.
    #[error("item {0} has an invalid hash")]
    InvalidHash(usize),
    /// The folder is not synced on this device.
    #[error("the folder is not synced on this device")]
    UnknownFolder,
    /// The index failed.
    #[error(transparent)]
    Store(#[from] StoreError),
}

/// What the engine as a whole says about moving changes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Conditions {
    /// The person paused all syncing.
    pub paused: bool,
    /// The server is reachable.
    pub online: bool,
}

/// What one folder knows, borrowed from [`crate::folder::FolderSync::status_look`].
#[derive(Debug)]
pub struct FolderLook<'a> {
    /// The folder.
    pub folder: FolderId,
    /// Its profile.
    pub profile: FolderProfile,
    /// The tree of the verified server head.
    pub remote: &'a Tree,
    /// The merge base: the versions synced.
    pub synced: &'a Tree,
    /// The disk at the last scan.
    pub local: &'a Tree,
    /// The file ID of each local item at the last scan.
    pub file_ids: &'a BTreeMap<ItemId, u128>,
    /// Items this device cannot hold, with the reason.
    pub cannot_sync: &'a BTreeMap<ItemId, String>,
    /// Local items the last plan held back as too large for the profile.
    pub profile_held: &'a BTreeSet<ItemId>,
    /// What the folder leaves out (exclusions, ignore file, profile).
    pub excluded: Excluded,
    /// The folder's state.
    pub state: FolderState,
    /// Items held for a decision of the person.
    pub attention: BTreeSet<ItemId>,
    /// Scopes whose lock failed long enough to count as paused ([`crate::scope_lock`]).
    pub locked_scopes: Vec<String>,
    /// The modification time tolerance of the root.
    pub tolerance_ms: i64,
}

/// A request item that passed the checks.
struct Parsed {
    components: Vec<String>,
    sha256: [u8; 32],
}

/// Whether `path` follows the rule of the local contract (the one Hangar Note checks every
/// answer with): not empty, at most [`MAX_PATH_BYTES`] bytes and [`MAX_COMPONENTS`] components,
/// no leading `/`, no `\`, no control character, no empty, `.` or `..` component, no drive
/// prefix, no `:`, and every component a name of the name policy that the listing of this
/// platform accepts ([`crate::localfs::name_problem`]).
fn parse_path(path: &str) -> Option<Vec<String>> {
    if path.is_empty()
        || path.len() > MAX_PATH_BYTES
        || path.starts_with('/')
        || path.contains('\\')
        || path.chars().any(char::is_control)
    {
        return None;
    }
    let components: Vec<String> = path.split('/').map(str::to_owned).collect();
    if components.len() > MAX_COMPONENTS {
        return None;
    }
    let first = components.first()?;
    let mut first_chars = first.chars();
    if let (Some(letter), Some(':')) = (first_chars.next(), first_chars.next()) {
        if letter.is_ascii_alphabetic() {
            return None;
        }
    }
    components
        .iter()
        .all(|c| {
            !c.is_empty()
                && c != "."
                && c != ".."
                // A `:` names an alternate data stream on NTFS (`Plan.md:Zone.Identifier`); no
                // name of the profile holds one, so it is refused on every platform.
                && !c.contains(':')
                && check_name(c).is_ok()
                // The names the listing of this platform refuses (Windows device names, `?`,
                // a trailing dot): no entry of the folder can carry one.
                && crate::localfs::name_problem(c).is_none()
        })
        .then_some(components)
}

/// Whether `path` follows the rule of the engine ([`parse_path`]): the rule of the local
/// contract's `wire` module plus the names no entry of a notes folder can carry. A path the wire
/// rule admits and this refuses names nothing the engine could hold, so the app answers it as
/// unknown.
pub fn path_is_valid(path: &str) -> bool {
    parse_path(path).is_some()
}

/// 64 lowercase hex digits as 32 bytes.
fn parse_sha256(hex: &str) -> Option<[u8; 32]> {
    let bytes = hex.as_bytes();
    if bytes.len() != 64 {
        return None;
    }
    let digit = |b: u8| match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        _ => None,
    };
    let mut out = [0u8; 32];
    for (slot, [high, low]) in out.iter_mut().zip(bytes.as_chunks::<2>().0) {
        *slot = digit(*high)? << 4 | digit(*low)?;
    }
    Some(out)
}

/// Checks every item first: one bad item refuses the request.
fn parse_all(items: &[ItemQuery]) -> Result<Vec<Parsed>, ItemStatusError> {
    if items.len() > MAX_ITEMS {
        return Err(ItemStatusError::TooMany);
    }
    // The comparison keys of the paths so far: a path asked for twice (by its exact bytes or
    // its NFC form, as paths match) refuses the request, so one request tests one guess of a
    // note's hash, not 256 (security review M1).
    let mut seen = BTreeSet::new();
    items
        .iter()
        .enumerate()
        .map(|(i, item)| {
            let components = parse_path(&item.path).ok_or(ItemStatusError::InvalidPath(i))?;
            let key: Vec<String> = components.iter().map(|c| comparison_key(c)).collect();
            if !seen.insert(key) {
                return Err(ItemStatusError::InvalidPath(i));
            }
            let sha256 = parse_sha256(&item.sha256).ok_or(ItemStatusError::InvalidHash(i))?;
            Ok(Parsed { components, sha256 })
        })
        .collect()
}

/// The other members of the conflict group of `id` in `tree`, if it is in one: the original
/// first, then the copies in the order of their IDs.
fn conflict_members(tree: &Tree, id: &ItemId, ignored: &BTreeSet<ItemId>) -> Vec<ItemId> {
    let original = match tree.get(id).and_then(|n| n.conflict_of) {
        Some(o) if tree.contains(&o) && !ignored.contains(&o) => o,
        _ => *id,
    };
    let copies: Vec<ItemId> = tree
        .iter()
        .filter(|(c, n)| n.conflict_of == Some(original) && !ignored.contains(c))
        .map(|(c, _)| *c)
        .collect();
    if copies.is_empty() {
        return Vec::new();
    }
    std::iter::once(original)
        .chain(copies)
        .filter(|m| m != id)
        .collect()
}

/// Whether the disk's entry differs from the local tree's version of `id`: size, modification
/// time beyond the tolerance, kind, or file ID.
fn fresh_differs(look: &FolderLook<'_>, id: &ItemId, node: Option<&Node>, fresh: &Stat) -> bool {
    let Some(version) = node.and_then(|n| n.kind.file()) else {
        return true;
    };
    let known_id = look.file_ids.get(id).copied();
    fresh.kind != EntryType::File
        || fresh.size != version.size
        || (fresh.mtime_ms - version.mtime_ms).abs() > look.tolerance_ms
        || (known_id.is_some() && fresh.file_id != known_id)
}

/// The state of each item of `items`, in request order (module docs). `key` is `k_local`, if
/// this device has one; without it, or before the index's MACs are bound to it, no path is
/// `synced`.
pub fn items_status(
    look: &FolderLook<'_>,
    fs: &dyn FileSystem,
    store: &dyn Store,
    key: Option<&MacKey>,
    conditions: Conditions,
    items: &[ItemQuery],
) -> Result<Vec<ItemStatus>, ItemStatusError> {
    let parsed = parse_all(items)?;
    if parsed.is_empty() {
        return Ok(Vec::new());
    }
    let key = match key {
        Some(k) if k.is_bound(store)? => Some(k),
        _ => None,
    };
    let local_index = NameIndex::new(look.local);
    let remote_index = NameIndex::new(look.remote);
    let synced_index = NameIndex::new(look.synced);
    let ignored = crate::ignored::ignored_items(look.local, &look.excluded);
    let excluded_paths = look.excluded.paths_in(look.local);
    let mut out = Vec::with_capacity(parsed.len());
    for (item, query) in parsed.iter().zip(items) {
        let state = item_state(
            look,
            fs,
            store,
            key,
            conditions,
            item,
            Lookups {
                local: &local_index,
                remote: &remote_index,
                synced: &synced_index,
                ignored: &ignored,
                excluded_paths: &excluded_paths,
            },
        )?;
        out.push(ItemStatus {
            path: query.path.clone(),
            state,
        });
    }
    Ok(out)
}

/// The indexes one request builds once for all its items.
#[derive(Clone, Copy)]
struct Lookups<'r, 't> {
    local: &'r NameIndex<'t>,
    remote: &'r NameIndex<'t>,
    synced: &'r NameIndex<'t>,
    ignored: &'r BTreeSet<ItemId>,
    excluded_paths: &'r crate::exclusions::ExcludedPaths,
}

fn item_state(
    look: &FolderLook<'_>,
    fs: &dyn FileSystem,
    store: &dyn Store,
    key: Option<&MacKey>,
    conditions: Conditions,
    item: &Parsed,
    lookups: Lookups<'_, '_>,
) -> Result<ItemState, ItemStatusError> {
    use NotSyncedReason as R;
    let path = &item.components;
    let id = lookups
        .local
        .lookup_exact(path)
        .or_else(|| lookups.remote.lookup_exact(path))
        .or_else(|| lookups.synced.lookup_exact(path));
    let local_node = id.as_ref().and_then(|i| look.local.get(i));
    let node = local_node
        .or_else(|| id.as_ref().and_then(|i| look.remote.get(i)))
        .or_else(|| id.as_ref().and_then(|i| look.synced.get(i)));
    // The disk's names where the local tree knows the entry, so a request in another
    // normalization looks at the very file.
    let disk_path = id
        .as_ref()
        .and_then(|i| look.local.path(i))
        .unwrap_or_else(|| path.clone());

    // 1a. Off the list or left out, by the path alone: answered before the disk is looked at,
    // so a present and a missing entry there read the same (security review N2). Both the
    // requested names and the disk's are checked. A path the list allows as a directory goes
    // on, so a scope answers `notAFile`.
    let excluded_as = |p: &[String], kind: EntryKind| {
        look.profile.verdict(p, kind, 0) == Verdict::Excluded
            || lookups
                .excluded_paths
                .covers_entry(p, kind == EntryKind::Directory)
    };
    let left_out = [path, &disk_path].into_iter().any(|p| {
        is_ignored_path(p)
            || (excluded_as(p, EntryKind::File) && excluded_as(p, EntryKind::Directory))
    }) || id.is_some_and(|i| lookups.ignored.contains(&i));
    if left_out {
        return Ok(ItemState::NotSynced(R::Excluded));
    }

    // `Err`: the entry could not be looked at (locked, denied); it is never `synced` then.
    let fresh = fs.stat(&disk_path);
    let on_disk = fresh.as_ref().ok().copied().flatten();

    // 1. Not part of the folder.
    let Some(kind) = node
        .map(|n| {
            if n.is_dir() {
                EntryType::Directory
            } else {
                EntryType::File
            }
        })
        .or(on_disk.map(|s| s.kind))
    else {
        return Ok(ItemState::NotSynced(R::Unknown));
    };
    match kind {
        EntryType::File => {}
        EntryType::Directory | EntryType::Symlink | EntryType::Other => {
            return Ok(ItemState::NotSynced(R::NotAFile))
        }
        EntryType::Reparse | EntryType::System => return Ok(ItemState::NotSynced(R::CannotSync)),
    }
    let size = node
        .and_then(|n| n.kind.file())
        .map(|v| v.size)
        .or(on_disk.map(|s| s.size))
        .unwrap_or(0);
    // 1b. The entry as the file it is: an exclusion of a file at the path, then the verdict
    // with its size (a scope's name as a file is off the list; a note beyond its limit is too
    // large).
    if lookups.excluded_paths.covers_entry(&disk_path, false) {
        return Ok(ItemState::NotSynced(R::Excluded));
    }
    match look.profile.verdict(&disk_path, EntryKind::File, size) {
        Verdict::Excluded => return Ok(ItemState::NotSynced(R::Excluded)),
        Verdict::TooLarge => return Ok(ItemState::NotSynced(R::TooLargeForNotes)),
        Verdict::Included => {}
    }
    if let Some(i) = &id {
        if look.profile_held.contains(i) {
            return Ok(ItemState::NotSynced(R::TooLargeForNotes));
        }
        if let Some(reason) = look.cannot_sync.get(i) {
            return Ok(ItemState::NotSynced(match reason.as_str() {
                crate::profiled::CANNOT_SYNC_TOO_LARGE => R::TooLargeForNotes,
                crate::profiled::CANNOT_SYNC_EXCLUDED => R::Excluded,
                _ => R::CannotSync,
            }));
        }
    }

    // 2. A conflict group, by the local tree as the window shows it.
    if let Some(i) = &id {
        let members = conflict_members(look.local, i, lookups.ignored);
        if !members.is_empty() {
            let with = members
                .iter()
                .filter_map(|m| look.local.path_string(m))
                .take(MAX_CONFLICT_WITH)
                .collect();
            return Ok(ItemState::Conflict { with });
        }
    }

    // 3. to 5. A change that waits, and why it cannot move.
    let up = match &id {
        Some(i) => {
            local_node != look.synced.get(i)
                || match &fresh {
                    Ok(Some(stat)) => fresh_differs(look, i, local_node, stat),
                    // Gone from the disk while the local tree has it: a delete waits.
                    Ok(None) => local_node.is_some(),
                    Err(_) => false,
                }
        }
        // Unknown to every tree but on the disk: a new file the scan has not seen yet.
        None => on_disk.is_some(),
    };
    let down = id.is_some_and(|i| look.remote.get(&i) != look.synced.get(&i));
    if let Some(direction) = Direction::of(up, down) {
        let attention = matches!(look.state, FolderState::Stopped(_))
            || id.is_some_and(|i| look.attention.contains(&i));
        let locked = direction.includes_down()
            && crate::scope_lock::scope_of(look.profile, &disk_path)
                .is_some_and(|scope| look.locked_scopes.iter().any(|s| s == scope));
        let reason = if conditions.paused || look.state == FolderState::Paused {
            Some(PauseReason::Paused)
        } else if attention {
            Some(PauseReason::NeedsAttention)
        } else if locked {
            Some(PauseReason::Locked)
        } else {
            None
        };
        return Ok(match reason {
            Some(reason) => ItemState::Paused { reason, direction },
            None if !conditions.online => ItemState::Offline { direction },
            None => ItemState::Pending {
                direction: Some(direction),
            },
        });
    }

    // 6. Nothing waits: `synced` only when the caller's hash is the synced version's.
    let not_yet = ItemState::Pending { direction: None };
    let (Some(i), Some(key), Ok(Some(_))) = (&id, key, &fresh) else {
        return Ok(not_yet);
    };
    let Some(version) = look.synced.get(i).and_then(|n| n.kind.file()) else {
        return Ok(not_yet);
    };
    let Some(stored) = store.content_mac(&look.folder, &version.content)? else {
        return Ok(not_yet);
    };
    Ok(if key.matches(&item.sha256, &stored) {
        ItemState::Synced
    } else {
        not_yet
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_follow_the_rule_of_the_contract() {
        for good in [
            "general/Einkauf.md",
            "3f2a9c0e5b7d41e8a6c4f0b2d9e1a7c3/Plan.md",
            "general/.trash/x.md",
            "a",
        ] {
            assert!(parse_path(good).is_some(), "{good}");
        }
        let long = "a/".repeat(MAX_COMPONENTS) + "a";
        let too_long = "a".repeat(MAX_PATH_BYTES + 1);
        for bad in [
            "",
            "/general/a.md",
            "general//a.md",
            "general/a.md/",
            "general/./a.md",
            "general/../a.md",
            "general\\a.md",
            "C:/a.md",
            "c:a.md",
            "general/a\u{0}.md",
            "general/a\n.md",
            long.as_str(),
            too_long.as_str(),
        ] {
            assert!(parse_path(bad).is_none(), "{bad:?}");
        }
    }

    #[test]
    fn hashes_are_64_lowercase_hex_digits() {
        let good = "0c1d2e3f405162738495a6b7c8d9eaf0b1c2d3e4f5061728394a5b6c7d8e9f00";
        let bytes = parse_sha256(good).unwrap();
        assert_eq!(bytes[0], 0x0c);
        assert_eq!(bytes[31], 0x00);
        for bad in [
            "",
            &good[..63],
            &format!("{good}0"),
            &good.to_uppercase(),
            &format!("{}g", &good[..63]),
            &format!("{} ", &good[..63]),
        ] {
            assert!(parse_sha256(bad).is_none(), "{bad:?}");
        }
    }

    #[test]
    fn one_bad_item_refuses_the_request_and_257_items_are_too_many() {
        let ok = |path: &str| ItemQuery {
            path: path.into(),
            sha256: "00".repeat(32),
        };
        let mut items = vec![ok("general/a.md"), ok("general/b.md")];
        assert!(parse_all(&items).is_ok());
        items[1].sha256 = "zz".repeat(32);
        assert_eq!(
            parse_all(&items).err(),
            Some(ItemStatusError::InvalidHash(1))
        );
        items[1] = ok("../b.md");
        assert_eq!(
            parse_all(&items).err(),
            Some(ItemStatusError::InvalidPath(1))
        );
        let full: Vec<ItemQuery> = (0..MAX_ITEMS)
            .map(|n| ok(&format!("general/{n}.md")))
            .collect();
        assert_eq!(parse_all(&full).map(|p| p.len()).ok(), Some(MAX_ITEMS));
        let over: Vec<ItemQuery> = (0..=MAX_ITEMS)
            .map(|n| ok(&format!("general/{n}.md")))
            .collect();
        assert_eq!(parse_all(&over).err(), Some(ItemStatusError::TooMany));
    }

    use crate::memory::{MemFs, MemStore};
    use crate::tree::{ContentKey, FileVersion, ROOT};
    use sha2::{Digest, Sha256};

    const GENERAL: ItemId = ItemId::from_bytes([1; 16]);
    const NOTE: ItemId = ItemId::from_bytes([2; 16]);
    const COPY: ItemId = ItemId::from_bytes([3; 16]);
    const TEXT: &[u8] = b"marker note";

    fn p(path: &str) -> Vec<String> {
        path.split('/').map(str::to_owned).collect()
    }

    fn sha_hex(data: &[u8]) -> String {
        Sha256::digest(data)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect()
    }

    /// A notes folder with `general/Plan.md` synced: disk, local, synced and remote tree agree,
    /// and the index holds the MAC of its plaintext under `key`.
    struct Setup {
        fs: MemFs,
        store: MemStore,
        key: MacKey,
        tree: Tree,
        file_ids: BTreeMap<ItemId, u128>,
        cannot_sync: BTreeMap<ItemId, String>,
        held: BTreeSet<ItemId>,
    }

    impl Setup {
        fn new() -> Self {
            let fs = MemFs::new(false);
            assert!(fs.user_mkdir(&p("general")));
            assert!(fs.user_write(&p("general/Plan.md"), TEXT));
            let mut setup = Self {
                fs,
                store: MemStore::new(),
                key: MacKey::from_bytes(&[9; 32]),
                tree: Tree::new(),
                file_ids: BTreeMap::new(),
                cannot_sync: BTreeMap::new(),
                held: BTreeSet::new(),
            };
            setup.tree.insert(GENERAL, Node::dir(ROOT, "general"));
            setup.add_file(NOTE, "Plan.md", ContentKey([5; 32]));
            setup.key.bind(&mut setup.store).unwrap();
            let sha: [u8; 32] = Sha256::digest(TEXT).into();
            setup
                .store
                .put_content_macs(
                    &FOLDER,
                    &[(ContentKey([5; 32]), setup.key.mac(&sha).unwrap())],
                )
                .unwrap();
            setup
        }

        /// A file of the disk under `general` in the trees, with its metadata.
        fn add_file(&mut self, id: ItemId, name: &str, content: ContentKey) {
            let stat = self
                .fs
                .stat(&p(&format!("general/{name}")))
                .unwrap()
                .unwrap();
            self.tree.insert(
                id,
                Node::file(
                    GENERAL,
                    name,
                    FileVersion {
                        size: stat.size,
                        mtime_ms: stat.mtime_ms,
                        executable: false,
                        content,
                    },
                ),
            );
            self.file_ids.insert(id, stat.file_id.unwrap());
        }

        fn look<'a>(
            &'a self,
            local: &'a Tree,
            synced: &'a Tree,
            remote: &'a Tree,
        ) -> FolderLook<'a> {
            FolderLook {
                folder: FOLDER,
                profile: FolderProfile::HangarNote1,
                remote,
                synced,
                local,
                file_ids: &self.file_ids,
                cannot_sync: &self.cannot_sync,
                profile_held: &self.held,
                excluded: Excluded::none().with_profile(FolderProfile::HangarNote1),
                state: FolderState::Active,
                attention: BTreeSet::new(),
                locked_scopes: Vec::new(),
                tolerance_ms: 0,
            }
        }

        fn ask_with(
            &self,
            look: &FolderLook<'_>,
            conditions: Conditions,
            path: &str,
            data: &[u8],
        ) -> ItemState {
            let items = [ItemQuery {
                path: path.into(),
                sha256: sha_hex(data),
            }];
            let mut out = items_status(
                look,
                &self.fs,
                &self.store,
                Some(&self.key),
                conditions,
                &items,
            )
            .unwrap();
            assert_eq!(out.len(), 1);
            assert_eq!(out[0].path, path);
            out.remove(0).state
        }

        fn ask(&self, path: &str, data: &[u8]) -> ItemState {
            let look = self.look(&self.tree, &self.tree, &self.tree);
            self.ask_with(&look, ONLINE, path, data)
        }
    }

    const FOLDER: FolderId = FolderId::from_bytes([0xf1; 16]);
    const ONLINE: Conditions = Conditions {
        paused: false,
        online: true,
    };
    const OFFLINE: Conditions = Conditions {
        paused: false,
        online: false,
    };
    const PAUSED_OFFLINE: Conditions = Conditions {
        paused: true,
        online: false,
    };

    /// The tree with the note at another content: a version that is not the synced one.
    fn changed(tree: &Tree) -> Tree {
        let mut out = tree.clone();
        let mut node = out.get(&NOTE).unwrap().clone();
        if let NodeKind::File(v) = &mut node.kind {
            v.content = ContentKey([6; 32]);
        }
        out.insert(NOTE, node);
        out
    }

    use crate::tree::NodeKind;

    /// Section 8, last row: the disk is the synced version, nothing waits, and the hash is the
    /// synced version's. Any other hash is `pending` without a direction, never `synced`.
    #[test]
    fn synced_only_when_the_hash_matches() {
        let setup = Setup::new();
        assert_eq!(setup.ask("general/Plan.md", TEXT), ItemState::Synced);
        assert_eq!(
            setup.ask("general/Plan.md", b"another version"),
            ItemState::Pending { direction: None }
        );
    }

    /// Without the index's MACs bound to this key, or without a MAC for the content, nothing
    /// is `synced`.
    #[test]
    fn no_mac_or_another_key_is_pending_without_direction() {
        let mut setup = Setup::new();
        setup.key = MacKey::from_bytes(&[1; 32]);
        assert_eq!(
            setup.ask("general/Plan.md", TEXT),
            ItemState::Pending { direction: None }
        );
        let mut setup = Setup::new();
        setup.store.clear_content_macs().unwrap();
        assert_eq!(
            setup.ask("general/Plan.md", TEXT),
            ItemState::Pending { direction: None }
        );
    }

    /// Fresh on request: a file written after the last scan (other size, time or file ID) is
    /// `pending` `up`, without a content read.
    #[test]
    fn a_file_changed_on_disk_is_pending_up() {
        let setup = Setup::new();
        assert!(setup
            .fs
            .user_write(&p("general/Plan.md"), b"edited after the scan"));
        let read = setup.fs.bytes_read();
        assert_eq!(
            setup.ask("general/Plan.md", b"edited after the scan"),
            ItemState::Pending {
                direction: Some(Direction::Up)
            }
        );
        assert_eq!(setup.fs.bytes_read(), read, "no content was read");
        // The same size and time, but another file under the name (a rename over it).
        let setup = Setup::new();
        assert!(setup.fs.user_delete(&p("general/Plan.md")));
        assert!(setup.fs.user_write(&p("general/Plan.md"), TEXT));
        let mut look = setup.look(&setup.tree, &setup.tree, &setup.tree);
        look.tolerance_ms = i64::MAX;
        assert_eq!(
            setup.ask_with(&look, ONLINE, "general/Plan.md", TEXT),
            ItemState::Pending {
                direction: Some(Direction::Up)
            }
        );
        // A new note no scan has seen yet.
        assert!(setup.fs.user_write(&p("general/New.md"), b"new"));
        assert_eq!(
            setup.ask("general/New.md", b"new"),
            ItemState::Pending {
                direction: Some(Direction::Up)
            }
        );
    }

    /// The direction of a waiting change: local tree ahead is `up`, remote ahead is `down`,
    /// both is `both`.
    #[test]
    fn directions_follow_the_trees() {
        let setup = Setup::new();
        let other = changed(&setup.tree);
        let up = setup.look(&other, &setup.tree, &setup.tree);
        let down = setup.look(&setup.tree, &setup.tree, &other);
        let both = setup.look(&other, &setup.tree, &other);
        for (look, direction) in [
            (&up, Direction::Up),
            (&down, Direction::Down),
            (&both, Direction::Both),
        ] {
            assert_eq!(
                setup.ask_with(look, ONLINE, "general/Plan.md", TEXT),
                ItemState::Pending {
                    direction: Some(direction)
                }
            );
        }
    }

    /// `offline` only for a change that waits: a file with nothing outstanding stays `synced`.
    #[test]
    fn offline_needs_a_waiting_change() {
        let setup = Setup::new();
        let other = changed(&setup.tree);
        let down = setup.look(&setup.tree, &setup.tree, &other);
        assert_eq!(
            setup.ask_with(&down, OFFLINE, "general/Plan.md", TEXT),
            ItemState::Offline {
                direction: Direction::Down
            }
        );
        let same = setup.look(&setup.tree, &setup.tree, &setup.tree);
        assert_eq!(
            setup.ask_with(&same, OFFLINE, "general/Plan.md", TEXT),
            ItemState::Synced
        );
    }

    /// `paused` before `offline`: the person paused (all or the folder), a decision is open
    /// (a stopped folder, an item held for a question), or the scope lock is held for a change
    /// coming down. With nothing outstanding the file stays `synced` while paused.
    #[test]
    fn paused_comes_before_offline_with_its_reasons() {
        let setup = Setup::new();
        let other = changed(&setup.tree);
        let paused = |reason, direction| ItemState::Paused { reason, direction };
        let down = setup.look(&setup.tree, &setup.tree, &other);
        assert_eq!(
            setup.ask_with(&down, PAUSED_OFFLINE, "general/Plan.md", TEXT),
            paused(PauseReason::Paused, Direction::Down)
        );
        let mut folder_paused = setup.look(&setup.tree, &setup.tree, &other);
        folder_paused.state = FolderState::Paused;
        folder_paused.attention.insert(NOTE);
        assert_eq!(
            setup.ask_with(&folder_paused, OFFLINE, "general/Plan.md", TEXT),
            paused(PauseReason::Paused, Direction::Down)
        );
        let mut stopped = setup.look(&setup.tree, &setup.tree, &other);
        stopped.state = FolderState::Stopped(crate::folder::StopReason::Suspicious);
        stopped.locked_scopes = vec!["general".into()];
        assert_eq!(
            setup.ask_with(&stopped, OFFLINE, "general/Plan.md", TEXT),
            paused(PauseReason::NeedsAttention, Direction::Down)
        );
        let mut held = setup.look(&setup.tree, &setup.tree, &other);
        held.attention.insert(NOTE);
        assert_eq!(
            setup.ask_with(&held, OFFLINE, "general/Plan.md", TEXT),
            paused(PauseReason::NeedsAttention, Direction::Down)
        );
        let mut locked = setup.look(&setup.tree, &setup.tree, &other);
        locked.locked_scopes = vec!["general".into()];
        assert_eq!(
            setup.ask_with(&locked, OFFLINE, "general/Plan.md", TEXT),
            paused(PauseReason::Locked, Direction::Down)
        );
        // An upload takes no scope lock: a change going up is not held by it.
        let mut up_locked = setup.look(&other, &setup.tree, &setup.tree);
        up_locked.locked_scopes = vec!["general".into()];
        assert_eq!(
            setup.ask_with(&up_locked, ONLINE, "general/Plan.md", TEXT),
            ItemState::Pending {
                direction: Some(Direction::Up)
            }
        );
        let same = setup.look(&setup.tree, &setup.tree, &setup.tree);
        assert_eq!(
            setup.ask_with(&same, PAUSED_OFFLINE, "general/Plan.md", TEXT),
            ItemState::Synced
        );
    }

    /// `conflict` before every waiting change: original and copy each name the other.
    #[test]
    fn conflict_comes_before_paused() {
        let mut setup = Setup::new();
        assert!(setup
            .fs
            .user_write(&p("general/Plan (conflict copy).md"), b"copy"));
        setup.add_file(COPY, "Plan (conflict copy).md", ContentKey([7; 32]));
        let mut node = setup.tree.get(&COPY).unwrap().clone();
        node.conflict_of = Some(NOTE);
        setup.tree.insert(COPY, node);
        let other = changed(&setup.tree);
        let look = setup.look(&other, &setup.tree, &other);
        assert_eq!(
            setup.ask_with(&look, PAUSED_OFFLINE, "general/Plan.md", TEXT),
            ItemState::Conflict {
                with: vec!["general/Plan (conflict copy).md".into()]
            }
        );
        assert_eq!(
            setup.ask_with(&look, ONLINE, "general/Plan (conflict copy).md", b"copy"),
            ItemState::Conflict {
                with: vec!["general/Plan.md".into()]
            }
        );
    }

    /// `notSynced` first, with each reason: unknown, off the list, not a file, too large, and
    /// cannot sync, also for an item in a conflict group.
    #[test]
    fn not_synced_comes_first_with_its_reasons() {
        let mut setup = Setup::new();
        let not_synced = ItemState::NotSynced;
        assert_eq!(
            setup.ask("general/Missing.md", b"x"),
            not_synced(NotSyncedReason::Unknown)
        );
        assert!(setup.fs.user_write(&p("general/readme.txt"), b"x"));
        assert_eq!(
            setup.ask("general/readme.txt", b"x"),
            not_synced(NotSyncedReason::Excluded)
        );
        assert!(setup.fs.user_write(&p("general/.lock"), b"x"));
        assert_eq!(
            setup.ask("general/.lock", b"x"),
            not_synced(NotSyncedReason::Excluded)
        );
        assert_eq!(
            setup.ask("general", b"x"),
            not_synced(NotSyncedReason::NotAFile)
        );
        let large = vec![
            b'x';
            usize::try_from(hangar_drive_protocol::profile::MAX_NOTE_BYTES).unwrap()
                + 1
        ];
        assert!(setup.fs.user_write(&p("general/Large.md"), &large));
        assert_eq!(
            setup.ask("general/Large.md", &large),
            not_synced(NotSyncedReason::TooLargeForNotes)
        );
        // Marked by the plan or a refused name; also when the item is in a conflict group and
        // a change waits.
        assert!(setup
            .fs
            .user_write(&p("general/Plan (conflict copy).md"), b"copy"));
        setup.add_file(COPY, "Plan (conflict copy).md", ContentKey([7; 32]));
        let mut node = setup.tree.get(&COPY).unwrap().clone();
        node.conflict_of = Some(NOTE);
        setup.tree.insert(COPY, node);
        setup
            .cannot_sync
            .insert(NOTE, "name not allowed on Windows".into());
        assert_eq!(
            setup.ask("general/Plan.md", TEXT),
            not_synced(NotSyncedReason::CannotSync)
        );
        setup
            .cannot_sync
            .insert(NOTE, crate::profiled::CANNOT_SYNC_TOO_LARGE.into());
        assert_eq!(
            setup.ask("general/Plan.md", TEXT),
            not_synced(NotSyncedReason::TooLargeForNotes)
        );
        setup.cannot_sync.clear();
        setup.held.insert(NOTE);
        assert_eq!(
            setup.ask("general/Plan.md", TEXT),
            not_synced(NotSyncedReason::TooLargeForNotes)
        );
    }

    /// Paths match by exact bytes, else by the NFC comparison key: a request in NFD finds the
    /// note stored in NFC, and the answer names the path as requested.
    #[test]
    fn paths_match_exactly_else_by_nfc() {
        let mut setup = Setup::new();
        let nfc = "Caf\u{00e9}.md";
        assert!(setup.fs.user_write(&p(&format!("general/{nfc}")), TEXT));
        setup.add_file(COPY, nfc, ContentKey([5; 32]));
        assert_eq!(
            setup.ask(&format!("general/{nfc}"), TEXT),
            ItemState::Synced
        );
        assert_eq!(
            setup.ask("general/Cafe\u{0301}.md", TEXT),
            ItemState::Synced
        );
    }

    /// No answer holds the hash asked with, its MAC or any other hash.
    #[test]
    fn no_hash_in_the_answer() {
        let setup = Setup::new();
        let look = setup.look(&setup.tree, &setup.tree, &setup.tree);
        let items: Vec<ItemQuery> = ["general/Plan.md", "general/Missing.md"]
            .iter()
            .map(|path| ItemQuery {
                path: (*path).into(),
                sha256: sha_hex(TEXT),
            })
            .collect();
        let out = items_status(
            &look,
            &setup.fs,
            &setup.store,
            Some(&setup.key),
            ONLINE,
            &items,
        )
        .unwrap();
        let printed = format!("{out:?}");
        let sha: [u8; 32] = Sha256::digest(TEXT).into();
        let mac = setup.key.mac(&sha).unwrap();
        let mac_hex: String = mac.iter().map(|b| format!("{b:02x}")).collect();
        assert!(!printed.contains(&sha_hex(TEXT)[..16]));
        assert!(!printed.contains(&mac_hex[..16]));
        assert!(!printed.contains(&format!("{:?}", &sha[..4])));
        assert_eq!(out[0].state, ItemState::Synced);
    }

    /// Up to 256 items are answered in request order; one more refuses the request.
    #[test]
    fn up_to_256_items_in_request_order() {
        let setup = Setup::new();
        let look = setup.look(&setup.tree, &setup.tree, &setup.tree);
        let mut items: Vec<ItemQuery> = (0..MAX_ITEMS - 1)
            .map(|n| ItemQuery {
                path: format!("general/{n}.md"),
                sha256: sha_hex(TEXT),
            })
            .collect();
        items.push(ItemQuery {
            path: "general/Plan.md".into(),
            sha256: sha_hex(TEXT),
        });
        let out = items_status(
            &look,
            &setup.fs,
            &setup.store,
            Some(&setup.key),
            ONLINE,
            &items,
        )
        .unwrap();
        assert_eq!(out.len(), MAX_ITEMS);
        assert_eq!(out[0].path, "general/0.md");
        assert_eq!(out[0].state, ItemState::NotSynced(NotSyncedReason::Unknown));
        assert_eq!(out[MAX_ITEMS - 1].state, ItemState::Synced);
        items.push(items[0].clone());
        assert_eq!(
            items_status(
                &look,
                &setup.fs,
                &setup.store,
                Some(&setup.key),
                ONLINE,
                &items
            ),
            Err(ItemStatusError::TooMany)
        );
    }

    #[test]
    fn a_query_prints_without_its_hash() {
        let query = ItemQuery {
            path: "general/a.md".into(),
            sha256: "ab".repeat(32),
        };
        let printed = format!("{query:?}");
        assert!(printed.contains("general/a.md"));
        assert!(!printed.contains("abab"));
    }

    fn query(path: &str, data: &[u8]) -> ItemQuery {
        ItemQuery {
            path: path.into(),
            sha256: sha_hex(data),
        }
    }

    /// Security review M1: a path asked for twice, also in two spellings of one NFC form,
    /// refuses the request, so one request never tests many guesses of one note's hash.
    #[test]
    fn a_path_asked_for_twice_refuses_the_request() {
        let items = [
            query("general/a.md", b"one"),
            query("general/b.md", b"two"),
            query("general/a.md", b"three"),
        ];
        assert_eq!(
            parse_all(&items).err(),
            Some(ItemStatusError::InvalidPath(2))
        );
        let items = [
            query("general/Caf\u{00e9}.md", b"one"),
            query("general/Cafe\u{0301}.md", b"two"),
        ];
        assert_eq!(
            parse_all(&items).err(),
            Some(ItemStatusError::InvalidPath(1))
        );
        // Names that differ only in case are two paths of the name policy.
        let items = [query("general/a.md", b"x"), query("general/A.md", b"x")];
        assert!(parse_all(&items).is_ok());
    }

    /// Security review N1: a `:` in any component is refused on every platform (it reaches an
    /// alternate data stream on NTFS), and so is every name the listing refuses here.
    #[test]
    fn a_colon_or_a_name_the_listing_refuses_is_an_invalid_path() {
        for bad in [
            "general/Plan.md:Zone.Identifier",
            "general/Plan.md::$DATA",
            "general:x/Plan.md",
        ] {
            assert!(parse_path(bad).is_none(), "{bad:?}");
        }
        #[cfg(windows)]
        for bad in ["general/CON.md", "general/a?.md", "general/a.md."] {
            assert!(parse_path(bad).is_none(), "{bad:?}");
        }
    }

    /// Security review N1 on the real disk: a note with an alternate data stream; asking for
    /// the stream refuses the request instead of looking at it.
    #[cfg(windows)]
    #[test]
    fn an_alternate_data_stream_is_never_looked_at() {
        let dir = crate::scratch::ScratchDir::new("item-status-ads");
        std::fs::create_dir(dir.path().join("general")).unwrap();
        std::fs::write(dir.path().join("general").join("Plan.md"), TEXT).unwrap();
        std::fs::write(
            dir.path().join("general").join("Plan.md:Zone.Identifier"),
            b"[ZoneTransfer]",
        )
        .unwrap();
        let fs = crate::localfs::LocalFs::new(dir.path()).unwrap();
        let setup = Setup::new();
        let empty = Tree::new();
        let look = setup.look(&empty, &empty, &empty);
        let items = [query("general/Plan.md:Zone.Identifier", b"[ZoneTransfer]")];
        assert_eq!(
            items_status(&look, &fs, &setup.store, Some(&setup.key), ONLINE, &items),
            Err(ItemStatusError::InvalidPath(0))
        );
    }

    /// Security review N2: a path off the profile's list or left out by the ignore rules gets
    /// one fixed answer, whether it exists or not, and the disk is never looked at for it.
    #[test]
    fn a_path_off_the_list_answers_without_a_look_at_the_disk() {
        let setup = Setup::new();
        for dir in [".hangar-drive", "other", "general/.hangar-drive"] {
            assert!(setup.fs.user_mkdir(&p(dir)));
        }
        for path in [
            ".hangar-drive/present.md",
            "other/present.md",
            "general/present.txt",
            "general/.hangar-drive/present.md",
        ] {
            assert!(setup.fs.user_write(&p(path), b"x"), "{path}");
        }
        let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counted = std::sync::Arc::clone(&calls);
        setup.fs.set_call_hook(Some(Box::new(move |_, _| {
            counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        })));
        let look = setup.look(&setup.tree, &setup.tree, &setup.tree);
        let items: Vec<ItemQuery> = [
            ".hangar-drive/present.md",
            ".hangar-drive/missing.md",
            "other/present.md",
            "other/missing.md",
            "general/present.txt",
            "general/missing.txt",
            "general/.hangar-drive/present.md",
            "general/.hangar-drive/missing.md",
        ]
        .iter()
        .map(|path| query(path, b"x"))
        .collect();
        let out = items_status(
            &look,
            &setup.fs,
            &setup.store,
            Some(&setup.key),
            ONLINE,
            &items,
        )
        .unwrap();
        setup.fs.set_call_hook(None);
        for status in &out {
            assert_eq!(
                status.state,
                ItemState::NotSynced(NotSyncedReason::Excluded),
                "{}",
                status.path
            );
        }
        assert_eq!(
            calls.load(std::sync::atomic::Ordering::SeqCst),
            0,
            "no look at the disk"
        );
    }

    /// A link (Unix) or junction (Windows) on the way to a synced note: the real root never
    /// follows it, and the note is never `synced`, though the bytes behind the link are the
    /// synced version's.
    #[test]
    fn a_link_on_the_way_is_never_followed_and_never_synced() {
        let dir = crate::scratch::ScratchDir::new("item-status-link");
        let root = dir.path().join("root");
        let elsewhere = dir.path().join("elsewhere");
        std::fs::create_dir_all(root.join("general")).unwrap();
        std::fs::create_dir_all(&elsewhere).unwrap();
        std::fs::write(root.join("general").join("Plan.md"), TEXT).unwrap();
        std::fs::write(elsewhere.join("Plan.md"), TEXT).unwrap();
        let fs = crate::localfs::LocalFs::new(&root).unwrap();
        // The trees of the plain directory, without file IDs, so only the link differs below.
        let mut setup = Setup::new();
        let stat = fs.stat(&p("general/Plan.md")).unwrap().unwrap();
        setup.file_ids.clear();
        setup.tree.insert(
            NOTE,
            Node::file(
                GENERAL,
                "Plan.md",
                FileVersion {
                    size: stat.size,
                    mtime_ms: stat.mtime_ms,
                    executable: false,
                    content: ContentKey([5; 32]),
                },
            ),
        );
        let ask = |setup: &Setup| {
            let mut look = setup.look(&setup.tree, &setup.tree, &setup.tree);
            look.tolerance_ms = fs.mtime_tolerance_ms();
            let items = [query("general/Plan.md", TEXT)];
            items_status(&look, &fs, &setup.store, Some(&setup.key), ONLINE, &items)
                .unwrap()
                .remove(0)
                .state
        };
        assert_eq!(ask(&setup), ItemState::Synced, "the control without a link");
        // The same bytes, same size and time, behind a link in place of `general`.
        let times = std::fs::metadata(root.join("general").join("Plan.md"))
            .unwrap()
            .modified()
            .unwrap();
        std::fs::remove_dir_all(root.join("general")).unwrap();
        std::fs::File::options()
            .write(true)
            .open(elsewhere.join("Plan.md"))
            .unwrap()
            .set_modified(times)
            .unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&elsewhere, root.join("general")).unwrap();
        #[cfg(windows)]
        {
            // `mklink` is a built-in of cmd; the arguments go as an argv array.
            let made = std::process::Command::new("cmd")
                .args(["/C", "mklink", "/J"])
                .arg(crate::trash::plain_path(&root.join("general")))
                .arg(crate::trash::plain_path(&elsewhere))
                .output()
                .unwrap();
            assert!(made.status.success(), "{made:?}");
        }
        let read = std::fs::metadata(elsewhere.join("Plan.md")).unwrap();
        assert_eq!(read.len(), stat.size);
        assert_ne!(ask(&setup), ItemState::Synced);
        // Nothing behind the link was touched.
        assert_eq!(std::fs::read(elsewhere.join("Plan.md")).unwrap(), TEXT);
    }
}
