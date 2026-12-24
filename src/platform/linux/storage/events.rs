use crate::platform::linux::config::{self, Config};
use anyhow::Result;
use serde_json::Value;
use std::os::fd::AsRawFd;
pub fn record(c: &Config, event: Value) -> Result<()> {
    let dir = c.state_dir.join("events");
    config::directory(&dir)?;
    let guard = config::file(&dir.join("lock"))?;
    if unsafe { libc::flock(guard.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        return Ok(());
    }
    crate::app::events::append(&dir, config::file, event)
}
pub fn stats(c: &Config, hours: u64) -> Result<Value> {
    crate::app::events::stats(&c.state_dir, config::file, hours)
}
