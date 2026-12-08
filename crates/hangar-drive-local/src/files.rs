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

use std::fs::{self, File};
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

/// What else a folder of the contract's files holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DirKind {
    /// Nothing but `install.json` and `endpoint.json`: the folder gets a protected DACL for
    /// SYSTEM and the user on Windows ([`prepare_private_dir`]), which everything in it inherits.
    Exclusive,
    /// Other things too: the contract puts the files in the app's own folder in the local data
    /// (section 1), where the web view keeps its cache (`EBWebView`). A DACL there would be
    /// propagated over that whole tree, so the folder keeps its rights ([`prepare_shared_dir`])
    /// and the files carry their own.
    Shared,
}

/// Creates `dir` (and its parents) and makes it private to the user: mode 0700 on Unix, a
/// protected DACL for SYSTEM and the user on Windows. The folder is opened as itself and must
/// be a plain folder of the user; the rights are set on that handle, never by path. `install.json`
/// and `endpoint.json` lie in it (ADR 0003, section 1). The DACL reaches everything below the
/// folder, so use it only for [`DirKind::Exclusive`].
pub fn prepare_private_dir(dir: &Path) -> io::Result<()> {
    platform::prepare_private_dir(dir)
}

/// Creates `dir` (and its parents) and checks it is a plain folder of the user, without
/// changing its rights on Windows (mode 0700 on Unix). For [`DirKind::Shared`].
pub fn prepare_shared_dir(dir: &Path) -> io::Result<()> {
    platform::prepare_shared_dir(dir)
}

/// [`prepare_private_dir`] or [`prepare_shared_dir`], as `kind` says.
pub fn prepare_dir(dir: &Path, kind: DirKind) -> io::Result<()> {
    match kind {
        DirKind::Exclusive => prepare_private_dir(dir),
        DirKind::Shared => prepare_shared_dir(dir),
    }
}

/// Drive's local data folder, `dirs::data_local_dir()/com.feoren.hangar-drive`.
pub fn drive_dir() -> Option<PathBuf> {
    dirs::data_local_dir().map(|base| base.join(DRIVE_IDENTIFIER))
}

/// The name of the folder a development build keeps the contract's files in, below its own data
/// folder: another folder than the installed app's, so a build from source never replaces its
/// `install.json` or `endpoint.json` (owner's decision of 2026-12-06).
pub const DEV_DIR_NAME: &str = "drive-local";

/// Where the contract's files are written: for a release build Drive's folder in the local data
/// ([`drive_dir`], [`DirKind::Shared`]); for a development build `drive-local` inside `dev_data`,
/// the folder the build keeps all its data in ([`DirKind::Exclusive`]). The two never name the
/// same folder.
pub fn contract_dir(development: bool, dev_data: Option<&Path>) -> Option<(PathBuf, DirKind)> {
    if development {
        dev_data.map(|dir| (dir.join(DEV_DIR_NAME), DirKind::Exclusive))
    } else {
        drive_dir().map(|dir| (dir, DirKind::Shared))
    }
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

/// Writes Drive's `install.json` into `dir` (created if missing, private to the user as for
/// `endpoint.json`: it names the program path and tells nobody else anything). `exe` is this program,
/// `app_version` the version shown (`X.Y.Z-B`).
pub fn write_install(dir: &Path, exe: &Path, app_version: &str) -> Result<(), FileError> {
    let bytes = install_json(exe, app_version)?;
    let io = |source| FileError::Io {
        file: INSTALL_FILE,
        source,
    };
    platform::prepare_private_dir(dir).map_err(io)?;
    write_atomic(&dir.join(INSTALL_FILE), &bytes, platform::create_owner_only).map_err(io)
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

/// Writes `endpoint.json` into `dir` (created if missing, 0700 on Unix), owner-only: the file
/// itself carries the protection, whatever `kind` leaves of the folder's rights.
pub(crate) fn write_endpoint(
    dir: &Path,
    kind: DirKind,
    port: u16,
    pid: u32,
    token: &Token,
) -> Result<(), FileError> {
    let io = |source| FileError::Io {
        file: ENDPOINT_FILE,
        source,
    };
    prepare_dir(dir, kind).map_err(io)?;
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
        write_endpoint(&folder, DirKind::Exclusive, 51234, 9876, &token).unwrap();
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
        write_endpoint(&dir, DirKind::Exclusive, 1, 2, &token).unwrap();
        // Written twice: the rename over an existing file keeps the new descriptor.
        write_endpoint(&dir, DirKind::Exclusive, 3, 4, &token).unwrap();
        let path = dir.join(ENDPOINT_FILE);
        let sid = platform::current_user_sid().unwrap();
        // The user as the system spells it in SDDL (`LA` for the built-in Administrator).
        let trustee = platform::sddl_trustee(&sid).unwrap();
        let dacl = platform::dacl_sddl(&path).unwrap();
        assert_eq!(
            dacl,
            format!("D:P(A;;FA;;;SY)(A;;FA;;;{trustee})"),
            "{dacl}"
        );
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
        write_endpoint(&folder, DirKind::Exclusive, 1, 2, &token).unwrap();
        let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&folder), 0o700);
        assert_eq!(mode(&folder.join(ENDPOINT_FILE)), 0o600);
    }

    /// `install.json` is as private as `endpoint.json` (ADR 0003, section 1), and so is the
    /// folder that holds both.
    #[cfg(windows)]
    #[test]
    fn install_json_and_the_folder_are_private_to_the_user() {
        let dir = ScratchDir::new("install-acl");
        let folder = dir.join("drive");
        let exe = PathBuf::from(r"C:\Program Files\Hangar Drive\hangar-drive.exe");
        write_install(&folder, &exe, "0.1.0-1").unwrap();
        write_install(&folder, &exe, "0.1.0-2").unwrap();
        let trustee = platform::sddl_trustee(&platform::current_user_sid().unwrap()).unwrap();
        let file = platform::dacl_sddl(&folder.join(INSTALL_FILE)).unwrap();
        assert_eq!(
            file,
            format!("D:P(A;;FA;;;SY)(A;;FA;;;{trustee})"),
            "{file}"
        );
        let folder_dacl = platform::dacl_sddl(&folder).unwrap();
        assert_eq!(
            folder_dacl,
            // `AI`: the system marks the descriptor auto inherited; the protected flag stays.
            format!("D:PAI(A;OICI;FA;;;SY)(A;OICI;FA;;;{trustee})"),
            "{folder_dacl}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn install_json_is_0600_in_a_0700_folder() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = ScratchDir::new("install-mode");
        let folder = dir.join("drive");
        write_install(
            &folder,
            Path::new("/opt/hangar-drive/hangar-drive"),
            "0.1.0-1",
        )
        .unwrap();
        let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&folder), 0o700);
        assert_eq!(mode(&folder.join(INSTALL_FILE)), 0o600);
    }

    /// Owner's decision of 2026-12-06: a development build writes its `install.json` and
    /// `endpoint.json` into a folder of its own, never into the installed app's.
    #[test]
    fn a_development_build_keeps_its_files_apart_from_the_installed_apps() {
        let dev_data = Path::new("dev-data");
        let (dev, dev_kind) = contract_dir(true, Some(dev_data)).unwrap();
        assert_eq!(dev, dev_data.join(DEV_DIR_NAME));
        assert_eq!(dev_kind, DirKind::Exclusive);
        assert_eq!(contract_dir(true, None), None, "no data folder, no files");
        if let Some(installed) = drive_dir() {
            let (release, release_kind) = contract_dir(false, Some(dev_data)).unwrap();
            assert_eq!(release, installed);
            assert_eq!(release_kind, DirKind::Shared);
            assert_ne!(dev, release);
            assert!(!dev.starts_with(&release) && !release.starts_with(&dev));
        }
    }

    /// Runs `icacls` on `path` with `args` (an argv array) and asserts success.
    #[cfg(windows)]
    fn icacls(path: &Path, args: &[&str]) {
        let status = std::process::Command::new("icacls")
            .arg(path)
            .args(args)
            .stdout(std::process::Stdio::null())
            .status()
            .unwrap();
        assert!(status.success(), "icacls {args:?}");
    }

    /// Gives `path` a protected DACL for SYSTEM and this user, inherited by what it holds, as the
    /// profile gives `%LOCALAPPDATA%`. The scratch folder itself inherits wider rights (a data
    /// drive grants Authenticated Users modify), which the shared kind refuses.
    #[cfg(windows)]
    fn make_private(path: &Path) {
        let sid = platform::current_user_sid().unwrap();
        icacls(
            path,
            &[
                "/inheritance:r",
                "/grant:r",
                &format!("*{sid}:(OI)(CI)F"),
                "/grant:r",
                "*S-1-5-18:(OI)(CI)F",
            ],
        );
    }

    /// The folder of the installed app also holds the web view's cache: a DACL set there would be
    /// propagated over it. The shared kind leaves the rights of the folder and of what lies in it
    /// as they are; the exclusive kind sets them.
    #[cfg(windows)]
    #[test]
    fn a_shared_folder_keeps_its_rights_and_its_children_theirs() {
        let dir = ScratchDir::new("shared-dir");
        let folder = dir.join("drive");
        let cache = folder.join("EBWebView").join("Default");
        fs::create_dir_all(&cache).unwrap();
        make_private(&folder);
        let before = (
            platform::dacl_sddl(&folder).unwrap(),
            platform::dacl_sddl(&cache).unwrap(),
        );
        prepare_shared_dir(&folder).unwrap();
        write_endpoint(&folder, DirKind::Shared, 1, 2, &Token::generate().unwrap()).unwrap();
        let after = (
            platform::dacl_sddl(&folder).unwrap(),
            platform::dacl_sddl(&cache).unwrap(),
        );
        assert_eq!(before, after);
        // The file still protects itself.
        let trustee = platform::sddl_trustee(&platform::current_user_sid().unwrap()).unwrap();
        let file = platform::dacl_sddl(&folder.join(ENDPOINT_FILE)).unwrap();
        assert_eq!(
            file,
            format!("D:P(A;;FA;;;SY)(A;;FA;;;{trustee})"),
            "{file}"
        );

        // The exclusive kind protects the folder and what it holds.
        let own = dir.join("own");
        fs::create_dir_all(own.join("child")).unwrap();
        prepare_private_dir(&own).unwrap();
        let own_dacl = platform::dacl_sddl(&own).unwrap();
        assert_eq!(
            own_dacl,
            format!("D:PAI(A;OICI;FA;;;SY)(A;OICI;FA;;;{trustee})"),
            "{own_dacl}"
        );
        // The child inherits exactly that.
        let child = platform::dacl_sddl(&own.join("child")).unwrap();
        assert_eq!(
            child,
            format!("D:AI(A;OICIID;FA;;;SY)(A;OICIID;FA;;;{trustee})"),
            "{child}"
        );
    }

    /// Security review of step 4: another principal that may add a file to the shared folder or
    /// delete what it holds could plant or swap `endpoint.json`. Such a folder is refused, its
    /// DACL is only read (never set, so nothing is propagated over the web view's cache), and no
    /// file is written into it. Read access for others is fine, as are the principals of the
    /// allow list.
    #[cfg(windows)]
    #[test]
    fn a_shared_folder_others_may_write_to_is_refused_and_left_as_it_is() {
        let dir = ScratchDir::new("shared-open");
        let token = Token::generate().unwrap();
        // `WD` is FILE_ADD_FILE on a folder, `DC` FILE_DELETE_CHILD; S-1-5-4 is INTERACTIVE,
        // S-1-5-11 Authenticated Users.
        for (name, grant) in [
            ("add-file", "*S-1-5-4:(WD)"),
            ("delete-child", "*S-1-5-11:(DC)"),
            ("inherited-modify", "*S-1-5-11:(OI)(CI)M"),
        ] {
            let folder = dir.join(name);
            fs::create_dir_all(folder.join("EBWebView")).unwrap();
            make_private(&folder);
            icacls(&folder, &["/grant", grant]);
            let before = platform::dacl_sddl(&folder).unwrap();
            let error = prepare_shared_dir(&folder).unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::PermissionDenied, "{name}");
            assert!(
                write_endpoint(&folder, DirKind::Shared, 1, 2, &token).is_err(),
                "{name}"
            );
            assert!(!folder.join(ENDPOINT_FILE).exists(), "{name}");
            assert_eq!(platform::dacl_sddl(&folder).unwrap(), before, "{name}");
        }
        // Read for others and full access for Administrators pass.
        let fine = dir.join("fine");
        fs::create_dir_all(&fine).unwrap();
        make_private(&fine);
        icacls(
            &fine,
            &[
                "/grant",
                "*S-1-5-11:(OI)(CI)RX",
                "/grant",
                "*S-1-5-32-544:(OI)(CI)F",
            ],
        );
        prepare_shared_dir(&fine).unwrap();
        write_endpoint(&fine, DirKind::Shared, 1, 2, &token).unwrap();
    }

    /// The same rule on Unix: a shared folder the group or others may write to is refused and
    /// keeps its mode; one they may only read and enter passes and is not narrowed.
    #[cfg(unix)]
    #[test]
    fn a_shared_folder_others_may_write_to_is_refused_and_keeps_its_mode() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = ScratchDir::new("shared-mode");
        let token = Token::generate().unwrap();
        let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
        for open in [0o775, 0o757, 0o777, 0o730] {
            let folder = dir.join(format!("open-{open:o}"));
            fs::create_dir(&folder).unwrap();
            fs::set_permissions(&folder, fs::Permissions::from_mode(open)).unwrap();
            let error = prepare_shared_dir(&folder).unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::PermissionDenied, "{open:o}");
            assert!(write_endpoint(&folder, DirKind::Shared, 1, 2, &token).is_err());
            assert!(!folder.join(ENDPOINT_FILE).exists());
            assert_eq!(mode(&folder), open, "never changed");
        }
        let fine = dir.join("fine");
        fs::create_dir(&fine).unwrap();
        fs::set_permissions(&fine, fs::Permissions::from_mode(0o755)).unwrap();
        prepare_shared_dir(&fine).unwrap();
        write_endpoint(&fine, DirKind::Shared, 1, 2, &token).unwrap();
        assert_eq!(mode(&fine), 0o755, "read, never set");
        assert_eq!(mode(&fine.join(ENDPOINT_FILE)), 0o600);
        // A folder made by the check itself is 0700 and passes.
        let made = dir.join("made").join("drive");
        prepare_shared_dir(&made).unwrap();
        assert_eq!(mode(&made), 0o700);
    }

    /// Security review N-3: a link in the place of the folder is refused and receives nothing:
    /// its target keeps its rights (Windows) or its mode (Unix).
    #[test]
    fn a_link_in_place_of_the_folder_is_refused_and_its_target_is_left_alone() {
        let dir = ScratchDir::new("private-dir-link");
        let target = dir.join("target");
        fs::create_dir(&target).unwrap();
        let link = dir.join("link");
        #[cfg(windows)]
        {
            let status = std::process::Command::new("cmd")
                .args(["/c", "mklink", "/J"])
                .arg(&link)
                .arg(&target)
                .stdout(std::process::Stdio::null())
                .status()
                .unwrap();
            assert!(status.success(), "mklink /J");
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            fs::set_permissions(&target, fs::Permissions::from_mode(0o755)).unwrap();
            std::os::unix::fs::symlink(&target, &link).unwrap();
        }
        #[cfg(windows)]
        let before = platform::dacl_sddl(&target).unwrap();
        for kind in [DirKind::Exclusive, DirKind::Shared] {
            assert!(prepare_dir(&link, kind).is_err(), "{kind:?}");
        }
        #[cfg(windows)]
        assert_eq!(platform::dacl_sddl(&target).unwrap(), before);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = fs::metadata(&target).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o755);
        }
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
