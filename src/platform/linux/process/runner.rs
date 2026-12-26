//! Linux-only synchronous job control. No threads can be running across fork.
use crate::platform::linux::guardian;
use anyhow::Result;
use libc::*;
use std::{
    fs::File,
    io::{self, Read, Write},
    mem::zeroed,
    os::{
        fd::{AsRawFd, FromRawFd, RawFd},
        unix::{net::UnixStream, process::CommandExt},
    },
    process::Command,
    thread::sleep,
    time::{Duration, Instant},
};
pub struct Signals {
    fd: File,
    old: sigset_t,
}
impl Signals {
    pub fn new() -> Result<Self> {
        unsafe {
            let mut mask = zeroed();
            let mut old = zeroed();
            sigemptyset(&mut mask);
            for sig in [SIGTERM, SIGINT, SIGHUP, SIGQUIT, SIGCHLD, SIGTSTP, SIGCONT] {
                sigaddset(&mut mask, sig);
            }
            if sigprocmask(SIG_BLOCK, &mask, &mut old) < 0 {
                return Err(io::Error::last_os_error().into());
            }
            let fd = signalfd(-1, &mask, SFD_CLOEXEC | SFD_NONBLOCK);
            if fd < 0 {
                return Err(io::Error::last_os_error().into());
            }
            Ok(Self {
                fd: File::from_raw_fd(fd),
                old,
            })
        }
    }
    pub fn next(&self, wait: &[RawFd], timeout: i32) -> Result<i32> {
        let mut fds: Vec<_> = std::iter::once(self.fd.as_raw_fd())
            .chain(wait.iter().copied())
            .map(|fd| pollfd {
                fd,
                events: POLLIN,
                revents: 0,
            })
            .collect();
        unsafe {
            if poll(fds.as_mut_ptr(), fds.len() as _, timeout) < 0 {
                let e = io::Error::last_os_error();
                if e.kind() == io::ErrorKind::Interrupted {
                    return Ok(0);
                }
                return Err(e.into());
            }
            if fds[0].revents == 0 {
                return Ok(0);
            }
            let mut info: signalfd_siginfo = zeroed();
            if read(
                fds[0].fd,
                (&mut info as *mut signalfd_siginfo).cast(),
                size_of::<signalfd_siginfo>(),
            ) < 0
            {
                return Err(io::Error::last_os_error().into());
            }
            Ok(info.ssi_signo as i32)
        }
    }
    pub fn restore(&self) {
        unsafe {
            sigprocmask(SIG_SETMASK, &self.old, std::ptr::null_mut());
        }
    }
}
impl Drop for Signals {
    fn drop(&mut self) {
        self.restore()
    }
}
pub fn cancel(sig: i32) -> bool {
    matches!(sig, SIGINT | SIGTERM | SIGHUP | SIGQUIT)
}
fn foreground(p: i32) {
    unsafe {
        let old = signal(SIGTTOU, SIG_IGN);
        tcsetpgrp(0, p);
        signal(SIGTTOU, old);
    }
}
fn send(group: i32, sig: i32) {
    unsafe {
        kill(-group, sig);
    }
}
#[derive(Default)]
pub struct Measurement {
    pub elapsed_us: u64,
    pub usage: sbc_core::prediction::Usage,
}
fn reap(pid: i32) -> Option<rusage> {
    unsafe {
        let mut usage = zeroed();
        loop {
            if wait4(pid, std::ptr::null_mut(), 0, &mut usage) == pid {
                return Some(usage);
            }
            if io::Error::last_os_error().kind() != io::ErrorKind::Interrupted {
                return None;
            }
        }
    }
}
fn terminate(pid: i32, sig: i32) {
    send(pid, sig);
    send(pid, SIGCONT);
    let end = Instant::now() + Duration::from_millis(500);
    while guardian::live(pid) {
        if Instant::now() >= end {
            send(pid, SIGKILL)
        }
        sleep(Duration::from_millis(15))
    }
}
pub fn run(
    cmd: &mut Command,
    signals: &Signals,
    keep: &[RawFd],
    measurement: &mut Measurement,
    prepare: impl FnOnce(i32) -> Result<Option<std::path::PathBuf>>,
) -> Result<i32> {
    let (mut parent, mut child) = UnixStream::pair()?;
    let pg = unsafe { getpgrp() };
    let fg = unsafe { tcgetpgrp(0) };
    let pid = unsafe { fork() };
    if pid < 0 {
        return Err(io::Error::last_os_error().into());
    }
    if pid == 0 {
        drop(parent);
        unsafe {
            if setpgid(0, 0) < 0 {
                _exit(126)
            }
        }
        let mut gate = [0];
        if child.read_exact(&mut gate).is_err() || gate != [1] {
            unsafe { _exit(125) }
        }
        drop(child);
        signals.restore();
        unsafe {
            signal(SIGPIPE, SIG_DFL);
        }
        let e = cmd.exec();
        eprintln!("build-cache: {e}");
        unsafe { _exit(127) }
    }
    drop(child);
    unsafe {
        setpgid(pid, pid);
    }
    let mut guard = None;
    let result = (|| -> Result<i32> {
        guard = Some(guardian::start(pid, keep)?);
        let scope = prepare(pid)?;
        if fg == pg {
            foreground(pid)
        }
        let sig = signals.next(&[], 0)?;
        if cancel(sig) {
            return Ok(128 + sig);
        }
        let start = Instant::now();
        parent.write_all(&[1])?;
        loop {
            let mut info: siginfo_t = unsafe { zeroed() };
            let r = unsafe {
                waitid(
                    P_PID,
                    pid as _,
                    &mut info,
                    WEXITED | WSTOPPED | WCONTINUED | WNOHANG | WNOWAIT,
                )
            };
            if r < 0 {
                return Err(io::Error::last_os_error().into());
            }
            if unsafe { info.si_pid() } != 0 {
                let status = unsafe { info.si_status() };
                match info.si_code {
                    CLD_EXITED => {
                        measurement.elapsed_us = start.elapsed().as_micros() as u64;
                        measurement.usage.cgroup_peak_bytes = scope.and_then(|p| {
                            std::fs::read_to_string(p.join("memory.peak"))
                                .ok()?
                                .trim()
                                .parse()
                                .ok()
                        });
                        return Ok(status);
                    }
                    CLD_KILLED | CLD_DUMPED => return Ok(128 + status),
                    CLD_STOPPED | CLD_CONTINUED => {
                        let event = if info.si_code == CLD_STOPPED {
                            WSTOPPED
                        } else {
                            WCONTINUED
                        };
                        unsafe {
                            waitid(P_PID, pid as _, &mut info, event | WNOHANG);
                        }
                        if event == WSTOPPED {
                            if unsafe { tcgetpgrp(0) } == pid {
                                foreground(pg)
                            }
                            if unsafe { tcgetpgrp(0) } != pg || status != SIGTTIN {
                                unsafe {
                                    raise(SIGSTOP);
                                }
                            }
                            // fg transfers the TTY to us first. bg resumes without
                            // taking it. A background read can stop the group again.
                            if unsafe { tcgetpgrp(0) } == pg {
                                foreground(pid);
                            }
                            send(pid, SIGCONT);
                        }
                        continue;
                    }
                    _ => {}
                }
            }
            let sig = signals.next(&[], -1)?;
            if cancel(sig) {
                terminate(pid, sig);
                return Ok(128 + sig);
            }
            if sig == SIGTSTP {
                send(pid, SIGTSTP)
            }
        }
    })();
    drop(parent);
    if guardian::live(pid) {
        terminate(pid, SIGTERM);
    }
    if unsafe { tcgetpgrp(0) } == pid {
        foreground(pg)
    }
    if let Some(u) = reap(pid) {
        let micros = |t: timeval| t.tv_sec as u64 * 1_000_000 + t.tv_usec as u64;
        measurement.usage.cpu_us = Some(micros(u.ru_utime) + micros(u.ru_stime));
        measurement.usage.peak_bytes = (u.ru_maxrss > 0).then_some(u.ru_maxrss as u64 * 1024);
    }
    if let Some((g, mut pipe)) = guard {
        let _ = pipe.write_all(&[1]);
        drop(pipe);
        reap(g);
    }
    result
}
