//! Install a dedicated, machine-owned manager. Never run a user-writable
//! executable or read a user's home directory from a privileged boot job.
use super::*;
use std::{fs, process::Command as Process};
const ID: &str = "io.bifrost.vpn";
const LABEL: &str = "/Library/LaunchDaemons/io.bifrost.vpn.plist";
const UNIT: &str = "/etc/systemd/system/bifrost-vpn.service";
fn root() -> PathBuf {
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
    let target = root.join(if cfg!(windows) {
        "bifrost.exe"
    } else {
        "bifrost"
    });
    let mut tmp = tempfile::NamedTempFile::new_in(root)?;
    fs::copy(std::env::current_exe()?, tmp.path())?;
    tmp.flush()?;
    tmp.persist(target).map_err(|e| e.error)?;
    if cfg!(windows) {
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
    } else if cfg!(target_os = "macos") {
        fs::File::create_new(LABEL)?.write_all(plist().as_bytes())?;
        invoke("/bin/launchctl", &["bootstrap", "system", LABEL])
    } else {
        fs::File::create_new(UNIT)?.write_all(unit().as_bytes())?;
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
fn remove() -> io::Result<()> {
    if cfg!(windows) {
        let task = r"C:\Windows\System32\schtasks.exe";
        invoke(task, &["/End", "/TN", ID])?;
        invoke(task, &["/Delete", "/TN", ID, "/F"])
    } else if cfg!(target_os = "macos") {
        invoke("/bin/launchctl", &["bootout", "system", LABEL])?;
        fs::remove_file(LABEL)
    } else {
        invoke(
            "/usr/bin/systemctl",
            &["disable", "--now", "bifrost-vpn.service"],
        )?;
        fs::remove_file(UNIT)?;
        invoke("/usr/bin/systemctl", &["daemon-reload"])
    }
}
pub async fn service(action: &str) -> io::Result<String> {
    let dir = root().join("vpn");
    match action {
        "dashboard" => return control::manager::url(&dir),
        "run" => return control::manager::run(&dir, true).await,
        "install" => install(&root())?,
        "remove" => remove()?,
        _ => return Err(invalid("Unknown service action")),
    }
    Ok("Service updated. Existing profiles are retained.".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn service_templates() {
        assert!(root().is_absolute());
        assert!(unit().contains("vpn service run"));
        assert!(plist().contains(ID));
        assert!(plist().contains("<string>run</string>"));
        assert!(invoke("/missing-program-bifrost-test", &[]).is_err());
    }
}
