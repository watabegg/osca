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
