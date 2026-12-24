use crate::config::{self, Config};
use anyhow::Result;
use serde_json::{json, Value};
use std::{
    fs,
    io::{BufRead, BufReader, Write},
    os::fd::AsRawFd,
    time::{SystemTime, UNIX_EPOCH},
};
fn epoch() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}
const MAX: u64 = 32 * 1024 * 1024;
pub fn record(c: &Config, mut event: Value) -> Result<()> {
    let dir = c.state_dir.join("events");
    config::directory(&dir)?;
    let guard = config::file(&dir.join("lock"))?;
    if unsafe { libc::flock(guard.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        return Ok(());
    }
    let now = epoch();
    let day = now / 86400;
    event["time"] = json!(now);
    let mut row = serde_json::to_vec(&event)?;
    row.push(b'\n');
    let mut files = Vec::new();
    let mut total = row.len() as u64;
    for file in fs::read_dir(&dir)? {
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
        if d + 7 <= day || total > MAX {
            fs::remove_file(p)?;
            total -= len
        }
    }
    let mut f = config::file(&dir.join(format!("{day}.jsonl")))?;
    std::io::Seek::seek(&mut f, std::io::SeekFrom::End(0))?;
    f.write_all(&row)?;
    Ok(())
}
pub fn stats(c: &Config, hours: u64) -> Result<Value> {
    let now = epoch();
    let start = now.saturating_sub(hours * 3600);
    let mut waits = vec![];
    let (mut failed, mut rejected, mut exceptions, mut malformed, mut total, mut queued) =
        (0, 0, 0, 0, 0, 0);
    for day in start / 86400..=now / 86400 {
        let p = c.state_dir.join(format!("events/{day}.jsonl"));
        if !p.try_exists()? {
            continue;
        }
        let file = config::file(&p)?;
        for line in BufReader::new(file).lines() {
            let Ok(v) = serde_json::from_str::<Value>(&line?) else {
                malformed += 1;
                continue;
            };
            if v["time"].as_u64().unwrap_or(0) < start {
                continue;
            }
            total += 1;
            if v["code"] != 0 {
                failed += 1
            }
            if v["rejected"] == true {
                rejected += 1
            }
            if v["cache_bypass"] == true || v["limits_off"] == true {
                exceptions += 1
            }
            if let Some(ms) = v["wait_ms"].as_u64() {
                if ms > 0 {
                    queued += 1
                }
                waits.push(ms);
            }
        }
    }
    waits.sort_unstable();
    let percentile = |n: usize| {
        waits
            .get((waits.len() * n).div_ceil(100).saturating_sub(1))
            .copied()
    };
    Ok(
        json!({"hours":hours,"recorded":total,"failed":failed,"rejected":rejected,"exceptions":exceptions,"malformed":malformed,"wait_samples":waits.len(),"positive_wait":queued,"median_ms":percentile(50),"p95_ms":percentile(95),"coverage":"best-effort"}),
    )
}
