//! Non-invasive Windows process queries. FILETIME identities remain compatible
//! with earlier Get-Process StartTime.ToFileTimeUtc registry values.
//! Signatures verified against Microsoft Learn and windows-sys 0.61.2.
use std::{ffi::c_void, io};

const QUERY_LIMITED_INFORMATION: u32 = 0x1000;
const SYNCHRONIZE: u32 = 0x0010_0000;
const WAIT_OBJECT_0: u32 = 0;
const WAIT_TIMEOUT: u32 = 258;
const WAIT_FAILED: u32 = u32::MAX;
const ERROR_INVALID_PARAMETER: i32 = 87;

#[repr(C)]
#[derive(Default)]
struct FileTime {
    low: u32,
    high: u32,
}
impl FileTime {
    fn ticks(&self) -> u64 {
        (u64::from(self.high) << 32) | u64::from(self.low)
    }
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn OpenProcess(access: u32, inherit: i32, pid: u32) -> *mut c_void;
    fn CloseHandle(handle: *mut c_void) -> i32;
    fn GetProcessTimes(
        handle: *mut c_void,
        creation: *mut FileTime,
        exit: *mut FileTime,
        kernel: *mut FileTime,
        user: *mut FileTime,
    ) -> i32;
    fn WaitForSingleObject(handle: *mut c_void, timeout: u32) -> u32;
}

struct ProcessHandle(*mut c_void);
impl Drop for ProcessHandle {
    fn drop(&mut self) {
        // SAFETY: owns exactly one successful OpenProcess handle; never shared,
        // inherited or closed elsewhere. Close on every early-return path.
        unsafe {
            CloseHandle(self.0);
        }
    }
}
fn open(pid: u32, access: u32) -> io::Result<Option<ProcessHandle>> {
    if pid == 0 || pid > i32::MAX as u32 {
        return Ok(None);
    }
    // SAFETY: scalar arguments; no debug privilege enabled, no memory access.
    let raw = unsafe { OpenProcess(access, 0, pid) };
    if raw.is_null() {
        let error = io::Error::last_os_error();
        if error.raw_os_error() == Some(ERROR_INVALID_PARAMETER) {
            Ok(None)
        } else {
            Err(error)
        }
    } else {
        Ok(Some(ProcessHandle(raw)))
    }
}
fn signaled(handle: &ProcessHandle) -> io::Result<bool> {
    // SAFETY: live owned process handle with SYNCHRONIZE; zero timeout.
    match unsafe { WaitForSingleObject(handle.0, 0) } {
        WAIT_OBJECT_0 => Ok(true),
        WAIT_TIMEOUT => Ok(false),
        WAIT_FAILED => Err(io::Error::last_os_error()),
        code => Err(io::Error::other(format!(
            "unexpected process wait result: {code}"
        ))),
    }
}

pub fn identity(pid: u32) -> io::Result<Option<String>> {
    let Some(handle) = open(pid, QUERY_LIMITED_INFORMATION | SYNCHRONIZE)? else {
        return Ok(None);
    };
    if signaled(&handle)? {
        return Ok(None);
    }
    let (mut creation, mut exit, mut kernel, mut user) = (
        FileTime::default(),
        FileTime::default(),
        FileTime::default(),
        FileTime::default(),
    );
    // SAFETY: valid process handle with QUERY_LIMITED_INFORMATION; four distinct
    // initialized repr(C) FILETIME buffers live throughout the synchronous call.
    if unsafe { GetProcessTimes(handle.0, &mut creation, &mut exit, &mut kernel, &mut user) } == 0 {
        return Err(io::Error::last_os_error());
    }
    if signaled(&handle)? {
        return Ok(None);
    }
    Ok(Some(creation.ticks().to_string()))
}

pub fn presence(pid: u32) -> io::Result<bool> {
    // No timestamp access is needed to test termination. A protected process
    // returns Err (Unknown to caller), never a fabricated dead answer.
    let Some(handle) = open(pid, SYNCHRONIZE)? else {
        return Ok(false);
    };
    Ok(!signaled(&handle)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::{Command, Stdio};
    #[test]
    fn filetime_is_unsigned_64_bit_not_dotnet_epoch() {
        assert_eq!(
            FileTime {
                low: 0x89abcdef,
                high: 0x01234567
            }
            .ticks(),
            0x0123456789abcdef
        );
    }
    #[test]
    fn live_identity_matches_powershell_filetime_and_remains_stable() {
        let pid = std::process::id();
        let expected=Command::new("powershell.exe").args(["-NoProfile","-NonInteractive","-Command",&format!("[Console]::Out.Write((Get-Process -Id {pid}).StartTime.ToUniversalTime().ToFileTimeUtc())")]).output().unwrap();
        assert!(expected.status.success());
        let actual = identity(pid).unwrap().unwrap();
        assert_eq!(actual, String::from_utf8(expected.stdout).unwrap().trim());
        assert_eq!(identity(pid).unwrap().as_deref(), Some(actual.as_str()));
        assert!(presence(pid).unwrap());
    }
    #[test]
    fn reaped_child_is_dead_even_when_handle_is_still_owned() {
        // 259 is STILL_ACTIVE for GetExitCodeProcess: waiting on the handle
        // avoids mistaking an exited process with that code for a live one.
        let mut child = Command::new("cmd.exe")
            .args(["/D", "/C", "exit 259"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let pid = child.id();
        child.wait().unwrap();
        assert_eq!(presence(pid).unwrap(), false);
        assert_eq!(identity(pid).unwrap(), None);
    }
    #[test]
    fn impossible_pid_is_absent_without_spawning_or_waiting() {
        for pid in [0, u32::MAX] {
            assert_eq!(presence(pid).unwrap(), false);
            assert_eq!(identity(pid).unwrap(), None);
        }
    }
}
