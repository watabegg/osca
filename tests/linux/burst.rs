use super::common;
use common::*;
#[test]
fn bounded() {
    let f = Fixture::new();
    f.prepare();
    let mut holders = [f.held(), f.held()];
    wait(|| {
        std::fs::read_to_string(f.path("starts"))
            .unwrap_or_default()
            .lines()
            .count()
            == 2
    });
    let mut group: Vec<_> = (0..64)
        .map(|_| {
            f.cmd("go")
                .arg("build")
                .stderr(std::process::Stdio::null())
                .spawn()
                .unwrap()
        })
        .collect();
    wait(|| f.count("q-") == 32);
    wait(|| {
        group
            .iter_mut()
            .filter_map(|p| p.try_wait().unwrap())
            .count()
            == 32
    });
    assert_eq!(f.count("b-"), 2);
    std::fs::write(f.path("done"), "").unwrap();
    for h in &mut holders {
        assert!(h.wait().unwrap().success())
    }
    let mut rejected = 0;
    for mut p in group {
        match p.wait().unwrap().code() {
            Some(75) => rejected += 1,
            Some(0) => (),
            x => panic!("{x:?}"),
        }
    }
    assert_eq!(rejected, 32);
    assert_eq!(f.count("q-") + f.count("b-"), 0);
}

#[test]
#[ignore = "bounded stress test"]
fn saturated_rejections() {
    use std::{process::Stdio, thread, time::Instant};
    let mut f = Fixture::new();
    f.cfg["build_limits"]["wait_seconds"] = 60.into();
    f.save();
    f.prepare();
    let mut holders = [f.held(), f.held()];
    wait(|| f.count("b-") == 2 && f.path("starts").exists());
    let request = || {
        let mut c = f.cmd("go");
        c.arg("build").stderr(Stdio::null());
        c
    };
    let mut waiters: Vec<_> = (0..32).map(|_| request().spawn().unwrap()).collect();
    wait(|| f.count("q-") == 32);
    for n in [100, 500, 1000] {
        let start = Instant::now();
        thread::scope(|s| {
            for i in 0..8 {
                let send = &request;
                s.spawn(move || {
                    for _ in (i..n).step_by(8) {
                        assert_eq!(send().status().unwrap().code(), Some(75))
                    }
                });
            }
        });
        println!("{n} rejected via 8 workers in {:?}", start.elapsed());
        assert_eq!(f.count("q-"), 32);
        assert_eq!(f.count("b-"), 2);
    }
    std::fs::write(f.path("done"), "").unwrap();
    for p in holders.iter_mut().chain(waiters.iter_mut()) {
        assert!(p.wait().unwrap().success())
    }
}

#[test]
fn watch_reuses_capacity() {
    let f = Fixture::new();
    f.prepare();
    let mut active = Vec::new();
    for n in 1..=16 {
        active.push(f.cmd("go").args(["other", "hold"]).spawn().unwrap());
        wait(|| {
            std::fs::read_to_string(f.path("starts"))
                .unwrap_or_default()
                .lines()
                .count()
                == n
        });
    }
    let watch = || f.cmd("go").args(["test", "--watch"]).status().unwrap();
    assert_eq!(watch().code(), Some(75));
    let mut first = active.pop().unwrap();
    signal(&first, libc::SIGTERM);
    assert_eq!(first.wait().unwrap().code(), Some(143));
    assert!(watch().success());
    std::fs::write(f.path("done"), "").unwrap();
    for mut p in active {
        assert!(p.wait().unwrap().success())
    }
}
