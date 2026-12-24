//! Per-invocation overrides are shared by explicit commands and tool wrappers.
use sbc_core::scheduler::limits::Limits;
use std::{env, process::Command};

pub struct Execution {
    pub depth: u32,
    pub bypass: bool,
    pub managed: bool,
}
impl Execution {
    pub fn from_env(limits: &Limits) -> Option<Self> {
        let depth = env::var("BUILD_CACHE_LAUNCH_DEPTH")
            .unwrap_or_else(|_| "0".into())
            .parse()
            .ok()?;
        (depth < 16).then(|| Self {
            depth,
            bypass: env::var("BUILD_CACHE_BYPASS").as_deref() == Ok("1"),
            managed: limits.mode == "enforce"
                && env::var("BUILD_CACHE_LIMITS").as_deref() != Ok("off"),
        })
    }
}
pub fn parallelism(cmd: &mut Command, limits: &Limits, tool: &str, family: &str, ceiling: u32) {
    for (key, value) in limits.parallelism(tool, family) {
        if env::var_os(key).is_none() {
            cmd.env(key, value.min(ceiling).to_string());
        }
    }
}
