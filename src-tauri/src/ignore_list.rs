//! "Edit ignore list" in a folder's menu: the folder's ignore file
//! ([`hangar_drive_sync::ignore_file`]) opened in the person's text editor.
//!
//! The window names only the folder; the path is always `<root>/.hangarignore`, so no text from
//! the window reaches the file system or the shell. The file is opened only when it is a regular
//! file right at the root (no link, no directory, nothing that resolves elsewhere), and on Linux
//! and macOS only when it is not executable, since the file comes from other devices and an
//! opener may offer to run an executable script. A missing file is made with the defaults first
//! and never replaces one that is there. The same check runs once more right before the editor
//! starts ([`recheck`], security review N3), so a file swapped in between is not opened.

use std::io::Write as _;
use std::path::{Path, PathBuf};

use hangar_drive_sync::ignore_file::{default_content, IGNORE_FILE};

/// The ignore file of the folder at `root`, made with the defaults when it is missing, checked
/// as the module docs say; its canonical path.
pub fn prepare(root: &Path) -> std::io::Result<PathBuf> {
    let root = std::fs::canonicalize(root)?;
    if !root.is_dir() {
        return Err(std::io::Error::other("the folder is not there"));
    }
    let path = root.join(IGNORE_FILE);
    match std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)
    {
        Ok(mut file) => {
            file.write_all(default_content().as_bytes())?;
            file.sync_all()?;
        }
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(e),
    }
    checked(&path, &root)
}

/// The check of [`prepare`] once more for the canonical `path` it returned, right before the
/// editor starts: still a regular file right in its folder, no link, not executable.
pub fn recheck(path: &Path) -> std::io::Result<()> {
    let root = path
        .parent()
        .ok_or_else(|| std::io::Error::other("the ignore file has no folder"))?;
    let canonical = checked(path, root)?;
    if canonical != path {
        return Err(std::io::Error::other("the ignore file moved"));
    }
    Ok(())
}

/// The canonical path of the ignore file at `path` in the canonical folder `root`, when it is a
/// regular file right there (module docs).
fn checked(path: &Path, root: &Path) -> std::io::Result<PathBuf> {
    let meta = std::fs::symlink_metadata(path)?;
    if !meta.file_type().is_file() {
        return Err(std::io::Error::other("the ignore file is no regular file"));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if meta.permissions().mode() & 0o111 != 0 {
            return Err(std::io::Error::other("the ignore file is executable"));
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(std::io::Error::other("the ignore file is a reparse point"));
        }
    }
    let canonical = std::fs::canonicalize(path)?;
    if canonical.parent() != Some(root) {
        return Err(std::io::Error::other("the ignore file lies elsewhere"));
    }
    Ok(canonical)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(name: &str) -> PathBuf {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests")
            .join(".tmp")
            .join(name);
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn a_missing_file_is_made_with_the_defaults_and_one_there_is_kept() {
        let root = dir("ignore-list-make");
        let path = prepare(&root).unwrap();
        assert_eq!(path.file_name().unwrap(), IGNORE_FILE);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), default_content());
        std::fs::write(&path, "own.txt\n").unwrap();
        let again = prepare(&root).unwrap();
        assert_eq!(again, path);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "own.txt\n");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn only_a_regular_file_at_the_root_is_opened() {
        // A directory of that name is refused, and nothing is made in its place.
        let root = dir("ignore-list-dir");
        std::fs::create_dir(root.join(IGNORE_FILE)).unwrap();
        assert!(prepare(&root).is_err());
        assert!(root.join(IGNORE_FILE).is_dir());
        // A folder that is gone is refused.
        assert!(prepare(&root.join("gone")).is_err());
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A link at the root that points at another file is never opened (creating one needs
    /// rights Windows may not grant the test; then there is nothing to check).
    #[test]
    fn a_link_in_place_of_the_file_is_refused() {
        let root = dir("ignore-list-link");
        let elsewhere = root.join("elsewhere.txt");
        std::fs::write(&elsewhere, "x\n").unwrap();
        #[cfg(unix)]
        let linked = std::os::unix::fs::symlink(&elsewhere, root.join(IGNORE_FILE)).is_ok();
        #[cfg(windows)]
        let linked = std::os::windows::fs::symlink_file(&elsewhere, root.join(IGNORE_FILE)).is_ok();
        if linked {
            assert!(prepare(&root).is_err());
            assert_eq!(std::fs::read_to_string(&elsewhere).unwrap(), "x\n");
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A file swapped after the first check is refused right before the editor starts.
    #[test]
    fn the_check_runs_again_before_the_editor_starts() {
        let root = dir("ignore-list-recheck");
        let path = prepare(&root).unwrap();
        assert!(recheck(&path).is_ok());
        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir(&path).unwrap();
        assert!(recheck(&path).is_err());
        std::fs::remove_dir(&path).unwrap();
        assert!(recheck(&path).is_err(), "gone");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[test]
    fn an_executable_file_is_refused() {
        use std::os::unix::fs::PermissionsExt;
        let root = dir("ignore-list-exec");
        let path = root.join(IGNORE_FILE);
        std::fs::write(&path, "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        let checked = prepare(&root).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(prepare(&root).is_err());
        assert!(recheck(&checked).is_err());
        let _ = std::fs::remove_dir_all(&root);
    }
}
