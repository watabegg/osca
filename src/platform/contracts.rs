//! Interfaces for hosts sharing the desktop launcher. Linux keeps its own
//! FIFO, signal and cgroup lifecycle.
use anyhow::Result;
use sbc_core::scheduler::pressure::Level;
use std::{
    ffi::{OsStr, OsString},
    io,
    path::Path,
    time::SystemTime,
};

pub trait ResourceController {
    type Guard;
    const CPU: &'static str;
    fn limit(root: &Path, percent: u32) -> Result<Self::Guard>;
    fn pressure(previous: &mut Option<[u64; 2]>) -> Result<Level>;
    fn hard_cap_supported(percent: u32) -> bool;
}

pub trait ProcessTree: Sized {
    const BACKEND: &'static str;
    fn attach() -> io::Result<Self>;
    fn remaining(&self) -> io::Result<Vec<u32>>;
}

pub trait Periodic {
    const BACKEND: &'static str;
    fn register(label: &str, exe: &Path) -> Result<()>;
    fn remove(label: &str, exe: &Path) -> Result<()>;
}

#[derive(PartialEq, Eq, Debug)]
pub struct Stamp {
    pub id: u128,
    pub bytes: u64,
    pub modified: SystemTime,
}
pub trait Pinned: Sized {
    fn root(path: &Path) -> Result<Self>;
    fn child(&self, name: &OsStr) -> Result<Self>;
    fn entries(&self) -> Result<Vec<OsString>>;
    // None denotes a directory. Never follow links or unlink a replacement.
    fn inspect(&self, name: &OsStr, remove: Option<&Stamp>) -> Result<Option<Stamp>>;
}
