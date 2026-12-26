use super::*;
use std::collections::BTreeSet;
use toml_edit::{value, DocumentMut, Item};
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

pub(super) fn plan(c: &Config) -> Result<Vec<(PathBuf, String)>> {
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
                existing == generated
                    || existing == body
                    || existing
                        == generated.replace("/build-cache/osca ", "/build-cache/build-cache ")
                    || existing == body.replace("/build-cache/osca ", "/build-cache/build-cache "),
                "unmanaged or edited {}",
                path.display()
            );
        }
        edits.push((path, generated));
        Ok(())
    };
    unit("build-cache-clean.service","[Unit]\nDescription=Prune shared build caches\n[Service]\nType=oneshot\nExecStart=%h/.local/share/build-cache/osca clean --apply --summary --json --wait-for-go 1800\nNice=15\nIOSchedulingClass=idle\nTimeoutStartSec=40min\n")?;
    unit("build-cache-clean.timer","[Unit]\nDescription=Shared build cache cleanup\n[Timer]\nOnCalendar=*-*-* 00/3:00:00\nRandomizedDelaySec=5m\nPersistent=true\n[Install]\nWantedBy=timers.target\n")?;
    edits.push((
        registry,
        serde_json::to_string_pretty(
            &json!({"version":1,"managed_keys":keys,"environment":c.environment}),
        )?,
    ));
    Ok(edits)
}
