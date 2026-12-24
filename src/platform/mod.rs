#[cfg(any(windows, target_os = "macos"))]
pub mod contracts;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
pub use linux::run;

#[cfg(target_os = "macos")]
pub(crate) mod macos;
#[cfg(target_os = "macos")]
pub(crate) use macos as native;
#[cfg(windows)]
pub(crate) mod windows;
#[cfg(windows)]
pub(crate) use windows as native;

#[cfg(any(windows, target_os = "macos"))]
pub use crate::app::desktop::run;
