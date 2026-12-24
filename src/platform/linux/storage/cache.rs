//! Scan through pinned directory descriptors. Do not follow links, even when a
//! component of the configured root is replaced between planning and cleanup.
use crate::platform::linux::config::{Config, Entry};
use anyhow::{ensure, Result};
use std::{
    collections::BTreeMap,
    ffi::OsStr,
    fs::{self, File, Metadata, OpenOptions},
    os::{
        fd::AsRawFd,
        unix::{
            ffi::OsStrExt,
            fs::{MetadataExt, OpenOptionsExt},
        },
    },
    path::{Component, Path, PathBuf},
};

pub fn fdpath(f: &File) -> PathBuf {
    PathBuf::from(format!("/proc/self/fd/{}", f.as_raw_fd()))
}
pub fn ignored(s: &OsStr) -> bool {
    s == ".env" || s.as_bytes().starts_with(b".env.")
}
pub fn directory(p: &Path) -> std::io::Result<File> {
    OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(p)
}
pub fn descend(base: &File, relative: &Path) -> std::io::Result<File> {
    let mut dir = base.try_clone()?;
    for part in relative.components() {
        let Component::Normal(name) = part else {
            return Err(std::io::ErrorKind::InvalidInput.into());
        };
        if ignored(name) {
            return Err(std::io::ErrorKind::PermissionDenied.into());
        }
        dir = directory(&fdpath(&dir).join(name))?;
    }
    Ok(dir)
}
pub fn root(c: &Config) -> std::io::Result<File> {
    descend(&File::open("/")?, c.root.strip_prefix("/").unwrap())
}
pub type Id = (u64, u64);
pub fn id(m: &Metadata) -> Id {
    (m.dev(), m.ino())
}
#[derive(PartialEq, Eq, Debug)]
struct Stamp {
    inode: Id,
    mode: u32,
    size: u64,
    modified: (i64, i64),
    access: (i64, i64),
    blocks: u64,
}
#[derive(PartialEq, Debug)]
pub struct Snapshot {
    records: BTreeMap<PathBuf, Stamp>,
    pub last: f64,
    pub protected: bool,
}
impl Snapshot {
    pub fn sizes(&self) -> BTreeMap<Id, u64> {
        self.records
            .values()
            .filter(|s| s.blocks > 0)
            .map(|s| (s.inode, s.blocks * 512))
            .collect()
    }
    fn visit(
        &mut self,
        path: &Path,
        rel: &Path,
        keep: bool,
        go_file: bool,
        device: u64,
    ) -> Result<()> {
        let m = path.symlink_metadata()?;
        ensure!(m.dev() == device, "nested mount in cache");
        let a = if m.is_dir() || go_file {
            (0, 0)
        } else {
            (m.atime(), m.atime_nsec())
        };
        let t = (m.mtime(), m.mtime_nsec());
        let last = a.max(t);
        self.last = self.last.max(last.0 as f64 + last.1 as f64 / 1e9);
        self.records.insert(
            rel.to_owned(),
            Stamp {
                inode: id(&m),
                mode: m.mode(),
                size: m.size(),
                modified: t,
                access: a,
                blocks: if keep { 0 } else { m.blocks() },
            },
        );
        if m.is_dir() {
            let f = directory(path)?;
            ensure!(id(&f.metadata()?) == id(&m), "directory changed");
            for e in fs::read_dir(fdpath(&f))? {
                let e = e?;
                let n = e.file_name();
                if ignored(&n) || n.as_bytes().starts_with(b".build-cache-clean-") {
                    self.protected = true;
                    continue;
                }
                self.visit(&e.path(), &rel.join(n), false, false, device)?;
            }
        }
        Ok(())
    }
}
pub struct Unit<'a> {
    pub entry: &'a Entry,
    pub relative: PathBuf,
    pub snapshot: Snapshot,
}
pub fn snapshot(c: &Config, e: &Entry, path: &Path) -> Result<Snapshot> {
    let keep = matches!(e.kind.as_str(), "tree" | "uv");
    let mut s = Snapshot {
        records: BTreeMap::new(),
        last: 0.,
        protected: false,
    };
    let m = path.symlink_metadata()?;
    ensure!(
        m.is_dir() || (e.kind == "go" && m.is_file()),
        "unexpected cache unit"
    );
    s.visit(
        path,
        Path::new(""),
        keep,
        e.kind == "go" && m.is_file(),
        m.dev(),
    )?;
    if keep {
        match c
            .state_dir
            .join("last-use")
            .join(&e.name)
            .symlink_metadata()
        {
            Ok(t) => {
                ensure!(t.is_file(), "invalid last-use marker");
                s.last = s.last.max(t.mtime() as f64 + t.mtime_nsec() as f64 / 1e9)
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
            Err(e) => return Err(e.into()),
        }
    }
    Ok(s)
}
fn collect<'a>(
    c: &Config,
    e: &'a Entry,
    dir: &File,
    prefix: &Path,
    depth: usize,
    out: &mut Vec<Unit<'a>>,
) -> Result<()> {
    for x in fs::read_dir(fdpath(dir))? {
        let x = x?;
        let n = x.file_name();
        let b = n.as_bytes();
        if ignored(&n) || b.starts_with(b".build-cache-clean-") {
            continue;
        }
        let ty = x.file_type()?;
        if e.kind == "go" {
            if depth == 2 {
                if !ty.is_dir() || b.len() != 2 || !b.iter().all(u8::is_ascii_hexdigit) {
                    continue;
                }
            } else if b.len() != 66
                || !b[..64].iter().all(u8::is_ascii_hexdigit)
                || b[64] != b'-'
                || !matches!(b[65], b'a' | b'd')
                || !(ty.is_file() || ty.is_dir() && b[65] == b'd')
            {
                continue;
            }
        } else if !ty.is_dir() {
            continue;
        }
        let relative = prefix.join(n);
        if depth > 1 {
            collect(c, e, &directory(&x.path())?, &relative, depth - 1, out)?
        } else {
            out.push(Unit {
                entry: e,
                relative,
                snapshot: snapshot(c, e, &x.path())?,
            })
        }
    }
    Ok(())
}
pub fn scan<'a>(c: &'a Config, root: &File) -> Result<Vec<Unit<'a>>> {
    let mut units = vec![];
    for e in &c.entries {
        let d = match descend(root, &e.relative) {
            Ok(f) => f,
            Err(x) if x.kind() == std::io::ErrorKind::NotFound => continue,
            Err(x) => return Err(x.into()),
        };
        if matches!(e.kind.as_str(), "tree" | "uv") {
            let parent = descend(root, e.relative.parent().unwrap())?;
            let path = fdpath(&parent).join(e.relative.file_name().unwrap());
            units.push(Unit {
                entry: e,
                relative: e.relative.clone(),
                snapshot: snapshot(c, e, &path)?,
            })
        } else {
            collect(
                c,
                e,
                &d,
                &e.relative,
                if e.kind == "go" { 2 } else { e.depth },
                &mut units,
            )?
        }
    }
    units.sort_by(|a, b| {
        a.snapshot
            .last
            .total_cmp(&b.snapshot.last)
            .then_with(|| a.relative.cmp(&b.relative))
    });
    Ok(units)
}
