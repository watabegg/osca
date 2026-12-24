//! A pending journal describes only fixed names under the installation root.
//! A failed generation is moved aside, never recursively erased.
use super::file;
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::{fs, path::Path};
use tempfile::{NamedTempFile, TempDir};

const JOURNAL: &str = "pending-install.json";
const MARKER: &str = ".sbc-wrappers";
#[derive(Deserialize, Serialize)]
struct Pending {
    generation: String,
    previous: Option<String>,
    config: Option<String>,
}

fn marker(p: &Path) -> Result<Option<String>> {
    ensure!(!p.is_symlink(), "linked install directory");
    if !p.try_exists()? {
        return Ok(None);
    }
    let f = p.join(MARKER);
    ensure!(
        !f.is_symlink() && f.is_file(),
        "unmanaged install directory {}",
        p.display()
    );
    let value = fs::read_to_string(f)?;
    ensure!(
        value == "shared-build-cache\n" || valid(&value),
        "unrecognized generation"
    );
    Ok(Some(value))
}
fn valid(s: &str) -> bool {
    s.starts_with("install-")
        && s.len() > 8
        && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}
pub fn publish(root: &Path, stage: TempDir, config: Option<String>) -> Result<()> {
    let journal = root.join(JOURNAL);
    ensure!(
        !journal.try_exists()?,
        "interrupted install: use install --recover"
    );
    let bin = root.join("bin");
    let backup = root.join("bin.previous");
    ensure!(
        !backup.try_exists()? && !backup.is_symlink(),
        "move {} aside before updating",
        backup.display()
    );
    let generation = stage
        .path()
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    ensure!(valid(&generation), "invalid stage");
    fs::write(stage.path().join(MARKER), &generation)?;
    let txn = Pending {
        generation,
        previous: marker(&bin)?,
        config,
    };
    let mut record = NamedTempFile::new_in(root)?;
    serde_json::to_writer(&mut record, &txn)?;
    record.as_file().sync_all()?;
    record.persist_noclobber(&journal)?;
    let stage = stage.keep();
    let result = (|| -> Result<()> {
        if let Some(text) = &txn.config {
            let tmp = NamedTempFile::new_in(root)?;
            fs::write(tmp.path(), text)?;
            tmp.persist_noclobber(root.join("config.json"))?;
        }
        if txn.previous.is_some() {
            fs::rename(&bin, &backup)?;
        }
        fs::rename(stage, &bin)?;
        fs::remove_file(&journal)?;
        Ok(())
    })();
    if let Err(err) = result {
        rollback(root).context("automatic rollback incomplete: run install --recover")?;
        return Err(err);
    }
    println!("Prepend to PATH: {}", bin.display());
    if txn.previous.is_some() {
        println!("Previous installation: {}", backup.display());
    }
    Ok(())
}
pub fn recover(root: &Path) -> Result<i32> {
    if !root.try_exists()? {
        return Ok(0);
    }
    let guard = file(&root.join("install.lock"))?;
    guard.try_lock().context("installation busy")?;
    rollback(root)?;
    Ok(0)
}
fn rollback(root: &Path) -> Result<()> {
    let journal = root.join(JOURNAL);
    if !journal.try_exists()? {
        return Ok(());
    }
    ensure!(!journal.is_symlink(), "linked journal");
    let txn: Pending = serde_json::from_slice(&fs::read(&journal)?)?;
    ensure!(valid(&txn.generation), "invalid generation");
    let bin = root.join("bin");
    let backup = root.join("bin.previous");
    let stage = root.join(&txn.generation);
    let active = marker(&bin)?;
    let saved = marker(&backup)?;
    let published = active.as_ref() == Some(&txn.generation);
    if published || active.is_none() {
        ensure!(saved == txn.previous, "backup changed");
    } else {
        ensure!(
            active == txn.previous && saved.is_none(),
            "installation changed"
        );
    }
    if published {
        ensure!(
            !stage.try_exists()? && !stage.is_symlink(),
            "staging path occupied"
        );
        fs::rename(&bin, &stage)?;
    }
    if saved.is_some() {
        fs::rename(backup, bin)?;
    }
    if let Some(text) = txn.config {
        let path = root.join("config.json");
        if !path.is_symlink() && fs::read_to_string(&path).is_ok_and(|s| s == text) {
            fs::remove_file(path)?;
        }
    }
    fs::remove_file(journal)?;
    if stage.exists() {
        println!("Unpublished files preserved in {}", stage.display());
    }
    Ok(())
}
