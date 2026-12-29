//! Only the native launcher selects the OS account. The service never
//! opens files in a user's home or accepts a destination from the caller.
use super::*;
const OWNER: &str = "toolbox-owner";

pub(crate) fn endpoint(root: &Path) -> PathBuf {
    root.with_file_name("bifrost-vpn-toolbox.json")
}

fn validate(owner: &str) -> io::Result<()> {
    #[cfg(unix)]
    if owner.parse::<u32>().is_ok_and(|id| id != u32::MAX) {
        return Ok(());
    }
    #[cfg(windows)]
    if owner
        .strip_prefix("S-1-5-")
        .is_some_and(|s| s.split('-').all(|n| n.parse::<u32>().is_ok()))
    {
        return Ok(());
    }
    Err(invalid("Invalid local account"))
}

pub(super) fn account() -> io::Result<String> {
    #[cfg(unix)]
    let output = Process::new("/usr/bin/id").arg("-u").output()?;
    #[cfg(windows)]
    let output = Process::new(r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            "[Security.Principal.WindowsIdentity]::GetCurrent().User.Value",
        ])
        .output()?;
    let user = String::from_utf8_lossy(&output.stdout).trim().to_string();
    validate(&user)?;
    Ok(user)
}

pub(crate) async fn grant(owner: &str) -> io::Result<String> {
    bind(&root(), owner, launcher::ensure()).await
}

async fn bind(
    root: &Path,
    owner: &str,
    ensure: impl std::future::Future<Output = io::Result<String>>,
) -> io::Result<String> {
    validate(owner)?;
    ensure.await?;
    let mut record = tempfile::NamedTempFile::new_in(root)?;
    record.write_all(owner.as_bytes())?;
    record.persist(root.join(OWNER)).map_err(|e| e.error)?;
    renew(&root.join("vpn"))?;
    Ok(String::new())
}

pub(crate) fn renew(dir: &Path) -> io::Result<()> {
    let root = dir
        .parent()
        .ok_or_else(|| invalid("Missing service directory"))?;
    let record = root.join(OWNER);
    if !record.try_exists()? {
        return Ok(());
    }
    let owner = fs::read_to_string(record)?;
    validate(&owner)?;
    // Stage under the private service root, then atomically replace the
    // per-machine grant in its administrator-controlled parent directory.
    let mut file = tempfile::NamedTempFile::new_in(root)?;
    file.write_all(&profile::bytes(&dir.join("manager.json"))?)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::{chown, PermissionsExt};
        file.as_file()
            .set_permissions(fs::Permissions::from_mode(0o400))?;
        chown(file.path(), Some(owner.parse().unwrap()), None)?;
    }
    #[cfg(windows)]
    invoke(
        r"C:\Windows\System32\icacls.exe",
        &[
            file.path()
                .to_str()
                .ok_or_else(|| invalid("Invalid service path"))?,
            "/inheritance:r",
            "/grant:r",
            "*S-1-5-18:F",
            "*S-1-5-32-544:F",
            &format!("*{owner}:R"),
        ],
    )?;
    file.persist(endpoint(root)).map_err(|e| e.error)?;
    Ok(())
}

pub(super) fn revoke(root: &Path) -> io::Result<()> {
    for file in [root.join(OWNER), endpoint(root)] {
        if file.try_exists()? {
            fs::remove_file(file)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn grant_is_scoped_rotated_and_revocable() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("machine");
        let dir = root.join("vpn");
        profile::prepare(&dir).unwrap();
        assert!(execute(
            Command::Pair {
                owner: "../path".into()
            },
            &dir
        )
        .await
        .is_err());
        renew(&dir).unwrap();
        assert!(!endpoint(&root).exists());
        let file = dir.join("manager.json");
        fs::write(&file, "first").unwrap();
        let user = account().unwrap();
        assert!(bind(&root, &user, async { Err(invalid("Offline")) })
            .await
            .is_err());
        assert!(!root.join(OWNER).exists());
        let result = bind(&root, &user, async { Ok("private url".into()) })
            .await
            .unwrap();
        assert!(result.is_empty());
        assert_eq!(fs::read_to_string(endpoint(&root)).unwrap(), "first");
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            assert_eq!(fs::metadata(endpoint(&root)).unwrap().mode() & 0o777, 0o400);
        }
        fs::write(&file, "second").unwrap();
        renew(&dir).unwrap();
        assert_eq!(fs::read_to_string(endpoint(&root)).unwrap(), "second");
        revoke(&root).unwrap();
        renew(&dir).unwrap();
        assert!(!endpoint(&root).exists());
    }
}
