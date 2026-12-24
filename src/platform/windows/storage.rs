use crate::platform::contracts::{Pinned, Stamp};
use anyhow::{ensure, Result};
use std::{
    ffi::{OsStr, OsString},
    fs::{self, File},
    io,
    os::windows::{fs::OpenOptionsExt, io::AsRawHandle},
    path::{Path, PathBuf},
};
use windows_sys::Win32::Storage::FileSystem::*;

// Excluding FILE_SHARE_DELETE pins every open ancestor against renames.
pub struct Directory(PathBuf, File);
fn open(path: &Path, delete: bool) -> Result<(File, BY_HANDLE_FILE_INFORMATION)> {
    let f = File::options()
        .read(true)
        .access_mode(FILE_READ_ATTRIBUTES | if delete { DELETE } else { 0 })
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    if unsafe { GetFileInformationByHandle(f.as_raw_handle(), &mut info) } == 0 {
        return Err(io::Error::last_os_error().into());
    }
    ensure!(
        info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT == 0,
        "cache reparse point"
    );
    Ok((f, info))
}
impl Pinned for Directory {
    fn root(p: &Path) -> Result<Self> {
        let (f, info) = open(p, false)?;
        ensure!(
            info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY != 0,
            "not a directory"
        );
        Ok(Self(p.to_owned(), f))
    }
    fn child(&self, name: &OsStr) -> Result<Self> {
        Self::root(&self.0.join(name))
    }
    fn entries(&self) -> Result<Vec<OsString>> {
        let _pin = &self.1;
        Ok(fs::read_dir(&self.0)?
            .map(|e| e.map(|e| e.file_name()))
            .collect::<io::Result<_>>()?)
    }
    fn inspect(&self, n: &OsStr, remove: Option<&Stamp>) -> Result<Option<Stamp>> {
        let (f, i) = open(&self.0.join(n), remove.is_some())?;
        if i.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY != 0 {
            return Ok(None);
        }
        ensure!(i.nNumberOfLinks == 1, "hardlink");
        let m = f.metadata()?;
        let stamp = Stamp {
            id: (u128::from(i.dwVolumeSerialNumber) << 64)
                | (u128::from(i.nFileIndexHigh) << 32)
                | u128::from(i.nFileIndexLow),
            bytes: m.len(),
            modified: m
                .modified()?
                .max(m.accessed().unwrap_or(std::time::UNIX_EPOCH)),
        };
        if let Some(expected) = remove {
            ensure!(expected == &stamp, "changed file");
            let info = FILE_DISPOSITION_INFO { DeleteFile: true };
            if unsafe {
                SetFileInformationByHandle(
                    f.as_raw_handle(),
                    FileDispositionInfo,
                    (&info as *const FILE_DISPOSITION_INFO).cast(),
                    size_of_val(&info) as u32,
                )
            } == 0
            {
                return Err(io::Error::last_os_error().into());
            }
        }
        Ok(Some(stamp))
    }
}
