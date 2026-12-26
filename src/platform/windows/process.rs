use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::{io, time::Duration};
use windows_sys::Win32::{
    Foundation::*,
    System::{JobObjects::*, Threading::*},
};
pub fn wait(pids: &[u32], timeout: Duration) -> io::Result<()> {
    let mut handles = Vec::new();
    for pid in pids.iter().take(64) {
        let raw = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, *pid) };
        if raw.is_null() {
            let e = io::Error::last_os_error();
            if e.raw_os_error() == Some(ERROR_INVALID_PARAMETER as i32) {
                return Ok(());
            }
            return Err(e);
        }
        handles.push(unsafe { OwnedHandle::from_raw_handle(raw) });
    }
    let raw: Vec<_> = handles.iter().map(AsRawHandle::as_raw_handle).collect();
    if unsafe {
        WaitForMultipleObjects(
            raw.len() as u32,
            raw.as_ptr(),
            0,
            timeout.as_millis() as u32,
        )
    } == WAIT_FAILED
    {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}
// A private nested job tracks this build, independently of the shared CPU job.
pub struct Tree(OwnedHandle);
impl crate::platform::contracts::ProcessTree for Tree {
    const BACKEND: &'static str = "job-object";
    fn attach() -> io::Result<Self> {
        unsafe {
            let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
            if job.is_null() {
                return Err(io::Error::last_os_error());
            }
            let handle = OwnedHandle::from_raw_handle(job);
            if AssignProcessToJobObject(job, GetCurrentProcess()) == 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(Self(handle))
        }
    }
    fn remaining(&self) -> io::Result<Vec<u32>> {
        // Two DWORDs followed by a variable-size ULONG_PTR array.
        let mut capacity = 64usize;
        loop {
            let mut buf = vec![0usize; 8 / size_of::<usize>() + capacity];
            let ok = unsafe {
                QueryInformationJobObject(
                    self.0.as_raw_handle(),
                    JobObjectBasicProcessIdList,
                    buf.as_mut_ptr().cast(),
                    (buf.len() * size_of::<usize>()) as u32,
                    std::ptr::null_mut(),
                )
            };
            if ok == 0 {
                let e = io::Error::last_os_error();
                if e.raw_os_error() == Some(ERROR_MORE_DATA as i32) && capacity < 65536 {
                    capacity *= 2;
                    continue;
                }
                return Err(e);
            }
            let header = unsafe { &*buf.as_ptr().cast::<JOBOBJECT_BASIC_PROCESS_ID_LIST>() };
            let n = header.NumberOfProcessIdsInList as usize;
            let start = 8 / size_of::<usize>();
            let ids = buf
                .get(start..start + n)
                .ok_or(io::ErrorKind::InvalidData)?;
            return Ok(ids
                .iter()
                .map(|id| *id as u32)
                .filter(|id| *id != std::process::id())
                .collect());
        }
    }
}

// This private job includes the supervisor. Subtract its pre-launch CPU
// baseline. Peak commit, unlike RSS, is a high water mark for the whole job.
pub struct Meter(Option<i64>);
impl Meter {
    fn cpu(tree: &Tree) -> Option<i64> {
        let mut info = JOBOBJECT_BASIC_ACCOUNTING_INFORMATION::default();
        let ok = unsafe {
            QueryInformationJobObject(
                tree.0.as_raw_handle(),
                JobObjectBasicAccountingInformation,
                (&mut info as *mut JOBOBJECT_BASIC_ACCOUNTING_INFORMATION).cast(),
                size_of_val(&info) as u32,
                std::ptr::null_mut(),
            )
        };
        (ok != 0).then_some(info.TotalKernelTime + info.TotalUserTime)
    }
    pub fn start(tree: Option<&Tree>) -> Self {
        Self(tree.and_then(Self::cpu))
    }
    pub fn finish(self, tree: Option<&Tree>) -> (sbc_core::prediction::Usage, &'static str) {
        let Some(t) = tree else {
            return (Default::default(), "unavailable");
        };
        let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        let ok = unsafe {
            QueryInformationJobObject(
                t.0.as_raw_handle(),
                JobObjectExtendedLimitInformation,
                (&mut info as *mut JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
                size_of_val(&info) as u32,
                std::ptr::null_mut(),
            )
        };
        let peak_bytes =
            (ok != 0 && info.PeakJobMemoryUsed > 0).then_some(info.PeakJobMemoryUsed as u64);
        let cpu_us = self
            .0
            .zip(Self::cpu(t))
            .and_then(|(a, b)| u64::try_from(b - a).ok())
            .map(|v| v / 10);
        (
            sbc_core::prediction::Usage {
                cpu_us,
                peak_bytes,
                cgroup_peak_bytes: None,
            },
            "job-commit",
        )
    }
}
