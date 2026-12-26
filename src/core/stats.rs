//! Aggregate the same JSONL event format regardless of the storage backend.
use serde_json::{json, Value};

#[derive(Default)]
pub struct Stats {
    waits: Vec<u64>,
    predictions: PredictionStats,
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
        self.predictions.record(&v["prediction"]);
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
            "prediction":self.predictions.report(),"hours":hours,"recorded":self.total,"failed":self.failed,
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

#[derive(Default)]
struct PredictionStats {
    lookup: Vec<u64>,
    unknown: usize,
    cpu_count: usize,
    cpu_absolute_error: f64,
    cgroup_count: usize,
    cgroup_under: usize,
    peak_count: usize,
    under: usize,
    elapsed_count: usize,
    elapsed_absolute_error: f64,
}
impl PredictionStats {
    fn record(&mut self, row: &Value) {
        let Some(us) = row["lookup_us"].as_u64() else {
            return;
        };
        self.lookup.push(us);
        let p = &row["estimate"];
        if p["samples"] == 0 {
            self.unknown += 1
        }
        if let (Some(actual), Some(predicted)) = (row["cores"].as_f64(), p["cores_p75"].as_f64()) {
            self.cpu_count += 1;
            self.cpu_absolute_error += (actual - predicted).abs();
        }
        let actual = &row["actual"];
        if let (Some(a), Some(b)) = (
            actual["usage"]["peak_bytes"].as_u64(),
            p["peak_bytes_p90"].as_u64(),
        ) {
            self.peak_count += 1;
            self.under += usize::from(a > b);
        }
        if let (Some(a), Some(b)) = (
            actual["usage"]["cgroup_peak_bytes"].as_u64(),
            p["cgroup_peak_bytes_p90"].as_u64(),
        ) {
            self.cgroup_count += 1;
            self.cgroup_under += usize::from(a > b);
        }
        if let (Some(a), Some(b)) = (actual["elapsed_us"].as_u64(), p["elapsed_us_p50"].as_u64()) {
            self.elapsed_count += 1;
            self.elapsed_absolute_error += a.abs_diff(b) as f64;
        }
    }
    fn report(mut self) -> Value {
        self.lookup.sort_unstable();
        let mean = |v: f64, n: usize| (n > 0).then(|| v / n as f64);
        json!({"mode":"shadow","samples":self.lookup.len(),"unknown":self.unknown,
            "lookup_p99_us":self.lookup.get((self.lookup.len()*99).div_ceil(100).saturating_sub(1)),
            "cpu_pairs":self.cpu_count,"cpu_mae_cores":mean(self.cpu_absolute_error,self.cpu_count),
            "cgroup_pairs":self.cgroup_count,"cgroup_underestimated":self.cgroup_under,
            "memory_pairs":self.peak_count,"memory_underestimated":self.under,
            "memory_underestimation_pct":mean(100.*self.under as f64,self.peak_count),
            "duration_pairs":self.elapsed_count,"duration_mae_ms":mean(self.elapsed_absolute_error/1000.,self.elapsed_count)})
    }
}
