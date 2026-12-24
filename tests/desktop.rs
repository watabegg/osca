#![cfg(any(windows, target_os = "macos"))]

use serde_json::{json, Value};
use std::{
    env, fs,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};
const BIN: &str = env!("CARGO_BIN_EXE_build-cache");

fn wait(mut ready: impl FnMut() -> bool) {
    let end = Instant::now() + Duration::from_secs(12);
    while !ready() {
        assert!(Instant::now() < end, "timeout");
        std::thread::sleep(Duration::from_millis(30));
    }
}
fn cli(dir: &Path) -> Command {
    let mut cmd = Command::new(env::var_os("SBC_TEST_BIN").unwrap_or_else(|| BIN.into()));
    cmd.current_dir(dir)
        .env("HOME", dir)
        .env("LOCALAPPDATA", dir)
        .env_remove("SBC_BUILD_TICKET")
        .env_remove("BUILD_CACHE_LIMITS")
        .env_remove("BUILD_CACHE_BYPASS")
        .env_remove("BUILD_CACHE_LAUNCH_DEPTH");
    cmd
}
fn root(dir: &Path) -> PathBuf {
    if cfg!(windows) {
        dir.join("shared-build-cache")
    } else {
        dir.join("Library/Application Support/shared-build-cache")
    }
}
fn run(dir: &Path, marker: &str) -> Command {
    let mut cmd = cli(dir);
    cmd.args(["run", "--kind", "batch", "--"])
        .arg(env::current_exe().unwrap())
        .args(["--exact", "worker"])
        .env("SBC_TEST_MARK", marker)
        .stdout(Stdio::null());
    cmd
}
fn report(dir: &Path, op: &str) -> Value {
    let out = cli(dir).args([op, "--json"]).output().unwrap();
    assert!(out.status.success(), "{out:?}");
    serde_json::from_slice(&out.stdout).unwrap()
}

#[test]
fn worker() {
    let Ok(marker) = env::var("SBC_TEST_MARK") else {
        return;
    };
    if marker == "tool" {
        assert_eq!(env::var("CARGO_BUILD_JOBS").unwrap(), "4");
    }
    assert!(env::var_os("GOCACHE").is_some());
    fs::write(&marker, "started").unwrap();
    if marker == "first" {
        wait(|| Path::new("release").exists());
    }
    if marker == "exit" {
        std::process::exit(23);
    }
}

#[test]
fn admission_and_exit() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    fs::create_dir_all(root(d)).unwrap();
    fs::write(
        root(d).join("config.json"),
        json!({"adaptive":false,"build_limits":{"mode":"enforce","slots":1,"wait_seconds":10}})
            .to_string(),
    )
    .unwrap();
    let mut a = run(d, "first").spawn().unwrap();
    wait(|| d.join("first").exists());
    let diagnostic = report(d, "doctor");
    let control = diagnostic["running"][0]["cpu_control"].as_str().unwrap();
    assert!(matches!(
        control,
        "windows-job" | "worker-limits-and-nice" | "unavailable"
    ));
    if control == "unavailable" {
        assert!(diagnostic["degraded"]
            .as_array()
            .unwrap()
            .contains(&json!("cpu-control-unavailable")));
    }
    let mut b = run(d, "second").spawn().unwrap();
    wait(|| report(d, "jobs")["waiting"].as_array().unwrap().len() == 1);
    assert!(!d.join("second").exists());
    fs::write(d.join("release"), "").unwrap();
    assert!(a.wait().unwrap().success());
    assert!(b.wait().unwrap().success());
    assert!(d.join("second").exists());
    assert_eq!(run(d, "exit").status().unwrap().code(), Some(23));
    assert_eq!(report(d, "jobs")["running"], json!([]));
    assert_eq!(report(d, "stats")["recorded"], 3);
    let caps = &report(d, "doctor")["capabilities"];
    assert_eq!(caps["platform"], env::consts::OS);
    assert!(caps["hard_cap_supported"].is_boolean());
}

#[test]
fn wrapper_install() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    let name = format!("cargo{}", env::consts::EXE_SUFFIX);
    fs::copy(env::current_exe().unwrap(), d.join(&name)).unwrap();
    let install = |apply: bool| {
        let mut cmd = cli(d);
        cmd.arg("install").env("PATH", d);
        if apply {
            cmd.arg("--apply");
        }
        assert!(cmd.status().unwrap().success());
    };
    install(false);
    assert!(!root(d).exists());
    install(true);
    let config = root(d).join("config.json");
    let mut settings: Value = serde_json::from_slice(&fs::read(&config).unwrap()).unwrap();
    assert_eq!(settings["build_limits"]["mode"], "enforce");
    settings["adaptive"] = false.into();
    fs::write(config, settings.to_string()).unwrap();
    let bin = root(d).join("bin");
    let mut wrapper = Command::new(bin.join(name));
    let out = wrapper
        .current_dir(d)
        .args(["--exact", "worker"])
        .env("SBC_TEST_MARK", "tool")
        .env_remove("CARGO_BUILD_JOBS")
        .env_remove("BUILD_CACHE_LAUNCH_DEPTH")
        .env_remove("BUILD_CACHE_BYPASS")
        .env_remove("BUILD_CACHE_LIMITS")
        .env("PATH", env::join_paths([bin.as_path(), d]).unwrap())
        .env("HOME", d)
        .env("LOCALAPPDATA", d)
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    assert!(d.join("tool").exists());
}

#[test]
fn wait_timeout_and_watch() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    fs::create_dir_all(root(d)).unwrap();
    fs::write(
        root(d).join("config.json"),
        json!({"adaptive":false,"build_limits":{"mode":"enforce","slots":1,"wait_seconds":1}})
            .to_string(),
    )
    .unwrap();
    let mut first = run(d, "first").spawn().unwrap();
    wait(|| d.join("first").exists());
    let mut watch = cli(d);
    watch
        .args(["run", "--kind", "watch", "--"])
        .arg(env::current_exe().unwrap())
        .args(["--exact", "worker"])
        .env("SBC_TEST_MARK", "watch")
        .stdout(Stdio::null());
    assert!(watch.status().unwrap().success());
    assert!(d.join("watch").exists());
    assert_eq!(run(d, "blocked").status().unwrap().code(), Some(75));
    assert!(!d.join("blocked").exists());
    assert_eq!(report(d, "jobs")["waiting"], json!([]));
    fs::write(d.join("release"), "").unwrap();
    assert!(first.wait().unwrap().success());
}

#[test]
fn killed_launcher_keeps_slot() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    fs::create_dir_all(root(d)).unwrap();
    fs::write(root(d).join("config.json"),json!({"adaptive":false,"build_limits":{"mode":"enforce","slots":1,"cpu_percent":100,"wait_seconds":10}}).to_string()).unwrap();
    let mut parent = run(d, "first").spawn().unwrap();
    wait(|| d.join("first").exists());
    let data = report(d, "doctor");
    let job = &data["running"][0];
    println!(
        "control={} supervisor={}",
        job["cpu_control"], job["supervision"]
    );
    assert_ne!(job["pid"], parent.id());
    parent.kill().unwrap();
    parent.wait().unwrap();
    let mut next = run(d, "second").spawn().unwrap();
    wait(|| report(d, "jobs")["waiting"].as_array().unwrap().len() == 1);
    assert!(!d.join("second").exists());
    fs::write(d.join("release"), "").unwrap();
    assert!(next.wait().unwrap().success());
}
