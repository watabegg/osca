use crate::platform::contracts::Periodic;
use anyhow::{ensure, Context, Result};
use std::{
    env, fs,
    path::{Path, PathBuf},
    process::Command,
};
pub struct Scheduler;
fn plist(label: &str, exe: &Path) -> Result<(PathBuf, String)> {
    let home = env::var_os("HOME").context("missing HOME")?;
    let path = Path::new(&home)
        .join("Library/LaunchAgents")
        .join(format!("{label}.plist"));
    let exe = exe
        .to_str()
        .context("invalid executable path")?
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;");
    Ok((
        path,
        format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict>
<key>Label</key><string>{label}</string>
<key>ProgramArguments</key><array><string>{exe}</string><string>scheduled-clean</string><string>{label}</string></array>
<key>StartInterval</key><integer>10800</integer>
<key>ProcessType</key><string>Background</string>
</dict></plist>
"#
        ),
    ))
}
fn launchctl(action: &str, path: &Path) -> Result<()> {
    let domain = format!("gui/{}", unsafe { libc::geteuid() });
    let status = Command::new("/bin/launchctl")
        .args([action, &domain])
        .arg(path)
        .status()?;
    ensure!(status.success(), "launchctl {action}: {status}");
    Ok(())
}
impl Periodic for Scheduler {
    const BACKEND: &'static str = "launchd";
    fn register(label: &str, exe: &Path) -> Result<()> {
        let (path, body) = plist(label, exe)?;
        let parent = path.parent().unwrap();
        fs::create_dir_all(parent)?;
        let tmp = tempfile::NamedTempFile::new_in(parent)?;
        fs::write(tmp.path(), body)?;
        tmp.persist_noclobber(&path)?;
        if let Err(e) = launchctl("bootstrap", &path) {
            fs::remove_file(path)?;
            return Err(e);
        }
        Ok(())
    }
    fn remove(label: &str, exe: &Path) -> Result<()> {
        let (path, body) = plist(label, exe)?;
        ensure!(
            !path.is_symlink() && fs::read_to_string(&path)? == body,
            "edited launch agent"
        );
        launchctl("bootout", &path)?;
        fs::remove_file(path)?;
        Ok(())
    }
}
#[test]
fn safe_plist() {
    let (_, body) = plist("sbc-clean-test", Path::new("/Users/a & b/bin/build-cache")).unwrap();
    assert!(body.contains("a &amp; b"));
    assert!(body.contains("<integer>10800</integer>"));
}
