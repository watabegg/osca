use crate::platform::contracts::Periodic;
use anyhow::{ensure, Context, Result};
use std::{path::Path, process::Command};
pub struct Scheduler;
fn tasks() -> Result<Command> {
    let system = std::env::var_os("SystemRoot").context("missing SystemRoot")?;
    Ok(Command::new(
        Path::new(&system).join("System32/schtasks.exe"),
    ))
}
impl Periodic for Scheduler {
    const BACKEND: &'static str = "Task Scheduler";
    fn register(label: &str, exe: &Path) -> Result<()> {
        let action = format!(
            "\"{}\" scheduled-clean {}",
            exe.to_str().context("invalid executable path")?,
            label
        );
        let status = tasks()?
            .args([
                "/Create", "/SC", "HOURLY", "/MO", "3", "/IT", "/TN", label, "/TR", &action,
            ])
            .status()?;
        ensure!(status.success(), "task registration failed: {status}");
        Ok(())
    }
    fn remove(label: &str, _: &Path) -> Result<()> {
        let status = tasks()?.args(["/Delete", "/TN", label, "/F"]).status()?;
        ensure!(status.success(), "task removal failed: {status}");
        Ok(())
    }
}
