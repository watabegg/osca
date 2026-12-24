//! Transfer a granted ticket to a separate supervisor *before* the tool starts.
//! A cancelled waiter never creates a supervisor. The launcher retains the old
//! lease until exit, so an interrupted handoff either succeeds or starts no tool.
use super::queue;
use crate::platform::native;
use anyhow::{ensure, Result};
use std::{
    env,
    fs::File,
    io,
    path::Path,
    process::{Command, ExitStatus},
    time::Duration,
};
use tempfile::NamedTempFile;

pub const HANDOFF: &str = "SBC_HANDOFF";
pub trait ProcessTree: Sized {
    const BACKEND: &'static str;
    fn attach() -> io::Result<Self>;
    fn remaining(&self) -> io::Result<Vec<u32>>;
}
pub fn delegate(owner: &NamedTempFile, wait: u128) -> Result<i32> {
    let mut launcher = Command::new(env::current_exe()?);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        launcher.arg0(env::args_os().next().unwrap());
    }
    let key = owner.path().file_name().unwrap().to_string_lossy();
    let status = launcher
        .args(env::args_os().skip(1))
        .env(HANDOFF, format!("{key}:{wait}"))
        .status()?;
    Ok(exit_code(status))
}
pub fn accept(root: &Path, value: &str) -> Result<(NamedTempFile, String, u128)> {
    let (key, wait) = value
        .split_once(':')
        .ok_or_else(|| anyhow::anyhow!("bad handoff"))?;
    ensure!(
        key.starts_with("lease-") && key.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-'),
        "bad handoff"
    );
    let wait = wait.parse()?;
    Ok((queue::takeover(root, key)?, key.into(), wait))
}
pub fn drain<T: ProcessTree>(root: &Path, key: &str, tree: &T) -> io::Result<()> {
    // Daemons intentionally started by a normally completing command must not
    // pin its slot. Only drain descendants when the outer launcher disappeared.
    let path = root.join(key);
    match File::options().read(true).write(true).open(&path) {
        Ok(file) => match file.try_lock() {
            Err(std::fs::TryLockError::WouldBlock) => return Ok(()),
            Err(std::fs::TryLockError::Error(e)) => return Err(e),
            Ok(()) => {
                drop(file);
                let _ = std::fs::remove_file(path);
            }
        },
        Err(e) if e.kind() == io::ErrorKind::NotFound => (),
        Err(e) => return Err(e),
    }
    loop {
        let pids = tree.remaining()?;
        if pids.is_empty() {
            return Ok(());
        }
        native::wait(&pids, Duration::from_secs(60))?;
    }
}
pub fn exit_code(status: ExitStatus) -> i32 {
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        status
            .code()
            .unwrap_or_else(|| 128 + status.signal().unwrap_or(1))
    }
    #[cfg(windows)]
    {
        status.code().unwrap_or(1)
    }
}
