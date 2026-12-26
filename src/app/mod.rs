//! Parse argv once for both CLI commands and installed tool aliases.
use anyhow::{bail, ensure, Context, Result};
use std::{
    env,
    ffi::OsString,
    path::{Path, PathBuf},
};

pub const USAGE: &str =
    "build-cache [--config PATH] jobs | doctor | stats [--prediction] [--since 24h] [--json]
build-cache simulate [--since 24h] [--json]
build-cache explain [--json] -- COMMAND [ARGS...]
build-cache run --kind batch|watch -- COMMAND [ARGS...]";
pub struct Invocation {
    pub config: Option<PathBuf>,
    pub action: Action,
}
pub enum Action {
    Help,
    Install { apply: bool, recover: bool },
    Report(Vec<OsString>),
    Run(Run),
}
pub struct Run {
    pub tool: String,
    pub args: Vec<OsString>,
    pub force: Option<bool>,
}

pub fn parse() -> Result<Invocation> {
    let mut argv = env::args_os();
    let first = argv.next().context("missing executable name")?;
    let file = Path::new(&first)
        .file_name()
        .and_then(|s| s.to_str())
        .context("invalid executable name")?;
    #[cfg(windows)]
    let file = file.to_ascii_lowercase();
    #[cfg(windows)]
    let file = file.strip_suffix(".exe").unwrap_or(&file);
    let mut args: Vec<_> = argv.collect();
    let mut config = None;
    let action = if file != "build-cache" {
        Action::Run(Run {
            tool: file.into(),
            args,
            force: None,
        })
    } else {
        if args.first().is_some_and(|a| a == "--config") {
            ensure!(args.len() >= 2, "--config requires PATH");
            config = Some(PathBuf::from(&args[1]));
            args.drain(..2);
        }
        match args.first().and_then(|a| a.to_str()) {
            None | Some("--help") => Action::Help,
            Some("install") => {
                ensure!(
                    args.len() == 1
                        || args.len() == 2 && (args[1] == "--apply" || args[1] == "--recover"),
                    "install [--apply | --recover]"
                );
                Action::Install {
                    apply: args.get(1).is_some_and(|x| x == "--apply"),
                    recover: args.get(1).is_some_and(|x| x == "--recover"),
                }
            }
            Some("run") => {
                ensure!(
                    args.len() >= 5 && args[1] == "--kind" && args[3] == "--",
                    "run --kind batch|watch -- command"
                );
                let force = match args[2].to_str() {
                    Some("batch") => true,
                    Some("watch") => false,
                    _ => bail!("unknown kind"),
                };
                let tool = args[4].to_str().context("invalid command")?.to_owned();
                args.drain(..5);
                Action::Run(Run {
                    tool,
                    args,
                    force: Some(force),
                })
            }
            _ => Action::Report(args),
        }
    };
    Ok(Invocation { config, action })
}

#[cfg(any(windows, target_os = "macos"))]
pub mod desktop;
pub mod events;
pub mod execution;
pub mod telemetry;
