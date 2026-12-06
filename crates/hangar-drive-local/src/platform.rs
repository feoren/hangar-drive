//! What differs between the platforms (threat model of ADR 0003): whether the process runs
//! elevated, an owner-only file for `endpoint.json`, its private folder, and the listening socket.
//!
//! - **Windows:** the file gets a protected DACL for SYSTEM and the user only plus the mandatory
//!   label `S:(ML;;NWNRNX;;;ME)`, so a process below medium integrity (a sandboxed browser
//!   renderer) may neither read nor write it although the DACL grants the user full access. A
//!   rename within the volume keeps the descriptor, so the atomic write's temporary file passes it
//!   on. The socket gets `SO_EXCLUSIVEADDRUSE` before `bind`. Elevated means `TokenElevation`.
//!   Ported from Hangar Note's `winsec.rs` (MIT, same owner).
//! - **Unix:** the file is created with mode 0600 and `O_NOFOLLOW`, in a folder of mode 0700.
//!   Elevated means effective UID 0.
//! - **The folder** is opened as a handle (Windows `FILE_FLAG_OPEN_REPARSE_POINT`, Unix
//!   `O_NOFOLLOW | O_DIRECTORY`), must be a plain folder owned by the user (Windows: the owner is
//!   the token's user; Unix: `st_uid` is the effective user), and everything done to it is done
//!   on that handle (`SetSecurityInfo`, `fchmod`), never again by path: a link or a folder of
//!   someone else swapped in after the check receives nothing. [`prepare_private_dir`] also
//!   narrows its rights; [`prepare_shared_dir`] only checks, for a folder that also holds other
//!   things (see there).

use std::fs::File;
use std::io;
use std::net::TcpListener;
use std::path::Path;

pub(crate) use imp::{
    bind_loopback, create_owner_only, is_elevated, prepare_private_dir, prepare_shared_dir,
};

#[cfg(windows)]
#[allow(unsafe_code)]
mod imp {
    use super::*;

    use std::ffi::OsStr;
    use std::net::{Ipv4Addr, SocketAddr};
    use std::os::windows::ffi::OsStrExt as _;
    use std::os::windows::fs::OpenOptionsExt as _;
    use std::os::windows::io::{AsRawHandle as _, AsRawSocket, FromRawHandle as _};

    use windows_sys::Win32::Foundation::{
        CloseHandle, LocalFree, GENERIC_READ, GENERIC_WRITE, HANDLE, INVALID_HANDLE_VALUE,
    };
    use windows_sys::Win32::Networking::WinSock::{
        setsockopt, SOCKET_ERROR, SOL_SOCKET, SO_EXCLUSIVEADDRUSE,
    };
    use windows_sys::Win32::Security::Authorization::{
        ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
        SDDL_REVISION_1,
    };
    use windows_sys::Win32::Security::{
        GetTokenInformation, TokenElevation, TokenUser, PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES,
        TOKEN_ELEVATION, TOKEN_QUERY, TOKEN_USER,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, CREATE_NEW, FILE_ATTRIBUTE_NORMAL, FILE_FLAG_OPEN_REPARSE_POINT,
    };
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    fn wide(text: &OsStr) -> Vec<u16> {
        text.encode_wide().chain(std::iter::once(0)).collect()
    }

    /// Closes a handle when dropped.
    struct Handle(HANDLE);

    impl Drop for Handle {
        fn drop(&mut self) {
            // SAFETY: the handle came from a successful OpenProcessToken and is closed only here.
            unsafe { CloseHandle(self.0) };
        }
    }

    /// Frees memory the system allocated with `LocalAlloc` when dropped.
    struct Local(*mut core::ffi::c_void);

    impl Drop for Local {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: the pointer came from a system call documented to allocate it with
                // LocalAlloc, and it is freed only here.
                unsafe { LocalFree(self.0) };
            }
        }
    }

    fn process_token() -> io::Result<Handle> {
        let mut token: HANDLE = std::ptr::null_mut();
        // SAFETY: GetCurrentProcess returns a pseudo handle that needs no closing; `token` is a
        // valid out pointer.
        if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Handle(token))
    }

    /// Whether this process runs with an elevated (administrator) token.
    pub(crate) fn is_elevated() -> io::Result<bool> {
        let token = process_token()?;
        let mut elevation = TOKEN_ELEVATION { TokenIsElevated: 0 };
        let mut returned = 0u32;
        let size = u32::try_from(std::mem::size_of::<TOKEN_ELEVATION>()).unwrap_or(u32::MAX);
        // SAFETY: `elevation` is a valid, writable TOKEN_ELEVATION of `size` bytes and outlives
        // the call; `returned` is a valid out pointer.
        let ok = unsafe {
            GetTokenInformation(
                token.0,
                TokenElevation,
                (&mut elevation as *mut TOKEN_ELEVATION).cast(),
                size,
                &mut returned,
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(elevation.TokenIsElevated != 0)
    }

    /// The SID of the user this process runs as, in its string form (`S-1-5-21-...`).
    pub(crate) fn current_user_sid() -> io::Result<String> {
        let token = process_token()?;
        let mut needed = 0u32;
        // SAFETY: asking for the size only, with no buffer; fails with ERROR_INSUFFICIENT_BUFFER.
        unsafe { GetTokenInformation(token.0, TokenUser, std::ptr::null_mut(), 0, &mut needed) };
        if needed == 0 {
            return Err(io::Error::last_os_error());
        }
        // u64 elements keep the buffer aligned for TOKEN_USER, which holds a pointer.
        let mut buffer = vec![0u64; (needed as usize).div_ceil(8)];
        // SAFETY: the buffer holds at least `needed` bytes and lives until the SID is converted.
        let ok = unsafe {
            GetTokenInformation(
                token.0,
                TokenUser,
                buffer.as_mut_ptr().cast(),
                needed,
                &mut needed,
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: GetTokenInformation(TokenUser) filled the aligned buffer with a TOKEN_USER.
        let user = unsafe { &*buffer.as_ptr().cast::<TOKEN_USER>() };
        let mut text: *mut u16 = std::ptr::null_mut();
        // SAFETY: the SID points into `buffer`, which is still alive; `text` is a valid out
        // pointer.
        if unsafe { ConvertSidToStringSidW(user.User.Sid, &mut text) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let text = Local(text.cast());
        // SAFETY: the system returned a NUL-terminated UTF-16 string, freed only by `text`.
        let units = unsafe {
            let start = text.0.cast::<u16>();
            let len = (0..).take_while(|&i| *start.add(i) != 0).count();
            std::slice::from_raw_parts(start, len)
        };
        Ok(String::from_utf16_lossy(units))
    }

    /// The mandatory label of an owner-only file: medium integrity, no read, write or execute up.
    pub(crate) const OWNER_ONLY_LABEL: &str = "S:(ML;;NWNRNX;;;ME)";

    /// The descriptor of an owner-only file: protected, full access for SYSTEM and `sid`, and the
    /// medium integrity label.
    pub(crate) fn owner_only_sddl(sid: &str) -> String {
        format!("D:P(A;;FA;;;SY)(A;;FA;;;{sid}){OWNER_ONLY_LABEL}")
    }

    /// Creates `path` (it must not exist, and a link there is not followed) for writing with the
    /// owner-only descriptor.
    pub(crate) fn create_owner_only(path: &Path) -> io::Result<File> {
        let sddl = wide(OsStr::new(&owner_only_sddl(&current_user_sid()?)));
        let mut descriptor: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
        // SAFETY: `sddl` is NUL-terminated and outlives the call; `descriptor` is a valid out
        // pointer.
        let ok = unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                sddl.as_ptr(),
                SDDL_REVISION_1,
                &mut descriptor,
                std::ptr::null_mut(),
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        let descriptor = Local(descriptor);
        let attributes = SECURITY_ATTRIBUTES {
            nLength: u32::try_from(std::mem::size_of::<SECURITY_ATTRIBUTES>()).unwrap_or(u32::MAX),
            lpSecurityDescriptor: descriptor.0,
            bInheritHandle: 0,
        };
        let name = wide(path.as_os_str());
        // SAFETY: `name` is NUL-terminated, `attributes` and the descriptor it points to outlive
        // the call. Share mode 0: nobody else opens the file while it is written. CREATE_NEW
        // fails on any existing entry, a reparse point included.
        let handle = unsafe {
            CreateFileW(
                name.as_ptr(),
                GENERIC_READ | GENERIC_WRITE,
                0,
                &attributes,
                CREATE_NEW,
                FILE_ATTRIBUTE_NORMAL | FILE_FLAG_OPEN_REPARSE_POINT,
                std::ptr::null_mut(),
            )
        };
        if handle == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: CreateFileW returned a valid file handle that nothing else owns.
        Ok(unsafe { File::from_raw_handle(handle) })
    }

    /// The descriptor of the private folder: protected, inherited by what it holds, full access
    /// for SYSTEM and `sid` only.
    pub(crate) fn private_dir_sddl(sid: &str) -> String {
        format!("D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;{sid})")
    }

    /// The string form of a SID.
    fn sid_string(sid: windows_sys::Win32::Security::PSID) -> io::Result<String> {
        let mut text: *mut u16 = std::ptr::null_mut();
        // SAFETY: the SID is valid for the call; `text` is a valid out pointer.
        if unsafe { ConvertSidToStringSidW(sid, &mut text) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let text = Local(text.cast());
        // SAFETY: the system returned a NUL-terminated UTF-16 string, freed only by `text`.
        let units = unsafe {
            let start = text.0.cast::<u16>();
            let len = (0..).take_while(|&i| *start.add(i) != 0).count();
            std::slice::from_raw_parts(start, len)
        };
        Ok(String::from_utf16_lossy(units))
    }

    /// Opens `dir` as itself (a link or junction in its place is opened as the link, not
    /// followed) with `access`, and checks that it is a plain folder owned by the user. Every
    /// later step uses this handle, so what is checked is what is changed.
    fn open_user_dir(dir: &Path, access: u32) -> io::Result<File> {
        use windows_sys::Win32::Security::Authorization::{GetSecurityInfo, SE_FILE_OBJECT};
        use windows_sys::Win32::Security::OWNER_SECURITY_INFORMATION;
        use windows_sys::Win32::Storage::FileSystem::{
            FileAttributeTagInfo, GetFileInformationByHandleEx, FILE_ATTRIBUTE_DIRECTORY,
            FILE_ATTRIBUTE_REPARSE_POINT, FILE_ATTRIBUTE_TAG_INFO, FILE_FLAG_BACKUP_SEMANTICS,
            FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
            READ_CONTROL,
        };
        let not_plain = || {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "the data folder is not a plain folder",
            )
        };
        std::fs::create_dir_all(dir)?;
        let handle = std::fs::OpenOptions::new()
            .access_mode(access | FILE_READ_ATTRIBUTES | READ_CONTROL)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(dir)?;
        let mut tag = std::mem::MaybeUninit::<FILE_ATTRIBUTE_TAG_INFO>::zeroed();
        // SAFETY: `tag` is writable memory of exactly the size passed, for the structure the
        // call fills for `FileAttributeTagInfo`; the handle is open for the call.
        let ok = unsafe {
            GetFileInformationByHandleEx(
                handle.as_raw_handle() as HANDLE,
                FileAttributeTagInfo,
                tag.as_mut_ptr().cast(),
                std::mem::size_of::<FILE_ATTRIBUTE_TAG_INFO>() as u32,
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: the call succeeded and wrote the structure (zeroed before anyway).
        let attributes = unsafe { tag.assume_init() }.FileAttributes;
        if attributes & FILE_ATTRIBUTE_REPARSE_POINT != 0
            || attributes & FILE_ATTRIBUTE_DIRECTORY == 0
        {
            return Err(not_plain());
        }
        let mut owner: windows_sys::Win32::Security::PSID = std::ptr::null_mut();
        let mut descriptor: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
        // SAFETY: the handle is open with READ_CONTROL; `owner` and `descriptor` are valid out
        // pointers; `owner` points into `descriptor`, which is freed after the comparison.
        let status = unsafe {
            GetSecurityInfo(
                handle.as_raw_handle() as HANDLE,
                SE_FILE_OBJECT,
                OWNER_SECURITY_INFORMATION,
                &mut owner,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &mut descriptor,
            )
        };
        if status != 0 {
            return Err(io::Error::from_raw_os_error(status as i32));
        }
        let descriptor = Local(descriptor);
        if owner.is_null() {
            return Err(io::Error::other("the data folder has no owner"));
        }
        let owner = sid_string(owner)?;
        drop(descriptor);
        if owner != current_user_sid()? {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "the data folder belongs to someone else",
            ));
        }
        Ok(handle)
    }

    /// Creates the folder (and its parents) if missing, checks it is a plain folder of the user
    /// and gives it a protected DACL for SYSTEM and the user, set on the handle that was
    /// checked. The DACL is inherited by everything in it, existing children included (the
    /// system propagates it), so this is for a folder that holds nothing but our files.
    pub(crate) fn prepare_private_dir(dir: &Path) -> io::Result<()> {
        use windows_sys::Win32::Security::Authorization::{SetSecurityInfo, SE_FILE_OBJECT};
        use windows_sys::Win32::Security::{
            GetSecurityDescriptorDacl, ACL, DACL_SECURITY_INFORMATION,
            PROTECTED_DACL_SECURITY_INFORMATION,
        };
        use windows_sys::Win32::Storage::FileSystem::WRITE_DAC;
        let handle = open_user_dir(dir, WRITE_DAC)?;
        let sddl = wide(OsStr::new(&private_dir_sddl(&current_user_sid()?)));
        let mut descriptor: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
        // SAFETY: `sddl` is NUL-terminated and outlives the call; `descriptor` is a valid out
        // pointer.
        let ok = unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                sddl.as_ptr(),
                SDDL_REVISION_1,
                &mut descriptor,
                std::ptr::null_mut(),
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        let descriptor = Local(descriptor);
        let mut present = 0;
        let mut defaulted = 0;
        let mut acl: *mut ACL = std::ptr::null_mut();
        // SAFETY: the descriptor is valid and alive; the out pointers are valid.
        let ok = unsafe {
            GetSecurityDescriptorDacl(descriptor.0, &mut present, &mut acl, &mut defaulted)
        };
        if ok == 0 || present == 0 || acl.is_null() {
            return Err(io::Error::other("the folder descriptor has no DACL"));
        }
        // SAFETY: the handle is open with WRITE_DAC; `acl` points into `descriptor`, which is
        // alive. The owner, group and SACL arguments are not used with this information flag.
        let status = unsafe {
            SetSecurityInfo(
                handle.as_raw_handle() as HANDLE,
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                acl,
                std::ptr::null_mut(),
            )
        };
        if status != 0 {
            return Err(io::Error::from_raw_os_error(status as i32));
        }
        Ok(())
    }

    /// Creates the folder (and its parents) if missing and checks it is a plain folder of the
    /// user; its rights stay as they are. For the app's own folder in the local data, which also
    /// holds what the web view keeps (`EBWebView`): a DACL set there would be propagated over
    /// that whole cache tree. The files in it protect themselves ([`create_owner_only`]).
    pub(crate) fn prepare_shared_dir(dir: &Path) -> io::Result<()> {
        open_user_dir(dir, 0).map(drop)
    }

    fn set_exclusive_address(socket: &impl AsRawSocket) -> io::Result<()> {
        let on: i32 = 1;
        // SAFETY: the socket is open for the call; the option value is a valid i32 of the given
        // size.
        let result = unsafe {
            setsockopt(
                socket.as_raw_socket() as usize,
                SOL_SOCKET,
                SO_EXCLUSIVEADDRUSE,
                (&on as *const i32).cast(),
                std::mem::size_of::<i32>() as i32,
            )
        };
        if result == SOCKET_ERROR {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    pub(crate) fn bind_loopback() -> io::Result<TcpListener> {
        use socket2::{Domain, Protocol, Socket, Type};
        let socket = Socket::new(Domain::IPV4, Type::STREAM, Some(Protocol::TCP))?;
        set_exclusive_address(&socket)?;
        socket.bind(&SocketAddr::from((Ipv4Addr::LOCALHOST, 0)).into())?;
        socket.listen(128)?;
        Ok(socket.into())
    }

    /// The DACL of `path` in SDDL, for the tests.
    #[cfg(test)]
    pub(crate) fn dacl_sddl(path: &Path) -> io::Result<String> {
        security_sddl(
            path,
            windows_sys::Win32::Security::DACL_SECURITY_INFORMATION,
        )
    }

    /// The mandatory label of `path` in SDDL, for the tests. Needs `READ_CONTROL` only.
    #[cfg(test)]
    pub(crate) fn label_sddl(path: &Path) -> io::Result<String> {
        security_sddl(
            path,
            windows_sys::Win32::Security::LABEL_SECURITY_INFORMATION,
        )
    }

    #[cfg(test)]
    fn security_sddl(
        path: &Path,
        information: windows_sys::Win32::Security::OBJECT_SECURITY_INFORMATION,
    ) -> io::Result<String> {
        use windows_sys::Win32::Security::Authorization::{
            ConvertSecurityDescriptorToStringSecurityDescriptorW, GetNamedSecurityInfoW,
            SE_FILE_OBJECT,
        };
        let name = wide(path.as_os_str());
        let mut descriptor: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
        // SAFETY: `name` is NUL-terminated; only the descriptor is asked for, the other out
        // pointers may be null.
        let status = unsafe {
            GetNamedSecurityInfoW(
                name.as_ptr(),
                SE_FILE_OBJECT,
                information,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &mut descriptor,
            )
        };
        if status != 0 {
            return Err(io::Error::from_raw_os_error(status as i32));
        }
        let descriptor = Local(descriptor);
        let mut text: *mut u16 = std::ptr::null_mut();
        // SAFETY: the descriptor came from GetNamedSecurityInfoW and is still alive.
        let ok = unsafe {
            ConvertSecurityDescriptorToStringSecurityDescriptorW(
                descriptor.0,
                SDDL_REVISION_1,
                information,
                &mut text,
                std::ptr::null_mut(),
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        let text = Local(text.cast());
        // SAFETY: the system returned a NUL-terminated UTF-16 string, freed only by `text`.
        let units = unsafe {
            let start = text.0.cast::<u16>();
            let len = (0..).take_while(|&i| *start.add(i) != 0).count();
            std::slice::from_raw_parts(start, len)
        };
        Ok(String::from_utf16_lossy(units))
    }
}

#[cfg(unix)]
#[allow(unsafe_code)]
mod imp {
    use super::*;

    use std::fs::{self, OpenOptions};
    use std::net::Ipv4Addr;
    use std::os::unix::fs::{
        DirBuilderExt as _, MetadataExt as _, OpenOptionsExt as _, PermissionsExt as _,
    };

    /// Whether this process runs with effective UID 0.
    pub(crate) fn is_elevated() -> io::Result<bool> {
        // SAFETY: geteuid takes no arguments, cannot fail and only reads the credentials of the
        // calling process.
        Ok(unsafe { libc::geteuid() } == 0)
    }

    /// Creates `path` (it must not exist; a link there is not followed) with mode 0600.
    pub(crate) fn create_owner_only(path: &Path) -> io::Result<File> {
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(path)
    }

    /// Creates the folder (and its parents) with mode 0700, checks it is a plain folder of the
    /// effective user (opened without following a link, and checked on the open descriptor) and
    /// narrows one that others may enter to 0700, by `fchmod` on that descriptor.
    pub(crate) fn prepare_private_dir(dir: &Path) -> io::Result<()> {
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)?;
        let handle = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_DIRECTORY | libc::O_CLOEXEC)
            .open(dir)
            .map_err(|error| {
                // A link in its place (ELOOP) or a file (ENOTDIR) is no plain folder.
                if matches!(error.raw_os_error(), Some(libc::ELOOP | libc::ENOTDIR)) {
                    io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "the data folder is not a plain folder",
                    )
                } else {
                    error
                }
            })?;
        let meta = handle.metadata()?;
        // SAFETY: geteuid takes no arguments, cannot fail and only reads the credentials of the
        // calling process.
        if meta.uid() != unsafe { libc::geteuid() } {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "the data folder belongs to someone else",
            ));
        }
        if meta.permissions().mode() & 0o077 != 0 {
            handle.set_permissions(fs::Permissions::from_mode(0o700))?;
        }
        Ok(())
    }

    /// The same as [`prepare_private_dir`]: the folder of mode 0700 holds nothing the mode
    /// could harm.
    pub(crate) fn prepare_shared_dir(dir: &Path) -> io::Result<()> {
        prepare_private_dir(dir)
    }

    pub(crate) fn bind_loopback() -> io::Result<TcpListener> {
        TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
    }
}

#[cfg(all(test, windows))]
pub(crate) use imp::{current_user_sid, dacl_sddl, label_sddl, owner_only_sddl};
