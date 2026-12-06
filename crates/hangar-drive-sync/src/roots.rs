//! Which folders may become sync roots (security review M4).
//!
//! A new root, and a root the person points a missing folder to (`relocate_folder`), is
//! checked on its canonical form:
//!
//! - **Canonical:** `canonicalize` must succeed (the folder exists and every link on the way is
//!   resolved); a failure is refused, never skipped.
//! - **Comparison key:** the Windows verbatim prefix (`\\?\`, `\\?\UNC\`) is removed and, on
//!   Windows, the path is compared without regard to case, because NTFS and the Windows path
//!   rules treat `C:\Docs` and `c:\docs` as one folder. Other platforms compare exactly; a
//!   case-insensitive APFS volume may still let two spellings name one folder, which
//!   `canonicalize` does not fold (residual risk, ADR 0001, section 7).
//! - **No nesting:** the new root is refused if it lies inside an existing root or holds one,
//!   in both directions, and if it holds the app's own index.
//! - **No drive roots, no system folders:** a drive or volume root (`C:\`, `/`, a UNC share),
//!   the Windows, program and program data folders, the user's application data, the home
//!   folder itself, the usual Unix and macOS system folders, and Hangar's own folder below the
//!   local application data on every platform, with every folder that holds it (on Linux
//!   `~/.local/share` and `~/.local` are refused for that reason alone).
//! - **No other cloud's folder:** two sync clients on one folder fight over every change. The
//!   roots this module can see are refused in both directions: OneDrive from the environment
//!   variables its client sets for the session (`OneDrive`, `OneDriveConsumer`,
//!   `OneDriveCommercial`) and from `HKCU\Software\Microsoft\OneDrive\Accounts\<account>`
//!   value `UserFolder` (the registry also lists accounts whose variables are not set in this
//!   process, for example a business account added later), Dropbox from its `info.json`,
//!   iCloud Drive on Windows (`%USERPROFILE%\iCloudDrive`), and on macOS everything below
//!   `~/Library/CloudStorage` (every File Provider client: OneDrive, Google Drive, Dropbox,
//!   Box) and `~/Library/Mobile Documents` (iCloud). Other clients are not recognised.
//! - **No shell junction on the way:** a folder whose name ends in `.{GUID}` is a namespace
//!   junction for the Windows Explorer shell, which then shows another place or a system object
//!   for it (security review MEDIUM 1). A root with such a name anywhere in its path is refused
//!   on every platform: the account's folder name comes from the root's name, and on Windows
//!   "Open folder" would show the junction's target. Names the person may well have on their
//!   own (a reserved Windows name, an 8.3 shape, a macOS bundle ending) stay allowed for a
//!   folder they pick themselves; the app proposes none of them (`root_dir_name` of the app)
//!   and its file manager never runs one.
//! - **One exception:** Hangar Note's notes folder below the local application data, computed
//!   and checked on directory handles by [`notes`] (ADR 0003, section 5), skips the system rule
//!   and nothing else, and only when its key equals the candidate's.

use std::path::{Path, PathBuf};

pub mod notes;

/// Why a folder cannot become a sync root.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RootError {
    /// The folder does not exist or its path cannot be resolved.
    #[error("the folder cannot be resolved: {0}")]
    Unresolved(String),
    /// It lies inside another sync root, or holds one.
    #[error("the folder overlaps another synced folder")]
    Overlaps,
    /// It holds the app's own index.
    #[error("the folder holds the app's own index")]
    HoldsIndex,
    /// A drive or volume root.
    #[error("a whole drive cannot be synced")]
    DriveRoot,
    /// A system folder, the home folder or application data.
    #[error("a system folder cannot be synced")]
    System,
    /// Another sync client's folder.
    #[error("the folder belongs to {0}")]
    OtherCloud(&'static str),
    /// A name on the way ends in `.{GUID}`, a Windows shell junction (module docs).
    #[error("the folder's path holds a Windows shell junction name")]
    ShellJunction,
}

/// The comparison key of a canonical path (module docs).
pub fn key(path: &Path) -> String {
    let text = path.to_string_lossy();
    let text = if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{rest}")
    } else if let Some(rest) = text.strip_prefix(r"\\?\") {
        rest.to_owned()
    } else {
        text.into_owned()
    };
    let sep = std::path::MAIN_SEPARATOR;
    let mut text = text.trim_end_matches(sep).to_owned();
    if text.is_empty() || text.ends_with(':') {
        // "/" or "C:" keep their separator, so every key of a root ends without one.
        text.push(sep);
    }
    if cfg!(windows) {
        text = text.replace('/', "\\").to_lowercase();
    }
    text
}

/// Whether `inner` is `outer` or lies below it (keys of [`key`]).
pub fn within(inner: &str, outer: &str) -> bool {
    let sep = std::path::MAIN_SEPARATOR;
    if inner == outer {
        return true;
    }
    let outer = if outer.ends_with(sep) {
        outer.to_owned()
    } else {
        format!("{outer}{sep}")
    };
    inner.starts_with(&outer)
}

/// Whether two keys overlap in either direction.
pub fn overlap(a: &str, b: &str) -> bool {
    within(a, b) || within(b, a)
}

fn is_drive_root(key: &str) -> bool {
    let sep = std::path::MAIN_SEPARATOR;
    if key.ends_with(sep) {
        // "/" and "c:\".
        return true;
    }
    if cfg!(windows) {
        // A UNC share root: "\\server\share".
        if let Some(rest) = key.strip_prefix(r"\\") {
            return rest.split('\\').filter(|s| !s.is_empty()).count() <= 2;
        }
    }
    false
}

/// What the platform forbids: (folder, whether folders below it are forbidden as well).
fn system_folders() -> Vec<(PathBuf, bool)> {
    let mut out = Vec::new();
    let mut add = |path: Option<PathBuf>, below: bool| {
        if let Some(p) = path {
            if !p.as_os_str().is_empty() {
                out.push((p, below));
            }
        }
    };
    let env = |name: &str| std::env::var_os(name).map(PathBuf::from);
    if cfg!(windows) {
        for name in [
            "SystemRoot",
            "windir",
            "ProgramFiles",
            "ProgramFiles(x86)",
            "ProgramW6432",
            "ProgramData",
            "APPDATA",
            "LOCALAPPDATA",
        ] {
            add(env(name), true);
        }
        add(env("USERPROFILE"), false);
    } else {
        for dir in [
            "/bin",
            "/boot",
            "/dev",
            "/etc",
            "/lib",
            "/lib64",
            "/opt",
            "/proc",
            "/root",
            "/run",
            "/sbin",
            "/srv",
            "/sys",
            "/usr",
            "/var",
            "/System",
            "/Library",
            "/Applications",
            "/private",
            "/Volumes",
            "/home",
            "/Users",
        ] {
            // `/home` and `/Users` themselves, not the homes below them.
            let below = !matches!(dir, "/Volumes" | "/home" | "/Users");
            add(Some(PathBuf::from(dir)), below);
        }
        add(dirs::home_dir(), false);
        add(dirs::home_dir().map(|h| h.join("Library")), true);
    }
    // Hangar's own folder, on every platform: on Linux the local application data
    // (`~/.local/share`) is no system folder, and Drive never creates any level of Hangar's
    // place (ADR 0003, section 5). The notes folder in it passes only through the exception.
    add(dirs::data_local_dir().map(|d| d.join(notes::APP_DIR)), true);
    out
}

/// The roots of other sync clients this module recognises (module docs).
pub fn other_clouds() -> Vec<(&'static str, PathBuf)> {
    let mut out = Vec::new();
    for name in ["OneDrive", "OneDriveConsumer", "OneDriveCommercial"] {
        if let Some(p) = std::env::var_os(name) {
            out.push(("OneDrive", PathBuf::from(p)));
        }
    }
    for p in onedrive_registry_folders() {
        out.push(("OneDrive", p));
    }
    for p in dropbox_folders() {
        out.push(("Dropbox", p));
    }
    if cfg!(windows) {
        if let Some(home) = std::env::var_os("USERPROFILE") {
            out.push(("iCloud Drive", PathBuf::from(home).join("iCloudDrive")));
        }
    }
    if cfg!(target_os = "macos") {
        if let Some(home) = dirs::home_dir() {
            out.push((
                "a cloud storage app",
                home.join("Library").join("CloudStorage"),
            ));
            out.push((
                "iCloud Drive",
                home.join("Library").join("Mobile Documents"),
            ));
        }
    }
    out
}

/// `path` of Dropbox's `info.json` files (personal and business accounts).
fn dropbox_folders() -> Vec<PathBuf> {
    let mut files = Vec::new();
    if let Some(d) = dirs::config_dir() {
        files.push(d.join("Dropbox").join("info.json"));
    }
    if let Some(d) = dirs::data_local_dir() {
        files.push(d.join("Dropbox").join("info.json"));
    }
    if let Some(h) = dirs::home_dir() {
        files.push(h.join(".dropbox").join("info.json"));
    }
    let mut out = Vec::new();
    for file in files {
        // A small file the Dropbox client writes; anything larger is not read.
        let Ok(meta) = std::fs::metadata(&file) else {
            continue;
        };
        if meta.len() > 64 * 1024 {
            continue;
        }
        let Ok(bytes) = std::fs::read(&file) else {
            continue;
        };
        let Ok(value) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
            continue;
        };
        if let Some(accounts) = value.as_object() {
            for account in accounts.values() {
                if let Some(path) = account.get("path").and_then(|p| p.as_str()) {
                    out.push(PathBuf::from(path));
                }
            }
        }
    }
    out
}

#[cfg(windows)]
fn onedrive_registry_folders() -> Vec<PathBuf> {
    use std::ffi::OsString;
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use windows_sys::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_SZ};

    let wide = |s: &str| -> Vec<u16> {
        std::ffi::OsStr::new(s)
            .encode_wide()
            .chain(Some(0))
            .collect()
    };
    let value = wide("UserFolder");
    let mut out = Vec::new();
    let accounts =
        std::iter::once("Personal".to_owned()).chain((1..=9).map(|n| format!("Business{n}")));
    for account in accounts {
        let subkey = wide(&format!(r"Software\Microsoft\OneDrive\Accounts\{account}"));
        let mut buf = vec![0u16; 1024];
        let mut bytes = u32::try_from(buf.len() * 2).unwrap_or(u32::MAX);
        // SAFETY: `subkey` and `value` are NUL-terminated and live across the call; `buf` holds
        // `bytes` bytes, and the function writes at most that many and updates `bytes`. The
        // type pointer is null, which the API allows.
        let status = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                subkey.as_ptr(),
                value.as_ptr(),
                RRF_RT_REG_SZ,
                std::ptr::null_mut(),
                buf.as_mut_ptr().cast(),
                &mut bytes,
            )
        };
        if status != 0 {
            continue;
        }
        let units = (bytes as usize / 2).min(buf.len());
        let text: &[u16] = &buf[..units];
        let end = text.iter().position(|&c| c == 0).unwrap_or(text.len());
        if end > 0 {
            out.push(PathBuf::from(OsString::from_wide(&text[..end])));
        }
    }
    out
}

#[cfg(not(windows))]
fn onedrive_registry_folders() -> Vec<PathBuf> {
    Vec::new()
}

/// The canonical form of a folder, refused if it cannot be resolved.
pub fn canonical(path: &Path) -> Result<PathBuf, RootError> {
    std::fs::canonicalize(path).map_err(|e| RootError::Unresolved(e.kind().to_string()))
}

/// Checks the comparison key of a resolved candidate against the existing roots, the index
/// directory, the forbidden folders and other clouds' roots (module docs). Pure apart from
/// the lists it is given, so the rules are tested on any platform.
pub fn check_key(
    candidate: &str,
    existing: &[String],
    index_dir: Option<&str>,
    system: &[(String, bool)],
    clouds: &[(&'static str, String)],
) -> Result<(), RootError> {
    check_key_with(candidate, existing, index_dir, system, clouds, None)
}

/// [`check_key`] with the root exception of [`notes`] (ADR 0003, section 5): when `exception`
/// is the key of the checked notes folder and `candidate` equals it, the system rule is skipped;
/// a key below or above it, and every other rule, is checked as for any root.
pub fn check_key_with(
    candidate: &str,
    existing: &[String],
    index_dir: Option<&str>,
    system: &[(String, bool)],
    clouds: &[(&'static str, String)],
    exception: Option<&str>,
) -> Result<(), RootError> {
    if is_drive_root(candidate) {
        return Err(RootError::DriveRoot);
    }
    if existing.iter().any(|e| overlap(candidate, e)) {
        return Err(RootError::Overlaps);
    }
    if index_dir.is_some_and(|i| within(i, candidate)) {
        return Err(RootError::HoldsIndex);
    }
    let excepted = exception == Some(candidate);
    for (dir, below) in system.iter().filter(|_| !excepted) {
        // The folder itself, anything below it where that is forbidden too, and any folder
        // that holds it.
        if candidate == dir || (*below && within(candidate, dir)) || within(dir, candidate) {
            return Err(RootError::System);
        }
    }
    for (name, root) in clouds {
        if overlap(candidate, root) {
            return Err(RootError::OtherCloud(name));
        }
    }
    Ok(())
}

/// Checks `candidate` as a new sync root next to `existing` (module docs) and returns its
/// canonical form. The existing roots are resolved too; one that cannot be resolved (a drive
/// that is not attached) is compared by its stored form.
pub fn check_root(candidate: &Path, existing: &[PathBuf]) -> Result<PathBuf, RootError> {
    let resolved = canonical(candidate)?;
    if !resolved.is_dir() {
        return Err(RootError::Unresolved("not a directory".into()));
    }
    check_resolved(&resolved, existing, None)?;
    Ok(resolved)
}

/// [`check_root`] for a folder that may not exist yet (security review L4): the app checks a
/// proposed place before it creates it, so nothing is ever created where a root is refused.
/// The nearest existing ancestor is resolved and the missing names, plain names only, are put
/// after it; an existing `candidate` is checked by [`check_root`].
pub fn check_planned_root(candidate: &Path, existing: &[PathBuf]) -> Result<PathBuf, RootError> {
    if candidate.exists() {
        return check_root(candidate, existing);
    }
    let mut missing = Vec::new();
    let mut base = candidate;
    while !base.exists() {
        let Some(name) = base.file_name() else {
            return Err(RootError::Unresolved("no existing parent".into()));
        };
        missing.push(name.to_owned());
        base = base
            .parent()
            .ok_or_else(|| RootError::Unresolved("no existing parent".into()))?;
    }
    // `file_name` is never `..` or `.`, but a candidate such as `a/../b` would still walk; only
    // plain components are taken.
    if candidate.components().any(|c| {
        !matches!(
            c,
            std::path::Component::Normal(_)
                | std::path::Component::RootDir
                | std::path::Component::Prefix(_)
        )
    }) {
        return Err(RootError::Unresolved("not a plain path".into()));
    }
    let mut resolved = canonical(base)?;
    if !resolved.is_dir() {
        return Err(RootError::Unresolved("not a directory".into()));
    }
    for name in missing.iter().rev() {
        resolved.push(name);
    }
    check_resolved(&resolved, existing, None)?;
    Ok(resolved)
}

/// The rules of [`check_root`] for a resolved path, with the key of the root exception where
/// [`notes`] checked it.
fn check_resolved(
    resolved: &Path,
    existing: &[PathBuf],
    exception: Option<&str>,
) -> Result<(), RootError> {
    if has_shell_junction(resolved) {
        return Err(RootError::ShellJunction);
    }
    let existing: Vec<String> = existing
        .iter()
        .map(|p| key(&std::fs::canonicalize(p).unwrap_or_else(|_| p.clone())))
        .collect();
    let index = crate::index::default_index_path()
        .and_then(|p| p.parent().map(Path::to_path_buf))
        .map(|d| key(&std::fs::canonicalize(&d).unwrap_or(d)));
    let clouds: Vec<(&'static str, String)> = other_clouds()
        .into_iter()
        .map(|(name, p)| (name, key(&std::fs::canonicalize(&p).unwrap_or(p))))
        .collect();
    let system: Vec<(String, bool)> = system_folders()
        .into_iter()
        .map(|(p, below)| (key(&std::fs::canonicalize(&p).unwrap_or(p)), below))
        .collect();
    check_key_with(
        &key(resolved),
        &existing,
        index.as_deref(),
        &system,
        &clouds,
        exception,
    )
}

/// Whether a name of `path` ends in `.{GUID}` (module docs).
fn has_shell_junction(path: &Path) -> bool {
    path.components().any(|c| match c {
        std::path::Component::Normal(name) => {
            hangar_drive_protocol::name::is_shell_junction(&name.to_string_lossy())
        }
        _ => false,
    })
}

/// The files at `path` a new sync root would upload (ux-concept 6.5): regular files below it,
/// links and other entries skipped and never followed, names of the built-in ignore list
/// (`hangar_drive_protocol::name::is_ignored`) left out with everything below them. Counting
/// stops at `limit`, so a huge tree answers quickly with "at least `limit`".
pub fn count_files(path: &Path, limit: u64) -> u64 {
    let mut count = 0u64;
    let mut stack = vec![(path.to_path_buf(), true)];
    while let Some((dir, at_root)) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(name) = name.to_str() else {
                continue;
            };
            if hangar_drive_protocol::name::is_ignored(name, at_root) {
                continue;
            }
            // `file_type` of a directory entry does not follow links.
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_symlink() {
                continue;
            }
            if kind.is_dir() {
                #[cfg(windows)]
                {
                    use std::os::windows::fs::MetadataExt;
                    // Junctions and other reparse points are not entered.
                    if std::fs::symlink_metadata(entry.path())
                        .is_ok_and(|m| m.file_attributes() & 0x400 != 0)
                    {
                        continue;
                    }
                }
                stack.push((entry.path(), false));
            } else if kind.is_file() {
                count += 1;
                if count >= limit {
                    return count;
                }
            }
        }
    }
    count
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scratch::ScratchDir;

    // Security review L4: a place that does not exist yet is checked before anything is
    // created; nothing is created by the check.
    #[test]
    fn a_planned_root_is_checked_without_creating_it() {
        let dir = ScratchDir::new("roots-planned-root");
        std::fs::create_dir_all(dir.join("taken")).unwrap();
        let planned = dir.join("new").join("Docs");
        let resolved = check_planned_root(&planned, &[]).unwrap();
        assert!(resolved.ends_with(Path::new("new").join("Docs")));
        assert!(
            !planned.exists() && !dir.join("new").exists(),
            "nothing created"
        );
        // Below an existing root it overlaps, as an existing folder would.
        assert_eq!(
            check_planned_root(&dir.join("taken").join("inner"), &[dir.join("taken")]),
            Err(RootError::Overlaps)
        );
        assert!(matches!(
            check_planned_root(&dir.join("new").join("..").join("x"), &[]),
            Err(RootError::Unresolved(_))
        ));
        // An existing folder is checked as before.
        assert!(check_planned_root(&dir.join("taken"), &[]).is_ok());
    }

    // Security review MEDIUM 1: a shell junction name anywhere on the way is refused, planned
    // or existing; a bundle ending or a reserved-looking name the person chose is not.
    #[test]
    fn a_shell_junction_name_never_becomes_a_root() {
        let dir = ScratchDir::new("roots-junction-root");
        let junction = dir.join("Photos.{0AFACED1-E828-11D1-9187-B532F1E9575D}");
        std::fs::create_dir_all(&junction).unwrap();
        std::fs::create_dir_all(dir.join("Photos.app")).unwrap();
        assert_eq!(check_root(&junction, &[]), Err(RootError::ShellJunction));
        assert_eq!(
            check_planned_root(&junction.join("Inner"), &[]),
            Err(RootError::ShellJunction)
        );
        assert_eq!(
            check_planned_root(&dir.join("New.{0AFACED1-E828-11D1-9187-B532F1E9575D}"), &[]),
            Err(RootError::ShellJunction)
        );
        assert!(check_root(&dir.join("Photos.app"), &[]).is_ok());
        assert!(check_planned_root(&dir.join("Photos_{0AFACED1}"), &[]).is_ok());
    }

    #[test]
    fn files_are_counted_without_the_ignore_list_and_up_to_a_limit() {
        let dir = ScratchDir::new("roots-count-files");
        std::fs::create_dir_all(dir.join("sub").join(".hangar-drive")).unwrap();
        std::fs::create_dir_all(dir.join(".hangar-drive")).unwrap();
        for name in [
            "a.txt",
            "b.txt",
            "Thumbs.db",
            ".hangar-drive/marker",
            "sub/c.txt",
        ] {
            std::fs::write(dir.join(name), b"x").unwrap();
        }
        // Thumbs.db and the reserved directory are ignored, below the root as well (security
        // review 2026-12-03): they are never uploaded, so they are not counted.
        std::fs::write(dir.join("sub").join(".hangar-drive").join("d.txt"), b"x").unwrap();
        assert_eq!(count_files(&dir, 100), 3);
        assert_eq!(count_files(&dir, 2), 2);
        assert_eq!(count_files(&dir.join("missing"), 100), 0);
    }

    fn k(s: &str) -> String {
        key(Path::new(s))
    }

    #[cfg(windows)]
    #[test]
    fn windows_keys_drop_the_verbatim_prefix_and_case() {
        assert_eq!(k(r"\\?\C:\Users\X\Docs"), k(r"c:\users\x\docs"));
        assert_eq!(k(r"\\?\C:\"), r"c:\");
        assert_eq!(k(r"\\?\UNC\srv\share\x"), r"\\srv\share\x");
        assert_eq!(k(r"C:\Docs\"), k(r"c:\DOCS"));
        assert!(within(&k(r"C:\Docs\Sub"), &k(r"c:\docs")));
        assert!(!within(&k(r"C:\Docs2"), &k(r"C:\Docs")));
        assert!(is_drive_root(&k(r"\\?\D:\")));
        assert!(is_drive_root(&k(r"\\srv\share")));
        assert!(!is_drive_root(&k(r"\\srv\share\dir")));
    }

    #[cfg(windows)]
    #[test]
    fn the_rules_on_windows_paths() {
        let system = vec![(k(r"C:\Windows"), true), (k(r"C:\Users\X"), false)];
        let clouds = vec![("OneDrive", k(r"C:\Users\X\OneDrive"))];
        let existing = vec![k(r"C:\Users\X\Docs")];
        let check = |c: &str| {
            check_key(
                &k(c),
                &existing,
                Some(&k(r"C:\Users\X\AppData\Roaming\hd")),
                &system,
                &clouds,
            )
        };
        assert_eq!(check(r"\\?\C:\Users\X\Music"), Ok(()));
        // Both directions of nesting, any case.
        assert_eq!(check(r"c:\users\x\docs\inner"), Err(RootError::Overlaps));
        assert_eq!(check(r"\\?\C:\USERS\X\DOCS"), Err(RootError::Overlaps));
        assert_eq!(check(r"C:\Users\X\Documents"), Ok(()));
        assert_eq!(check(r"C:\"), Err(RootError::DriveRoot));
        assert_eq!(check(r"C:\Windows\Temp"), Err(RootError::System));
        // The home holds the existing root as well; without it, the system rule answers.
        assert_eq!(check(r"C:\Users\X"), Err(RootError::Overlaps));
        let alone = |c: &str| check_key(&k(c), &[], None, &system, &clouds);
        assert_eq!(
            alone(r"C:\Users\X"),
            Err(RootError::System),
            "the home itself"
        );
        assert_eq!(alone(r"C:\Users"), Err(RootError::System), "above the home");
        assert_eq!(
            check(r"C:\Users\X\OneDrive\Pictures"),
            Err(RootError::OtherCloud("OneDrive"))
        );
        let holds_index = check_key(&k(r"C:\Data"), &[], Some(&k(r"C:\Data\hd")), &[], &[]);
        assert_eq!(holds_index, Err(RootError::HoldsIndex));
    }

    #[cfg(not(windows))]
    #[test]
    fn the_rules_on_unix_paths() {
        let system = vec![(k("/etc"), true), (k("/home/x"), false)];
        let clouds = vec![("Dropbox", k("/home/x/Dropbox"))];
        // Outside the home folder, so the home folder itself is refused as a system folder and
        // not first as one that holds an existing root.
        let existing = vec![k("/srv/Docs")];
        let check = |c: &str| check_key(&k(c), &existing, None, &system, &clouds);
        assert_eq!(check("/home/x/Music"), Ok(()));
        assert_eq!(check("/srv/Docs/inner"), Err(RootError::Overlaps));
        assert_eq!(check("/srv"), Err(RootError::Overlaps));
        assert_eq!(check("/home/x"), Err(RootError::System));
        assert_eq!(check("/"), Err(RootError::DriveRoot));
        assert_eq!(check("/etc/x"), Err(RootError::System));
        assert_eq!(
            check("/home/x/Dropbox"),
            Err(RootError::OtherCloud("Dropbox"))
        );
    }

    // Security review O2: Hangar's own folder below the local application data is a system
    // folder on every platform, with everything below it. On Windows and macOS the folder that
    // holds it is refused already; on Linux `~/.local/share` is not. Drive never creates any of
    // it, so a place there is never a root the person picks. The notes folder itself passes
    // only through the exception of its own check.
    #[test]
    fn hangars_own_folder_is_a_system_folder_on_every_platform() {
        let hangar = dirs::data_local_dir()
            .expect("a local data folder")
            .join(notes::APP_DIR);
        let system: Vec<(String, bool)> = system_folders()
            .into_iter()
            .map(|(p, below)| (key(&p), below))
            .collect();
        assert!(
            system.contains(&(key(&hangar), true)),
            "named on its own, not only through a folder that holds it"
        );
        let notes = hangar.join(notes::NOTES_DIR);
        let holder = hangar
            .parent()
            .expect("the local data folder")
            .to_path_buf();
        for candidate in [
            holder,
            hangar.clone(),
            notes.clone(),
            notes.join("inner"),
            hangar.join("other"),
        ] {
            assert_eq!(
                check_key(&key(&candidate), &[], None, &system, &[]),
                Err(RootError::System),
                "{candidate:?}"
            );
        }
        let exception = key(&notes);
        let excepted = |candidate: &Path| {
            check_key_with(&key(candidate), &[], None, &system, &[], Some(&exception))
        };
        assert_eq!(excepted(&notes), Ok(()), "the checked notes folder itself");
        assert_eq!(excepted(&notes.join("inner")), Err(RootError::System));
        assert_eq!(excepted(&hangar.join("other")), Err(RootError::System));
    }

    #[test]
    fn unresolvable_folders_are_refused() {
        let missing = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("tests")
            .join(".tmp")
            .join("no-such-folder-for-roots");
        assert!(matches!(
            check_root(&missing, &[]),
            Err(RootError::Unresolved(_))
        ));
    }

    #[test]
    fn a_real_folder_inside_another_root_is_refused_in_both_directions() {
        let base = ScratchDir::new("roots-nesting");
        let inner = base.join("Outer").join("Inner");
        std::fs::create_dir_all(&inner).unwrap();
        let outer = base.join("Outer");
        assert!(check_root(&outer, &[]).is_ok());
        assert_eq!(
            check_root(&inner, std::slice::from_ref(&outer)),
            Err(RootError::Overlaps)
        );
        assert_eq!(
            check_root(&outer, std::slice::from_ref(&inner)),
            Err(RootError::Overlaps)
        );
        #[cfg(windows)]
        {
            // Another spelling of the same folder.
            let upper = PathBuf::from(outer.to_string_lossy().to_uppercase());
            assert_eq!(
                check_root(&upper, std::slice::from_ref(&outer)),
                Err(RootError::Overlaps)
            );
        }
    }
}
