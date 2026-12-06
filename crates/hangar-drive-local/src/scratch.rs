//! Test folders below the repository's `tests/.tmp/`, never in the system's temp folder (project
//! rule): the repository is itself a folder the owner's Hangar Drive syncs. A [`ScratchDir`] is
//! removed when it drops, also when its test fails (unwinding drops it). Test code only.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// The start of every folder name of this crate's tests, apart from the other crates' ones.
const PREFIX: &str = "local-";

static NEXT: AtomicU64 = AtomicU64::new(0);

/// The repository's `tests/.tmp/`.
pub fn tmp_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("the crate lies two levels below the repository root")
        .join("tests")
        .join(".tmp")
}

/// A test's own empty folder below [`tmp_root`], removed when it drops.
#[derive(Debug)]
pub struct ScratchDir {
    path: PathBuf,
}

impl ScratchDir {
    /// Makes `local-<tag>-<process>-<n>`.
    ///
    /// # Panics
    ///
    /// When the folder cannot be made: the test cannot run then.
    pub fn new(tag: &str) -> Self {
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let path = tmp_root().join(format!("{PREFIX}{tag}-{}-{n}", std::process::id()));
        fs::create_dir_all(&path).expect("test folder below tests/.tmp");
        Self { path }
    }

    /// The folder.
    pub fn path(&self) -> &Path {
        &self.path
    }
}

// Deliberately no `AsRef<Path>`: a folder passed by value to a generic file call would drop, and
// so be removed, right after it.
impl std::ops::Deref for ScratchDir {
    type Target = Path;
    fn deref(&self) -> &Path {
        &self.path
    }
}

impl Drop for ScratchDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}
