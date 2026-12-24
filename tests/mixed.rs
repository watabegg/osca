mod common;
use common::*;
#[test]
fn independent() {
    let f = Fixture::new();
    f.tool(
        "go",
        r#"echo "${GOCACHE:-empty} ${GOMAXPROCS:-none}"; echo x >> count"#,
    );
    for a in [false, true] {
        for b in [false, true] {
            let out = f
                .cmd("go")
                .arg("test")
                .env("GOCACHE", "custom")
                .env("BUILD_CACHE_BYPASS", if a { "1" } else { "0" })
                .env("BUILD_CACHE_LIMITS", if b { "off" } else { "on" })
                .output()
                .unwrap();
            assert!(out.status.success());
            assert_eq!(
                String::from_utf8(out.stdout).unwrap().trim(),
                format!(
                    "{} {}",
                    if a {
                        "custom".to_owned()
                    } else {
                        f.path("cache/go/build").display().to_string()
                    },
                    if b { "none" } else { "2" }
                )
            );
        }
    }
    assert_eq!(
        std::fs::read_to_string(f.path("count"))
            .unwrap()
            .lines()
            .count(),
        4
    )
}
#[test]
fn nested() {
    let mut f = Fixture::new();
    f.cfg["build_limits"]["slots"] = 1.into();
    f.save();
    f.tool("npm", "cargo build");
    f.tool("cargo", r#"echo "$CARGO_BUILD_JOBS""#);
    let o = f.cmd("npm").args(["run", "build"]).output().unwrap();
    assert!(o.status.success());
    assert_eq!(o.stdout, b"4\n");
}
#[test]
fn unknown() {
    let f = Fixture::new();
    f.tool("pnpm", "echo ok >> result");
    let o = f
        .cmd("pnpm")
        .args(["run", "build:prod"])
        .env("DBUS_SESSION_BUS_ADDRESS", "unix:path=/nonexistent")
        .output()
        .unwrap();
    assert!(o.status.success());
    assert_eq!(std::fs::read_to_string(f.path("result")).unwrap(), "ok\n");
    if std::fs::read_to_string("/proc/self/cgroup")
        .unwrap()
        .contains("/sbcbuild.slice/")
    {
        assert!(o.stderr.is_empty(), "inherited the existing quota");
    } else {
        assert!(String::from_utf8_lossy(&o.stderr).contains("scope-unavailable"));
    }
}
