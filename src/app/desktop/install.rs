use super::{
    file,
    tools::{binary, resolve, TOOLS},
    Settings,
};
use crate::platform::native;
use anyhow::{ensure, Context, Result};
use std::{env, fs, path::Path};
pub(super) fn install(root: &Path, cfg: &Settings, apply: bool) -> Result<i32> {
    let available = TOOLS
        .iter()
        .map(|(name, _)| *name)
        .filter(|t| resolve(t).is_some())
        .collect::<Vec<_>>();
    println!("tools: {}", available.join(", "));
    if !apply {
        return Ok(0);
    }
    fs::create_dir_all(root)?;
    let guard = file(&root.join("install.lock"))?;
    guard.try_lock().context("installation busy")?;
    let config = root.join("config.json");
    if !config.try_exists()? {
        let mut tmp = tempfile::NamedTempFile::new_in(root)?;
        serde_json::to_writer_pretty(&mut tmp, cfg)?;
        tmp.persist_noclobber(config)?;
    }
    let bin = root.join("bin");
    if bin.try_exists()? {
        ensure!(
            bin.join(".sbc-wrappers").is_file() && !bin.is_symlink(),
            "unmanaged bin directory"
        );
    }
    let stage = tempfile::Builder::new()
        .prefix("install-")
        .tempdir_in(root)?;
    let cli = stage.path().join(binary("build-cache"));
    fs::copy(env::current_exe()?, &cli)?;
    fs::write(stage.path().join(".sbc-wrappers"), "shared-build-cache\n")?;
    for name in available {
        let dest = stage.path().join(binary(name));
        native::alias(&cli, &dest)?;
    }
    let old = root.join("bin.previous");
    ensure!(
        !old.try_exists()?,
        "move {} aside before updating",
        old.display()
    );
    let update = bin.try_exists()?;
    if update {
        fs::rename(&bin, &old)?;
    }
    if let Err(e) = fs::rename(stage.path(), &bin) {
        if update {
            fs::rename(&old, &bin)?;
        }
        return Err(e.into());
    }
    println!("Prepend to PATH: {}", bin.display());
    if update {
        println!("Previous installation: {}", old.display());
    }
    Ok(0)
}
