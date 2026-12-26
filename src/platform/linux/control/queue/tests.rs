use super::*;
use crate::platform::linux::pressure::{self, Sample};
use std::sync::{
    atomic::{AtomicUsize, Ordering::SeqCst},
    mpsc,
};

#[test]
fn pressure_controls_live_fifo() {
    let dir = tempfile::tempdir().unwrap();
    let mut c: Config =
        serde_json::from_str(include_str!("../../../../../config.example.json")).unwrap();
    c.state_dir = dir.path().into();
    c.build_limits.wait_seconds = 10;
    let input: Vec<Option<Sample>> = serde_json::from_str(include_str!(
        "../../../../../tests/fixtures/pressure/recovery.json"
    ))
    .unwrap();
    let phase = AtomicUsize::new(0);
    let (tx, rx) = mpsc::channel();
    let acquire = |name: &str| {
        let sig = Signals::new().unwrap();
        let result = enter_with(&c, name, "build", true, &sig, None, |_, root| {
            let i = phase.load(SeqCst);
            let level = pressure::sample_with("admission".into(), root, || input[i])?;
            tx.send((name.to_owned(), level.slots(2))).unwrap();
            Ok(level)
        })
        .unwrap();
        let Decision::Go(mut permit) = result else {
            panic!("unexpected rejection")
        };
        drop(permit.preparing.take());
        permit.lease.take().unwrap()
    };
    let expect = |name: &str, slots| {
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(3)).unwrap(),
            (name.to_owned(), slots)
        )
    };
    let counts = || {
        let dir = root(&c);
        let _guard = lock(&dir).unwrap();
        let jobs = scan(&dir).unwrap();
        let n = |prefix: &str| jobs.iter().filter(|j| j.key.starts_with(prefix)).count();
        (n("b-"), n("q-"))
    };
    let a = acquire("a");
    let b = acquire("b");
    expect("a", 2);
    expect("b", 2);
    assert_eq!(counts(), (2, 0));
    drop(b);
    phase.store(1, SeqCst);
    std::thread::scope(|s| {
        let head = s.spawn(|| acquire("head"));
        expect("head", 1);
        assert_eq!(counts(), (1, 1));
        let next = s.spawn(|| acquire("next"));
        let deadline = Instant::now() + Duration::from_secs(2);
        while counts() != (1, 2) {
            assert!(Instant::now() < deadline);
            sleep(Duration::from_millis(5));
        }
        phase.store(2, SeqCst);
        drop(a);
        expect("head", 0);
        assert_eq!(counts(), (0, 2));
        phase.store(3, SeqCst);
        expect("head", 1);
        // Hold -> Busy. The next head samples the recovered host again.
        let first = head.join().unwrap();
        let second = next.join().unwrap();
        expect("next", 2);
        assert_eq!(counts(), (2, 0));
        drop((first, second));
    });
    assert_eq!(counts(), (0, 0));
}
