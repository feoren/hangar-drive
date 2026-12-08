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
//!   narrows its rights; [`prepare_shared_dir`] only reads them, for a folder that also holds
//!   other things (see there), and refuses one that others may write to, by the rule of
//!   `hangar_drive_dirsec` that the levels of Hangar's notes folder pass as well.

use std::fs::File;
use std::io;
use std::net::TcpListener;
use std::path::Path;

use hangar_drive_dirsec::DirRefusal;

pub(crate) use imp::{
    bind_loopback, create_owner_only, is_elevated, prepare_private_dir, prepare_shared_dir,
};

/// A refusal of the folder rule as the error of the folder's preparation.
fn refused(refusal: DirRefusal) -> io::Error {
    match refusal {
        DirRefusal::Link | DirRefusal::NotADirectory => io::Error::new(
            io::ErrorKind::InvalidInput,
            "the data folder is not a plain folder",
        ),
        DirRefusal::ForeignOwner => io::Error::new(
            io::ErrorKind::PermissionDenied,
            "the data folder belongs to someone else",
        ),
        DirRefusal::OpenToOthers => io::Error::new(
            io::ErrorKind::PermissionDenied,
            "other users may change the data folder",
        ),
        DirRefusal::Unreadable(what) => {
            io::Error::other(format!("the data folder cannot be read: {what}"))
        }
    }
}

#[cfg(windows)]
#[allow(unsafe_code)]
mod imp {
    use super::*;

    use std::ffi::OsStr;
    use std::net::{Ipv4Addr, SocketAddr};
    use std::os::windows::ffi::OsStrExt as _;
    use std::os::windows::fs::OpenOptionsExt as _;
    use std::os::windows::io::{AsHandle as _, AsRawHandle as _, AsRawSocket, FromRawHandle as _};

    use hangar_drive_dirsec::{check_dir, check_owned_dir, CurrentUser};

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
        // SAFETY: the successful call above returned the string, read and freed only here.
        Ok(unsafe { local_string(text) })
    }

    /// Reads and frees a NUL-terminated UTF-16 string the system allocated with `LocalAlloc`.
    ///
    /// # Safety
    ///
    /// `text` comes from a successful system call that returns such a string, and nothing else
    /// reads or frees it afterwards.
    unsafe fn local_string(text: *mut u16) -> String {
        let text = Local(text.cast());
        // SAFETY: by the contract of this function, a NUL-terminated UTF-16 string freed only by
        // `text`.
        let units = unsafe {
            let start = text.0.cast::<u16>();
            let len = (0..).take_while(|&i| *start.add(i) != 0).count();
            std::slice::from_raw_parts(start, len)
        };
        String::from_utf16_lossy(units)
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

    /// Creates `dir` (and its parents) if missing and opens it as itself (a link or junction in
    /// its place is opened as the link, not followed) with `access`, enough to read its
    /// attributes and its descriptor. Every later step uses this handle, so what is checked is
    /// what is changed.
    fn open_dir(dir: &Path, access: u32) -> io::Result<File> {
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_FLAG_BACKUP_SEMANTICS, FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ,
            FILE_SHARE_WRITE, READ_CONTROL,
        };
        std::fs::create_dir_all(dir)?;
        std::fs::OpenOptions::new()
            .access_mode(access | FILE_READ_ATTRIBUTES | READ_CONTROL)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(dir)
    }

    /// [`open_dir`], and the folder must be a plain folder owned by the user; its DACL is not
    /// judged, since the caller replaces it on this handle.
    fn open_user_dir(dir: &Path, access: u32) -> io::Result<File> {
        let handle = open_dir(dir, access)?;
        let user = CurrentUser::current().map_err(refused)?;
        check_owned_dir(handle.as_handle(), &user).map_err(refused)?;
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
    /// user that nobody else may write to; its rights are read, never set. For the app's own
    /// folder in the local data, which also holds what the web view keeps (`EBWebView`): a DACL
    /// set there would be propagated over that whole cache tree. The files in it protect
    /// themselves ([`create_owner_only`]), but a folder where another principal holds
    /// `FILE_ADD_FILE` or `FILE_DELETE_CHILD` would let it plant or swap `endpoint.json`, so such
    /// a folder is refused and the server does not start (security review of step 4).
    pub(crate) fn prepare_shared_dir(dir: &Path) -> io::Result<()> {
        let handle = open_dir(dir, 0)?;
        let user = CurrentUser::current().map_err(refused)?;
        check_dir(handle.as_handle(), &user).map_err(refused)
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
        // SAFETY: the successful call above returned the string, read and freed only here.
        Ok(unsafe { local_string(text) })
    }

    /// `sid` (`S-1-...`) as the system spells it in an SDDL text, for the tests: a well-known SID
    /// as its alias (`SY`, `BA`, and for the accounts of this machine `LA` for the Administrator,
    /// RID 500, and `LG` for the Guest, RID 501), any other as given. The SID goes through the
    /// same conversion as the descriptor the tests read back, so the expected text is spelled as
    /// the read one.
    #[cfg(test)]
    pub(crate) fn sddl_trustee(sid: &str) -> io::Result<String> {
        use windows_sys::Win32::Security::Authorization::ConvertSecurityDescriptorToStringSecurityDescriptorW;
        use windows_sys::Win32::Security::DACL_SECURITY_INFORMATION;
        const HEAD: &str = "D:(A;;FA;;;";
        let sddl = wide(OsStr::new(&format!("{HEAD}{sid})")));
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
        let mut text: *mut u16 = std::ptr::null_mut();
        // SAFETY: the descriptor came from the conversion above and is still alive.
        let ok = unsafe {
            ConvertSecurityDescriptorToStringSecurityDescriptorW(
                descriptor.0,
                SDDL_REVISION_1,
                DACL_SECURITY_INFORMATION,
                &mut text,
                std::ptr::null_mut(),
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: the successful call above returned the string, read and freed only here.
        let spelled = unsafe { local_string(text) };
        spelled
            .strip_prefix(HEAD)
            .and_then(|rest| rest.strip_suffix(')'))
            .filter(|trustee| !trustee.is_empty() && !trustee.contains([';', '(', ')']))
            .map(str::to_owned)
            .ok_or_else(|| io::Error::other(format!("unexpected SDDL: {spelled}")))
    }

    /// The SID of this machine's account `rid` (500 the built-in Administrator, 501 the Guest)
    /// in its string form, for the tests: the account domain SID the system names for the
    /// computer's own name, plus the RID.
    #[cfg(test)]
    pub(crate) fn machine_account_sid(rid: u32) -> io::Result<String> {
        use windows_sys::Win32::Security::{
            LookupAccountNameW, SidTypeDomain, SECURITY_MAX_SID_SIZE, SID_NAME_USE,
        };
        let computer = std::env::var_os("COMPUTERNAME")
            .ok_or_else(|| io::Error::other("COMPUTERNAME is not set"))?;
        let name = wide(&computer);
        // u64 elements keep the buffer aligned for a SID.
        let mut sid = [0u64; (SECURITY_MAX_SID_SIZE as usize).div_ceil(8)];
        let mut sid_size = SECURITY_MAX_SID_SIZE;
        let mut domain = [0u16; 256];
        let mut domain_len = domain.len() as u32;
        let mut kind: SID_NAME_USE = 0;
        // SAFETY: `name` is NUL-terminated; the SID and domain buffers hold the sizes passed,
        // and every out pointer is valid for the call.
        let ok = unsafe {
            LookupAccountNameW(
                std::ptr::null(),
                name.as_ptr(),
                sid.as_mut_ptr().cast(),
                &mut sid_size,
                domain.as_mut_ptr(),
                &mut domain_len,
                &mut kind,
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        if kind != SidTypeDomain {
            return Err(io::Error::other(
                "the computer's name is not its account domain",
            ));
        }
        let mut text: *mut u16 = std::ptr::null_mut();
        // SAFETY: the buffer now holds a valid SID and is alive; `text` is a valid out pointer.
        if unsafe { ConvertSidToStringSidW(sid.as_mut_ptr().cast(), &mut text) } == 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: the successful call above returned the string, read and freed only here.
        Ok(format!("{}-{rid}", unsafe { local_string(text) }))
    }
}

#[cfg(unix)]
#[allow(unsafe_code)]
mod imp {
    use super::*;

    use std::fs::{self, OpenOptions};
    use std::net::Ipv4Addr;
    use std::os::fd::AsFd as _;
    use std::os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _, PermissionsExt as _};

    use hangar_drive_dirsec::{check_dir, check_owned_dir, CurrentUser};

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

    /// Creates the folder (and its parents) with mode 0700 where missing and opens it without
    /// following a link; a link (ELOOP) or a file (ENOTDIR) in its place is no plain folder.
    fn open_dir(dir: &Path) -> io::Result<File> {
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)?;
        OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_DIRECTORY | libc::O_CLOEXEC)
            .open(dir)
            .map_err(|error| {
                if matches!(error.raw_os_error(), Some(libc::ELOOP | libc::ENOTDIR)) {
                    refused(DirRefusal::Link)
                } else {
                    error
                }
            })
    }

    /// Creates the folder (and its parents) with mode 0700, checks it is a plain folder of the
    /// effective user (opened without following a link, and checked on the open descriptor) and
    /// narrows one that others may enter to 0700, by `fchmod` on that descriptor.
    pub(crate) fn prepare_private_dir(dir: &Path) -> io::Result<()> {
        let handle = open_dir(dir)?;
        let user = CurrentUser::current().map_err(refused)?;
        check_owned_dir(handle.as_fd(), &user).map_err(refused)?;
        if handle.metadata()?.permissions().mode() & 0o077 != 0 {
            handle.set_permissions(fs::Permissions::from_mode(0o700))?;
        }
        Ok(())
    }

    /// Creates the folder (and its parents) with mode 0700 where missing and checks it is a
    /// plain folder of the effective user that neither the group nor others may write to; its
    /// mode is read, never set, as on Windows (the same rule, `hangar_drive_dirsec`). A folder
    /// others may write to is refused and the server does not start.
    pub(crate) fn prepare_shared_dir(dir: &Path) -> io::Result<()> {
        let handle = open_dir(dir)?;
        let user = CurrentUser::current().map_err(refused)?;
        check_dir(handle.as_fd(), &user).map_err(refused)
    }

    pub(crate) fn bind_loopback() -> io::Result<TcpListener> {
        TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
    }
}

#[cfg(all(test, windows))]
pub(crate) use imp::{
    current_user_sid, dacl_sddl, label_sddl, machine_account_sid, owner_only_sddl, sddl_trustee,
};

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    /// Windows spells well-known SIDs in SDDL as aliases. GitHub's Windows runners run the tests
    /// as this machine's built-in Administrator (RID 500), whose SID reads back as `LA`; the
    /// expected descriptors of the tests are spelled the same way.
    #[test]
    fn sids_are_spelled_as_the_system_spells_them_in_sddl() {
        let administrator = machine_account_sid(500).unwrap();
        assert!(administrator.starts_with("S-1-5-21-"), "{administrator}");
        assert_eq!(sddl_trustee(&administrator).unwrap(), "LA");
        let guest = machine_account_sid(501).unwrap();
        assert_eq!(sddl_trustee(&guest).unwrap(), "LG");
        for (sid, alias) in [
            ("S-1-5-18", "SY"),
            ("S-1-5-32-544", "BA"),
            ("S-1-1-0", "WD"),
            ("S-1-5-11", "AU"),
        ] {
            assert_eq!(sddl_trustee(sid).unwrap(), alias, "{sid}");
        }
        // Another account of this machine keeps its number.
        let other = format!("{}1234", administrator.strip_suffix("500").unwrap());
        assert_eq!(sddl_trustee(&other).unwrap(), other);
        // The user of this process reads back the way the descriptors of the tests do.
        let user = current_user_sid().unwrap();
        let trustee = sddl_trustee(&user).unwrap();
        assert!(trustee == user || trustee.len() == 2, "{trustee}");
        assert!(sddl_trustee("not a SID").is_err());
    }
}
