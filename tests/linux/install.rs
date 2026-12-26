use super::common;
use common::*;
use std::fs;
#[test]
fn apply() {
    let mut f = Fixture::new();
    f.cfg["bin_dir"] = serde_json::json!(f.path(".local/share/build-cache/wrappers"));
    f.save();
    f.tool("go", "echo native");
    assert!(f.cmd("cli").arg("install").status().unwrap().success());
    assert!(!f.path(".local/bin/build-cache").exists());
    for _ in 0..2 {
        assert!(f
            .cmd("cli")
            .args(["install", "--apply"])
            .status()
            .unwrap()
            .success())
    }
    assert_eq!(
        fs::read_to_string(f.path(".bashrc"))
            .unwrap()
            .matches("# BEGIN shared-build-cache")
            .count(),
        1
    );
    assert!(f.path(".local/bin/build-cache").is_file());
    assert_eq!(
        f.path(".local/bin/osca").canonicalize().unwrap(),
        f.path(".local/bin/build-cache").canonicalize().unwrap()
    );
    assert!(f.path(".local/share/build-cache/wrappers/go").is_file());
}
#[test]
fn bad_config() {
    let mut f = Fixture::new();
    f.cfg["build_limits"]["mode"] = "oops".into();
    f.save();
    assert!(!f
        .cmd("cli")
        .args(["install", "--apply"])
        .output()
        .unwrap()
        .status
        .success());
    assert!(!f.path(".bashrc").exists())
}

#[test]
fn preserve_unrecognized_install() {
    let f = Fixture::new();
    let live = f.path(".local/share/build-cache");
    fs::create_dir_all(&live).unwrap();
    fs::write(live.join("unrelated"), "original").unwrap();
    for op in ["clean", "install"] {
        let out = f.cmd("cli").args([op, "--apply"]).output().unwrap();
        assert!(!out.status.success());
        assert!(String::from_utf8_lossy(&out.stderr).contains("unrecognized installation"));
    }
    assert_eq!(
        fs::read_to_string(live.join("unrelated")).unwrap(),
        "original"
    );
}

#[test]
fn failed_cli_switch_restores_settings_and_generation() {
    let mut f = Fixture::new();
    f.cfg["bin_dir"] = serde_json::json!(f.path(".local/share/build-cache/wrappers"));
    f.save();
    let live = f.path(".local/share/build-cache");
    fs::create_dir_all(f.path(".local/share/old")).unwrap();
    fs::write(f.path(".local/share/old/build-cache"), "previous").unwrap();
    std::os::unix::fs::symlink("old", &live).unwrap();
    fs::write(f.path(".bashrc"), "untouched").unwrap();
    fs::write(f.path(".local/bin"), "not a directory").unwrap();
    let out = f.cmd("cli").args(["install", "--apply"]).output().unwrap();
    assert!(!out.status.success());
    assert_eq!(fs::read_link(live).unwrap(), std::path::Path::new("old"));
    assert_eq!(fs::read_to_string(f.path(".bashrc")).unwrap(), "untouched");
    assert!(!f.path(".cargo/config.toml").exists());
    assert_eq!(
        fs::read_to_string(f.path(".local/bin")).unwrap(),
        "not a directory"
    );
}

#[test]
fn last_link_failure_reverts_live_link() {
    let mut f = Fixture::new();
    f.cfg["bin_dir"] = serde_json::json!(f.path(".local/share/build-cache/wrappers"));
    f.save();
    let live = f.path(".local/share/build-cache");
    fs::create_dir_all(f.path(".local/share/old")).unwrap();
    fs::create_dir_all(f.path(".local/bin")).unwrap();
    fs::write(f.path(".local/share/old/build-cache"), "previous").unwrap();
    std::os::unix::fs::symlink("old", &live).unwrap();
    fs::write(f.path(".bashrc"), "original").unwrap();
    let out = std::process::Command::new("/bin/sh")
        .env_clear()
        .env("HOME", f.root.path())
        .env("PATH", "/usr/bin:/bin")
        .args([
            "-c",
            r#": > "$HOME/.local/bin/.sbc-link-$$"; exec "$1" install --apply"#,
            "sh",
            BIN,
        ])
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("restored previous settings"),
        "{out:?}"
    );
    assert_eq!(fs::read_link(live).unwrap(), std::path::Path::new("old"));
    assert_eq!(fs::read_to_string(f.path(".bashrc")).unwrap(), "original");
    assert!(!f.path(".cargo/config.toml").exists());
}

fn configured() -> Fixture {
    let mut f = Fixture::new();
    f.cfg["bin_dir"] = serde_json::json!(f.path(".local/share/build-cache/wrappers"));
    f.save();
    f
}
fn apply_install(f: &Fixture) {
    let result = f.cmd("cli").args(["install", "--apply"]).output().unwrap();
    assert!(result.status.success(), "{result:?}");
}

#[test]
fn new_home_go_tmp() {
    let f = Fixture::new();
    fs::remove_file(f.path(".config/build-cache/config.json")).unwrap();
    for name in ["uv", "sccache"] {
        f.tool(name, "exit 0");
    }
    f.tool(
        "go",
        r#"test -d "$GOTMPDIR" && touch "$GOTMPDIR/probe" || exit 2"#,
    );
    let cli = || {
        let mut cmd = f.cmd("cli");
        cmd.env(
            "PATH",
            format!("{}:/usr/bin:/bin", f.path("real").display()),
        );
        cmd
    };
    assert!(cli().arg("install").output().unwrap().status.success());
    assert!(!f.path(".cache/build-cache/go/tmp").exists());
    let out = cli().args(["install", "--apply"]).output().unwrap();
    assert!(out.status.success(), "{out:?}");
    let run = || {
        std::process::Command::new(f.path(".local/share/build-cache/wrappers/go"))
            .env_clear()
            .env("HOME", f.root.path())
            .env(
                "PATH",
                format!("{}:/usr/bin:/bin", f.path("real").display()),
            )
            .arg("build")
            .output()
            .unwrap()
    };
    assert!(f.path(".cache/build-cache/go/tmp").is_dir());
    assert!(run().status.success());
    fs::remove_file(f.path(".cache/build-cache/go/tmp/probe")).unwrap();
    fs::remove_dir(f.path(".cache/build-cache/go/tmp")).unwrap();
    assert!(run().status.success());
    assert!(f.path(".cache/build-cache/go/tmp/probe").exists());
}

#[test]
fn customized_units_survive() {
    for name in [
        "build-cache-clean.service",
        "build-cache-clean.timer",
        "sbcbuild.slice",
    ] {
        let f = configured();
        apply_install(&f);
        let file = f.path(".config/systemd/user").join(name);
        let modified = fs::read_to_string(&file).unwrap() + "# local change\n";
        fs::write(&file, &modified).unwrap();
        let out = f.cmd("cli").args(["install", "--apply"]).output().unwrap();
        assert!(!out.status.success(), "{name}");
        assert_eq!(fs::read_to_string(file).unwrap(), modified);
    }
}

#[test]
fn only_remove_grants_added_by_installer() {
    let mut f = configured();
    fs::create_dir_all(f.path(".codex")).unwrap();
    let file = f.path(".codex/config.toml");
    fs::write(
        &file,
        format!(
            "[sandbox_workspace_write]\nwritable_roots = [\"/user-owned\", {:?}]\n",
            f.path("cache")
        ),
    )
    .unwrap();
    apply_install(&f);
    apply_install(&f);
    f.cfg["root"] = serde_json::json!(f.path("new-cache"));
    f.cfg["state_dir"] = serde_json::json!(f.path("new-state"));
    f.save();
    apply_install(&f);
    let doc = fs::read_to_string(file)
        .unwrap()
        .parse::<toml_edit::DocumentMut>()
        .unwrap();
    let roots = doc["sandbox_workspace_write"]["writable_roots"]
        .as_array()
        .unwrap();
    let actual: Vec<_> = roots.iter().map(|v| v.as_str().unwrap()).collect();
    assert_eq!(
        actual,
        [
            "/user-owned",
            f.path("cache").to_str().unwrap(),
            f.path("new-cache").to_str().unwrap(),
            f.path("new-state").to_str().unwrap()
        ]
    );
}

#[test]
fn recover_without_loading_incomplete_config() {
    let f = configured();
    let pending = f.path(".config/build-cache/pending-install.json");
    let cli = f.path(".local/bin/build-cache");
    let live = f.path(".local/share/build-cache");
    let stage = f.path(".local/share/sbc-releases/rust-test");
    fs::create_dir_all(&stage).unwrap();
    fs::create_dir_all(cli.parent().unwrap()).unwrap();
    std::os::unix::fs::symlink(&stage, &live).unwrap();
    std::os::unix::fs::symlink(live.join("build-cache"), &cli).unwrap();
    let path = f.path(".config/build-cache/config.json");
    let before = fs::read_to_string(&path).unwrap();
    fs::write(&path, "partial").unwrap();
    fs::write(&pending,serde_json::json!({"stage":stage,"previous":null,"command":null,"files":[{"path":path,"before":before,"written":"partial"}]}).to_string()).unwrap();
    let out = f.cmd("cli").args(["install", "--apply"]).output().unwrap();
    assert!(String::from_utf8_lossy(&out.stderr).contains("--recover"));
    for _ in 0..2 {
        let out = f
            .cmd("cli")
            .args(["install", "--recover"])
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
    }
    assert!(!pending.exists() && !live.is_symlink() && !cli.is_symlink());
    assert_eq!(fs::read_to_string(path).unwrap(), before);
}

#[test]
fn unsafe_tmp_blocks_publication() {
    let mut f = configured();
    let outside = f.path("not-cache");
    fs::create_dir(&outside).unwrap();
    std::os::unix::fs::symlink(&outside, f.path("cache/go")).unwrap();
    f.cfg["environment"]["GOTMPDIR"] = serde_json::json!(f.path("cache/go/tmp"));
    f.save();
    let out = f.cmd("cli").args(["install", "--apply"]).output().unwrap();
    assert!(!out.status.success());
    assert!(!outside.join("tmp").exists());
    assert!(!f.path(".bashrc").exists());
}

#[test]
fn configured_quota_update_respects_manual_change() {
    let mut f = configured();
    apply_install(&f);
    f.cfg["build_limits"]["cpu_percent"] = 500.into();
    f.save();
    apply_install(&f);
    let file = f.path(".config/systemd/user/sbcbuild.slice");
    let configured = fs::read_to_string(&file).unwrap();
    assert!(configured.contains("CPUQuota=500%"));
    let edited = configured.replace("500%", "350%");
    fs::write(&file, &edited).unwrap();
    let out = f.cmd("cli").args(["install", "--apply"]).output().unwrap();
    assert!(!out.status.success());
    assert_eq!(fs::read_to_string(file).unwrap(), edited);
}

#[test]
fn existing_unmanaged_osca_is_preserved() {
    let mut f = Fixture::new();
    f.cfg["bin_dir"] = serde_json::json!(f.path(".local/share/build-cache/wrappers"));
    f.save();
    fs::create_dir_all(f.path(".local/bin")).unwrap();
    fs::write(f.path(".local/bin/osca"), "unrelated command").unwrap();
    let out = f.cmd("cli").args(["install", "--apply"]).output().unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("unmanaged command"));
    assert_eq!(
        fs::read_to_string(f.path(".local/bin/osca")).unwrap(),
        "unrelated command"
    );
    assert!(!f.path(".local/share/build-cache").exists());
}
