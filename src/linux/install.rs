//! Stage a self-contained generation, validate every configuration document
//! before applying the first edit, then switch a single symlink.
use crate::linux::{
    bootstrap,
    config::{self, Config},
};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::{
    collections::BTreeSet,
    fs::{self, File, OpenOptions},
    io::Write,
    os::unix::fs::{symlink, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
};
use toml_edit::{value, DocumentMut, Item};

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
fn block(old: &str, body: &str) -> Result<String> {
    let (a, b) = ("# BEGIN shared-build-cache", "# END shared-build-cache");
    let snippet = format!("{a}\n{body}\n{b}\n");
    if let Some((before, tail)) = old.split_once(a) {
        let (_, after) = tail.split_once(b).context("unterminated managed block")?;
        Ok(format!(
            "{before}{snippet}{}",
            after.strip_prefix('\n').unwrap_or(after)
        ))
    } else {
        Ok(format!("{snippet}{old}"))
    }
}
pub fn atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    let parent = path.parent().context("no parent")?;
    fs::create_dir_all(parent)?;
    let tmp = parent.join(format!(
        ".sbc-{}-{}",
        std::process::id(),
        crate::linux::queue::now()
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
fn document(path: &Path) -> Result<DocumentMut> {
    Ok(text(path)?.parse()?)
}
fn parse_json(path: &Path) -> Result<Value> {
    let raw = text(path)?;
    if raw.is_empty() {
        return Ok(json!({}));
    }
    let v: Value = serde_json::from_str(&raw)?;
    ensure!(v.is_object(), "expected JSON object");
    Ok(v)
}
fn update(doc: &mut DocumentMut, path: &[&str], key: &str, v: Option<Item>) -> Result<()> {
    let mut table = doc.as_table_mut();
    for name in path {
        if !table.contains_key(name) {
            if v.is_none() {
                return Ok(());
            }
            let mut t = toml_edit::Table::new();
            t.set_implicit(true);
            table.insert(name, Item::Table(t));
        }
        table = table
            .get_mut(name)
            .and_then(Item::as_table_mut)
            .context("expected TOML table")?;
    }
    if let Some(v) = v {
        table.insert(key, v);
    } else {
        table.remove(key);
    }
    Ok(())
}
fn quote(s: &str) -> String {
    format!("'{}'", s.replace(char::from(39), "'\"'\"'"))
}
#[derive(Default, serde::Deserialize, serde::Serialize)]
struct Managed {
    roots: BTreeSet<String>,
    cpu_percent: Option<u32>,
}

pub fn plan(c: &Config) -> Result<Vec<(PathBuf, String)>> {
    let home = config::home();
    let mut edits = vec![];
    let cfg = home.join(".config/build-cache");
    let shell = cfg.join("shell.sh");
    let registry = c.state_dir.join("managed-environment.json");
    let previous = parse_json(&registry)?;
    let mut keys: BTreeSet<String> = previous["managed_keys"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|v| v.as_str().map(String::from))
        .collect();
    keys.extend(c.environment.keys().cloned());
    let mut env = c.environment.clone();
    env.insert("BASH_ENV".to_owned(), shell.display().to_string());
    let mut sh = String::new();
    for k in &keys {
        ensure!(
            !k.is_empty()
                && k.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
                && !matches!(k.as_str(), "HOME" | "CODEX_HOME" | "PATH"),
            "invalid registry key"
        );
        if !env.contains_key(k) {
            sh.push_str(&format!("unset {k}\n"))
        }
    }
    for (k, v) in &env {
        sh.push_str(&format!("export {k}={}\n", quote(v)))
    }
    let w = quote(&c.bin_dir.display().to_string());
    sh.push_str(&format!(
        "case :\"$PATH\": in *:{w}:*) ;; *) export PATH={w}:\"$PATH\" ;; esac\n"
    ));
    edits.push((shell.clone(), sh));
    for file in [".bashrc", ".profile"] {
        let p = home.join(file);
        let old = text(&p)?;
        edits.push((p,block(&old,"[ ! -r \"$HOME/.config/build-cache/shell.sh\" ] || . \"$HOME/.config/build-cache/shell.sh\"")?));
    }
    let claude = home.join(".claude/settings.json");
    let mut js = parse_json(&claude)?;
    if js["env"].is_null() {
        js["env"] = json!({})
    }
    let map = js["env"]
        .as_object_mut()
        .context("Claude env is not an object")?;
    let codex = home.join(".codex/config.toml");
    let mut doc = document(&codex)?;
    for key in keys.iter().map(String::as_str).chain(["BASH_ENV"]) {
        if let Some(s) = env.get(key) {
            map.insert(key.to_string(), json!(s));
        } else {
            map.remove(key);
        }
        update(
            &mut doc,
            &["shell_environment_policy", "set"],
            key,
            env.get(key).map(value),
        )?;
    }
    let mut roots = doc
        .get("sandbox_workspace_write")
        .and_then(|x| x.get("writable_roots"))
        .map(|x| x.as_array().cloned().context("invalid writable_roots"))
        .transpose()?
        .unwrap_or_default();
    // Store ownership outside state_dir, which itself can move. Never infer
    // ownership from a path merely appearing in the user's existing TOML.
    let ownership = cfg.join("managed-install.json");
    let last: Managed = if ownership.try_exists()? {
        serde_json::from_str(&text(&ownership)?)?
    } else {
        Managed::default()
    };
    let owned = last.roots;
    let wanted = BTreeSet::from([
        c.root.display().to_string(),
        c.state_dir.display().to_string(),
    ]);
    for obsolete in owned.difference(&wanted) {
        let index = roots
            .iter()
            .position(|v| v.as_str() == Some(obsolete.as_str()));
        if let Some(i) = index {
            roots.remove(i);
        }
    }
    let mut managed = BTreeSet::new();
    for r in wanted {
        if !roots.iter().any(|v| v.as_str() == Some(r.as_str())) {
            roots.push(r.as_str());
            managed.insert(r);
        } else if owned.contains(&r) {
            managed.insert(r);
        }
    }
    let cpu_percent = c.build_limits.cpu_percent;
    edits.push((
        ownership,
        serde_json::to_string_pretty(&Managed {
            roots: managed,
            cpu_percent: Some(cpu_percent),
        })?,
    ));
    update(
        &mut doc,
        &["sandbox_workspace_write"],
        "writable_roots",
        Some(value(roots)),
    )?;
    edits.push((codex, doc.to_string()));
    edits.push((claude, serde_json::to_string_pretty(&js)? + "\n"));
    let cargo = home.join(".cargo/config.toml");
    let mut toml = document(&cargo)?;
    for (k, t, n) in [
        ("RUSTC_WRAPPER", "build", "rustc-wrapper"),
        ("CARGO_BUILD_BUILD_DIR", "build", "build-dir"),
        ("CARGO_INCREMENTAL", "build", "incremental"),
        ("SCCACHE_DIR", "env", "SCCACHE_DIR"),
        ("SCCACHE_CACHE_SIZE", "env", "SCCACHE_CACHE_SIZE"),
    ] {
        if keys.contains(k) {
            let item = env.get(k).map(|s| {
                if k == "CARGO_INCREMENTAL" {
                    value(s == "1" || s == "true")
                } else {
                    value(s)
                }
            });
            update(&mut toml, &[t], n, item)?;
        }
    }
    edits.push((cargo, toml.to_string()));
    for (file, system) in [
        (".config/go/env", false),
        (".config/environment.d/60-build-cache.conf", true),
    ] {
        let path = home.join(file);
        let wanted = |k: &str| {
            if system {
                keys.contains(k) || matches!(k, "PATH" | "BASH_ENV")
            } else {
                matches!(k, "GOCACHE" | "GOTMPDIR" | "GOMODCACHE") && keys.contains(k)
            }
        };
        let mut lines = text(&path)?
            .lines()
            .filter(|l| !l.split_once('=').is_some_and(|(k, _)| wanted(k)))
            .map(String::from)
            .collect::<Vec<_>>();
        for (k, v) in &env {
            if wanted(k) {
                ensure!(!v.contains(['\n', '\r']), "newline in setting");
                lines.push(format!("{k}={v}"))
            }
        }
        if system {
            lines.push(format!("PATH={}:${{PATH}}", c.bin_dir.display()))
        }
        edits.push((path, lines.join("\n") + "\n"));
    }
    let units = home.join(".config/systemd/user");
    let slice = units.join("sbcbuild.slice");
    const SLICE: &str = "# Managed by shared-build-cache\n[Slice]\nCPUQuota=";
    if slice.try_exists()? {
        let old = text(&slice)?;
        ensure!(
            old == format!("{SLICE}{}%\n", last.cpu_percent.unwrap_or(cpu_percent)),
            "unmanaged or edited {}",
            slice.display()
        );
    }
    edits.push((slice, format!("{SLICE}{}%\n", c.build_limits.cpu_percent)));
    let mut unit = |name: &str, body: &str| -> Result<()> {
        let path = units.join(name);
        let generated = format!("# Managed by shared-build-cache\n{body}");
        if path.try_exists()? {
            let existing = text(&path)?;
            // The first preview generated this exact body without the marker.
            ensure!(
                existing == generated || existing == body,
                "unmanaged or edited {}",
                path.display()
            );
        }
        edits.push((path, generated));
        Ok(())
    };
    unit("build-cache-clean.service","[Unit]\nDescription=Prune shared build caches\n[Service]\nType=oneshot\nExecStart=%h/.local/share/build-cache/build-cache clean --apply --summary --json --wait-for-go 1800\nNice=15\nIOSchedulingClass=idle\nTimeoutStartSec=40min\n")?;
    unit("build-cache-clean.timer","[Unit]\nDescription=Shared build cache cleanup\n[Timer]\nOnCalendar=*-*-* 00/3:00:00\nRandomizedDelaySec=5m\nPersistent=true\n[Install]\nWantedBy=timers.target\n")?;
    edits.push((
        registry,
        serde_json::to_string_pretty(
            &json!({"version":1,"managed_keys":keys,"environment":c.environment}),
        )?,
    ));
    Ok(edits)
}
pub fn check_live() -> Result<()> {
    let live = config::home().join(".local/share/build-cache");
    ensure!(
        !live.try_exists()? || live.join("build-cache").is_file(),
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
        "interrupted installation: run build-cache install --recover"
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
    if let Ok(old) = fs::read_link(&cli) {
        ensure!(old == live.join("build-cache"), "unmanaged command");
    } else {
        ensure!(!cli.exists(), "unmanaged command")
    }
    c.prepare_go_tmp()?;
    let id = format!("rust-{}-{}", crate::linux::queue::now(), std::process::id());
    let stage = home.join(".local/share/sbc-releases").join(&id);
    let backup = c.state_dir.join("backups").join(&id);
    config::directory(&stage)?;
    config::directory(&backup)?;
    bootstrap::stage_tools(c, &stage)?;
    let previous = fs::read_link(&live).ok();
    let mut files = Vec::new();
    let mut manifest = json!({"previous":previous,"command":fs::read_link(&cli).ok(),"files":{}});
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
        command: fs::read_link(cli).ok(),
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
            #[cfg(test)]
            if std::env::var_os("SBC_UNIT_KILL_AFTER_LINK").is_some() {
                unsafe {
                    libc::raise(libc::SIGKILL);
                }
            }
            link(&cli, &live.join("build-cache"))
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
        for res in [
            restore_link(&cli, &live.join("build-cache"), self.command.as_deref()),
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
                    .any(|c| crate::linux::cache::ignored(c.as_os_str())),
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
mod tests {
    use super::*;

    #[test]
    fn killed_publish_is_recoverable() {
        use std::os::unix::process::ExitStatusExt;
        if std::env::var_os("SBC_UNIT_KILL_AFTER_LINK").is_some() {
            let home = config::home();
            let path = home.join(".config/build-cache/pending-install.json");
            let txn = Pending {
                files: vec![
                    Change {
                        path: home.join(".bashrc"),
                        before: Some("old".into()),
                        written: "updated".into(),
                    },
                    Change {
                        path: home.join(".profile"),
                        before: None,
                        written: "created".into(),
                    },
                ],
                previous: Some("old".into()),
                command: None,
                stage: home.join(".local/share/new"),
            };
            txn.publish(&home, &path).unwrap();
            panic!("expected SIGKILL");
        }
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path();
        let live = base.join(".local/share/build-cache");
        fs::create_dir_all(base.join(".local/share/old")).unwrap();
        fs::create_dir_all(base.join(".local/share/new")).unwrap();
        symlink("old", &live).unwrap();
        fs::write(base.join(".bashrc"), "old").unwrap();
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "linux::install::tests::killed_publish_is_recoverable",
            ])
            .env_clear()
            .env("HOME", base)
            .env("SBC_UNIT_KILL_AFTER_LINK", "1")
            .status()
            .unwrap();
        assert_eq!(status.signal(), Some(libc::SIGKILL));
        assert_eq!(fs::read_link(&live).unwrap(), base.join(".local/share/new"));
        let path = base.join(".config/build-cache/pending-install.json");
        let txn: Pending = serde_json::from_str(&text(&path).unwrap()).unwrap();
        fs::write(base.join(".profile"), "after crash").unwrap();
        assert!(txn.rollback(base).is_err());
        assert_eq!(text(&base.join(".profile")).unwrap(), "after crash");
        assert_eq!(text(&base.join(".bashrc")).unwrap(), "old");
        assert_eq!(fs::read_link(&live).unwrap(), Path::new("old"));
        fs::remove_file(base.join(".profile")).unwrap();
        txn.rollback(base).unwrap();
    }

    #[test]
    fn io_failure_at_each_write_restores_earlier_files() {
        for fail in 0..12 {
            let temp = tempfile::tempdir().unwrap();
            let base = temp.path();
            let live = base.join(".local/share/build-cache");
            fs::create_dir_all(live.parent().unwrap()).unwrap();
            symlink("previous", &live).unwrap();
            let mut edits = Vec::new();
            let mut backups = Vec::new();
            for i in 0..12 {
                let path = base.join(format!("file-{i}"));
                let copy = base.join(format!("backup-{i}"));
                if i == fail {
                    // rename cannot replace an existing directory with a file.
                    fs::create_dir(&path).unwrap();
                    backups.push(None);
                } else if i % 2 == 0 {
                    fs::write(&path, "original").unwrap();
                    fs::copy(&path, &copy).unwrap();
                    backups.push(Some(copy));
                } else {
                    backups.push(None);
                }
                edits.push((path, "replacement".to_owned()));
            }
            let files = edits
                .iter()
                .zip(backups)
                .map(|((p, s), copy)| Change {
                    path: p.clone(),
                    written: s.clone(),
                    before: copy.map(|p| fs::read_to_string(p).unwrap()),
                })
                .collect();
            let result = Pending {
                files,
                stage: base.join("stage"),
                previous: Some("previous".into()),
                command: None,
            }
            .publish(base, &base.join("pending.json"));
            assert!(result.is_err());
            for (i, (path, _)) in edits.iter().enumerate() {
                if i == fail {
                    assert!(path.is_dir());
                } else if i % 2 == 0 {
                    assert_eq!(fs::read_to_string(path).unwrap(), "original");
                } else {
                    assert!(!path.exists());
                }
            }
            assert_eq!(fs::read_link(&live).unwrap(), Path::new("previous"));
        }
    }
}
