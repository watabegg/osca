use super::common;
use common::*;
use std::{fs, process::Stdio, time::Duration};

#[test]
fn npm_flags_after_run() {
    let mut f = Fixture::new();
    f.cfg["build_limits"]["slots"] = 1.into();
    f.cfg["build_limits"]["wait_seconds"] = 1.into();
    f.save();
    f.prepare();
    f.tool("npm", "echo started > npm-start");
    let mut h = f.held();
    wait(|| f.path("starts").exists());
    let status = f
        .cmd("npm")
        .args(["run", "--silent", "build"])
        .status()
        .unwrap();
    fs::write(f.path("done"), "").unwrap();
    h.wait().unwrap();
    assert_eq!(status.code(), Some(75));
    assert!(!f.path("npm-start").exists());
}
#[test]
fn nested_guard_keeps_slot() {
    let mut f = Fixture::new();
    f.cfg["build_limits"]["slots"] = 1.into();
    f.save();
    f.tool("npm", "cargo build; exit 0");
    f.tool("cargo", r#"echo "$PPID" > parent; read -r x || exit 0"#);
    f.tool("go", "touch started");
    let mut outer = f
        .cmd("npm")
        .args(["run", "build"])
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    let input = outer.stdin.take().unwrap();
    wait(|| f.path("parent").exists());
    let pid = fs::read_to_string(f.path("parent"))
        .unwrap()
        .trim()
        .parse::<i32>()
        .unwrap();
    assert!(pid > 1);
    assert_eq!(unsafe { libc::kill(pid, libc::SIGKILL) }, 0);
    outer.wait().unwrap();
    let mut next = f.cmd("go").arg("build").spawn().unwrap();
    wait(|| f.count("q-") == 1 || f.path("started").exists());
    std::thread::sleep(Duration::from_millis(100));
    let early = f.path("started").exists();
    drop(input);
    assert!(next.wait().unwrap().success());
    assert!(!early, "child still running when next job started");
    assert!(f.path("started").exists());
}
#[test]
fn reject_nondefault_install_before_writes() {
    let mut f = Fixture::new();
    f.cfg["bin_dir"] = serde_json::json!(f.path(".local/share/build-cache/wrappers"));
    f.save();
    fs::rename(
        f.path(".config/build-cache/config.json"),
        f.path("custom.json"),
    )
    .unwrap();
    let out = f
        .cmd("cli")
        .args(["--config", "custom.json", "install", "--apply"])
        .output()
        .unwrap();
    assert!(!out.status.success(), "{out:?}");
    assert!(!f.path(".bashrc").exists() && !f.path(".local").exists());
    assert!(f
        .cmd("cli")
        .args(["--config", "custom.json", "jobs"])
        .output()
        .unwrap()
        .status
        .success());
}
