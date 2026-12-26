//! Transactions hold the registry lock only while changing the queue. Each
//! entry is backed by a separate lock, automatically released on process exit.
//! Block on OS process notifications outside the transaction, not a scan loop.
use super::{file, Settings};
use crate::platform::contracts::ResourceController;
use crate::platform::native;
use anyhow::{ensure, Context, Result};
use sbc_core::scheduler::budget::{Head, Load, Reservation};
use sbc_core::scheduler::{
    admission::{Action, Demand, MAX_WAITING},
    pressure::Level,
};
use serde::{Deserialize, Serialize};
use std::{
    env,
    fs::{self, File, TryLockError},
    io,
    path::Path,
    time::{Duration, Instant},
};
use tempfile::NamedTempFile;
pub const TOKEN: &str = "SBC_BUILD_TICKET";

#[derive(Serialize, Deserialize)]
pub struct Job {
    reservation: Option<Reservation>,
    #[serde(default)]
    queued_ms: u64,
    #[serde(default)]
    passed: bool,
    pub pid: u32,
    pub tool: String,
    pub command: String,
    pub batch: bool,
    level: Option<Level>,
    pub running: bool,
    pub supervision: Option<String>,
    pub cpu_control: Option<String>,
    key: String,
}
#[derive(Serialize, Deserialize, Default)]
pub(super) struct Registry {
    pub jobs: Vec<Job>,
    pub cpu: Option<[u64; 2]>,
}

impl Registry {
    fn load(dir: &Path) -> Result<Self> {
        let mut state: Self = match fs::read(dir.join("jobs.json")) {
            Ok(data) => serde_json::from_slice(&data)?,
            Err(e) if e.kind() == io::ErrorKind::NotFound => Self::default(),
            Err(e) => return Err(e.into()),
        };
        let mut active = vec![];
        for j in state.jobs {
            ensure!(
                j.key.starts_with("lease-")
                    && j.key
                        .bytes()
                        .all(|x| x.is_ascii_alphanumeric() || x == b'-'),
                "invalid job key"
            );
            let path = dir.join(&j.key);
            let f = match File::options().read(true).write(true).open(&path) {
                Ok(f) => f,
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                Err(e) => return Err(e.into()),
            };
            match f.try_lock() {
                Err(TryLockError::WouldBlock) => active.push(j),
                Err(TryLockError::Error(e)) => return Err(e.into()),
                Ok(()) => {
                    drop(f);
                    let _ = fs::remove_file(path);
                }
            }
        }
        state.jobs = active;
        Ok(state)
    }
    fn save(&self, dir: &Path) -> Result<()> {
        let mut tmp = NamedTempFile::new_in(dir)?;
        serde_json::to_writer(&mut tmp, self)?;
        tmp.persist(dir.join("jobs.json"))?;
        Ok(())
    }
}
fn lock(dir: &Path) -> Result<File> {
    let guard = file(&dir.join("queue.lock"))?;
    guard.lock()?;
    Ok(guard)
}
pub fn snapshot(dir: &Path) -> Result<Registry> {
    let _guard = lock(dir)?;
    Registry::load(dir)
}
pub fn takeover(dir: &Path, key: &str) -> Result<NamedTempFile> {
    let _guard = lock(dir)?;
    let mut state = Registry::load(dir)?;
    let job = state
        .jobs
        .iter_mut()
        .find(|j| j.key == key && j.running && j.cpu_control.is_none())
        .context("launcher disappeared before handoff")?;
    let owner = tempfile::Builder::new().prefix("lease-").tempfile_in(dir)?;
    owner.as_file().lock()?;
    job.pid = std::process::id();
    job.key = owner
        .path()
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    state.save(dir)?;
    Ok(owner)
}
pub fn mark_control(
    dir: &Path,
    owner: &NamedTempFile,
    backend: &str,
    supervision: &str,
) -> Result<Option<Level>> {
    let _guard = lock(dir)?;
    let mut state = Registry::load(dir)?;
    let job = state
        .jobs
        .iter_mut()
        .find(|j| dir.join(&j.key) == owner.path())
        .context("lost active ticket")?;
    job.supervision = Some(supervision.into());
    job.cpu_control = Some(backend.to_owned());
    let level = job.level;
    state.save(dir)?;
    Ok(level)
}
pub enum Admission {
    Start(NamedTempFile),
    Inherited,
    Busy,
}
pub fn enter(
    dir: &Path,
    cfg: &Settings,
    tool: &str,
    command: &str,
    batch: bool,
    reservation: Option<Reservation>,
) -> Result<Admission> {
    let now = || {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64
    };
    let queued_ms = now();
    let deadline = Instant::now() + Duration::from_secs(cfg.build_limits.wait_seconds);
    let owner = tempfile::Builder::new().prefix("lease-").tempfile_in(dir)?;
    owner.as_file().lock()?;
    let key = owner
        .path()
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let parent = env::var(TOKEN).ok();
    let mut queued = false;
    loop {
        let guard = lock(dir)?;
        let mut state = Registry::load(dir)?;
        if !queued
            && state
                .jobs
                .iter()
                .any(|j| j.running && parent.as_ref() == Some(&j.key))
        {
            return Ok(Admission::Inherited);
        }
        if Instant::now() >= deadline {
            return Ok(Admission::Busy);
        }
        let active = state.jobs.iter().filter(|j| j.running);
        let ahead = state
            .jobs
            .iter()
            .take_while(|j| j.key != key)
            .filter(|j| !j.running)
            .count();
        let demand = Demand {
            batch,
            ahead,
            running: active.clone().filter(|j| j.batch).count(),
            other: active.filter(|j| !j.batch).count(),
            preparing: 0,
        };
        let level = if cfg.adaptive
            && (ahead == 0 || !batch || (ahead == 1 && reservation.is_some_and(|r| r.trusted)))
        {
            native::Resources::pressure(&mut state.cpu).unwrap_or_else(|e| {
                eprintln!("build-cache: pressure unavailable: {e}");
                Level::Normal
            })
        } else {
            Level::Normal
        };
        let mut load = Load::default();
        for j in state.jobs.iter().filter(|j| j.running && j.batch) {
            load.add(j.reservation.or_else(|| cfg.build_limits.reserve(None)))
        }
        let head = state.jobs.iter_mut().find(|j| !j.running);
        let candidate = head.as_ref().map(|j| Head {
            reservation: j.reservation,
            age_ms: now().saturating_sub(j.queued_ms),
            passed: j.passed,
        });
        let action = demand.decide(&cfg.build_limits, level, load, reservation, candidate);
        if batch && ahead == 1 && action == Action::Start {
            if let Some(j) = head {
                j.passed = true
            }
        }
        if action == Action::Reject || (!queued && action == Action::Wait && ahead >= MAX_WAITING) {
            return Ok(Admission::Busy);
        }
        if !queued {
            state.jobs.push(Job {
                reservation,
                queued_ms,
                passed: false,
                pid: std::process::id(),
                tool: tool.into(),
                command: command.into(),
                batch,
                running: false,
                level: None,
                supervision: None,
                cpu_control: None,
                key: key.clone(),
            });
        }
        let job = state
            .jobs
            .iter_mut()
            .find(|j| j.key == key)
            .ok_or_else(|| anyhow::anyhow!("lost queue ticket"))?;
        job.running = action == Action::Start;
        job.level = Some(level);
        if !queued || job.running || ahead == 0 {
            state.save(dir)?;
        }
        if action == Action::Start {
            return Ok(Admission::Start(owner));
        }
        let pids: Vec<_> = state
            .jobs
            .iter()
            .filter(|j| j.key != key && j.batch && j.running)
            .chain(
                state
                    .jobs
                    .iter()
                    .take_while(|j| j.key != key)
                    .filter(|j| !j.running),
            )
            .map(|j| j.pid)
            .collect();
        drop(guard);
        if !queued {
            eprintln!("build-cache: waiting for slot ({tool} {command})");
            queued = true;
        }
        let mut timeout = deadline.saturating_duration_since(Instant::now());
        if level != Level::Normal {
            timeout = timeout.min(Duration::from_secs(1));
        }
        if pids.is_empty() {
            std::thread::sleep(timeout);
        } else {
            native::wait(&pids, timeout)?;
        }
    }
}
