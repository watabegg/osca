#![allow(dead_code)]
use serde_json::{json, Value};
use std::{
    fs,
    os::unix::fs::{symlink, PermissionsExt},
    path::PathBuf,
    process::Command,
};
pub const BIN: &str = env!("CARGO_BIN_EXE_build-cache");
pub struct Fixture {
    pub root: tempfile::TempDir,
    pub cfg: Value,
}
impl Fixture {
    pub fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let p = root.path();
        let mut cfg: Value =
            serde_json::from_str(include_str!("../../../config.example.json")).unwrap();
        for (k, d) in [
            ("bin_dir", "wrap"),
            ("state_dir", "state"),
            ("root", "cache"),
            ("real_uv", "real/uv"),
            ("real_sccache", "real/sccache"),
        ] {
            cfg[k] = json!(p.join(d));
        }
        cfg["environment"] = json!({"GOCACHE":p.join("cache/go/build")});
        cfg["build_limits"]["mode"] = json!("enforce");
        cfg["build_limits"]["wait_seconds"] = json!(8);
        for d in ["wrap", "real", ".config/build-cache", "state", "cache"] {
            fs::create_dir_all(p.join(d)).unwrap();
        }
        for t in ["cargo", "go", "pnpm", "npm", "npx", "uv"] {
            symlink(BIN, p.join("wrap").join(t)).unwrap();
        }
        let f = Self { root, cfg };
        f.save();
        f
    }
    pub fn save(&self) {
        fs::write(
            self.path(".config/build-cache/config.json"),
            self.cfg.to_string(),
        )
        .unwrap()
    }
    pub fn path(&self, s: &str) -> PathBuf {
        self.root.path().join(s)
    }
    pub fn tool(&self, name: &str, script: &str) {
        let p = self.path("real").join(name);
        fs::write(&p, format!("#!/bin/sh\nset -eu\n{script}\n")).unwrap();
        fs::set_permissions(p, fs::Permissions::from_mode(0o700)).unwrap()
    }
    pub fn cmd(&self, n: &str) -> Command {
        let mut c = Command::new(if n == "cli" {
            PathBuf::from(BIN)
        } else {
            self.path("wrap").join(n)
        });
        c.env_clear()
            .env("HOME", self.root.path())
            .env(
                "PATH",
                format!(
                    "{}:{}:/usr/bin:/bin",
                    self.path("wrap").display(),
                    self.path("real").display()
                ),
            )
            .current_dir(self.root.path());
        c
    }
}
pub fn wait(mut condition: impl FnMut() -> bool) {
    for _ in 0..500 {
        if condition() {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(10))
    }
    panic!("timed out")
}
impl Fixture {
    pub fn count(&self, prefix: &str) -> usize {
        self.path("state/admission-v2")
            .read_dir()
            .into_iter()
            .flatten()
            .flatten()
            .filter(|e| {
                e.file_name().to_string_lossy().starts_with(prefix)
                    && e.path().extension().is_none()
            })
            .count()
    }
    pub fn held(&self) -> std::process::Child {
        self.cmd("go").args(["build", "hold"]).spawn().unwrap()
    }
    pub fn prepare(&self) {
        self.tool(
            "go",
            r#"echo "$$" >> starts
if [ "${2:-}" = hold ]; then
 n=0
 while [ ! -e done ] && [ $n -lt 600 ]; do sleep .05; n=$((n+1)); done
fi"#,
        );
    }
}
pub fn signal(p: &std::process::Child, s: i32) {
    assert_eq!(unsafe { libc::kill(p.id() as i32, s) }, 0)
}
