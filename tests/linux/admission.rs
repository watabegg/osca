use super::common;
use common::*;
#[test]
fn cancelled_head() {
    let mut f = Fixture::new();
    f.cfg["build_limits"]["slots"] = 1.into();
    f.save();
    f.prepare();
    let mut first = f.held();
    wait(|| f.path("starts").exists());
    let mut group = vec![];
    for i in 1..=5 {
        group.push(f.cmd("go").args(["build", &i.to_string()]).spawn().unwrap());
        wait(|| f.count("q-") == i)
    }
    signal(&group[0], libc::SIGKILL);
    group[0].wait().unwrap();
    signal(&group[2], libc::SIGINT);
    assert_eq!(group[2].wait().unwrap().code(), Some(130));
    f.tool("go", r#"echo "$2" >> order"#);
    std::fs::write(f.path("done"), "").unwrap();
    first.wait().unwrap();
    for i in [1, 3, 4] {
        assert!(group[i].wait().unwrap().success())
    }
    assert_eq!(
        std::fs::read_to_string(f.path("order")).unwrap(),
        "2\n4\n5\n"
    );
    assert_eq!(f.count("b-") + f.count("q-"), 0)
}
#[test]
fn timeout() {
    let mut f = Fixture::new();
    f.cfg["build_limits"]["wait_seconds"] = 1.into();
    f.cfg["build_limits"]["slots"] = 1.into();
    f.save();
    f.prepare();
    let mut first = f.held();
    wait(|| f.path("starts").exists());
    assert_eq!(f.held().wait().unwrap().code(), Some(75));
    std::fs::write(f.path("done"), "").unwrap();
    first.wait().unwrap();
}

#[test]
fn stopped_waiter_expires() {
    let mut f = Fixture::new();
    f.cfg["build_limits"]["slots"] = 1.into();
    f.cfg["build_limits"]["wait_seconds"] = 1.into();
    f.save();
    f.prepare();
    let mut h = f.held();
    wait(|| f.path("starts").exists());
    let mut stopped = f.held();
    wait(|| f.count("q-") == 1);
    signal(&stopped, libc::SIGSTOP);
    f.cfg["build_limits"]["wait_seconds"] = 5.into();
    f.save();
    let mut next = f.cmd("go").arg("build").spawn().unwrap();
    wait(|| f.count("q-") == 2);
    std::fs::write(f.path("done"), "").unwrap();
    assert!(h.wait().unwrap().success());
    let status = next.wait().unwrap();
    signal(&stopped, libc::SIGCONT);
    assert_eq!(stopped.wait().unwrap().code(), Some(75));
    assert!(status.success());
    assert_eq!(f.count("q-"), 0);
}

#[test]
fn low_fd_does_not_start_tool() {
    use std::os::unix::process::CommandExt;
    let f = Fixture::new();
    f.prepare();
    let mut c = f.cmd("go");
    unsafe {
        c.pre_exec(|| {
            if libc::setrlimit(
                libc::RLIMIT_NOFILE,
                &libc::rlimit {
                    rlim_cur: 7,
                    rlim_max: 7,
                },
            ) == 0
            {
                Ok(())
            } else {
                Err(std::io::Error::last_os_error())
            }
        });
    }
    let out = c.arg("build").output().unwrap();
    assert!(!out.status.success());
    assert!(!f.path("starts").exists());
    assert!(f.cmd("cli").arg("jobs").output().unwrap().status.success());
    assert_eq!(f.count("b-") + f.count("p-"), 0);
}

#[test]
fn value_flags_select_batch_or_watch_while_full() {
    let mut f = Fixture::new();
    f.cfg["build_limits"]["slots"] = 1.into();
    f.save();
    f.prepare();
    f.tool("cargo", "echo ran > cargo-start");
    f.tool("npm", "echo ran > npm-start; read -r line || exit 0");
    let mut first = f.held();
    wait(|| f.path("starts").exists());
    let mut cargo = f
        .cmd("cargo")
        .args(["+stable", "--color=always", "--config", "a=1", "build"])
        .spawn()
        .unwrap();
    wait(|| f.count("q-") == 1);
    let mut watch = f
        .cmd("npm")
        .args(["run", "build", "--", "--watch=true"])
        .stdin(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    wait(|| f.path("npm-start").exists());
    assert_eq!(f.count("u-"), 1);
    assert!(!f.path("cargo-start").exists());
    std::fs::write(f.path("done"), "").unwrap();
    assert!(first.wait().unwrap().success());
    assert!(cargo.wait().unwrap().success());
    assert!(f.path("cargo-start").exists());
    drop(watch.stdin.take());
    assert!(watch.wait().unwrap().success());
}
