//! The storage overview (ADR 0001, amendment 2026-12-03 "storage overview"): what the account
//! takes on the server, which folders and files take the most, and when older versions free
//! their space by themselves.
//!
//! **Who knows what.** The server sees no names (section 4), so it counts per folder ID only:
//! padded live bytes, retained bytes and when the retention window lets them go
//! (`GET /account/usage`). It cannot tell an older version of a file from a deleted file, since
//! both are objects that no current tree holds and one chunk can be both; so the overview shows
//! them as one figure. Names, paths and the largest files come from this device: the current
//! tree of each folder on it, walked once per change of the tree ([`folder_files`], kept by the
//! engine per tree edition), never from the history, whose trees would have to be downloaded.
//!
//! **No early freeing.** Nothing here deletes anything on the server: older versions are the
//! protection against a device that encrypts or deletes files, so no device may shorten their
//! window (section 5, "No client API deletes commits or objects"). The overview says when the
//! space comes free by itself instead.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BinaryHeap};

use hangar_drive_protocol::api::{AccountUsage, FolderUsage, FREE_STEP_MS};
use hangar_drive_protocol::ids::{FolderId, ItemId};

use crate::api::{
    LargeFile, Millis, StorageFolder, StorageOverview, StoragePlace, StorageReach, StorageServer,
};
use crate::tree::Tree;

/// Files the overview lists, largest first.
pub const LARGEST_FILES: usize = 10;
/// Folders the overview lists, largest first; the rest is counted.
pub const LISTED_FOLDERS: usize = 10;
/// "Soon": the days the overview sums the space that comes free in.
pub const SOON_DAYS: u64 = 7;

thread_local! {
    /// Counts [`folder_files`] walks on this thread ([`walks_on_this_thread`]).
    static WALKS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// How often this thread walked a tree for the overview, for tests that check an unchanged
/// folder is not walked again.
pub fn walks_on_this_thread() -> u64 {
    WALKS.with(|n| n.get())
}

/// A folder's files as one walk of its current tree finds them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FolderFiles {
    /// Files.
    pub files: u64,
    /// Their bytes (plaintext sizes).
    pub bytes: u64,
    /// The largest, largest first, at most [`LARGEST_FILES`]: the path below the folder, "/"
    /// separated, and the size.
    pub largest: Vec<(String, u64)>,
}

/// Walks `tree` once: its files, their bytes and the largest of them. Items in `skip` (the
/// entries this device ignores) are left out. Only the winners' paths are built, so the walk
/// costs one heap step per file.
pub fn folder_files(
    tree: &Tree,
    skip: &std::collections::BTreeSet<ItemId>,
    limit: usize,
) -> FolderFiles {
    WALKS.with(|n| n.set(n.get().saturating_add(1)));
    let mut files = 0u64;
    let mut bytes = 0u64;
    // A min-heap of the largest so far; on equal sizes the lower item ID stays, so the result
    // does not depend on the order of the walk.
    let mut heap: BinaryHeap<Reverse<(u64, Reverse<ItemId>)>> = BinaryHeap::new();
    for (id, node) in tree.iter() {
        let Some(file) = node.kind.file() else {
            continue;
        };
        if skip.contains(id) {
            continue;
        }
        files = files.saturating_add(1);
        bytes = bytes.saturating_add(file.size);
        if limit == 0 {
            continue;
        }
        heap.push(Reverse((file.size, Reverse(*id))));
        if heap.len() > limit {
            heap.pop();
        }
    }
    let mut largest: Vec<(String, u64)> = heap
        .into_iter()
        .filter_map(|Reverse((size, Reverse(id)))| tree.path_string(&id).map(|p| (p, size)))
        .collect();
    largest.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    FolderFiles {
        files,
        bytes,
        largest,
    }
}

/// One folder the account has, as this device knows it, for [`overview`].
#[derive(Debug, Clone)]
pub struct FolderEntry<'a> {
    /// The folder.
    pub id: FolderId,
    /// Its name.
    pub name: String,
    /// On this device, on other devices only, or deleted everywhere.
    pub place: StoragePlace,
    /// Its current files on this device, if it is here.
    pub files: Option<&'a FolderFiles>,
    /// Days a deleted folder can still come back.
    pub days_left: Option<u32>,
}

/// Where the server's numbers come from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServerNumbers<'a> {
    /// The server's report.
    Report(&'a AccountUsage),
    /// The server did not answer.
    Offline,
    /// The server answered that it is busy, and no earlier report is at hand.
    Busy,
    /// The server has no report (older than the route).
    Unsupported,
}

/// The overview from the folders this device knows and the server's report (module docs).
pub fn overview(
    entries: &[FolderEntry<'_>],
    numbers: ServerNumbers<'_>,
    now_ms: Millis,
) -> StorageOverview {
    let report = match numbers {
        ServerNumbers::Report(report) => Some(report),
        _ => None,
    };
    let by_id: BTreeMap<FolderId, &FolderUsage> = report
        .map(|r| r.folders.iter().map(|f| (f.folder, f)).collect())
        .unwrap_or_default();
    let mut folders: Vec<StorageFolder> = entries
        .iter()
        .filter_map(|entry| {
            let usage = by_id.get(&entry.id).copied();
            // A deleted folder is shown only while the server still holds it.
            if entry.place == StoragePlace::Deleted && usage.is_none_or(|u| u.retained_bytes == 0) {
                return None;
            }
            let current = match (usage, entry.files) {
                (Some(usage), _) => usage.live_bytes,
                (None, Some(files)) => files.bytes,
                (None, None) => 0,
            };
            let older = report.map(|_| usage.map_or(0, |u| u.retained_bytes));
            Some(StorageFolder {
                id: entry.id.to_string(),
                name: entry.name.clone(),
                place: entry.place,
                current,
                older,
                days_left: entry.days_left,
            })
        })
        .collect();
    folders.sort_by(|a, b| {
        let total = |f: &StorageFolder| f.current.saturating_add(f.older.unwrap_or(0));
        total(b)
            .cmp(&total(a))
            .then_with(|| a.name.cmp(&b.name))
            .then_with(|| a.id.cmp(&b.id))
    });
    let more_folders = folders.len().saturating_sub(LISTED_FOLDERS) as u64;
    folders.truncate(LISTED_FOLDERS);
    StorageOverview {
        server: report.map(|r| server_numbers(r, now_ms)),
        reach: match numbers {
            ServerNumbers::Report(_) => StorageReach::Server,
            ServerNumbers::Offline => StorageReach::Offline,
            ServerNumbers::Busy => StorageReach::Busy,
            ServerNumbers::Unsupported => StorageReach::Unsupported,
        },
        folders,
        more_folders,
        largest: largest_files(entries),
    }
}

/// Days a folder deleted everywhere at `deleted_ms` can still come back. The server keeps it
/// for the window its operator set, so its report decides: the day the last of the folder's
/// retained bytes comes free, else the window the report names, counted from the deletion.
/// Only without a report does `fallback_days`, the window this app assumes, count. A folder
/// still held for part of a day has 1 day left; 0 or less means it is gone.
pub fn days_left(
    report: Option<&AccountUsage>,
    folder: &FolderId,
    deleted_ms: Millis,
    now_ms: Millis,
    fallback_days: i64,
) -> i64 {
    let day = i64::try_from(FREE_STEP_MS).unwrap_or(i64::MAX);
    let elapsed_days = now_ms.saturating_sub(deleted_ms).max(0) / day;
    let Some(report) = report else {
        return fallback_days.saturating_sub(elapsed_days);
    };
    let last = report
        .folders
        .iter()
        .find(|f| f.folder == *folder && f.retired)
        .and_then(|f| {
            f.frees
                .iter()
                .filter(|s| s.bytes > 0)
                .map(|s| s.by_ms)
                .max()
        });
    match last {
        Some(by_ms) => {
            let by_ms = i64::try_from(by_ms).unwrap_or(i64::MAX);
            if by_ms > now_ms {
                (by_ms.saturating_sub(now_ms) / day).max(1)
            } else {
                0
            }
        }
        None => i64::from(report.retention_days).saturating_sub(elapsed_days),
    }
}

/// The account's numbers and when its retained bytes come free.
fn server_numbers(report: &AccountUsage, now_ms: Millis) -> StorageServer {
    let now = u64::try_from(now_ms).unwrap_or(0);
    let soon_until = now.saturating_add(SOON_DAYS.saturating_mul(FREE_STEP_MS));
    let mut older = 0u64;
    let mut soon = 0u64;
    let mut kept = 0u64;
    let mut last: Option<u64> = None;
    for folder in &report.folders {
        older = older.saturating_add(folder.retained_bytes);
        kept = kept.saturating_add(folder.kept_bytes);
        for step in &folder.frees {
            if step.bytes == 0 {
                continue;
            }
            if step.by_ms <= soon_until {
                soon = soon.saturating_add(step.bytes);
            }
            last = last.max(Some(step.by_ms));
        }
    }
    StorageServer {
        quota: report.quota_bytes,
        current: report.live_bytes,
        free: report.quota_bytes.saturating_sub(report.live_bytes),
        older,
        older_soon: soon,
        older_all_by: last.map(|ms| i64::try_from(ms).unwrap_or(i64::MAX)),
        older_kept: kept,
        retention_days: report.retention_days,
        kept_states: report.min_commits,
    }
}

/// The largest files over every folder on this device, largest first.
fn largest_files(entries: &[FolderEntry<'_>]) -> Vec<LargeFile> {
    let mut all: Vec<LargeFile> = entries
        .iter()
        .filter_map(|entry| entry.files.map(|files| (entry, files)))
        .flat_map(|(entry, files)| {
            files.largest.iter().map(move |(path, size)| LargeFile {
                folder_id: entry.id.to_string(),
                folder_name: entry.name.clone(),
                name: path.rsplit('/').next().unwrap_or(path).to_owned(),
                path: path.clone(),
                size: *size,
            })
        })
        .collect();
    all.sort_by(|a, b| {
        b.size
            .cmp(&a.size)
            .then_with(|| a.folder_name.cmp(&b.folder_name))
            .then_with(|| a.path.cmp(&b.path))
    });
    all.truncate(LARGEST_FILES);
    all
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tree::{FileVersion, Node, ROOT};
    use hangar_drive_protocol::api::FreeStep;

    fn id(n: u8) -> ItemId {
        ItemId::from_bytes([n; 16])
    }

    fn file(size: u64) -> FileVersion {
        FileVersion {
            size,
            mtime_ms: 0,
            executable: false,
            content: crate::tree::ContentKey([size as u8; 32]),
        }
    }

    fn tree() -> Tree {
        Tree::from_nodes([
            (id(1), Node::dir(ROOT, "Videos")),
            (id(2), Node::file(id(1), "big.mp4", file(900))),
            (id(3), Node::file(id(1), "small.mp4", file(10))),
            (id(4), Node::file(ROOT, "notes.txt", file(5))),
            (id(5), Node::file(ROOT, "same-a.bin", file(300))),
            (id(6), Node::file(ROOT, "same-b.bin", file(300))),
        ])
    }

    #[test]
    fn the_walk_counts_every_file_and_keeps_the_largest_with_their_paths() {
        let files = folder_files(&tree(), &Default::default(), 3);
        assert_eq!(files.files, 5);
        assert_eq!(files.bytes, 1515);
        assert_eq!(
            files.largest,
            [
                ("Videos/big.mp4".to_owned(), 900),
                ("same-a.bin".to_owned(), 300),
                ("same-b.bin".to_owned(), 300),
            ]
        );
        // Ignored entries count nowhere.
        let skip = [id(2)].into_iter().collect();
        let files = folder_files(&tree(), &skip, 1);
        assert_eq!((files.files, files.bytes), (4, 615));
        assert_eq!(files.largest.len(), 1);
        assert_eq!(files.largest[0].1, 300);
        assert!(folder_files(&tree(), &Default::default(), 0)
            .largest
            .is_empty());
    }

    fn usage(
        folder: FolderId,
        live: u64,
        retained: u64,
        frees: &[(u64, u64)],
        kept: u64,
    ) -> FolderUsage {
        FolderUsage {
            folder,
            live_bytes: live,
            retained_bytes: retained,
            retired: false,
            frees: frees
                .iter()
                .map(|(by_ms, bytes)| FreeStep {
                    by_ms: *by_ms,
                    bytes: *bytes,
                })
                .collect(),
            kept_bytes: kept,
        }
    }

    #[test]
    fn the_server_numbers_name_the_free_space_and_when_older_versions_go() {
        let day = FREE_STEP_MS;
        let (a, b) = (FolderId::from_bytes([1; 16]), FolderId::from_bytes([2; 16]));
        let report = AccountUsage {
            quota_bytes: 10_000,
            live_bytes: 4_000,
            retention_days: 30,
            min_commits: 10,
            folders: vec![
                usage(a, 3_000, 600, &[(3 * day, 100), (20 * day, 200)], 300),
                usage(b, 1_000, 50, &[(8 * day, 50)], 0),
            ],
        };
        let files = folder_files(&tree(), &Default::default(), LARGEST_FILES);
        let entries = [
            FolderEntry {
                id: a,
                name: "Photos".into(),
                place: StoragePlace::Here,
                files: Some(&files),
                days_left: None,
            },
            FolderEntry {
                id: b,
                name: "Work".into(),
                place: StoragePlace::Elsewhere,
                files: None,
                days_left: None,
            },
        ];
        let now = i64::try_from(day).unwrap();
        let view = overview(&entries, ServerNumbers::Report(&report), now);
        let server = view.server.expect("numbers");
        assert_eq!(
            (server.quota, server.current, server.free),
            (10_000, 4_000, 6_000)
        );
        assert_eq!(server.older, 650);
        // Day 3 and day 8 are within a week of day 1; day 20 is not.
        assert_eq!(server.older_soon, 150);
        assert_eq!(server.older_all_by, Some(20 * i64::try_from(day).unwrap()));
        assert_eq!(server.older_kept, 300);
        assert_eq!(view.reach, StorageReach::Server);
        assert_eq!(
            view.folders
                .iter()
                .map(|f| (f.name.as_str(), f.current, f.older))
                .collect::<Vec<_>>(),
            [("Photos", 3_000, Some(600)), ("Work", 1_000, Some(50))]
        );
        assert_eq!(view.largest[0].path, "Videos/big.mp4");
        assert_eq!(view.largest[0].name, "big.mp4");
        assert_eq!(view.largest[0].folder_name, "Photos");
    }

    #[test]
    fn without_the_server_the_sizes_come_from_this_device() {
        let a = FolderId::from_bytes([1; 16]);
        let files = folder_files(&tree(), &Default::default(), LARGEST_FILES);
        let entries = [
            FolderEntry {
                id: a,
                name: "Photos".into(),
                place: StoragePlace::Here,
                files: Some(&files),
                days_left: None,
            },
            FolderEntry {
                id: FolderId::from_bytes([9; 16]),
                name: "Old".into(),
                place: StoragePlace::Deleted,
                files: None,
                days_left: Some(12),
            },
        ];
        for (numbers, reach) in [
            (ServerNumbers::Offline, StorageReach::Offline),
            (ServerNumbers::Busy, StorageReach::Busy),
            (ServerNumbers::Unsupported, StorageReach::Unsupported),
        ] {
            let view = overview(&entries, numbers, 0);
            assert!(view.server.is_none());
            assert_eq!(view.reach, reach);
            // A deleted folder is shown only with the server's word that it still holds it.
            assert_eq!(view.folders.len(), 1);
            assert_eq!(
                (view.folders[0].current, view.folders[0].older),
                (1515, None)
            );
        }
    }

    #[test]
    fn a_deleted_folder_is_listed_with_what_the_server_still_holds() {
        let gone = FolderId::from_bytes([9; 16]);
        let report = AccountUsage {
            quota_bytes: 100,
            live_bytes: 0,
            retention_days: 30,
            min_commits: 10,
            folders: vec![FolderUsage {
                retired: true,
                ..usage(gone, 0, 70, &[(FREE_STEP_MS, 70)], 0)
            }],
        };
        let entries = [FolderEntry {
            id: gone,
            name: "Old".into(),
            place: StoragePlace::Deleted,
            files: None,
            days_left: Some(12),
        }];
        let view = overview(&entries, ServerNumbers::Report(&report), 0);
        assert_eq!(view.folders.len(), 1);
        assert_eq!(view.folders[0].older, Some(70));
        assert_eq!(view.folders[0].days_left, Some(12));
    }

    #[test]
    fn a_deleted_folder_has_the_days_the_server_keeps_it() {
        let day = i64::try_from(FREE_STEP_MS).unwrap();
        let gone = FolderId::from_bytes([9; 16]);
        let deleted = 100 * day;
        let now = deleted + 2 * day + 5;
        // The operator keeps deleted data 7 days, not the 30 this app assumes.
        let mut report = AccountUsage {
            quota_bytes: 100,
            live_bytes: 0,
            retention_days: 7,
            min_commits: 10,
            folders: vec![],
        };
        assert_eq!(days_left(None, &gone, deleted, now, 30), 28);
        // No step for the folder: the operator's window, counted from the deletion.
        assert_eq!(days_left(Some(&report), &gone, deleted, now, 30), 5);
        // Its last step decides, a part of a day counting as one.
        let by = u64::try_from(now + 3 * day + 7).unwrap();
        report.folders = vec![FolderUsage {
            retired: true,
            ..usage(gone, 0, 70, &[(by - FREE_STEP_MS, 20), (by, 50)], 0)
        }];
        assert_eq!(days_left(Some(&report), &gone, deleted, now, 30), 3);
        assert_eq!(
            days_left(Some(&report), &gone, deleted, now + 3 * day, 30),
            1
        );
        assert_eq!(
            days_left(Some(&report), &gone, deleted, now + 4 * day, 30),
            0
        );
    }

    #[test]
    fn the_lists_are_sorted_and_bounded() {
        let many: Vec<(FolderId, FolderFiles)> = (0..LISTED_FOLDERS as u8 + 3)
            .map(|n| {
                let tree = Tree::from_nodes((0..3u8).map(|k| {
                    (
                        ItemId::from_bytes([n.wrapping_mul(7).wrapping_add(k).wrapping_add(1); 16]),
                        Node::file(
                            ROOT,
                            format!("f{k}"),
                            file(u64::from(n) * 10 + u64::from(k)),
                        ),
                    )
                }));
                (
                    FolderId::from_bytes([n.wrapping_add(1); 16]),
                    folder_files(&tree, &Default::default(), LARGEST_FILES),
                )
            })
            .collect();
        let entries: Vec<FolderEntry<'_>> = many
            .iter()
            .enumerate()
            .map(|(n, (id, files))| FolderEntry {
                id: *id,
                name: format!("Folder {n:02}"),
                place: StoragePlace::Here,
                files: Some(files),
                days_left: None,
            })
            .collect();
        let view = overview(&entries, ServerNumbers::Offline, 0);
        assert_eq!(view.folders.len(), LISTED_FOLDERS);
        assert_eq!(view.more_folders, 3);
        assert!(view
            .folders
            .windows(2)
            .all(|w| w[0].current >= w[1].current));
        assert_eq!(
            view.folders[0].name,
            format!("Folder {:02}", LISTED_FOLDERS + 2)
        );
        assert_eq!(view.largest.len(), LARGEST_FILES);
        assert!(view.largest.windows(2).all(|w| w[0].size >= w[1].size));
    }
}
