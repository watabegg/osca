//! Only the front of the queue samples while blocked by pressure.
use crate::platform::linux::{config::Config, queue::now};
use anyhow::{ensure, Result};
pub use sbc_core::scheduler::pressure::{decide, Level, Sample, State};
use std::{fs, path::Path};
pub fn read() -> Option<Sample> {
    let psi = |name: &str, kind: &str| -> Option<f64> {
        let raw = fs::read_to_string(format!("/proc/pressure/{name}")).ok()?;
        let n = raw
            .lines()
            .find(|l| l.starts_with(kind))?
            .split_whitespace()
            .find_map(|s| s.strip_prefix("avg10="))?
            .parse()
            .ok()?;
        (0.0..=100.).contains(&n).then_some(n)
    };
    let mem = fs::read_to_string("/proc/meminfo").ok()?;
    Some(Sample {
        available_kib: mem
            .lines()
            .find_map(|l| l.strip_prefix("MemAvailable:"))?
            .split_whitespace()
            .next()?
            .parse()
            .ok()?,
        cpu: psi("cpu", "some")?,
        memory: psi("memory", "full")?,
        io: psi("io", "some")?,
    })
}
pub fn mode(c: &Config) -> Result<String> {
    if let Ok(mode) = std::env::var("SBC_PREVIEW_PRESSURE") {
        ensure!(
            matches!(mode.as_str(), "off" | "observe" | "admission"),
            "invalid SBC_PREVIEW_PRESSURE"
        );
        return Ok(mode);
    }
    let p = c.state_dir.join("pressure-mode");
    if !p.try_exists()? {
        return Ok("off".into());
    }
    let s = fs::read_to_string(p)?.trim().to_string();
    ensure!(
        matches!(s.as_str(), "admission" | "observe" | "off"),
        "invalid pressure-mode"
    );
    Ok(s)
}
pub fn sample(c: &Config, root: &Path) -> Result<Level> {
    sample_with(mode(c)?, root, read)
}
pub fn sample_with(
    mode: String,
    root: &Path,
    read: impl FnOnce() -> Option<Sample>,
) -> Result<Level> {
    if mode == "off" {
        return Ok(Level::Normal);
    }
    let at = now();
    let p = root.join("pressure.json");
    let boot = fs::read_to_string("/proc/sys/kernel/random/boot_id")?
        .trim()
        .to_string();
    let previous = fs::read(&p)
        .ok()
        .and_then(|b| serde_json::from_slice::<State>(&b).ok())
        .map(|s| s.previous(at, &boot))
        .unwrap_or_default();
    let sample = read();
    let level = sample.map(|x| decide(x, previous)).unwrap_or_default();
    let enforce = mode == "admission";
    let tmp = root.join("pressure.tmp");
    fs::write(
        &tmp,
        serde_json::to_vec(&State {
            mode,
            at,
            boot,
            sample,
            level,
        })?,
    )?;
    fs::rename(tmp, p)?;
    Ok(if enforce { level } else { Level::Normal })
}
