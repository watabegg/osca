//! Compare identical arrivals and service times with no host pressure or startup delay.
use super::{
    admission::{Action, Demand},
    budget::{Head, Load, Reservation},
    limits::Limits,
    pressure::Level,
};
use serde_json::{json, Value};
use std::collections::VecDeque;

#[derive(Clone, Copy)]
pub struct Arrival {
    pub at: u64,
    pub duration: u64,
    pub reservation: Option<Reservation>,
}

pub fn simulate(l: &Limits, arrivals: &[Arrival]) -> Value {
    let mut iter = arrivals.iter().copied().peekable();
    let mut active: Vec<(u64, Option<Reservation>)> = Vec::new();
    let mut pending = VecDeque::new();
    let mut waits = Vec::new();
    let mut peak = 0;
    let mut bypass = 0;
    let mut passed = false;
    let mut now = 0;
    loop {
        let end = active.iter().map(|x| x.0).min();
        let Some(next) = iter.peek().map(|a| a.at).into_iter().chain(end).min() else {
            break;
        };
        now = next;
        active.retain(|x| x.0 > now);
        while iter.peek().is_some_and(|a| a.at <= now) {
            pending.push_back(iter.next().unwrap());
        }
        let mut load = Load::default();
        for (_, r) in &active {
            load.add(*r)
        }
        while let Some(first) = pending.front() {
            let h = Head {
                reservation: first.reservation,
                age_ms: (now - first.at) / 1000,
                passed,
            };
            let Some(index) = pending.iter().take(2).enumerate().find_map(|(ahead, a)| {
                let d = Demand {
                    batch: true,
                    running: load.count,
                    ahead,
                    ..Default::default()
                };
                (d.decide(l, Level::Normal, load, a.reservation, Some(h)) == Action::Start)
                    .then_some(ahead)
            }) else {
                break;
            };
            let job = pending.remove(index).unwrap();
            passed = index == 1;
            bypass += index;
            waits.push(now - job.at);
            load.add(job.reservation);
            active.push((now.saturating_add(job.duration), job.reservation));
            peak = peak.max(active.len());
        }
    }
    waits.sort_unstable();
    let p95 = waits
        .get((waits.len() * 95).div_ceil(100).saturating_sub(1))
        .map(|x| *x as f64 / 1000.);
    json!({"jobs":waits.len(),"peak_running":peak,"backfills":bypass,"wait_p95_ms":p95,
        "total_wait_ms":waits.iter().map(|x|*x as f64/1000.).sum::<f64>(),
        "span_ms":arrivals.first().map(|a|now.saturating_sub(a.at) as f64/1000.)})
}

#[test]
fn same_arrivals_different_admission() {
    let mut l = Limits::default();
    let light = Arrival {
        at: 1,
        duration: 10000,
        reservation: Some(Reservation {
            cpu_percent: 100,
            memory_mib: 100,
            trusted: true,
        }),
    };
    let group = [light; 4];
    assert_eq!(simulate(&l, &group)["total_wait_ms"], 20.);
    l.prediction = Some(super::budget::Budget {
        max_jobs: 4,
        memory_mib: 8192,
    });
    assert_eq!(simulate(&l, &group)["total_wait_ms"], 0.);
    let mut heavy = light;
    heavy.reservation.as_mut().unwrap().memory_mib = 9000;
    let replay = simulate(&l, &[light, heavy, light, light]);
    assert_eq!(replay["backfills"], 1);
    assert_eq!(replay["jobs"], 4);
    assert_eq!(replay["peak_running"], 2);
}
