//! Who may serve and who may connect to the Settings pipe.
//!
//! - The name carries the session id and user SID, so Fast User Switching and
//!   Remote Desktop users each get their own pipe (the instance mutex is
//!   `Local\` for the same reason).
//! - The server's security descriptor grants access only to the current user
//!   and labels the pipe Medium integrity with no-write-up/no-read-up, so
//!   Low-integrity and AppContainer code cannot connect.
//! - The client checks which executable is serving the pipe before talking to
//!   it, so a process that grabbed the name first is not taken for the
//!   resident process.
use std::ffi::c_void;
use std::io;
use std::os::windows::ffi::OsStringExt;
use std::path::PathBuf;

type Handle = isize;

const TOKEN_QUERY: u32 = 0x0008;
const TOKEN_USER: i32 = 1;
const SDDL_REVISION_1: u32 = 1;
const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;

#[link(name = "kernel32")]
extern "system" {
    fn GetCurrentProcess() -> Handle;
    fn GetCurrentProcessId() -> u32;
    fn ProcessIdToSessionId(pid: u32, session: *mut u32) -> i32;
    fn GetNamedPipeServerProcessId(pipe: Handle, pid: *mut u32) -> i32;
    fn OpenProcess(access: u32, inherit: i32, pid: u32) -> Handle;
    fn QueryFullProcessImageNameW(process: Handle, flags: u32, buf: *mut u16, len: *mut u32)
        -> i32;
    fn LocalFree(mem: *mut c_void) -> *mut c_void;
    fn CloseHandle(h: Handle) -> i32;
}

#[link(name = "advapi32")]
extern "system" {
    fn OpenProcessToken(process: Handle, access: u32, token: *mut Handle) -> i32;
    // Same signature as in `inject_win` (one signature per function in the crate).
    fn GetTokenInformation(
        token: Handle,
        class: i32,
        info: *mut u32,
        len: u32,
        ret: *mut u32,
    ) -> i32;
    fn ConvertSidToStringSidW(sid: *const c_void, out: *mut *mut u16) -> i32;
    fn ConvertStringSecurityDescriptorToSecurityDescriptorW(
        sddl: *const u16,
        revision: u32,
        sd: *mut *mut c_void,
        len: *mut u32,
    ) -> i32;
}

fn last_error() -> io::Error {
    io::Error::last_os_error()
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// The current user's SID as a string ("S-1-5-21-...").
pub fn current_user_sid() -> io::Result<String> {
    unsafe {
        let mut token: Handle = 0;
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            return Err(last_error());
        }
        // TOKEN_USER starts with a pointer: u64 storage keeps it aligned.
        let mut buf = vec![0u64; 64];
        let mut ret = 0u32;
        let ok = GetTokenInformation(
            token,
            TOKEN_USER,
            buf.as_mut_ptr().cast(),
            (buf.len() * 8) as u32,
            &mut ret,
        );
        let err = last_error();
        CloseHandle(token);
        if ok == 0 {
            return Err(err);
        }
        let sid = buf[0] as usize as *const c_void;
        let mut out: *mut u16 = std::ptr::null_mut();
        if ConvertSidToStringSidW(sid, &mut out) == 0 {
            return Err(last_error());
        }
        let len = (0..).take_while(|&i| *out.add(i) != 0).count();
        let s = String::from_utf16_lossy(std::slice::from_raw_parts(out, len));
        LocalFree(out.cast());
        Ok(s)
    }
}

fn current_session_id() -> io::Result<u32> {
    let mut session = 0u32;
    if unsafe { ProcessIdToSessionId(GetCurrentProcessId(), &mut session) } == 0 {
        return Err(last_error());
    }
    Ok(session)
}

/// `\\.\pipe\<base>-<session id>-<user SID>`: unique per logon session and user.
pub fn session_pipe_name(base: &str) -> io::Result<String> {
    Ok(format!(
        r"\\.\pipe\{base}-{}-{}",
        current_session_id()?,
        current_user_sid()?
    ))
}

/// Owner and only grantee: the current user. Mandatory label Medium with
/// no-write-up and no-read-up, so Low-integrity processes cannot open it
/// (AppContainers are already excluded by the DACL).
pub fn sddl_for(user_sid: &str) -> String {
    format!("O:{user_sid}D:P(A;;GA;;;{user_sid})S:(ML;;NWNR;;;ME)")
}

/// A self-relative security descriptor plus the `SECURITY_ATTRIBUTES` that
/// points at it. Keep it alive while handles are being created with it.
pub struct PipeSecurity {
    sd: *mut c_void,
    attrs: SecurityAttributes,
}

#[repr(C)]
struct SecurityAttributes {
    len: u32,
    sd: *mut c_void,
    inherit: i32,
}

// The descriptor is immutable after creation and only read by the kernel.
unsafe impl Send for PipeSecurity {}

impl PipeSecurity {
    pub fn for_current_user() -> io::Result<Self> {
        let sddl = wide(&sddl_for(&current_user_sid()?));
        let mut sd: *mut c_void = std::ptr::null_mut();
        if unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                sddl.as_ptr(),
                SDDL_REVISION_1,
                &mut sd,
                std::ptr::null_mut(),
            )
        } == 0
        {
            return Err(last_error());
        }
        Ok(Self {
            sd,
            attrs: SecurityAttributes {
                len: std::mem::size_of::<SecurityAttributes>() as u32,
                sd,
                inherit: 0,
            },
        })
    }

    /// Pointer to pass as `lpSecurityAttributes`.
    pub fn attributes(&self) -> *const u8 {
        (&self.attrs as *const SecurityAttributes).cast()
    }
}

impl Drop for PipeSecurity {
    fn drop(&mut self) {
        unsafe { LocalFree(self.sd) };
    }
}

/// Full image path of the process serving the pipe at `client_handle`.
pub fn pipe_server_image(client_handle: Handle) -> io::Result<PathBuf> {
    unsafe {
        let mut pid = 0u32;
        if GetNamedPipeServerProcessId(client_handle, &mut pid) == 0 {
            return Err(last_error());
        }
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if process == 0 {
            return Err(last_error());
        }
        let mut buf = vec![0u16; 32768];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(process, 0, buf.as_mut_ptr(), &mut len);
        let err = last_error();
        CloseHandle(process);
        if ok == 0 {
            return Err(err);
        }
        Ok(PathBuf::from(std::ffi::OsString::from_wide(
            &buf[..len as usize],
        )))
    }
}

/// Whether two executable paths name the same file (case-insensitive, after
/// resolving `..`, short names and links where possible).
pub fn same_executable(a: &std::path::Path, b: &std::path::Path) -> bool {
    let norm = |p: &std::path::Path| {
        std::fs::canonicalize(p)
            .unwrap_or_else(|_| p.to_path_buf())
            .to_string_lossy()
            .to_lowercase()
    };
    norm(a) == norm(b)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pipe_name_carries_session_and_user_sid() {
        let name = session_pipe_name("AloudType").unwrap();
        let sid = current_user_sid().unwrap();
        assert!(sid.starts_with("S-1-"), "{sid}");
        let session = current_session_id().unwrap();
        assert_eq!(name, format!(r"\\.\pipe\AloudType-{session}-{sid}"));
    }

    #[test]
    fn descriptor_grants_only_the_user_and_denies_low_integrity() {
        assert_eq!(
            sddl_for("S-1-5-21-1-2-3-1001"),
            "O:S-1-5-21-1-2-3-1001D:P(A;;GA;;;S-1-5-21-1-2-3-1001)S:(ML;;NWNR;;;ME)"
        );
        PipeSecurity::for_current_user().expect("SDDL parses for the real user");
    }
}
