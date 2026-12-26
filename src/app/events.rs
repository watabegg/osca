use anyhow::Result;
use serde_json::{json, Value};
use std::{
    fs,
    io::{BufRead, BufReader, Write},
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};
pub(super) fn epoch() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}
const MAX: u64 = 32 * 1024 * 1024;
type Open = fn(&Path) -> Result<fs::File>;
pub fn append(dir: &Path, open: Open, mut event: Value) -> Result<()> {
    let now = epoch();
    let day = now / 86400;
    event["time"] = json!(now);
    if event["prediction"].is_object() {
        event["completed_us"] = json!(SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_micros());
    }
    let mut row = serde_json::to_vec(&event)?;
    row.push(b'\n');
    let mut files = Vec::new();
    let mut total = row.len() as u64;
    for file in fs::read_dir(dir)? {
        let file = file?;
        let p = file.path();
        if p.extension().is_some_and(|e| e == "jsonl") && file.file_type()?.is_file() {
            if let Some(d) = p
                .file_stem()
                .and_then(|s| s.to_str())
                .and_then(|s| s.parse::<u64>().ok())
            {
                let bytes = file.metadata()?.len();
                total += bytes;
                files.push((d, bytes, p));
            }
        }
    }
    files.sort();
    for (d, len, p) in files {
        if d.saturating_add(7) <= day || total > MAX {
            fs::remove_file(p)?;
            total -= len
        }
    }
    let mut f = open(&dir.join(format!("{day}.jsonl")))?;
    std::io::Seek::seek(&mut f, std::io::SeekFrom::End(0))?;
    f.write_all(&row)?;
    if event["code"] == 0 {
        if let Ok(s) = serde_json::from_value(event["prediction"]["actual"].clone()) {
            let _ = super::telemetry::publish(dir, s);
        }
    }
    Ok(())
}
pub fn stats(state: &Path, open: Open, hours: u64) -> Result<Value> {
    let now = epoch();
    let start = now.saturating_sub(hours * 3600);
    let mut stats = sbc_core::stats::Stats::default();
    for day in start / 86400..=now / 86400 {
        let p = state.join(format!("events/{day}.jsonl"));
        if !p.try_exists()? {
            continue;
        }
        let file = open(&p)?;
        for line in BufReader::new(file).lines() {
            stats.record(&line?, start);
        }
    }
    Ok(stats.report(hours))
}

pub fn simulate(
    state: &Path,
    limits: &sbc_core::scheduler::limits::Limits,
    args: &[std::ffi::OsString],
) -> Result<i32> {
    use sbc_core::{
        prediction::Estimate,
        scheduler::{
            budget::Budget,
            replay::{simulate, Arrival},
        },
    };
    let mut proposed = limits.clone();
    proposed.prediction.get_or_insert(Budget {
        max_jobs: (limits.slots * 2).min(64),
        memory_mib: 8192,
    });
    let mut hours = 24;
    let mut it = args[1..].iter();
    while let Some(arg) = it.next() {
        match arg.to_str() {
            Some("--json") => (),
            Some("--since") => {
                hours = it
                    .next()
                    .and_then(|s| s.to_str()?.strip_suffix('h')?.parse::<u64>().ok())
                    .unwrap_or(0);
            }
            _ => anyhow::bail!("simulate [--since 24h] [--json]"),
        }
    }
    anyhow::ensure!((1..=168).contains(&hours), "expected 1h..168h");
    let now = epoch();
    let start = now.saturating_sub(hours * 3600);
    let mut rows = Vec::new();
    for day in start / 86400..=now / 86400 {
        let path = state.join(format!("events/{day}.jsonl"));
        if !path.try_exists()? || !path.symlink_metadata()?.is_file() {
            continue;
        }
        for line in BufReader::new(fs::File::open(path)?).lines() {
            let Ok(v) = serde_json::from_str::<Value>(&line?) else {
                continue;
            };
            let Some(end) = v["completed_us"].as_u64() else {
                continue;
            };
            if end / 1_000_000 < start || v["code"] != 0 {
                continue;
            }
            let Some(duration) = v["prediction"]["actual"]["elapsed_us"].as_u64() else {
                continue;
            };
            let wait = v["wait_ms"].as_u64().unwrap_or(0).saturating_mul(1000);
            let at = end.saturating_sub(duration).saturating_sub(wait);
            let e = serde_json::from_value::<Estimate>(v["prediction"]["estimate"].clone()).ok();
            let reservation = proposed.reserve(e.as_ref().filter(|_| v["command"] != "other"));
            rows.push(Arrival {
                at,
                duration,
                reservation,
            });
        }
    }
    rows.sort_by_key(|r| r.at);
    let mut base = limits.clone();
    base.prediction = None;
    let data = json!({"hours":hours,"budget":proposed.prediction,"slots":limits.slots,"cpu_percent":limits.cpu_percent,
        "trusted":rows.iter().filter(|r|r.reservation.is_some_and(|v|v.trusted)).count(),
        "assumptions":"successful recorded batches, estimated arrivals, fixed durations, normal pressure, no queue expiry",
        "fifo":simulate(&base,&rows),"predicted":simulate(&proposed,&rows)});
    if args.iter().any(|s| s == "--json") {
        println!("{data}")
    } else {
        println!("{}", serde_json::to_string_pretty(&data)?)
    }
    Ok(0)
}
