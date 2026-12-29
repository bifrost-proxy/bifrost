//! Install a dedicated, machine-owned manager. Never run a user-writable
//! executable or read a user's home directory from a privileged boot job.
pub(crate) mod access;
mod launcher;
use super::*;
pub(crate) use launcher::{open, pair};
use std::{fs, process::Command as Process};
const ID: &str = "io.bifrost.vpn";
const LABEL: &str = "/Library/LaunchDaemons/io.bifrost.vpn.plist";
const UNIT: &str = "/etc/systemd/system/bifrost-vpn.service";
pub(crate) fn root() -> PathBuf {
    PathBuf::from(if cfg!(windows) {
        r"C:\Program Files\BifrostVPN"
    } else {
        "/var/lib/bifrost-vpn"
    })
}
fn invoke(program: &str, args: &[&str]) -> io::Result<()> {
    if !Process::new(program).args(args).status()?.success() {
        return Err(invalid(
            "Service operation failed. Run as administrator and check service state.",
        ));
    }
    Ok(())
}
fn install(root: &Path) -> io::Result<()> {
    if !root.exists() {
        fs::create_dir(root)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(root, fs::Permissions::from_mode(0o700))?;
        }
        #[cfg(windows)]
        invoke(
            r"C:\Windows\System32\icacls.exe",
            &[
                root.to_str().unwrap(),
                "/inheritance:r",
                "/grant:r",
                "*S-1-5-18:(OI)(CI)F",
                "*S-1-5-32-544:(OI)(CI)F",
            ],
        )?;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let info = fs::symlink_metadata(root)?;
        if !info.is_dir() || info.uid() != 0 || info.mode() & 0o077 != 0 {
            return Err(invalid("Unsafe service directory"));
        }
    }
    stage(root, &std::env::current_exe()?)?;
    register(std::env::consts::OS, registration_path(), invoke)
}

fn stage(root: &Path, source: &Path) -> io::Result<()> {
    let target = root.join(if cfg!(windows) {
        "bifrost.exe"
    } else {
        "bifrost"
    });
    let mut tmp = tempfile::NamedTempFile::new_in(root)?;
    // Copy bytes only. The system copy must not inherit the caller's ownership.
    io::copy(&mut fs::File::open(source)?, tmp.as_file_mut())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        tmp.as_file()
            .set_permissions(fs::Permissions::from_mode(0o700))?;
    }
    tmp.flush()?;
    tmp.persist(target).map_err(|e| e.error)?;
    Ok(())
}

fn registration_path() -> &'static str {
    if cfg!(target_os = "macos") {
        LABEL
    } else {
        UNIT
    }
}

fn register(
    os: &str,
    file: &str,
    mut invoke: impl FnMut(&str, &[&str]) -> io::Result<()>,
) -> io::Result<()> {
    if os == "windows" {
        invoke(
            r"C:\Windows\System32\schtasks.exe",
            &[
                "/Create",
                "/TN",
                ID,
                "/SC",
                "ONSTART",
                "/RU",
                "SYSTEM",
                "/TR",
                r#""C:\Program Files\BifrostVPN\bifrost.exe" vpn service run"#,
            ],
        )?;
        invoke(r"C:\Windows\System32\schtasks.exe", &["/Run", "/TN", ID])
    } else if os == "macos" {
        fs::File::create_new(file)?.write_all(plist().as_bytes())?;
        invoke("/bin/launchctl", &["bootstrap", "system", file])
    } else {
        fs::File::create_new(file)?.write_all(unit().as_bytes())?;
        invoke("/usr/bin/systemctl", &["daemon-reload"])?;
        invoke(
            "/usr/bin/systemctl",
            &["enable", "--now", "bifrost-vpn.service"],
        )
    }
}
use std::io::Write;
fn plist() -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict><key>Label</key><string>{ID}</string>
<key>ProgramArguments</key><array><string>/var/lib/bifrost-vpn/bifrost</string><string>vpn</string><string>service</string><string>run</string></array>
<key>RunAtLoad</key><true/><key>KeepAlive</key><true/></dict></plist>"#
    )
}
fn unit() -> &'static str {
    "[Unit]\nDescription=Bifrost VPN manager\nAfter=network-online.target\nWants=network-online.target\n[Service]\nExecStart=/var/lib/bifrost-vpn/bifrost vpn service run\nRestart=on-failure\nUMask=0077\n[Install]\nWantedBy=multi-user.target\n"
}
fn unregister(
    os: &str,
    file: &str,
    mut invoke: impl FnMut(&str, &[&str]) -> io::Result<()>,
) -> io::Result<()> {
    if os == "windows" {
        let task = r"C:\Windows\System32\schtasks.exe";
        invoke(task, &["/End", "/TN", ID])?;
        invoke(task, &["/Delete", "/TN", ID, "/F"])
    } else if os == "macos" {
        invoke("/bin/launchctl", &["bootout", "system", file])?;
        fs::remove_file(file)
    } else {
        invoke(
            "/usr/bin/systemctl",
            &["disable", "--now", "bifrost-vpn.service"],
        )?;
        fs::remove_file(file)?;
        invoke("/usr/bin/systemctl", &["daemon-reload"])
    }
}
pub async fn service(action: &str) -> io::Result<String> {
    let dir = root().join("vpn");
    match action {
        "setup" => return launcher::setup().await,
        "dashboard" => return control::manager::url(&dir),
        "run" => return control::manager::run(&dir, true).await,
        "install" => install(&root())?,
        "remove" => {
            unregister(std::env::consts::OS, registration_path(), invoke)?;
            access::revoke(&root())?;
        }
        _ => return Err(invalid("Unknown service action")),
    }
    Ok("Service updated. Existing profiles are retained.".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn registration_lifecycle_in_temporary_directory() {
        let tmp = tempfile::tempdir().unwrap();
        let src = tmp.path().join("source");
        fs::write(&src, b"fixture binary").unwrap();
        stage(tmp.path(), &src).unwrap();
        let target = tmp.path().join(if cfg!(windows) {
            "bifrost.exe"
        } else {
            "bifrost"
        });
        assert_eq!(fs::read(&target).unwrap(), b"fixture binary");
        fs::remove_file(&src).unwrap();
        assert!(stage(tmp.path(), &src).is_err());
        assert_eq!(fs::read(&target).unwrap(), b"fixture binary");
        for os in ["linux", "macos", "windows"] {
            let cfg = tmp.path().join(os);
            let file = cfg.to_str().unwrap();
            let mut calls = vec![];
            let mut run = |program: &str, args: &[&str]| {
                calls.push(format!("{} {}", program, args.join(" ")));
                Ok(())
            };
            register(os, file, &mut run).unwrap();
            if os == "windows" {
                assert!(!cfg.exists());
            } else {
                let content = fs::read_to_string(&cfg).unwrap();
                assert_eq!(
                    content,
                    if os == "macos" {
                        plist()
                    } else {
                        unit().to_string()
                    }
                );
                assert!(register(os, file, &mut run).is_err());
                assert_eq!(fs::read_to_string(&cfg).unwrap(), content);
            }
            unregister(os, file, &mut run).unwrap();
            assert!(!cfg.exists());
            match os {
                "linux" => assert_eq!(
                    calls,
                    [
                        "/usr/bin/systemctl daemon-reload",
                        "/usr/bin/systemctl enable --now bifrost-vpn.service",
                        "/usr/bin/systemctl disable --now bifrost-vpn.service",
                        "/usr/bin/systemctl daemon-reload"
                    ]
                ),
                "macos" => assert_eq!(
                    calls,
                    [
                        format!("/bin/launchctl bootstrap system {file}"),
                        format!("/bin/launchctl bootout system {file}")
                    ]
                ),
                _ => {
                    assert_eq!(calls.len(), 4);
                    assert!(calls[0].contains("/SC ONSTART /RU SYSTEM"));
                    assert!(calls[0]
                        .ends_with(r#""C:\Program Files\BifrostVPN\bifrost.exe" vpn service run"#));
                    for (command, action) in
                        calls.iter().zip(["/Create", "/Run", "/End", "/Delete"])
                    {
                        assert!(command.contains(&format!("{action} /TN {ID}")));
                    }
                }
            }
        }
    }
    #[tokio::test]
    async fn unsupported_actions_never_install_services() {
        assert!(service("unknown").await.is_err());
        assert!(Path::new(registration_path()).is_absolute() || cfg!(windows));
        let temp = tempfile::tempdir().unwrap();
        assert!(install(temp.path().join("source/missing").as_path()).is_err());
        let invalid = temp.path().join("file");
        fs::write(&invalid, b"invalid").unwrap();
        assert!(install(&invalid).is_err());
        #[cfg(unix)]
        {
            assert!(invoke("/usr/bin/false", &[]).is_err());
            invoke("/usr/bin/true", &[]).unwrap();
        }
    }
    #[test]
    fn service_templates() {
        assert!(root().is_absolute());
        assert!(unit().contains("vpn service run"));
        assert!(plist().contains(ID));
        assert!(plist().contains("<string>run</string>"));
        assert!(invoke("/missing-program-bifrost-test", &[]).is_err());
    }
}
