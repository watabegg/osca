//! Only disposable build outputs and download caches are eligible. Never
//! traverse dependency sources, temp workspaces, or live daemon storage.
use super::file;
use crate::platform::native::Directory;
use anyhow::{ensure, Result};
use sbc_core::retention::{Pass, Retention};
use serde_json::{json, Value};
use std::{
    ffi::OsStr,
    fs::{File, TryLockError},
    path::{Path, PathBuf},
    time::SystemTime,
};

const ROOTS: &[&str] = &[
    "go/build",
    "rust/build",
    "node/turbo",
    "node/npm/_cacache",
    "python/pip/http-v2",
    "python/pip/wheels",
];

use crate::platform::contracts::{Pinned, Stamp};
struct Candidate {
    path: PathBuf,
    stamp: Stamp,
}
fn scan<D: Pinned>(d: &D, p: &Path, out: &mut Vec<Candidate>, skipped: &mut usize) -> Result<()> {
    ensure!(p.components().count() < 64, "cache nesting too deep");
    for name in d.entries()? {
        let lower = name.to_string_lossy().to_ascii_lowercase();
        if lower == ".env" || lower.starts_with(".env.") {
            *skipped += 1;
            continue;
        }
        let child = p.join(&name);
        match d.inspect(&name, None) {
            Ok(Some(stamp)) => out.push(Candidate { path: child, stamp }),
            Ok(None) => scan(&d.child(&name)?, &child, out, skipped)?,
            Err(_) => *skipped += 1,
        }
    }
    Ok(())
}
fn descend<D: Pinned>(root: &D, path: &Path) -> Result<Vec<D>> {
    let mut pins = Vec::new();
    for name in path.iter() {
        let d = pins.last().unwrap_or(root).child(name)?;
        pins.push(d);
    }
    Ok(pins)
}
pub fn guard(root: &Path) -> Result<Option<File>> {
    let f = file(&root.join("cache.lock"))?;
    match f.try_lock_shared() {
        Ok(()) => Ok(Some(f)),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Error(e)) => Err(e.into()),
    }
}
pub fn report(root: &Path, apply: bool, summary: bool) -> Result<Value> {
    let guard = file(&root.join("cache.lock"))?;
    if apply {
        match guard.try_lock() {
            Ok(()) => (),
            Err(TryLockError::WouldBlock) => {
                return Ok(json!({"busy":true,"removed_bytes":0,"planned_bytes":0}))
            }
            Err(TryLockError::Error(e)) => return Err(e.into()),
        }
    }
    let cache = root.join("cache");
    let mut skipped = 0;
    let mut files = vec![];
    let mut actions = vec![];
    let base = Directory::root(root)?;
    if cache.try_exists()? {
        let cache_dir = base.child(OsStr::new("cache"))?;
        for relative in ROOTS {
            let p = Path::new(relative);
            match descend(&cache_dir, p) {
                Ok(chain) => scan(chain.last().unwrap(), p, &mut files, &mut skipped)?,
                Err(e)
                    if e.downcast_ref::<std::io::Error>()
                        .is_some_and(|e| e.kind() == std::io::ErrorKind::NotFound) => {}
                Err(_) => skipped += 1,
            }
        }
    }
    files.sort_unstable_by_key(|f| f.stamp.modified);
    let total = files.iter().map(|f| f.stamp.bytes).sum::<u64>();
    let mut planned = 0;
    let mut removed = 0;
    let mut count = 0;
    let now = SystemTime::now();
    let policy = Retention {
        min_age_hours: 24.,
        retention_days: 7.,
        max_bytes: 40 << 30,
    };
    for pass in [Pass::Expired, Pass::OverBudget] {
        for f in &files {
            let age = now
                .duration_since(f.stamp.modified)
                .unwrap_or_default()
                .as_secs_f64();
            let Some(reason) = policy.reason(pass, age, total - planned, false) else {
                continue;
            };
            planned += f.stamp.bytes;
            count += 1;
            let mut status = "planned";
            if apply {
                let path = Path::new("cache").join(&f.path);
                let parent = descend(&base, path.parent().unwrap())?;
                let dir = parent.last().unwrap();
                match dir.inspect(path.file_name().unwrap(), Some(&f.stamp)) {
                    Ok(Some(_)) => {
                        removed += f.stamp.bytes;
                        status = "removed";
                    }
                    _ => {
                        skipped += 1;
                        status = "skipped";
                    }
                }
            }
            if !summary {
                actions.push(json!({"path":cache.join(&f.path),"bytes":f.stamp.bytes,"reason":reason,"status":status}));
            }
        }
    }
    let mut data = json!({"cache":cache,"managed":ROOTS,"total_bytes":total,"planned_bytes":planned,"removed_bytes":removed,"planned_files":count,"skipped":skipped,"busy":false});
    if !summary {
        data["actions"] = json!(actions);
    }
    Ok(data)
}
