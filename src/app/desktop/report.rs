use super::{file, queue, Settings};
use crate::platform::contracts::Periodic;
use crate::platform::contracts::ResourceController;
use crate::{app::events, platform::native};
use anyhow::{bail, ensure, Context, Result};
use serde_json::json;
use std::{env, ffi::OsString, path::Path};
pub(super) fn report(root: &Path, cfg: &Settings, args: Vec<OsString>) -> Result<i32> {
    if args[0] == "simulate" {
        return crate::app::events::simulate(root, &cfg.build_limits, &args);
    }
    if args[0] == "explain" {
        return crate::app::telemetry::explain(root, &args, &cfg.build_limits);
    }
    let mut it = args[1..].iter();
    let mut hours = 24;
    let mut compact = false;
    let mut summary = false;
    let mut apply = false;
    while let Some(arg) = it.next() {
        if arg == "--json" {
            compact = true;
        } else if args[0] == "clean" && arg == "--apply" {
            apply = true;
        } else if args[0] == "clean" && arg == "--summary" {
            summary = true;
        } else if args[0] == "stats" && arg == "--prediction" {
            continue;
        } else if args[0] == "stats" && arg == "--since" {
            hours = it
                .next()
                .and_then(|v| v.to_str()?.strip_suffix('h'))
                .context("expected hours")?
                .parse()?;
            ensure!((1..=168).contains(&hours), "expected 1h..168h");
        } else {
            bail!("invalid option: {}", arg.to_string_lossy());
        }
    }
    let mut data = match args[0].to_str() {
        Some("stats") => events::stats(root, file, hours)?,
        Some("status") => json!({"cache":root.join("cache"),"config":root,"cleanup":true}),
        Some("doctor" | "jobs") => {
            let mut snapshot = queue::snapshot(root)?;
            let jobs = snapshot.jobs;
            let mut j = json!({
                "prediction_budget":cfg.build_limits.prediction,"slots": cfg.build_limits.slots,
                "mode": cfg.build_limits.mode,
                "running": jobs.iter().filter(|j|j.running).collect::<Vec<_>>(),
                "waiting": jobs.iter().filter(|j|!j.running).collect::<Vec<_>>()
            });
            if args[0] == "doctor" {
                let pressure = native::Resources::pressure(&mut snapshot.cpu);
                let mut degraded = Vec::new();
                if cfg.adaptive && pressure.is_err() {
                    degraded.push("pressure-unavailable");
                }
                if jobs
                    .iter()
                    .any(|j| j.cpu_control.as_deref() == Some("unavailable"))
                {
                    degraded.push("cpu-control-unavailable");
                }
                j["degraded"] = json!(degraded);
                j["capabilities"] = json!({
                    "platform":env::consts::OS,
                    "queue":true,
                    "pressure":pressure.is_ok(),
                    "cpu_backend":native::Resources::CPU,
                    "hard_cap_supported":native::Resources::hard_cap_supported(cfg.build_limits.cpu_percent),
                    "cleanup":true,
                    "automatic_cleanup":true,
                    "scheduler":native::Scheduler::BACKEND,
                    "schedule_recorded":root.join("schedule.id").is_file()
                });
                j["pressure"] = json!(pressure.ok());
                j["adaptive"] = json!(cfg.adaptive);
                j["cpu_percent"] = json!(cfg.build_limits.cpu_percent);
                j["wrappers"] = json!(root.join("bin"));
            }
            j
        }
        Some("clean") => super::cleanup::report(root, apply, summary)?,
        _ => bail!("unknown command"),
    };
    if args[0] == "stats"
        && cfg.build_limits.prediction.is_some()
        && cfg.build_limits.mode == "enforce"
    {
        data["prediction"]["mode"] = json!("predictive");
    }
    if args[0] == "stats" && args.iter().any(|s| s == "--prediction") {
        data = json!({"hours":data["hours"],"prediction":data["prediction"]});
    }
    println!(
        "{}",
        if compact {
            data.to_string()
        } else {
            serde_json::to_string_pretty(&data)?
        }
    );
    Ok(0)
}
