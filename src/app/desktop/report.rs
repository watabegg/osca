use super::{file, queue, Settings};
use crate::{app::events, platform::native};
use anyhow::{bail, ensure, Context, Result};
use serde_json::json;
use std::{env, ffi::OsString, path::Path};
pub(super) fn report(root: &Path, cfg: &Settings, args: Vec<OsString>) -> Result<i32> {
    let mut it = args[1..].iter();
    let mut hours = 24;
    let mut compact = false;
    while let Some(arg) = it.next() {
        if arg == "--json" {
            compact = true;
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
    let data = match args[0].to_str() {
        Some("stats") => events::stats(root, file, hours)?,
        Some("status") => json!({"cache":root.join("cache"),"config":root,"cleanup":false}),
        Some("doctor" | "jobs") => {
            let mut snapshot = queue::snapshot(root)?;
            let jobs = snapshot.jobs;
            let mut j = json!({
                "slots": cfg.build_limits.slots,
                "mode": cfg.build_limits.mode,
                "running": jobs.iter().filter(|j|j.running).collect::<Vec<_>>(),
                "waiting": jobs.iter().filter(|j|!j.running).collect::<Vec<_>>()
            });
            if args[0] == "doctor" {
                let pressure = native::pressure(&mut snapshot.cpu);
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
                    "cpu_backend":native::CPU,
                    "hard_cap_supported":native::hard_cap_supported(cfg.build_limits.cpu_percent),
                    "cleanup":false,
                    "automatic_cleanup":false
                });
                j["pressure"] = json!(pressure.ok());
                j["adaptive"] = json!(cfg.adaptive);
                j["cpu_percent"] = json!(cfg.build_limits.cpu_percent);
                j["wrappers"] = json!(root.join("bin"));
            }
            j
        }
        Some("clean") => bail!("automatic cache deletion is unavailable on this platform"),
        _ => bail!("unknown command"),
    };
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
