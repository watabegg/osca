use super::common;
use common::*;
#[test]
#[ignore]
fn live() {
    use std::{fs, process::Command};
    let f = Fixture::new();
    f.tool("go", "setsid cat /proc/self/cgroup");
    let mut cmd = f.cmd("go");
    for key in ["XDG_RUNTIME_DIR", "DBUS_SESSION_BUS_ADDRESS"] {
        if let Some(v) = std::env::var_os(key) {
            cmd.env(key, v);
        }
    }
    let o = cmd.arg("test").output().unwrap();
    assert!(o.status.success());
    assert!(o.stderr.is_empty(), "{:?}", o);
    assert!(String::from_utf8_lossy(&o.stdout).contains("/sbcbuild.slice/"));
    let stat = f.path("usage");
    let script = r#"c=/sys/fs/cgroup$(cut -c4- /proc/self/cgroup)
before=$(awk '/^usage_usec /{print $2}' "$c/cpu.stat")
for j in 1 2; do timeout 3 bash -c 'while true; do :; done' & done
wait
after=$(awk '/^usage_usec /{print $2}' "$c/cpu.stat")
echo $((after-before)) > "$1""#;
    let status = Command::new("systemd-run")
        .args([
            "--user",
            "--scope",
            "--quiet",
            "-p",
            "CPUQuota=50%",
            "bash",
            "-c",
            script,
            "bash",
        ])
        .arg(&stat)
        .status()
        .unwrap();
    assert!(status.success());
    let rate = fs::read_to_string(stat)
        .unwrap()
        .trim()
        .parse::<f64>()
        .unwrap()
        / 3e6;
    println!("CPU {rate:.3}");
    assert!((0.35..=0.65).contains(&rate));
}

// Run outside the build slice, even when Cargo itself was launched through SBC.
// This deliberately uses the existing quota, without editing the shared slice.
#[test]
#[ignore = "requires idle Ubuntu host with sbcbuild.slice at 800% and >10 CPUs"]
fn wrapper_cpu_quota() {
    use std::process::Command;
    let f = Fixture::new();
    assert!(unsafe { libc::sysconf(libc::_SC_NPROCESSORS_ONLN) } > 10);
    f.tool(
        "go",
        r#"
group=$(cut -c4- /proc/self/cgroup)
case "$group" in */sbcbuild.slice/sbc-*.scope) ;; *) exit 51 ;; esac
c=/sys/fs/cgroup$group
slice=${c%/*}
echo "$group"
cat "$slice/cpu.max"
awk '/^usage_usec /{print $2}' "$c/cpu.stat"
awk '/^nr_throttled /{print $2}' "$slice/cpu.stat"
cut -d' ' -f1 /proc/uptime
for j in 1 2 3 4 5 6 7 8 9 10 11 12; do
  setsid timeout 1.5 nice -n 15 bash -c 'while :; do :; done' &
done
wait
cut -d' ' -f1 /proc/uptime
awk '/^usage_usec /{print $2}' "$c/cpu.stat"
awk '/^nr_throttled /{print $2}' "$slice/cpu.stat"
"#,
    );
    let out = Command::new("systemd-run")
        .args([
            "--user",
            "--scope",
            "--quiet",
            "--slice=app.slice",
            "/usr/bin/env",
            "-u",
            "SBC_BUILD_TICKET",
            "-u",
            "BUILD_CACHE_LIMITS",
            "-u",
            "SBC_PREVIEW_PRESSURE",
        ])
        .arg(format!("HOME={}", f.root.path().display()))
        .arg(format!("PATH={}:/usr/bin:/bin", f.path("real").display()))
        .arg(f.path("wrap/go"))
        .arg("test")
        .output()
        .unwrap();
    assert!(out.status.success() && out.stderr.is_empty(), "{out:?}");
    let raw = String::from_utf8(out.stdout).unwrap();
    let mut lines = raw.lines();
    let group = lines.next().unwrap();
    let max = lines.next().unwrap();
    let values: Vec<f64> = lines.map(|x| x.parse().unwrap()).collect();
    let cores = (values[4] - values[0]) / 1e6 / (values[3] - values[2]);
    println!(
        "{group} cpu.max={max}, measured={cores:.2} cores, throttled={} periods",
        values[5] - values[1]
    );
    assert_eq!(max, "800000 100000");
    assert!(values[5] > values[1]);
    assert!((6.8..=8.8).contains(&cores));
}
