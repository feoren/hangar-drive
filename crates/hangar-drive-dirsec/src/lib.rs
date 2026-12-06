//! Whether a folder, opened as a handle, may be trusted as this user's own (security review of
//! step 4): a plain folder (no link, junction or other reparse point), owned by this user, and
//! writable by nobody else.
//!
//! - **Windows:** the owner is the token's user, and the DACL is an allow list for write rights:
//!   only the token's user, `SYSTEM`, `Administrators`, `OWNER RIGHTS` and, inherit-only,
//!   `CREATOR OWNER` may hold one (an entry for children counts too, so a folder made in it later
//!   is covered). Any other principal with a write right, `FILE_ADD_FILE` and `FILE_DELETE_CHILD`
//!   included, makes the folder [`DirRefusal::OpenToOthers`]. No DACL grants everyone everything;
//!   deny entries are not credited.
//! - **Unix:** `st_uid` is the effective user, and neither the group nor others may write.
//!
//! Every check runs on a handle the caller opened without following a link, never on a path, so
//! what is judged is what the caller then uses. Nothing here changes a folder.
//!
//! Users: the levels of Hangar's notes folder (ADR 0003, section 5, `hangar-drive-sync`) and
//! Drive's own folder in the local data, which holds the local contract's files and the web
//! view's cache (`hangar-drive-local`).

#![warn(missing_docs)]
#![deny(unsafe_code)]

pub use imp::{check_dir, check_owned_dir, CurrentUser};

/// Why a folder is not trusted.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum DirRefusal {
    /// A link, a junction or another reparse point.
    #[error("the folder is a link")]
    Link,
    /// Not a directory.
    #[error("the path is not a folder")]
    NotADirectory,
    /// It belongs to another user.
    #[error("the folder belongs to someone else")]
    ForeignOwner,
    /// Other users may write to it.
    #[error("other users may change the folder")]
    OpenToOthers,
    /// Its attributes or rights could not be read.
    #[error("the folder cannot be read: {0}")]
    Unreadable(String),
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
/// a write right on a folder, and everyone else.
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
    /// the folder itself, so it is only expected with `inherit_only`.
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
    /// It applies to children only (`INHERIT_ONLY_ACE`), not to the folder itself.
    inherit_only: bool,
}

/// The Windows rule (module docs) on the owner and the DACL; `None` is no DACL at all.
#[cfg_attr(not(windows), allow(dead_code))]
fn judge_windows(owner_is_user: bool, dacl: Option<&[Ace]>) -> Result<(), DirRefusal> {
    if !owner_is_user {
        return Err(DirRefusal::ForeignOwner);
    }
    let Some(aces) = dacl else {
        return Err(DirRefusal::OpenToOthers);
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
        return Err(DirRefusal::OpenToOthers);
    }
    Ok(())
}

/// The Unix rule (module docs): owned by the effective user, writable by neither the group nor
/// others.
#[cfg_attr(not(unix), allow(dead_code))]
fn judge_unix(uid: u32, euid: u32, mode: u32) -> Result<(), DirRefusal> {
    if uid != euid {
        return Err(DirRefusal::ForeignOwner);
    }
    if mode & 0o022 != 0 {
        return Err(DirRefusal::OpenToOthers);
    }
    Ok(())
}

#[cfg(windows)]
#[allow(unsafe_code)]
mod imp {
    //! The Windows side. All unsafe code of the crate is here, each call with its `SAFETY` note.

    use std::io;
    use std::os::windows::io::{AsRawHandle, BorrowedHandle, FromRawHandle, OwnedHandle};

    use windows_sys::Win32::Foundation::HANDLE;
    use windows_sys::Win32::Security::{
        AclSizeInformation, EqualSid, GetAce, GetAclInformation, GetKernelObjectSecurity,
        GetSecurityDescriptorDacl, GetSecurityDescriptorOwner, GetTokenInformation, IsWellKnownSid,
        TokenUser, WinBuiltinAdministratorsSid, WinCreatorOwnerRightsSid, WinCreatorOwnerSid,
        WinLocalSystemSid, ACE_HEADER, ACL, ACL_SIZE_INFORMATION, DACL_SECURITY_INFORMATION,
        OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID, TOKEN_QUERY, TOKEN_USER,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        FileAttributeTagInfo, GetFileInformationByHandleEx, FILE_ATTRIBUTE_DIRECTORY,
        FILE_ATTRIBUTE_REPARSE_POINT, FILE_ATTRIBUTE_TAG_INFO,
    };
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    use super::{judge_windows, Ace, DirRefusal, Principal};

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

    fn unreadable(e: &io::Error) -> DirRefusal {
        DirRefusal::Unreadable(e.kind().to_string())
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

    /// The user SID of this process's token, read once and used for every folder checked.
    pub struct CurrentUser(Vec<u64>);

    impl std::fmt::Debug for CurrentUser {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.debug_struct("CurrentUser").finish_non_exhaustive()
        }
    }

    impl CurrentUser {
        /// The user of this process's token.
        pub fn current() -> Result<Self, DirRefusal> {
            let mut token: HANDLE = std::ptr::null_mut();
            // SAFETY: the pseudo handle of the current process needs no closing; `token` is a
            // local out pointer.
            if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
                return Err(unreadable(&io::Error::last_os_error()));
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
            })
            .map_err(|e| unreadable(&e))?;
            Ok(CurrentUser(buf))
        }

        /// The SID, a pointer into the buffer this value owns.
        fn sid(&self) -> PSID {
            // SAFETY: the buffer holds the TOKEN_USER the call wrote, aligned by its u64 cells;
            // the SID it points to lies in the same buffer, which lives as long as `self`.
            unsafe { (*self.0.as_ptr().cast::<TOKEN_USER>()).User.Sid }
        }
    }

    /// A plain directory owned by `user`; its DACL is not judged. For a folder whose DACL the
    /// caller replaces right after, on the same handle. The handle needs `FILE_READ_ATTRIBUTES`
    /// and `READ_CONTROL`.
    pub fn check_owned_dir(dir: BorrowedHandle<'_>, user: &CurrentUser) -> Result<(), DirRefusal> {
        plain_dir(dir)?;
        let descriptor = Descriptor::of(dir).map_err(|e| unreadable(&e))?;
        if descriptor.owner_is(user).map_err(|e| unreadable(&e))? {
            Ok(())
        } else {
            Err(DirRefusal::ForeignOwner)
        }
    }

    /// A plain directory owned by `user` that nobody else may write to (module docs). The handle
    /// needs `FILE_READ_ATTRIBUTES` and `READ_CONTROL`.
    pub fn check_dir(dir: BorrowedHandle<'_>, user: &CurrentUser) -> Result<(), DirRefusal> {
        plain_dir(dir)?;
        let descriptor = Descriptor::of(dir).map_err(|e| unreadable(&e))?;
        let owner_is_user = descriptor.owner_is(user).map_err(|e| unreadable(&e))?;
        let aces = descriptor.dacl(user).map_err(|e| unreadable(&e))?;
        judge_windows(owner_is_user, aces.as_deref())
    }

    /// No reparse point, and a directory.
    fn plain_dir(dir: BorrowedHandle<'_>) -> Result<(), DirRefusal> {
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
            return Err(DirRefusal::Link);
        }
        if attributes & FILE_ATTRIBUTE_DIRECTORY == 0 {
            return Err(DirRefusal::NotADirectory);
        }
        Ok(())
    }

    /// A self-relative security descriptor with the owner and the DACL of a handle.
    struct Descriptor(Vec<u64>);

    impl Descriptor {
        fn of(handle: BorrowedHandle<'_>) -> io::Result<Self> {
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

        fn owner_is(&self, user: &CurrentUser) -> io::Result<bool> {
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
        fn dacl(&self, user: &CurrentUser) -> io::Result<Option<Vec<Ace>>> {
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
    fn classify(ace: *const u8, header: ACE_HEADER, user: &CurrentUser) -> Ace {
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
        // another principal, so the folder is refused rather than trusted.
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
    fn principal_of(sid: PSID, user: &CurrentUser) -> Principal {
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
#[allow(unsafe_code)]
mod imp {
    //! The Unix side: `fstat` on the descriptor the caller opened.

    use std::os::fd::{AsRawFd, BorrowedFd};

    use super::{judge_unix, DirRefusal};

    /// The effective user of this process.
    #[derive(Debug, Clone, Copy)]
    pub struct CurrentUser(libc::uid_t);

    impl CurrentUser {
        /// The effective user of this process.
        pub fn current() -> Result<Self, DirRefusal> {
            // SAFETY: geteuid takes no arguments, cannot fail and only reads the credentials of
            // the calling process.
            Ok(CurrentUser(unsafe { libc::geteuid() }))
        }
    }

    /// `(st_uid, st_mode)` of the open descriptor.
    #[allow(clippy::unnecessary_cast)]
    fn owner_and_mode(dir: BorrowedFd<'_>) -> Result<(u32, u32), DirRefusal> {
        let mut stat = std::mem::MaybeUninit::<libc::stat>::zeroed();
        // SAFETY: the descriptor is open for the call, and `stat` points to writable memory of
        // the size of `struct stat`, which the call fills on success.
        if unsafe { libc::fstat(dir.as_raw_fd(), stat.as_mut_ptr()) } != 0 {
            return Err(DirRefusal::Unreadable(
                std::io::Error::last_os_error().kind().to_string(),
            ));
        }
        // SAFETY: `fstat` returned 0, so it wrote the whole struct; zeroed before anyway.
        let stat = unsafe { stat.assume_init() };
        // The field types differ between targets; the casts are those std's `MetadataExt` makes.
        let mode = stat.st_mode as u32;
        if mode & (libc::S_IFMT as u32) != libc::S_IFDIR as u32 {
            return Err(DirRefusal::NotADirectory);
        }
        Ok((stat.st_uid as u32, mode))
    }

    /// A directory owned by `user`; its mode is not judged. The caller opened it with
    /// `O_NOFOLLOW`, so it is no link.
    #[allow(clippy::unnecessary_cast)]
    pub fn check_owned_dir(dir: BorrowedFd<'_>, user: &CurrentUser) -> Result<(), DirRefusal> {
        let (uid, _) = owner_and_mode(dir)?;
        judge_unix(uid, user.0 as u32, 0)
    }

    /// A directory owned by `user` that neither the group nor others may write to. The caller
    /// opened it with `O_NOFOLLOW`, so it is no link.
    #[allow(clippy::unnecessary_cast)]
    pub fn check_dir(dir: BorrowedFd<'_>, user: &CurrentUser) -> Result<(), DirRefusal> {
        let (uid, mode) = owner_and_mode(dir)?;
        judge_unix(uid, user.0 as u32, mode)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const WORLD_READ: u32 = 0x0012_00a9; // FILE_GENERIC_READ | FILE_EXECUTE
    const FULL: u32 = 0x001f_01ff;

    fn ace(allows: bool, principal: Principal, mask: u32) -> Ace {
        Ace {
            allows,
            principal,
            mask,
            inherit_only: false,
        }
    }

    #[test]
    fn the_windows_rule_wants_the_user_as_owner_and_a_write_allow_list() {
        let user_full = ace(true, Principal::User, FULL);
        let users_read = ace(true, Principal::Other, WORLD_READ);
        assert_eq!(judge_windows(true, Some(&[user_full, users_read])), Ok(()));
        assert_eq!(
            judge_windows(false, Some(&[user_full])),
            Err(DirRefusal::ForeignOwner)
        );
        // No DACL grants everyone everything.
        assert_eq!(judge_windows(true, None), Err(DirRefusal::OpenToOthers));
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
                Err(DirRefusal::OpenToOthers),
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
            Err(DirRefusal::OpenToOthers)
        );
    }

    /// N-2 of the security review: a named group other than the three broad ones (`INTERACTIVE`)
    /// and another account both count as "others" when they may write.
    #[test]
    fn interactive_and_a_foreign_user_with_write_access_open_the_folder() {
        let user_full = ace(true, Principal::User, FULL);
        // Both are `Principal::Other`: the SID is neither the token's user nor one of the four
        // named principals.
        let interactive_modify = ace(true, Principal::Other, 0x001f_01bf);
        let foreign_user_write = ace(true, Principal::Other, 0x0000_0002);
        for open in [interactive_modify, foreign_user_write] {
            assert_eq!(
                judge_windows(true, Some(&[user_full, open])),
                Err(DirRefusal::OpenToOthers)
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
            Err(DirRefusal::OpenToOthers),
            "CREATOR OWNER on the folder itself"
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
            Err(DirRefusal::ForeignOwner)
        );
        for mode in [0o040_770, 0o040_707, 0o040_777, 0o041_777, 0o040_720] {
            assert_eq!(
                judge_unix(1000, 1000, mode),
                Err(DirRefusal::OpenToOthers),
                "{mode:o}"
            );
        }
    }
}
