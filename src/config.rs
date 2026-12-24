use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashSet},
    env, fs,
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
};

#[derive(Deserialize, Serialize, Clone)]
#[serde(default, deny_unknown_fields)]
pub struct Limits {
    pub mode: String,
    pub slots: usize,
    pub wait_seconds: u64,
    pub cargo_jobs: u32,
    pub test_threads: u32,
    pub go_procs: u32,
    pub cpu_percent: u32,
}
impl Default for Limits {
    fn default() -> Self {
        Self {
            mode: "off".into(),
            slots: 2,
            wait_seconds: 300,
            cargo_jobs: 4,
            test_threads: 4,
            go_procs: 2,
            cpu_percent: 800,
        }
    }
}
fn one() -> usize {
    1
}
#[derive(Deserialize, Serialize, Clone)]
#[serde(deny_unknown_fields)]
pub struct Entry {
    pub name: String,
    pub relative: PathBuf,
    pub family: String,
    pub kind: String,
    #[serde(default)]
    pub stop_sccache: bool,
    #[serde(default = "one")]
    pub depth: usize,
}
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub root: PathBuf,
    pub state_dir: PathBuf,
    pub bin_dir: PathBuf,
    pub real_sccache: PathBuf,
    pub real_uv: PathBuf,
    pub retention_days: f64,
    pub max_bytes: u64,
    pub min_age_hours: f64,
    #[serde(default)]
    pub low_space_threshold_bytes: u64,
    pub environment: BTreeMap<String, String>,
    pub tools: BTreeMap<String, String>,
    pub entries: Vec<Entry>,
    #[serde(default)]
    pub build_limits: Limits,
}
pub fn home() -> PathBuf {
    PathBuf::from(env::var_os("HOME").expect("HOME required"))
}
pub fn default_path() -> PathBuf {
    home().join(".config/build-cache/config.json")
}
pub fn directory(p: &Path) -> Result<()> {
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(p)?;
    let m = p.symlink_metadata()?;
    ensure!(
        m.is_dir() && m.uid() == unsafe { libc::geteuid() },
        "unsafe directory {}",
        p.display()
    );
    Ok(())
}
pub fn file(p: &Path) -> Result<fs::File> {
    let f = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .mode(0o600)
        .open(p)?;
    let m = f.metadata()?;
    ensure!(
        m.is_file() && m.nlink() == 1 && m.uid() == unsafe { libc::geteuid() },
        "unsafe file"
    );
    Ok(f)
}
fn valid(s: &str) -> bool {
    !matches!(s, "" | "." | "..")
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-+".contains(&b))
}
// Bootstrap may reference files that do not exist yet. Only strip genuinely
// absent components: a dangling link must not hide an unresolved destination.
fn resolve_path(path: &Path) -> Result<PathBuf> {
    let absolute = std::path::absolute(path)?;
    for parent in absolute.ancestors() {
        match parent.symlink_metadata() {
            Ok(_) => return Ok(parent.canonicalize()?.join(absolute.strip_prefix(parent)?)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e.into()),
        }
    }
    anyhow::bail!("cannot resolve {}", path.display())
}
impl Config {
    pub fn prepare_go_tmp(&self) -> Result<()> {
        if let Some(tmp) = self.environment.get("GOTMPDIR").filter(|s| !s.is_empty()) {
            let path = Path::new(tmp);
            ensure!(
                path.is_absolute() && resolve_path(path)? == path,
                "invalid or linked GOTMPDIR"
            );
            directory(path).with_context(|| format!("prepare GOTMPDIR {}", path.display()))?;
            use std::os::unix::ffi::OsStrExt;
            let cpath = std::ffi::CString::new(path.as_os_str().as_bytes())?;
            if unsafe { libc::access(cpath.as_ptr(), libc::W_OK | libc::X_OK) } != 0 {
                return Err(std::io::Error::last_os_error())
                    .context("GOTMPDIR must be writable and searchable");
            }
        }
        Ok(())
    }
    pub fn load(path: &Path) -> Result<Self> {
        let c: Self = serde_json::from_slice(
            &fs::read(path).with_context(|| format!("read {}", path.display()))?,
        )?;
        c.validate(path)?;
        Ok(c)
    }
    pub fn validate(&self, path: &Path) -> Result<()> {
        let l = &self.build_limits;
        ensure!(
            matches!(l.mode.as_str(), "off" | "observe" | "enforce")
                && (1..=64).contains(&l.slots)
                && (1..=86400).contains(&l.wait_seconds)
                && (1..=102400).contains(&l.cpu_percent)
                && [l.cargo_jobs, l.test_threads, l.go_procs]
                    .iter()
                    .all(|v| (1..=1024).contains(v)),
            "invalid build limits"
        );
        ensure!(
            self.min_age_hours >= 0. && self.retention_days >= 0.,
            "negative retention"
        );
        let root = &self.root;
        ensure!(
            root.components().count() >= 3
                && !home().starts_with(root)
                && !matches!(root.to_str(), Some("/usr/local" | "/var/lib" | "/var/tmp")),
            "unsafe cache root"
        );
        for p in [
            root,
            &self.bin_dir,
            &self.state_dir,
            &self.real_sccache,
            &self.real_uv,
        ] {
            ensure!(
                p.is_absolute() && !p.components().any(|x| x == std::path::Component::ParentDir),
                "invalid path"
            );
        }
        let resolved = resolve_path(root)?;
        ensure!(
            resolved == *root && !resolve_path(&home())?.starts_with(&resolved),
            "unsafe cache root or linked ancestor"
        );
        for p in [
            &*self.bin_dir,
            &self.state_dir,
            &self.real_sccache,
            &self.real_uv,
            path,
            &env::current_exe()?,
        ] {
            ensure!(
                !std::path::absolute(p)?.starts_with(root)
                    && !resolve_path(p)?.starts_with(&resolved),
                "protected path below cache: {}",
                p.display()
            );
        }
        for (k, v) in &self.environment {
            ensure!(
                !k.is_empty()
                    && !k.as_bytes()[0].is_ascii_digit()
                    && k.bytes().all(|x| x.is_ascii_alphanumeric() || x == b'_')
                    && !v.contains('\0')
                    && !matches!(
                        k.as_str(),
                        "HOME" | "CODEX_HOME" | "BUILD_CACHE_LAUNCH_DEPTH" | "SBC_BUILD_TICKET"
                    ),
                "invalid environment key"
            );
        }
        ensure!(
            self.tools.iter().all(|(k, v)| valid(k) && valid(v)),
            "invalid tool name"
        );
        let mut names = HashSet::new();
        for (i, e) in self.entries.iter().enumerate() {
            ensure!(
                valid(&e.name)
                    && names.insert(&e.name)
                    && valid(&e.family)
                    && e.relative.to_str().is_some_and(|s| s.split('/').all(valid)),
                "invalid entry"
            );
            ensure!(
                matches!(e.kind.as_str(), "go" | "tree" | "children" | "uv")
                    && (1..=8).contains(&e.depth)
                    && (e.depth == 1 || e.kind == "children")
                    && (!e.stop_sccache || (e.family == "rust" && e.kind == "tree")),
                "invalid entry policy"
            );
            ensure!(
                !self.entries[..i]
                    .iter()
                    .any(|o| e.relative.starts_with(&o.relative)
                        || o.relative.starts_with(&e.relative)),
                "overlapping caches"
            );
        }
        Ok(())
    }
}
