use super::common;
use common::*;
#[test]
fn quit() {
    let f = Fixture::new();
    f.prepare();
    let mut child = f.held();
    wait(|| f.path("starts").exists());
    signal(&child, libc::SIGINT);
    assert_eq!(child.wait().unwrap().code(), Some(130));
}
#[test]
fn orphan_holds_slot() {
    let mut f = Fixture::new();
    f.cfg["build_limits"]["slots"] = 1.into();
    f.save();
    f.prepare();
    let mut a = f.held();
    wait(|| f.path("starts").exists());
    a.kill().unwrap();
    a.wait().unwrap();
    let mut b = f.held();
    wait(|| f.count("q-") == 1);
    assert_eq!(
        std::fs::read_to_string(f.path("starts"))
            .unwrap()
            .lines()
            .count(),
        1
    );
    std::fs::write(f.path("done"), "").unwrap();
    assert!(b.wait().unwrap().success());
}
#[test]
fn preserve_exit() {
    let f = Fixture::new();
    f.tool("go", "exit 42");
    assert_eq!(f.cmd("go").arg("test").status().unwrap().code(), Some(42));
}
