use anyhow::Result;
use std::{
    env, fs,
    path::{Path, PathBuf},
    process::Command,
};

pub(super) const TOOLS: &[(&str, &str)] = &[
    ("cargo", "rust"),
    ("go", "go"),
    ("golangci-lint", "go"),
    ("npm", "node"),
    ("npx", "node"),
    ("pnpm", "node"),
    ("turbo", "node"),
    ("uv", "python"),
    ("uvx", "python"),
    ("pip", "python"),
    ("pip3", "python"),
];
pub fn family(tool: &str) -> &'static str {
    TOOLS
        .iter()
        .find(|(name, _)| *name == tool)
        .map_or("manual", |(_, family)| *family)
}
pub(super) fn binary(name: &str) -> String {
    format!("{name}{}", env::consts::EXE_SUFFIX)
}
pub fn resolve(tool: &str) -> Option<PathBuf> {
    let me = env::current_exe().ok()?.canonicalize().ok()?;
    for dir in env::split_paths(&env::var_os("PATH")?) {
        if !dir.is_absolute() || dir.join(".sbc-wrappers").is_file() {
            continue;
        }
        for ext in if cfg!(windows) {
            &[".exe", ".cmd", ".bat"][..]
        } else {
            &[""][..]
        } {
            let path = dir.join(format!("{tool}{ext}"));
            if !path.is_file() || path.canonicalize().is_ok_and(|p| p == me) {
                continue;
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                if !path
                    .metadata()
                    .is_ok_and(|m| m.permissions().mode() & 0o111 != 0)
                {
                    continue;
                }
            }
            return Some(path);
        }
    }
    None
}
pub fn cache(cmd: &mut Command, root: &Path) -> Result<()> {
    let cache = root.join("cache");
    for (key, dir) in [
        ("GOCACHE", "go/build"),
        ("GOMODCACHE", "go/mod"),
        ("GOTMPDIR", "go/tmp"),
        ("npm_config_cache", "node/npm"),
        ("TURBO_CACHE_DIR", "node/turbo"),
        ("UV_CACHE_DIR", "python/uv"),
        ("PIP_CACHE_DIR", "python/pip"),
        ("SCCACHE_DIR", "rust/sccache"),
        ("CARGO_BUILD_BUILD_DIR", "rust/build/{workspace-path-hash}"),
    ] {
        let path = cache.join(dir);
        if key == "GOTMPDIR" {
            fs::create_dir_all(&path)?;
        }
        cmd.env(key, path);
    }
    Ok(())
}
