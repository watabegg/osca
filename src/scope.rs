use std::{
    fs,
    path::PathBuf,
    process::{Command, Stdio},
    thread::sleep,
    time::{Duration, Instant},
};
pub const SLICE: &str = "sbcbuild.slice";
pub fn base() -> PathBuf {
    let uid = unsafe { libc::geteuid() };
    PathBuf::from(format!(
        "/sys/fs/cgroup/user.slice/user-{uid}.slice/user@{uid}.service/{SLICE}"
    ))
}
pub fn inside(pid: u32) -> bool {
    fs::read_to_string(format!("/proc/{pid}/cgroup")).is_ok_and(|s| {
        s.lines().any(|l| {
            l.strip_prefix("0::")
                .is_some_and(|g| PathBuf::from(format!("/sys/fs/cgroup{g}")).starts_with(base()))
        })
    })
}
pub fn quota() -> Option<String> {
    Some(
        fs::read_to_string(base().join("cpu.max"))
            .ok()?
            .trim()
            .to_string(),
    )
}
pub fn matches(percent: u32) -> bool {
    let Some(v) = quota() else { return false };
    let nums: Vec<u64> = v
        .split_whitespace()
        .filter_map(|n| n.parse().ok())
        .collect();
    nums.len() == 2 && nums[0] * 100 == nums[1] * u64::from(percent)
}
pub fn attach(pid: i32, percent: u32) -> &'static str {
    if !inside(pid as u32) {
        let unit = format!("sbc-{}-{}.scope", pid, crate::queue::now());
        let ok = Command::new("/usr/bin/busctl")
            .args([
                "--timeout=2s",
                "--user",
                "call",
                "org.freedesktop.systemd1",
                "/org/freedesktop/systemd1",
                "org.freedesktop.systemd1.Manager",
                "StartTransientUnit",
                "ssa(sv)a(sa(sv))",
                &unit,
                "fail",
                "2",
                "Slice",
                "s",
                SLICE,
                "PIDs",
                "au",
                "1",
                &pid.to_string(),
                "0",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        if !ok.is_ok_and(|s| s.success()) {
            return "scope-unavailable";
        }
        let limit = Instant::now() + Duration::from_secs(1);
        while !inside(pid as u32) {
            if Instant::now() >= limit {
                return "scope-timeout";
            }
            sleep(Duration::from_millis(10));
        }
    }
    if matches(percent) {
        "ok"
    } else {
        "quota-mismatch"
    }
}
pub fn server() -> &'static str {
    if std::env::var_os("SCCACHE_SERVER_UDS").is_some() {
        return "unknown";
    }
    let Ok(port) = std::env::var("SCCACHE_SERVER_PORT")
        .unwrap_or_else(|_| "4226".into())
        .parse::<u16>()
    else {
        return "unknown";
    };
    let addr = format!("0100007F:{port:04X}");
    let Ok(tcp) = fs::read_to_string("/proc/net/tcp") else {
        return "unknown";
    };
    let Some(inode) = tcp.lines().find_map(|s| {
        let row: Vec<_> = s.split_whitespace().collect();
        if row.len() > 9 && row[1] == addr && row[3] == "0A" {
            Some(row[9])
        } else {
            None
        }
    }) else {
        return "idle";
    };
    let socket = PathBuf::from(format!("socket:[{inode}]"));
    if let Ok(entries) = fs::read_dir("/proc") {
        for p in entries.flatten() {
            let Ok(pid) = p.file_name().to_string_lossy().parse::<u32>() else {
                continue;
            };
            if fs::read(p.path().join("comm")).unwrap_or_default() != b"sccache\n" {
                continue;
            }
            if let Ok(fds) = fs::read_dir(p.path().join("fd")) {
                if fds
                    .flatten()
                    .any(|f| fs::read_link(f.path()).is_ok_and(|s| s == socket))
                {
                    return if inside(pid) { "inside" } else { "outside" };
                }
            }
        }
    }
    "unknown"
}
