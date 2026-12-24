use super::common;
use common::*;
#[test]
fn observed() {
    let f = Fixture::new();
    f.tool("go", "exit 0");
    std::fs::write(f.path("state/pressure-mode"), "observe").unwrap();
    assert!(f.cmd("go").arg("test").status().unwrap().success());
    let j: serde_json::Value = serde_json::from_slice(
        &f.cmd("cli")
            .args(["jobs", "--json"])
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap();
    assert_eq!(j["pressure_mode"], "observe");
    assert!(j["last_pressure"]["sample"]["cpu"].is_number());
}
