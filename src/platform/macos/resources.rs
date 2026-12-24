//! Darwin has no equivalent of a shared cgroup CPU quota here. Reduce build
//! priority and rely on worker limits and pressure-based admission.
use anyhow::Result;
use sbc_core::scheduler::pressure::Level;
use std::{io, path::Path};

use crate::platform::contracts::ResourceController;
pub struct Resources;
impl ResourceController for Resources {
    type Guard = ();
    const CPU: &str = "worker-limits-and-nice";
    fn limit(_: &Path, _: u32) -> Result<()> {
        unsafe {
            let current = libc::getpriority(libc::PRIO_PROCESS, 0);
            if current < 5 && libc::setpriority(libc::PRIO_PROCESS, 0, 5) != 0 {
                return Err(io::Error::last_os_error().into());
            }
        }
        Ok(())
    }
    fn pressure(_: &mut Option<[u64; 2]>) -> Result<Level> {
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
    fn hard_cap_supported(_: u32) -> bool {
        false
    }
}
