//! The one exception to the system folder rule: Hangar Note's notes folder (ADR 0003, section 5).
//!
//! The folder is computed, never received: `P = dirs::data_local_dir() / "com.feoren.hangar" /
//! "notes"`, the call Hangar Note makes. Each time it is checked (every start, every open of the
//! root) the three levels are opened as handles, each relative to the one above and without
//! following a link, and every check runs on those handles:
//!
//! 1. **Handles first:** the base by path with its last name opened as itself, then
//!    `com.feoren.hangar` and `notes` relative to it. On Windows `CreateFileW` with
//!    `FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT` for the base and `NtCreateFile`
//!    with `RootDirectory` and `FILE_OPEN_REPARSE_POINT` for the two names; on Unix `open` and
//!    `openat` with `O_NOFOLLOW | O_DIRECTORY`. Nothing is created: a level that does not exist
//!    makes the folder [`NotesRoot::Missing`].
//! 2. **Plain directories of this user:** no reparse point or link; on Windows the owner is the
//!    token's user and the DACL is an allow list for write rights: only the token's user,
//!    `SYSTEM`, `Administrators`, `OWNER RIGHTS` and, inherit-only, `CREATOR OWNER` may hold one
//!    (an entry for children counts too, so a scope folder made later is covered); on Unix
//!    `st_uid` is the effective user and neither group nor others may write.
//! 3. **Canonical equality:** on Windows `GetFinalPathNameByHandleW` of the `notes` handle,
//!    through [`super::key`], must equal the base handle's key with both names after it. On Unix
//!    the canonical base must name the opened base (same device and inode), and the path is the
//!    canonical base with both names, which the `openat` chain checked; the base must lie below
//!    the home folder of `getpwuid_r(geteuid())`, because `HOME` and `XDG_DATA_HOME` are values
//!    of the environment.
//! 4. **Local only:** a share, a device path or a network volume is refused.
//! 5. **Every other rule:** the root rules of [`super`] run with [`super::check_key_with`], which
//!    skips the system rule only when [`Exception::Allowed`] and only for exactly this key.
//!
//! Whether the person consented decides the caller (the app), which passes
//! [`Exception::Allowed`] only then. The result keeps the open `notes` handle, so the sync root
//! can be opened from the handle that was checked ([`NotesFolder::into_handle`]).
//!
//! Builds with debug assertions take another base ([`check_notes_root_for`], [`NotesBase`]): for
//! tests, and for the app's development build, which keeps clear of Hangar's real notes. A
//! release build has no way to move the folder (ADR 0003, I6).

use std::path::{Path, PathBuf};

use super::{key, RootError};

/// Hangar's local data folder below the platform's local application data.
pub const APP_DIR: &str = "com.feoren.hangar";
/// The notes folder inside [`APP_DIR`].
pub const NOTES_DIR: &str = "notes";

/// The comparison key of the notes folder below a base folder's key (keys of [`super::key`]).
pub fn exception_key(base_key: &str) -> String {
    let sep = std::path::MAIN_SEPARATOR;
    let base = base_key.trim_end_matches(sep);
    key(Path::new(&format!("{base}{sep}{APP_DIR}{sep}{NOTES_DIR}")))
}

/// Whether the caller allows the exception from the system rule (the person consented).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Exception {
    /// The notes folder skips the system rule.
    Allowed,
    /// The notes folder is checked as any other root.
    NotAllowed,
}

/// Why the notes folder cannot become a sync root.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum NotesRefusal {
    /// The platform names no local application data folder.
    #[error("the platform has no local application data folder")]
    NoBase,
    /// On Unix the base does not lie below the user's home folder.
    #[error("the notes folder lies outside the home folder")]
    OutsideHome,
    /// A level is a link, a junction or another reparse point.
    #[error("a folder on the way to the notes folder is a link")]
    Link,
    /// A level is not a directory.
    #[error("a part of the notes folder's path is not a folder")]
    NotADirectory,
    /// A level belongs to another user.
    #[error("a folder on the way to the notes folder belongs to someone else")]
    ForeignOwner,
    /// Other users may write to a level.
    #[error("other users may change a folder on the way to the notes folder")]
    OpenToOthers,
    /// The opened folder is not the computed one.
    #[error("the notes folder is not where it was computed")]
    NotCanonical,
    /// A share, a device path or a network volume.
    #[error("the notes folder is not on a local drive")]
    NotLocal,
    /// A root rule refused it (overlap, the index, another cloud, a shell junction name).
    #[error(transparent)]
    Rule(RootError),
    /// A level could not be read (access denied, an I/O error).
    #[error("the notes folder cannot be read: {0}")]
    Unreadable(String),
}

/// A refusal of the chain of levels, with the level that caused it where one did.
#[derive(Debug)]
pub(crate) struct Failure {
    reason: NotesRefusal,
    level: Option<PathBuf>,
}

impl Failure {
    /// `reason`, caused by the level at `level` (the path the chain opened it by).
    fn at(reason: NotesRefusal, level: &Path) -> Self {
        Self {
            reason,
            level: Some(level.to_path_buf()),
        }
    }
}

impl From<NotesRefusal> for Failure {
    fn from(reason: NotesRefusal) -> Self {
        Self {
            reason,
            level: None,
        }
    }
}

/// The identity of a directory on disk: the volume and the ID of the directory on it (Windows:
/// the volume serial number and the 128-bit `FILE_ID_INFO`; Unix: device and inode). Two handles
/// or paths name the same directory exactly when their identities are equal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DirIdentity {
    volume: u64,
    id: u128,
}

/// The checked notes folder: its canonical path, its key, its identity and the open handle of
/// `notes`.
#[derive(Debug)]
pub struct NotesFolder {
    path: PathBuf,
    key: String,
    identity: DirIdentity,
    dir: platform::Handle,
}

impl NotesFolder {
    /// The canonical path (on Windows in the `\\?\` form `canonicalize` gives).
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The comparison key, the exception key of the checked base.
    pub fn key(&self) -> &str {
        &self.key
    }

    /// The identity of the directory the checks ran on.
    pub fn identity(&self) -> DirIdentity {
        self.identity
    }

    /// Whether `path` names the directory the checks ran on right now. A root that was opened by
    /// its path (`LocalFs` does that) is compared with the checked handle this way: a swap of
    /// one of the levels between the check and the open (a junction in place of
    /// `com.feoren.hangar`) makes the path name another directory. Any failure to tell counts as
    /// "not the same".
    pub fn is_at(&self, path: &Path) -> bool {
        platform::identity_of_path(path).is_ok_and(|found| found == self.identity)
    }

    /// The open directory handle of `notes`, the one every check ran on.
    pub fn handle(&self) -> &platform::Handle {
        &self.dir
    }

    /// The open directory handle of `notes`, for opening the sync root from it.
    pub fn into_handle(self) -> platform::Handle {
        self.dir
    }
}

/// The state of the notes folder, decided anew at every check.
#[derive(Debug)]
pub enum NotesRoot {
    /// It exists and passed every check.
    Ok(NotesFolder),
    /// A level does not exist; nothing was created.
    Missing,
    /// It exists and was refused.
    Refused(NotesRefusal),
    /// A level on the way was refused for being a link, belonging to someone else or being open
    /// to other users ([`NotesRefusal::Link`], [`NotesRefusal::ForeignOwner`],
    /// [`NotesRefusal::OpenToOthers`]); `level` is that level's path as the chain opened it, so
    /// the person can fix exactly that folder.
    RefusedAt {
        /// Why.
        reason: NotesRefusal,
        /// The level's path.
        level: PathBuf,
    },
}

impl NotesRoot {
    /// The refusal and, where a level caused it, that level's path.
    pub fn refusal(&self) -> Option<(&NotesRefusal, Option<&Path>)> {
        match self {
            Self::Refused(reason) => Some((reason, None)),
            Self::RefusedAt { reason, level } => Some((reason, Some(level))),
            _ => None,
        }
    }
}

/// Checks the notes folder below the platform's local application data (module docs) next to
/// the `existing` roots.
pub fn check_notes_root(existing: &[PathBuf], exception: Exception) -> NotesRoot {
    match dirs::data_local_dir() {
        Some(base) => check_at(&base, None, existing, exception),
        None => NotesRoot::Refused(NotesRefusal::NoBase),
    }
}

/// Another place for the notes folder than Hangar's: a base below which `com.feoren.hangar` and
/// `notes` lie, and on Unix the home folder that base must lie below. Only builds with debug
/// assertions use it (the app's development build keeps clear of Hangar's real notes, the tests
/// work below `tests/.tmp/`); a release build ignores it and always checks the platform's
/// folder (ADR 0003, I6).
#[derive(Debug, Clone)]
pub struct NotesBase {
    /// The folder that takes the place of the local application data.
    pub base: PathBuf,
    /// On Unix the home folder in place of the one of the user database.
    pub home: Option<PathBuf>,
}

/// [`check_notes_root`], or with `other` instead of the platform's base where that is allowed
/// (see [`NotesBase`]).
pub fn check_notes_root_for(
    other: Option<&NotesBase>,
    existing: &[PathBuf],
    exception: Exception,
) -> NotesRoot {
    #[cfg(debug_assertions)]
    if let Some(other) = other {
        return check_at(&other.base, other.home.as_deref(), existing, exception);
    }
    #[cfg(not(debug_assertions))]
    let _ = other;
    check_notes_root(existing, exception)
}

/// [`check_notes_root`] with another base, for tests; on Unix `home` replaces the home folder
/// of the user database when given. Builds without debug assertions do not have it (I6).
#[cfg(debug_assertions)]
pub fn check_notes_root_in(
    base: &Path,
    home: Option<&Path>,
    existing: &[PathBuf],
    exception: Exception,
) -> NotesRoot {
    check_at(base, home, existing, exception)
}

fn check_at(
    base: &Path,
    home: Option<&Path>,
    existing: &[PathBuf],
    exception: Exception,
) -> NotesRoot {
    let chain = match platform::open_chain(base, home) {
        Ok(Some(chain)) => chain,
        Ok(None) => return NotesRoot::Missing,
        Err(Failure {
            reason,
            level: Some(level),
        }) if matches!(
            reason,
            NotesRefusal::Link | NotesRefusal::ForeignOwner | NotesRefusal::OpenToOthers
        ) =>
        {
            return NotesRoot::RefusedAt { reason, level }
        }
        Err(failure) => return NotesRoot::Refused(failure.reason),
    };
    let wanted = exception_key(&key(&chain.base_path));
    if key(&chain.notes_path) != wanted {
        return NotesRoot::Refused(NotesRefusal::NotCanonical);
    }
    if !local_key(&wanted) {
        return NotesRoot::Refused(NotesRefusal::NotLocal);
    }
    let allowed = (exception == Exception::Allowed).then_some(wanted.as_str());
    if let Err(e) = super::check_resolved(&chain.notes_path, existing, allowed) {
        return NotesRoot::Refused(NotesRefusal::Rule(e));
    }
    NotesRoot::Ok(NotesFolder {
        path: chain.notes_path,
        key: wanted,
        identity: chain.identity,
        dir: chain.notes,
    })
}

/// Whether a key names a place on a local drive by its form: on Windows a drive letter path
/// (`c:\...`), never a share (`\\server\share`) or a device path (`\\.\`, `\\?\GLOBALROOT`);
/// on Unix an absolute path.
fn local_key(key: &str) -> bool {
    if cfg!(windows) {
        let b = key.as_bytes();
        b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && b[2] == b'\\'
    } else {
        key.starts_with('/')
    }
}

/// The levels of the chain, opened and checked.
struct Chain {
    /// The canonical path of the base.
    base_path: PathBuf,
    /// The canonical path of `notes`.
    notes_path: PathBuf,
    /// The open handle of `notes`.
    notes: platform::Handle,
    /// The identity of that handle's directory.
    identity: DirIdentity,
}

/// Write rights in an access mask of a Windows ACE on a directory: add a file or a folder,
/// write extended attributes or attributes, delete children or the folder, change its DACL or
/// owner, and the generic write and all rights.
#[cfg_attr(not(windows), allow(dead_code))]
const WRITE_RIGHTS: u32 = 0x0000_0002 // FILE_ADD_FILE
    | 0x0000_0004 // FILE_ADD_SUBDIRECTORY
    | 0x0000_0010 // FILE_WRITE_EA
    | 0x0000_0040 // FILE_DELETE_CHILD
    | 0x0000_0100 // FILE_WRITE_ATTRIBUTES
    | 0x0001_0000 // DELETE
    | 0x0004_0000 // WRITE_DAC
    | 0x0008_0000 // WRITE_OWNER
    | 0x1000_0000 // GENERIC_ALL
    | 0x4000_0000; // GENERIC_WRITE

/// Whose entry an ACE of a DACL is, as far as the check needs it: the principals that may hold
/// a write right on a level, and everyone else.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(not(windows), allow(dead_code))]
enum Principal {
    /// The user of this process's token.
    User,
    /// `SYSTEM`.
    System,
    /// The `Administrators` group.
    Administrators,
    /// `OWNER RIGHTS`: what the owner may do, whoever the owner is.
    OwnerRights,
    /// `CREATOR OWNER`: a placeholder that becomes the creator of a child; it means nothing on
    /// the level itself, so it is only expected with `inherit_only`.
    CreatorOwner,
    /// Anyone else, a group (`Users`, `Everyone`, `INTERACTIVE`, `Authenticated Users`, ...) or
    /// another user, and every allow entry whose SID is not read (object and compound types).
    Other,
}

/// One entry of a DACL, as far as the check needs it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(not(windows), allow(dead_code))]
struct Ace {
    /// It grants rights (any allow type).
    allows: bool,
    /// Whose entry it is.
    principal: Principal,
    mask: u32,
    /// It applies to children only (`INHERIT_ONLY_ACE`), not to the level itself.
    inherit_only: bool,
}

/// The Windows rule of a level (module docs): owned by the token's user, and a DACL that is an
/// allow list: a write right (an entry for children counts too, so a scope folder made later is
/// covered) may be granted only to the token's user, `SYSTEM`, `Administrators` and `OWNER
/// RIGHTS`, and to `CREATOR OWNER` as an inherit-only entry. Any other principal with a write
/// right makes the level [`NotesRefusal::OpenToOthers`], named group or not (`INTERACTIVE` and
/// another account's SID included). No DACL (`None`) grants everyone everything; deny entries are
/// not credited.
#[cfg_attr(not(windows), allow(dead_code))]
fn judge_windows(owner_is_user: bool, dacl: Option<&[Ace]>) -> Result<(), NotesRefusal> {
    if !owner_is_user {
        return Err(NotesRefusal::ForeignOwner);
    }
    let Some(aces) = dacl else {
        return Err(NotesRefusal::OpenToOthers);
    };
    let open = aces.iter().any(|a| {
        a.allows
            && a.mask & WRITE_RIGHTS != 0
            && !match a.principal {
                Principal::User
                | Principal::System
                | Principal::Administrators
                | Principal::OwnerRights => true,
                Principal::CreatorOwner => a.inherit_only,
                Principal::Other => false,
            }
    });
    if open {
        return Err(NotesRefusal::OpenToOthers);
    }
    Ok(())
}

/// The Unix rule of a level (module docs): owned by the effective user, writable by neither the
/// group nor others.
#[cfg_attr(not(unix), allow(dead_code))]
fn judge_unix(uid: u32, euid: u32, mode: u32) -> Result<(), NotesRefusal> {
    if uid != euid {
        return Err(NotesRefusal::ForeignOwner);
    }
    if mode & 0o022 != 0 {
        return Err(NotesRefusal::OpenToOthers);
    }
    Ok(())
}

/// File system magics of network file systems (`linux/magic.h` and the CIFS client), whose
/// volumes are refused as roots of the notes folder.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
const REMOTE_MAGICS: [i64; 7] = [
    0x6969,      // NFS_SUPER_MAGIC
    0x517b,      // SMB_SUPER_MAGIC
    0xff53_4d42, // CIFS_SUPER_MAGIC
    0xfe53_4d42, // SMB2_SUPER_MAGIC
    0x7375_7245, // CODA_SUPER_MAGIC
    0x5346_414f, // AFS_SUPER_MAGIC
    0x00c3_6400, // CEPH_SUPER_MAGIC
];

#[cfg(windows)]
mod platform {
    //! The handle chain on Windows. All unsafe code of the module is here, each call with its
    //! `SAFETY` note.

    use std::ffi::OsString;
    use std::io;
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use std::path::{Path, PathBuf};

    use windows_sys::Wdk::Foundation::OBJECT_ATTRIBUTES;
    use windows_sys::Wdk::Storage::FileSystem::{
        NtCreateFile, FILE_DIRECTORY_FILE, FILE_OPEN, FILE_OPEN_REPARSE_POINT,
        FILE_SYNCHRONOUS_IO_NONALERT,
    };
    use windows_sys::Win32::Foundation::{
        HANDLE, OBJ_CASE_INSENSITIVE, STATUS_ACCESS_DENIED, STATUS_NOT_A_DIRECTORY,
        STATUS_OBJECT_NAME_NOT_FOUND, STATUS_OBJECT_PATH_NOT_FOUND, UNICODE_STRING,
    };
    use windows_sys::Win32::Security::{
        AclSizeInformation, EqualSid, GetAce, GetAclInformation, GetKernelObjectSecurity,
        GetSecurityDescriptorDacl, GetSecurityDescriptorOwner, GetTokenInformation, IsWellKnownSid,
        TokenUser, WinBuiltinAdministratorsSid, WinCreatorOwnerRightsSid, WinCreatorOwnerSid,
        WinLocalSystemSid, ACE_HEADER, ACL, ACL_SIZE_INFORMATION, DACL_SECURITY_INFORMATION,
        OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID, TOKEN_QUERY, TOKEN_USER,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        FileAttributeTagInfo, FileIdInfo, GetDriveTypeW, GetFileInformationByHandleEx,
        GetFinalPathNameByHandleW, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT,
        FILE_ATTRIBUTE_TAG_INFO, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
        FILE_ID_INFO, FILE_LIST_DIRECTORY, FILE_NAME_NORMALIZED, FILE_READ_ATTRIBUTES,
        FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, FILE_TRAVERSE, READ_CONTROL,
        SYNCHRONIZE, VOLUME_NAME_DOS,
    };
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
    use windows_sys::Win32::System::IO::IO_STATUS_BLOCK;

    use super::{
        judge_windows, Ace, Chain, DirIdentity, Failure, NotesRefusal, Principal, APP_DIR,
        NOTES_DIR,
    };

    /// The handle of an opened level.
    pub type Handle = OwnedHandle;

    /// List, traverse and read the attributes and the security descriptor; nothing that
    /// changes the folder.
    const ACCESS: u32 =
        FILE_LIST_DIRECTORY | FILE_TRAVERSE | FILE_READ_ATTRIBUTES | READ_CONTROL | SYNCHRONIZE;
    /// Others keep every access, as for the sync root's own directory handles.
    const SHARE: u32 = FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE;
    /// `DRIVE_REMOTE` of `GetDriveTypeW` (`Win32_System_WindowsProgramming`, a feature this
    /// crate does not otherwise need).
    const DRIVE_REMOTE: u32 = 4;
    /// ACE types (`winnt.h`): the allow types whose SID follows the mask directly, and the deny
    /// and audit types, which grant nothing.
    const ACCESS_ALLOWED_ACE_TYPE: u8 = 0x0;
    const ACCESS_ALLOWED_CALLBACK_ACE_TYPE: u8 = 0x9;
    const ACCESS_DENIED_ACE_TYPE: u8 = 0x1;
    const SYSTEM_AUDIT_ACE_TYPE: u8 = 0x2;
    const SYSTEM_ALARM_ACE_TYPE: u8 = 0x3;
    const ACCESS_DENIED_OBJECT_ACE_TYPE: u8 = 0x6;
    const SYSTEM_AUDIT_OBJECT_ACE_TYPE: u8 = 0x7;
    const SYSTEM_ALARM_OBJECT_ACE_TYPE: u8 = 0x8;
    const ACCESS_DENIED_CALLBACK_ACE_TYPE: u8 = 0xA;
    const ACCESS_DENIED_CALLBACK_OBJECT_ACE_TYPE: u8 = 0xC;
    const SYSTEM_AUDIT_CALLBACK_ACE_TYPE: u8 = 0xD;
    const SYSTEM_ALARM_CALLBACK_ACE_TYPE: u8 = 0xE;
    const SYSTEM_AUDIT_CALLBACK_OBJECT_ACE_TYPE: u8 = 0xF;
    const SYSTEM_ALARM_CALLBACK_OBJECT_ACE_TYPE: u8 = 0x10;
    const SYSTEM_MANDATORY_LABEL_ACE_TYPE: u8 = 0x11;
    /// `AceFlags` bit of an entry that applies to children only.
    const INHERIT_ONLY_ACE: u8 = 0x08;

    fn unreadable(e: &io::Error) -> NotesRefusal {
        NotesRefusal::Unreadable(e.kind().to_string())
    }

    pub(super) fn open_chain(base: &Path, _home: Option<&Path>) -> Result<Option<Chain>, Failure> {
        let user = TokenUserSid::current().map_err(|e| unreadable(&e))?;
        let base_dir = match std::fs::OpenOptions::new()
            .access_mode(ACCESS)
            .share_mode(SHARE)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(base)
        {
            Ok(file) => OwnedHandle::from(file),
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(unreadable(&e).into()),
        };
        check_level(&base_dir, &user).map_err(|r| Failure::at(r, base))?;
        let app_path = base.join(APP_DIR);
        let Some(app) = open_child(&base_dir, APP_DIR).map_err(|r| Failure::at(r, &app_path))?
        else {
            return Ok(None);
        };
        check_level(&app, &user).map_err(|r| Failure::at(r, &app_path))?;
        let notes_path_asked = app_path.join(NOTES_DIR);
        let Some(notes) =
            open_child(&app, NOTES_DIR).map_err(|r| Failure::at(r, &notes_path_asked))?
        else {
            return Ok(None);
        };
        check_level(&notes, &user).map_err(|r| Failure::at(r, &notes_path_asked))?;
        let base_path = final_path(&base_dir).map_err(|e| unreadable(&e))?;
        let notes_path = final_path(&notes).map_err(|e| unreadable(&e))?;
        if remote_drive(&notes_path) {
            return Err(NotesRefusal::NotLocal.into());
        }
        let identity = identity_of(&notes).map_err(|e| unreadable(&e))?;
        Ok(Some(Chain {
            base_path,
            notes_path,
            notes,
            identity,
        }))
    }

    /// The volume serial number and the 128-bit file ID of an open directory.
    fn identity_of(handle: &OwnedHandle) -> io::Result<DirIdentity> {
        let mut info = std::mem::MaybeUninit::<FILE_ID_INFO>::zeroed();
        // SAFETY: `info` is writable memory of exactly the size passed, for the structure that
        // `FileIdInfo` fills; `handle` is open for the call.
        let ok = unsafe {
            GetFileInformationByHandleEx(
                handle.as_raw_handle() as HANDLE,
                FileIdInfo,
                info.as_mut_ptr().cast(),
                std::mem::size_of::<FILE_ID_INFO>() as u32,
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: the call succeeded and filled the structure (zeroed before anyway).
        let info = unsafe { info.assume_init() };
        Ok(DirIdentity {
            volume: info.VolumeSerialNumber,
            id: u128::from_le_bytes(info.FileId.Identifier),
        })
    }

    /// The identity of the directory `path` names, opened as itself (a link or junction in the
    /// last place is not followed, so it has an identity of its own and never equals the
    /// directory's).
    pub(super) fn identity_of_path(path: &Path) -> io::Result<DirIdentity> {
        let dir = std::fs::OpenOptions::new()
            .access_mode(ACCESS)
            .share_mode(SHARE)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path)?;
        identity_of(&OwnedHandle::from(dir))
    }

    /// `name` in `dir`, opened as itself (`FILE_OPEN_REPARSE_POINT`), a directory only.
    /// `Ok(None)` when it does not exist.
    fn open_child(dir: &OwnedHandle, name: &str) -> Result<Option<OwnedHandle>, NotesRefusal> {
        let wide: Vec<u16> = std::ffi::OsStr::new(name).encode_wide().collect();
        // The names are the two constants of this module, far below the limit.
        let bytes = u16::try_from(wide.len() * 2)
            .map_err(|_| NotesRefusal::Unreadable("name too long".into()))?;
        let object_name = UNICODE_STRING {
            Length: bytes,
            MaximumLength: bytes,
            Buffer: wide.as_ptr().cast_mut(),
        };
        let attributes = OBJECT_ATTRIBUTES {
            Length: std::mem::size_of::<OBJECT_ATTRIBUTES>() as u32,
            RootDirectory: dir.as_raw_handle() as HANDLE,
            ObjectName: &object_name,
            Attributes: OBJ_CASE_INSENSITIVE,
            SecurityDescriptor: std::ptr::null(),
            SecurityQualityOfService: std::ptr::null(),
        };
        let mut handle: HANDLE = std::ptr::null_mut();
        let mut status_block = IO_STATUS_BLOCK::default();
        // SAFETY: every pointer refers to a local that lives across the call (`handle`,
        // `attributes` with `object_name`, whose buffer `wide` outlives the call, and
        // `status_block`); `dir` is an open handle borrowed for the call; the allocation size
        // and the extended attributes are null with length 0, as documented for "none".
        let status = unsafe {
            NtCreateFile(
                &mut handle,
                ACCESS,
                &attributes,
                &mut status_block,
                std::ptr::null(),
                0,
                SHARE,
                FILE_OPEN,
                FILE_DIRECTORY_FILE | FILE_OPEN_REPARSE_POINT | FILE_SYNCHRONOUS_IO_NONALERT,
                std::ptr::null(),
                0,
            )
        };
        match status {
            s if s >= 0 => {
                // SAFETY: the call succeeded, so `handle` is a new open handle nothing else
                // owns.
                Ok(Some(unsafe { OwnedHandle::from_raw_handle(handle.cast()) }))
            }
            STATUS_OBJECT_NAME_NOT_FOUND | STATUS_OBJECT_PATH_NOT_FOUND => Ok(None),
            STATUS_NOT_A_DIRECTORY => Err(NotesRefusal::NotADirectory),
            STATUS_ACCESS_DENIED => Err(NotesRefusal::Unreadable("access denied".into())),
            s => Err(NotesRefusal::Unreadable(format!(
                "status {:#010x}",
                s as u32
            ))),
        }
    }

    /// A level must be a plain directory of this user that the broad groups cannot write.
    fn check_level(dir: &OwnedHandle, user: &TokenUserSid) -> Result<(), NotesRefusal> {
        let mut tag = std::mem::MaybeUninit::<FILE_ATTRIBUTE_TAG_INFO>::zeroed();
        // SAFETY: `tag` is writable memory of exactly the size passed, for a structure of two
        // integers that the call fills for `FileAttributeTagInfo`; `dir` is open for the call.
        let ok = unsafe {
            GetFileInformationByHandleEx(
                dir.as_raw_handle() as HANDLE,
                FileAttributeTagInfo,
                tag.as_mut_ptr().cast(),
                std::mem::size_of::<FILE_ATTRIBUTE_TAG_INFO>() as u32,
            )
        };
        if ok == 0 {
            return Err(unreadable(&io::Error::last_os_error()));
        }
        // SAFETY: the call succeeded and wrote the structure (zeroed before anyway).
        let attributes = unsafe { tag.assume_init() }.FileAttributes;
        if attributes & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(NotesRefusal::Link);
        }
        if attributes & FILE_ATTRIBUTE_DIRECTORY == 0 {
            return Err(NotesRefusal::NotADirectory);
        }
        let descriptor = Descriptor::of(dir).map_err(|e| unreadable(&e))?;
        let owner_is_user = descriptor.owner_is(user).map_err(|e| unreadable(&e))?;
        let aces = descriptor.dacl(user).map_err(|e| unreadable(&e))?;
        judge_windows(owner_is_user, aces.as_deref())
    }

    /// `GetFinalPathNameByHandleW` with normalized names and the DOS volume name, in the form
    /// `std::fs::canonicalize` returns (`\\?\C:\...`, `\\?\UNC\...`).
    fn final_path(handle: &OwnedHandle) -> io::Result<PathBuf> {
        let mut buf = vec![0u16; 512];
        loop {
            let len = u32::try_from(buf.len()).unwrap_or(u32::MAX);
            // SAFETY: `buf` is writable memory of `len` UTF-16 units, as passed; `handle` is
            // open for the call.
            let n = unsafe {
                GetFinalPathNameByHandleW(
                    handle.as_raw_handle() as HANDLE,
                    buf.as_mut_ptr(),
                    len,
                    FILE_NAME_NORMALIZED | VOLUME_NAME_DOS,
                )
            };
            if n == 0 {
                return Err(io::Error::last_os_error());
            }
            let n = n as usize;
            if n < buf.len() {
                return Ok(PathBuf::from(OsString::from_wide(&buf[..n])));
            }
            // Too small: `n` is the size needed, with the terminating NUL. A path is at most
            // 32,767 units; anything beyond is refused rather than grown without end.
            if n > 1 << 16 {
                return Err(io::Error::from(io::ErrorKind::InvalidData));
            }
            buf.resize(n, 0);
        }
    }

    /// Whether the drive of a `\\?\X:\` path is a network drive (a mapped share). A share path
    /// itself has no drive letter and is refused by its key.
    fn remote_drive(path: &Path) -> bool {
        let text = path.to_string_lossy();
        let text = text.strip_prefix(r"\\?\").unwrap_or(&text);
        let b = text.as_bytes();
        if b.len() < 3 || !b[0].is_ascii_alphabetic() || b[1] != b':' {
            return false;
        }
        let root: Vec<u16> = text[..2]
            .encode_utf16()
            .chain([u16::from(b'\\'), 0])
            .collect();
        // SAFETY: `root` is a NUL-terminated string that lives across the call.
        unsafe { GetDriveTypeW(root.as_ptr()) == DRIVE_REMOTE }
    }

    /// Memory of u64 cells holding a structure the system wrote, so its fields are aligned.
    fn read_grown(
        mut call: impl FnMut(*mut core::ffi::c_void, u32, &mut u32) -> i32,
    ) -> io::Result<Vec<u64>> {
        let mut buf: Vec<u64> = vec![0; 64];
        loop {
            let bytes = u32::try_from(buf.len() * 8).unwrap_or(u32::MAX);
            let mut needed = 0u32;
            if call(buf.as_mut_ptr().cast(), bytes, &mut needed) != 0 {
                return Ok(buf);
            }
            let error = io::Error::last_os_error();
            if needed <= bytes || needed > 1 << 20 {
                return Err(error);
            }
            buf.resize((needed as usize).div_ceil(8), 0);
        }
    }

    /// The user SID of this process's token.
    pub(super) struct TokenUserSid(Vec<u64>);

    impl TokenUserSid {
        fn current() -> io::Result<Self> {
            let mut token: HANDLE = std::ptr::null_mut();
            // SAFETY: the pseudo handle of the current process needs no closing; `token` is a
            // local out pointer.
            if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
                return Err(io::Error::last_os_error());
            }
            // SAFETY: the call succeeded, so `token` is a new open handle nothing else owns.
            let token = unsafe { OwnedHandle::from_raw_handle(token.cast()) };
            let buf = read_grown(|ptr, bytes, needed| {
                // SAFETY: `ptr` is writable memory of `bytes` bytes, as passed; `token` is open
                // for the call; `needed` is a local of the caller.
                unsafe {
                    GetTokenInformation(
                        token.as_raw_handle() as HANDLE,
                        TokenUser,
                        ptr,
                        bytes,
                        needed,
                    )
                }
            })?;
            Ok(TokenUserSid(buf))
        }

        /// The SID, a pointer into the buffer this value owns.
        fn sid(&self) -> PSID {
            // SAFETY: the buffer holds the TOKEN_USER the call wrote, aligned by its u64 cells;
            // the SID it points to lies in the same buffer, which lives as long as `self`.
            unsafe { (*self.0.as_ptr().cast::<TOKEN_USER>()).User.Sid }
        }
    }

    /// A self-relative security descriptor with the owner and the DACL of a handle.
    struct Descriptor(Vec<u64>);

    impl Descriptor {
        fn of(handle: &OwnedHandle) -> io::Result<Self> {
            read_grown(|ptr, bytes, needed| {
                // SAFETY: `ptr` is writable memory of `bytes` bytes, as passed; `handle` is open
                // with READ_CONTROL for the call; `needed` is a local of the caller.
                unsafe {
                    GetKernelObjectSecurity(
                        handle.as_raw_handle() as HANDLE,
                        OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
                        ptr,
                        bytes,
                        needed,
                    )
                }
            })
            .map(Descriptor)
        }

        fn ptr(&self) -> PSECURITY_DESCRIPTOR {
            self.0.as_ptr().cast_mut().cast()
        }

        fn owner_is(&self, user: &TokenUserSid) -> io::Result<bool> {
            let mut owner: PSID = std::ptr::null_mut();
            let mut defaulted = 0;
            // SAFETY: the descriptor in `self` is valid and outlives `owner`, a pointer into
            // it; the out pointers are locals.
            if unsafe { GetSecurityDescriptorOwner(self.ptr(), &mut owner, &mut defaulted) } == 0 {
                return Err(io::Error::last_os_error());
            }
            if owner.is_null() {
                return Ok(false);
            }
            // SAFETY: both SIDs are valid and live in buffers that outlive the call.
            Ok(unsafe { EqualSid(owner, user.sid()) } != 0)
        }

        /// The entries of the DACL; `None` when there is none or a NULL DACL (everyone may do
        /// everything).
        fn dacl(&self, user: &TokenUserSid) -> io::Result<Option<Vec<Ace>>> {
            let mut present = 0;
            let mut defaulted = 0;
            let mut dacl: *mut ACL = std::ptr::null_mut();
            // SAFETY: the descriptor in `self` is valid and outlives `dacl`, a pointer into it;
            // the out pointers are locals.
            if unsafe {
                GetSecurityDescriptorDacl(self.ptr(), &mut present, &mut dacl, &mut defaulted)
            } == 0
            {
                return Err(io::Error::last_os_error());
            }
            if present == 0 || dacl.is_null() {
                return Ok(None);
            }
            let mut size = ACL_SIZE_INFORMATION {
                AceCount: 0,
                AclBytesInUse: 0,
                AclBytesFree: 0,
            };
            // SAFETY: `dacl` is a valid ACL inside the descriptor; `size` is a local of the
            // size passed.
            if unsafe {
                GetAclInformation(
                    dacl,
                    (&mut size as *mut ACL_SIZE_INFORMATION).cast(),
                    std::mem::size_of::<ACL_SIZE_INFORMATION>() as u32,
                    AclSizeInformation,
                )
            } == 0
            {
                return Err(io::Error::last_os_error());
            }
            let mut out = Vec::new();
            for index in 0..size.AceCount {
                let mut ace: *mut core::ffi::c_void = std::ptr::null_mut();
                // SAFETY: `index` is below the ACL's entry count; `ace` is a local out pointer.
                if unsafe { GetAce(dacl, index, &mut ace) } == 0 || ace.is_null() {
                    return Err(io::Error::last_os_error());
                }
                // SAFETY: every ACE starts with an ACE_HEADER, and `ace` points at one inside
                // the ACL, which outlives this read; `read_unaligned` needs no alignment.
                let header = unsafe { std::ptr::read_unaligned(ace.cast::<ACE_HEADER>()) };
                out.push(classify(ace.cast::<u8>(), header, user));
            }
            Ok(Some(out))
        }
    }

    /// One ACE as the check sees it. Allow entries of the plain and the callback type carry
    /// their mask and SID right after the header; every other allow type (object, compound)
    /// counts as another principal, since its SID is not read here.
    fn classify(ace: *const u8, header: ACE_HEADER, user: &TokenUserSid) -> Ace {
        let denies = matches!(
            header.AceType,
            ACCESS_DENIED_ACE_TYPE
                | SYSTEM_AUDIT_ACE_TYPE
                | SYSTEM_ALARM_ACE_TYPE
                | ACCESS_DENIED_OBJECT_ACE_TYPE
                | SYSTEM_AUDIT_OBJECT_ACE_TYPE
                | SYSTEM_ALARM_OBJECT_ACE_TYPE
                | ACCESS_DENIED_CALLBACK_ACE_TYPE
                | ACCESS_DENIED_CALLBACK_OBJECT_ACE_TYPE
                | SYSTEM_AUDIT_CALLBACK_ACE_TYPE
                | SYSTEM_ALARM_CALLBACK_ACE_TYPE
                | SYSTEM_AUDIT_CALLBACK_OBJECT_ACE_TYPE
                | SYSTEM_ALARM_CALLBACK_OBJECT_ACE_TYPE
                | SYSTEM_MANDATORY_LABEL_ACE_TYPE
        );
        if denies {
            return Ace {
                allows: false,
                principal: Principal::Other,
                mask: 0,
                inherit_only: false,
            };
        }
        let inherit_only = header.AceFlags & INHERIT_ONLY_ACE != 0;
        // An allow entry too short to hold a mask is not read; it counts as write access of
        // another principal, so the level is refused rather than trusted.
        if header.AceSize < 8 {
            return Ace {
                allows: true,
                principal: Principal::Other,
                mask: u32::MAX,
                inherit_only,
            };
        }
        // The mask follows the 4-byte header in every ACE layout.
        // SAFETY: `AceSize` >= 8 was checked above, so header and mask lie inside the ACE,
        // inside the ACL that outlives this read; unaligned read.
        let mask = unsafe { std::ptr::read_unaligned(ace.add(4).cast::<u32>()) };
        let simple = matches!(
            header.AceType,
            ACCESS_ALLOWED_ACE_TYPE | ACCESS_ALLOWED_CALLBACK_ACE_TYPE
        );
        let principal = if simple && header.AceSize >= 8 + 8 {
            // SAFETY: for these two types the SID starts right after header and mask, inside
            // the ACE (`AceSize` covers it); the SID functions read it in place.
            let sid: PSID = unsafe { ace.add(8) }.cast_mut().cast();
            principal_of(sid, user)
        } else {
            Principal::Other
        };
        Ace {
            allows: true,
            principal,
            mask,
            inherit_only,
        }
    }

    /// Whose SID `sid` is, for the principals the rule names.
    fn principal_of(sid: PSID, user: &TokenUserSid) -> Principal {
        // SAFETY: both SIDs are valid and live in buffers that outlive the call.
        if unsafe { EqualSid(sid, user.sid()) } != 0 {
            return Principal::User;
        }
        for (kind, principal) in [
            (WinLocalSystemSid, Principal::System),
            (WinBuiltinAdministratorsSid, Principal::Administrators),
            (WinCreatorOwnerRightsSid, Principal::OwnerRights),
            (WinCreatorOwnerSid, Principal::CreatorOwner),
        ] {
            // SAFETY: `sid` points at a SID inside an ACE, alive for the call.
            if unsafe { IsWellKnownSid(sid, kind) } != 0 {
                return principal;
            }
        }
        Principal::Other
    }
}

#[cfg(unix)]
mod platform {
    //! The `openat` chain on Unix.

    use std::os::fd::AsFd;
    use std::path::{Path, PathBuf};

    use rustix::fd::{BorrowedFd, OwnedFd};
    use rustix::fs::{AtFlags, FileType, Mode, OFlags};
    use rustix::io::Errno;

    use super::{judge_unix, Chain, DirIdentity, Failure, NotesRefusal, APP_DIR, NOTES_DIR};
    use crate::roots::{key, within};

    /// The handle of an opened level.
    pub type Handle = OwnedFd;

    /// Read only, a directory, never a link, closed on exec (as the sync root's handles).
    fn flags() -> OFlags {
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC
    }

    /// `name` opened relative to `at` with [`flags`]: missing is `Ok(None)`, a link or a file
    /// in its place a refusal.
    fn open_level<P: rustix::path::Arg + Copy>(
        at: BorrowedFd<'_>,
        name: P,
    ) -> Result<Option<OwnedFd>, NotesRefusal> {
        match rustix::fs::openat(at, name, flags(), Mode::empty()) {
            Ok(fd) => Ok(Some(fd)),
            Err(Errno::NOENT) => Ok(None),
            // `ELOOP` on macOS, `EMLINK` on FreeBSD for a link opened with O_NOFOLLOW.
            Err(Errno::LOOP | Errno::MLINK) => Err(NotesRefusal::Link),
            // Linux answers `ENOTDIR` for a link as well when O_DIRECTORY is set (measured in
            // WSL 2); the entry itself tells which it is. Both are refusals either way.
            Err(Errno::NOTDIR) => {
                let link = rustix::fs::statat(at, name, AtFlags::SYMLINK_NOFOLLOW).is_ok_and(|s| {
                    #[allow(clippy::unnecessary_cast)]
                    let mode = s.st_mode as u32;
                    FileType::from_raw_mode(mode as _) == FileType::Symlink
                });
                Err(if link {
                    NotesRefusal::Link
                } else {
                    NotesRefusal::NotADirectory
                })
            }
            Err(e) => Err(NotesRefusal::Unreadable(e.to_string())),
        }
    }

    fn unreadable(e: impl std::fmt::Display) -> NotesRefusal {
        NotesRefusal::Unreadable(e.to_string())
    }

    pub(super) fn open_chain(base: &Path, home: Option<&Path>) -> Result<Option<Chain>, Failure> {
        // SAFETY: geteuid has no arguments and cannot fail.
        let euid = unsafe { libc::geteuid() };
        let Some(base_fd) = open_level(rustix::fs::CWD, base).map_err(|r| Failure::at(r, base))?
        else {
            return Ok(None);
        };
        check_level(&base_fd, euid).map_err(|r| Failure::at(r, base))?;
        let base_path = std::fs::canonicalize(base).map_err(unreadable)?;
        // The canonical path must name the directory that was opened and checked.
        let opened_stat = rustix::fs::fstat(&base_fd).map_err(unreadable)?;
        let named_stat = rustix::fs::stat(&base_path).map_err(unreadable)?;
        if (opened_stat.st_dev, opened_stat.st_ino) != (named_stat.st_dev, named_stat.st_ino) {
            return Err(NotesRefusal::NotCanonical.into());
        }
        let home = match home {
            Some(h) => h.to_path_buf(),
            None => passwd_home(euid).ok_or(NotesRefusal::OutsideHome)?,
        };
        let home = std::fs::canonicalize(&home).map_err(|_| NotesRefusal::OutsideHome)?;
        if !within(&key(&base_path), &key(&home)) {
            return Err(NotesRefusal::OutsideHome.into());
        }
        let app_path = base.join(APP_DIR);
        let Some(app) =
            open_level(base_fd.as_fd(), APP_DIR).map_err(|r| Failure::at(r, &app_path))?
        else {
            return Ok(None);
        };
        check_level(&app, euid).map_err(|r| Failure::at(r, &app_path))?;
        let asked = app_path.join(NOTES_DIR);
        let Some(notes) = open_level(app.as_fd(), NOTES_DIR).map_err(|r| Failure::at(r, &asked))?
        else {
            return Ok(None);
        };
        check_level(&notes, euid).map_err(|r| Failure::at(r, &asked))?;
        if remote_volume(&notes)? {
            return Err(NotesRefusal::NotLocal.into());
        }
        let notes_path = base_path.join(APP_DIR).join(NOTES_DIR);
        let identity = identity_of(&notes).map_err(unreadable)?;
        Ok(Some(Chain {
            base_path,
            notes_path,
            notes,
            identity,
        }))
    }

    /// Device and inode of an open directory.
    #[allow(clippy::unnecessary_cast)]
    fn identity_of(fd: &OwnedFd) -> Result<DirIdentity, Errno> {
        let stat = rustix::fs::fstat(fd)?;
        // The field types differ between targets.
        Ok(DirIdentity {
            volume: stat.st_dev as u64,
            id: stat.st_ino as u128,
        })
    }

    /// The identity of the directory `path` names, opened as itself (a link in the last place
    /// is not followed).
    pub(super) fn identity_of_path(path: &Path) -> Result<DirIdentity, Errno> {
        let fd = rustix::fs::openat(rustix::fs::CWD, path, flags(), Mode::empty())?;
        identity_of(&fd)
    }

    /// A level must belong to the effective user and be writable by nobody else.
    #[allow(clippy::unnecessary_cast)]
    fn check_level(fd: &OwnedFd, euid: libc::uid_t) -> Result<(), NotesRefusal> {
        let stat = rustix::fs::fstat(fd).map_err(unreadable)?;
        // The field types differ between targets; the casts are those std's `MetadataExt`
        // makes.
        judge_unix(stat.st_uid as u32, euid as u32, stat.st_mode as u32)
    }

    /// The home folder of `uid` from the user database (`getpwuid_r`), not from `HOME`.
    fn passwd_home(uid: libc::uid_t) -> Option<PathBuf> {
        use std::os::unix::ffi::OsStrExt;
        let mut buf: Vec<libc::c_char> = vec![0; 1024];
        loop {
            let mut entry = std::mem::MaybeUninit::<libc::passwd>::zeroed();
            let mut result: *mut libc::passwd = std::ptr::null_mut();
            // SAFETY: `entry` and `result` are locals; `buf` is writable memory of the length
            // passed, which the call fills with the strings `entry` points to.
            let rc = unsafe {
                libc::getpwuid_r(
                    uid,
                    entry.as_mut_ptr(),
                    buf.as_mut_ptr(),
                    buf.len(),
                    &mut result,
                )
            };
            if rc == libc::ERANGE && buf.len() < 1 << 20 {
                buf.resize(buf.len() * 4, 0);
                continue;
            }
            if rc != 0 || result.is_null() {
                return None;
            }
            // SAFETY: the call succeeded and found the entry, so `entry` is filled and its
            // `pw_dir` is null or a NUL-terminated string inside `buf`, which is still alive.
            let dir = unsafe { entry.assume_init() }.pw_dir;
            if dir.is_null() {
                return None;
            }
            // SAFETY: as above; the bytes are copied before `buf` goes.
            let bytes = unsafe { std::ffi::CStr::from_ptr(dir) }.to_bytes();
            if bytes.is_empty() {
                return None;
            }
            return Some(PathBuf::from(std::ffi::OsStr::from_bytes(bytes)));
        }
    }

    /// Whether the volume of `fd` is a network file system (Linux: the `statfs` magic; macOS:
    /// no `MNT_LOCAL` flag). Other systems are not checked.
    #[cfg(target_os = "linux")]
    fn remote_volume(fd: &OwnedFd) -> Result<bool, NotesRefusal> {
        use std::os::fd::AsRawFd;
        let mut info = std::mem::MaybeUninit::<libc::statfs>::zeroed();
        // SAFETY: the descriptor is open for the call, and `info` points to writable memory of
        // the size of `struct statfs`, which the call fills on success.
        if unsafe { libc::fstatfs(fd.as_fd().as_raw_fd(), info.as_mut_ptr()) } != 0 {
            return Err(unreadable(std::io::Error::last_os_error()));
        }
        // SAFETY: `fstatfs` returned 0, so it wrote the whole struct; zeroed before anyway.
        let info = unsafe { info.assume_init() };
        // `f_type` is `__fsword_t`, 64 bits on x86_64 and 32 bits on some other targets; the
        // magics are compared in their unsigned 32-bit form.
        #[allow(clippy::unnecessary_cast)]
        let magic = (info.f_type as i64) & 0xffff_ffff;
        Ok(super::REMOTE_MAGICS.contains(&magic))
    }

    #[cfg(target_vendor = "apple")]
    fn remote_volume(fd: &OwnedFd) -> Result<bool, NotesRefusal> {
        use std::os::fd::AsRawFd;
        let mut info = std::mem::MaybeUninit::<libc::statfs>::zeroed();
        // SAFETY: the descriptor is open for the call, and `info` points to writable memory of
        // the size of `struct statfs`, which the call fills on success.
        if unsafe { libc::fstatfs(fd.as_fd().as_raw_fd(), info.as_mut_ptr()) } != 0 {
            return Err(unreadable(std::io::Error::last_os_error()));
        }
        // SAFETY: `fstatfs` returned 0, so it wrote the whole struct; zeroed before anyway.
        let info = unsafe { info.assume_init() };
        #[allow(clippy::unnecessary_cast)]
        let local = (info.f_flags as u64) & (libc::MNT_LOCAL as u64) != 0;
        Ok(!local)
    }

    #[cfg(not(any(target_os = "linux", target_vendor = "apple")))]
    fn remote_volume(_fd: &OwnedFd) -> Result<bool, NotesRefusal> {
        Ok(false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const WORLD_READ: u32 = 0x0012_00a9; // FILE_GENERIC_READ | FILE_EXECUTE

    fn ace(allows: bool, principal: Principal, mask: u32) -> Ace {
        Ace {
            allows,
            principal,
            mask,
            inherit_only: false,
        }
    }

    const FULL: u32 = 0x001f_01ff;

    #[test]
    fn the_windows_rule_wants_the_user_as_owner_and_a_write_allow_list() {
        let user_full = ace(true, Principal::User, FULL);
        let users_read = ace(true, Principal::Other, WORLD_READ);
        assert_eq!(judge_windows(true, Some(&[user_full, users_read])), Ok(()));
        assert_eq!(
            judge_windows(false, Some(&[user_full])),
            Err(NotesRefusal::ForeignOwner)
        );
        // No DACL grants everyone everything.
        assert_eq!(judge_windows(true, None), Err(NotesRefusal::OpenToOthers));
        // Each write right alone, from another principal, is too open.
        for bit in [
            0x2,
            0x4,
            0x10,
            0x40,
            0x100,
            0x1_0000,
            0x4_0000,
            0x8_0000,
            0x1000_0000,
            0x4000_0000,
        ] {
            assert_eq!(
                judge_windows(
                    true,
                    Some(&[user_full, ace(true, Principal::Other, WORLD_READ | bit)])
                ),
                Err(NotesRefusal::OpenToOthers),
                "{bit:#x}"
            );
        }
        // A deny entry neither grants nor takes back.
        assert_eq!(
            judge_windows(
                true,
                Some(&[
                    ace(false, Principal::Other, 0),
                    ace(true, Principal::Other, FULL)
                ])
            ),
            Err(NotesRefusal::OpenToOthers)
        );
    }

    /// N-2 of the security review: a named group other than the three broad ones (`INTERACTIVE`)
    /// and another account both count as "others" when they may write.
    #[test]
    fn interactive_and_a_foreign_user_with_write_access_open_the_level() {
        let user_full = ace(true, Principal::User, FULL);
        // Both are `Principal::Other`: the SID is neither the token's user nor one of the four
        // named principals.
        let interactive_modify = ace(true, Principal::Other, 0x001f_01bf);
        let foreign_user_write = ace(true, Principal::Other, 0x0000_0002);
        for open in [interactive_modify, foreign_user_write] {
            assert_eq!(
                judge_windows(true, Some(&[user_full, open])),
                Err(NotesRefusal::OpenToOthers)
            );
        }
        // Read access for them stays fine.
        assert_eq!(
            judge_windows(
                true,
                Some(&[user_full, ace(true, Principal::Other, WORLD_READ)])
            ),
            Ok(())
        );
    }

    #[test]
    fn only_the_named_principals_may_write_and_creator_owner_only_as_inherit_only() {
        for principal in [
            Principal::User,
            Principal::System,
            Principal::Administrators,
            Principal::OwnerRights,
        ] {
            assert_eq!(
                judge_windows(true, Some(&[ace(true, principal, FULL)])),
                Ok(()),
                "{principal:?}"
            );
        }
        let creator = ace(true, Principal::CreatorOwner, FULL);
        assert_eq!(
            judge_windows(true, Some(&[creator])),
            Err(NotesRefusal::OpenToOthers),
            "CREATOR OWNER on the level itself"
        );
        let inherit_only = Ace {
            inherit_only: true,
            ..creator
        };
        assert_eq!(judge_windows(true, Some(&[inherit_only])), Ok(()));
    }

    #[test]
    fn the_unix_rule_wants_the_user_as_owner_and_no_group_or_other_write() {
        assert_eq!(judge_unix(1000, 1000, 0o040_700), Ok(()));
        assert_eq!(judge_unix(1000, 1000, 0o040_755), Ok(()));
        assert_eq!(
            judge_unix(0, 1000, 0o040_700),
            Err(NotesRefusal::ForeignOwner)
        );
        for mode in [0o040_770, 0o040_707, 0o040_777, 0o041_777, 0o040_720] {
            assert_eq!(
                judge_unix(1000, 1000, mode),
                Err(NotesRefusal::OpenToOthers),
                "{mode:o}"
            );
        }
    }

    #[test]
    fn only_drive_letter_or_absolute_keys_are_local() {
        if cfg!(windows) {
            assert!(local_key(
                r"c:\users\x\appdata\local\com.feoren.hangar\notes"
            ));
            assert!(!local_key(r"\\srv\share\com.feoren.hangar\notes"));
            assert!(!local_key(r"\\.\c:\x"));
            assert!(!local_key(r"\\?\globalroot\device\x"));
            assert!(!local_key("c:"));
        } else {
            assert!(local_key("/home/x/.local/share/com.feoren.hangar/notes"));
            assert!(!local_key("home/x"));
        }
    }
}
