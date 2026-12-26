use super::{
    file,
    tools::{binary, resolve, TOOLS},
    Settings,
};
use crate::platform::native;
use anyhow::{Context, Result};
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
    let initial = if !config.try_exists()? {
        Some(serde_json::to_string_pretty(cfg)?)
    } else {
        None
    };
    let stage = tempfile::Builder::new()
        .prefix("install-")
        .tempdir_in(root)?;
    let cli = stage.path().join(binary("osca"));
    fs::copy(env::current_exe()?, &cli)?;

    // Preserve the path used by previously registered cleanup tasks.
    native::alias(&cli, &stage.path().join(binary("build-cache")))?;
    for name in available {
        let dest = stage.path().join(binary(name));
        native::alias(&cli, &dest)?;
    }
    super::transaction::publish(root, stage, initial)?;
    Ok(0)
}
