use super::common;
use common::*;
#[test]
fn private() {
    let f = Fixture::new();
    f.tool("go", "exit 23");
    assert_eq!(
        f.cmd("go")
            .args(["test", "dummy_private_arg"])
            .status()
            .unwrap()
            .code(),
        Some(23)
    );
    for file in std::fs::read_dir(f.path("state/events")).unwrap() {
        assert!(!std::fs::read_to_string(file.unwrap().path())
            .unwrap()
            .contains("dummy_private_arg"))
    }
    for op in ["jobs", "doctor", "stats"] {
        let o = f.cmd("cli").args([op, "--json"]).output().unwrap();
        assert!(o.status.success());
        let j: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
        if op == "stats" {
            assert_eq!(j["failed"], 1);
            assert_eq!(j["recorded"], 1)
        } else {
            assert_eq!(j["running"], serde_json::json!([]))
        }
    }
}

#[test]
fn shadow_is_private_and_never_controls_admission() {
    let f = Fixture::new();
    f.tool("cargo", "echo ran >> executions; exit 0");
    let explain = |extra: &str| {
        let out = f
            .cmd("cli")
            .args([
                "explain",
                "--json",
                "--",
                "cargo",
                "build",
                "--package",
                extra,
            ])
            .output()
            .unwrap();
        assert!(out.status.success());
        serde_json::from_slice::<serde_json::Value>(&out.stdout).unwrap()
    };
    let package = "private-package-name";
    assert_eq!(explain(package)["prediction"]["samples"], 0);
    assert!(!f.path("executions").exists());
    for _ in 0..3 {
        assert!(f
            .cmd("cargo")
            .args(["build", "--package", package])
            .status()
            .unwrap()
            .success())
    }
    let p = explain(package);
    assert_eq!(p["prediction"]["samples"], 3);
    assert_eq!(p["prediction"]["basis"], "exact");
    assert!(p["prediction"]["peak_bytes_p90"].as_u64().unwrap() > 0);
    assert_eq!(explain("else")["prediction"]["basis"], "project");
    let stats = f
        .cmd("cli")
        .args(["stats", "--prediction", "--json"])
        .output()
        .unwrap();
    let v: serde_json::Value = serde_json::from_slice(&stats.stdout).unwrap();
    assert_eq!(v["prediction"]["unknown"], 1);
    assert_eq!(v["prediction"]["cpu_pairs"], 2);
    assert_eq!(v["prediction"]["memory_pairs"], 2);
    for e in std::fs::read_dir(f.path("state/events")).unwrap() {
        let path = e.unwrap().path();
        assert!(!std::fs::read_to_string(&path).unwrap().contains(package));
        if path.extension().is_some_and(|x| x == "json") {
            std::fs::write(path, "broken").unwrap()
        }
    }
    assert_eq!(explain(package)["prediction"]["basis"], "unknown");
    assert!(f
        .cmd("cargo")
        .args(["build", "--package", package])
        .status()
        .unwrap()
        .success());
    assert_eq!(explain(package)["prediction"]["samples"], 1);
    assert_eq!(
        std::fs::read_to_string(f.path("executions"))
            .unwrap()
            .lines()
            .count(),
        4
    );
}

#[test]
fn shadow_skips_exceptions_and_contention() {
    let f = Fixture::new();
    f.tool("go", "exit 0");
    for (name, value) in [("BUILD_CACHE_BYPASS", "1"), ("BUILD_CACHE_LIMITS", "off")] {
        assert!(f
            .cmd("go")
            .arg("build")
            .env(name, value)
            .status()
            .unwrap()
            .success());
    }
    let lock = std::fs::File::open(f.path("state/events/lock")).unwrap();
    lock.try_lock().unwrap();
    assert!(f.cmd("go").arg("build").status().unwrap().success());
    drop(lock);
    let out = f
        .cmd("cli")
        .args(["stats", "--prediction", "--json"])
        .output()
        .unwrap();
    let stats: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(stats["prediction"]["samples"], 0);
    assert!(stats["prediction"]["cpu_mae_cores"].is_null());
}
