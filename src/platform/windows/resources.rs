//! The launcher joins the shared job before spawning. Children inherit the
//! membership without a race between process creation and assignment.
use anyhow::{ensure, Result};
use sbc_core::scheduler::pressure::Level;
use std::{
    io,
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    path::Path,
};
use windows_sys::Win32::{
    Foundation::FILETIME,
    System::{JobObjects::*, SystemInformation::*, Threading::*},
};

use crate::platform::contracts::ResourceController;
pub struct Resources;
fn rate(percent: u32, cpus: u32) -> u32 {
    ((u64::from(percent) * 100) / u64::from(cpus.max(1))).clamp(1, 10000) as u32
}
fn configure(name: *const u16, percent: u32) -> Result<OwnedHandle> {
    unsafe {
        let job = CreateJobObjectW(std::ptr::null(), name);
        if job.is_null() {
            return Err(io::Error::last_os_error().into());
        }
        let handle = OwnedHandle::from_raw_handle(job);
        let cpus = GetActiveProcessorCount(ALL_PROCESSOR_GROUPS);
        ensure!(cpus > 0, "processor count unavailable");
        let info = JOBOBJECT_CPU_RATE_CONTROL_INFORMATION {
            ControlFlags: JOB_OBJECT_CPU_RATE_CONTROL_ENABLE | JOB_OBJECT_CPU_RATE_CONTROL_HARD_CAP,
            Anonymous: JOBOBJECT_CPU_RATE_CONTROL_INFORMATION_0 {
                CpuRate: rate(percent, cpus),
            },
        };
        if SetInformationJobObject(
            job,
            JobObjectCpuRateControlInformation,
            (&info as *const JOBOBJECT_CPU_RATE_CONTROL_INFORMATION).cast(),
            size_of_val(&info) as u32,
        ) == 0
        {
            return Err(io::Error::last_os_error().into());
        }
        Ok(handle)
    }
}
#[test]
fn aggregate_quota() {
    assert_eq!(rate(800, 16), 5000);
    assert_eq!(rate(800, 4), 10000);
    assert_eq!(rate(50, 8), 625);
}
impl ResourceController for Resources {
    type Guard = OwnedHandle;
    const CPU: &str = "windows-job";
    fn limit(state: &Path, percent: u32) -> Result<OwnedHandle> {
        use std::hash::{Hash, Hasher};
        let mut hash = std::hash::DefaultHasher::new();
        state.canonicalize()?.hash(&mut hash);
        let name: Vec<u16> = format!("Local\\shared-build-cache-{:016x}", hash.finish())
            .encode_utf16()
            .chain([0])
            .collect();
        let handle = configure(name.as_ptr(), percent)?;
        unsafe {
            let job = handle.as_raw_handle();
            let mut member = 0;
            let pid = GetCurrentProcess();
            if IsProcessInJob(pid, job, &mut member) == 0
                || (member == 0 && AssignProcessToJobObject(job, pid) == 0)
            {
                return Err(io::Error::last_os_error().into());
            }
            Ok(handle)
        }
    }

    fn hard_cap_supported(percent: u32) -> bool {
        configure(std::ptr::null(), percent).is_ok()
    }
    fn pressure(previous: &mut Option<[u64; 2]>) -> Result<Level> {
        let mut memory = MEMORYSTATUSEX {
            dwLength: size_of::<MEMORYSTATUSEX>() as u32,
            ..Default::default()
        };
        let (mut idle, mut kernel, mut user) = (
            FILETIME::default(),
            FILETIME::default(),
            FILETIME::default(),
        );
        unsafe {
            if GlobalMemoryStatusEx(&mut memory) == 0
                || GetSystemTimes(&mut idle, &mut kernel, &mut user) == 0
            {
                return Err(io::Error::last_os_error().into());
            }
        }
        let ticks = |x: FILETIME| (u64::from(x.dwHighDateTime) << 32) | u64::from(x.dwLowDateTime);
        let total = ticks(kernel) + ticks(user);
        let idle = ticks(idle);
        let busy = previous.replace([total, idle]).is_some_and(|[t, i]| {
            let delta = total.saturating_sub(t);
            delta > 0 && idle.saturating_sub(i) < delta / 10
        });
        Ok(
            if memory.dwMemoryLoad >= 95 && memory.ullAvailPhys < (1536 << 20) {
                Level::Hold
            } else if memory.dwMemoryLoad >= 85 || busy {
                Level::Busy
            } else {
                Level::Normal
            },
        )
    }
}
