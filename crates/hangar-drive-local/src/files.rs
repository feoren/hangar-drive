//! The files of the contract (ADR 0003, section 1), in Drive's local data folder
//! `dirs::data_local_dir()/com.feoren.hangar-drive/` (Tauri's `app_local_data_dir` is the same):
//!
//! - `install.json` names the contract versions this build serves, its program and its version.
//!   The app writes it on every start, also when the server does not run, so Hangar Note can tell
//!   "not installed" from "not running"; it is never removed by the server.
//! - `endpoint.json` names the port, the process and the token of a running server. It is written
//!   when the server starts, readable by its owner only (platform module), and removed when the
//!   server stops if it is still this run's.
//! - Hangar Note's `install.json` in `dirs::data_local_dir()/com.feoren.hangar-note/` decides
//!   whether the server starts at all ([`note_installed`]). That is no security check (a
//!   same-user process can write the file); it keeps the listener off on every machine without
//!   Hangar Note.
//!
//! Every write goes to a temporary file in the same folder first and is renamed over the target,
//! so a reader sees the old or the new file, never half of one.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::platform;
use crate::proof::{constant_time_eq, Token};

/// Drive's identifier: its files live in `dirs::data_local_dir()/<identifier>`.
pub const DRIVE_IDENTIFIER: &str = "com.feoren.hangar-drive";
/// Hangar Note's identifier.
pub const NOTE_IDENTIFIER: &str = "com.feoren.hangar-note";
/// Drive's and Hangar Note's install file.
pub const INSTALL_FILE: &str = "install.json";
/// The file with the running server's port and token.
pub const ENDPOINT_FILE: &str = "endpoint.json";
/// The format version of both of Drive's files.
pub const FILE_VERSION: u64 = 1;
/// The contract this crate serves.
pub const CONTRACT: &str = "drive-local";
/// The versions of [`CONTRACT`] this build serves.
pub const SERVED_VERSIONS: &[u64] = &[1];
/// Hangar Note's `install.json` is read up to this size (the limit its own readers use).
pub const MAX_NOTE_INSTALL_BYTES: u64 = 16 * 1024;
/// `endpoint.json` is read back up to this size (the limit Hangar Note's client uses).
const MAX_ENDPOINT_BYTES: u64 = 4 * 1024;
/// How long a rename over a file another program holds open is retried (Windows refuses the
/// replace while a reader without `FILE_SHARE_DELETE` has it open).
const RENAME_BUDGET: Duration = Duration::from_secs(1);
const RENAME_STEP: Duration = Duration::from_millis(10);

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Drive's local data folder, `dirs::data_local_dir()/com.feoren.hangar-drive`.
pub fn drive_dir() -> Option<PathBuf> {
    dirs::data_local_dir().map(|base| base.join(DRIVE_IDENTIFIER))
}

/// Hangar Note's local data folder, `dirs::data_local_dir()/com.feoren.hangar-note`.
pub fn note_dir() -> Option<PathBuf> {
    dirs::data_local_dir().map(|base| base.join(NOTE_IDENTIFIER))
}

/// A file of the contract could not be written or removed.
#[derive(Debug, thiserror::Error)]
pub enum FileError {
    /// The file system refused.
    #[error("could not write {file}: {source}")]
    Io {
        /// The file's name, never its folder.
        file: &'static str,
        /// What the system said.
        #[source]
        source: io::Error,
    },
    /// The program's path is no valid UTF-8 and cannot go into JSON.
    #[error("the program's path cannot be written to {INSTALL_FILE}")]
    ExeNotUtf8,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct InstallOut<'a> {
    version: u64,
    contracts: Contracts,
    exe: &'a str,
    app_version: &'a str,
}

#[derive(Serialize)]
struct Contracts {
    #[serde(rename = "drive-local")]
    drive_local: &'static [u64],
}

/// The bytes of Drive's `install.json` (ADR 0003, section 1).
pub fn install_json(exe: &Path, app_version: &str) -> Result<Vec<u8>, FileError> {
    let exe = exe.to_str().ok_or(FileError::ExeNotUtf8)?;
    serde_json::to_vec_pretty(&InstallOut {
        version: FILE_VERSION,
        contracts: Contracts {
            drive_local: SERVED_VERSIONS,
        },
        exe,
        app_version,
    })
    .map_err(|_| FileError::ExeNotUtf8)
}

/// Writes Drive's `install.json` into `dir` (created if missing). `exe` is this program,
/// `app_version` the version shown (`X.Y.Z-B`).
pub fn write_install(dir: &Path, exe: &Path, app_version: &str) -> Result<(), FileError> {
    let bytes = install_json(exe, app_version)?;
    let io = |source| FileError::Io {
        file: INSTALL_FILE,
        source,
    };
    fs::create_dir_all(dir).map_err(io)?;
    write_atomic(&dir.join(INSTALL_FILE), &bytes, create_plain).map_err(io)
}

#[derive(Deserialize)]
struct NoteInstallIn {
    exe: String,
}

/// Whether Hangar Note is installed: its `install.json` in `note_dir` (at most
/// [`MAX_NOTE_INSTALL_BYTES`]) names an absolute `exe` that exists as a file. Unknown fields are
/// ignored; a missing, larger or unreadable file means no.
pub fn note_installed(note_dir: &Path) -> bool {
    let path = note_dir.join(INSTALL_FILE);
    let Ok(bytes) = read_capped(&path, MAX_NOTE_INSTALL_BYTES) else {
        return false;
    };
    let Ok(install) = serde_json::from_slice::<NoteInstallIn>(&bytes) else {
        return false;
    };
    let exe = Path::new(&install.exe);
    exe.is_absolute() && exe.is_file()
}

/// The bytes of `endpoint.json`, in a buffer of exactly their size that is wiped when dropped.
fn endpoint_json(port: u16, pid: u32, token: &Token) -> Zeroizing<Vec<u8>> {
    let head = format!(r#"{{"version":{FILE_VERSION},"port":{port},"pid":{pid},"token":""#);
    let tail = "\"}";
    let mut bytes = Zeroizing::new(Vec::with_capacity(
        head.len() + token.as_str().len() + tail.len(),
    ));
    bytes.extend_from_slice(head.as_bytes());
    bytes.extend_from_slice(token.as_str().as_bytes());
    bytes.extend_from_slice(tail.as_bytes());
    bytes
}

/// Writes `endpoint.json` into `dir` (created if missing, 0700 on Unix), owner-only.
pub(crate) fn write_endpoint(
    dir: &Path,
    port: u16,
    pid: u32,
    token: &Token,
) -> Result<(), FileError> {
    let io = |source| FileError::Io {
        file: ENDPOINT_FILE,
        source,
    };
    platform::prepare_private_dir(dir).map_err(io)?;
    let bytes = endpoint_json(port, pid, token);
    write_atomic(
        &dir.join(ENDPOINT_FILE),
        &bytes,
        platform::create_owner_only,
    )
    .map_err(io)
}

/// Removes `endpoint.json` from `dir` if it is still the one this run wrote (the same bytes,
/// compared in constant time). `Ok(false)`: missing or another run's, left alone.
///
/// Known limit (security review N2): the comparison and the removal are two steps. Another run
/// that writes its `endpoint.json` between them loses its file and counts as not running until it
/// writes it again. Only a second Drive process of the same user could do that, and the app's
/// single instance lock keeps a second one from starting its server; without that lock (a test,
/// a second build with its own identifier) the gap exists.
pub(crate) fn remove_endpoint_if_ours(
    dir: &Path,
    port: u16,
    pid: u32,
    token: &Token,
) -> io::Result<bool> {
    let path = dir.join(ENDPOINT_FILE);
    let found = match read_capped(&path, MAX_ENDPOINT_BYTES) {
        Ok(found) => found,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error),
    };
    if !constant_time_eq(&found, &endpoint_json(port, pid, token)) {
        return Ok(false);
    }
    match fs::remove_file(&path) {
        Ok(()) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

/// Reads a regular file of at most `max` bytes into one buffer that is wiped when dropped.
fn read_capped(path: &Path, max: u64) -> io::Result<Zeroizing<Vec<u8>>> {
    let meta = fs::symlink_metadata(path)?;
    if !meta.is_file() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "not a file"));
    }
    if meta.len() > max {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "file too large"));
    }
    let file = File::open(path)?;
    let capacity = usize::try_from(max).unwrap_or(usize::MAX).saturating_add(1);
    let mut bytes = Zeroizing::new(Vec::with_capacity(capacity));
    file.take(max + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > max {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "file too large"));
    }
    Ok(bytes)
}

fn create_plain(path: &Path) -> io::Result<File> {
    OpenOptions::new().write(true).create_new(true).open(path)
}

/// Writes `data` to a new temporary file next to `path` (made by `create`), then renames it over
/// `path`. The temporary file goes on any failure; the target keeps its old content.
fn write_atomic(path: &Path, data: &[u8], create: fn(&Path) -> io::Result<File>) -> io::Result<()> {
    let (Some(dir), Some(name)) = (path.parent(), path.file_name()) else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "path without folder or file name",
        ));
    };
    let temp = dir.join(format!(
        ".{}.{}.{}.tmp",
        name.to_string_lossy(),
        std::process::id(),
        TEMP_COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    let result = (|| {
        let mut file = create(&temp)?;
        file.write_all(data)?;
        file.sync_all()?;
        drop(file);
        rename_over(&temp, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result
}

fn rename_over(from: &Path, to: &Path) -> io::Result<()> {
    let until = Instant::now() + RENAME_BUDGET;
    loop {
        match fs::rename(from, to) {
            Ok(()) => return Ok(()),
            Err(error)
                if cfg!(windows)
                    && error.kind() == io::ErrorKind::PermissionDenied
                    && Instant::now() < until =>
            {
                std::thread::sleep(RENAME_STEP);
            }
            Err(error) => return Err(error),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scratch::ScratchDir;

    #[test]
    fn install_json_has_the_documented_shape() {
        let exe = if cfg!(windows) {
            PathBuf::from(r"C:\Program Files\Hangar Drive\hangar-drive.exe")
        } else {
            PathBuf::from("/opt/hangar-drive/hangar-drive")
        };
        let bytes = install_json(&exe, "0.1.0-412").unwrap();
        let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(
            value,
            serde_json::json!({
                "version": 1,
                "contracts": { "drive-local": [1] },
                "exe": exe.to_str().unwrap(),
                "appVersion": "0.1.0-412"
            })
        );
        let dir = ScratchDir::new("install");
        let folder = dir.join("drive");
        write_install(&folder, &exe, "0.1.0-412").unwrap();
        assert_eq!(fs::read(folder.join(INSTALL_FILE)).unwrap(), bytes);
        // Written again over the old one, and nothing temporary is left.
        write_install(&folder, &exe, "0.1.0-413").unwrap();
        let names: Vec<_> = fs::read_dir(&folder)
            .unwrap()
            .flatten()
            .map(|e| e.file_name())
            .collect();
        assert_eq!(names, vec![std::ffi::OsString::from(INSTALL_FILE)]);
    }

    #[test]
    fn hangar_note_counts_as_installed_only_with_an_existing_program() {
        let dir = ScratchDir::new("note-install");
        assert!(!note_installed(&dir));
        let exe = dir.join("hangar-note program.exe");
        let write = |exe: &str| {
            let body = serde_json::json!({
                "version": 1, "contract": 1, "exe": exe, "appVersion": "0.7.0-1",
                "notesRoot": "hangar", "commands": ["new-folder"]
            });
            fs::write(dir.join(INSTALL_FILE), body.to_string()).unwrap();
        };
        write(exe.to_str().unwrap());
        assert!(!note_installed(&dir), "the program does not exist yet");
        fs::write(&exe, b"marker").unwrap();
        assert!(note_installed(&dir));
        write("hangar-note.exe");
        assert!(!note_installed(&dir), "a relative path");
        write(dir.to_str().unwrap());
        assert!(!note_installed(&dir), "a folder");
        fs::write(dir.join(INSTALL_FILE), b"{broken").unwrap();
        assert!(!note_installed(&dir));
        let padded = format!(
            r#"{{"exe":{}}}{}"#,
            serde_json::Value::from(exe.to_str().unwrap()),
            " ".repeat(MAX_NOTE_INSTALL_BYTES as usize)
        );
        fs::write(dir.join(INSTALL_FILE), padded).unwrap();
        assert!(!note_installed(&dir), "larger than the cap");
    }

    const TOKEN: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    #[test]
    fn endpoint_json_is_what_hangar_note_reads_and_goes_only_if_ours() {
        let dir = ScratchDir::new("endpoint");
        let folder = dir.join("drive");
        let token = Token::from_hex(TOKEN).unwrap();
        write_endpoint(&folder, 51234, 9876, &token).unwrap();
        let value: serde_json::Value =
            serde_json::from_slice(&fs::read(folder.join(ENDPOINT_FILE)).unwrap()).unwrap();
        assert_eq!(
            value,
            serde_json::json!({ "version": 1, "port": 51234, "pid": 9876, "token": TOKEN })
        );
        // Another run's file (another port or token) stays.
        let other = Token::generate().unwrap();
        assert!(!remove_endpoint_if_ours(&folder, 51234, 9876, &other).unwrap());
        assert!(!remove_endpoint_if_ours(&folder, 51235, 9876, &token).unwrap());
        assert!(folder.join(ENDPOINT_FILE).exists());
        assert!(remove_endpoint_if_ours(&folder, 51234, 9876, &token).unwrap());
        assert!(!folder.join(ENDPOINT_FILE).exists());
        assert!(!remove_endpoint_if_ours(&folder, 51234, 9876, &token).unwrap());
    }

    /// Threat model of ADR 0003, row "a process at low integrity": a protected DACL for SYSTEM
    /// and the user only, and the medium integrity label.
    #[cfg(windows)]
    #[test]
    fn endpoint_json_is_owner_only_with_the_medium_label() {
        let dir = ScratchDir::new("endpoint-acl");
        let token = Token::generate().unwrap();
        write_endpoint(&dir, 1, 2, &token).unwrap();
        // Written twice: the rename over an existing file keeps the new descriptor.
        write_endpoint(&dir, 3, 4, &token).unwrap();
        let path = dir.join(ENDPOINT_FILE);
        let sid = platform::current_user_sid().unwrap();
        let dacl = platform::dacl_sddl(&path).unwrap();
        assert_eq!(dacl, format!("D:P(A;;FA;;;SY)(A;;FA;;;{sid})"), "{dacl}");
        // The system adds the `AI` flag (auto inherited) to the SACL; exactly one label remains.
        let label = platform::label_sddl(&path).unwrap();
        assert!(label.starts_with("S:"), "{label}");
        assert!(label.contains("(ML;;NWNRNX;;;ME)"), "{label}");
        assert_eq!(label.matches("(ML;").count(), 1, "{label}");
        assert!(platform::owner_only_sddl(&sid).ends_with("S:(ML;;NWNRNX;;;ME)"));
        // An existing file is never opened again by the owner-only create.
        assert!(platform::create_owner_only(&path).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn endpoint_json_is_0600_in_a_0700_folder() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = ScratchDir::new("endpoint-mode");
        let folder = dir.join("drive");
        fs::create_dir(&folder).unwrap();
        fs::set_permissions(&folder, fs::Permissions::from_mode(0o755)).unwrap();
        let token = Token::generate().unwrap();
        write_endpoint(&folder, 1, 2, &token).unwrap();
        let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&folder), 0o700);
        assert_eq!(mode(&folder.join(ENDPOINT_FILE)), 0o600);
    }

    #[test]
    fn a_failed_write_leaves_the_old_file_and_no_temporary_one() {
        let dir = ScratchDir::new("atomic");
        let path = dir.join("target.json");
        fs::write(&path, b"old").unwrap();
        let failing: fn(&Path) -> io::Result<File> = |_| Err(io::ErrorKind::Other.into());
        assert!(write_atomic(&path, b"new", failing).is_err());
        assert_eq!(fs::read(&path).unwrap(), b"old");
        assert_eq!(fs::read_dir(&*dir).unwrap().count(), 1);
    }
}
