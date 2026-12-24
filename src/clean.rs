use crate::{
    cache::*,
    config::{self, Config},
    queue,
};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::{
    collections::{BTreeSet, HashMap},
    ffi::CString,
    fs::{self, File},
    io,
    os::{
        fd::AsRawFd,
        unix::{
            ffi::OsStrExt,
            fs::{DirBuilderExt, MetadataExt},
            process::CommandExt,
        },
    },
    path::Path,
    process::Command,
    time::{SystemTime, UNIX_EPOCH},
};

fn exclusive(c: &Config, family: &str) -> Result<Option<File>> {
    let dir = c.state_dir.join("locks");
    config::directory(&dir)?;
    let f = config::file(&dir.join(format!("{family}.lock")))?;
    if unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
        return Ok(Some(f));
    }
    let e = io::Error::last_os_error();
    if e.kind() == io::ErrorKind::WouldBlock {
        Ok(None)
    } else {
        Err(e.into())
    }
}
fn busy(family: &str) -> Result<bool> {
    let names: &[&str] = match family {
        "go" => &["go", "compile", "link"],
        "rust" => &["rustc", "cargo"],
        _ => return Ok(false),
    };
    for e in fs::read_dir("/proc")?.flatten() {
        if e.file_name().to_string_lossy().parse::<u32>().is_err()
            || !e
                .metadata()
                .is_ok_and(|m| m.uid() == unsafe { libc::geteuid() })
        {
            continue;
        }
        if fs::read_to_string(e.path().join("comm")).is_ok_and(|s| names.contains(&s.trim()))
            || fs::read_link(e.path().join("exe")).is_ok_and(|p| {
                p.file_name()
                    .and_then(|s| s.to_str())
                    .is_some_and(|s| names.contains(&s))
            })
        {
            return Ok(true);
        }
    }
    Ok(false)
}
fn rename(a: &Path, b: &Path) -> io::Result<()> {
    let a = CString::new(a.as_os_str().as_bytes())?;
    let b = CString::new(b.as_os_str().as_bytes())?;
    if unsafe {
        libc::renameat2(
            libc::AT_FDCWD,
            a.as_ptr(),
            libc::AT_FDCWD,
            b.as_ptr(),
            libc::RENAME_NOREPLACE,
        )
    } != 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}
fn erase(path: &Path, keep: bool) -> Result<()> {
    ensure!(!ignored(path.file_name().unwrap()), "excluded path");
    let m = path.symlink_metadata()?;
    if m.is_dir() {
        let fd = directory(path)?;
        ensure!(id(&fd.metadata()?) == id(&m), "changed directory");
        for child in fs::read_dir(fdpath(&fd))? {
            erase(&child?.path(), false)?
        }
        if !keep {
            fs::remove_dir(path)?
        }
    } else {
        fs::remove_file(path)?
    }
    Ok(())
}
fn remove(c: &Config, root: &File, u: &Unit, lock: &File) -> Result<bool> {
    let parent = descend(root, u.relative.parent().unwrap())?;
    let src = fdpath(&parent).join(u.relative.file_name().unwrap());
    if snapshot(c, u.entry, &src)? != u.snapshot {
        return Ok(false);
    }
    let name = format!(".build-cache-clean-{}-{}", std::process::id(), queue::now());
    let stage = fdpath(&parent).join(&name);
    fs::DirBuilder::new().mode(0o700).create(&stage)?;
    let d = directory(&stage)?;
    let item = fdpath(&d).join("item");
    rename(&src, &item)?;
    let result = (|| -> Result<bool> {
        if snapshot(c, u.entry, &item)? != u.snapshot {
            return Ok(false);
        }
        let uv = u.entry.kind == "uv";
        if uv || u.entry.stop_sccache {
            let pinned = directory(&item)?;
            let mut cmd = Command::new("/usr/bin/timeout");
            cmd.args(["--kill-after=1", "60"]).envs(&c.environment);
            if uv {
                cmd.arg(&c.real_uv)
                    .args(["cache", "clean", "--cache-dir"])
                    .arg(fdpath(&pinned));
            } else {
                cmd.arg(&c.real_sccache).arg("--stop-server");
            }
            let fds = [pinned.as_raw_fd(), lock.as_raw_fd()];
            unsafe {
                cmd.pre_exec(move || {
                    for fd in fds {
                        if libc::fcntl(fd, libc::F_SETFD, 0) < 0 {
                            return Err(io::Error::last_os_error());
                        }
                    }
                    Ok(())
                });
            }
            let out = cmd.output()?;
            let detail = format!(
                "{} {}",
                String::from_utf8_lossy(&out.stderr),
                String::from_utf8_lossy(&out.stdout)
            )
            .to_lowercase();
            ensure!(
                out.status.success()
                    || (!uv
                        && (detail.contains("not running")
                            || detail.contains("couldn't connect to server")
                                && detail.contains("connection refused"))),
                "native cache cleanup failed"
            );
        }
        if !uv {
            erase(&item, u.entry.kind == "tree")?
        }
        Ok(true)
    })();
    if item.symlink_metadata().is_ok() {
        rename(&item, &src).with_context(|| {
            format!(
                "restore required: {}/item",
                c.root
                    .join(u.relative.parent().unwrap())
                    .join(name)
                    .display()
            )
        })?;
    }
    fs::remove_dir(stage)?;
    result
}
pub fn report(c: &Config, op: &str, apply: bool, summary: bool, wait: u64) -> Result<Value> {
    let mode = if op == "status" {
        "status"
    } else if apply {
        "apply"
    } else {
        "dry-run"
    };
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(wait.min(86400));
    while std::time::Instant::now() < deadline && (exclusive(c, "go")?.is_none() || busy("go")?) {
        std::thread::sleep(
            (deadline.saturating_duration_since(std::time::Instant::now()))
                .min(std::time::Duration::from_secs(2)),
        )
    }
    let root = match root(c) {
        Ok(f) => Some(f),
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        Err(e) => return Err(e.into()),
    };
    let units = if let Some(f) = &root {
        scan(c, f)?
    } else {
        vec![]
    };
    let mut entries = vec![];
    let mut all = HashMap::new();
    let mut owners = HashMap::new();
    for e in &c.entries {
        let mut sizes = HashMap::new();
        for u in units.iter().filter(|u| u.entry.name == e.name) {
            let map = u.snapshot.sizes();
            for id in map.keys() {
                *owners.entry(*id).or_insert(0usize) += 1
            }
            sizes.extend(map)
        }
        entries.push(json!({"name":e.name,"kind":e.kind,"family":e.family,"bytes":sizes.values().sum::<u64>()}));
        all.extend(sizes);
    }
    let total = all.values().sum::<u64>();
    let mut low = false;
    if total > c.max_bytes && c.low_space_threshold_bytes > 0 {
        let mut stat = unsafe { std::mem::zeroed() };
        if let Some(r) = &root {
            ensure!(
                unsafe { libc::fstatvfs(r.as_raw_fd(), &mut stat) } == 0,
                "free space unknown"
            );
            low = stat.f_bavail * stat.f_frsize < c.low_space_threshold_bytes
        }
    }
    let mut skipped = BTreeSet::new();
    let mut actions = vec![];
    let mut planned = 0;
    let mut removed = 0;
    let mut errors = vec![];
    let mut reclaimed = owners.clone();
    if op == "clean" {
        for f in c.entries.iter().map(|e| &e.family).collect::<BTreeSet<_>>() {
            if exclusive(c, f)?.is_none() || busy(f)? {
                skipped.insert(f);
            }
        }
        let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs_f64();
        let min = c.min_age_hours.max(24.) * 3600.;
        let mut selected = vec![];
        for pass in 0..2 {
            for u in &units {
                let e = u.entry;
                let age = now - u.snapshot.last;
                if skipped.contains(&e.family) || u.snapshot.protected {
                    continue;
                }
                let expired = age > min && age > c.retention_days * 86400.;
                let pressure = low
                    && e.family == "go"
                    && e.kind == "go"
                    && c.environment
                        .get("GOCACHE")
                        .is_some_and(|s| Path::new(s) == c.root.join(&e.relative));
                if pass == 0 && !expired
                    || pass == 1
                        && (expired
                            || age <= if pressure { 21600. } else { min }
                            || total - planned <= c.max_bytes)
                {
                    continue;
                }
                let mut bytes = 0;
                for (id, size) in u.snapshot.sizes() {
                    let n = owners.get_mut(&id).unwrap();
                    *n -= 1;
                    if *n == 0 {
                        bytes += size
                    }
                }
                planned += bytes;
                actions.push(json!({"name":e.name,"path":c.root.join(&u.relative),"bytes":bytes,"status":"planned","reason":if expired{"expired"}else if age>min{"cap"}else{"pressure"}}));
                selected.push(u);
            }
        }
        if apply {
            for family in selected
                .iter()
                .map(|u| &u.entry.family)
                .collect::<BTreeSet<_>>()
            {
                let guard = exclusive(c, family)?;
                if guard.is_none() || busy(family)? {
                    skipped.insert(family);
                }
                for (u, a) in selected
                    .iter()
                    .zip(&mut actions)
                    .filter(|(u, _)| &u.entry.family == family)
                {
                    a["bytes"] = json!(0);
                    if skipped.contains(family) {
                        a["status"] = json!("skipped-family");
                        continue;
                    }
                    match remove(c, root.as_ref().unwrap(), u, guard.as_ref().unwrap()) {
                        Ok(true) => {
                            let mut b = 0;
                            for (id, size) in u.snapshot.sizes() {
                                let n = reclaimed.get_mut(&id).unwrap();
                                *n -= 1;
                                if *n == 0 {
                                    b += size
                                }
                            }
                            removed += b;
                            a["status"] = json!("removed");
                            a["bytes"] = json!(b)
                        }
                        Ok(false) => a["status"] = json!("skipped-changed"),
                        Err(err) => {
                            a["status"] = json!("error");
                            errors.push(format!("{}: {err:#}", u.relative.display()))
                        }
                    }
                }
            }
        }
    }
    let mut result = json!({"mode":mode,"entries":entries,"actions":actions,"total_bytes":total,"planned_bytes":planned,"removed_bytes":removed,"remaining_bytes":total-if apply{removed}else{planned},"skipped_families":skipped,"error":errors,"policy":{"min_age_hours":c.min_age_hours,"effective_min_age_hours":c.min_age_hours.max(24.),"retention_days":c.retention_days,"max_bytes":c.max_bytes,"low_space":low,"low_space_threshold_bytes":c.low_space_threshold_bytes,"low_space_go_hours":6}});
    if summary {
        let mut counts = HashMap::new();
        for a in &actions {
            *counts.entry(a["status"].as_str().unwrap()).or_insert(0) += 1
        }
        result.as_object_mut().unwrap().remove("actions");
        result["action_counts"] = json!(counts);
    }
    Ok(result)
}
