use crate::platform::linux::config::{self, Config};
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
    let mut stats = sbc_core::stats::Stats::default();
    for day in start / 86400..=now / 86400 {
        let p = c.state_dir.join(format!("events/{day}.jsonl"));
        if !p.try_exists()? {
            continue;
        }
        let file = config::file(&p)?;
        for line in BufReader::new(file).lines() {
            stats.record(&line?, start);
        }
    }
    Ok(stats.report(hours))
}
