use crate::platform::linux::{
    config::{self, Config},
    resolve,
};
use anyhow::{ensure, Result};
use std::{fs, path::Path};

pub fn candidate(path: &Path) -> Result<Config> {
    if path.try_exists()? {
        return Config::load(path);
    }
    let home = config::home();
    ensure!(
        path == config::default_path(),
        "bootstrap requires default path"
    );
    let source = include_str!("../../../../config.example.json")
        .replace("/home/example/", &format!("{}/", home.display()));
    let mut c: Config = serde_json::from_str(&source)?;
    c.real_uv = resolve::find(&c, "uv", 1)?;
    c.validate(path)?;
    Ok(c)
}
pub fn stage_tools(c: &Config, stage: &Path) -> Result<()> {
    let exe = std::env::current_exe()?;
    fs::copy(&exe, stage.join("osca"))?;
    std::os::unix::fs::symlink("osca", stage.join("build-cache"))?;
    fs::create_dir(stage.join("bin"))?;
    if c.real_sccache.is_file() {
        fs::copy(&c.real_sccache, stage.join("bin/sccache"))?;
    } else if c.environment.contains_key("RUSTC_WRAPPER") {
        let native = resolve::find(c, "sccache", 1)?;
        fs::copy(native, stage.join("bin/sccache"))?;
    }
    let wrappers = stage.join("wrappers");
    fs::create_dir(&wrappers)?;
    for name in c.tools.keys() {
        if resolve::find(c, name, 1).is_ok() {
            std::os::unix::fs::symlink("../osca", wrappers.join(name))?
        }
    }
    Ok(())
}
