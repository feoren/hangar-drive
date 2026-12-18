//! The Hangar family: the sister apps Hangar, Hangar Note and Hangar Backup, which the settings
//! introduce, and the `install.json` by which they find Hangar Drive.
//!
//! - Every app of the family writes `install.json` into `dirs::data_local_dir()/<identifier>/` on
//!   every start: `{"version":1,"exe":"<absolute path>","appVersion":"X.Y.Z-B","contracts":{"drive-local":[1]}}`.
//!   `contracts` names every local contract a build serves with its versions
//!   (`{"drive-local":[1]}`, ADR 0003), listed whether or not the local server runs, so Hangar Note
//!   can tell "not installed" from "not running". A development build writes into the folder
//!   `drive-local` inside its own data folder instead (`hangar_drive_local::files::contract_dir`),
//!   so it never replaces the installed app's entry; Hangar Note finds it only where it is told
//!   to look (see `notes.rs`).
//! - A sister counts as installed only when its `install.json` is a regular file (no link) of at
//!   most [`MAX_INSTALL_BYTES`], parses, says `"version": 1` and names in `exe` an absolute path on
//!   a local drive to a regular file (looked at without following a link) whose name is exactly
//!   the app's program name (on Windows without regard to case). Anything else means "not
//!   installed": no registry, no search in the program folders, no guessing. These are the rules
//!   Hangar Note applies to Drive's file (its `family.rs`), with the same limit.
//! - `install.json` is information, never a permission: any program of the same user can write
//!   it. So only the program it names is started, without arguments, without a shell, detached,
//!   with the environment of a start from the file manager, and only when its name is the app's
//!   own, it lies outside every synced folder, and neither it nor a folder above it can be
//!   changed by other users (family_os.rs). The window names an app, never a path.
//! - Drive writes its own file only for the installed program: never from a synced folder (a
//!   release build of a working copy), and on Windows only from the folder the installer
//!   registered.
//! - The product pages are a fixed list ([`PRODUCT_PAGES`]); the window never hands over an
//!   address.

use hangar_drive_local::files::DirKind;
use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::fs::{self, File};
use std::io::{self, Read as _};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde::{Deserialize, Serialize};

pub use crate::family_os::CheckedProgram;

/// Hangar Drive's identifier in tauri.conf.json; its `install.json` lies in the folder of this
/// name below the local data folder, where Tauri also puts `app_local_data_dir`.
#[cfg(test)]
pub const OWN_IDENTIFIER: &str = "com.feoren.hangar-drive";
pub const INSTALL_FILE: &str = "install.json";
/// The only version of `install.json` written and understood.
pub const INSTALL_VERSION: u64 = 1;
/// An `install.json` is about 200 bytes; a larger one is not read at all. The same limit as in
/// Hangar and Hangar Note.
pub const MAX_INSTALL_BYTES: u64 = 16 * 1024;

/// Hangar's product page (Hangar's README, "Website").
pub const HANGAR_PAGE: &str = "https://hangar.feoren.com/";
/// Hangar Note's product page on the same site.
pub const HANGAR_NOTE_PAGE: &str = "https://hangar.feoren.com/products/note";
/// Hangar Backup's product page on the same site.
pub const HANGAR_BACKUP_PAGE: &str = "https://hangar.feoren.com/products/backup";
/// Every address "Learn more" may open, and nothing else.
pub const PRODUCT_PAGES: [&str; 3] = [HANGAR_PAGE, HANGAR_NOTE_PAGE, HANGAR_BACKUP_PAGE];

/// A sister app, as the window names it: `"hangar"`, `"hangar-note"` or `"hangar-backup"`,
/// nothing else (the words Hangar Note uses for its sisters, and the backup's repository name).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Sibling {
    Hangar,
    HangarNote,
    /// Its desktop part is the tray program next to the backup agent. Until that program writes
    /// an `install.json`, it reads as not installed and the settings offer its product page.
    HangarBackup,
}

impl Sibling {
    /// In the order the settings list them.
    pub const ALL: [Sibling; 3] = [Sibling::Hangar, Sibling::HangarNote, Sibling::HangarBackup];

    /// Its identifier in its own tauri.conf.json.
    pub fn identifier(self) -> &'static str {
        match self {
            Self::Hangar => "com.feoren.hangar",
            Self::HangarNote => "com.feoren.hangar-note",
            Self::HangarBackup => "com.feoren.hangar-backup",
        }
    }

    /// Its local data folder below `data_local` (`dirs::data_local_dir()`).
    pub fn data_dir(self, data_local: Option<&Path>) -> Option<PathBuf> {
        data_local.map(|base| base.join(self.identifier()))
    }

    /// The file name its program must have.
    pub fn program_name(self, windows: bool) -> &'static str {
        match (self, windows) {
            (Self::Hangar, true) => "hangar.exe",
            (Self::Hangar, false) => "hangar",
            (Self::HangarNote, true) => "hangar-note.exe",
            (Self::HangarNote, false) => "hangar-note",
            (Self::HangarBackup, true) => "hangar-backup-tray.exe",
            (Self::HangarBackup, false) => "hangar-backup-tray",
        }
    }

    pub fn product_page(self) -> &'static str {
        match self {
            Self::Hangar => HANGAR_PAGE,
            Self::HangarNote => HANGAR_NOTE_PAGE,
            Self::HangarBackup => HANGAR_BACKUP_PAGE,
        }
    }
}

/// What the window learns about a sister: whether it is installed, never where.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SiblingView {
    pub app: Sibling,
    pub installed: bool,
}

#[derive(Debug, thiserror::Error)]
pub enum FamilyError {
    #[error("the app is not installed")]
    NotInstalled,
    #[error("the app did not start: {0}")]
    Start(io::Error),
    #[error("the product page did not open: {0}")]
    Page(io::Error),
}

// ---------------------------------------------------------------------------------------------
// Drive's own install.json

/// The file as it is written, in this field order.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct OwnInstall<'a> {
    version: u64,
    exe: &'a Path,
    app_version: String,
    /// Contract name to the versions served; empty until Drive serves "drive-local 1".
    contracts: BTreeMap<&'static str, Vec<u64>>,
}

/// The version as the settings show it: `X.Y.Z` of the crate version, with `-B` when it carries
/// a build number (`X.Y.Z+B`, ADR 0002).
pub fn shown_version(version: &str) -> String {
    match version.split_once('+') {
        Some((base, build)) if !build.is_empty() => format!("{base}-{build}"),
        Some((base, _)) => base.to_owned(),
        None => version.to_owned(),
    }
}

/// The bytes of Drive's `install.json` for the program `exe` at `version` (the crate version).
pub fn render_own_install(exe: &Path, version: &str) -> Result<Vec<u8>, serde_json::Error> {
    serde_json::to_vec_pretty(&OwnInstall {
        version: INSTALL_VERSION,
        exe,
        app_version: shown_version(version),
        contracts: BTreeMap::from([(
            hangar_drive_local::files::CONTRACT,
            hangar_drive_local::files::SERVED_VERSIONS.to_vec(),
        )]),
    })
}

/// Replaces `install.json` in `dir` atomically; only this user may read it (on Unix the folder is
/// 0700 and the file 0600, on Windows the folder in `%LOCALAPPDATA%` inherits the profile's ACL,
/// as every local file of the app does).
pub fn write_own_install(dir: &Path, kind: DirKind, exe: &Path, version: &str) -> io::Result<()> {
    let bytes = render_own_install(exe, version).map_err(io::Error::other)?;
    // The folder first, checked as a plain folder of the user. The app's own folder in the local
    // data also holds the web view's cache, so it keeps its rights (`DirKind::Shared`); a folder
    // of our files alone is made private as `endpoint.json`'s is.
    hangar_drive_local::files::prepare_dir(dir, kind)?;
    crate::public_folders::replace_private(dir, INSTALL_FILE, &bytes)
}

/// Whether `path` lies in one of the synced folders `roots`, both compared in canonical form as
/// the root checks do (`hangar_drive_sync::roots::key`). A path that cannot be resolved is
/// compared as it is written.
pub fn in_sync_root(path: &Path, roots: &[PathBuf]) -> bool {
    use hangar_drive_sync::roots::{key, within};
    let target = key(&fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf()));
    roots.iter().any(|root| {
        let root = fs::canonicalize(root).unwrap_or_else(|_| root.clone());
        within(&target, &key(&root))
    })
}

/// Why Drive's program `exe` may not be named in `install.json`, if it may not: it lies in a
/// synced folder (a release build of a working copy would send the sisters into the repository),
/// or, on Windows, outside the folder the installer registered (`installed`, `None` without an
/// installation).
pub fn publish_refusal(
    exe: &Path,
    roots: &[PathBuf],
    installed: Option<&Path>,
    windows: bool,
) -> Option<&'static str> {
    use hangar_drive_sync::roots::key;
    if in_sync_root(exe, roots) {
        return Some("the program lies in a synced folder");
    }
    if windows {
        let canonical = |p: &Path| key(&fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf()));
        let same = match (exe.parent(), installed) {
            (Some(parent), Some(installed)) => {
                canonical(parent).eq_ignore_ascii_case(&canonical(installed))
            }
            _ => false,
        };
        if !same {
            return Some("the program is not the installed one");
        }
    }
    None
}

/// The program the sisters should start: on Linux the AppImage when Drive runs from one (the
/// running binary is then a mount that is gone after the end), else the running program.
fn own_program() -> io::Result<PathBuf> {
    if cfg!(target_os = "linux") {
        if let Some(image) = std::env::var_os("APPIMAGE").map(PathBuf::from) {
            if image.is_absolute() {
                return Ok(image);
            }
        }
    }
    std::env::current_exe()
}

/// The folder the installer put Drive in, where there is one to ask.
fn installed_dir() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        crate::family_os::registered_install_dir()
    }
    #[cfg(not(windows))]
    {
        None
    }
}

/// Writes Drive's `install.json` at a start of a release build, once the synced folders `roots`
/// are known; a refusal or failure is only logged, it never holds up the start. A development
/// build writes nothing: it keeps its data in `dev/`, and its entry would point the sisters at a
/// build from source instead of the installed app.
pub fn publish_own_install(roots: &[PathBuf]) {
    let development = cfg!(debug_assertions);
    let (dir, dir_kind) = hangar_drive_local::files::contract_dir(
        development,
        crate::settings::config_dir().as_deref(),
    )
    .unzip();
    let place = Publish {
        development,
        dir,
        dir_kind: dir_kind.unwrap_or(DirKind::Shared),
        installed: installed_dir(),
        windows: cfg!(windows),
    };
    if let Err(reason) = place.publish(own_program, roots, env!("CARGO_PKG_VERSION")) {
        eprintln!("hangar-drive: install.json not written: {reason}");
    }
}

/// Where and for which build [`publish_own_install`] writes, apart so a test can run it.
#[derive(Debug)]
pub struct Publish {
    /// A development build, which writes into its own folder and asks nothing of its program.
    pub development: bool,
    /// The folder of the contract's files ([`hangar_drive_local::files::contract_dir`]).
    pub dir: Option<PathBuf>,
    /// What else that folder holds.
    pub dir_kind: DirKind,
    /// The folder the installer registered.
    pub installed: Option<PathBuf>,
    pub windows: bool,
}

impl Publish {
    /// Writes `install.json` for the program `exe` names, or says why not. The program is only
    /// asked for in a build that may write.
    pub fn publish(
        &self,
        exe: impl FnOnce() -> io::Result<PathBuf>,
        roots: &[PathBuf],
        version: &str,
    ) -> Result<(), String> {
        let dir = self.dir.as_deref().ok_or("no local data folder")?;
        let exe = exe().map_err(|error| error.to_string())?;
        // A development build's program lies in the working copy by nature, and its file lies in
        // a folder of its own that nothing of the installed app reads: the checks that guard the
        // installed app's entry have nothing to protect there.
        if !self.development {
            if let Some(reason) =
                publish_refusal(&exe, roots, self.installed.as_deref(), self.windows)
            {
                return Err(reason.into());
            }
        }
        write_own_install(dir, self.dir_kind, &exe, version).map_err(|error| error.to_string())
    }
}

// ---------------------------------------------------------------------------------------------
// Finding a sister

#[derive(Deserialize)]
struct InstallIn {
    version: u64,
    exe: PathBuf,
}

/// The operating systems whose rules for a program's name differ.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProgramOs {
    Windows,
    Linux,
    Other,
}

impl ProgramOs {
    /// The system this build runs on.
    pub const CURRENT: Self = if cfg!(windows) {
        Self::Windows
    } else if cfg!(target_os = "linux") {
        Self::Linux
    } else {
        Self::Other
    };
}

/// The ending of an AppImage's file name, in the case AppImage tools write it.
pub const APPIMAGE_SUFFIX: &str = ".AppImage";

/// Whether `name` is an AppImage's file name: something before [`APPIMAGE_SUFFIX`].
pub fn is_appimage_name(name: &OsStr) -> bool {
    name.to_str()
        .and_then(|name| name.strip_suffix(APPIMAGE_SUFFIX))
        .is_some_and(|stem| !stem.is_empty())
}

/// Whether `name` may be the file name of `app`'s program on `os`: the app's own name, or on
/// Linux for Hangar also an AppImage, since Hangar names `$APPIMAGE` in its `install.json` (as
/// Hangar Note accepts it). The program must be executable either way (family_os.rs).
pub fn names_program(name: &OsStr, app: Sibling, os: ProgramOs) -> bool {
    is_program_name(name, app, os == ProgramOs::Windows)
        || (app == Sibling::Hangar && os == ProgramOs::Linux && is_appimage_name(name))
}

/// Whether `name` is the file name of `app`'s program; Windows compares without case.
pub fn is_program_name(name: &OsStr, app: Sibling, windows: bool) -> bool {
    let expected = app.program_name(windows);
    match name.to_str() {
        Some(name) if windows => name.eq_ignore_ascii_case(expected),
        Some(name) => name == expected,
        None => false,
    }
}

/// Whether `path` starts with a drive letter (`C:\`, `\\?\C:\`): never a share, the device
/// namespace or another prefix, so no later look at it opens a network connection. An allowlist,
/// so a prefix kind added later is refused as well. Unix paths have no prefix and pass.
fn on_local_disk(path: &Path) -> bool {
    #[cfg(windows)]
    {
        use std::path::{Component, Prefix};
        matches!(
            path.components().next(),
            Some(Component::Prefix(prefix))
                if matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_))
        )
    }
    #[cfg(not(windows))]
    {
        let _ = path;
        true
    }
}

/// A path on a drive letter mapped to a share (`net use Z: \\server\share`), which its spelling
/// does not show. Windows only.
fn on_network_drive(path: &Path) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt as _;
        use std::path::{Component, Prefix};
        let Some(Component::Prefix(prefix)) = path.components().next() else {
            return false;
        };
        let letter = match prefix.kind() {
            Prefix::Disk(letter) | Prefix::VerbatimDisk(letter) => letter,
            _ => return false,
        };
        let root: Vec<u16> = OsStr::new(&format!("{}:\\", char::from(letter)))
            .encode_wide()
            .chain(Some(0))
            .collect();
        // SAFETY: `root` is a NUL-terminated UTF-16 string that lives across the call;
        // GetDriveTypeW only reads it and returns a number.
        let kind = unsafe { windows_sys::Win32::Storage::FileSystem::GetDriveTypeW(root.as_ptr()) };
        kind == windows_sys::Win32::System::WindowsProgramming::DRIVE_REMOTE
    }
    #[cfg(not(windows))]
    {
        let _ = path;
        false
    }
}

/// The program an `install.json` names for `app`, judged by its text alone: version 1 and an
/// absolute path on a local drive that ends in a name [`names_program`] accepts on `os`. Unknown
/// fields of a newer sister are ignored. `None` for anything else.
pub fn parse_install(bytes: &[u8], app: Sibling, os: ProgramOs) -> Option<PathBuf> {
    let parsed: InstallIn = serde_json::from_slice(bytes).ok()?;
    let named = parsed
        .exe
        .file_name()
        .is_some_and(|name| names_program(name, app, os));
    (parsed.version == INSTALL_VERSION
        && parsed.exe.is_absolute()
        && on_local_disk(&parsed.exe)
        && named)
        .then_some(parsed.exe)
}

/// A link or, on Windows, any reparse point (a junction, a symbolic link, a cloud placeholder):
/// nothing of it is followed.
fn is_link(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt as _;
        use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
        meta.file_type().is_symlink() || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
    }
    #[cfg(not(windows))]
    {
        meta.file_type().is_symlink()
    }
}

/// Opens `path` for reading only when it is a regular file and no link. Windows: opened with
/// `FILE_FLAG_OPEN_REPARSE_POINT`, so a link is opened itself and then refused. Unix: `O_NOFOLLOW`
/// and `O_NONBLOCK` (a FIFO in its place cannot block), the type checked on the handle.
fn open_regular(path: &Path) -> io::Result<File> {
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt as _;
        options.custom_flags(windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = options.open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() || is_link(&meta) {
        return Err(io::Error::other("not a regular file"));
    }
    Ok(file)
}

/// A regular file of at most `max` bytes; `None` when it is missing, larger, a link or unreadable.
fn read_capped(path: &Path, max: u64) -> Option<Vec<u8>> {
    let file = open_regular(path).ok()?;
    let mut bytes = Vec::new();
    // One byte more than allowed tells a file that is too large from one that just fits.
    file.take(max + 1).read_to_end(&mut bytes).ok()?;
    (bytes.len() as u64 <= max).then_some(bytes)
}

/// How a program is checked and held before it is started: [`crate::family_os::checked_program`]
/// in the app; the logic tests pass a check without the permissions, which the folders of a
/// working copy (on a data drive any user may write to) would fail.
pub type ProgramCheck = fn(&Path) -> Option<CheckedProgram>;

/// The program of `app` from its folder `dir`, when the app counts as installed: an
/// `install.json` within the limit that [`parse_install`] accepts, naming a program that lies on
/// no network drive and in none of the synced folders `roots`, and that `check` accepts. It is
/// returned held, so it stays the checked file until it is started.
pub fn installed_program(
    dir: &Path,
    app: Sibling,
    roots: &[PathBuf],
    check: ProgramCheck,
) -> Option<CheckedProgram> {
    let bytes = read_capped(&dir.join(INSTALL_FILE), MAX_INSTALL_BYTES)?;
    let exe = parse_install(&bytes, app, ProgramOs::CURRENT)?;
    if on_network_drive(&exe) || in_sync_root(&exe, roots) {
        return None;
    }
    check(&exe)
}

/// The installed program of `app` for this user, looked at anew.
pub fn find(
    app: Sibling,
    data_local: Option<&Path>,
    roots: &[PathBuf],
    check: ProgramCheck,
) -> Option<CheckedProgram> {
    app.data_dir(data_local)
        .and_then(|dir| installed_program(&dir, app, roots, check))
}

/// Every sister with whether it is installed.
pub fn views(
    data_local: Option<&Path>,
    roots: &[PathBuf],
    check: ProgramCheck,
) -> Vec<SiblingView> {
    Sibling::ALL
        .iter()
        .map(|&app| SiblingView {
            app,
            installed: find(app, data_local, roots, check).is_some(),
        })
        .collect()
}

// ---------------------------------------------------------------------------------------------
// Starting a sister, opening its page

/// The creation flags of a sister's start on Windows: no console, a process group of its own, and
/// with `breakaway` out of a job Drive runs in.
#[cfg(any(windows, test))]
pub fn creation_flags(breakaway: bool) -> u32 {
    // DETACHED_PROCESS, CREATE_NEW_PROCESS_GROUP and CREATE_BREAKAWAY_FROM_JOB (winbase.h); a
    // test on Windows compares them with windows-sys.
    let flags = 0x0000_0008 | 0x0000_0200;
    if breakaway {
        flags | 0x0100_0000
    } else {
        flags
    }
}

/// Runs `spawn` asking to leave Drive's job (`true`), and once more without (`false`) when that
/// was refused. Drive may run inside a job, for example when started from a terminal of Hangar,
/// whose session job may end every process in it when it closes; a sister started from there must
/// not end with it. A job that forbids breakaway makes `CreateProcess` fail with access denied,
/// and then the sister starts inside the job (as Hangar Note does).
pub fn with_breakaway<T>(mut spawn: impl FnMut(bool) -> io::Result<T>) -> io::Result<T> {
    match spawn(true) {
        Err(error) if error.kind() == io::ErrorKind::PermissionDenied => spawn(false),
        other => other,
    }
}

/// The process that starts `exe`: no arguments, no shell, no streams, in its own folder, with
/// exactly the environment `env` (Drive's own is cleared), detached from Drive (Windows:
/// [`creation_flags`] of `breakaway`; Unix: its own process group, `breakaway` has no meaning).
/// The program is named by its full path, which the standard library hands to `CreateProcessW`
/// as the application name, so a path with spaces is never split. A running sister takes the
/// start over through its single instance and shows its window.
pub fn launch_command(exe: &Path, env: &[(OsString, OsString)], breakaway: bool) -> Command {
    let mut command = Command::new(exe);
    // Its own folder, so no folder of the person stays held open by it.
    if let Some(folder) = exe.parent() {
        command.current_dir(folder);
    }
    command.env_clear();
    command.envs(env.iter().map(|(name, value)| (name, value)));
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        command.creation_flags(creation_flags(breakaway));
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt as _;
        let _ = breakaway;
        command.process_group(0);
    }
    command
}

/// Starts the checked `program` as [`launch_command`] builds it, with the environment of a start
/// from the file manager; the program stays held until the process exists. On Unix a thread
/// waits for it, so no zombie is left when it ends before Drive; on Windows the handle is simply
/// closed.
pub fn launch(program: CheckedProgram) -> io::Result<()> {
    let env = crate::family_os::start_environment();
    let child = with_breakaway(|breakaway| launch_command(&program.path, &env, breakaway).spawn())?;
    drop(program);
    #[cfg(unix)]
    {
        let mut child = child;
        std::thread::Builder::new()
            .name("hangar-drive-sibling-wait".into())
            .spawn(move || {
                let _ = child.wait();
            })?;
    }
    #[cfg(not(unix))]
    drop(child);
    Ok(())
}

/// Starts `app`, checking its installation again right before.
pub fn start(
    app: Sibling,
    data_local: Option<&Path>,
    roots: &[PathBuf],
    check: ProgramCheck,
) -> Result<(), FamilyError> {
    let program = find(app, data_local, roots, check).ok_or(FamilyError::NotInstalled)?;
    launch(program).map_err(FamilyError::Start)
}

/// Opens `app`'s product page in the default browser.
pub fn open_page(app: Sibling) -> Result<(), FamilyError> {
    crate::platform::open_web_page(app.product_page()).map_err(FamilyError::Page)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};

    fn dir(name: &str) -> PathBuf {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests")
            .join(".tmp")
            .join(name);
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn install_json(exe: &Path) -> String {
        json!({ "version": 1, "exe": exe }).to_string()
    }

    /// A program file named as `app`'s, with harmless content, executable on Unix.
    fn program(dir: &Path, app: Sibling) -> PathBuf {
        let exe = dir.join("bin").join(app.program_name(cfg!(windows)));
        fs::create_dir_all(exe.parent().unwrap()).unwrap();
        fs::write(&exe, b"marker-program-7d2").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            fs::set_permissions(&exe, fs::Permissions::from_mode(0o755)).unwrap();
        }
        exe
    }

    fn link(target: &Path, at: &Path) -> bool {
        #[cfg(windows)]
        {
            std::os::windows::fs::symlink_file(target, at).is_ok()
        }
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(target, at).is_ok()
        }
    }

    #[test]
    fn the_window_names_a_sister_by_a_fixed_word_only() {
        assert_eq!(
            serde_json::to_value(Sibling::ALL).unwrap(),
            json!(["hangar", "hangar-note", "hangar-backup"])
        );
        for bad in [
            r#""Hangar""#,
            r#""hangarNote""#,
            r#""hangar_note""#,
            r#""hangarBackup""#,
            r#""hangar-drive""#,
            r#""C:\\x\\hangar.exe""#,
            "1",
        ] {
            assert!(serde_json::from_str::<Sibling>(bad).is_err(), "{bad}");
        }
        let view = SiblingView {
            app: Sibling::HangarNote,
            installed: true,
        };
        assert_eq!(
            serde_json::to_value(view).unwrap(),
            json!({ "app": "hangar-note", "installed": true })
        );
    }

    #[test]
    fn the_folders_are_the_sisters_identifiers_under_local_data() {
        let base = PathBuf::from("base");
        assert_eq!(
            Sibling::Hangar.data_dir(Some(&base)),
            Some(base.join("com.feoren.hangar"))
        );
        assert_eq!(
            Sibling::HangarNote.data_dir(Some(&base)),
            Some(base.join("com.feoren.hangar-note"))
        );
        assert_eq!(
            Sibling::HangarBackup.data_dir(Some(&base)),
            Some(base.join("com.feoren.hangar-backup"))
        );
        assert_eq!(Sibling::Hangar.data_dir(None), None);
    }

    // The sisters read Drive's file from the folder of the identifier in tauri.conf.json, and
    // Hangar Note expects the program to be named `hangar-drive.exe`: Cargo names the binary
    // after the package (no `[[bin]]` and no `mainBinaryName` override).
    #[test]
    fn drives_own_folder_and_program_name_are_the_ones_the_sisters_expect() {
        let conf: Value = serde_json::from_str(include_str!("../tauri.conf.json")).unwrap();
        assert_eq!(conf["identifier"], OWN_IDENTIFIER);
        assert!(conf.get("mainBinaryName").is_none());
        assert_eq!(env!("CARGO_PKG_NAME"), "hangar-drive");
        assert!(!include_str!("../Cargo.toml").contains("[[bin]]"));
    }

    #[test]
    fn only_the_fixed_product_pages_open() {
        assert_eq!(Sibling::Hangar.product_page(), "https://hangar.feoren.com/");
        assert_eq!(
            Sibling::HangarNote.product_page(),
            "https://hangar.feoren.com/products/note"
        );
        assert_eq!(
            Sibling::HangarBackup.product_page(),
            "https://hangar.feoren.com/products/backup"
        );
        for app in Sibling::ALL {
            assert!(PRODUCT_PAGES.contains(&app.product_page()));
            assert!(app.product_page().starts_with("https://"));
        }
    }

    #[test]
    fn the_program_name_is_the_apps_own() {
        let name = |text: &str| OsStr::new(text).to_owned();
        assert!(is_program_name(&name("hangar.exe"), Sibling::Hangar, true));
        assert!(is_program_name(&name("Hangar.EXE"), Sibling::Hangar, true));
        assert!(is_program_name(
            &name("HANGAR-NOTE.exe"),
            Sibling::HangarNote,
            true
        ));
        assert!(is_program_name(
            &name("hangar-note"),
            Sibling::HangarNote,
            false
        ));
        for (text, app, windows) in [
            ("Hangar", Sibling::Hangar, false),
            ("hangar.exe", Sibling::Hangar, false),
            ("hangar", Sibling::Hangar, true),
            ("hangar-note.exe", Sibling::Hangar, true),
            ("hangar.exe", Sibling::HangarNote, true),
            ("hangar.exe.lnk", Sibling::Hangar, true),
            ("hangar.cmd", Sibling::Hangar, true),
            ("hangar-drive.exe", Sibling::HangarNote, true),
        ] {
            assert!(!is_program_name(&name(text), app, windows), "{text}");
        }
    }

    #[test]
    fn install_json_needs_version_one_and_an_absolute_program_of_the_app() {
        let windows = cfg!(windows);
        let exe = if windows {
            PathBuf::from(r"C:\Users\Jörg Müller\AppData\Local\Hangar Note\hangar-note.exe")
        } else {
            PathBuf::from("/opt/Hangar Note/hangar-note")
        };
        let app = Sibling::HangarNote;
        assert_eq!(
            parse(install_json(&exe).as_bytes(), app, windows),
            Some(exe.clone())
        );
        // Unknown fields of a newer sister are ignored.
        let extra = json!({
            "version": 1,
            "contract": 1,
            "exe": exe,
            "appVersion": "0.4.0",
            "notesRoot": "hangar",
            "later": { "a": true },
        })
        .to_string();
        assert_eq!(parse(extra.as_bytes(), app, windows), Some(exe.clone()));
        let relative = PathBuf::from("bin").join(app.program_name(windows));
        for bad in [
            json!({ "version": 2, "exe": exe }).to_string(),
            json!({ "version": "1", "exe": exe }).to_string(),
            json!({ "exe": exe }).to_string(),
            json!({ "version": 1 }).to_string(),
            json!({ "version": 1, "exe": 7 }).to_string(),
            json!({ "version": 1, "exe": relative }).to_string(),
            json!({ "version": 1, "exe": "" }).to_string(),
            "[]".to_owned(),
            "not json".to_owned(),
        ] {
            assert_eq!(parse(bad.as_bytes(), app, windows), None, "{bad}");
        }
        // Hangar Note's program is never Hangar's.
        assert_eq!(
            parse(install_json(&exe).as_bytes(), Sibling::Hangar, windows),
            None
        );
    }

    /// Only a drive letter: a share or the device namespace is refused before anything touches
    /// it, since even asking whether it is a file would open a network connection.
    #[cfg(windows)]
    #[test]
    fn on_windows_only_a_local_drive_counts() {
        for exe in [
            r"\\server\share\hangar.exe",
            r"\\?\UNC\server\share\hangar.exe",
            r"\\.\pipe\hangar.exe",
            r"\\?\GLOBALROOT\Device\x\hangar.exe",
        ] {
            assert_eq!(
                parse(
                    install_json(Path::new(exe)).as_bytes(),
                    Sibling::Hangar,
                    true
                ),
                None,
                "{exe}"
            );
        }
        for exe in [
            r"C:\Program Files\Hangar\hangar.exe",
            r"\\?\D:\x\hangar.exe",
        ] {
            assert!(
                parse(
                    install_json(Path::new(exe)).as_bytes(),
                    Sibling::Hangar,
                    true
                )
                .is_some(),
                "{exe}"
            );
        }
        assert!(!on_network_drive(Path::new(
            &std::env::var("SystemRoot").unwrap()
        )));
    }

    /// The check of the logic tests: a regular file that is no link, held open, as
    /// `family_os::checked_program` does without its look at the permissions, which the folders
    /// of a working copy on a data drive fail (family_os.rs tests those).
    fn regular(exe: &Path) -> Option<CheckedProgram> {
        let meta = fs::symlink_metadata(exe).ok()?;
        (meta.file_type().is_file() && !is_link(&meta))
            .then(|| File::open(exe).ok())
            .flatten()
            .map(|held| CheckedProgram::unchecked(exe.to_path_buf(), held))
    }

    /// `parse_install` with the rules of Windows or of the system the tests run on.
    fn parse(bytes: &[u8], app: Sibling, windows: bool) -> Option<PathBuf> {
        let os = if windows {
            ProgramOs::Windows
        } else {
            ProgramOs::CURRENT
        };
        parse_install(bytes, app, os)
    }

    fn installed(dir: &Path, app: Sibling, roots: &[PathBuf]) -> Option<PathBuf> {
        installed_program(dir, app, roots, regular).map(|program| program.path)
    }

    #[test]
    fn a_sister_is_installed_only_with_its_program_on_disk() {
        let dir = dir("family-installed");
        let app = Sibling::Hangar;
        assert_eq!(installed(&dir, app, &[]), None);
        assert_eq!(installed(&dir.join("missing"), app, &[]), None);

        let exe = program(&dir, app);
        fs::write(dir.join(INSTALL_FILE), install_json(&exe)).unwrap();
        assert_eq!(installed(&dir, app, &[]), Some(exe.clone()));
        // Another sister's file does not make this one installed.
        assert_eq!(installed(&dir, Sibling::HangarNote, &[]), None);

        // Uninstalled: the file names a program that is gone.
        fs::remove_file(&exe).unwrap();
        assert_eq!(installed(&dir, app, &[]), None);

        // A folder with the program's name is no program.
        fs::create_dir_all(&exe).unwrap();
        assert_eq!(installed(&dir, app, &[]), None);
        fs::remove_dir(&exe).unwrap();

        fs::write(dir.join(INSTALL_FILE), "{broken").unwrap();
        assert_eq!(installed(&dir, app, &[]), None);
        let _ = fs::remove_dir_all(&dir);
    }

    // Security review MEDIUM: a program in a synced folder (a build in a working copy that syncs)
    // is never started, also when the root is named in another spelling.
    #[test]
    fn a_program_in_a_synced_folder_is_not_installed() {
        let dir = dir("family-in-root");
        let app = Sibling::Hangar;
        let root = dir.join("Synced Repo");
        let inside = program(&root.join("target").join("release"), app);
        let outside = program(&dir.join("Programs"), app);
        let roots = vec![root.clone()];
        fs::write(dir.join(INSTALL_FILE), install_json(&inside)).unwrap();
        assert_eq!(installed(&dir, app, &roots), None);
        assert_eq!(installed(&dir, app, &[]), Some(inside.clone()));
        // The root as the person added it, with `..` and another case on Windows.
        let spelled = if cfg!(windows) {
            PathBuf::from(root.to_string_lossy().to_uppercase())
        } else {
            dir.join("Programs").join("..").join("Synced Repo")
        };
        assert_eq!(installed(&dir, app, &[spelled]), None);
        fs::write(dir.join(INSTALL_FILE), install_json(&outside)).unwrap();
        assert_eq!(installed(&dir, app, &roots), Some(outside));
        let _ = fs::remove_dir_all(&dir);
    }

    // Security review MEDIUM: a release build started from a synced working copy, or on Windows
    // any program outside the registered installation, does not write install.json.
    #[test]
    fn drive_writes_its_entry_only_for_the_installed_program_outside_synced_folders() {
        let dir = dir("family-publish");
        let root = dir.join("repo");
        let built = root.join("target").join("release").join("hangar-drive.exe");
        let installed_dir = dir.join("Hangar Drive");
        let installed_exe = installed_dir.join("hangar-drive.exe");
        for file in [&built, &installed_exe] {
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(file, b"marker-program-7d2").unwrap();
        }
        let roots = vec![root.clone()];
        for windows in [false, true] {
            assert_eq!(
                publish_refusal(&built, &roots, Some(&installed_dir), windows),
                Some("the program lies in a synced folder"),
            );
        }
        assert_eq!(publish_refusal(&built, &[], None, false), None);
        assert_eq!(
            publish_refusal(&built, &[], Some(&installed_dir), true),
            Some("the program is not the installed one")
        );
        assert_eq!(
            publish_refusal(&installed_exe, &[], None, true),
            Some("the program is not the installed one")
        );
        assert_eq!(
            publish_refusal(&installed_exe, &roots, Some(&installed_dir), true),
            None
        );
        // The registered folder in another case and with a trailing separator is the same one.
        let spelled = PathBuf::from(format!(
            "{}{}",
            installed_dir.to_string_lossy().to_uppercase(),
            std::path::MAIN_SEPARATOR
        ));
        if cfg!(windows) {
            assert_eq!(
                publish_refusal(&installed_exe, &[], Some(&spelled), true),
                None
            );
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_linked_program_or_install_json_counts_as_not_installed() {
        let dir = dir("family-links");
        let app = Sibling::HangarNote;
        let real = program(&dir, app);
        let linked_dir = dir.join("linked");
        fs::create_dir_all(&linked_dir).unwrap();
        let linked = linked_dir.join(app.program_name(cfg!(windows)));
        // Creating a link needs a right Windows grants only in developer mode; without it there
        // is nothing to look at.
        if link(&real, &linked) {
            fs::write(dir.join(INSTALL_FILE), install_json(&linked)).unwrap();
            assert_eq!(installed(&dir, app, &[]), None, "a linked program");
            assert!(crate::family_os::checked_program(&linked).is_none());
            fs::write(dir.join(INSTALL_FILE), install_json(&real)).unwrap();
            assert_eq!(installed(&dir, app, &[]), Some(real.clone()));

            let other = dir.join("other");
            fs::create_dir_all(&other).unwrap();
            let target = dir.join("install-target.json");
            fs::write(&target, install_json(&real)).unwrap();
            if link(&target, &other.join(INSTALL_FILE)) {
                assert_eq!(installed(&other, app, &[]), None, "a linked install.json");
            }
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_oversized_install_json_is_not_read() {
        let dir = dir("family-limit");
        let app = Sibling::Hangar;
        let exe = program(&dir, app);
        let text = install_json(&exe);
        let limit = usize::try_from(MAX_INSTALL_BYTES).unwrap();
        let exact = format!("{text}{}", " ".repeat(limit - text.len()));
        fs::write(dir.join(INSTALL_FILE), &exact).unwrap();
        assert_eq!(installed(&dir, app, &[]), Some(exe));
        fs::write(dir.join(INSTALL_FILE), format!("{exact} ")).unwrap();
        assert_eq!(installed(&dir, app, &[]), None);
        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn on_unix_a_fifo_is_not_read() {
        let dir = dir("family-unix");
        let fifo = dir.join(INSTALL_FILE);
        let path = std::ffi::CString::new(fifo.to_str().unwrap()).unwrap();
        // SAFETY: `path` is a valid NUL-terminated string that lives for the call.
        assert_eq!(unsafe { libc::mkfifo(path.as_ptr(), 0o600) }, 0);
        assert_eq!(installed(&dir, Sibling::Hangar, &[]), None);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_views_tell_installed_only() {
        let local = dir("family-views");
        let app_dir = Sibling::HangarNote.data_dir(Some(&local)).unwrap();
        fs::create_dir_all(&app_dir).unwrap();
        let exe = program(&app_dir, Sibling::HangarNote);
        fs::write(app_dir.join(INSTALL_FILE), install_json(&exe)).unwrap();
        assert_eq!(
            views(Some(&local), &[], regular),
            [
                SiblingView {
                    app: Sibling::Hangar,
                    installed: false
                },
                SiblingView {
                    app: Sibling::HangarNote,
                    installed: true
                },
                SiblingView {
                    app: Sibling::HangarBackup,
                    installed: false
                },
            ]
        );
        assert!(views(Some(&local), std::slice::from_ref(&local), regular)
            .iter()
            .all(|view| !view.installed));
        assert!(views(None, &[], regular).iter().all(|view| !view.installed));
        assert!(matches!(
            start(Sibling::Hangar, Some(&local), &[], regular),
            Err(FamilyError::NotInstalled)
        ));
        let _ = fs::remove_dir_all(&local);
    }

    #[test]
    fn the_start_has_no_arguments_only_the_given_environment_and_runs_in_the_programs_folder() {
        let exe = if cfg!(windows) {
            PathBuf::from(r"C:\Program Files\Hangar\hangar.exe")
        } else {
            PathBuf::from("/opt/hangar/hangar")
        };
        let env = vec![(OsString::from("PATH"), OsString::from("x"))];
        let command = launch_command(&exe, &env, true);
        assert_eq!(command.get_program(), exe.as_os_str());
        assert_eq!(command.get_args().count(), 0);
        assert_eq!(command.get_current_dir(), exe.parent());
        let set: Vec<_> = command
            .get_envs()
            .map(|(name, value)| (name.to_owned(), value.map(ToOwned::to_owned)))
            .collect();
        assert_eq!(set, [(OsString::from("PATH"), Some(OsString::from("x")))]);
    }

    /// A program of the system copied below tests/.tmp, for the real starts.
    fn system_program() -> Option<PathBuf> {
        let source = if cfg!(windows) {
            std::env::var_os("SystemRoot")
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from(r"C:\Windows"))
                .join("System32")
                .join("hostname.exe")
        } else {
            PathBuf::from("/bin/true")
        };
        source.is_file().then_some(source)
    }

    /// Runs `attempt` again, briefly and a bounded number of times, while Linux refuses the start
    /// of a program with "Text file busy" (ETXTBSY); every other result is returned at once.
    ///
    /// Why a test needs this: a test copies a program and starts it. At the same moment another
    /// test thread forks (every `Command::spawn` does). The forked child holds a copy of the
    /// still open write descriptor of the copy until its own `exec` runs, and CLOEXEC only closes
    /// it there. An `exec` of the copy in that window fails with ETXTBSY, though nothing is wrong
    /// with the program. The copy cannot be made ready "before" the other threads fork, as they
    /// run in parallel; only the short wait for the child's `exec` helps. Nothing else is
    /// retried, so a real failure (a missing or refused program) still fails the test at once.
    fn retry_while_busy<T>(mut attempt: impl FnMut() -> io::Result<T>) -> io::Result<T> {
        const TRIES: u32 = 50;
        for _ in 1..TRIES {
            match attempt() {
                Err(error) if error.kind() == io::ErrorKind::ExecutableFileBusy => {
                    std::thread::sleep(std::time::Duration::from_millis(20));
                }
                other => return other,
            }
        }
        attempt()
    }

    /// A real start of a small program of the system, copied under the app's program name.
    #[test]
    fn an_installed_sister_starts() {
        let Some(source) = system_program() else {
            return;
        };
        let local = dir("family-start");
        let app = Sibling::Hangar;
        let app_dir = app.data_dir(Some(&local)).unwrap();
        let exe = app_dir.join("bin").join(app.program_name(cfg!(windows)));
        fs::create_dir_all(exe.parent().unwrap()).unwrap();
        fs::copy(&source, &exe).unwrap();
        fs::write(app_dir.join(INSTALL_FILE), install_json(&exe)).unwrap();
        retry_while_busy(|| match start(app, Some(&local), &[], regular) {
            Err(FamilyError::Start(error)) => Err(error),
            other => {
                other.unwrap();
                Ok(())
            }
        })
        .unwrap();
        // The program ends by itself; give it a moment before its folder goes.
        std::thread::sleep(std::time::Duration::from_millis(500));
        let _ = fs::remove_dir_all(&local);
    }

    /// The check holds the program shared for reading only until the start; Windows must still
    /// map it as an image then, or every "Open" would fail. A system program passes the check.
    #[cfg(windows)]
    #[test]
    fn a_program_held_by_the_check_still_starts() {
        let exe = std::env::var_os("SystemRoot")
            .map_or_else(|| PathBuf::from(r"C:\Windows"), PathBuf::from)
            .join("System32")
            .join("hostname.exe");
        let program = crate::family_os::checked_program(&exe).expect("a system program passes");
        launch(program).unwrap();
    }

    /// CWE-428: in `...\a b\hangar.exe` an unquoted command line would run `...\a.exe`. Here
    /// `a.exe` (and `a`) hold text, not a program: had the start picked them, it would fail.
    #[test]
    fn a_start_path_with_spaces_runs_the_named_program_only() {
        let Some(source) = system_program() else {
            return;
        };
        let base = dir("family-spaces");
        for decoy in ["a.exe", "a"] {
            fs::write(base.join(decoy), b"marker-not-a-program-7d2").unwrap();
        }
        let exe = base
            .join("a b")
            .join(Sibling::Hangar.program_name(cfg!(windows)));
        fs::create_dir_all(exe.parent().unwrap()).unwrap();
        fs::copy(&source, &exe).unwrap();
        let env = crate::family_os::start_environment();
        let mut child = retry_while_busy(|| launch_command(&exe, &env, false).spawn()).unwrap();
        assert!(child.wait().unwrap().success());
        let _ = fs::remove_dir_all(&base);
    }

    /// The child gets no marker of the environment it is started from (security review LOW): a
    /// base with markers, filtered as every start is, reaches a real program without them.
    #[test]
    fn the_markers_never_reach_a_started_program() {
        let (program, args): (PathBuf, &[&str]) = if cfg!(windows) {
            let root = std::env::var_os("SystemRoot")
                .map_or_else(|| PathBuf::from(r"C:\Windows"), PathBuf::from);
            (root.join("System32").join("cmd.exe"), &["/d", "/c", "set"])
        } else {
            (PathBuf::from("/usr/bin/env"), &[])
        };
        if !program.is_file() {
            return;
        }
        let base = std::env::vars_os().chain(
            [
                ("HANGAR_TEST_MARKER_7d2", "1"),
                ("WEBVIEW2_WAIT_FOR_SCRIPT_DEBUGGER", "true"),
                ("HANGAR_DRIVE_KEPT_7d2", "no"),
                ("FAMILY_KEPT_7D2", "yes"),
            ]
            .map(|(name, value)| (OsString::from(name), OsString::from(value))),
        );
        let env = crate::family_os::without_markers(base, cfg!(windows));
        let output = launch_command(&program, &env, false)
            .args(args)
            .stdout(Stdio::piped())
            .output()
            .unwrap();
        let seen = String::from_utf8_lossy(&output.stdout).to_uppercase();
        assert!(seen.contains("FAMILY_KEPT_7D2=YES"), "{seen}");
        for marker in [
            "HANGAR_TEST_MARKER_7D2",
            "WEBVIEW2_WAIT_FOR_SCRIPT_DEBUGGER",
            "HANGAR_DRIVE_KEPT_7D2",
        ] {
            assert!(!seen.contains(marker), "{marker}");
        }
    }

    // Like Hangar Note: first out of a job, and once more inside it only when that is refused.
    #[test]
    fn a_start_leaves_drives_job_and_stays_in_it_only_when_refused() {
        let mut asked = Vec::new();
        let started = with_breakaway(|breakaway| {
            asked.push(breakaway);
            if breakaway {
                Err(io::Error::from(io::ErrorKind::PermissionDenied))
            } else {
                Ok("started")
            }
        });
        assert_eq!(started.unwrap(), "started");
        assert_eq!(asked, [true, false]);
        let mut asked = Vec::new();
        let failed: io::Result<()> = with_breakaway(|breakaway| {
            asked.push(breakaway);
            Err(io::Error::from(io::ErrorKind::NotFound))
        });
        assert_eq!(failed.unwrap_err().kind(), io::ErrorKind::NotFound);
        assert_eq!(asked, [true], "another error is not tried again");
        let mut asked = Vec::new();
        with_breakaway(|breakaway| {
            asked.push(breakaway);
            Ok(())
        })
        .unwrap();
        assert_eq!(asked, [true]);
    }

    #[test]
    fn the_breakaway_flag_is_set_only_when_asked() {
        assert_eq!(creation_flags(false) & 0x0100_0000, 0);
        assert_eq!(creation_flags(true) & 0x0100_0000, 0x0100_0000);
        #[cfg(windows)]
        {
            use windows_sys::Win32::System::Threading::{
                CREATE_BREAKAWAY_FROM_JOB, CREATE_NEW_PROCESS_GROUP, DETACHED_PROCESS,
            };
            assert_eq!(
                creation_flags(true),
                DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP | CREATE_BREAKAWAY_FROM_JOB
            );
            assert_eq!(
                creation_flags(false),
                DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP
            );
        }
    }

    #[test]
    fn on_linux_hangars_appimage_is_its_program() {
        let name = |text: &str| OsStr::new(text).to_owned();
        let linux = ProgramOs::Linux;
        for accepted in [
            "Hangar_0.18.0_amd64.AppImage",
            "hangar.AppImage",
            "x.AppImage",
        ] {
            assert!(
                names_program(&name(accepted), Sibling::Hangar, linux),
                "{accepted}"
            );
            for os in [ProgramOs::Windows, ProgramOs::Other] {
                assert!(
                    !names_program(&name(accepted), Sibling::Hangar, os),
                    "{accepted}"
                );
            }
            assert!(!names_program(&name(accepted), Sibling::HangarNote, linux));
        }
        assert!(names_program(&name("hangar"), Sibling::Hangar, linux));
        for refused in [
            ".AppImage",
            "Hangar.appimage",
            "Hangar.APPIMAGE",
            "Hangar.AppImage.sh",
            "Hangar.AppImage ",
            "Hangar",
            "hangar.exe",
        ] {
            assert!(
                !names_program(&name(refused), Sibling::Hangar, linux),
                "{refused}"
            );
        }
        assert!(names_program(
            &name("hangar-note"),
            Sibling::HangarNote,
            linux
        ));
        let image = if cfg!(windows) {
            PathBuf::from(r"C:\Apps\Hangar_0.18.0_amd64.AppImage")
        } else {
            PathBuf::from("/home/marker/Apps/Hangar_0.18.0_amd64.AppImage")
        };
        let text = install_json(&image);
        assert_eq!(
            parse_install(text.as_bytes(), Sibling::Hangar, linux),
            Some(image.clone())
        );
        assert_eq!(
            parse_install(text.as_bytes(), Sibling::Hangar, ProgramOs::Windows),
            None
        );
    }

    #[test]
    fn the_shown_version_carries_the_build_as_in_the_settings() {
        assert_eq!(shown_version("0.2.2"), "0.2.2");
        assert_eq!(shown_version("0.2.2+93"), "0.2.2-93");
        assert_eq!(shown_version("0.2.2+"), "0.2.2");
    }

    // The documented shape, which Hangar Note's `drive::discovery` and `family.rs` read: an
    // object of the contracts this build serves.
    #[test]
    fn drives_install_json_has_the_documented_shape_and_is_replaced_atomically() {
        let dir = dir("family-own");
        let exe = dir.join("hangar-drive.exe");
        write_own_install(&dir, DirKind::Exclusive, &exe, "0.2.2+93").unwrap();
        let read = fs::read(dir.join(INSTALL_FILE)).unwrap();
        let value: Value = serde_json::from_slice(&read).unwrap();
        assert_eq!(
            value,
            json!({
                "version": 1, "exe": exe, "appVersion": "0.2.2-93",
                "contracts": { "drive-local": [1] }
            })
        );
        let text = String::from_utf8(read).unwrap();
        assert!(
            text.find("\"version\"") < text.find("\"exe\"")
                && text.find("\"appVersion\"") < text.find("\"contracts\""),
            "{text}"
        );
        // Written again at the next start, with nothing left over.
        write_own_install(&dir, DirKind::Exclusive, &exe, "0.2.3").unwrap();
        let value: Value =
            serde_json::from_slice(&fs::read(dir.join(INSTALL_FILE)).unwrap()).unwrap();
        assert_eq!(value["appVersion"], "0.2.3");
        let names: Vec<String> = fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, vec![INSTALL_FILE.to_owned()]);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode(&dir), 0o700);
            assert_eq!(mode(&dir.join(INSTALL_FILE)), 0o600);
        }
        let _ = fs::remove_dir_all(&dir);
    }

    // A failed write is only logged: a file where the folder should be makes it fail cleanly.
    #[test]
    fn a_failed_write_returns_an_error_and_never_panics() {
        let base = dir("family-blocked");
        let blocked = base.join(OWN_IDENTIFIER);
        fs::write(&blocked, b"x").unwrap();
        assert!(write_own_install(
            &blocked,
            DirKind::Exclusive,
            Path::new("/x/hangar-drive"),
            "0.2.2"
        )
        .is_err());
        let _ = fs::remove_dir_all(&base);
    }

    // The uninstaller removes the file outside update mode, from the folder of the identifier
    // (Tauri's template defines `BUNDLEID` as it), so the sisters stop offering "Open".
    #[test]
    fn the_uninstaller_removes_install_json_except_in_an_update() {
        let hook = include_str!("../windows/hooks.nsh");
        let delete = hook
            .find("Delete \"$LOCALAPPDATA\\${BUNDLEID}\\install.json\"")
            .expect("the hook deletes install.json");
        let block = &hook[..delete];
        let opened = block.rfind("${If} $UpdateMode <> 1").unwrap();
        assert!(
            !block[opened..].contains("${EndIf}"),
            "inside the update check"
        );
        let first = hook.find("!macro NSIS_HOOK_PREUNINSTALL").unwrap();
        assert!(first < opened);
    }

    // A program in a synced folder and one outside the installation write nothing; the installed
    // program writes. A development build writes into the folder it was given, whatever its
    // program is, and that folder is never the installed app's.
    #[test]
    fn only_the_installed_release_build_writes_the_installed_entry() {
        let base = dir("family-publish-run");
        let dir_of = |name: &str| base.join(name).join(OWN_IDENTIFIER);
        let installed = base.join("Programs").join("Hangar Drive");
        let exe = installed.join("hangar-drive.exe");
        fs::create_dir_all(&installed).unwrap();
        fs::write(&exe, b"marker-program-7d2").unwrap();
        let place = |name: &str, development: bool| Publish {
            development,
            dir: Some(dir_of(name)),
            dir_kind: DirKind::Exclusive,
            installed: Some(installed.clone()),
            windows: cfg!(windows),
        };
        let program = || Ok(exe.clone());
        // A development build, with its program inside a synced folder, writes its own file.
        place("dev", true)
            .publish(program, std::slice::from_ref(&base), "0.2.2")
            .unwrap();
        assert!(dir_of("dev").join(INSTALL_FILE).is_file());
        assert!(
            !dir_of("installed").exists(),
            "the installed app's is untouched"
        );
        assert!(place("synced", false)
            .publish(program, std::slice::from_ref(&base), "0.2.2")
            .is_err());
        assert!(!dir_of("synced").exists());
        let elsewhere = base.join("elsewhere").join("hangar-drive.exe");
        if cfg!(windows) {
            assert!(place("other", false)
                .publish(|| Ok(elsewhere.clone()), &[], "0.2.2")
                .is_err());
            assert!(!dir_of("other").exists());
        }
        place("installed", false)
            .publish(program, &[], "0.2.2+93")
            .unwrap();
        let value: Value =
            serde_json::from_slice(&fs::read(dir_of("installed").join(INSTALL_FILE)).unwrap())
                .unwrap();
        assert_eq!(value["appVersion"], "0.2.2-93");
        let missing = Publish {
            dir: None,
            ..place("none", false)
        };
        assert!(missing.publish(program, &[], "0.2.2").is_err());
        let _ = fs::remove_dir_all(&base);
    }
}
