use super::*;

#[test]
fn killed_publish_is_recoverable() {
    use std::os::unix::process::ExitStatusExt;
    if std::env::var_os("SBC_UNIT_KILL_AFTER_LINK").is_some() {
        let home = config::home();
        let path = home.join(".config/build-cache/pending-install.json");
        let txn = Pending {
            files: vec![
                Change {
                    path: home.join(".bashrc"),
                    before: Some("old".into()),
                    written: "updated".into(),
                },
                Change {
                    path: home.join(".profile"),
                    before: None,
                    written: "created".into(),
                },
            ],
            previous: Some("old".into()),
            command: Some(home.join(".local/share/build-cache/build-cache")),
            create_osca: true,
            osca_only: true,
            stage: home.join(".local/share/new"),
        };
        txn.publish(&home, &path).unwrap();
        panic!("expected SIGKILL");
    }
    let temp = tempfile::tempdir().unwrap();
    let base = temp.path();
    let live = base.join(".local/share/build-cache");
    fs::create_dir_all(base.join(".local/share/old")).unwrap();
    fs::create_dir_all(base.join(".local/share/new")).unwrap();
    symlink("old", &live).unwrap();
    let legacy = base.join(".local/bin/build-cache");
    fs::create_dir_all(legacy.parent().unwrap()).unwrap();
    symlink(live.join("build-cache"), &legacy).unwrap();
    fs::write(base.join(".bashrc"), "old").unwrap();
    let status = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "platform::linux::setup::install::tests::killed_publish_is_recoverable",
        ])
        .env_clear()
        .env("HOME", base)
        .env("SBC_UNIT_KILL_AFTER_LINK", "1")
        .status()
        .unwrap();
    assert!(!legacy.is_symlink());
    assert!(base.join(".local/bin/osca").is_symlink());
    assert_eq!(status.signal(), Some(libc::SIGKILL));
    assert_eq!(fs::read_link(&live).unwrap(), base.join(".local/share/new"));
    let path = base.join(".config/build-cache/pending-install.json");
    let txn: Pending = serde_json::from_str(&text(&path).unwrap()).unwrap();
    fs::write(base.join(".profile"), "after crash").unwrap();
    assert!(txn.rollback(base).is_err());
    assert_eq!(text(&base.join(".profile")).unwrap(), "after crash");
    assert_eq!(text(&base.join(".bashrc")).unwrap(), "old");
    assert_eq!(fs::read_link(&live).unwrap(), Path::new("old"));
    fs::remove_file(base.join(".profile")).unwrap();
    txn.rollback(base).unwrap();
    assert_eq!(fs::read_link(legacy).unwrap(), live.join("build-cache"));
    assert!(!base.join(".local/bin/osca").is_symlink());
}

#[test]
fn io_failure_at_each_write_restores_earlier_files() {
    for fail in 0..12 {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path();
        let live = base.join(".local/share/build-cache");
        fs::create_dir_all(live.parent().unwrap()).unwrap();
        symlink("previous", &live).unwrap();
        let mut edits = Vec::new();
        let mut backups = Vec::new();
        for i in 0..12 {
            let path = base.join(format!("file-{i}"));
            let copy = base.join(format!("backup-{i}"));
            if i == fail {
                // rename cannot replace an existing directory with a file.
                fs::create_dir(&path).unwrap();
                backups.push(None);
            } else if i % 2 == 0 {
                fs::write(&path, "original").unwrap();
                fs::copy(&path, &copy).unwrap();
                backups.push(Some(copy));
            } else {
                backups.push(None);
            }
            edits.push((path, "replacement".to_owned()));
        }
        let files = edits
            .iter()
            .zip(backups)
            .map(|((p, s), copy)| Change {
                path: p.clone(),
                written: s.clone(),
                before: copy.map(|p| fs::read_to_string(p).unwrap()),
            })
            .collect();
        let result = Pending {
            files,
            stage: base.join("stage"),
            previous: Some("previous".into()),
            command: None,
            create_osca: true,
            osca_only: true,
        }
        .publish(base, &base.join("pending.json"));
        assert!(result.is_err());
        for (i, (path, _)) in edits.iter().enumerate() {
            if i == fail {
                assert!(path.is_dir());
            } else if i % 2 == 0 {
                assert_eq!(fs::read_to_string(path).unwrap(), "original");
            } else {
                assert!(!path.exists());
            }
        }
        assert_eq!(fs::read_link(&live).unwrap(), Path::new("previous"));
    }
}
