//! Explicit opt-in only. A random per-installation label ties a scheduled
//! invocation to the executable's own data directory, even under a task runner.
use super::{cleanup, file, tools};
use crate::platform::native::Scheduler;
use anyhow::{ensure, Context, Result};
use std::{env, ffi::OsString, fs, path::Path};

use crate::platform::contracts::Periodic;
fn validate(label: &str) -> Result<()> {
    ensure!(
        label.len() == 34
            && label.starts_with("sbc-clean-")
            && label
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-'),
        "invalid task label"
    );
    Ok(())
}
pub fn manage(root: &Path, args: &[OsString]) -> Result<i32> {
    let exe = root.join("bin").join(tools::binary("build-cache"));
    if args.len() == 1 {
        println!(
            "{}: every 3 hours, {} scheduled-clean (use --apply or --remove)",
            Scheduler::BACKEND,
            exe.display()
        );
        return Ok(0);
    }
    ensure!(
        args.len() == 2 && (args[1] == "--apply" || args[1] == "--remove"),
        "schedule [--apply | --remove]"
    );
    ensure!(root.is_dir(), "install first");
    let guard = file(&root.join("install.lock"))?;
    guard.try_lock().context("installation busy")?;
    let state = root.join("schedule.id");
    ensure!(!state.is_symlink(), "unexpected schedule link");
    if args[1] == "--remove" {
        if !state.try_exists()? {
            return Ok(0);
        }
        let id = fs::read_to_string(&state)?;
        validate(&id)?;
        Scheduler::remove(&id, &exe)?;
        fs::remove_file(state)?;
        return Ok(0);
    }
    ensure!(
        exe.is_file() && root.join("bin/.sbc-wrappers").is_file(),
        "install first"
    );
    ensure!(!state.try_exists()?, "schedule already recorded");
    let tmp = tempfile::Builder::new()
        .prefix("sbc-clean-")
        .rand_bytes(24)
        .tempfile_in(root)?;
    let id = tmp
        .path()
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    validate(&id)?;
    fs::write(tmp.path(), &id)?;
    tmp.persist_noclobber(&state)?;
    if let Err(e) = Scheduler::register(&id, &exe) {
        fs::remove_file(state)?;
        return Err(e);
    }
    println!("Registered {id}");
    Ok(0)
}
pub fn execute(args: &[OsString]) -> Result<i32> {
    ensure!(args.len() == 2, "missing scheduled task id");
    let exe = env::current_exe()?;
    let bin = exe.parent().context("missing bin directory")?;
    let root = bin.parent().context("missing install directory")?;
    ensure!(
        bin.ends_with("bin") && bin.join(".sbc-wrappers").is_file(),
        "not installed"
    );
    let id = fs::read_to_string(root.join("schedule.id"))?;
    validate(&id)?;
    ensure!(args[1] == id.as_str(), "schedule id changed");
    let data = cleanup::report(root, true, true)?;
    println!("{data}");
    Ok(0)
}
