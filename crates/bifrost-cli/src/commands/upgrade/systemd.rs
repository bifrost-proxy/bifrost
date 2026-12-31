//! Opt-in Linux service installs. The privileged endpoint owns release selection,
//! verification, activation, progress and rollback even if this client goes away.
use super::*;
use std::os::unix::net::UnixStream;

pub(super) fn managed(target: Option<&str>, local_assets: bool) -> Result<bool, BifrostError> {
    request(
        cfg!(target_os = "linux"),
        Path::new("/opt/bifrost"),
        Path::new("/run/bifrost-upgrade.sock"),
        target,
        local_assets,
    )
}

fn active(root: &Path, exe: &Path) -> Result<bool, BifrostError> {
    let current = fs::canonicalize(root.join("current/bifrost"));
    if current.as_deref().ok() == Some(exe) {
        return Ok(true);
    }
    if exe.starts_with(root.join("releases")) {
        return Err(BifrostError::Config(
            "Inactive Bifrost release. Check the current symlink and retry from current/bifrost"
                .into(),
        ));
    }
    Ok(false)
}

fn request(
    enabled: bool,
    root: &Path,
    socket: &Path,
    target: Option<&str>,
    local_assets: bool,
) -> Result<bool, BifrostError> {
    if !enabled || !root.join("managed-upgrade.json").is_file() {
        return Ok(false);
    }
    if !active(root, &env::current_exe()?)? {
        return Ok(false);
    }
    if local_assets {
        return Err(BifrostError::Config(
            "Managed systemd installations only accept official stable releases".into(),
        ));
    }
    let version = target.unwrap_or("latest");
    if version.is_empty() || version.len() > 64 || version.contains(['\r', '\n']) {
        return Err(BifrostError::Config(
            "Invalid managed upgrade request".into(),
        ));
    }
    let mut stream = UnixStream::connect(socket).map_err(|e| BifrostError::Config(format!(
        "Cannot contact bifrost-upgrade.socket ({e}). Ask the service owner to check its installation"
    )))?;
    stream.set_read_timeout(Some(Duration::from_secs(1800)))?;
    writeln!(stream, "{version}")?;
    stream.shutdown(std::net::Shutdown::Write)?;
    println!("Checking the official release with the Bifrost systemd updater…");
    let mut reply = String::new();
    stream.take(4097).read_to_string(&mut reply)?;
    if reply.len() > 4096 || !reply.ends_with('\n') || reply.lines().count() != 1 {
        return Err(BifrostError::Config(
            "Invalid or incomplete reply from the Bifrost systemd updater".into(),
        ));
    }
    match reply.trim().strip_prefix("OK ") {
        Some(message) => {
            println!("{message}");
            Ok(true)
        }
        None => Err(BifrostError::Config(reply.trim().to_owned())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::{fs::symlink, net::UnixListener};

    #[test]
    fn managed_request_is_bound_to_the_running_installation() {
        assert!(!managed(None, false).unwrap());
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        fs::create_dir(root.join("current")).unwrap();
        let current = root.join("current/bifrost");
        let socket = temp.path().join("socket");
        let exe = env::current_exe().unwrap();
        let call = |v, local| request(true, root, &socket, v, local);
        assert!(!call(None, false).unwrap());
        fs::write(root.join("managed-upgrade.json"), "{}").unwrap();
        assert!(!call(None, false).unwrap());
        assert!(active(root, &root.join("releases/v1.0.0/bifrost")).is_err());
        symlink(&exe, &current).unwrap();
        assert!(!request(false, root, &socket, None, false).unwrap());
        assert!(call(None, true).is_err());
        assert!(call(Some("2.0.1\nlatest"), false).is_err());
        assert!(call(None, false)
            .unwrap_err()
            .to_string()
            .contains("bifrost-upgrade.socket"));
        let listener = UnixListener::bind(&socket).unwrap();
        for (pin, reply, ok) in [
            (None, "OK already current\n", true),
            (Some("2.0.1"), "OK upgraded\n", true),
            (None, "ERROR rolled back\n", false),
            (None, "", false),
            (None, "OK truncated", false),
            (None, "OK active\nERROR failed\n", false),
        ] {
            thread::scope(|scope| {
                let child = scope.spawn(|| {
                    let (mut peer, _) = listener.accept().unwrap();
                    let mut frame = String::new();
                    peer.read_to_string(&mut frame).unwrap();
                    assert_eq!(frame, format!("{}\n", pin.unwrap_or("latest")));
                    peer.write_all(reply.as_bytes()).unwrap();
                });
                assert_eq!(call(pin, false).is_ok(), ok);
                child.join().unwrap();
            });
        }
    }
}
