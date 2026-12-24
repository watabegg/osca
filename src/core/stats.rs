//! Aggregate the same JSONL event format regardless of the storage backend.
use serde_json::{json, Value};

#[derive(Default)]
pub struct Stats {
    waits: Vec<u64>,
    failed: usize,
    rejected: usize,
    exceptions: usize,
    malformed: usize,
    total: usize,
    queued: usize,
}
impl Stats {
    pub fn record(&mut self, line: &str, start: u64) {
        let Ok(v) = serde_json::from_str::<Value>(line) else {
            self.malformed += 1;
            return;
        };
        if v["time"].as_u64().unwrap_or(0) < start {
            return;
        }
        self.total += 1;
        self.failed += usize::from(v["code"] != 0);
        self.rejected += usize::from(v["rejected"] == true);
        self.exceptions += usize::from(v["cache_bypass"] == true || v["limits_off"] == true);
        if let Some(ms) = v["wait_ms"].as_u64() {
            self.queued += usize::from(ms > 0);
            self.waits.push(ms);
        }
    }
    pub fn report(mut self, hours: u64) -> Value {
        self.waits.sort_unstable();
        let percentile = |n: usize| {
            self.waits
                .get((self.waits.len() * n).div_ceil(100).saturating_sub(1))
                .copied()
        };
        json!({
            "hours":hours,"recorded":self.total,"failed":self.failed,
            "rejected":self.rejected,"exceptions":self.exceptions,"malformed":self.malformed,
            "wait_samples":self.waits.len(),"positive_wait":self.queued,
            "median_ms":percentile(50),"p95_ms":percentile(95),"coverage":"best-effort"
        })
    }
}
#[test]
fn stats_window() {
    let mut stats = Stats::default();
    for line in [
        "bad",
        r#"{"time":3,"code":0,"wait_ms":80}"#,
        r#"{"time":4,"code":0,"wait_ms":0}"#,
        r#"{"time":5,"code":75,"rejected":true,"wait_ms":250}"#,
    ] {
        stats.record(line, 4);
    }
    let report = stats.report(24);
    assert_eq!(report["recorded"], 2);
    assert_eq!(report["malformed"], 1);
    assert_eq!(report["rejected"], 1);
    assert_eq!(report["median_ms"], 0);
    assert_eq!(report["p95_ms"], 250);
}
