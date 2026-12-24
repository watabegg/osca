mod cli;
mod control;
mod host;
mod launch;
mod process;
mod setup;
mod storage;
use crate::app::{Action, Invocation};
use anyhow::{ensure, Result};
use control::{cgroup, pressure, queue, scope};
use process::{guardian, resolve, runner};

use setup::{bootstrap, config, install};
use storage::{cache, clean, events};
pub fn run(input: Invocation) -> Result<i32> {
    let path = input.config.unwrap_or_else(config::default_path);
    let run = match input.action {
        Action::Help => {
            println!("{}\nbuild-cache status | clean [--summary] [--apply] [--json]\nbuild-cache install [--apply | --recover]",crate::app::USAGE);
            return Ok(0);
        }
        Action::Install { apply, recover } => {
            ensure!(
                path == config::default_path(),
                "install requires the default config path used by wrappers"
            );
            return install::install(&path, apply || recover, recover);
        }
        Action::Report(args) => {
            if args[0] == "clean" && args.iter().any(|x| x == "--apply") {
                install::check_live()?;
            }
            return cli::report(&config::Config::load(&path)?, &args);
        }
        Action::Run(run) => run,
    };
    launch::launch(config::Config::load(&path)?, run)
}
