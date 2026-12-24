use super::common;
use std::{
    fs::File,
    io::{self, Read, Write},
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::process::CommandExt,
    },
    process::{Child, Command},
    time::{Duration, Instant},
};

struct Shell {
    master: File,
    child: Child,
}
impl Drop for Shell {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
impl Shell {
    fn new(f: &common::Fixture) -> Self {
        let (mut master, mut slave) = (-1, -1);
        // openpty returns two owned descriptors. Only the shell's stdio should survive exec.
        let (master, slave) = unsafe {
            assert_eq!(
                libc::openpty(
                    &mut master,
                    &mut slave,
                    std::ptr::null_mut(),
                    std::ptr::null(),
                    std::ptr::null()
                ),
                0
            );
            for fd in [master, slave] {
                assert_eq!(libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC), 0);
            }
            (File::from_raw_fd(master), File::from_raw_fd(slave))
        };
        let mut cmd = Command::new("/bin/bash");
        cmd.args(["--noprofile", "--norc", "-i"])
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("PS1", "SBC> ")
            .env("TERM", "dumb")
            .env("HOME", f.root.path())
            .env("CLI", common::BIN)
            .stdin(slave.try_clone().unwrap())
            .stdout(slave.try_clone().unwrap())
            .stderr(slave);
        // Give the interactive shell its own session and controlling terminal.
        unsafe {
            cmd.pre_exec(|| {
                if libc::setsid() < 0 || libc::ioctl(0, libc::TIOCSCTTY, 0) < 0 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
        Self {
            master,
            child: cmd.spawn().unwrap(),
        }
    }
    fn exchange(&mut self, input: &[u8], marker: &str) -> String {
        self.master.write_all(input).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut data = String::new();
        let mut fd = libc::pollfd {
            fd: self.master.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        while !data.contains(marker) {
            let ms = deadline
                .saturating_duration_since(Instant::now())
                .as_millis() as i32;
            assert!(
                unsafe { libc::poll(&mut fd, 1, ms) } > 0,
                "waiting for {marker:?}: {data:?}"
            );
            let mut buf = [0; 4096];
            let n = self.master.read(&mut buf).unwrap();
            assert_ne!(n, 0);
            data.push_str(&String::from_utf8_lossy(&buf[..n]));
        }
        data
    }
}
#[test]
fn foreground_resume_and_interrupt() {
    let mut f = common::Fixture::new();
    f.cfg["build_limits"]["mode"] = "off".into();
    f.save();
    let mut shell = Shell::new(&f);
    let prompt = "SBC> ";
    shell.exchange(b"", prompt);
    let cmd = b"\"$CLI\" run --kind batch -- bash -c 'echo RE\"ADY\"; read -r x; echo got-$x'\n";
    shell.exchange(cmd, "READY");
    assert!(shell.exchange(b"\x1a", prompt).contains("Stopped"));
    shell.exchange(b"bg\n", prompt);
    std::thread::sleep(Duration::from_millis(150));
    assert!(shell.exchange(b"fg\nhello\n", prompt).contains("got-hello"));
    shell.exchange(cmd, "READY");
    shell.exchange(b"\x03", prompt);
    assert!(shell
        .exchange(b"echo status-$?\n", prompt)
        .contains("status-130"));
}
