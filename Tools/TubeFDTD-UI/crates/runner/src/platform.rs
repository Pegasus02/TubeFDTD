//! Physical memory, available volume space and PID creation times on Windows.
use super::*;
#[cfg(windows)]
use windows_sys::Win32::{
    Foundation::{CloseHandle, GetLastError, ERROR_INVALID_PARAMETER, FILETIME, HANDLE},
    Storage::FileSystem::GetDiskFreeSpaceExW,
    System::{
        SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX},
        Threading::{
            GetExitCodeProcess, GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
        },
    },
};

#[cfg(windows)]
pub fn available(dir: &Path) -> Result<(u64, u64), Fault> {
    use std::os::windows::ffi::OsStrExt;
    let path: Vec<_> = dir.as_os_str().encode_wide().chain([0]).collect();
    let mut space = 0;
    let mut mem = MEMORYSTATUSEX {
        dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32,
        ..Default::default()
    };
    // Safety: the NUL-terminated path and both initialized out parameters live through the calls.
    unsafe {
        if GlobalMemoryStatusEx(&mut mem) == 0
            || GetDiskFreeSpaceExW(
                path.as_ptr(),
                &mut space,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            ) == 0
        {
            return Err(fault(
                "BUDGET",
                format!(
                    "无法查询可用内存或磁盘空间，{}",
                    std::io::Error::last_os_error()
                ),
            ));
        }
    }
    Ok((mem.ullAvailPhys, space))
}

#[cfg(windows)]
fn filetime(handle: HANDLE) -> Option<u64> {
    let [mut birth, mut exit, mut kernel, mut user] = [FILETIME::default(); 4];
    // Safety: caller holds a live process handle and the four output buffers are disjoint.
    let ok = unsafe { GetProcessTimes(handle, &mut birth, &mut exit, &mut kernel, &mut user) };
    (ok != 0).then_some((u64::from(birth.dwHighDateTime) << 32) | u64::from(birth.dwLowDateTime))
}

#[cfg(windows)]
pub fn birth(child: &std::process::Child) -> Option<u64> {
    use std::os::windows::io::AsRawHandle;
    filetime(child.as_raw_handle())
}

// A live PID never gives an old window authority to cancel the process.
#[cfg(windows)]
pub fn gone(pid: u32, expected: u64) -> bool {
    if pid == 0 || expected == 0 {
        return false;
    }
    // Safety: read-only query handle, closed exactly once when valid.
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if handle.is_null() {
            return GetLastError() == ERROR_INVALID_PARAMETER;
        }
        let birth = filetime(handle);
        let mut code = 0;
        let exited = GetExitCodeProcess(handle, &mut code) != 0 && code != 259; // STILL_ACTIVE
        CloseHandle(handle);
        exited || birth.is_some_and(|value| value != expected)
    }
}
#[cfg(not(windows))]
pub fn available(_: &Path) -> Result<(u64, u64), Fault> {
    Err(fault("BUDGET", "此版本只支持 Windows 本机资源检查"))
}
#[cfg(not(windows))]
pub fn birth(_: &std::process::Child) -> Option<u64> {
    None
}
#[cfg(not(windows))]
pub fn gone(_: u32, _: u64) -> bool {
    false
}

// Kill on controller crash. Each process gets a fresh, unnamed, non-inheritable job.
#[cfg(windows)]
pub struct Job(HANDLE);
#[cfg(windows)]
impl Job {
    pub fn new(child: &std::process::Child) -> Result<Self, Fault> {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::System::JobObjects::*;
        let error = || {
            fault(
                "SPAWN",
                format!("无法设立本次进程隔离，{}", std::io::Error::last_os_error()),
            )
        };
        // Safety: freshly created handle with exclusive ownership. Child and
        // limits outlive both calls. Drop releases the job on any return path.
        unsafe {
            let raw = CreateJobObjectW(std::ptr::null(), std::ptr::null());
            if raw.is_null() {
                return Err(error());
            }
            let job = Self(raw);
            let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            if SetInformationJobObject(
                raw,
                JobObjectExtendedLimitInformation,
                std::ptr::from_ref(&limits).cast(),
                std::mem::size_of_val(&limits) as u32,
            ) == 0
                || AssignProcessToJobObject(raw, child.as_raw_handle()) == 0
            {
                return Err(error());
            }
            Ok(job)
        }
    }
}
#[cfg(windows)]
impl Drop for Job {
    fn drop(&mut self) {
        // Safety: self owns the sole job handle.
        unsafe {
            CloseHandle(self.0);
        }
    }
}
#[cfg(not(windows))]
pub struct Job;
#[cfg(not(windows))]
impl Job {
    pub fn new(_: &std::process::Child) -> Result<Self, Fault> {
        Err(fault("SPAWN", "仅支持 Windows"))
    }
}
