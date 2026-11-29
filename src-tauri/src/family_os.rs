//! What starting a sister app asks of the operating system (family.rs): whether its program and
//! every folder above it are safe from other users, held open from that check until the start,
//! the environment a start from the file manager would get, and where the installer put Drive.
//!
//! - Windows: the program is opened without following a link and shared for reading only, so
//!   nobody can replace or delete it between the check and the start. Its DACL and the DACL of
//!   every folder above it must not allow Everyone, Authenticated Users, Users or Interactive to
//!   write, delete or change the permissions ([`ace_lets_others_write`]).
//! - Unix: the program and every folder above it are no link, belong to this user or to root and
//!   are writable by neither group nor others; the program is executable.

use std::ffi::OsString;
use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};

/// A program that passed [`checked_program`], with the handle that keeps it in place until the
/// start is done.
#[derive(Debug)]
pub struct CheckedProgram {
    pub path: PathBuf,
    /// Held, never read: while it is open, Windows refuses to write, rename or delete the file.
    _held: File,
}

impl CheckedProgram {
    /// For the logic tests of family.rs, which check everything but the permissions.
    #[cfg(test)]
    pub fn unchecked(path: PathBuf, held: File) -> Self {
        Self { path, _held: held }
    }
}

/// Opens and checks the program `exe` (an absolute path on a local drive, family.rs).
pub fn checked_program(exe: &Path) -> Option<CheckedProgram> {
    let held = open_program(exe).ok()?;
    let ancestors_safe = exe
        .ancestors()
        .skip(1)
        .filter(|dir| !dir.as_os_str().is_empty())
        .all(safe_folder);
    (ancestors_safe && safe_file(&held)).then(|| CheckedProgram {
        path: exe.to_path_buf(),
        _held: held,
    })
}

// ---------------------------------------------------------------------------------------------
// Windows

/// The well known groups that stand for other people on this computer: Everyone, Authenticated
/// Users, the built-in Users and Interactive.
// The ACL rule is Windows' own; it is compiled elsewhere for its tests only.
#[cfg(any(windows, test))]
pub const OTHERS: [&str; 4] = ["S-1-1-0", "S-1-5-11", "S-1-5-32-545", "S-1-5-4"];

/// `ACCESS_ALLOWED_ACE_TYPE` (winnt.h); the other kinds of ACE allow nothing or are no file ACEs.
#[cfg(any(windows, test))]
const ACCESS_ALLOWED_ACE_TYPE: u8 = 0;
/// `INHERIT_ONLY_ACE` (winnt.h): the entry is only handed down and does not apply to the object.
#[cfg(any(windows, test))]
const INHERIT_ONLY_ACE: u8 = 0x08;
#[cfg(any(windows, test))]
const DELETE: u32 = 0x0001_0000;
#[cfg(any(windows, test))]
const WRITE_DAC: u32 = 0x0004_0000;
#[cfg(any(windows, test))]
const WRITE_OWNER: u32 = 0x0008_0000;
#[cfg(any(windows, test))]
const GENERIC_ALL: u32 = 0x1000_0000;
#[cfg(any(windows, test))]
const GENERIC_WRITE: u32 = 0x4000_0000;
/// On a file: `FILE_WRITE_DATA`, `FILE_APPEND_DATA`, `FILE_WRITE_EA`, `FILE_WRITE_ATTRIBUTES`.
#[cfg(any(windows, test))]
const FILE_WRITES: u32 = 0x0002 | 0x0004 | 0x0010 | 0x0100;
/// On a folder: `FILE_ADD_FILE` and `FILE_DELETE_CHILD`. Not `FILE_ADD_SUBDIRECTORY`: a new
/// folder cannot take the place of one that exists, and `C:\` grants it to Authenticated Users.
#[cfg(any(windows, test))]
const FOLDER_WRITES: u32 = 0x0002 | 0x0040;

/// Whether one ACE lets someone else on this computer change the object: an allowing entry that
/// applies to the object itself, for one of [`OTHERS`], with a right to write, delete or change
/// its permissions or owner.
#[cfg(any(windows, test))]
pub fn ace_lets_others_write(sid: &str, ace_type: u8, flags: u8, mask: u32, folder: bool) -> bool {
    let writes = if folder { FOLDER_WRITES } else { FILE_WRITES };
    let dangerous = writes | DELETE | WRITE_DAC | WRITE_OWNER | GENERIC_ALL | GENERIC_WRITE;
    ace_type == ACCESS_ALLOWED_ACE_TYPE
        && flags & INHERIT_ONLY_ACE == 0
        && OTHERS.contains(&sid)
        && mask & dangerous != 0
}

#[cfg(windows)]
fn open_program(exe: &Path) -> io::Result<File> {
    use std::os::windows::fs::OpenOptionsExt as _;
    use windows_sys::Win32::Storage::FileSystem::{FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ};
    let file = fs::OpenOptions::new()
        .read(true)
        // Shared for reading only: no writing, renaming or deleting while it is held.
        .share_mode(FILE_SHARE_READ)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(exe)?;
    let meta = file.metadata()?;
    if !meta.is_file() || is_reparse(&meta) {
        return Err(io::Error::other("not a regular file"));
    }
    Ok(file)
}

#[cfg(windows)]
fn is_reparse(meta: &fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt as _;
    use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
    meta.file_type().is_symlink() || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

/// The held program's DACL, read from the handle.
#[cfg(windows)]
fn safe_file(file: &File) -> bool {
    use std::os::windows::io::AsRawHandle as _;
    use windows_sys::Win32::Security::Authorization::{GetSecurityInfo, SE_FILE_OBJECT};
    use windows_sys::Win32::Security::DACL_SECURITY_INFORMATION;
    let mut dacl = std::ptr::null_mut();
    let mut descriptor = std::ptr::null_mut();
    // SAFETY: the handle is open for reading (which includes READ_CONTROL) for the call; the out
    // pointers are valid; only the DACL is asked for, the other pointers may be null.
    let status = unsafe {
        GetSecurityInfo(
            file.as_raw_handle(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut dacl,
            std::ptr::null_mut(),
            &mut descriptor,
        )
    };
    judge_dacl(status, dacl, descriptor, false)
}

/// A folder above the program: a folder, no link or junction, and a DACL that keeps others out.
#[cfg(windows)]
fn safe_folder(dir: &Path) -> bool {
    use std::os::windows::ffi::OsStrExt as _;
    use windows_sys::Win32::Security::Authorization::{GetNamedSecurityInfoW, SE_FILE_OBJECT};
    use windows_sys::Win32::Security::DACL_SECURITY_INFORMATION;
    match fs::symlink_metadata(dir) {
        Ok(meta) if meta.is_dir() && !is_reparse(&meta) => {}
        _ => return false,
    }
    let wide: Vec<u16> = dir.as_os_str().encode_wide().chain(Some(0)).collect();
    let mut dacl = std::ptr::null_mut();
    let mut descriptor = std::ptr::null_mut();
    // SAFETY: `wide` is NUL-terminated and outlives the call; the out pointers are valid; only
    // the DACL is asked for.
    let status = unsafe {
        GetNamedSecurityInfoW(
            wide.as_ptr(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut dacl,
            std::ptr::null_mut(),
            &mut descriptor,
        )
    };
    judge_dacl(status, dacl, descriptor, true)
}

/// Whether a DACL the security API returned keeps others out; frees the descriptor. A failed
/// call and a missing DACL (which allows everyone everything) both count as unsafe.
#[cfg(windows)]
fn judge_dacl(
    status: u32,
    dacl: *mut windows_sys::Win32::Security::ACL,
    descriptor: windows_sys::Win32::Security::PSECURITY_DESCRIPTOR,
    folder: bool,
) -> bool {
    use windows_sys::Win32::Foundation::LocalFree;
    let safe = status == 0 && !dacl.is_null() && !dacl_lets_others_write(dacl, folder);
    if !descriptor.is_null() {
        // SAFETY: the descriptor was allocated by the security API for this caller and is not
        // used after this; the DACL points into it and is not used either.
        unsafe { LocalFree(descriptor) };
    }
    safe
}

#[cfg(windows)]
fn dacl_lets_others_write(dacl: *mut windows_sys::Win32::Security::ACL, folder: bool) -> bool {
    use windows_sys::Win32::Security::{GetAce, ACCESS_ALLOWED_ACE, ACE_HEADER};
    // SAFETY: `dacl` is a valid ACL inside a descriptor the security API returned.
    let count = unsafe { (*dacl).AceCount };
    (0..u32::from(count)).any(|index| {
        let mut ace = std::ptr::null_mut();
        // SAFETY: `index` is below the ACL's count; `ace` is a valid out pointer.
        if unsafe { GetAce(dacl, index, &mut ace) } == 0 || ace.is_null() {
            // An entry that cannot be read could allow anything.
            return true;
        }
        // SAFETY: every ACE starts with an ACE_HEADER.
        let header = unsafe { *ace.cast::<ACE_HEADER>() };
        if header.AceType != ACCESS_ALLOWED_ACE_TYPE {
            return false;
        }
        let allowed = ace.cast::<ACCESS_ALLOWED_ACE>();
        // SAFETY: an ACE of this type is an ACCESS_ALLOWED_ACE; its SID starts at `SidStart`
        // and lies within the ACE.
        let (mask, sid) = unsafe { ((*allowed).Mask, std::ptr::addr_of_mut!((*allowed).SidStart)) };
        let Some(sid) = sid_text(sid.cast()) else {
            return true;
        };
        ace_lets_others_write(&sid, header.AceType, header.AceFlags, mask, folder)
    })
}

/// A SID as text (`S-1-5-11`).
#[cfg(windows)]
fn sid_text(sid: windows_sys::Win32::Security::PSID) -> Option<String> {
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Authorization::ConvertSidToStringSidW;
    let mut text = std::ptr::null_mut();
    // SAFETY: `sid` is a valid SID inside an ACE; `text` is a valid out pointer.
    if unsafe { ConvertSidToStringSidW(sid, &mut text) } == 0 || text.is_null() {
        return None;
    }
    // SAFETY: on success `text` is a NUL-terminated UTF-16 string of the API's allocation.
    let len = (0..).take_while(|&i| unsafe { *text.add(i) } != 0).count();
    // SAFETY: `len` units are readable, as just counted.
    let out = String::from_utf16(unsafe { std::slice::from_raw_parts(text, len) }).ok();
    // SAFETY: `text` came from ConvertSidToStringSidW and is not used after this.
    unsafe { LocalFree(text.cast()) };
    out
}

/// The environment Windows gives a program of this user started from the file manager (the
/// user's and the system's variables), as `CreateEnvironmentBlock` builds it; `None` if it fails.
#[cfg(windows)]
fn user_environment() -> Option<Vec<(OsString, OsString)>> {
    use std::os::windows::ffi::OsStringExt as _;
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::Security::{TOKEN_DUPLICATE, TOKEN_IMPERSONATE, TOKEN_QUERY};
    use windows_sys::Win32::System::Environment::{
        CreateEnvironmentBlock, DestroyEnvironmentBlock,
    };
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
    let mut token = std::ptr::null_mut();
    // SAFETY: the pseudo handle of this process needs no closing; `token` is a valid out pointer.
    let opened = unsafe {
        OpenProcessToken(
            GetCurrentProcess(),
            TOKEN_QUERY | TOKEN_DUPLICATE | TOKEN_IMPERSONATE,
            &mut token,
        )
    };
    if opened == 0 {
        return None;
    }
    let mut block = std::ptr::null_mut();
    // SAFETY: `token` is this process's token, open with the access the call documents; FALSE
    // leaves out this process's own environment.
    let made = unsafe { CreateEnvironmentBlock(&mut block, token, 0) };
    // SAFETY: `token` was opened above and is not used after this.
    unsafe { CloseHandle(token) };
    if made == 0 || block.is_null() {
        return None;
    }
    let mut out = Vec::new();
    let mut at = block.cast::<u16>();
    loop {
        // SAFETY: the block is a list of NUL-terminated UTF-16 strings ending in an empty one;
        // reading stops at that end.
        let len = (0..).take_while(|&i| unsafe { *at.add(i) } != 0).count();
        if len == 0 {
            break;
        }
        // SAFETY: `len` units are readable, as just counted.
        let entry = OsString::from_wide(unsafe { std::slice::from_raw_parts(at, len) });
        // SAFETY: the entry's NUL follows its `len` units, and another string or the end follows.
        at = unsafe { at.add(len + 1) };
        if let Some(pair) = split_entry(&entry) {
            out.push(pair);
        }
    }
    // SAFETY: `block` came from CreateEnvironmentBlock and is not used after this.
    unsafe { DestroyEnvironmentBlock(block) };
    Some(out)
}

/// `NAME=VALUE`; a name may start with `=` (the per-drive folders of cmd.exe), so the separator is
/// looked for after the first character.
#[cfg(any(windows, test))]
fn split_entry(entry: &std::ffi::OsStr) -> Option<(OsString, OsString)> {
    let text = entry.to_str()?;
    let at = text.char_indices().skip(1).find(|(_, c)| *c == '=')?.0;
    Some((text[..at].into(), text[at + 1..].into()))
}

/// The folder the installer registered (`HKCU\Software\<publisher>\<product>`, default value,
/// written by Tauri's NSIS template as `$INSTDIR` for a per-user install).
#[cfg(windows)]
pub fn registered_install_dir() -> Option<PathBuf> {
    use std::os::windows::ffi::OsStringExt as _;
    use windows_sys::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_SZ};
    let key: Vec<u16> = INSTALL_KEY.encode_utf16().chain(Some(0)).collect();
    let mut bytes = 0u32;
    // SAFETY: `key` is NUL-terminated; a null value name reads the default value; with no buffer
    // the call only reports the size in bytes.
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            key.as_ptr(),
            std::ptr::null(),
            RRF_RT_REG_SZ,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut bytes,
        )
    };
    if status != 0 || bytes == 0 || bytes > 64 * 1024 {
        return None;
    }
    let mut buffer = vec![0u16; (bytes as usize).div_ceil(2)];
    // SAFETY: `buffer` holds `bytes` bytes, as passed; the call writes a NUL-terminated string.
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            key.as_ptr(),
            std::ptr::null(),
            RRF_RT_REG_SZ,
            std::ptr::null_mut(),
            buffer.as_mut_ptr().cast(),
            &mut bytes,
        )
    };
    if status != 0 {
        return None;
    }
    let len = buffer
        .iter()
        .position(|unit| *unit == 0)
        .unwrap_or(buffer.len());
    let dir = PathBuf::from(OsString::from_wide(&buffer[..len]));
    dir.is_absolute().then_some(dir)
}

/// `Software\<bundle.publisher>\<productName>` of tauri.conf.json.
#[cfg(any(windows, test))]
pub const INSTALL_KEY: &str = "Software\\Feoren\\Hangar Drive";

// ---------------------------------------------------------------------------------------------
// Unix

#[cfg(unix)]
fn open_program(exe: &Path) -> io::Result<File> {
    use std::os::unix::fs::OpenOptionsExt as _;
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(exe)?;
    if !file.metadata()?.is_file() {
        return Err(io::Error::other("not a regular file"));
    }
    Ok(file)
}

/// Owned by this user or by root, writable by neither group nor others.
#[cfg(unix)]
fn owned_and_closed(meta: &fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt as _;
    // SAFETY: getuid has no preconditions and cannot fail.
    let uid = unsafe { libc::getuid() };
    (meta.uid() == uid || meta.uid() == 0) && meta.mode() & 0o022 == 0
}

#[cfg(unix)]
fn safe_file(file: &File) -> bool {
    use std::os::unix::fs::MetadataExt as _;
    file.metadata()
        .is_ok_and(|meta| owned_and_closed(&meta) && meta.mode() & 0o111 != 0)
}

#[cfg(unix)]
fn safe_folder(dir: &Path) -> bool {
    fs::symlink_metadata(dir).is_ok_and(|meta| {
        meta.file_type().is_dir() && !meta.file_type().is_symlink() && owned_and_closed(&meta)
    })
}

#[cfg(not(any(windows, unix)))]
fn open_program(exe: &Path) -> io::Result<File> {
    File::open(exe)
}

#[cfg(not(any(windows, unix)))]
fn safe_file(_file: &File) -> bool {
    false
}

#[cfg(not(any(windows, unix)))]
fn safe_folder(_dir: &Path) -> bool {
    false
}

// ---------------------------------------------------------------------------------------------
// The environment of a start

/// Prefixes of variables a sister must not inherit: debug and automation switches of WebView2
/// and Tauri, the family's own (Hangar's hook tokens, Hangar Note's data folders) and Claude
/// Code's session variables (Hangar's `INHERITED_SESSION_MARKERS`).
pub const MARKER_PREFIXES: [&str; 4] = ["WEBVIEW2_", "TAURI_", "HANGAR_", "CLAUDE_CODE_"];
/// Single variables of a calling agent session (Hangar's `INHERITED_SESSION_MARKERS`).
pub const MARKER_NAMES: [&str; 5] = [
    "CLAUDECODE",
    "AI_AGENT",
    "CLAUDE_EFFORT",
    "CLAUDE_PID",
    "VSCODE_IPC_HOOK_CLI",
];

/// Whether `name` is one of the markers; Windows compares without case, as its variables are.
pub fn is_marker(name: &str, windows: bool) -> bool {
    let name = if windows {
        name.to_ascii_uppercase()
    } else {
        name.to_owned()
    };
    MARKER_PREFIXES
        .iter()
        .any(|prefix| name.starts_with(prefix))
        || MARKER_NAMES.contains(&&*name)
}

/// `env` without the markers.
pub fn without_markers(
    env: impl IntoIterator<Item = (OsString, OsString)>,
    windows: bool,
) -> Vec<(OsString, OsString)> {
    env.into_iter()
        .filter(|(name, _)| !name.to_str().is_some_and(|name| is_marker(name, windows)))
        .collect()
}

/// The environment of a sister's start: on Windows the user's own, as from the file manager,
/// else (or if that fails) Drive's; either way without the markers.
pub fn start_environment() -> Vec<(OsString, OsString)> {
    #[cfg(windows)]
    {
        if let Some(env) = user_environment() {
            return without_markers(env, true);
        }
        eprintln!("hangar-drive: the user's environment was not built; Drive's is passed on");
    }
    without_markers(std::env::vars_os(), cfg!(windows))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_write_right_of_others_on_the_object_itself_counts() {
        let modify = 0x0013_01BF;
        let read_execute = 0x0012_00A9;
        // Authenticated Users with Modify on the folder and the program.
        assert!(ace_lets_others_write("S-1-5-11", 0, 0, modify, true));
        assert!(ace_lets_others_write("S-1-5-11", 0, 0, modify, false));
        // Only handed down (C:\ grants Modify to its children this way): not on the object.
        assert!(!ace_lets_others_write(
            "S-1-5-11",
            0,
            INHERIT_ONLY_ACE,
            modify,
            true
        ));
        // Read and execute is fine for everyone.
        for sid in OTHERS {
            assert!(
                !ace_lets_others_write(sid, 0, 0, read_execute, false),
                "{sid}"
            );
        }
        // Creating folders (C:\ grants it to Authenticated Users) replaces nothing.
        assert!(!ace_lets_others_write("S-1-5-11", 0, 0, 0x0004, true));
        // Adding files, deleting children, deleting, the DACL, the owner, generic rights.
        for mask in [
            0x0002,
            0x0040,
            DELETE,
            WRITE_DAC,
            WRITE_OWNER,
            GENERIC_ALL,
            GENERIC_WRITE,
        ] {
            assert!(
                ace_lets_others_write("S-1-1-0", 0, 0, mask, true),
                "{mask:x}"
            );
        }
        assert!(ace_lets_others_write("S-1-5-4", 0, 0, 0x0100, false));
        // The owner, SYSTEM and the administrators may; a deny entry allows nothing.
        for sid in ["S-1-5-21-1-2-3-1001", "S-1-5-18", "S-1-5-32-544"] {
            assert!(!ace_lets_others_write(sid, 0, 0, modify, false), "{sid}");
        }
        assert!(!ace_lets_others_write("S-1-1-0", 1, 0, modify, false));
    }

    #[test]
    fn the_markers_are_left_out_of_a_start() {
        let env = [
            ("PATH", "x"),
            ("HANGAR_TEST_MARKER_7d2", "1"),
            ("WEBVIEW2_WAIT_FOR_SCRIPT_DEBUGGER", "true"),
            ("TAURI_WEBVIEW_AUTOMATION", "true"),
            ("CLAUDE_CODE_SESSION_ID", "x"),
            ("CLAUDECODE", "1"),
            ("AI_AGENT", "x"),
            ("CLAUDE_CONFIG_DIR", "kept"),
            ("SystemRoot", "C:\\Windows"),
        ]
        .map(|(n, v)| (OsString::from(n), OsString::from(v)));
        let kept: Vec<_> = without_markers(env.clone(), false)
            .into_iter()
            .map(|(n, _)| n.into_string().unwrap())
            .collect();
        assert_eq!(kept, ["PATH", "CLAUDE_CONFIG_DIR", "SystemRoot"]);
        // Windows names are without case.
        let lower = [(
            OsString::from("webview2_additional_browser_arguments"),
            OsString::new(),
        )];
        assert!(without_markers(lower.clone(), true).is_empty());
        assert_eq!(without_markers(lower, false).len(), 1);
    }

    #[test]
    fn environment_entries_split_at_the_first_separator_after_the_name() {
        let split = |text: &str| split_entry(std::ffi::OsStr::new(text));
        assert_eq!(split("PATH=a=b"), Some(("PATH".into(), "a=b".into())));
        assert_eq!(split("=C:=C:\\x"), Some(("=C:".into(), "C:\\x".into())));
        assert_eq!(split("NOVALUE"), None);
    }

    #[test]
    fn the_install_key_is_publisher_and_product_of_the_config() {
        let conf: serde_json::Value =
            serde_json::from_str(include_str!("../tauri.conf.json")).unwrap();
        let expected = format!(
            "Software\\{}\\{}",
            conf["bundle"]["publisher"].as_str().unwrap(),
            conf["productName"].as_str().unwrap()
        );
        assert_eq!(INSTALL_KEY, expected);
        assert_eq!(
            conf["bundle"]["windows"]["nsis"]["installMode"],
            "currentUser"
        );
    }

    /// The test folder below tests/.tmp.
    fn dir(name: &str) -> PathBuf {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests")
            .join(".tmp")
            .join(name);
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// A system program, below folders only the system may change, passes.
    #[cfg(windows)]
    #[test]
    fn a_system_program_passes_the_permission_check() {
        let root = std::env::var_os("SystemRoot")
            .map_or_else(|| PathBuf::from(r"C:\Windows"), PathBuf::from);
        let exe = root.join("System32").join("hostname.exe");
        assert!(checked_program(&exe).is_some(), "{}", exe.display());
        assert!(
            checked_program(&root.join("System32")).is_none(),
            "a folder"
        );
    }

    /// A folder of the tests with only this user in its DACL keeps others out; once Authenticated
    /// Users get Modify on it (by SID, so the language of the system does not matter), it does not.
    #[cfg(windows)]
    #[test]
    fn modify_for_authenticated_users_makes_a_folder_unsafe() {
        let base = dir("family-acl");
        let user = std::env::var("USERNAME").unwrap();
        let icacls = |args: &[&str]| {
            let done = std::process::Command::new("icacls")
                .arg(&base)
                .args(args)
                .output()
                .unwrap();
            assert!(done.status.success(), "{done:?}");
        };
        icacls(&["/inheritance:r", "/grant:r", &format!("{user}:(OI)(CI)F")]);
        assert!(safe_folder(&base));
        icacls(&["/grant", "*S-1-5-11:(M)"]);
        assert!(!safe_folder(&base));
        // The program below it is refused as a whole.
        let exe = base.join("hangar.exe");
        fs::write(&exe, b"marker-program-7d2").unwrap();
        assert!(checked_program(&exe).is_none());
        icacls(&["/reset", "/T"]);
        let _ = fs::remove_dir_all(&base);
    }

    /// While the check holds the program, it cannot be replaced or deleted.
    #[cfg(windows)]
    #[test]
    fn the_held_program_cannot_be_replaced() {
        let base = dir("family-held");
        let exe = base.join("hangar.exe");
        fs::write(&exe, b"marker-program-7d2").unwrap();
        let held = open_program(&exe).unwrap();
        assert!(fs::write(&exe, b"other").is_err());
        assert!(fs::remove_file(&exe).is_err());
        assert!(fs::rename(&exe, base.join("moved.exe")).is_err());
        drop(held);
        let _ = fs::remove_dir_all(&base);
    }

    #[cfg(windows)]
    #[test]
    fn the_users_environment_is_built_as_from_the_file_manager() {
        let env = user_environment().expect("CreateEnvironmentBlock");
        let has = |name: &str| env.iter().any(|(n, _)| n.eq_ignore_ascii_case(name));
        assert!(has("SystemRoot") && has("Path") && has("USERPROFILE"));
    }

    /// A folder anyone may write to on the way to the program refuses it.
    #[cfg(unix)]
    #[test]
    fn a_folder_open_to_others_on_the_way_refuses_the_program() {
        use std::os::unix::fs::PermissionsExt as _;
        let base = dir("family-unix-ancestors");
        let open = base.join("open");
        let exe = open.join("bin").join("hangar");
        fs::create_dir_all(exe.parent().unwrap()).unwrap();
        fs::write(&exe, b"marker-program-7d2").unwrap();
        fs::set_permissions(&exe, fs::Permissions::from_mode(0o755)).unwrap();
        fs::set_permissions(&open, fs::Permissions::from_mode(0o755)).unwrap();
        let passes = checked_program(&exe).is_some();
        fs::set_permissions(&open, fs::Permissions::from_mode(0o777)).unwrap();
        assert!(checked_program(&exe).is_none(), "0777 on the way");
        fs::set_permissions(&open, fs::Permissions::from_mode(0o755)).unwrap();
        // Above tests/.tmp the folders are the developer's own; where they are not (a shared
        // checkout), the check refuses for that reason, which this test cannot change.
        if base.ancestors().skip(1).all(safe_folder) {
            assert!(passes);
        }
        // The program itself: executable, and writable by neither group nor others.
        if passes {
            for bits in [0o644, 0o775, 0o757] {
                fs::set_permissions(&exe, fs::Permissions::from_mode(bits)).unwrap();
                assert!(checked_program(&exe).is_none(), "{bits:o}");
            }
            fs::set_permissions(&exe, fs::Permissions::from_mode(0o755)).unwrap();
        }
        let link = base.join("link");
        std::os::unix::fs::symlink(&open, &link).unwrap();
        assert!(
            checked_program(&link.join("bin").join("hangar")).is_none(),
            "a link on the way"
        );
        let _ = fs::remove_dir_all(&base);
    }
}
