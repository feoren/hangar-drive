//! Test directories below the repository's `tests/.tmp/`, never in the system's temp directory.
//!
//! The repository is itself a folder the owner's Hangar Drive syncs, so whatever a test leaves
//! there reaches the server and every device. A [`ScratchDir`] is removed when it drops, also
//! when its test fails (unwinding drops it). A run that ends without unwinding (killed, aborted)
//! cannot remove its directories: each one is locked through a file next to it for as long as it
//! lives, and the first [`ScratchDir`] of a later run removes every directory whose lock is free.
//!
//! With [`KEEP_ENV`] set to `1`, the directory of a failed test stays for diagnosis, and no
//! directory of an earlier run is removed.

use std::fs::{self, File, OpenOptions};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Once;

/// The start of every directory name of this module: the sweep touches nothing else in
/// `tests/.tmp/` (the server's and the app's tests keep their own directories there).
const PREFIX: &str = "sync-";
/// The ending of a directory's lock file, which lies next to it, so a test that lists its
/// directory never sees it.
const LOCK: &str = ".lock";
/// The environment variable that keeps a failed test's directory (`1`) and skips the sweep.
pub const KEEP_ENV: &str = "HANGAR_DRIVE_KEEP_TEST_DIRS";

/// Numbers the directories of this process, so parallel tests never share one.
static NEXT: AtomicU64 = AtomicU64::new(0);
/// The sweep of earlier runs, once per process before its first directory.
static SWEEP: Once = Once::new();

/// The repository's `tests/.tmp/`, as a plain path without `..` (the root checks refuse one).
pub fn tmp_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("the crate lies two levels below the repository root")
        .join("tests")
        .join(".tmp")
}

fn keep() -> bool {
    std::env::var_os(KEEP_ENV).is_some_and(|v| v == "1")
}

/// A test's own empty directory below [`tmp_root`], removed when it drops (module docs).
#[derive(Debug)]
pub struct ScratchDir {
    path: PathBuf,
    lock: Option<File>,
}

impl ScratchDir {
    /// Makes `sync-<tag>-<process>-<n>`: unique within this process and next to other test
    /// processes running at the same time.
    ///
    /// # Panics
    ///
    /// When the directory or its lock cannot be made: the test cannot run then.
    pub fn new(tag: &str) -> Self {
        let root = tmp_root();
        fs::create_dir_all(&root).expect("tests/.tmp");
        SWEEP.call_once(|| {
            if !keep() {
                sweep(&root);
            }
        });
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let name = format!("{PREFIX}{tag}-{}-{n}", std::process::id());
        let lock = File::create(root.join(format!("{name}{LOCK}"))).expect("lock file");
        lock.lock().expect("lock of the test directory");
        let path = root.join(name);
        fs::create_dir_all(&path).expect("test directory");
        Self {
            path,
            lock: Some(lock),
        }
    }

    /// The directory.
    pub fn path(&self) -> &Path {
        &self.path
    }

    fn lock_path(&self) -> PathBuf {
        lock_path(&self.path)
    }
}

fn lock_path(dir: &Path) -> PathBuf {
    let mut name = dir.as_os_str().to_owned();
    name.push(LOCK);
    PathBuf::from(name)
}

// Deliberately no `AsRef<Path>`: a directory passed by value to a generic file call would drop,
// and so be removed, right after it.
impl std::ops::Deref for ScratchDir {
    type Target = Path;
    fn deref(&self) -> &Path {
        &self.path
    }
}

impl Drop for ScratchDir {
    fn drop(&mut self) {
        if keep() && std::thread::panicking() {
            eprintln!("test directory kept for diagnosis: {}", self.path.display());
            return;
        }
        let removed = fs::remove_dir_all(&self.path).is_ok() || !self.path.exists();
        // Unlocked from here on: a directory that did not go (a file still open on Windows)
        // keeps its lock file, so the next run's sweep tries again.
        drop(self.lock.take());
        if removed {
            let _ = fs::remove_file(self.lock_path());
        }
    }
}

/// How old a lock file without its directory must be before a sweep takes it as left over:
/// [`ScratchDir::new`] creates the lock file, then locks it, then makes the directory, and a
/// sweep of another process in between finds the lock free (security review S5).
const UNLOCKED_GRACE: std::time::Duration = std::time::Duration::from_secs(60);

/// Removes the directories of this module whose lock is free: their run ended without dropping
/// them. A directory of a run going on now is locked and stays, and so does a young lock file
/// whose directory is not there yet ([`UNLOCKED_GRACE`]).
fn sweep(root: &Path) {
    let Ok(entries) = fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(dir) = name
            .to_str()
            .filter(|n| n.starts_with(PREFIX))
            .and_then(|n| n.strip_suffix(LOCK))
        else {
            continue;
        };
        let dir = root.join(dir);
        if !dir.exists() && !older_than(&entry.path(), UNLOCKED_GRACE) {
            continue;
        }
        let Ok(file) = OpenOptions::new().read(true).write(true).open(entry.path()) else {
            continue;
        };
        if file.try_lock().is_err() {
            continue;
        }
        let removed = fs::remove_dir_all(&dir).is_ok() || !dir.exists();
        drop(file);
        if removed {
            let _ = fs::remove_file(entry.path());
        }
    }
}

/// Whether the file at `path` was last written more than `age` ago; a time that cannot be read
/// or lies ahead of the clock counts as young.
fn older_than(path: &Path, age: std::time::Duration) -> bool {
    fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|at| std::time::SystemTime::now().duration_since(at).ok())
        .is_some_and(|elapsed| elapsed > age)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_dropped_directory_leaves_nothing_behind() {
        let dir = ScratchDir::new("scratch-drop");
        fs::create_dir_all(dir.join("a").join("b")).unwrap();
        fs::write(dir.join("a").join("b").join("f.txt"), b"x").unwrap();
        let (path, lock) = (dir.path().to_owned(), dir.lock_path());
        assert!(path.starts_with(tmp_root()) && lock.exists());
        drop(dir);
        assert!(!path.exists() && !lock.exists());
    }

    /// A failing test removes its directory as well: the panic unwinds through the drop.
    #[test]
    fn a_failing_test_leaves_nothing_behind() {
        if keep() {
            return;
        }
        let made = std::sync::Mutex::new(None);
        let outcome = std::panic::catch_unwind(|| {
            let dir = ScratchDir::new("scratch-panic");
            fs::write(dir.join("f.txt"), b"x").unwrap();
            *made.lock().unwrap() = Some((dir.path().to_owned(), dir.lock_path()));
            panic!("a failing check");
        });
        assert!(outcome.is_err());
        let (path, lock) = made.lock().unwrap().take().unwrap();
        assert!(!path.exists() && !lock.exists());
    }

    /// A run killed before its directories dropped leaves them with a free lock: a later sweep
    /// removes them. A directory still in use is locked and stays.
    #[test]
    fn the_sweep_removes_what_a_killed_run_left_and_nothing_in_use() {
        if keep() {
            return;
        }
        // A root of its own, so the sweep never meets the directories of tests running now.
        let root = ScratchDir::new("scratch-sweep");
        let live = root.join(format!("{PREFIX}live"));
        fs::create_dir_all(&live).unwrap();
        fs::write(live.join("f.txt"), b"x").unwrap();
        let held = File::create(lock_path(&live)).unwrap();
        held.lock().unwrap();
        // What a killed run leaves: its directory and the lock file the ended process no longer
        // holds.
        let path = root.join(format!("{PREFIX}killed"));
        fs::create_dir_all(path.join("sub")).unwrap();
        fs::write(path.join("sub").join("f.txt"), b"x").unwrap();
        File::create(lock_path(&path)).unwrap();
        sweep(&root);
        assert!(!path.exists(), "the killed run's directory goes");
        assert!(!lock_path(&path).exists());
        assert!(live.join("f.txt").exists(), "the directory in use stays");
        assert!(lock_path(&live).exists());
        drop(held);
    }

    /// A lock file another process has just created and not locked yet, with no directory yet,
    /// stays; one left without its directory long ago goes (security review S5).
    #[test]
    fn the_sweep_leaves_a_lock_file_just_being_made() {
        let root = ScratchDir::new("scratch-young");
        let young = root.join(format!("{PREFIX}young"));
        File::create(lock_path(&young)).unwrap();
        let old = root.join(format!("{PREFIX}old"));
        let file = File::create(lock_path(&old)).unwrap();
        let long_ago = std::time::SystemTime::now() - 2 * UNLOCKED_GRACE;
        file.set_modified(long_ago).unwrap();
        drop(file);
        sweep(&root);
        assert!(lock_path(&young).exists(), "the young lock file stays");
        assert!(!lock_path(&old).exists(), "the old one goes");
    }
}
