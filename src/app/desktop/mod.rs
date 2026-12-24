//! Shared CLI for hosts using process-exit notifications and file leases.
mod cleanup;
mod install;
mod launch;
mod queue;
mod report;
mod schedule;
mod supervision;
mod tools;
mod transaction;
use super::{Action, Invocation};
use crate::platform::native;
use anyhow::{ensure, Context, Result};
use sbc_core::scheduler::limits::Limits;
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File},
    path::Path,
};

#[derive(Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Settings {
    build_limits: Limits,
    adaptive: bool,
}
impl Default for Settings {
    fn default() -> Self {
        Self {
            build_limits: Limits {
                mode: "enforce".into(),
                ..Default::default()
            },
            adaptive: true,
        }
    }
}
fn file(p: &Path) -> Result<File> {
    ensure!(!p.is_symlink(), "unexpected link: {}", p.display());
    Ok(File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(p)?)
}
pub fn run(input: Invocation) -> Result<i32> {
    if matches!(input.action, Action::Help) {
        println!("{}\nbuild-cache status | clean [--summary] [--apply] [--json]\nbuild-cache install [--apply | --recover] | schedule [--apply | --remove]", super::USAGE);
        return Ok(0);
    }
    let default = native::home()
        .context("missing local data directory")?
        .join("config.json");
    let path = input.config.unwrap_or_else(|| default.clone());
    let path = std::path::absolute(path)?;
    let root = default.parent().context("invalid data directory")?;
    if matches!(input.action, Action::Install { recover: true, .. }) {
        ensure!(path == default, "recovery requires default config");
        return transaction::recover(root);
    }
    if let Action::Report(args) = &input.action {
        if args[0] == "scheduled-clean" {
            return schedule::execute(args);
        }
        if args[0] == "schedule" {
            ensure!(path == default, "schedule requires default config");
            return schedule::manage(root, args);
        }
    }
    let cfg = if path.try_exists()? {
        serde_json::from_slice::<Settings>(&fs::read(&path)?)?
    } else {
        ensure!(path == default, "config not found: {}", path.display());
        Settings::default()
    };
    cfg.build_limits.validate()?;
    if let Action::Install { apply, .. } = input.action {
        ensure!(path == default, "install requires default config");
        return install::install(root, &cfg, apply);
    }
    fs::create_dir_all(root)?;
    match input.action {
        Action::Run(run) => launch::launch(root, &cfg, run),
        Action::Report(args) => report::report(root, &cfg, args),
        _ => unreachable!(),
    }
}
