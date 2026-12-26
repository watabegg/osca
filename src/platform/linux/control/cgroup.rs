//! Relate unified cgroup membership to the visible cgroup2 mount, including
//! delegated subtrees. No assumption about the mount point or user.slice.
use std::{
    fs,
    path::{Component, Path, PathBuf},
    sync::OnceLock,
};

pub const SLICE: &str = "sbcbuild.slice";

fn absolute(s: &str) -> Option<&Path> {
    let p = Path::new(s);
    (p.is_absolute() && !p.components().any(|c| c == Component::ParentDir)).then_some(p)
}
fn membership(data: &str) -> Option<&Path> {
    absolute(data.lines().find_map(|line| line.strip_prefix("0::"))?)
}
fn slice(group: &Path, uid: u32) -> Option<PathBuf> {
    let service = format!("user@{uid}.service");
    for p in group.ancestors() {
        let Some(name) = p.file_name() else { continue };
        if name == SLICE {
            return Some(p.to_owned());
        }
        if name == service.as_str() {
            return Some(p.join(SLICE));
        }
    }
    None
}
fn group(pid: u32) -> Option<PathBuf> {
    let raw = fs::read_to_string(format!("/proc/{pid}/cgroup")).ok()?;
    membership(&raw).map(Path::to_owned)
}
fn unescape(path: &str) -> String {
    path.replace(r"\040", " ")
        .replace(r"\011", "\t")
        .replace(r"\012", "\n")
        .replace(r"\134", "\\")
}
fn mounts(data: &str) -> Vec<(PathBuf, PathBuf)> {
    data.lines()
        .filter_map(|line| {
            let (left, right) = line.split_once(" - ")?;
            if !right.starts_with("cgroup2 ") {
                return None;
            }
            let mut fields = left.split_whitespace().skip(3);
            let root = unescape(fields.next()?);
            let mount = unescape(fields.next()?);
            Some((absolute(&root)?.to_owned(), absolute(&mount)?.to_owned()))
        })
        .collect()
}
fn visible() -> &'static [(PathBuf, PathBuf)] {
    static MOUNTS: OnceLock<Vec<(PathBuf, PathBuf)>> = OnceLock::new();
    MOUNTS.get_or_init(|| mounts(&fs::read_to_string("/proc/self/mountinfo").unwrap_or_default()))
}
pub fn available() -> bool {
    !visible().is_empty() && group(std::process::id()).is_some()
}
pub fn inside(pid: u32) -> bool {
    let Some(p) = group(pid) else { return false };
    slice(&p, unsafe { libc::geteuid() }).is_some_and(|s| p.starts_with(s))
}
fn read_quota(path: &Path) -> Option<String> {
    visible().iter().find_map(|(root, mount)| {
        let rel = path.strip_prefix(root).ok()?;
        Some(
            fs::read_to_string(mount.join(rel).join("cpu.max"))
                .ok()?
                .trim()
                .to_string(),
        )
    })
}
pub fn quota_for(pid: u32) -> Option<String> {
    let path = slice(&group(pid)?, unsafe { libc::geteuid() })?;
    read_quota(&path)
}
pub fn manager_quota(manager: &str) -> Option<String> {
    read_quota(&absolute(manager)?.join(SLICE))
}
/// Never sample a shared slice or a scope inherited from an outer build.
pub fn private_scope(pid: i32) -> Option<PathBuf> {
    let p = group(pid as u32)?;
    let name = p.file_name()?.to_str()?;
    if !name.starts_with(&format!("sbc-{pid}-"))
        || !name.ends_with(".scope")
        || p.parent()?.file_name()? != SLICE
    {
        return None;
    }
    visible()
        .iter()
        .find_map(|(root, mount)| Some(mount.join(p.strip_prefix(root).ok()?)))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn delegated_mount() {
        let m = mounts(
            r"10 11 0:12 / /proc rw - proc proc rw
33 21 0:29 /delegated /custom\040mount rw - cgroup2 cgroup rw",
        );
        assert_eq!(m.len(), 1);
        let p = membership("2:cpu:/other\n0::/delegated/session/user@73.service/apps/test.scope")
            .unwrap();
        let expected = slice(p, 73).unwrap();
        assert_eq!(
            m[0].1.join(expected.strip_prefix(&m[0].0).unwrap()),
            Path::new("/custom mount/session/user@73.service/sbcbuild.slice")
        );
        assert!(slice(p, 74).is_none());
        assert!(membership("0::/../../hidden").is_none());
        assert!(membership("2:cpu:/apps").is_none());
    }
    #[test]
    fn inherited_slice_in_namespace() {
        let p = Path::new("/sbcbuild.slice/a.scope");
        assert_eq!(slice(p, 32).unwrap(), Path::new("/sbcbuild.slice"));
        assert!(slice(Path::new("/sbcbuild.slice.other/a.scope"), 32).is_none());
    }
}
