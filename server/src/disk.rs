//! Free disk space and file entries for the disk reserve (ADR 0001, section 5): below it every
//! upload is refused.
//! Behind a trait so tests can simulate a full disk.

use std::path::{Path, PathBuf};

pub trait DiskSpace: Send + Sync {
    /// Bytes available to the server, `None` if the platform cannot tell.
    fn available(&self) -> Option<u64>;

    /// The file entries (inodes), `None` if the platform cannot tell or the file system has no
    /// fixed number of them.
    fn entries(&self) -> Option<Entries> {
        None
    }
}

/// The file entries (inodes) of a file system with a fixed number of them. Every object is a file
/// of its own, so many small ones can use them up while bytes are still free.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Entries {
    pub total: u64,
    /// Available to the server.
    pub free: u64,
}

/// The most file entries kept free. Enough for the database, the intake log and the directories
/// of uploads in flight, and for the operator to work with.
const MAX_ENTRY_RESERVE: u64 = 10_000;

impl Entries {
    /// `None` for a total of 0: btrfs reports that, since it makes entries as needed.
    fn of(total: u64, free: u64) -> Option<Self> {
        (total > 0).then_some(Self { total, free })
    }

    /// Whether fewer are free than the reserve: 1% of all, at most [`MAX_ENTRY_RESERVE`], so a
    /// small file system is not refused for being small.
    pub fn below_reserve(&self) -> bool {
        self.free < (self.total / 100).min(MAX_ENTRY_RESERVE)
    }
}

/// The file system of the data folder.
#[derive(Debug, Clone)]
pub struct FsDiskSpace {
    path: PathBuf,
}

impl FsDiskSpace {
    pub fn new(path: &Path) -> Self {
        Self {
            path: path.to_path_buf(),
        }
    }
}

impl DiskSpace for FsDiskSpace {
    fn available(&self) -> Option<u64> {
        available_bytes(&self.path)
    }

    fn entries(&self) -> Option<Entries> {
        available_entries(&self.path)
    }
}

#[cfg(unix)]
#[allow(unsafe_code)]
fn statvfs(path: &Path) -> Option<libc::statvfs> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    let c_path = CString::new(path.as_os_str().as_bytes()).ok()?;
    let mut stat = std::mem::MaybeUninit::<libc::statvfs>::uninit();
    // SAFETY: `c_path` is a valid NUL-terminated string that outlives the call, and `stat`
    // points to writable memory of the right size; statvfs initializes it when it returns 0.
    let result = unsafe { libc::statvfs(c_path.as_ptr(), stat.as_mut_ptr()) };
    if result != 0 {
        return None;
    }
    // SAFETY: statvfs returned 0, so it initialized `stat`.
    Some(unsafe { stat.assume_init() })
}

#[cfg(unix)]
fn available_bytes(path: &Path) -> Option<u64> {
    let stat = statvfs(path)?;
    // The field types differ by platform (u32 on macOS, u64 on Linux); both widen to u64.
    #[allow(clippy::unnecessary_cast)]
    let (blocks, size) = (stat.f_bavail as u64, stat.f_frsize as u64);
    blocks.checked_mul(size)
}

#[cfg(unix)]
fn available_entries(path: &Path) -> Option<Entries> {
    let stat = statvfs(path)?;
    // As above: u32 on macOS, u64 on Linux.
    #[allow(clippy::unnecessary_cast)]
    let (total, free) = (stat.f_files as u64, stat.f_favail as u64);
    Entries::of(total, free)
}

#[cfg(not(unix))]
fn available_bytes(_path: &Path) -> Option<u64> {
    None
}

/// Windows has no such number: NTFS grows its file table as needed.
#[cfg(not(unix))]
fn available_entries(_path: &Path) -> Option<Entries> {
    None
}

/// A fixed answer (tests).
#[derive(Debug)]
pub struct FixedDiskSpace {
    bytes: std::sync::atomic::AtomicU64,
    entries: std::sync::Mutex<Option<Entries>>,
}

impl FixedDiskSpace {
    pub fn new(bytes: u64) -> Self {
        Self {
            bytes: std::sync::atomic::AtomicU64::new(bytes),
            entries: std::sync::Mutex::new(None),
        }
    }

    pub fn set(&self, bytes: u64) {
        self.bytes.store(bytes, std::sync::atomic::Ordering::SeqCst);
    }

    /// `total` and `free` as statvfs reports them.
    pub fn set_entries(&self, total: u64, free: u64) {
        *self
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Entries::of(total, free);
    }
}

impl DiskSpace for FixedDiskSpace {
    fn available(&self) -> Option<u64> {
        Some(self.bytes.load(std::sync::atomic::Ordering::SeqCst))
    }

    fn entries(&self) -> Option<Entries> {
        *self
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reports_space_on_unix_and_fixed_values() {
        let real = FsDiskSpace::new(Path::new(env!("CARGO_MANIFEST_DIR")));
        if cfg!(unix) {
            assert!(real.available().is_some_and(|b| b > 0));
        } else {
            assert_eq!(real.available(), None);
        }
        let fixed = FixedDiskSpace::new(5);
        fixed.set(7);
        assert_eq!(fixed.available(), Some(7));
    }

    #[test]
    fn the_real_file_system_reports_plausible_entries_or_none() {
        let real = FsDiskSpace::new(Path::new(env!("CARGO_MANIFEST_DIR")));
        match real.entries() {
            Some(entries) => assert!(entries.total > 0 && entries.free <= entries.total),
            None => assert!(real.available().is_some() || cfg!(not(unix))),
        }
    }

    #[test]
    fn the_entry_reserve_is_a_hundredth_and_bounded() {
        let below = |total, free| Entries::of(total, free).is_some_and(|e| e.below_reserve());
        // A small file system: 1%.
        assert!(below(50_000, 499));
        assert!(!below(50_000, 500));
        // A large one: at most 10,000.
        assert!(below(60_000_000, 9_999));
        assert!(!below(60_000_000, 10_000));
        // btrfs reports 0 of 0 and is never held back by it.
        assert_eq!(Entries::of(0, 0), None);
        assert!(!below(0, 0));
    }
}
