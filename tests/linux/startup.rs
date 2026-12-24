use super::common;
use std::{
    env,
    os::unix::fs::{symlink, PermissionsExt},
    path::Path,
    process::Command,
    time::Instant,
};

fn measure(exe: &Path, arg: &str) -> (f64, Vec<u8>) {
    let start = Instant::now();
    let out = Command::new(exe).arg(arg).output().unwrap();
    let ms = start.elapsed().as_secs_f64() * 1000.;
    assert!(out.status.success(), "{out:?}");
    (ms, out.stdout)
}

#[test]
#[ignore = "requires installed Cargo and Go and a quiet host"]
fn wrapper_overhead() {
    let temp = tempfile::tempdir().unwrap();
    for (name, arg) in [("cargo", "--version"), ("go", "version")] {
        let direct = env::split_paths(&env::var_os("PATH").unwrap())
            .filter(|p| !p.ends_with("build-cache/wrappers"))
            .map(|p| p.join(name))
            .find(|p| {
                p.metadata()
                    .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
            })
            .unwrap();
        let wrap = temp.path().join(name);
        symlink(common::BIN, &wrap).unwrap();
        let mut samples = Vec::new();
        for i in 0..31 {
            let (base, out) = measure(&direct, arg);
            let (wrapped, actual) = measure(&wrap, arg);
            assert_eq!(out, actual);
            if i > 0 {
                samples.push(wrapped - base);
            }
        }
        samples.sort_by(f64::total_cmp);
        let median = (samples[14] + samples[15]) / 2.;
        let p95 = samples[28];
        println!("{name}: median {median:.2} ms, p95 {p95:.2} ms");
        assert!(median <= 10. && p95 <= 25.);
    }
}
