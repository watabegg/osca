use crate::platform::linux::{config::Config, events, queue, scope};
use anyhow::{ensure, Result};
use serde_json::{json, Value};
use std::ffi::OsString;
fn jobs(c: &Config, doctor: bool) -> Result<Value> {
    let root = queue::root(c);
    let active = {
        let _l = queue::lock(&root)?;
        queue::scan(&root)?
    };
    let mut running = vec![];
    let mut waiting = vec![];
    let mut other = vec![];
    let mut degraded = vec![];
    let now = queue::now();
    for a in active {
        if a.key.starts_with("p-") {
            continue;
        }
        let j = a.job;
        let mut item = json!({"reservation":j.reservation,"passed":j.passed,"pid":j.pid,"tool":j.tool,"command":j.command,"wait_seconds":j.started.unwrap_or(now).saturating_sub(j.queued) as f64/1000.});
        if let Some(start) = j.started {
            item["elapsed_seconds"] = json!(now.saturating_sub(start) as f64 / 1000.);
            item["scope"] = json!(j.scope);
            if !matches!(j.scope.as_str(), "ok" | "pending") {
                degraded.push(j.scope);
            }
            if a.key.starts_with("b-") {
                running.push(item)
            } else {
                other.push(item)
            }
        } else {
            waiting.push(item)
        }
    }
    let server = scope::server();
    let local = super::cgroup::quota_for(std::process::id());
    let manager = if doctor || local.is_none() {
        scope::manager()
    } else {
        None
    };
    let quota = local.or_else(|| manager.as_deref().and_then(super::cgroup::manager_quota));
    let mode = super::pressure::mode(c).unwrap_or_else(|_| "invalid".into());
    let psi = super::pressure::read().is_some();
    if c.build_limits.mode == "enforce" {
        if matches!(server, "outside" | "unknown") {
            degraded.push(format!("sccache-{server}"))
        }
        if mode == "admission" && !psi {
            degraded.push("pressure-unavailable".into());
        }
        match quota.as_deref() {
            None => degraded.push("quota-unverified".into()),
            Some(v) if !scope::matches(v, c.build_limits.cpu_percent) => {
                degraded.push("quota-mismatch".into())
            }
            _ => {}
        }
    }
    let pressure = std::fs::read(root.join("pressure.json"))
        .ok()
        .and_then(|s| serde_json::from_slice::<Value>(&s).ok());
    let inside = doctor && scope::inside(std::process::id());
    if doctor
        && c.build_limits.mode == "enforce"
        && !inside
        && manager.is_none()
        && !degraded.iter().any(|reason| reason == "scope-unavailable")
    {
        degraded.push("scope-unavailable".into());
    }
    let mut j = json!({
        "pressure_mode":mode,"last_pressure":pressure,"mode":c.build_limits.mode,
        "prediction_budget":c.build_limits.prediction,"slots":c.build_limits.slots,"running":running,"waiting":waiting,
        "other":other,"cpu_max":quota,"cpu_percent":c.build_limits.cpu_percent,
        "sccache":server,"degraded":degraded,
    });
    if doctor {
        let fifo = queue::probe(&root);
        if !fifo {
            j["degraded"]
                .as_array_mut()
                .unwrap()
                .push(json!("queue-unavailable"));
        }
        j["capabilities"] = json!({
            "platform":"linux",
            "queue":fifo,
            "pressure":psi,
            "cgroup_v2":super::cgroup::available(),
            "systemd_user":manager.is_some(),
            "busctl":crate::platform::linux::host::utility("busctl").ok(),
            "timeout":crate::platform::linux::host::utility("timeout").ok(),
            "inside_build_slice":inside,
            "slice_quota_matches":j["cpu_max"].as_str().is_some_and(|s|scope::matches(s,c.build_limits.cpu_percent)),
        });
    }
    Ok(j)
}
pub fn report(c: &Config, args: &[OsString]) -> Result<i32> {
    let op = args[0].to_str().unwrap_or("");
    if args[0] == "simulate" {
        return crate::app::events::simulate(&c.state_dir, &c.build_limits, args);
    }
    if op == "explain" {
        return crate::app::telemetry::explain(&c.state_dir, args, &c.build_limits);
    }
    if matches!(op, "clean" | "status") {
        let mut apply = false;
        let mut summary = false;
        let mut wait = 0;
        let mut it = args[1..].iter();
        while let Some(a) = it.next() {
            match a.to_str() {
                Some("--apply") if op == "clean" => apply = true,
                Some("--summary") if op == "clean" => summary = true,
                Some("--wait-for-go") if op == "clean" => {
                    wait = it.next().and_then(|s| s.to_str()).unwrap_or("").parse()?
                }
                Some("--json") => (),
                _ => anyhow::bail!("invalid {op} argument"),
            }
        }
        let data = crate::platform::linux::clean::report(c, op, apply, summary, wait)?;
        if args.iter().any(|a| a == "--json") {
            println!("{data}")
        } else {
            println!("{}", serde_json::to_string_pretty(&data)?)
        }
        return Ok(if data["error"].as_array().is_none_or(|a| a.is_empty()) {
            0
        } else {
            1
        });
    }
    let mut data = match op {
        "stats" => {
            let hrs = match args.iter().position(|a| a == "--since") {
                Some(i) => args
                    .get(i + 1)
                    .and_then(|s| s.to_str())
                    .and_then(|s| s.strip_suffix('h'))
                    .unwrap_or("")
                    .parse::<u64>()?,
                None => 24,
            };
            ensure!((1..=168).contains(&hrs), "--since 1h..168h");
            events::stats(c, hrs)?
        }
        "jobs" | "doctor" => {
            let mut j = jobs(c, op == "doctor")?;
            if op == "doctor" {
                j["executable"] = json!(std::env::current_exe()?);
                j["wrappers"] = json!(c.bin_dir);
                j["first_wrapper_on_path"] = json!(std::env::split_paths(
                    &std::env::var_os("PATH").unwrap_or_default()
                )
                .find(|d| d.join("cargo").is_file()));
                j["user_bus"] = json!(std::env::var_os("DBUS_SESSION_BUS_ADDRESS").is_some());
                j["version"] = json!(env!("CARGO_PKG_VERSION"));
            }
            j
        }
        _ => anyhow::bail!("unknown operation"),
    };
    if args[0] == "stats" && c.build_limits.prediction.is_some() && c.build_limits.mode == "enforce"
    {
        data["prediction"]["mode"] = json!("predictive");
    }
    if args[0] == "stats" && args.iter().any(|s| s == "--prediction") {
        data = json!({"hours":data["hours"],"prediction":data["prediction"]});
    }
    if args.iter().any(|a| a == "--json") {
        println!("{data}")
    } else if op == "jobs" {
        println!(
            "{}  slots {}/{}  waiting {}  other {}  CPU {}%  sccache {}",
            c.build_limits.mode,
            data["running"].as_array().unwrap().len(),
            c.build_limits.slots,
            data["waiting"].as_array().unwrap().len(),
            data["other"].as_array().unwrap().len(),
            c.build_limits.cpu_percent,
            data["sccache"].as_str().unwrap()
        );
        for key in ["running", "waiting", "other"] {
            for j in data[key].as_array().unwrap() {
                println!(
                    "{key:8} {}  {} {}  wait {}s  {}",
                    j["pid"],
                    j["tool"].as_str().unwrap(),
                    j["command"].as_str().unwrap(),
                    j["wait_seconds"],
                    j["scope"].as_str().unwrap_or("")
                )
            }
        }
        for e in data["degraded"].as_array().unwrap() {
            println!("warning: {}", e.as_str().unwrap_or(""))
        }
    } else {
        println!("{}", serde_json::to_string_pretty(&data)?)
    }
    Ok(0)
}
