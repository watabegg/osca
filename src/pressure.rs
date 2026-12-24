//! Only the front of the queue samples while blocked by pressure.
use crate::{config::Config, queue::now};
use anyhow::{ensure, Result};
use serde::{Deserialize, Serialize};
use std::{fs, path::Path};
#[derive(Debug, Copy, Clone, Serialize, Deserialize)]
pub struct Sample {
    pub available_kib: u64,
    pub cpu: f64,
    pub memory: f64,
    pub io: f64,
}
#[derive(Debug, Copy, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum Level {
    #[default]
    Normal,
    Busy,
    Hold,
}
impl Level {
    pub fn slots(self, configured: usize) -> usize {
        match self {
            Self::Hold => 0,
            Self::Busy => 1,
            Self::Normal => configured,
        }
    }
}
pub fn decide(x: Sample, previous: Level) -> Level {
    let gib = x.available_kib as f64 / (1024. * 1024.);
    if gib < 1.5 && x.memory >= 1. {
        return Level::Hold;
    }
    if previous == Level::Hold {
        return if gib >= 3. && x.memory < 0.1 {
            Level::Busy
        } else {
            Level::Hold
        };
    }
    if gib < 4. || x.cpu >= 30. || x.io >= 10. || x.memory >= 0.25 {
        return Level::Busy;
    }
    if previous == Level::Busy && !(gib >= 5. && x.cpu < 15. && x.io < 5. && x.memory < 0.1) {
        return Level::Busy;
    }
    Level::Normal
}
fn read() -> Option<Sample> {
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
#[derive(Serialize, Deserialize)]
pub struct State {
    pub mode: String,
    pub at: u64,
    pub boot: String,
    pub sample: Option<Sample>,
    pub level: Level,
}
impl State {
    pub fn previous(&self, t: u64, boot: &str) -> Level {
        if self.boot == boot && t.checked_sub(self.at).is_some_and(|d| d <= 30000) {
            self.level
        } else {
            Level::Normal
        }
    }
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
