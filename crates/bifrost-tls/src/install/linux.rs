//! Linux CA installation and system-wide TLS bundle status. This deliberately
//! ignores per-process overrides (including the cli-proxy combined bundle).
use super::{BifrostError, CertInstaller, CertStatus, CertSystemInfo, Result};
use rustls::pki_types::{pem::PemObject, CertificateDer};
use std::fs;
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const DEBIAN: &str = "etc/ssl/certs/ca-certificates.crt";
const RHEL: &str = "etc/pki/ca-trust/extracted/pem/tls-ca-bundle.pem";
const ARCH: &str = "etc/ca-certificates/extracted/tls-ca-bundle.pem";
const SUSE: &str = "etc/ssl/ca-bundle.pem";
const NIX: &str = "etc/ssl/certs/ca-bundle.crt";

struct Store<'a> {
    root: &'a Path,
    anchor: Option<PathBuf>,
    bundles: &'static [&'static str],
    refresh: &'static str,
}

impl<'a> Store<'a> {
    fn detect(root: &'a Path) -> Self {
        let os = fs::read_to_string(root.join("etc/os-release"))
            .or_else(|_| fs::read_to_string(root.join("usr/lib/os-release")))
            .unwrap_or_default();
        let field = |key: &str| {
            os.lines()
                .find_map(|line| line.strip_prefix(key))
                .unwrap_or("")
                .trim()
                .trim_matches(['"', '\''])
        };
        let family = std::iter::once(field("ID="))
            .chain(field("ID_LIKE=").split_whitespace())
            .find_map(|id| match id {
                "debian" | "ubuntu" | "alpine" | "linuxmint" | "raspbian" => Some(DEBIAN),
                "rhel" | "centos" | "rocky" | "almalinux" | "fedora" | "ol" | "amzn" => Some(RHEL),
                "arch" | "manjaro" => Some(ARCH),
                "suse" | "sles" | "sled" | "opensuse" | "opensuse-leap" | "opensuse-tumbleweed" => {
                    Some(SUSE)
                }
                "nixos" => Some(NIX),
                _ => None,
            });
        // Select a single family; never union unrelated/stale exports.
        let (dir, bundles, refresh): (_, &'static [&'static str], _) = match family {
            Some(DEBIAN) => (
                Some("usr/local/share/ca-certificates"),
                &[DEBIAN, "etc/ssl/cert.pem"],
                "update-ca-certificates",
            ),
            Some(RHEL) => (
                Some("etc/pki/ca-trust/source/anchors"),
                &[RHEL, "etc/pki/tls/certs/ca-bundle.crt"],
                "update-ca-trust",
            ),
            Some(ARCH) => (
                Some("etc/ca-certificates/trust-source/anchors"),
                &[ARCH, DEBIAN],
                "update-ca-trust",
            ),
            Some(SUSE) => (
                Some("etc/pki/trust/anchors"),
                &[SUSE, "var/lib/ca-certificates/ca-bundle.pem"],
                "update-ca-certificates",
            ),
            Some(NIX) => (None, &[NIX, DEBIAN], ""),
            _ => (
                None,
                &[DEBIAN, RHEL, ARCH, SUSE, NIX, "etc/ssl/cert.pem"],
                "",
            ),
        };
        let anchor = dir
            .filter(|_| !root.join("run/ostree-booted").exists())
            .map(|d| root.join(d).join("bifrost-ca.crt"));
        Self {
            root,
            anchor,
            bundles,
            refresh,
        }
    }

    fn instructions(&self, cert: &Path) -> String {
        match &self.anchor {
            Some(dest) => format!("Copy the public certificate {} to {} as root (mode 0644), then run {}{} and check 'bifrost ca info'.",
                cert.display(), dest.display(), self.refresh, if self.refresh_arg().is_some() { " extract" } else { "" }),
            None => format!("Use the system administrator's trust configuration to install {} (on NixOS, security.pki.certificateFiles). For immutable images, add it at build time. Check 'bifrost ca info' afterwards.", cert.display()),
        }
    }
    fn refresh_arg(&self) -> Option<&'static str> {
        (self.refresh == "update-ca-trust").then_some("extract")
    }

    fn status(&self, der: &[u8]) -> Result<CertSystemInfo> {
        // The local anchor is an input, not proof that clients trust the CA.
        // A manual import may use any name, so consult the generated bundle first.
        for candidate in self.bundles {
            let path = self.root.join(candidate);
            let Some(bytes) = read_optional(&path)? else {
                continue;
            };
            let mut found = false;
            for cert in CertificateDer::pem_slice_iter(&bytes) {
                let cert =
                    cert.map_err(|_| BifrostError::Tls("Invalid system CA bundle PEM".into()))?;
                found = true;
                if cert.as_ref() == der {
                    return Ok(info(
                        CertStatus::InstalledAndTrusted,
                        Some(path),
                        Some(true),
                    ));
                }
            }
            if !found {
                return Err(BifrostError::Tls(
                    "System CA bundle contains no certificates".into(),
                ));
            }
            break;
        }
        if let Some(path) = &self.anchor {
            if let Some(bytes) = read_optional(path)? {
                let same = parse_ca(&bytes)?.as_ref() == der;
                let status = if same {
                    CertStatus::InstalledNotTrusted
                } else {
                    CertStatus::NotInstalled
                };
                return Ok(info(status, Some(path.clone()), Some(same)));
            }
        }
        Ok(info(CertStatus::NotInstalled, None, None))
    }

    fn tool(&self, name: &str) -> Result<PathBuf> {
        ["usr/sbin", "usr/bin", "sbin", "bin"].iter().map(|dir| self.root.join(dir).join(name))
            .find(|path| path.is_file())
            .ok_or_else(|| BifrostError::Config(format!("Missing {name}; install the appropriate system tools (including ca-certificates), or install the CA manually")))
    }

    fn install(&self, cert: &Path) -> Result<()> {
        let bytes = read_optional(cert)?
            .ok_or_else(|| BifrostError::NotFound("CA certificate file not found".into()))?;
        let der = parse_ca(&bytes)?;
        let dest = self
            .anchor
            .as_ref()
            .ok_or_else(|| BifrostError::Config(self.instructions(cert)))?;
        let update = self.tool(self.refresh)?;
        let install = self.tool("install")?;
        let id = Command::new(self.tool("id")?).arg("-u").output()?;
        if !id.status.success() {
            return Err(BifrostError::Config(
                "Cannot determine effective user ID".into(),
            ));
        }
        let sudo = if id.stdout.trim_ascii() == b"0" {
            None
        } else {
            Some(self.tool("sudo")?)
        };
        let command = |tool: &Path| match &sudo {
            Some(sudo) => {
                let mut cmd = Command::new(sudo);
                cmd.arg("--").arg(tool);
                cmd
            }
            None => Command::new(tool),
        };
        // Pass only the inspected bytes, never a caller-controlled path to a
        // privileged file reader. No shell, caller PATH or private key.
        let mut copy = command(&install)
            .args(["-D", "-m", "0644", "/dev/stdin"])
            .arg(dest)
            .stdin(Stdio::piped())
            .spawn()?;
        let written = copy.stdin.take().expect("piped stdin").write_all(&bytes);
        let copied = copy.wait()?;
        written?;
        if !copied.success() {
            return Err(BifrostError::Tls(format!(
                "Cannot install CA at {}; check permissions or read-only filesystem",
                dest.display()
            )));
        }
        let mut refresh = command(&update);
        if let Some(arg) = self.refresh_arg() {
            refresh.arg(arg);
        }
        if !refresh.status()?.success() {
            return Err(BifrostError::Tls(format!(
                "CA copied but {} failed; inspect {} and refresh system trust",
                self.refresh,
                dest.display()
            )));
        }
        bifrost_core::invalidate_native_certificate_cache();
        if !self.status(&der)?.status.is_trusted() {
            return Err(BifrostError::Tls("CA copied but not found in the refreshed system TLS bundle; check local trust policy".into()));
        }
        Ok(())
    }
}

fn read_optional(path: &Path) -> Result<Option<Vec<u8>>> {
    match fs::read(path) {
        Ok(data) => Ok(Some(data)),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

fn parse_ca(bytes: &[u8]) -> Result<CertificateDer<'static>> {
    let invalid = || BifrostError::Tls("Expected a single CA certificate in PEM format".into());
    let pem = bytes.trim_ascii();
    if !pem.starts_with(b"-----BEGIN CERTIFICATE-----")
        || !pem.ends_with(b"-----END CERTIFICATE-----")
        || pem.windows(11).filter(|w| *w == b"-----BEGIN ").count() != 1
    {
        return Err(invalid());
    }
    let der = CertificateDer::from_pem_slice(pem).map_err(|_| invalid())?;
    let (rest, cert) = x509_parser::parse_x509_certificate(&der).map_err(|_| invalid())?;
    if !rest.is_empty() || !cert.is_ca() {
        return Err(invalid());
    }
    Ok(der)
}

fn info(
    status: CertStatus,
    path: Option<PathBuf>,
    fingerprint_match: Option<bool>,
) -> CertSystemInfo {
    CertSystemInfo {
        status,
        keychain_location: path.as_ref().map(|_| "System CA Store".into()),
        system_cert_path: path,
        fingerprint_match,
    }
}

impl CertInstaller {
    pub(super) fn get_detailed_status_linux(&self) -> Result<CertSystemInfo> {
        let Some(bytes) = read_optional(&self.cert_path)? else {
            return Ok(info(CertStatus::NotInstalled, None, None));
        };
        Store::detect(Path::new("/")).status(&parse_ca(&bytes)?)
    }

    pub(super) fn linux_instructions(&self) -> String {
        Store::detect(Path::new("/")).instructions(&self.cert_path)
    }

    pub(super) fn install_linux(&self) -> Result<()> {
        Store::detect(Path::new("/")).install(&self.cert_path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::generate_root_ca;
    use std::os::unix::fs::{symlink, PermissionsExt};
    use tempfile::tempdir;

    fn put(path: &Path, content: impl AsRef<[u8]>) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }

    fn stub(path: &Path, body: &str) {
        put(path, format!("#!/bin/sh\nset -eu\n{body}\n"));
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }

    #[test]
    fn exact_der_in_the_effective_bundle_not_name_or_symlink() {
        let dir = tempdir().unwrap();
        let root = dir.path();
        put(&root.join("etc/os-release"), "ID=ubuntu");
        let store = Store::detect(root);
        let current = generate_root_ca().unwrap();
        let old = generate_root_ca().unwrap();
        let der = current.certificate_der().unwrap();
        let status = || store.status(&der).unwrap();
        let anchor = store.anchor.as_ref().unwrap();
        assert_eq!(status().status, CertStatus::NotInstalled);
        put(anchor, old.certificate_pem());
        put(
            &root.join(DEBIAN),
            format!("# Bifrost CA\n{}", old.certificate_pem()),
        );
        symlink(anchor, root.join("etc/ssl/certs/bifrost-ca.pem")).unwrap();
        assert_eq!(status().fingerprint_match, Some(false));
        assert_eq!(status().status, CertStatus::NotInstalled);
        put(anchor, current.certificate_pem());
        put(&root.join("etc/ssl/cert.pem"), current.certificate_pem());
        assert_eq!(status().status, CertStatus::InstalledNotTrusted);
        fs::remove_file(anchor).unwrap();
        put(
            &root.join(DEBIAN),
            format!(
                "{}\n{}",
                old.certificate_pem(),
                current.certificate_pem().replace('\n', "\r\n")
            ),
        );
        assert_eq!(status().fingerprint_match, Some(true));
        assert_eq!(status().status, CertStatus::InstalledAndTrusted);
        assert_eq!(status().system_cert_path, Some(root.join(DEBIAN)));
        put(&root.join(DEBIAN), "not a bundle");
        assert!(store.status(&der).is_err());
        put(
            &root.join(DEBIAN),
            "-----BEGIN CERTIFICATE-----\n#\n-----END CERTIFICATE-----\n",
        );
        assert!(store.status(&der).is_err());
        assert!(read_optional(root).is_err());
    }

    #[test]
    fn public_status_and_validation_are_consistent() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("ca.crt");
        let installer = CertInstaller::new(&path);
        assert_eq!(installer.check_status().unwrap(), CertStatus::NotInstalled);
        put(&path, "not pem");
        assert!(installer.check_status().is_err());
        let ca = generate_root_ca().unwrap();
        let pem = ca.certificate_pem();
        assert!(parse_ca(format!("{pem}{pem}").as_bytes()).is_err());
        assert!(
            parse_ca(b"-----BEGIN CERTIFICATE-----\nAA==\n-----END CERTIFICATE-----\n").is_err()
        );
        let leaf = rcgen::generate_simple_self_signed(vec!["example.test".into()]).unwrap();
        assert!(parse_ca(leaf.cert.pem().as_bytes()).is_err());
        put(&path, pem);
        assert_eq!(installer.check_status().unwrap(), CertStatus::NotInstalled);
        assert_eq!(
            installer.get_detailed_status().unwrap().status,
            CertStatus::NotInstalled
        );
    }

    #[test]
    fn distro_install_matrix_validates_actual_output_without_host_mutation() {
        let ca = generate_root_ca().unwrap();
        let pem = ca.certificate_pem();
        for (os, dir, export, tool, args, uid) in [
            (
                "ID=debian",
                "usr/local/share/ca-certificates",
                DEBIAN,
                "update-ca-certificates",
                "",
                "0",
            ),
            (
                "ID=alpine",
                "usr/local/share/ca-certificates",
                "etc/ssl/cert.pem",
                "update-ca-certificates",
                "",
                "0",
            ),
            (
                "ID=rocky",
                "etc/pki/ca-trust/source/anchors",
                RHEL,
                "update-ca-trust",
                "extract",
                "1000",
            ),
            (
                "ID=custom\nID_LIKE=\"rhel fedora\"",
                "etc/pki/ca-trust/source/anchors",
                "etc/pki/tls/certs/ca-bundle.crt",
                "update-ca-trust",
                "extract",
                "0",
            ),
            (
                "ID=arch",
                "etc/ca-certificates/trust-source/anchors",
                ARCH,
                "update-ca-trust",
                "extract",
                "0",
            ),
            (
                "ID=opensuse-tumbleweed",
                "etc/pki/trust/anchors",
                SUSE,
                "update-ca-certificates",
                "",
                "1000",
            ),
        ] {
            let tmp = tempdir().unwrap();
            let root = tmp.path();
            put(&root.join("usr/lib/os-release"), os);
            let cert = root.join("with spaces/ca.crt");
            put(&cert, pem);
            let store = Store::detect(root);
            let dest = root.join(dir).join("bifrost-ca.crt");
            assert_eq!(store.anchor.as_ref(), Some(&dest));
            assert!(store.instructions(&cert).contains(dir));
            assert!(store.instructions(&cert).contains(tool));
            let bin = root.join("usr/bin");
            stub(&bin.join("id"), &format!("echo {uid}"));
            if uid != "0" {
                stub(&bin.join("sudo"), r#"test "$1" = "--"; shift; exec "$@""#);
            }
            let exported = root.join(export);
            fs::create_dir_all(exported.parent().unwrap()).unwrap();
            stub(
                &bin.join(tool),
                &format!(
                    r#"test "$*" = "{args}"; cp '{}' '{}'"#,
                    dest.display(),
                    exported.display()
                ),
            );
            stub(&bin.join("install"), r#"exec install "$@""#);
            store.install(&cert).unwrap();
            assert_eq!(fs::read_to_string(dest).unwrap(), pem);
            assert_eq!(fs::read_to_string(exported).unwrap(), pem);
        }
    }

    #[test]
    fn non_writable_layouts_still_report_manual_trust() {
        let ca = generate_root_ca().unwrap();
        for (os, bundle) in [
            ("ID=nixos", NIX),
            ("ID=unknown", DEBIAN),
            ("ID=fedora", RHEL),
        ] {
            let tmp = tempdir().unwrap();
            let root = tmp.path();
            put(&root.join("etc/os-release"), os);
            if os == "ID=fedora" {
                put(&root.join("run/ostree-booted"), "");
            }
            let store = Store::detect(root);
            assert!(store.anchor.is_none());
            let path = root.join(bundle);
            put(&path, ca.certificate_pem());
            assert!(store
                .status(&ca.certificate_der().unwrap())
                .unwrap()
                .status
                .is_trusted());
            assert!(store
                .install(&path)
                .unwrap_err()
                .to_string()
                .contains("administrator"));
        }
    }

    #[test]
    fn failed_tools_or_noop_refresh_cannot_report_success() {
        let tmp = tempdir().unwrap();
        let root = tmp.path();
        let cert = root.join("ca.crt");
        put(&cert, generate_root_ca().unwrap().certificate_pem());
        put(&root.join("etc/os-release"), "ID=debian");
        let store = Store::detect(root);
        let error = || store.install(&cert).unwrap_err().to_string();
        assert!(error().contains("update-ca-certificates"));
        let bin = root.join("bin");
        let refresh = bin.join(store.refresh);
        stub(&refresh, "exit 1");
        stub(&bin.join("id"), "exit 1");
        stub(&bin.join("install"), "cat >/dev/null; exit 1");
        assert!(error().contains("effective user"));
        stub(&bin.join("id"), "echo 1001");
        assert!(error().contains("sudo"));
        stub(&bin.join("id"), "echo 0");
        assert!(error().contains("Cannot install"));
        stub(&bin.join("install"), "cat >/dev/null");
        assert!(error().contains("CA copied but update-ca-certificates failed"));
        stub(&refresh, "exit 0");
        assert!(error().contains("not found"));
    }
}
