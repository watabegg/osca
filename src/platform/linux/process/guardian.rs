//! The launcher is single-threaded. Its monitor inherits only the lease FDs and
//! a private pipe. EOF (including SIGKILL) keeps the lease until the group dies.
use anyhow::Result;
use libc::*;
use std::{fs, io, os::fd::RawFd, thread::sleep, time::Duration};
fn stat(pid: i32) -> io::Result<(u8, i32, u64)> {
    let bytes = fs::read(format!("/proc/{pid}/stat"))?;
    let invalid = || io::Error::from(io::ErrorKind::InvalidData);
    let tail = bytes.rsplit(|c| *c == b')').next().ok_or_else(invalid)?;
    let v: Vec<_> = std::str::from_utf8(tail)
        .map_err(|_| invalid())?
        .split_whitespace()
        .collect();
    if v.len() < 20 {
        return Err(invalid());
    }
    Ok((
        v[0].as_bytes()[0],
        v[2].parse().map_err(|_| invalid())?,
        v[19].parse().map_err(|_| invalid())?,
    ))
}
pub fn live(group: i32) -> bool {
    !matches!(member(group), Ok(None))
}
fn member(group: i32) -> io::Result<Option<i32>> {
    let entries = fs::read_dir("/proc")?;
    for e in entries.flatten() {
        let Ok(pid) = e.file_name().to_string_lossy().parse::<i32>() else {
            continue;
        };
        if unsafe { getpgid(pid) } != group {
            continue;
        }
        match stat(pid) {
            Ok((b'Z' | b'X', _, _)) => (),
            Err(e) if e.kind() == io::ErrorKind::NotFound => (),
            _ => return Ok(Some(pid)),
        }
    }
    Ok(None)
}

// Only the orphan path needs to follow the remaining process group. Sleep
// on one live member at a time, rechecking identity after opening its pidfd.
fn wait_group(group: i32, birth: u64) {
    wait_with(group, birth, |pid| {
        let fd = unsafe { syscall(SYS_pidfd_open, pid, 0) as i32 };
        if fd < 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(fd)
        }
    })
}
fn wait_with(group: i32, birth: u64, open_pid: impl Fn(i32) -> io::Result<RawFd>) {
    let mut pid = group;
    loop {
        let opened = open_pid(pid);
        if let Ok(fd) = opened {
            if stat(pid).is_ok_and(|(_, pg, start)| pg == group && (pid != group || start == birth))
            {
                let mut p = pollfd {
                    fd,
                    events: POLLIN,
                    revents: 0,
                };
                // A surviving descendant can leave the group without exiting.
                let timeout = if pid == group { -1 } else { 1000 };
                if unsafe { poll(&mut p, 1, timeout) } < 0 {
                    sleep(Duration::from_millis(100));
                }
            } else {
                sleep(Duration::from_millis(10));
            }
            unsafe {
                close(fd);
            }
        } else if opened.is_err_and(|e| e.raw_os_error() != Some(ESRCH)) {
            sleep(Duration::from_millis(100));
        }
        if stat(group).is_ok_and(|(_, _, start)| start != birth) {
            return;
        }
        match member(group) {
            Ok(None) => return,
            Ok(Some(next)) => pid = next,
            Err(_) => sleep(Duration::from_millis(100)),
        }
    }
}
pub fn start(group: i32, keep: &[RawFd]) -> Result<(i32, std::os::unix::net::UnixStream)> {
    let birth = stat(group)?.2;
    let (a, b) = std::os::unix::net::UnixStream::pair()?;
    use std::os::fd::AsRawFd;
    let mut fds = keep.to_vec();
    fds.push(b.as_raw_fd());
    fds.sort_unstable();
    // Older kernels and some containers lack close_range. This process is
    // single-threaded, so snapshot open descriptors immediately before fork.
    let mut individual = Vec::new();
    let ranges = unsafe { syscall(SYS_close_range, u32::MAX, u32::MAX, 0) } == 0;
    if !ranges {
        for entry in fs::read_dir("/proc/self/fd")? {
            let fd = entry?.file_name().to_string_lossy().parse::<RawFd>()?;
            if !fds.contains(&fd) {
                individual.push(fd);
            }
        }
    }
    let child = unsafe { fork() };
    if child < 0 {
        return Err(io::Error::last_os_error().into());
    }
    if child == 0 {
        unsafe {
            setsid();
        }
        if ranges {
            let mut from = 0;
            for fd in fds {
                if fd > from {
                    unsafe {
                        syscall(SYS_close_range, from as u32, fd as u32 - 1, 0);
                    }
                }
                from = fd + 1;
            }
            unsafe {
                syscall(SYS_close_range, from as u32, u32::MAX, 0);
            }
        } else {
            for fd in individual {
                unsafe {
                    close(fd);
                }
            }
        }
        let mut byte = 0u8;
        let result = unsafe { read(b.as_raw_fd(), (&mut byte as *mut u8).cast(), 1) };
        if result != 1 || byte != 1 {
            wait_group(group, birth);
        }
        unsafe { _exit(0) }
    }
    Ok((child, a))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{os::unix::process::CommandExt, process::Command, sync::mpsc, thread};
    #[test]
    fn unavailable_pidfd_still_waits_for_exit() {
        for errno in [ENOSYS, EPERM] {
            let mut child = Command::new("sleep")
                .arg("5")
                .process_group(0)
                .spawn()
                .unwrap();
            let pid = child.id() as i32;
            let birth = stat(pid).unwrap().2;
            let (tx, rx) = mpsc::channel();
            let worker = thread::spawn(move || {
                wait_with(pid, birth, |_| Err(io::Error::from_raw_os_error(errno)));
                tx.send(()).unwrap();
            });
            assert!(rx.recv_timeout(Duration::from_millis(230)).is_err());
            child.kill().unwrap();
            child.wait().unwrap();
            rx.recv_timeout(Duration::from_secs(2)).unwrap();
            worker.join().unwrap();
        }
    }
}
