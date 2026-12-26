//! One bounded snapshot per shard, replaced under the existing nonblocking
//! event lock. Predictions only read a single snapshot and never take a lock.
use anyhow::{ensure, Result};
use sbc_core::{
    policy,
    prediction::{estimate, Estimate, Key, Sample, Usage},
    scheduler::pressure::Level,
};
use serde_json::{json, Value};
use std::{
    env,
    ffi::OsString,
    fs,
    hash::{DefaultHasher, Hash, Hasher},
    io::Read,
    path::{Path, PathBuf},
    time::Instant,
};

use super::events::epoch;
const CAP: usize = 64;
fn digest(v: impl Hash) -> u64 {
    let mut h = DefaultHasher::new();
    v.hash(&mut h);
    h.finish()
}
fn fingerprint(tool: &str, args: &[OsString]) -> Option<Key> {
    let cwd = env::current_dir().ok()?;
    let (op, _) = policy::classify(tool, args);
    let mut flags = Vec::new();
    let mut words = args.iter().filter_map(|s| s.to_str());
    while let Some(word) = words.next() {
        if word == "--" {
            break;
        }
        let flag = word.split('=').next()?;
        match flag {
            "--release"
            | "--all-features"
            | "--no-default-features"
            | "--workspace"
            | "--all-targets"
            | "-race" => flags.push(word),
            "-p" | "--package" | "-F" | "--features" | "--profile" | "--target"
            | "--manifest-path" | "--filter" | "--prefix" | "-C" | "--workspace-dir" => {
                flags.push(word);
                if !word.contains('=') {
                    flags.extend(words.next());
                }
            }
            _ if matches!(tool, "go" | "golangci-lint") && !word.starts_with('-') => {
                flags.push(word)
            }
            _ => (),
        }
    }
    let locks: &[&str] = match tool {
        "cargo" => &["Cargo.lock"],
        "go" | "golangci-lint" => &["go.sum", "go.mod"],
        "npm" | "npx" | "pnpm" | "turbo" => &["package-lock.json", "pnpm-lock.yaml"],
        "uv" | "uvx" | "pip" | "pip3" => &["uv.lock"],
        _ => &[],
    };
    let stamps: Vec<_> = locks
        .iter()
        .map(|name| fs::symlink_metadata(cwd.join(name)).ok()?.modified().ok())
        .collect();
    Some(Key {
        operation: digest((tool, op)),
        project: digest(cwd),
        variant: digest((flags, stamps)),
    })
}
fn shard(dir: &Path, key: Key) -> PathBuf {
    dir.join(format!("shadow-v1-{:02x}.json", key.operation % 128))
}
fn history(dir: &Path, key: Key) -> Vec<Sample> {
    let path = shard(dir, key);
    if !path
        .symlink_metadata()
        .is_ok_and(|m| m.is_file() && m.len() <= 32768)
    {
        return vec![];
    }
    let Some(mut rows) = fs::File::open(path).ok().and_then(|f| {
        serde_json::from_reader::<_, Vec<Sample>>(std::io::BufReader::new(f.take(32768))).ok()
    }) else {
        return vec![];
    };
    let now = epoch();
    rows.retain(|s| s.time <= now && now - s.time < 7 * 86400 && s.elapsed_us > 0);
    rows
}
pub(super) fn publish(dir: &Path, s: Sample) -> Result<()> {
    let mut rows = history(dir, s.key);
    rows.push(s);
    rows.drain(..rows.len().saturating_sub(CAP));
    let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
    serde_json::to_writer(tmp.as_file_mut(), &rows)?;
    tmp.persist(shard(dir, s.key))?;
    Ok(())
}
pub struct Forecast {
    key: Key,
    pub estimate: Estimate,
    lookup_us: u128,
}
impl Forecast {
    pub fn load(root: &Path, tool: &str, args: &[OsString]) -> Option<Self> {
        let start = Instant::now();
        let key = fingerprint(tool, args)?;
        let estimate = estimate(key, &history(&root.join("events"), key));
        Some(Self {
            key,
            estimate,
            lookup_us: start.elapsed().as_micros(),
        })
    }
    pub fn finish(
        self,
        elapsed_us: u64,
        usage: Usage,
        source: &str,
        level: Option<Level>,
    ) -> Value {
        let sample = Sample {
            key: self.key,
            time: epoch(),
            elapsed_us: elapsed_us.max(1),
            usage,
        };
        json!({"estimate":self.estimate,"lookup_us":self.lookup_us,"actual":sample,"cores":sample.cores(),"source":source,"admission_level":level})
    }
}
pub fn explain(
    root: &Path,
    args: &[OsString],
    limits: &sbc_core::scheduler::limits::Limits,
) -> Result<i32> {
    let compact = args.get(1).is_some_and(|s| s == "--json");
    let i = 1 + usize::from(compact);
    ensure!(
        args.get(i).is_some_and(|s| s == "--") && args.len() > i + 1,
        "explain [--json] -- COMMAND [ARGS...]"
    );
    let tool = args[i + 1]
        .to_str()
        .ok_or_else(|| anyhow::anyhow!("invalid command"))?;
    let words = &args[i + 2..];
    let (op, batch) = policy::classify(tool, words);
    let f = Forecast::load(root, tool, words)
        .ok_or_else(|| anyhow::anyhow!("cannot identify working directory"))?;
    let metric = if cfg!(windows) {
        "job commit"
    } else {
        "max RSS"
    };
    let execution = super::execution::Execution::from_env(limits);
    let active = execution.as_ref().is_some_and(|e| e.managed) && limits.prediction.is_some();
    let reservation = if active && batch {
        limits.reserve(
            execution
                .filter(|e| !e.bypass && op != "other")
                .map(|_| &f.estimate),
        )
    } else {
        None
    };
    let mode = if active { "predictive" } else { "shadow" };
    let reason = match reservation {
        Some(r) if r.trusted => "exact history, recent maxima plus 25% headroom",
        Some(_) => "baseline reservation, insufficient matching history or high variance",
        None if !batch => "not automatically classified as batch",
        None => "estimates do not affect the queue",
    };
    let data = json!({"memory_metric":metric,"mode":mode,"command":op,"classified_batch":batch,"prediction":f.estimate,"lookup_us":f.lookup_us,
        "reservation":reservation,"budget":limits.prediction,"reason":reason});
    if compact {
        println!("{data}")
    } else {
        let p = f.estimate;
        println!(
            "{mode} ({}, {} samples, {} confidence)",
            p.basis, p.samples, p.confidence
        );
        println!(
            "CPU p75       {}",
            p.cores_p75
                .map_or("unknown".into(), |v| format!("{v:.2} cores"))
        );
        println!(
            "{metric} p90   {}",
            p.peak_bytes_p90.map_or("unknown".into(), |v| format!(
                "{:.1} MiB",
                v as f64 / 1048576.
            ))
        );
        if let Some(v) = p.cgroup_peak_bytes_p90 {
            println!(
                "Cgroup p90    {:.1} MiB ({} samples)",
                v as f64 / 1048576.,
                p.cgroup_samples
            );
        }
        println!(
            "Duration p50  {}",
            p.elapsed_us_p50
                .map_or("unknown".into(), |v| format!("{:.3} s", v as f64 / 1e6))
        );
        if let Some(r) = reservation {
            println!("Reservation   {}% CPU, {} MiB", r.cpu_percent, r.memory_mib);
        }
        println!("{reason}");
    }
    Ok(0)
}

#[test]
fn snapshot_is_bounded_and_expires() {
    let dir = tempfile::tempdir().unwrap();
    let key = Key {
        operation: 12,
        project: 42,
        variant: 7,
    };
    let mut sample = Sample {
        key,
        time: epoch() - 7 * 86400,
        elapsed_us: 1,
        usage: Usage::default(),
    };
    publish(dir.path(), sample).unwrap();
    assert!(history(dir.path(), key).is_empty());
    sample.time = epoch();
    for i in 1..=CAP + 3 {
        sample.elapsed_us = i as u64;
        publish(dir.path(), sample).unwrap();
    }
    let rows = history(dir.path(), key);
    assert_eq!(rows.len(), CAP);
    assert_eq!(rows[0].elapsed_us, 4);
}
