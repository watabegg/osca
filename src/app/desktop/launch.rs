use super::supervision;
use super::{file, queue, tools, Settings};
use crate::platform::contracts::ProcessTree;
use crate::platform::contracts::ResourceController;
use crate::{
    app::{
        events,
        execution::{parallelism, Execution},
        Run,
    },
    platform::native,
};
use anyhow::{ensure, Context, Result};
use sbc_core::policy;
use serde_json::{json, Value};
use std::env;
use std::{fs, path::Path, process::Command, time::Instant};
fn record(root: &Path, event: Value) -> Result<()> {
    let dir = root.join("events");
    fs::create_dir_all(&dir)?;
    let f = file(&dir.join("lock"))?;
    if f.try_lock().is_ok() {
        events::append(&dir, file, event)?;
    }
    Ok(())
}
pub(super) fn launch(root: &Path, cfg: &Settings, run: Run) -> Result<i32> {
    let limits = &cfg.build_limits;
    let Some(Execution {
        depth,
        bypass,
        managed,
    }) = Execution::from_env(limits)
    else {
        return Ok(126);
    };
    let family = tools::family(&run.tool);
    let tool = if family == "manual" {
        "manual"
    } else {
        &run.tool
    };
    let mut cmd = if family == "manual" {
        ensure!(run.force.is_some(), "unknown wrapper");
        Command::new(&run.tool)
    } else {
        Command::new(tools::resolve(tool).with_context(|| format!("missing tool: {tool}"))?)
    };
    cmd.args(&run.args)
        .env("BUILD_CACHE_LAUNCH_DEPTH", (depth + 1).to_string());

    if !bypass {
        tools::cache(&mut cmd, root)?;
    }
    let (op, batch) = policy::classify(tool, &run.args);
    let batch = run.force.unwrap_or(batch);
    let start = Instant::now();
    let log = |code: i32, wait: u128, rejected: bool, prediction: Value| {
        let _ = record(
            root,
            json!({"tool":tool,"command":op,"code":code,"wait_ms":wait,"duration_ms":start.elapsed().as_millis(),"cache_bypass":bypass,"limits_off":!managed,"rejected":rejected,"prediction":prediction}),
        );
    };
    cmd.env_remove(supervision::HANDOFF);
    let (lease, outer, wait) = if let Ok(handoff) = env::var(supervision::HANDOFF) {
        let (owner, outer, wait) = supervision::accept(root, &handoff)?;
        (queue::Admission::Start(owner), Some(outer), wait)
    } else {
        let lease = if managed {
            let early = if batch && op != "other" && !bypass && limits.prediction.is_some() {
                crate::app::telemetry::Forecast::load(root, &run.tool, &run.args)
            } else {
                None
            };
            let reservation = if batch {
                limits.reserve(early.as_ref().map(|f| &f.estimate))
            } else {
                None
            };
            queue::enter(root, cfg, tool, op, batch, reservation)?
        } else {
            queue::Admission::Inherited
        };
        let wait = start.elapsed().as_millis();
        if let queue::Admission::Start(owner) = &lease {
            return supervision::delegate(owner, wait);
        }
        (lease, None, wait)
    };
    let mut level = None;
    let mut tree = None;
    let mut quota = None;
    match &lease {
        queue::Admission::Busy => {
            log(75, wait, true, Value::Null);
            eprintln!("build-cache: admission limit or timeout");
            return Ok(75);
        }
        queue::Admission::Start(f) => {
            cmd.env(queue::TOKEN, f.path().file_name().unwrap());
            match native::Resources::limit(root, limits.cpu_percent) {
                Ok(handle) => quota = Some(handle),
                Err(e) => eprintln!("build-cache: {} unavailable: {e}", native::Resources::CPU),
            }
            let backend = if quota.is_some() {
                native::Resources::CPU
            } else {
                "unavailable"
            };
            tree = native::Tree::attach().ok();
            let tracking = if tree.is_some() {
                native::Tree::BACKEND
            } else {
                "direct-child"
            };
            level = queue::mark_control(root, f, backend, tracking)?;
        }
        queue::Admission::Inherited => (),
    }
    if managed {
        parallelism(
            &mut cmd,
            limits,
            tool,
            family,
            (limits.cpu_percent / 100).max(1),
        );
    }
    let Some(_cache_lock) = super::cleanup::guard(root)? else {
        log(75, wait, true, Value::Null);
        return Ok(75);
    };
    let forecast = if batch && !bypass && outer.is_some() {
        crate::app::telemetry::Forecast::load(root, &run.tool, &run.args)
    } else {
        None
    };
    let meter = forecast.map(|f| (f, native::Meter::start(tree.as_ref())));
    let launched = Instant::now();
    let status = cmd
        .status()
        .with_context(|| format!("launch {}", run.tool))?;
    let elapsed = launched.elapsed().as_micros() as u64;
    let prediction = meter
        .filter(|_| status.success())
        .map(|(f, m)| {
            let (usage, source) = m.finish(tree.as_ref());
            f.finish(elapsed, usage, source, level)
        })
        .unwrap_or_default();
    if let (Some(outer), Some(tree)) = (outer, tree) {
        if let Err(e) = supervision::drain(root, &outer, &tree) {
            eprintln!("build-cache: descendant tracking unavailable: {e}");
        }
    }
    drop(lease);
    let code = supervision::exit_code(status);
    log(code, wait, false, prediction);
    Ok(code)
}
