use super::cgroup;
pub use super::cgroup::inside;
use super::cgroup::SLICE;
use crate::platform::linux::host;
use std::{
    fs,
    path::PathBuf,
    process::{Command, Stdio},
    thread::sleep,
    time::{Duration, Instant},
};

pub fn manager() -> Option<String> {
    let out = Command::new(host::utility("busctl").ok()?)
        .args([
            "--timeout=2s",
            "--user",
            "get-property",
            "org.freedesktop.systemd1",
            "/org/freedesktop/systemd1/unit/_2d_2eslice",
            "org.freedesktop.systemd1.Slice",
            "ControlGroup",
        ])
        .stdin(Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let value = std::str::from_utf8(&out.stdout)
        .ok()?
        .trim()
        .strip_prefix("s ")?;
    serde_json::from_str::<String>(value)
        .ok()
        .filter(|s| s.starts_with('/'))
}
pub fn matches(v: &str, percent: u32) -> bool {
    let mut parts = v.split_whitespace();
    let (Some(Ok(quota)), Some(Ok(period)), None) = (
        parts.next().map(str::parse::<u64>),
        parts.next().map(str::parse::<u64>),
        parts.next(),
    ) else {
        return false;
    };
    period != 0 && u128::from(quota) * 100 == u128::from(period) * u128::from(percent)
}
pub fn attach(pid: i32, percent: u32) -> &'static str {
    if !inside(pid as u32) {
        let unit = format!("sbc-{}-{}.scope", pid, crate::platform::linux::queue::now());
        let Ok(busctl) = host::utility("busctl") else {
            return "scope-unavailable";
        };
        if !cgroup::available() {
            return "scope-unavailable";
        }
        let ok = Command::new(busctl)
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
    if cgroup::quota_for(pid as u32).is_some_and(|v| matches(&v, percent)) {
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
