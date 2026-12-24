use super::common;
use common::*;
use std::{
    fs, thread,
    time::{Duration, Instant},
};
#[test]
#[ignore]
fn budget() {
    let mut f = Fixture::new();
    f.cfg["build_limits"]["wait_seconds"] = 30.into();
    f.save();
    f.prepare();
    let mut a = f.held();
    let mut b = f.held();
    wait(|| f.count("b-") == 2 && f.path("starts").exists());
    let mut w: Vec<_> = (0..32)
        .map(|_| {
            f.cmd("go")
                .arg("build")
                .stderr(std::process::Stdio::null())
                .spawn()
                .unwrap()
        })
        .collect();
    wait(|| f.count("q-") == 32);
    thread::sleep(Duration::from_millis(300));
    let metrics = || {
        let (mut ticks, mut kb, mut fd) = (0u64, 0u64, 0usize);
        for p in &w {
            let proc = std::path::PathBuf::from(format!("/proc/{}", p.id()));
            ticks += fs::read_to_string(proc.join("stat"))
                .unwrap()
                .split_whitespace()
                .skip(13)
                .take(2)
                .map(|v| v.parse::<u64>().unwrap())
                .sum::<u64>();
            kb += fs::read_to_string(proc.join("smaps_rollup"))
                .unwrap()
                .lines()
                .find(|l| l.starts_with("Pss:"))
                .unwrap()
                .split_whitespace()
                .nth(1)
                .unwrap()
                .parse::<u64>()
                .unwrap();
            fd += fs::read_dir(proc.join("fd")).unwrap().count();
        }
        (ticks, kb, fd)
    };
    let m = metrics();
    thread::sleep(Duration::from_secs(10));
    let n = metrics();
    let ms = (n.0 - m.0) * 1000 / unsafe { libc::sysconf(libc::_SC_CLK_TCK) } as u64;
    println!("idle 32: {ms}ms {}KiB {}fds", n.1, n.2);
    fs::write(f.path("done"), "").unwrap();
    a.wait().unwrap();
    b.wait().unwrap();
    for p in &mut w {
        assert!(p.wait().unwrap().success())
    }
    assert!(ms <= 100 && n.1 <= 128 * 1024 && m.2 == n.2);
    let mut times = vec![];
    f.cfg["build_limits"]["slots"] = 1.into();
    f.save();
    f.tool(
        "go",
        r#"if [ "${2:-}" = hold ]; then read -r line || exit 0; fi"#,
    );
    for _ in 0..24 {
        let mut h = f
            .cmd("go")
            .args(["build", "hold"])
            .stdin(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        wait(|| f.count("b-") == 1);
        let mut next = f
            .cmd("go")
            .arg("build")
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        wait(|| f.count("q-") == 1);
        let t = Instant::now();
        drop(h.stdin.take());
        assert!(h.wait().unwrap().success());
        assert!(next.wait().unwrap().success());
        times.push(t.elapsed().as_micros())
    }
    times.sort();
    println!("handoff p95 {}us", times[22]);
    assert!(times[22] < 50_000)
}

#[test]
#[ignore = "bounded contention before admission"]
fn before_admission() {
    use std::os::{fd::AsRawFd, unix::fs::DirBuilderExt};
    let f = Fixture::new();
    f.prepare();
    let root = f.path("state/admission-v2");
    fs::DirBuilder::new().mode(0o700).create(&root).unwrap();
    let lock = fs::File::open(&root).unwrap();
    assert_eq!(unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX) }, 0);
    let start = Instant::now();
    let group: Vec<_> = (0..64)
        .map(|_| {
            f.cmd("go")
                .arg("build")
                .stderr(std::process::Stdio::null())
                .spawn()
                .unwrap()
        })
        .collect();
    let peak = group
        .iter()
        .filter(|p| std::path::Path::new(&format!("/proc/{}", p.id())).exists())
        .count();
    let mut us = 0;
    let mut switches = 0;
    for p in group {
        let mut status = 0;
        let mut r: libc::rusage = unsafe { std::mem::zeroed() };
        let pid = p.id() as i32;
        assert_eq!(unsafe { libc::wait4(pid, &mut status, 0, &mut r) }, pid);
        assert!(libc::WIFEXITED(status) && libc::WEXITSTATUS(status) == 75);
        switches += r.ru_nvcsw;
        for t in [r.ru_utime, r.ru_stime] {
            us += t.tv_sec * 1000000 + t.tv_usec;
        }
    }
    println!(
        "pre-lock peak {peak}, elapsed {:?}, cpu {us}us, voluntary switches {switches}",
        start.elapsed()
    );
    assert_eq!(f.count("q-") + f.count("b-"), 0);
    assert!(!f.path("starts").exists());
}

#[test]
#[ignore = "measure orphan guardian"]
fn guardian_idle() {
    use std::process::Stdio;
    let f = Fixture::new();
    f.tool("go", "echo $$ > ready; read -r x || exit 0");
    let mut h = f
        .cmd("go")
        .arg("build")
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    let input = h.stdin.take().unwrap();
    wait(|| f.path("ready").exists());
    let child = fs::read_to_string(f.path("ready")).unwrap();
    let children = fs::read_to_string(format!("/proc/{0}/task/{0}/children", h.id())).unwrap();
    let g = children
        .split_whitespace()
        .find(|x| *x != child.trim())
        .unwrap();
    h.kill().unwrap();
    h.wait().unwrap();
    let measure = || {
        let ns = fs::read_to_string(format!("/proc/{g}/schedstat")).unwrap();
        let status = fs::read_to_string(format!("/proc/{g}/status")).unwrap();
        (
            ns.split_whitespace()
                .next()
                .unwrap()
                .parse::<u64>()
                .unwrap(),
            status
                .lines()
                .find_map(|l| l.strip_prefix("voluntary_ctxt_switches:"))
                .unwrap()
                .trim()
                .parse::<u64>()
                .unwrap(),
        )
    };
    thread::sleep(Duration::from_millis(150));
    let a = measure();
    thread::sleep(Duration::from_secs(2));
    let b = measure();
    println!(
        "guardian 2s: cpu {}us, voluntary switches {}",
        (b.0 - a.0) / 1000,
        b.1 - a.1
    );
    drop(input);
    wait(|| f.cmd("cli").arg("jobs").output().unwrap().status.success() && f.count("b-") == 0);
}
