#![cfg(any(windows, target_os = "macos"))]

use serde_json::{json, Value};
use std::{
    env, fs,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};
const BIN: &str = env!("CARGO_BIN_EXE_osca");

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
    if marker == "middle" {
        let mut grandchild = Command::new(env::current_exe().unwrap());
        grandchild
            .args(["--exact", "worker"])
            .env("SBC_TEST_MARK", "first");
        // This fixture deliberately exits before its child.
        drop(grandchild.spawn().unwrap());
        wait(|| Path::new("finish-middle").exists());
        fs::write("middle-done", "").unwrap();
    }
    #[cfg(windows)]
    if marker == "measure" {
        measure_cpu();
    }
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
    assert!(!bin
        .join(format!("build-cache{}", env::consts::EXE_SUFFIX))
        .exists());
    {
        let help = Command::new(bin.join(format!("osca{}", env::consts::EXE_SUFFIX)))
            .arg("--help")
            .output()
            .unwrap();
        assert!(help.status.success() && help.stdout.starts_with(b"osca "));
    }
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

fn expired(path: &Path) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, "obsolete").unwrap();
    let long_ago = std::time::SystemTime::now() - Duration::from_secs(10 * 86400);
    fs::File::options()
        .write(true)
        .open(path)
        .unwrap()
        .set_times(
            fs::FileTimes::new()
                .set_modified(long_ago)
                .set_accessed(long_ago),
        )
        .unwrap();
}
fn sweep(d: &Path) -> Value {
    let out = cli(d)
        .args(["clean", "--apply", "--summary", "--json"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    serde_json::from_slice(&out.stdout).unwrap()
}
#[test]
fn safe_sweep() {
    let tmp = tempfile::tempdir().unwrap();
    let d = tmp.path();
    let cache = root(d).join("cache");
    let old = cache.join("go/build/ab/expired");
    let new = cache.join("go/build/ab/recent");
    let dep = cache.join("go/mod/source");
    let linked = cache.join("rust/build/link");
    expired(&old);
    fs::write(&new, "keep").unwrap();
    expired(&dep);
    fs::create_dir_all(linked.parent().unwrap()).unwrap();
    fs::hard_link(&dep, &linked).unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(cache.join("go/mod"), cache.join("go/build/link")).unwrap();
    let plan = report(d, "clean");
    assert_eq!(plan["planned_bytes"], 8, "{plan}");
    assert!(old.exists());
    let lock = fs::File::options()
        .read(true)
        .write(true)
        .open(root(d).join("cache.lock"))
        .unwrap();
    lock.lock_shared().unwrap();
    assert_eq!(sweep(d)["busy"], true);
    drop(lock);
    assert_eq!(sweep(d)["removed_bytes"], 8);
    assert!(!old.exists());
    assert!(new.exists() && dep.exists() && linked.exists());
}
#[test]
fn interrupted_publication() {
    for published in [true, false] {
        let tmp = tempfile::tempdir().unwrap();
        let d = tmp.path();
        let base = root(d);
        let backup = base.join("bin.previous");
        fs::create_dir_all(&backup).unwrap();
        fs::write(backup.join(".sbc-wrappers"), "install-previous").unwrap();
        let generation = "install-abcdef";
        let stage = base.join(if published { "bin" } else { generation });
        fs::create_dir(&stage).unwrap();
        fs::write(stage.join(".sbc-wrappers"), generation).unwrap();
        fs::write(base.join("config.json"), "manual edit").unwrap();
        fs::write(
            base.join("pending-install.json"),
            json!({"generation":generation,"previous":"install-previous","config":null})
                .to_string(),
        )
        .unwrap();
        for _ in 0..2 {
            assert!(cli(d)
                .args(["install", "--recover"])
                .status()
                .unwrap()
                .success());
        }
        assert_eq!(
            fs::read_to_string(base.join("bin/.sbc-wrappers")).unwrap(),
            "install-previous"
        );
        assert_eq!(
            fs::read_to_string(base.join("config.json")).unwrap(),
            "manual edit"
        );
    }
}
#[cfg(windows)]
#[test]
#[ignore = "creates and removes an isolated per-user task"]
fn temporary_task() {
    let tmp = tempfile::Builder::new()
        .prefix("sbc task ")
        .tempdir()
        .unwrap();
    let d = tmp.path();
    assert!(cli(d)
        .args(["install", "--apply"])
        .status()
        .unwrap()
        .success());
    let old = root(d).join("cache/go/build/ab/old");
    expired(&old);
    assert!(cli(d)
        .args(["schedule", "--apply"])
        .status()
        .unwrap()
        .success());
    let id = fs::read_to_string(root(d).join("schedule.id")).unwrap();
    let started = Command::new("schtasks.exe")
        .args(["/Run", "/TN", &id])
        .status();
    let deadline = Instant::now() + Duration::from_secs(18);
    while old.exists() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(100));
    }
    let removed = cli(d).args(["schedule", "--remove"]).status().unwrap();
    assert!(removed.success(), "remove {id}");
    assert!(!Command::new("schtasks.exe")
        .args(["/Query", "/TN", &id])
        .output()
        .unwrap()
        .status
        .success());
    println!("test task removed: {id}");
    assert!(started.unwrap().success());
    assert!(!old.exists(), "scheduled cleanup did not remove test file");
}

#[test]
fn surviving_grandchild_holds_slot() {
    let tmp = tempfile::tempdir().unwrap();
    let d = tmp.path();
    fs::create_dir_all(root(d)).unwrap();
    fs::write(
        root(d).join("config.json"),
        json!({"adaptive":false,"build_limits":{"mode":"enforce","slots":1,"wait_seconds":10}})
            .to_string(),
    )
    .unwrap();
    let mut outer = run(d, "middle")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    wait(|| d.join("first").exists());
    let job = &report(d, "jobs")["running"][0];
    assert_ne!(job["supervision"], "direct-child", "{job}");
    outer.kill().unwrap();
    outer.wait().unwrap();
    fs::write(d.join("finish-middle"), "").unwrap();
    wait(|| d.join("middle-done").exists());
    let mut next = run(d, "second").spawn().unwrap();
    wait(|| {
        d.join("second").exists() || report(d, "jobs")["waiting"].as_array().unwrap().len() == 1
    });
    std::thread::sleep(Duration::from_millis(300));
    assert!(!d.join("second").exists());
    fs::write(d.join("release"), "").unwrap();
    assert!(next.wait().unwrap().success());
    assert!(d.join("second").exists());
}

#[cfg(windows)]
fn measure_cpu() {
    use windows_sys::Win32::{
        Foundation::FILETIME,
        System::Threading::{GetCurrentProcess, GetProcessTimes},
    };
    fn cpu() -> u64 {
        let mut ts = [FILETIME::default(); 4];
        assert_ne!(
            unsafe {
                GetProcessTimes(
                    GetCurrentProcess(),
                    &mut ts[0],
                    &mut ts[1],
                    &mut ts[2],
                    &mut ts[3],
                )
            },
            0
        );
        ts[2..]
            .iter()
            .map(|t| u64::from(t.dwHighDateTime) << 32 | u64::from(t.dwLowDateTime))
            .sum()
    }
    let start = Instant::now();
    let before = cpu();
    while start.elapsed() < Duration::from_secs(2) {
        std::hint::spin_loop();
    }
    let share = (cpu() - before) as f64 / 10_000_000.0 / start.elapsed().as_secs_f64();
    fs::write("share", share.to_string()).unwrap();
}
#[cfg(windows)]
#[test]
#[ignore = "brief single-thread CPU measurement on an idle Windows VM"]
fn live_quota() {
    let tmp = tempfile::tempdir().unwrap();
    let d = tmp.path();
    fs::create_dir_all(root(d)).unwrap();
    fs::write(
        root(d).join("config.json"),
        json!({"adaptive":false,"build_limits":{"mode":"enforce","cpu_percent":25}}).to_string(),
    )
    .unwrap();
    assert!(run(d, "measure").status().unwrap().success());
    let share: f64 = fs::read_to_string(d.join("share"))
        .unwrap()
        .parse()
        .unwrap();
    println!("25% CPU quota, measured {:.1}% of one CPU", 100. * share);
    assert!((0.08..0.48).contains(&share));
}

#[test]
fn shadow_accounting() {
    let tmp = tempfile::tempdir().unwrap();
    let d = tmp.path();
    for _ in 0..2 {
        assert!(run(d, "sample").status().unwrap().success());
    }
    let out = cli(d)
        .args(["explain", "--json", "--"])
        .arg(env::current_exe().unwrap())
        .args(["--exact", "worker"])
        .output()
        .unwrap();
    let p: Value = serde_json::from_slice(&out.stdout).unwrap();
    println!("{p}");
    assert_eq!(p["prediction"]["samples"], 2);
    assert!(p["prediction"]["cores_p75"].is_number());
    assert!(p["prediction"]["peak_bytes_p90"].as_u64().unwrap() > 0);
    let stats = report(d, "stats");
    assert_eq!(stats["prediction"]["cpu_pairs"], 1);
}

// The copied test executable acts as a Cargo command for the queue test.
#[test]
fn build() {
    worker()
}
#[test]
fn prediction_expands_a_single_slot() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    fs::copy(
        env::current_exe().unwrap(),
        d.join(format!("cargo{}", env::consts::EXE_SUFFIX)),
    )
    .unwrap();
    fs::create_dir_all(root(d)).unwrap();
    fs::write(root(d).join("config.json"),json!({"adaptive":false,"build_limits":{"mode":"enforce","slots":1,"wait_seconds":10,"prediction":{"max_jobs":2,"memory_mib":8192}}}).to_string()).unwrap();
    let task = |name: &str| {
        let mut c = cli(d);
        c.env("PATH", d)
            .env("SBC_TEST_MARK", name)
            .args(["run", "--kind", "batch", "--", "cargo", "build", "--exact"])
            .stdout(Stdio::null());
        c
    };
    assert!(task("seed").status().unwrap().success());
    let path = fs::read_dir(root(d).join("events"))
        .unwrap()
        .flatten()
        .find(|e| e.path().extension().is_some_and(|s| s == "json"))
        .unwrap()
        .path();
    let mut sample = serde_json::from_slice::<Value>(&fs::read(&path).unwrap()).unwrap()[0].take();
    sample["elapsed_us"] = json!(1000000);
    sample["usage"] = json!({"cpu_us":1000000,"peak_bytes":1048576});
    fs::write(path, serde_json::to_vec(&vec![sample; 5]).unwrap()).unwrap();
    let mut first = task("first").spawn().unwrap();
    wait(|| d.join("first").exists());
    assert_eq!(
        report(d, "jobs")["running"][0]["reservation"]["trusted"],
        true
    );
    let mut next = task("second").spawn().unwrap();
    wait(|| d.join("second").exists());
    fs::write(d.join("release"), "").unwrap();
    assert!(first.wait().unwrap().success() && next.wait().unwrap().success());
    assert!(report(d, "simulate")["trusted"].as_u64().unwrap() > 0);
}
