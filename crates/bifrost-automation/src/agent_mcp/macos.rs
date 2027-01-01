use std::fs::{self, File};
use std::io::{self, Read};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};

fn bundled(path: &Path) -> bool {
    path.ends_with("Bifrost.app/Contents/Resources/resources/bin/bifrost")
}

fn helper(home: &Path) -> PathBuf {
    home.join(".local/share/bifrost/mcp")
        .join(env!("CARGO_PKG_VERSION"))
        .join("bifrost")
}

// Never run an arbitrary PATH hit to probe its version. Only accept an
// executable byte-for-byte identical to the CLI making the registration.
fn matches_cli(source: &Path, path: &Path) -> io::Result<bool> {
    let meta = path.symlink_metadata()?;
    let original = source.metadata()?;
    if !meta.is_file()
        || meta.mode() & 0o111 == 0
        || meta.mode() & 0o022 != 0
        || meta.len() != original.len()
        || meta.ino() == original.ino() && meta.dev() == original.dev()
        || path
            .canonicalize()?
            .ancestors()
            .any(|p| p.extension().is_some_and(|ext| ext == "app"))
    {
        return Ok(false);
    }
    let mut a = File::open(source)?;
    let mut b = File::open(path)?;
    let mut left = vec![0; 64 * 1024];
    let mut right = vec![0; left.len()];
    loop {
        let n = a.read(&mut left)?;
        if n == 0 {
            return Ok(true);
        }
        b.read_exact(&mut right[..n])?;
        if left[..n] != right[..n] {
            return Ok(false);
        }
    }
}

pub(super) fn registration_path(source: PathBuf, home: &Path) -> PathBuf {
    if !bundled(&source) {
        return source;
    }
    [
        home.join(".local/bin/bifrost"),
        home.join(".bifrost/bin/bifrost"),
    ]
    .into_iter()
    .find(|path| matches_cli(&source, path).unwrap_or(false))
    .unwrap_or_else(|| helper(home))
}

pub(super) fn prepare_helper(source: &Path, home: &Path, command: &Path) -> io::Result<()> {
    if !bundled(source) || command != helper(home) {
        return Ok(());
    }
    let dir = command.parent().unwrap();
    fs::create_dir_all(home)?;
    let mut parent = home.canonicalize()?;
    for part in dir.strip_prefix(home).unwrap() {
        parent.push(part);
        match fs::create_dir(&parent) {
            Err(e) if e.kind() != io::ErrorKind::AlreadyExists => return Err(e),
            _ => {}
        }
        if parent.is_symlink() || !parent.is_dir() {
            return Err(io::Error::other("unsafe MCP helper directory"));
        }
    }
    if !command.try_exists()? {
        let mut temp = tempfile::NamedTempFile::new_in(&parent)?;
        io::copy(&mut File::open(source)?, &mut temp)?;
        temp.as_file()
            .set_permissions(fs::Permissions::from_mode(0o700))?;
        if let Err(e) = temp.persist_noclobber(command) {
            if e.error.kind() != io::ErrorKind::AlreadyExists {
                return Err(e.error);
            }
        }
    }
    if !matches_cli(source, command)? {
        return Err(io::Error::other(
            "MCP helper does not match the bundled Bifrost CLI",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn helper_publication_never_clobbers_a_dangling_link() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path();
        let source = home.join("Bifrost.app/Contents/Resources/resources/bin/bifrost");
        fs::create_dir_all(source.parent().unwrap()).unwrap();
        fs::write(&source, "original").unwrap();
        let command = helper(home);
        let destination = home.join("outside");
        fs::create_dir_all(command.parent().unwrap()).unwrap();
        // The existence probe sees no file, but atomic publication must still
        // reject the occupied directory entry, just like a concurrent writer.
        std::os::unix::fs::symlink(&destination, &command).unwrap();
        assert!(prepare_helper(&source, home, &command).is_err());
        assert_eq!(fs::read_link(&command).unwrap(), destination);
        assert!(!destination.exists());
        assert_eq!(fs::read_dir(command.parent().unwrap()).unwrap().count(), 1);
    }

    #[test]
    fn registration_uses_identical_standalone_or_private_versioned_copy() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path();
        let source = home.join("Bifrost.app/Contents/Resources/resources/bin/bifrost");
        let bin = home.join(".local/bin/bifrost");
        fs::create_dir_all(bin.parent().unwrap()).unwrap();
        fs::create_dir_all(source.parent().unwrap()).unwrap();
        fs::write(&source, "original").unwrap();
        fs::write(&bin, "impostor").unwrap();
        fs::set_permissions(&bin, fs::Permissions::from_mode(0o755)).unwrap();
        let command = registration_path(source.clone(), home);
        assert_eq!(command, helper(home));
        assert!(!command.exists());
        for _ in 0..2 {
            prepare_helper(&source, home, &command).unwrap();
        }
        assert_eq!(fs::read(&command).unwrap(), b"original");
        fs::write(&command, "modified").unwrap();
        assert!(prepare_helper(&source, home, &command).is_err());
        assert_eq!(fs::read(&command).unwrap(), b"modified");
        fs::write(&bin, "original").unwrap();
        assert_eq!(registration_path(source.clone(), home), bin);
        fs::remove_file(&bin).unwrap();
        std::os::unix::fs::symlink(&source, &bin).unwrap();
        assert_eq!(registration_path(source.clone(), home), command);
        prepare_helper(&source, home, &bin).unwrap();
        let other = home.join("other");
        fs::create_dir(&other).unwrap();
        std::os::unix::fs::symlink(home, other.join(".local")).unwrap();
        assert!(prepare_helper(&source, &other, &helper(&other)).is_err());
        assert_eq!(registration_path(bin.clone(), home), bin);
    }
}
