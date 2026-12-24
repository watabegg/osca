//! Helpers may run while cache locks are held. Prefer system locations and
//! never resolve a relative PATH entry against the project directory.
use std::{env, fs, io, os::unix::fs::PermissionsExt, path::PathBuf};

pub fn utility(name: &str) -> io::Result<PathBuf> {
    let path = env::var_os("PATH").unwrap_or_default();
    [
        "/usr/bin",
        "/bin",
        "/run/current-system/sw/bin",
        "/run/current-system/profile/bin",
    ]
    .into_iter()
    .map(PathBuf::from)
    .chain(env::split_paths(&path).filter(|dir| dir.is_absolute()))
    .map(|dir| dir.join(name))
    .find(|p| fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0))
    .ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            format!("missing system utility: {name}"),
        )
    })
}
