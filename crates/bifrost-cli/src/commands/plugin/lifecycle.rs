use super::*;
use base64::{engine::general_purpose::STANDARD, Engine};
use bifrost_admin::plugins::{
    self,
    distribution::{Artifact, ReleaseInfo},
};
use ring::{
    rand::SystemRandom,
    signature::{Ed25519KeyPair, KeyPair},
};
use std::{
    fs,
    io::{IsTerminal, Write},
    path::Path,
};

#[derive(Debug, Args)]
pub(super) struct Review {
    /// Confirm expanded permissions and revoke the previous grants.
    #[arg(long)]
    confirm_permissions: bool,
    /// Acknowledge the checked local source, using its current digest from history.
    #[arg(long)]
    replace_digest: Option<String>,
}

impl Review {
    pub(super) fn apply(self, mut request: Value) -> Value {
        request["confirm_permissions"] = json!(self.confirm_permissions);
        request["replace_digest"] = json!(self.replace_digest);
        request
    }
}

#[derive(Debug, Subcommand)]
pub(super) enum Credential {
    /// Replace the owner token and recovery code. Requires the current owner token.
    Rotate,
    /// Replace both secrets with a one-use recovery code read from stdin.
    Recover,
}

fn local_only() -> Result<()> {
    if managed() || std::env::var_os("BIFROST_PLUGIN_AGENT_TOKEN").is_some() {
        return Err(BifrostError::Config("local owner terminal required".into()));
    }
    Ok(())
}

pub(super) fn bootstrap() -> Result<()> {
    local_only()?;
    let dir = bifrost_storage::data_dir();
    fs::create_dir_all(&dir)?;
    println!(
        "{}",
        plugins::bootstrap(&dir).map_err(BifrostError::Config)?
    );
    Ok(())
}

pub(super) fn credential_command(command: Credential) -> Result<()> {
    local_only()?;
    let recover = matches!(command, Credential::Recover);
    let secret = if recover {
        if std::io::stdin().is_terminal() {
            dialoguer::Password::new()
                .with_prompt("Recovery code")
                .interact()
                .map_err(|_| BifrostError::Config("could not read recovery code".into()))?
        } else {
            let mut text = String::new();
            std::io::stdin().take(67).read_to_string(&mut text)?;
            text.trim().to_string()
        }
    } else {
        credential().ok_or_else(|| BifrostError::Config("owner token required".into()))?
    };
    let secrets = plugins::rekey(&bifrost_storage::data_dir(), &secret, recover)
        .map_err(BifrostError::Config)?;
    println!("{secrets}");
    Ok(())
}

#[derive(Debug, Subcommand)]
pub(super) enum Release {
    /// Create a new private Ed25519 signing key outside the package and repository.
    Keygen { key: PathBuf },
    /// Validate and sign a directory into a single JSON artifact.
    Pack {
        directory: PathBuf,
        #[arg(long)]
        key: PathBuf,
        #[arg(long)]
        output: PathBuf,
    },
    /// Publish to a local offline directory (no remote writes).
    Publish {
        artifact: PathBuf,
        registry: PathBuf,
        #[arg(long)]
        publisher: String,
    },
    /// Verify and list entries for an independently trusted public key.
    List {
        registry: PathBuf,
        #[arg(long)]
        publisher: String,
    },
    /// Install an exact release from an offline directory.
    Install {
        registry: PathBuf,
        plugin: String,
        version: String,
        #[arg(long)]
        publisher: String,
        #[command(flatten)]
        review: Review,
    },
}

fn invalid(text: &str) -> BifrostError {
    BifrostError::Config(text.into())
}

fn load(path: &Path, limit: u64) -> Result<Vec<u8>> {
    if !path.symlink_metadata()?.is_file() {
        return Err(invalid("expected a regular file"));
    }
    let mut bytes = Vec::new();
    fs::File::open(path)?
        .take(limit + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit {
        return Err(invalid("release file too large"));
    }
    Ok(bytes)
}

fn read<T: serde::de::DeserializeOwned>(path: &Path) -> Result<T> {
    serde_json::from_slice(&load(path, 1024 * 1024)?).map_err(|_| invalid("invalid release file"))
}

fn write_new(path: &Path, contents: &[u8]) -> Result<()> {
    let mut file = tempfile::NamedTempFile::new_in(path.parent().unwrap_or(Path::new(".")))?;
    file.write_all(contents)?;
    file.as_file().sync_all()?;
    file.persist_noclobber(path).map_err(|e| e.error)?;
    Ok(())
}

fn artifact_path(dir: &Path, entry: &ReleaseInfo) -> Result<PathBuf> {
    if entry.digest.len() != 64 || !entry.digest.bytes().all(|c| c.is_ascii_hexdigit()) {
        return Err(invalid("invalid index digest"));
    }
    Ok(dir.join(format!("{}.json", entry.digest)))
}

fn verify(dir: &Path, entry: &ReleaseInfo, publisher: &str) -> Result<Artifact> {
    let artifact: Artifact = read(&artifact_path(dir, entry)?)?;
    if artifact.inspect(publisher).map_err(BifrostError::Config)? != *entry {
        return Err(invalid("index and signed package differ"));
    }
    Ok(artifact)
}

fn publish(path: &Path, registry: &Path, publisher: &str) -> Result<Value> {
    let artifact: Artifact = read(path)?;
    let info = artifact.inspect(publisher).map_err(BifrostError::Config)?;
    fs::create_dir_all(registry)?;
    let lock = fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(registry.join(".publish.lock"))?;
    fs2::FileExt::lock_exclusive(&lock)?;
    let index = registry.join("index.json");
    let mut entries: Vec<ReleaseInfo> = if index.try_exists()? {
        read(&index)?
    } else {
        vec![]
    };
    if entries
        .iter()
        .any(|e| e.publisher == publisher && e.plugin == info.plugin && e.version == info.version)
    {
        return Err(invalid("version already published"));
    }
    let output = artifact_path(registry, &info)?;
    if output.try_exists()? {
        // Retry after an interrupted index switch.
        verify(registry, &info, publisher)?;
    } else {
        write_new(
            &output,
            &serde_json::to_vec(&artifact).map_err(|_| invalid("invalid artifact"))?,
        )?;
    }
    let result = json!(info);
    entries.push(info);
    let mut staged = tempfile::NamedTempFile::new_in(registry)?;
    serde_json::to_writer(&mut staged, &entries).map_err(|_| invalid("cannot write index"))?;
    if staged.as_file().metadata()?.len() > 1024 * 1024 {
        return Err(invalid("release index full"));
    }
    staged.as_file().sync_all()?;
    staged.persist(index).map_err(|e| e.error)?;
    Ok(result)
}

pub(super) fn release(command: Release, port: u16) -> Result<()> {
    local_only()?;
    let value = match command {
        Release::Keygen { key } => {
            let private = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new())
                .map_err(|_| invalid("cannot generate signing key"))?;
            let pair = Ed25519KeyPair::from_pkcs8(private.as_ref())
                .map_err(|_| invalid("invalid signing key"))?;
            write_new(&key, private.as_ref())?;
            json!({"publisher":STANDARD.encode(pair.public_key())})
        }
        Release::Pack {
            directory,
            key,
            output,
        } => {
            let package = read_package(directory)?;
            let artifact =
                Artifact::sign(package, &load(&key, 4096)?).map_err(BifrostError::Config)?;
            write_new(
                &output,
                &serde_json::to_vec(&artifact).map_err(|_| invalid("invalid artifact"))?,
            )?;
            json!({"ok":true})
        }
        Release::Publish {
            artifact,
            registry,
            publisher,
        } => publish(&artifact, &registry, &publisher)?,
        Release::List {
            registry,
            publisher,
        } => {
            let mut entries: Vec<ReleaseInfo> = read(&registry.join("index.json"))?;
            entries.retain(|e| e.publisher == publisher);
            for entry in &entries {
                verify(&registry, entry, &publisher)?;
            }
            json!(entries)
        }
        Release::Install {
            registry,
            plugin,
            version,
            publisher,
            review,
        } => {
            let entries: Vec<ReleaseInfo> = read(&registry.join("index.json"))?;
            let entry = entries
                .iter()
                .find(|e| e.publisher == publisher && e.plugin == plugin && e.version == version)
                .ok_or_else(|| invalid("release not found for publisher"))?;
            let artifact = verify(&registry, entry, &publisher)?;
            request(
                port,
                &review.apply(json!({"op":"release","artifact":artifact,"publisher":publisher})),
            )
            .map_err(BifrostError::Config)?
        }
    };
    println!("{value}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plugin_registry_rejects_index_retargeting_and_untrusted_paths() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        let key = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new()).unwrap();
        let pair = Ed25519KeyPair::from_pkcs8(key.as_ref()).unwrap();
        let publisher = STANDARD.encode(pair.public_key());
        let package = read_package(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/plugins/studio"),
        )
        .unwrap();
        let artifact = Artifact::sign(package, key.as_ref()).unwrap();
        let file = dir.join("release.json");
        write_new(&file, &serde_json::to_vec(&artifact).unwrap()).unwrap();
        assert!(write_new(&file, b"replacement").is_err());
        let registry = dir.join("index");
        publish(&file, &registry, &publisher).unwrap();
        assert!(publish(&file, &registry, &publisher).is_err());
        let mut index: Vec<ReleaseInfo> = read(&registry.join("index.json")).unwrap();
        let entry = &mut index[0];
        assert!(verify(&registry, entry, &publisher).is_ok());
        assert!(verify(&registry, entry, "different").is_err());
        entry.plugin = "retarget".into();
        assert!(verify(&registry, entry, &publisher).is_err());
        entry.digest = "../private".into();
        assert!(artifact_path(&registry, entry).is_err());
        assert!(load(&file, 4).is_err());
        assert!(load(&registry, 4096).is_err());
    }

    #[test]
    fn plugin_review_defaults_do_not_grant_permissions() {
        let args = PluginArgs::augment_args(clap::Command::new("plugin"))
            .try_get_matches_from(["plugin", "install", "studio"])
            .unwrap();
        let Some(("install", opts)) = args.subcommand() else {
            panic!("install command missing")
        };
        assert!(!opts.get_flag("confirm_permissions"));
        assert!(opts.get_one::<String>("replace_digest").is_none());
    }
}
