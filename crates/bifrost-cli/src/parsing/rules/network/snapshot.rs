//! Untrusted list data only. Never store the source URL, headers or rules.
use super::{Entries, LIMIT};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use ring::digest::{digest, SHA256};
use std::{
    fs::{self, File},
    io::{self, Read, Write},
    path::{Path, PathBuf},
};

pub(super) struct Snapshot(PathBuf);

impl Snapshot {
    pub(super) fn new(dir: &Path, name: &str, url: &str) -> Self {
        let key = digest(&SHA256, format!("v1\0{name}\0{url}").as_bytes());
        let filename = URL_SAFE_NO_PAD.encode(key);
        Self(dir.join("route-sets").join(format!("{filename}.set")))
    }

    pub(super) fn load(&self) -> Option<Entries> {
        let mut bytes = Vec::new();
        let mut file = File::open(&self.0).ok()?.take((LIMIT + 33) as u64);
        file.read_to_end(&mut bytes).ok()?;
        let (expected, data) = bytes.split_at_checked(32)?;
        if data.len() > LIMIT || digest(&SHA256, data).as_ref() != expected {
            return None;
        }
        Entries::parse(std::str::from_utf8(data).ok()?)
    }

    pub(super) fn save(&self, data: &[u8]) -> io::Result<()> {
        let dir = self.0.parent().expect("route-sets directory");
        fs::create_dir_all(dir)?;
        let mut temp = tempfile::NamedTempFile::new_in(dir)?;
        temp.write_all(digest(&SHA256, data).as_ref())?;
        temp.write_all(data)?;
        temp.as_file().sync_all()?;
        temp.persist(&self.0)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snapshot_requires_same_name_source_complete_digest_and_valid_list() {
        let temp = tempfile::tempdir().unwrap();
        let key = |name, url| Snapshot::new(temp.path(), name, url);
        let snapshot = key("geo", "https://example.test/list?token=private");
        assert!(snapshot.load().is_none());
        snapshot.save(b".one.test").unwrap();
        assert!(snapshot.load().unwrap().contains("one.test"));
        assert!(key("other", "https://example.test/list?token=private")
            .load()
            .is_none());
        assert!(key("geo", "https://example.test/list").load().is_none());
        snapshot.save(b"two.test").unwrap();
        assert!(!snapshot.load().unwrap().contains("one.test"));
        let mut data = fs::read(&snapshot.0).unwrap();
        assert!(!data.windows(7).any(|w| w == b"private"));
        data[32] ^= 1;
        fs::write(&snapshot.0, &data).unwrap();
        assert!(snapshot.load().is_none());
        fs::write(&snapshot.0, &data[..15]).unwrap();
        assert!(snapshot.load().is_none());
        for invalid in [
            &b"bad proxy://example.test"[..],
            &[0xff],
            &vec![0; LIMIT + 1],
        ] {
            snapshot.save(invalid).unwrap();
            assert!(snapshot.load().is_none());
        }
    }
}
