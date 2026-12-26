mod process;
mod resources;
mod schedule;
mod storage;
pub use process::{wait, Meter, Tree};
pub use resources::Resources;
pub use schedule::Scheduler;
use std::{io, path::Path};
pub use storage::Directory;
pub fn home() -> Option<std::path::PathBuf> {
    std::env::var_os("HOME")
        .map(|p| Path::new(&p).join("Library/Application Support/shared-build-cache"))
}
pub fn alias(_binary: &Path, dest: &Path) -> io::Result<()> {
    std::os::unix::fs::symlink("build-cache", dest)
}
