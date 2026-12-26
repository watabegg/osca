use anyhow::{ensure, Result};
use serde::{Deserialize, Serialize};

#[derive(Deserialize, Serialize, Clone)]
#[serde(default, deny_unknown_fields)]
pub struct Limits {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prediction: Option<super::budget::Budget>,
    pub mode: String,
    pub slots: usize,
    pub wait_seconds: u64,
    pub cargo_jobs: u32,
    pub test_threads: u32,
    pub go_procs: u32,
    pub cpu_percent: u32,
}
impl Default for Limits {
    fn default() -> Self {
        Self {
            prediction: None,
            mode: "off".into(),
            slots: 2,
            wait_seconds: 300,
            cargo_jobs: 4,
            test_threads: 4,
            go_procs: 2,
            cpu_percent: 800,
        }
    }
}
impl Limits {
    pub fn parallelism(
        &self,
        tool: &str,
        family: &str,
    ) -> impl Iterator<Item = (&'static str, u32)> {
        [
            (tool == "cargo").then_some(("CARGO_BUILD_JOBS", self.cargo_jobs)),
            (tool == "cargo").then_some(("RUST_TEST_THREADS", self.test_threads)),
            (family == "go").then_some(("GOMAXPROCS", self.go_procs)),
        ]
        .into_iter()
        .flatten()
    }
    pub fn validate(&self) -> Result<()> {
        if let Some(b) = self.prediction {
            ensure!(
                (self.slots..=64).contains(&b.max_jobs)
                    && (64..=16_777_216).contains(&b.memory_mib),
                "invalid prediction budget"
            );
        }
        ensure!(
            matches!(self.mode.as_str(), "off" | "observe" | "enforce")
                && (1..=64).contains(&self.slots)
                && (1..=86400).contains(&self.wait_seconds)
                && (1..=102400).contains(&self.cpu_percent)
                && [self.cargo_jobs, self.test_threads, self.go_procs]
                    .iter()
                    .all(|v| (1..=1024).contains(v)),
            "invalid build limits"
        );
        Ok(())
    }
}
