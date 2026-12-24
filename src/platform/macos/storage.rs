use crate::platform::contracts::{Pinned, Stamp};
use anyhow::{ensure, Result};
use rustix::fs::{self, AtFlags, Dir, Mode, OFlags};
use std::{
    ffi::{OsStr, OsString},
    fs::File,
    os::unix::{ffi::OsStrExt, fs::MetadataExt},
    path::Path,
};

pub struct Directory(File);
const FLAGS: OFlags = OFlags::RDONLY
    .union(OFlags::CLOEXEC)
    .union(OFlags::NOFOLLOW)
    .union(OFlags::NONBLOCK);
impl Pinned for Directory {
    fn root(p: &Path) -> Result<Self> {
        Ok(Self(
            fs::open(p, FLAGS | OFlags::DIRECTORY, Mode::empty())
                .map_err(std::io::Error::from)?
                .into(),
        ))
    }
    fn child(&self, name: &OsStr) -> Result<Self> {
        let f: File = fs::openat(&self.0, name, FLAGS | OFlags::DIRECTORY, Mode::empty())
            .map_err(std::io::Error::from)?
            .into();
        ensure!(
            f.metadata()?.dev() == self.0.metadata()?.dev(),
            "cache mount boundary"
        );
        Ok(Self(f))
    }
    fn entries(&self) -> Result<Vec<OsString>> {
        let mut names = Vec::new();
        for e in Dir::read_from(&self.0)? {
            let e = e?;
            let n = e.file_name().to_bytes();
            if n != b"." && n != b".." {
                names.push(OsStr::from_bytes(n).to_owned());
            }
        }
        Ok(names)
    }
    fn inspect(&self, n: &OsStr, remove: Option<&Stamp>) -> Result<Option<Stamp>> {
        let f: File = fs::openat(&self.0, n, FLAGS, Mode::empty())?.into();
        let m = f.metadata()?;
        if m.is_dir() {
            return Ok(None);
        }
        ensure!(m.is_file() && m.nlink() == 1, "linked or special file");
        let stamp = Stamp {
            id: ((m.dev() as u128) << 64) | m.ino() as u128,
            bytes: m.len(),
            modified: m
                .modified()?
                .max(m.accessed().unwrap_or(std::time::UNIX_EPOCH)),
        };
        if let Some(expected) = remove {
            ensure!(&stamp == expected, "changed file");
            fs::unlinkat(&self.0, n, AtFlags::empty())?;
        }
        Ok(Some(stamp))
    }
}
