//! Reservations are advisory. All writers decide and publish under the queue lock.
use super::{
    admission::{Action, Demand},
    limits::Limits,
    pressure::Level,
};
use crate::prediction::Estimate;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Budget {
    pub max_jobs: usize,
    pub memory_mib: u64,
}
#[derive(Clone, Copy, Serialize, Deserialize, Default, Debug)]
pub struct Reservation {
    pub cpu_percent: u64,
    pub memory_mib: u64,
    pub trusted: bool,
}

impl Limits {
    pub fn reserve(&self, estimate: Option<&Estimate>) -> Option<Reservation> {
        let b = self.prediction?;
        let cpu = u64::from(self.cpu_percent);
        let base = Reservation {
            cpu_percent: cpu / self.slots as u64,
            memory_mib: b.memory_mib / self.slots as u64,
            trusted: false,
        };
        let Some(e) = estimate else { return Some(base) };
        if e.basis != "exact"
            || e.samples < 5
            || !matches!(e.confidence.as_str(), "medium" | "high")
        {
            return Some(base);
        }
        let (Some(cores), Some(bytes)) = (e.max_cores, e.max_bytes) else {
            return Some(base);
        };
        // Use the worst recent observation plus headroom. No job is free.
        Some(Reservation {
            cpu_percent: ((cores * 125.).ceil() as u64).max(1),
            memory_mib: bytes
                .div_ceil(1024 * 1024)
                .saturating_mul(5)
                .div_ceil(4)
                .max(64),
            trusted: true,
        })
    }
}
#[derive(Clone, Copy, Default)]
pub struct Load {
    pub count: usize,
    cpu: u64,
    mem: u64,
    unknown: bool,
}
impl Load {
    pub fn add(&mut self, r: Option<Reservation>) {
        self.count += 1;
        let r = r.unwrap_or_default();
        self.unknown |= !r.trusted;
        self.cpu = self.cpu.saturating_add(r.cpu_percent);
        self.mem = self.mem.saturating_add(r.memory_mib);
    }
    fn fits(self, l: &Limits, r: Option<Reservation>) -> bool {
        let Some(b) = l.prediction else {
            return self.count < l.slots;
        };
        // An oversized job must still be able to run alone.
        if self.count == 0 {
            return true;
        }
        let mut next = self;
        next.add(r);
        if next.unknown && next.count > l.slots {
            return false;
        }
        next.count <= b.max_jobs && next.cpu <= l.cpu_percent.into() && next.mem <= b.memory_mib
    }
}
#[derive(Clone, Copy)]
pub struct Head {
    pub reservation: Option<Reservation>,
    pub age_ms: u64,
    pub passed: bool,
}
impl Demand {
    pub fn decide(
        self,
        l: &Limits,
        level: Level,
        load: Load,
        request: Option<Reservation>,
        head: Option<Head>,
    ) -> Action {
        if l.prediction.is_none() || !self.batch || level != Level::Normal {
            return self.action(level, l.slots);
        }
        if self.preparing >= 4 || !load.fits(l, request) {
            return Action::Wait;
        }
        if self.ahead == 0 {
            return Action::Start;
        }
        // Only the immediate successor may pass, and only once per blocked head.
        if self.ahead == 1
            && request.is_some_and(|r| r.trusted)
            && head.is_some_and(|h| {
                !h.passed
                    && h.age_ms < 5000
                    && h.reservation.is_some()
                    && !load.fits(l, h.reservation)
            })
        {
            return Action::Start;
        }
        Action::Wait
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn bounded_backfill_and_pressure() {
        let l = Limits {
            prediction: Some(Budget {
                max_jobs: 4,
                memory_mib: 8192,
            }),
            ..Default::default()
        };
        let small = Some(Reservation {
            cpu_percent: 120,
            memory_mib: 500,
            trusted: true,
        });
        let large = Some(Reservation {
            cpu_percent: 750,
            memory_mib: 8000,
            trusted: true,
        });
        let mut load = Load::default();
        load.add(small);
        let d = Demand {
            batch: true,
            ahead: 1,
            running: 1,
            ..Default::default()
        };
        let head = Head {
            reservation: large,
            age_ms: 0,
            passed: false,
        };
        let decide = |h| d.decide(&l, Level::Normal, load, small, Some(h));
        assert_eq!(decide(head), Action::Start);
        assert_eq!(
            decide(Head {
                passed: true,
                ..head
            }),
            Action::Wait
        );
        assert_eq!(
            decide(Head {
                age_ms: 5000,
                ..head
            }),
            Action::Wait
        );
        assert_eq!(
            decide(Head {
                reservation: small,
                ..head
            }),
            Action::Wait
        );
        let mut front = Demand { ahead: 0, ..d };
        assert_eq!(
            front.decide(&l, Level::Normal, load, large, None),
            Action::Wait
        );
        assert_eq!(
            front.decide(&l, Level::Busy, load, small, None),
            Action::Wait
        );
        load.add(small);
        front.running = 2;
        assert_eq!(
            front.decide(&l, Level::Normal, load, l.reserve(None), None),
            Action::Wait
        );
        assert_eq!(
            front.decide(&l, Level::Normal, load, small, None),
            Action::Start
        );
        load.add(small);
        load.add(small);
        assert_eq!(
            front.decide(&l, Level::Normal, load, small, None),
            Action::Wait
        );
    }
}
