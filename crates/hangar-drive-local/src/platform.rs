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

use std::fs::File;
use std::io;
use std::net::TcpListener;
use std::path::Path;

pub(crate) use imp::{bind_loopback, create_owner_only, is_elevated, prepare_private_dir};

#[cfg(windows)]
#[allow(unsafe_code)]
mod imp {
    use super::*;

    use std::ffi::OsStr;
    use std::net::{Ipv4Addr, SocketAddr};
    use std::os::windows::ffi::OsStrExt as _;
    use std::os::windows::io::{AsRawSocket, FromRawHandle as _};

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

    /// Creates the folder (and its parents) if missing. Its ACL is inherited from the user's
    /// profile; the file's own protected descriptor is what keeps others out.
    pub(crate) fn prepare_private_dir(dir: &Path) -> io::Result<()> {
        std::fs::create_dir_all(dir)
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
    use std::os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _, PermissionsExt as _};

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

    /// Creates the folder (and its parents) with mode 0700, and narrows an existing one that
    /// others may enter to 0700. A link in its place is refused.
    pub(crate) fn prepare_private_dir(dir: &Path) -> io::Result<()> {
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)?;
        let meta = fs::symlink_metadata(dir)?;
        if !meta.is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "the data folder is not a plain folder",
            ));
        }
        if meta.permissions().mode() & 0o077 != 0 {
            fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
        }
        Ok(())
    }

    pub(crate) fn bind_loopback() -> io::Result<TcpListener> {
        TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
    }
}

#[cfg(all(test, windows))]
pub(crate) use imp::{current_user_sid, dacl_sddl, label_sddl, owner_only_sddl};
