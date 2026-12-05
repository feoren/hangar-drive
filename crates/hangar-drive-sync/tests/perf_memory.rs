//! Measurement of the memory the copies of a folder's state take on a job thread
//! ([`hangar_drive_sync::plan_job::Job`]): a tree of a large folder, its file IDs and the entries
//! of a walk. A job of each kind (plan, identification, new local tree) holds a few of them, and
//! at most two jobs of a kind hold them at a time per folder: the one at work and the one that
//! waits for its turn ([`hangar_drive_sync::plan_job::JobLane`]).
//!
//! Not part of the check suite; run with
//! `cargo test --release -p hangar-drive-sync --test perf_memory -- --ignored --nocapture`
//! (`HANGAR_DRIVE_PERF_ITEMS` sets the number of files, 1,000,000 by default, 100 per
//! directory).

use std::alloc::{GlobalAlloc, Layout, System};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};

use hangar_drive_protocol::ids::ItemId;
use hangar_drive_sync::ports::{EntryType, Stat};
use hangar_drive_sync::tree::{ContentKey, FileVersion, Node, Tree, ROOT};

/// The system allocator, counting the bytes in use.
struct Counting;

static IN_USE: AtomicUsize = AtomicUsize::new(0);

// SAFETY: every call goes to the system allocator with the caller's arguments unchanged; the
// counter only adds and subtracts the sizes of the layouts it is given.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: the caller's contract for `alloc` holds for `System.alloc` as well.
        let ptr = unsafe { System.alloc(layout) };
        if !ptr.is_null() {
            IN_USE.fetch_add(layout.size(), Ordering::Relaxed);
        }
        ptr
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: `ptr` came from `alloc` above with this `layout`.
        unsafe { System.dealloc(ptr, layout) };
        IN_USE.fetch_sub(layout.size(), Ordering::Relaxed);
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

fn in_use() -> usize {
    IN_USE.load(Ordering::Relaxed)
}

fn mib(bytes: usize) -> f64 {
    bytes as f64 / (1024.0 * 1024.0)
}

fn id(i: u64) -> ItemId {
    let mut bytes = [0u8; 16];
    bytes[..8].copy_from_slice(&(i + 1).to_be_bytes());
    ItemId::from_bytes(bytes)
}

/// The bytes `make` leaves in use.
fn size_of<T>(make: impl FnOnce() -> T) -> (T, usize) {
    let before = in_use();
    let value = make();
    (value, in_use().saturating_sub(before))
}

#[test]
#[ignore]
fn measure_the_memory_of_a_jobs_copies() {
    let n: u64 = std::env::var("HANGAR_DRIVE_PERF_ITEMS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(1_000_000);
    let dirs = n.div_ceil(100);
    let mut tree = Tree::new();
    for d in 0..dirs {
        tree.insert(id(d), Node::dir(ROOT, format!("Directory {d:05}")));
    }
    for i in 0..n {
        let mut content = [0u8; 32];
        content[..8].copy_from_slice(&i.to_be_bytes());
        // A name of a usual length (24 characters).
        let name = format!("Document {i:07} v2.docx");
        tree.insert(
            id(dirs + i),
            Node::file(
                id(i % dirs),
                name,
                FileVersion {
                    size: 1024,
                    mtime_ms: 1_795_651_200_000,
                    executable: false,
                    content: ContentKey(content),
                },
            ),
        );
    }
    tree.clear_dirty();
    let (copy, tree_bytes) = size_of(|| tree.clone());
    let (file_ids, id_bytes) = size_of(|| {
        (0..n)
            .map(|i| (id(dirs + i), u128::from(i)))
            .collect::<BTreeMap<ItemId, u128>>()
    });
    let (found, walk_bytes) = size_of(|| {
        (0..n)
            .map(|i| {
                (
                    vec![
                        format!("Directory {:05}", i % dirs),
                        format!("Document {i:07} v2.docx"),
                    ],
                    Stat {
                        kind: EntryType::File,
                        size: 1024,
                        mtime_ms: 1_795_651_200_000,
                        file_id: Some(u128::from(i)),
                        executable: false,
                    },
                )
            })
            .collect::<Vec<_>>()
    });
    let items = tree.len();
    println!("{items} items ({n} files in {dirs} directories)");
    println!(
        "a copy of the tree: {:.0} MiB ({} bytes an item)",
        mib(tree_bytes),
        tree_bytes / items
    );
    println!(
        "its file IDs: {:.0} MiB; the entries of a walk of every file: {:.0} MiB",
        mib(id_bytes),
        mib(walk_bytes)
    );
    // What each kind of job holds at most, the walk's entries (or the identified items, of the
    // same size) only after a fresh scan of every file: a plan three trees; an identification
    // three trees, the file IDs and the walk; a new local tree the old one, the synced one, the
    // one it builds, the file IDs and the identified items.
    let plan = 3 * tree_bytes;
    let identify = 3 * tree_bytes + id_bytes + walk_bytes;
    let build = 3 * tree_bytes + id_bytes + walk_bytes;
    println!(
        "a job's copies: plan {:.0} MiB, identification {:.0} MiB, new tree {:.0} MiB",
        mib(plan),
        mib(identify),
        mib(build)
    );
    drop((copy, file_ids, found));
}
