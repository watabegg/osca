//! Stage a self-contained generation, validate every configuration document
//! before applying the first edit, then switch a single symlink.
use crate::platform::linux::{
    bootstrap,
    config::{self, Config},
};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::{
    fs::{self, File, OpenOptions},
    io::Write,
    os::unix::fs::{symlink, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
};
use toml_edit::DocumentMut;
mod settings;
use settings::plan;

fn text(path: &Path) -> Result<String> {
    match path.symlink_metadata() {
        Ok(m) => {
            ensure!(m.is_file(), "refusing non-file {}", path.display());
            Ok(fs::read_to_string(path)?)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        Err(e) => Err(e.into()),
    }
}
pub fn atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    let parent = path.parent().context("no parent")?;
    fs::create_dir_all(parent)?;
    let tmp = parent.join(format!(
        ".sbc-{}-{}",
        std::process::id(),
        crate::platform::linux::queue::now()
    ));
    let mut f = OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(&tmp)?;
    let result = (|| -> Result<()> {
        if let Ok(m) = path.symlink_metadata() {
            ensure!(m.is_file(), "non-file");
            f.set_permissions(fs::Permissions::from_mode(m.permissions().mode() & 0o777))?;
        }
        f.write_all(bytes)?;
        f.sync_all()?;
        fs::rename(&tmp, path)?;
        File::open(parent)?.sync_all()?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(tmp);
    }
    result
}
fn link(path: &Path, to: &Path) -> Result<()> {
    let temp = path.with_file_name(format!(".sbc-link-{}", std::process::id()));
    symlink(to, &temp)?;
    if let Err(e) = fs::rename(&temp, path) {
        let _ = fs::remove_file(temp);
        return Err(e.into());
    }
    Ok(())
}
pub fn check_live() -> Result<()> {
    let live = config::home().join(".local/share/build-cache");
    ensure!(
        !live.try_exists()? || live.join("osca").is_file() || live.join("build-cache").is_file(),
        "unrecognized installation at {}",
        live.display()
    );
    Ok(())
}

pub fn install(path: &Path, apply: bool, recover: bool) -> Result<i32> {
    // The lock and recovery record must remain discoverable if state_dir moves.
    let cfg_dir = path.parent().context("missing config directory")?;
    let pending = cfg_dir.join("pending-install.json");
    let _guard = if apply {
        use std::os::fd::AsRawFd;
        config::directory(cfg_dir)?;
        let f = config::file(&cfg_dir.join("install.lock"))?;
        ensure!(
            unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0,
            "installation busy"
        );
        Some(f)
    } else {
        None
    };
    let home = config::home();
    if recover {
        if !pending.try_exists()? {
            println!("no interrupted installation");
            return Ok(0);
        }
        let txn: Pending = serde_json::from_str(&text(&pending)?)?;
        txn.validate(&home)?;
        txn.rollback(&home)?;
        fs::remove_file(pending)?;
        println!("restored previous installation");
        return Ok(0);
    }
    ensure!(
        !pending.try_exists()?,
        "interrupted installation: run osca install --recover"
    );
    if apply {
        check_live()?;
    }
    let c = &bootstrap::candidate(path)?;
    let mut edits = plan(c)?;
    if !path.try_exists()? {
        edits.push((path.to_owned(), serde_json::to_string_pretty(c)?));
    }
    let live = home.join(".local/share/build-cache");
    let cli = home.join(".local/bin/build-cache");
    ensure!(
        c.bin_dir == live.join("wrappers"),
        "nonstandard wrapper path"
    );
    for (p, s) in &edits {
        let _ = text(p)?;
        if p.extension().is_some_and(|s| s == "toml") {
            s.parse::<DocumentMut>()?;
        }
    }
    if !apply {
        println!("{} validated files, no changes", edits.len());
        return Ok(0);
    }
    ensure!(
        !live.exists() || live.is_symlink(),
        "unmanaged install path"
    );
    let legacy = fs::read_link(&cli)
        .ok()
        .filter(|target| *target == live.join("build-cache"));
    let osca = home.join(".local/bin/osca");
    let create_osca = match fs::read_link(&osca) {
        Ok(old) => {
            ensure!(
                old == live.join("osca"),
                "unmanaged command: {}",
                osca.display()
            );
            false
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => true,
        Err(e) => return Err(e).with_context(|| format!("unmanaged command: {}", osca.display())),
    };
    c.prepare_go_tmp()?;
    let id = format!(
        "rust-{}-{}",
        crate::platform::linux::queue::now(),
        std::process::id()
    );
    let stage = home.join(".local/share/sbc-releases").join(&id);
    let backup = c.state_dir.join("backups").join(&id);
    config::directory(&stage)?;
    config::directory(&backup)?;
    bootstrap::stage_tools(c, &stage)?;
    let previous = fs::read_link(&live).ok();
    let mut files = Vec::new();
    let mut manifest = json!({"previous":previous,"command":legacy,"files":{}});
    for (i, (p, written)) in edits.into_iter().enumerate() {
        let target = backup.join(i.to_string());
        if p.try_exists()? {
            let before = text(&p)?;
            atomic(&target, before.as_bytes())?;
            manifest["files"][p.display().to_string()] = json!(target);
            files.push(Change {
                path: p,
                before: Some(before),
                written,
            });
        } else {
            manifest["files"][p.display().to_string()] = Value::Null;
            files.push(Change {
                path: p,
                before: None,
                written,
            });
        }
    }
    atomic(
        &backup.join("manifest.json"),
        &serde_json::to_vec_pretty(&manifest)?,
    )?;
    println!("backup {}", backup.display());
    let transaction = Pending {
        files,
        stage,
        previous,
        command: legacy,
        osca_only: true,
        create_osca,
    };
    transaction.validate(&home)?;
    transaction.publish(&home, &pending)?;
    Ok(0)
}

// All configuration files are UTF-8. Keep both versions in one private,
// atomically written record, so recovery never depends on the new config.
#[derive(serde::Serialize, serde::Deserialize)]
struct Change {
    path: PathBuf,
    before: Option<String>,
    written: String,
}
#[derive(serde::Serialize, serde::Deserialize)]
struct Pending {
    files: Vec<Change>,
    stage: PathBuf,
    previous: Option<PathBuf>,
    command: Option<PathBuf>,
    #[serde(default)]
    create_osca: bool,
    #[serde(default)]
    osca_only: bool,
}

fn current(path: &Path) -> Result<Option<String>> {
    match path.symlink_metadata() {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        _ => Ok(Some(text(path)?)),
    }
}
fn restore_link(p: &Path, expected: &Path, old: Option<&Path>) -> Result<()> {
    let actual = match fs::read_link(p) {
        Ok(v) => Some(v),
        Err(e)
            if matches!(
                e.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
            ) =>
        {
            None
        }
        Err(e) => return Err(e.into()),
    };
    if actual.as_deref() == old {
        return Ok(());
    }
    ensure!(
        actual.as_deref() == Some(expected),
        "link changed: {}",
        p.display()
    );
    match old {
        Some(target) => link(p, target),
        None => Ok(fs::remove_file(p)?),
    }
}
impl Pending {
    fn validate(&self, home: &Path) -> Result<()> {
        let releases = home.join(".local/share/sbc-releases");
        ensure!(
            self.stage.parent() == Some(releases.as_path()),
            "invalid recovery generation"
        );
        for file in &self.files {
            let name = file.path.strip_prefix(home).ok().and_then(Path::to_str);
            ensure!(
                matches!(
                    name,
                    Some(
                        ".config/build-cache/config.json"
                            | ".config/build-cache/shell.sh"
                            | ".config/build-cache/managed-install.json"
                            | ".bashrc"
                            | ".profile"
                            | ".codex/config.toml"
                            | ".claude/settings.json"
                            | ".cargo/config.toml"
                            | ".config/go/env"
                            | ".config/environment.d/60-build-cache.conf"
                            | ".config/systemd/user/sbcbuild.slice"
                            | ".config/systemd/user/build-cache-clean.service"
                            | ".config/systemd/user/build-cache-clean.timer"
                    )
                ) || file.path.ends_with("managed-environment.json"),
                "unknown recovery target"
            );
        }
        Ok(())
    }
    fn publish(&self, home: &Path, record: &Path) -> Result<()> {
        let live = home.join(".local/share/build-cache");
        let cli = home.join(".local/bin/build-cache");
        atomic(record, &serde_json::to_vec(self)?)?;
        let result = (|| -> Result<()> {
            for change in &self.files {
                ensure!(
                    current(&change.path)? == change.before,
                    "configuration changed during install"
                );
                atomic(&change.path, change.written.as_bytes())?;
            }
            fs::create_dir_all(cli.parent().unwrap())?;
            link(&live, &self.stage)?;
            if self.create_osca {
                symlink(live.join("osca"), home.join(".local/bin/osca"))?;
            }
            if let Some(target) = &self.command {
                ensure!(fs::read_link(&cli)? == *target, "legacy command changed");
                fs::remove_file(&cli)?;
            }
            #[cfg(test)]
            if std::env::var_os("SBC_UNIT_KILL_AFTER_LINK").is_some() {
                unsafe {
                    libc::raise(libc::SIGKILL);
                }
            }
            Ok(())
        })();
        if let Err(error) = result {
            self.rollback(home).with_context(|| {
                format!("{error:#}; incomplete rollback; see {}", record.display())
            })?;
            fs::remove_file(record)?;
            return Err(error.context("installation failed; restored previous settings"));
        }
        fs::remove_file(record)?;
        Ok(())
    }
    fn rollback(&self, home: &Path) -> Result<()> {
        let live = home.join(".local/share/build-cache");
        let cli = home.join(".local/bin/build-cache");
        let mut failed = vec![];
        if self.create_osca {
            if let Err(e) = restore_link(&home.join(".local/bin/osca"), &live.join("osca"), None) {
                failed.push(e.to_string());
            }
        }
        let legacy = if !self.osca_only {
            // Recovery record from an installer that published the former CLI.
            restore_link(&cli, &live.join("build-cache"), self.command.as_deref())
        } else if self.command.is_some() && !cli.is_symlink() {
            symlink(live.join("build-cache"), &cli).map_err(Into::into)
        } else {
            Ok(())
        };
        for res in [
            legacy,
            restore_link(&live, &self.stage, self.previous.as_deref()),
        ] {
            if let Err(e) = res {
                failed.push(e.to_string());
            }
        }
        for change in self.files.iter().rev() {
            if let Err(e) = change.restore(home) {
                failed.push(format!("{}: {e}", change.path.display()));
            }
        }
        ensure!(failed.is_empty(), "rollback: {}", failed.join(", "));
        Ok(())
    }
}
impl Change {
    fn restore(&self, home: &Path) -> Result<()> {
        let path = &self.path;
        ensure!(
            path.is_absolute()
                && !path
                    .components()
                    .any(|c| c == std::path::Component::ParentDir)
                && (path.starts_with(home) || path.ends_with("managed-environment.json"))
                && !path
                    .components()
                    .any(|c| crate::platform::linux::cache::ignored(c.as_os_str())),
            "invalid recovery path"
        );
        let now = current(path)?;
        if now == self.before {
            return Ok(());
        }
        ensure!(
            now.as_ref() == Some(&self.written),
            "changed during install"
        );
        match &self.before {
            Some(bytes) => atomic(path, bytes.as_bytes()),
            None => Ok(fs::remove_file(path)?),
        }
    }
}

#[cfg(test)]
mod tests;
