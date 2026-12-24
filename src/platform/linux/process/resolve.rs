use crate::platform::linux::config::Config;
use anyhow::{bail, ensure, Result};
use std::{
    env,
    ffi::OsString,
    fs,
    os::unix::{fs::PermissionsExt, process::CommandExt},
    path::{Path, PathBuf},
    process::Command,
};

fn executable(path: &Path) -> bool {
    path.metadata()
        .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}
fn inactive_mise(line: &str, name: &str) -> bool {
    if let Some((_, shim)) = line.rsplit_once("No version is set for shim:") {
        let shim = shim.trim();
        return shim == name || shim == format!("'{name}'") || shim == format!("\"{name}\"");
    }
    let prefix = format!("mise ERROR {name} is a mise bin however it is not currently active.");
    matches!(
        line.strip_prefix(&prefix).map(str::trim),
        Some(
            "" | "Use mise use to activate it in this directory."
                | "Use `mise use` to activate it in this directory."
        )
    )
}
pub fn find(c: &Config, name: &str, depth: u32) -> Result<PathBuf> {
    let me = env::current_exe()?;
    let wrappers = c.bin_dir.canonicalize().unwrap_or(c.bin_dir.clone());
    let raw = env::var_os("PATH").unwrap_or_default();
    let dirs = env::split_paths(&raw).collect::<Vec<_>>();
    for dir in &dirs {
        let path = std::path::absolute(dir.join(name))?;
        if !executable(&path) || dir.canonicalize().is_ok_and(|p| p == wrappers) {
            continue;
        }
        let real = path.canonicalize()?;
        if real == me {
            continue;
        }
        if real.file_name().is_some_and(|n| n == "mise") && name != "mise" {
            let clean = env::join_paths(dirs.iter().filter(|d| {
                d.canonicalize().map_or(true, |p| p != wrappers)
                    && d.join(name).canonicalize().map_or(true, |p| p != me)
            }))?;
            let query = |args: &[&str]| {
                Command::new(crate::platform::linux::host::utility("timeout")?)
                    .args(["-k", "1", "10"])
                    .arg(&real)
                    .args(args)
                    .env("PATH", &clean)
                    .env("BUILD_CACHE_LAUNCH_DEPTH", depth.to_string())
                    .output()
            };
            let out = query(&["which", name])?;
            let msg = String::from_utf8_lossy(&out.stdout);
            if out.status.success() {
                let choice = PathBuf::from(msg.trim());
                ensure!(
                    choice.is_absolute()
                        && !msg.trim().contains(['\n', '\r'])
                        && executable(&choice),
                    "invalid mise selection"
                );
                let resolved = choice.canonicalize()?;
                ensure!(
                    resolved != real && resolved != me && !choice.starts_with(&wrappers),
                    "recursive mise selection"
                );
                return Ok(choice);
            }
            let err = format!("{} {}", msg, String::from_utf8_lossy(&out.stderr));
            ensure!(
                err.lines().any(|line| inactive_mise(line.trim(), name)),
                "mise could not resolve {name}"
            );
            let fallback = match env::var("MISE_NOT_FOUND_SYSTEM_FALLBACK") {
                Ok(v) => v,
                Err(_) => {
                    let o = query(&["settings", "get", "not_found_system_fallback"])?;
                    ensure!(o.status.success(), "mise fallback unknown");
                    String::from_utf8(o.stdout)?
                }
            };
            ensure!(
                matches!(
                    fallback.trim().to_ascii_lowercase().as_str(),
                    "true" | "yes" | "1" | "on"
                ),
                "mise fallback disabled"
            );
            continue;
        }
        return Ok(path);
    }
    bail!("no executable for {name}")
}
pub fn command(
    c: &Config,
    tool: &str,
    args: &[OsString],
    depth: u32,
    bypass: bool,
) -> Result<Command> {
    let mut cmd = Command::new(find(c, tool, depth)?);
    cmd.arg0(tool)
        .args(args)
        .env("BUILD_CACHE_LAUNCH_DEPTH", depth.to_string());
    if !bypass {
        if let Ok(data) = fs::read(c.state_dir.join("managed-environment.json")) {
            let v: serde_json::Value = serde_json::from_slice(&data)?;
            for k in v["managed_keys"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|x| x.as_str())
            {
                if !matches!(
                    k,
                    "HOME" | "CODEX_HOME" | "BASH_ENV" | "BUILD_CACHE_LAUNCH_DEPTH"
                ) {
                    cmd.env_remove(k);
                }
            }
        }
        cmd.envs(&c.environment);
    }
    Ok(cmd)
}
