//! Root policy for strict outbound proxy connections, not downstream mTLS.
use rustls::RootCertStore;
use std::sync::Arc;

fn public_roots() -> RootCertStore {
    RootCertStore::from_iter(webpki_roots::TLS_SERVER_ROOTS.iter().cloned())
}

#[cfg(not(target_os = "linux"))]
pub(crate) fn upstream_roots() -> Arc<RootCertStore> {
    Arc::new(public_roots())
}

#[cfg(target_os = "linux")]
pub(crate) use linux::upstream_roots;

#[cfg(target_os = "linux")]
mod linux {
    use super::*;
    use rustls::pki_types::{pem::PemObject, CertificateDer};
    use std::path::{Path, PathBuf};
    use std::sync::Mutex;

    struct Snapshot {
        native: Arc<[Vec<u8>]>,
        path: PathBuf,
        store: Arc<RootCertStore>,
    }

    pub(crate) fn upstream_roots() -> Arc<RootCertStore> {
        static CACHE: Mutex<Option<Snapshot>> = Mutex::new(None);
        let native = bifrost_core::native_certificates_der();
        let path = bifrost_storage::data_dir().join("certs/ca.crt");
        let mut cached = CACHE.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(previous) = cached.as_ref() {
            if Arc::ptr_eq(&native, &previous.native) && path == previous.path {
                return previous.store.clone();
            }
        }
        let store = Arc::new(build(&native, &path));
        *cached = Some(Snapshot {
            native,
            path,
            store: store.clone(),
        });
        store
    }

    fn build(native: &[Vec<u8>], path: &Path) -> RootCertStore {
        // Keep the existing public roots, including on minimal images. A
        // cli-proxy environment can contain this instance's downstream CA:
        // never import it as an upstream issuer, even via SSL_CERT_FILE.
        let mut store = public_roots();
        let downstream = match std::fs::read(path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Ok(bytes) => match CertificateDer::from_pem_slice(&bytes) {
                Ok(der) => Some(der),
                Err(_) => return store,
            },
            Err(_) => return store,
        };
        store.add_parsable_certificates(
            native
                .iter()
                .map(|bytes| CertificateDer::from(bytes.as_slice()))
                .filter(|cert| Some(cert) != downstream.as_ref()),
        );
        store
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use rustls::client::{danger::ServerCertVerifier, WebPkiServerVerifier};
        use rustls::pki_types::{ServerName, UnixTime};

        #[test]
        fn native_private_ca_works_without_trusting_the_interception_ca() {
            crate::ensure_crypto_provider();
            let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
            std::fs::create_dir(&dir).unwrap();
            let path = dir.join("ca.crt");
            let local = Arc::new(bifrost_tls::generate_root_ca().unwrap());
            let private = Arc::new(bifrost_tls::generate_root_ca().unwrap());
            let native = vec![
                local.certificate_der().unwrap().to_vec(),
                private.certificate_der().unwrap().to_vec(),
                vec![0],
            ];
            let n = public_roots().len();
            assert_eq!(build(&[], &path).len(), n);
            assert_eq!(build(&native, &dir).len(), n);
            std::fs::write(&path, b"broken").unwrap();
            assert_eq!(build(&native, &path).len(), n);
            std::fs::write(&path, local.certificate_pem()).unwrap();
            let store = build(&native, &path);
            std::fs::remove_file(&path).unwrap();
            std::fs::remove_dir(&dir).unwrap();
            assert_eq!(store.len(), n + 1);
            let verifier = WebPkiServerVerifier::builder_with_provider(
                Arc::new(store),
                bifrost_tls::crypto_provider(),
            )
            .build()
            .unwrap();
            let verify = |ca, name: &'static str| {
                let key = bifrost_tls::DynamicCertGenerator::new(ca)
                    .generate_for_domain("service.test")
                    .unwrap();
                verifier.verify_server_cert(
                    &key.cert[0],
                    &[],
                    &ServerName::try_from(name).unwrap(),
                    &[],
                    UnixTime::now(),
                )
            };
            assert!(verify(private.clone(), "service.test").is_ok());
            assert!(verify(private, "wrong.test").is_err());
            assert!(verify(local, "service.test").is_err());
        }

        // Run the real native loader in a fresh process. Never change the env of
        // the concurrent test runner, or add these certificates to host trust.
        #[test]
        fn cli_bundle_is_filtered_and_cached() {
            const CHILD: &str = "BIFROST_TEST_CA_CHILD";
            if std::env::var_os(CHILD).is_some() {
                let first = upstream_roots();
                assert_eq!(first.len(), public_roots().len() + 1);
                assert!(Arc::ptr_eq(&first, &upstream_roots()));
                bifrost_core::invalidate_native_certificate_cache();
                assert!(!Arc::ptr_eq(&first, &upstream_roots()));
                return;
            }
            let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
            let certs = dir.join("certs");
            std::fs::create_dir_all(&certs).unwrap();
            let local = bifrost_tls::generate_root_ca().unwrap();
            let private = bifrost_tls::generate_root_ca().unwrap();
            std::fs::write(certs.join("ca.crt"), local.certificate_pem()).unwrap();
            let file = dir.join("combined.pem");
            std::fs::write(
                &file,
                format!("{}{}", local.certificate_pem(), private.certificate_pem()),
            )
            .unwrap();
            let result = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "upstream_roots::linux::tests::cli_bundle_is_filtered_and_cached",
                ])
                .env(CHILD, "1")
                .env("BIFROST_DATA_DIR", &dir)
                .env("SSL_CERT_FILE", file)
                .env_remove("SSL_CERT_DIR")
                .output()
                .unwrap();
            std::fs::remove_dir_all(dir).unwrap();
            assert!(
                result.status.success()
                    && String::from_utf8_lossy(&result.stdout).contains("1 passed"),
                "{result:?}"
            );
        }
    }
}
