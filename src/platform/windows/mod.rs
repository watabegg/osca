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
    std::env::var_os("LOCALAPPDATA").map(|p| Path::new(&p).join("shared-build-cache"))
}

pub fn alias(binary: &Path, dest: &Path) -> io::Result<()> {
    std::fs::hard_link(binary, dest)
}
