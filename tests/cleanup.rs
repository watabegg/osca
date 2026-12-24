mod common;
use common::*;
use serde_json::{json, Value};
use std::{
    fs,
    os::fd::AsRawFd,
    os::unix::fs::symlink,
    time::{Duration, SystemTime},
};
fn fixture() -> Fixture {
    let mut f = Fixture::new();
    f.cfg["entries"] = json!([{"name":"go","relative":"go/build","family":"fixture","kind":"go"}]);
    f.save();
    fs::create_dir_all(f.path("cache/go/build/01")).unwrap();
    f
}
fn populate(f: &Fixture) -> std::path::PathBuf {
    let p = f
        .path("cache/go/build/01")
        .join(format!("{}-d", "a".repeat(64)));
    fs::write(&p, b"cache").unwrap();
    fs::File::open(&p)
        .unwrap()
        .set_modified(SystemTime::now() - Duration::from_secs(9 * 86400))
        .unwrap();
    p
}
fn report(f: &Fixture, apply: bool) -> Value {
    let mut cmd = f.cmd("cli");
    cmd.args(["clean", "--json"]);
    if apply {
        cmd.arg("--apply");
    }
    let o = cmd.output().unwrap();
    assert!(o.status.success(), "{o:?}");
    serde_json::from_slice(&o.stdout).unwrap()
}
#[test]
fn dry_run_and_lock() {
    let f = fixture();
    let p = populate(&f);
    let sentinel = f.path("keep");
    fs::write(&sentinel, "safe").unwrap();
    symlink(
        &sentinel,
        f.path("cache/go/build/01")
            .join(format!("{}-d", "b".repeat(64))),
    )
    .unwrap();
    let j = report(&f, false);
    assert_eq!(j["actions"].as_array().unwrap().len(), 1);
    assert!(p.exists());
    let lease = fs::File::open(f.path("state/locks/fixture.lock")).unwrap();
    assert_eq!(unsafe { libc::flock(lease.as_raw_fd(), libc::LOCK_SH) }, 0);
    assert_eq!(report(&f, true)["planned_bytes"], 0);
    assert!(p.exists());
    drop(lease);
    assert_eq!(report(&f, true)["removed_bytes"], j["planned_bytes"]);
    assert!(!p.exists());
    assert_eq!(fs::read_to_string(sentinel).unwrap(), "safe");
}
#[test]
fn root_symlink() {
    let f = fixture();
    let p = populate(&f);
    fs::rename(f.path("cache"), f.path("protected")).unwrap();
    symlink(f.path("protected"), f.path("cache")).unwrap();
    assert!(!f
        .cmd("cli")
        .args(["clean", "--apply"])
        .output()
        .unwrap()
        .status
        .success());
    assert!(p.exists());
}
#[test]
fn compare_legacy() {
    let f = fixture();
    populate(&f);
    let o = std::process::Command::new("python3")
        .args(["-B", "manager.py", "--config"])
        .arg(f.path(".config/build-cache/config.json"))
        .args(["clean", "--json"])
        .output()
        .unwrap();
    assert!(o.status.success(), "{o:?}");
    let old: Value = serde_json::from_slice(&o.stdout).unwrap();
    let new = report(&f, false);
    for k in [
        "actions",
        "total_bytes",
        "planned_bytes",
        "entries",
        "remaining_bytes",
    ] {
        assert_eq!(old[k], new[k], "{k}")
    }
}

#[test]
fn reject_protected_links_and_linked_ancestors() {
    let mut f = fixture();
    let victim = populate(&f);
    symlink(&victim, f.path("real/uv")).unwrap();
    symlink(f.path("cache/go"), f.path("link")).unwrap();
    for path in ["real/uv", "link/build/missing/uv"] {
        f.cfg["real_uv"] = json!(f.path(path));
        f.save();
        let out = f.cmd("cli").args(["clean", "--apply"]).output().unwrap();
        assert!(!out.status.success());
        assert!(String::from_utf8_lossy(&out.stderr).contains("protected path"));
        assert!(victim.exists());
    }
}
#[test]
fn compare_non_go_caches_and_protect_neighbors() {
    for (kind, relative) in [("tree", "unit"), ("children", "unit/aa/bb"), ("uv", "unit")] {
        let mut f = Fixture::new();
        f.cfg["entries"] = json!([{"name":"sample","relative":"unit","family":"fixture","kind":kind,"depth":if kind=="children"{2}else{1}}]);
        f.save();
        f.tool(
            "uv",
            r#"test "$1 $2 $3" = "cache clean --cache-dir"
case "$4" in /proc/self/fd/*) unlink "$4/payload" ;; *) exit 2 ;; esac"#,
        );
        let dir = f.path("cache").join(relative);
        fs::create_dir_all(&dir).unwrap();
        let old = dir.join("payload");
        fs::write(&old, "dummy").unwrap();
        let neighbor = f.path("cache/keep");
        fs::write(&neighbor, "untouched").unwrap();
        let age = SystemTime::now() - Duration::from_secs(9 * 86400);
        for p in [&old, &dir] {
            fs::File::open(p)
                .unwrap()
                .set_times(fs::FileTimes::new().set_modified(age).set_accessed(age))
                .unwrap();
        }
        let legacy = std::process::Command::new("python3")
            .args(["-B", "manager.py", "--config"])
            .arg(f.path(".config/build-cache/config.json"))
            .args(["clean", "--json"])
            .env("HOME", f.root.path())
            .output()
            .unwrap();
        assert!(legacy.status.success(), "{legacy:?}");
        let plan: Value = serde_json::from_slice(&legacy.stdout).unwrap();
        let rust = report(&f, false);
        assert_eq!(rust["actions"], plan["actions"], "{kind}");
        assert_eq!(rust["actions"].as_array().unwrap().len(), 1, "{kind}");
        let applied = report(&f, true);
        assert_eq!(applied["removed_bytes"], plan["planned_bytes"]);
        assert!(!old.exists());
        assert_eq!(dir.exists(), kind != "children");
        assert_eq!(fs::read_to_string(neighbor).unwrap(), "untouched");
    }
}
