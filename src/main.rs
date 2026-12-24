mod bootstrap;
mod cache;
mod clean;
mod cli;
mod config;
mod events;
mod guardian;
mod install;
mod policy;
mod pressure;
mod queue;
mod resolve;
mod runner;
mod scope;
use anyhow::{ensure, Result};
use std::{
    env,
    ffi::OsString,
    os::{fd::AsRawFd, unix::process::CommandExt},
    path::Path,
};
fn main() {
    std::process::exit(match run() {
        Ok(code) => code,
        Err(e) => {
            eprintln!("build-cache: {e:#}");
            1
        }
    })
}
fn run() -> Result<i32> {
    let mut argv = env::args_os();
    let first = argv.next().unwrap();
    let name = Path::new(&first).file_name().unwrap().to_str().unwrap();
    let mut args: Vec<OsString> = argv.collect();
    let mut path = config::default_path();
    if name == "build-cache" && args.len() > 1 && args[0] == "--config" {
        path = args[1].clone().into();
        args.drain(0..2);
    }
    if name == "build-cache" && (args.is_empty() || args[0] == "--help") {
        println!(
            "build-cache [--config PATH] jobs | doctor | stats [--since 24h] [--json]
build-cache run --kind batch|watch -- COMMAND [ARGS...]
build-cache status | clean [--summary] [--apply] [--json]
build-cache install [--apply | --recover]"
        );
        return Ok(0);
    }
    if name == "build-cache"
        && matches!(args[0].to_str(), Some("install" | "clean"))
        && args.iter().any(|x| x == "--apply" || x == "--recover")
    {
        ensure!(
            !config::home()
                .join(".local/share/build-cache/manager.py")
                .try_exists()?,
            "Python installation active, preview cannot apply changes"
        );
    }
    if name == "build-cache" && args[0] == "install" {
        ensure!(
            args.len() == 1
                || (args.len() == 2 && (args[1] == "--apply" || args[1] == "--recover")),
            "install [--apply | --recover]"
        );
        ensure!(
            path == config::default_path(),
            "install requires the default config path used by wrappers"
        );
        return install::install(
            &path,
            args.len() == 2,
            args.get(1).is_some_and(|a| a == "--recover"),
        );
    }
    let c = config::Config::load(&path)?;
    let explicit = name == "build-cache" && args[0] == "run";
    let mut force = None;
    let command;
    let name = if explicit {
        ensure!(
            args.len() >= 5 && args[1] == "--kind" && args[3] == "--",
            "run --kind batch|watch -- command"
        );
        force = Some(match args[2].to_str() {
            Some("batch") => true,
            Some("watch") => false,
            _ => anyhow::bail!("unknown kind"),
        });
        command = args[4].clone();
        args.drain(0..5);
        command
            .to_str()
            .ok_or_else(|| anyhow::anyhow!("invalid command"))?
    } else if name == "build-cache" {
        return cli::report(&c, &args);
    } else {
        name
    };
    let depth = env::var("BUILD_CACHE_LAUNCH_DEPTH")
        .unwrap_or_else(|_| "0".into())
        .parse::<u32>()
        .unwrap_or(16);
    if depth >= 16 {
        return Ok(126);
    }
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
    let bypass = env::var("BUILD_CACHE_BYPASS").as_deref() == Ok("1");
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
    let managed = c.build_limits.mode == "enforce"
        && !mcp
        && env::var("BUILD_CACHE_LIMITS").as_deref() != Ok("off");
    let start = queue::now();
    let record = |code: i32, wait: Option<u64>, rejected: bool| {
        let _ = events::record(
            &c,
            serde_json::json!({"tool":name,"command":op,"code":code,"wait_ms":wait,"duration_ms":queue::now()-start,"cache_bypass":bypass,"limits_off":!managed,"rejected":rejected}),
        );
    };
    let mut a = if managed {
        match queue::enter(&c, name, op, batch, &sig)? {
            queue::Decision::Go(a) => *a,
            queue::Decision::Exit(code) => {
                record(code, None, code == 75);
                return Ok(code);
            }
        }
    } else {
        queue::Admission {
            inherited: None,
            lease: None,
            preparing: None,
        }
    };
    let mut cmd = build()?;
    if mcp && !bypass {
        let e = c.entries.iter().find(|e| e.family == "npx-mcp").unwrap();
        cmd.env_remove("NPM_CONFIG_CACHE")
            .env("npm_config_cache", c.root.join(&e.relative));
    }
    if managed {
        let l = &c.build_limits;
        for (key, value) in [
            ("CARGO_BUILD_JOBS", l.cargo_jobs),
            ("RUST_TEST_THREADS", l.test_threads),
            ("GOMAXPROCS", l.go_procs),
        ] {
            if (name == "cargo" && key != "GOMAXPROCS" || family == "go" && key == "GOMAXPROCS")
                && env::var_os(key).is_none()
            {
                cmd.env(key, value.to_string());
            }
        }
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
        record(75, None, true);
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
    let res = runner::run(&mut cmd, &sig, &fds, |pid| {
        if let Some(lease) = a.lease.as_mut() {
            let state = scope::attach(pid, c.build_limits.cpu_percent);
            if state != "ok" {
                eprintln!("build-cache: {state}, CPU quota unverified");
            }
            lease.job.scope = state.into();
            lease.save()?;
        }
        drop(a.preparing.take());
        Ok(())
    });
    if let Err(e) = mark() {
        eprintln!("build-cache: {e}")
    }
    let wait = a
        .lease
        .as_ref()
        .map(|l| l.job.started.unwrap() - l.job.queued);
    drop(a);
    record(*res.as_ref().unwrap_or(&1), wait, false);
    if managed {
        let root = queue::root(&c);
        if let Ok(_g) = queue::lock(&root) {
            let _ = queue::scan(&root);
        }
    }
    res
}
