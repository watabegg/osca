use super::common;
use common::*;
#[test]
fn exact_args() {
    let f = Fixture::new();
    f.tool(
        "cargo",
        r#"echo "$1|$GOCACHE|$BUILD_CACHE_LAUNCH_DEPTH"; exit 23"#,
    );
    let x = f.cmd("cargo").arg("--version").output().unwrap();
    assert_eq!(x.status.code(), Some(23));
    assert_eq!(
        String::from_utf8(x.stdout).unwrap(),
        format!("--version|{}|1\n", f.path("cache/go/build").display())
    );
    assert_eq!(
        f.cmd("cargo")
            .env("BUILD_CACHE_LAUNCH_DEPTH", "16")
            .status()
            .unwrap()
            .code(),
        Some(126)
    );
}
#[test]
fn mise() {
    let f = Fixture::new();
    f.tool("mise", r#"echo "$HOME/real/selected""#);
    f.tool("selected", "echo selected");
    std::os::unix::fs::symlink("mise", f.path("real/go")).unwrap();
    assert_eq!(
        f.cmd("go").arg("version").output().unwrap().stdout,
        b"selected\n"
    );
    f.tool("mise", "exit 1");
    assert!(!f
        .cmd("go")
        .arg("version")
        .output()
        .unwrap()
        .status
        .success());
}

#[test]
fn fallback_only_for_inactive_selected_shim() {
    let f = Fixture::new();
    std::fs::create_dir(f.path("shim")).unwrap();
    std::os::unix::fs::symlink("../real/mise", f.path("shim/go")).unwrap();
    f.tool("go", "echo fallback");
    f.tool(
        "mise",
        r#"echo "No version is set for shim: $MSG" >&2; exit 1"#,
    );
    for (msg, enabled, expected) in [
        ("go", true, true),
        ("'go'", true, true),
        ("\"go\"", true, true),
        ("\"go\"", false, false),
        ("'cargo'", true, false),
        ("'go' unexpected", true, false),
    ] {
        let out = f
            .cmd("go")
            .arg("version")
            .env(
                "PATH",
                std::env::join_paths([f.path("shim"), f.path("real")]).unwrap(),
            )
            .env("MSG", msg)
            .env("MISE_NOT_FOUND_SYSTEM_FALLBACK", enabled.to_string())
            .output()
            .unwrap();
        assert_eq!(out.status.success(), expected, "{msg}");
        assert_eq!(out.stdout == b"fallback\n", expected);
    }
}
