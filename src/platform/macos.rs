//! Darwin has no equivalent of a shared cgroup CPU quota here. Reduce build
//! priority and rely on worker limits and pressure-based admission.
use anyhow::Result;
use sbc_core::scheduler::pressure::Level;
use std::{
    io,
    os::fd::{AsRawFd, FromRawFd, OwnedFd},
    path::Path,
    time::Duration,
};

pub const CPU: &str = "worker-limits-and-nice";
pub fn home() -> Option<std::path::PathBuf> {
    std::env::var_os("HOME")
        .map(|p| Path::new(&p).join("Library/Application Support/shared-build-cache"))
}
pub fn limit(_: &Path, _: u32) -> Result<()> {
    unsafe {
        let current = libc::getpriority(libc::PRIO_PROCESS, 0);
        if current < 5 && libc::setpriority(libc::PRIO_PROCESS, 0, 5) != 0 {
            return Err(io::Error::last_os_error().into());
        }
    }
    Ok(())
}
pub fn pressure(_: &mut Option<[u64; 2]>) -> Result<Level> {
    let mut load = 0.;
    let mut memory = 0i32;
    let mut len = size_of_val(&memory);
    unsafe {
        if libc::sysctlbyname(
            c"kern.memorystatus_vm_pressure_level".as_ptr(),
            (&mut memory as *mut i32).cast(),
            &mut len,
            std::ptr::null_mut(),
            0,
        ) != 0
            || libc::getloadavg(&mut load, 1) != 1
        {
            return Err(io::Error::last_os_error().into());
        }
    }
    let cores = std::thread::available_parallelism()?.get();
    Ok(if memory & 4 != 0 {
        Level::Hold
    } else if memory & 2 != 0 || load >= cores as f64 {
        Level::Busy
    } else {
        Level::Normal
    })
}
pub fn wait(pids: &[u32], timeout: Duration) -> io::Result<()> {
    let k = unsafe { libc::kqueue() };
    if k < 0 {
        return Err(io::Error::last_os_error());
    }
    let k = unsafe { OwnedFd::from_raw_fd(k) };
    let changes: Vec<_> = pids
        .iter()
        .map(|pid| libc::kevent {
            ident: *pid as usize,
            filter: libc::EVFILT_PROC,
            flags: libc::EV_ADD | libc::EV_ONESHOT,
            fflags: libc::NOTE_EXIT,
            data: 0,
            udata: std::ptr::null_mut(),
        })
        .collect();
    let mut event = std::mem::MaybeUninit::uninit();
    let ts = libc::timespec {
        tv_sec: timeout.as_secs() as _,
        tv_nsec: timeout.subsec_nanos() as _,
    };
    let n = unsafe {
        libc::kevent(
            k.as_raw_fd(),
            changes.as_ptr(),
            changes.len() as _,
            event.as_mut_ptr(),
            1,
            &ts,
        )
    };
    if n < 0 {
        let e = io::Error::last_os_error();
        if e.raw_os_error() != Some(libc::ESRCH) {
            return Err(e);
        }
    }
    if n > 0 {
        let event = unsafe { event.assume_init() };
        if event.flags & libc::EV_ERROR != 0
            && event.data != 0
            && event.data != libc::ESRCH as isize
        {
            return Err(io::Error::from_raw_os_error(event.data as i32));
        }
    }
    Ok(())
}

pub fn hard_cap_supported(_: u32) -> bool {
    false
}
pub fn alias(_binary: &Path, dest: &Path) -> io::Result<()> {
    std::os::unix::fs::symlink("build-cache", dest)
}

pub struct Tree(i32);
impl crate::app::desktop::supervision::ProcessTree for Tree {
    const BACKEND: &'static str = "noninteractive-process-group";
    fn attach() -> io::Result<Self> {
        unsafe {
            // Preserve terminal job control for interactive builds.
            if [0, 1, 2].into_iter().any(|fd| libc::isatty(fd) == 1) {
                return Err(io::ErrorKind::Unsupported.into());
            }
            if libc::setpgid(0, 0) != 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(Self(libc::getpid()))
        }
    }
    fn remaining(&self) -> io::Result<Vec<u32>> {
        let mut pids = [0i32; 128];
        let n = unsafe {
            libc::proc_listpgrppids(self.0, pids.as_mut_ptr().cast(), size_of_val(&pids) as i32)
        };
        if n < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(pids
            .into_iter()
            .filter(|pid| *pid > 0 && *pid != self.0)
            .map(|pid| pid as u32)
            .collect())
    }
}
