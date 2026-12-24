use crate::{config::Config, events, queue, scope};
use anyhow::{ensure, Result};
use serde_json::{json, Value};
use std::ffi::OsString;
pub fn jobs(c: &Config) -> Result<Value> {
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
        let mut item = json!({"pid":j.pid,"tool":j.tool,"command":j.command,"wait_seconds":j.started.unwrap_or(now).saturating_sub(j.queued) as f64/1000.});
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
    if c.build_limits.mode == "enforce" {
        if matches!(server, "outside" | "unknown") {
            degraded.push(format!("sccache-{server}"))
        }
        if scope::quota().is_some() && !scope::matches(c.build_limits.cpu_percent) {
            degraded.push("quota-mismatch".into())
        }
    }
    let pressure = std::fs::read(root.join("pressure.json"))
        .ok()
        .and_then(|s| serde_json::from_slice::<Value>(&s).ok());
    Ok(
        json!({"pressure_mode":crate::pressure::mode(c).unwrap_or_else(|_|"invalid".into()),"last_pressure":pressure,"mode":c.build_limits.mode,"slots":c.build_limits.slots,"running":running,"waiting":waiting,"other":other,"cpu_max":scope::quota(),"cpu_percent":c.build_limits.cpu_percent,"sccache":server,"degraded":degraded}),
    )
}
pub fn report(c: &Config, args: &[OsString]) -> Result<i32> {
    let op = args[0].to_str().unwrap_or("");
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
        let data = crate::clean::report(c, op, apply, summary, wait)?;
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
    let data = match op {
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
            let mut j = jobs(c)?;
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
