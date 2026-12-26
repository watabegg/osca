//! A FIFO has one writer owner (plus its guardian) and no payload. Its last
//! writer disappearing wakes the next waiter, even when the owner was killed.
use crate::platform::linux::{
    config::{self, Config},
    runner::{cancel, Signals},
};
use anyhow::{ensure, Result};
use sbc_core::scheduler::budget::{Head, Load, Reservation};
use serde::{Deserialize, Serialize};
use std::{
    ffi::CString,
    fs::{self, File, OpenOptions},
    io::{self, Read},
    os::{
        fd::{AsRawFd, RawFd},
        unix::{
            ffi::OsStrExt,
            fs::{FileTypeExt, MetadataExt, OpenOptionsExt},
        },
    },
    path::{Path, PathBuf},
    thread::sleep,
    time::{Duration, Instant},
};
pub const TOKEN: &str = "SBC_BUILD_TICKET";
pub fn now() -> u64 {
    unsafe {
        let mut t = std::mem::zeroed();
        libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut t);
        t.tv_sec as u64 * 1000 + t.tv_nsec as u64 / 1000000
    }
}
pub fn root(c: &Config) -> PathBuf {
    c.state_dir.join("admission-v2")
}
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Job {
    pub reservation: Option<Reservation>,
    #[serde(default)]
    pub passed: bool,
    pub pid: u32,
    pub tool: String,
    pub command: String,
    pub queued: u64,
    pub started: Option<u64>,
    pub deadline: u64,
    pub scope: String,
}
pub struct Lease {
    pub fd: File,
    pub path: PathBuf,
    pub job: Job,
}
fn create_fifo(path: &Path) -> io::Result<File> {
    let c = CString::new(path.as_os_str().as_bytes())?;
    if unsafe { libc::mkfifo(c.as_ptr(), 0o600) } != 0 {
        return Err(io::Error::last_os_error());
    }
    let fd = OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW)
        .open(path);
    if fd.is_err() {
        let _ = fs::remove_file(path);
    }
    fd
}
pub fn probe(root: &Path) -> bool {
    let p = root.join(format!(".probe-{}-{}", std::process::id(), clock_id()));
    create_fifo(&p).is_ok() && fs::remove_file(p).is_ok()
}
impl Lease {
    pub fn key(&self) -> String {
        self.path
            .file_name()
            .unwrap()
            .to_string_lossy()
            .into_owned()
    }
    pub fn save(&self) -> Result<()> {
        let tmp = self.path.with_extension("tmp");
        fs::write(&tmp, serde_json::to_vec(&self.job)?)?;
        fs::rename(tmp, self.path.with_extension("json"))?;
        Ok(())
    }
    fn new(root: &Path, kind: &str, job: Job) -> Result<Self> {
        let key = format!("{kind}-{:020}-{:010}", clock_id(), std::process::id());
        let path = root.join(key);
        let fd = create_fifo(&path)?;
        let t = Self { fd, path, job };
        t.save()?;
        Ok(t)
    }
    // Only remove a waiting ticket. The running ticket can still have a guardian.
    fn retire(self) {
        let _ = fs::remove_file(&self.path);
        let _ = fs::remove_file(self.path.with_extension("json"));
    }
}
fn clock_id() -> u64 {
    unsafe {
        let mut t = std::mem::zeroed();
        libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut t);
        t.tv_sec as u64 * 1_000_000_000 + t.tv_nsec as u64
    }
}
pub fn lock(root: &Path) -> Result<File> {
    config::directory(root)?;
    ensure!(
        root.symlink_metadata()?.mode() & 0o077 == 0,
        "insecure queue directory"
    );
    let f = File::open(root)?;
    let limit = Instant::now() + Duration::from_millis(500);
    // Spread retries under a stalled owner. Keep the common hand-off short.
    let mut delay = Duration::from_micros(500 + u64::from(std::process::id() % 500));
    loop {
        if unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
            return Ok(f);
        }
        let e = io::Error::last_os_error();
        if e.kind() != io::ErrorKind::WouldBlock || Instant::now() >= limit {
            return Err(e.into());
        }
        sleep(delay.min(limit.saturating_duration_since(Instant::now())));
        delay = (delay * 2).min(Duration::from_millis(32));
    }
}
pub struct Active {
    pub key: String,
    pub job: Job,
    reader: File,
}
pub fn scan(root: &Path) -> Result<Vec<Active>> {
    let mut found = vec![];
    for e in fs::read_dir(root)? {
        let e = e?;
        let key = e.file_name().to_string_lossy().into_owned();
        if !["q-", "b-", "u-", "p-"].iter().any(|x| key.starts_with(x)) || key.contains('.') {
            continue;
        }
        let path = e.path();
        let mut fd = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(&path)?;
        let m = fd.metadata()?;
        ensure!(
            m.file_type().is_fifo() && m.uid() == unsafe { libc::geteuid() },
            "bad ticket"
        );
        // A peer can have gone away *before* open. poll alone misses this case.
        match fd.read(&mut [0u8]) {
            Ok(0) => {
                fs::remove_file(&path)?;
                let _ = fs::remove_file(path.with_extension("json"));
                continue;
            }
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => (),
            _ => anyhow::bail!("unexpected ticket payload"),
        }
        let job: Job = serde_json::from_slice(&fs::read(path.with_extension("json"))?)?;
        if key.starts_with("q-") && now() >= job.deadline {
            fs::remove_file(&path)?;
            let _ = fs::remove_file(path.with_extension("json"));
            continue;
        }
        found.push(Active {
            key,
            job,
            reader: fd,
        });
    }
    found.sort_by(|a, b| a.key.cmp(&b.key));
    Ok(found)
}
pub struct Admission {
    pub level: Option<crate::platform::linux::pressure::Level>,
    // Nested jobs share the parent FIFO, without rewriting its scope or timing.
    pub inherited: Option<File>,
    pub lease: Option<Lease>,
    pub preparing: Option<Lease>,
}
pub enum Decision {
    Go(Box<Admission>),
    Exit(i32),
}
fn busy(reason: &str) -> Decision {
    eprintln!("build-cache: {reason}");
    Decision::Exit(75)
}
pub fn enter(
    c: &Config,
    tool: &str,
    command: &str,
    batch: bool,
    sig: &Signals,
    reservation: Option<Reservation>,
) -> Result<Decision> {
    enter_with(
        c,
        tool,
        command,
        batch,
        sig,
        reservation,
        crate::platform::linux::pressure::sample,
    )
}

fn enter_with(
    c: &Config,
    tool: &str,
    command: &str,
    batch: bool,
    sig: &Signals,
    reservation: Option<Reservation>,
    mut sample: impl FnMut(&Config, &Path) -> Result<crate::platform::linux::pressure::Level>,
) -> Result<Decision> {
    let root = root(c);
    let mut ticket = None::<Lease>;
    crate::platform::linux::pressure::mode(c)?;
    let queued = now();
    let deadline = queued + c.build_limits.wait_seconds * 1000;
    let mut job = Job {
        reservation,
        passed: false,
        pid: std::process::id(),
        tool: tool.into(),
        command: command.into(),
        queued,
        deadline,
        started: None,
        scope: "pending".into(),
    };
    loop {
        let guard = match lock(&root) {
            Ok(g) => g,
            Err(e)
                if e.downcast_ref::<io::Error>()
                    .is_some_and(|e| e.kind() == io::ErrorKind::WouldBlock) =>
            {
                return Ok(busy("queue busy"))
            }
            Err(e) => return Err(e),
        };
        let jobs = scan(&root)?;
        if let Ok(parent) = std::env::var(TOKEN) {
            if jobs.iter().any(|j| {
                j.key == parent
                    && j.job.started.is_some()
                    && !j.key.starts_with("p-")
                    && (j.job.scope != "ok"
                        || crate::platform::linux::scope::inside(std::process::id()))
            }) {
                return Ok(Decision::Go(Box::new(Admission {
                    inherited: Some(
                        OpenOptions::new()
                            .write(true)
                            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
                            .open(root.join(parent))?,
                    ),
                    lease: None,
                    preparing: None,
                    level: None,
                })));
            }
        }
        if now() >= deadline {
            return Ok(busy("build queue wait expired"));
        }
        let waiting = jobs
            .iter()
            .filter(|a| a.key.starts_with("q-"))
            .collect::<Vec<_>>();
        let before = if let Some(t) = &ticket {
            let Some(idx) = waiting.iter().position(|a| a.key == t.key()) else {
                return Ok(busy("expired ticket"));
            };
            &waiting[..idx]
        } else {
            &waiting[..]
        };
        let running = jobs
            .iter()
            .filter(|a| a.key.starts_with("b-"))
            .collect::<Vec<_>>();
        let prep = jobs
            .iter()
            .filter(|a| a.key.starts_with("p-"))
            .collect::<Vec<_>>();
        use crate::platform::linux::pressure::Level;
        let backfill = c.build_limits.prediction.is_some()
            && before.len() == 1
            && !before[0].job.passed
            && reservation.is_some_and(|r| r.trusted);
        let level = if !batch || before.is_empty() || backfill {
            sample(c, &root).unwrap_or_else(|e| {
                eprintln!("build-cache: pressure unavailable: {e}");
                Level::Normal
            })
        } else {
            Level::Normal
        };
        use sbc_core::scheduler::admission::{Action, Demand};
        let demand = Demand {
            batch,
            ahead: before.len(),
            running: running.len(),
            preparing: prep.len(),
            other: jobs.iter().filter(|a| a.key.starts_with("u-")).count(),
        };
        let mut load = Load::default();
        for j in &running {
            load.add(j.job.reservation.or_else(|| c.build_limits.reserve(None)))
        }
        let head = before.first().map(|j| Head {
            reservation: j.job.reservation,
            age_ms: now().saturating_sub(j.job.queued),
            passed: j.job.passed,
        });
        match demand.decide(&c.build_limits, level, load, reservation, head) {
            Action::Reject => return Ok(busy("startup limit")),
            Action::Wait => (),
            Action::Start => {
                if batch && !before.is_empty() {
                    let first = before[0];
                    let mut updated = first.job.clone();
                    updated.passed = true;
                    let mut tmp = tempfile::NamedTempFile::new_in(&root)?;
                    serde_json::to_writer(tmp.as_file_mut(), &updated)?;
                    tmp.persist(root.join(&first.key).with_extension("json"))?;
                }
                job.started = Some(now());
                let lease = Lease::new(&root, if batch { "b" } else { "u" }, job.clone())?;
                let preparing = Lease::new(&root, "p", job)?;
                if let Some(t) = ticket {
                    t.retire()
                }
                return Ok(Decision::Go(Box::new(Admission {
                    inherited: None,
                    lease: Some(lease),
                    preparing: Some(preparing),
                    level: Some(level),
                })));
            }
        }
        if ticket.is_none() {
            if waiting.len() >= sbc_core::scheduler::admission::MAX_WAITING {
                return Ok(busy("queue full"));
            }
            ticket = Some(Lease::new(&root, "q", job.clone())?);
            eprintln!("build-cache: waiting for slot ({tool} {command})");
        }
        let mut until = deadline;
        if before.is_empty() && level != Level::Normal {
            until = until.min(now() + 1000);
        }
        let watch: Vec<RawFd> = if let Some(prev) = before.last() {
            until = until.min(prev.job.deadline);
            let mut watchers = vec![prev.reader.as_raw_fd()];
            if backfill && level == Level::Normal {
                watchers.extend(running.iter().chain(&prep).map(|j| j.reader.as_raw_fd()))
            }
            watchers
        } else {
            running
                .iter()
                .chain(&prep)
                .map(|j| j.reader.as_raw_fd())
                .collect()
        };
        // Release unrelated read ends before sleeping. Active metadata is no longer needed.
        let _watched: Vec<_> = jobs
            .into_iter()
            .filter(|j| watch.contains(&j.reader.as_raw_fd()))
            .collect();
        drop(guard);
        let event = sig.next(
            &watch,
            until.saturating_sub(now()).min(i32::MAX as u64) as i32,
        )?;
        if cancel(event) {
            return Ok(Decision::Exit(128 + event));
        }
        if event == libc::SIGTSTP {
            drop(ticket.take());
            unsafe {
                libc::raise(libc::SIGSTOP);
            }
        }
    }
}

#[cfg(test)]
mod tests;
