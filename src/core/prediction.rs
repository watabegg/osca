//! Bounded, backwards-looking estimates for telemetry and optional reservations.
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub struct Key {
    pub operation: u64,
    pub project: u64,
    pub variant: u64,
}
#[derive(Default, Clone, Copy, Serialize, Deserialize)]
pub struct Usage {
    pub cpu_us: Option<u64>,
    pub peak_bytes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cgroup_peak_bytes: Option<u64>,
}
#[derive(Clone, Copy, Serialize, Deserialize)]
pub struct Sample {
    pub key: Key,
    pub time: u64,
    pub elapsed_us: u64,
    pub usage: Usage,
}
impl Sample {
    pub fn cores(&self) -> Option<f64> {
        Some(self.usage.cpu_us? as f64 / self.elapsed_us.max(1) as f64)
    }
}

#[derive(Serialize, Deserialize, Default)]
#[serde(default)]
pub struct Estimate {
    pub samples: usize,
    pub basis: String,
    pub confidence: String,
    pub cores_p75: Option<f64>,
    pub peak_bytes_p90: Option<u64>,
    pub cgroup_peak_bytes_p90: Option<u64>,
    pub cgroup_samples: usize,
    pub max_bytes: Option<u64>,
    pub max_cores: Option<f64>,
    pub elapsed_us_p50: Option<u64>,
}

fn percentile<T: Copy + PartialOrd>(mut values: Vec<T>, p: usize) -> Option<T> {
    values.sort_unstable_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    values
        .get((values.len() * p).div_ceil(100).checked_sub(1)?)
        .copied()
}

pub fn estimate(key: Key, history: &[Sample]) -> Estimate {
    let mut group = Vec::new();
    let mut basis = "unknown";
    for level in ["exact", "project", "operation"] {
        let candidates: Vec<_> = history
            .iter()
            .filter(|s| match level {
                "exact" => s.key == key,
                "project" => s.key.operation == key.operation && s.key.project == key.project,
                _ => s.key.operation == key.operation,
            })
            .collect();
        // Prefer specific evidence on ties. Broaden only for sparse histories.
        if candidates.len() > group.len() {
            basis = level;
            group = candidates;
        }
        if group.len() >= 3 {
            break;
        }
    }
    let times: Vec<_> = group.iter().map(|s| s.elapsed_us).collect();
    let median = percentile(times.clone(), 50);
    let spread = percentile(times, 90).unwrap_or(0) > median.unwrap_or(0).saturating_mul(3);
    let cpu: Vec<_> = group.iter().filter_map(|s| s.cores()).collect();
    let mem: Vec<_> = group.iter().filter_map(|s| s.usage.peak_bytes).collect();
    let peaks: Vec<_> = group
        .iter()
        .filter_map(|s| s.usage.cgroup_peak_bytes)
        .collect();
    let incomplete = cpu.len() != group.len() || mem.len() != group.len();
    let confidence = if group.is_empty() {
        "unknown"
    } else if incomplete || spread || basis != "exact" || cpu.len().min(mem.len()) < 3 {
        "low"
    } else if group.len() >= 12 && cpu.len() == group.len() && mem.len() == group.len() {
        "high"
    } else {
        "medium"
    };
    Estimate {
        samples: group.len(),
        basis: basis.into(),
        confidence: confidence.into(),
        max_bytes: mem.iter().chain(&peaks).max().copied(),
        max_cores: cpu.iter().copied().reduce(f64::max),
        cores_p75: percentile(cpu, 75),
        peak_bytes_p90: percentile(mem, 90),
        cgroup_samples: peaks.len(),
        cgroup_peak_bytes_p90: percentile(peaks, 90),
        elapsed_us_p50: median,
    }
}

#[test]
fn levels_missing_metrics_and_outliers() {
    let key = Key {
        operation: 1,
        project: 2,
        variant: 3,
    };
    let mut history = Vec::new();
    assert_eq!(estimate(key, &history).basis, "unknown");
    for i in 1..=4 {
        history.push(Sample {
            key,
            time: 0,
            elapsed_us: 10,
            usage: Usage {
                cpu_us: Some(i * 10),
                peak_bytes: None,
                cgroup_peak_bytes: (i == 2).then_some(500),
            },
        });
    }
    let p = estimate(key, &history);
    assert_eq!(p.cores_p75, Some(3.));
    assert_eq!(p.peak_bytes_p90, None);
    assert_eq!(p.cgroup_peak_bytes_p90, Some(500));
    assert_eq!(
        estimate(Key { variant: 4, ..key }, &history).basis,
        "project"
    );
    assert_eq!(
        estimate(Key { project: 4, ..key }, &history).basis,
        "operation"
    );
    assert_eq!(
        estimate(
            Key {
                operation: 4,
                ..key
            },
            &history
        )
        .samples,
        0
    );
    for s in &mut history {
        s.usage.peak_bytes = Some(42)
    }
    assert_eq!(estimate(key, &history).confidence, "medium");
    history[0].elapsed_us = 100;
    assert_eq!(estimate(key, &history).confidence, "low");
}
