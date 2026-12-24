#![allow(dead_code)]
#[path = "../src/config.rs"]
mod config;
mod queue {
    pub fn now() -> u64 {
        0
    }
}
#[path = "../src/pressure.rs"]
mod pressure;
use pressure::{Level::*, *};
#[test]
fn recovery() {
    let x = Sample {
        available_kib: 10 << 20,
        cpu: 2.,
        io: 0.,
        memory: 0.,
    };
    let mut s = Normal;
    for (v, l) in [
        (x, Normal),
        (Sample { cpu: 40., ..x }, Busy),
        (
            Sample {
                available_kib: 1 << 20,
                memory: 2.,
                ..x
            },
            Hold,
        ),
        (x, Busy),
        (x, Normal),
    ] {
        s = decide(v, s);
        assert_eq!(s, l)
    }
    let state = State {
        mode: "admission".into(),
        boot: "b".into(),
        at: 1,
        sample: Some(x),
        level: Hold,
    };
    assert_eq!(state.previous(30002, "b"), Normal);
    assert_eq!(state.previous(2, "a"), Normal);
}

#[test]
fn compare_admission_and_fixed() {
    let input: Vec<Option<Sample>> =
        serde_json::from_str(include_str!("fixtures/pressure/recovery.json")).unwrap();
    for _ in 0..5 {
        for adaptive in [false, true] {
            let mut previous = Normal;
            let slots: Vec<_> = input
                .iter()
                .map(|x| {
                    previous = x.map(|v| decide(v, previous)).unwrap_or_default();
                    if adaptive {
                        previous.slots(2)
                    } else {
                        2
                    }
                })
                .collect();
            assert_eq!(slots, if adaptive { [2, 1, 0, 1, 2, 2] } else { [2; 6] });
        }
    }
}
