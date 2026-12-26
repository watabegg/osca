use super::{config, events, queue, resolve, runner, scope};
use crate::app::{
    execution::{parallelism, Execution},
    Run,
};
use anyhow::Result;
use sbc_core::policy;
use std::os::{fd::AsRawFd, unix::process::CommandExt};

pub(super) fn launch(c: config::Config, run: Run) -> Result<i32> {
    let Run { tool, args, force } = run;
    let name = tool.as_str();
    let explicit = force.is_some();
    let Some(Execution {
        depth,
        bypass,
        managed,
    }) = Execution::from_env(&c.build_limits)
    else {
        return Ok(126);
    };
    let family = match c.tools.get(name) {
        Some(f) => f.as_str(),
        None if explicit => "manual",
        None => return Ok(127),
    };
    let mcp = name == "npx"
        && matches!(args.first().and_then(|x| x.to_str()), Some("-y" | "--yes"))
        && args.get(1).and_then(|a| a.to_str()).is_some_and(|a| {
            a == "@modelcontextprotocol/server-postgres"
                || a.starts_with("@modelcontextprotocol/server-postgres@")
        })
        && c.entries.iter().any(|e| e.family == "npx-mcp");
    let family = if mcp { "npx-mcp" } else { family };

    let build = || {
        if family == "manual" {
            let mut x = std::process::Command::new(name);
            x.args(&args);
            Ok(x)
        } else {
            resolve::command(&c, name, &args, depth + 1, bypass)
        }
    };
    let name = if family == "manual" { "manual" } else { name };
    if !explicit
        && args.len() == 1
        && (args[0] == "--version" || name == "go" && args[0] == "version")
    {
        return Err(build()?.exec().into());
    }
    let (op, batch) = policy::classify(name, &args);
    let batch = force.unwrap_or(batch);
    let sig = runner::Signals::new()?;
    let managed = managed && !mcp;
    let start = queue::now();
    let record = |code: i32, wait: Option<u64>, rejected: bool, prediction: serde_json::Value| {
        let _ = events::record(
            &c,
            serde_json::json!({"tool":name,"command":op,"code":code,"wait_ms":wait,"duration_ms":queue::now()-start,"cache_bypass":bypass,"limits_off":!managed,"rejected":rejected,"prediction":prediction}),
        );
    };
    let early = if managed && batch && !bypass && c.build_limits.prediction.is_some() {
        crate::app::telemetry::Forecast::load(&c.state_dir, &tool, &args)
    } else {
        None
    };
    let reservation = if batch {
        c.build_limits.reserve(
            early
                .as_ref()
                .filter(|_| op != "other")
                .map(|f| &f.estimate),
        )
    } else {
        None
    };
    let mut a = if managed {
        match queue::enter(&c, name, op, batch, &sig, reservation)? {
            queue::Decision::Go(a) => *a,
            queue::Decision::Exit(code) => {
                record(code, None, code == 75, serde_json::Value::Null);
                return Ok(code);
            }
        }
    } else {
        queue::Admission {
            inherited: None,
            lease: None,
            preparing: None,
            level: None,
        }
    };
    let mut cmd = build()?;
    if mcp && !bypass {
        let e = c.entries.iter().find(|e| e.family == "npx-mcp").unwrap();
        cmd.env_remove("NPM_CONFIG_CACHE")
            .env("npm_config_cache", c.root.join(&e.relative));
    }
    if managed {
        parallelism(&mut cmd, &c.build_limits, name, family, u32::MAX);
    }
    let locks = c.state_dir.join("locks");
    config::directory(&locks)?;
    let lock = config::file(&locks.join(format!("{family}.lock")))?;
    // A sweep may hold the family lock. Never pin a startup slot behind it.
    if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_SH | libc::LOCK_NB) } != 0 {
        let error = std::io::Error::last_os_error();
        if error.kind() != std::io::ErrorKind::WouldBlock {
            return Err(error.into());
        }
        eprintln!("build-cache: {family} cache busy");
        record(75, None, true, serde_json::Value::Null);
        return Ok(75);
    }
    let mark = || -> Result<()> {
        let dir = c.state_dir.join("last-use");
        config::directory(&dir)?;
        for e in &c.entries {
            if e.family == family && matches!(e.kind.as_str(), "tree" | "uv") {
                config::file(&dir.join(&e.name))?.set_modified(std::time::SystemTime::now())?;
            }
        }
        Ok(())
    };
    if family == "go" && !bypass {
        c.prepare_go_tmp()?;
    }
    mark()?;
    let mut fds = vec![lock.as_raw_fd()];
    if let Some(l) = &a.lease {
        cmd.env(queue::TOKEN, l.key());
        fds.push(l.fd.as_raw_fd());
    }
    if let Some(fd) = &a.inherited {
        fds.push(fd.as_raw_fd());
    }
    let forecast = if batch && !bypass && a.lease.is_some() {
        early.or_else(|| crate::app::telemetry::Forecast::load(&c.state_dir, &tool, &args))
    } else {
        None
    };
    let mut measurement = runner::Measurement::default();
    let res = runner::run(&mut cmd, &sig, &fds, &mut measurement, |pid| {
        if let Some(lease) = a.lease.as_mut() {
            let state = scope::attach(pid, c.build_limits.cpu_percent);
            if state != "ok" {
                eprintln!("build-cache: {state}, CPU quota unverified");
            }
            lease.job.scope = state.into();
            lease.save()?;
        }
        drop(a.preparing.take());
        Ok(forecast
            .as_ref()
            .and_then(|_| super::cgroup::private_scope(pid)))
    });
    if let Err(e) = mark() {
        eprintln!("build-cache: {e}")
    }
    let wait = a
        .lease
        .as_ref()
        .map(|l| l.job.started.unwrap() - l.job.queued);
    let level = a.level;
    drop(a);
    let prediction = forecast
        .filter(|_| matches!(res, Ok(0)))
        .map(|f| {
            f.finish(
                measurement.elapsed_us,
                measurement.usage,
                "wait4-max-rss",
                level,
            )
        })
        .unwrap_or_default();
    record(*res.as_ref().unwrap_or(&1), wait, false, prediction);
    if managed {
        let root = queue::root(&c);
        if let Ok(_g) = queue::lock(&root) {
            let _ = queue::scan(&root);
        }
    }
    res
}
