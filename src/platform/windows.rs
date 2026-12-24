//! The launcher joins the shared job before spawning. Children inherit the
//! membership without a race between process creation and assignment.
use anyhow::{ensure, Result};
use sbc_core::scheduler::pressure::Level;
use std::{
    io,
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    path::Path,
    time::Duration,
};
use windows_sys::Win32::{
    Foundation::*,
    System::{JobObjects::*, SystemInformation::*, Threading::*},
};

pub const CPU: &str = "windows-job";
pub fn home() -> Option<std::path::PathBuf> {
    std::env::var_os("LOCALAPPDATA").map(|p| Path::new(&p).join("shared-build-cache"))
}

fn rate(percent: u32, cpus: u32) -> u32 {
    ((u64::from(percent) * 100) / u64::from(cpus.max(1))).clamp(1, 10000) as u32
}
pub fn limit(state: &Path, percent: u32) -> Result<OwnedHandle> {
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

pub fn hard_cap_supported(percent: u32) -> bool {
    configure(std::ptr::null(), percent).is_ok()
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
pub fn pressure(previous: &mut Option<[u64; 2]>) -> Result<Level> {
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
#[test]
fn aggregate_quota() {
    assert_eq!(rate(800, 16), 5000);
    assert_eq!(rate(800, 4), 10000);
    assert_eq!(rate(50, 8), 625);
}
pub fn alias(binary: &Path, dest: &Path) -> io::Result<()> {
    std::fs::hard_link(binary, dest)
}

// A private nested job tracks this build, independently of the shared CPU job.
pub struct Tree(OwnedHandle);
impl crate::app::desktop::supervision::ProcessTree for Tree {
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
