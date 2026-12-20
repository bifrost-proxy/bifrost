use crate::ca::CertificateAuthority;
use bifrost_core::error::{BifrostError, Result};
use rcgen::{
    CertificateParams, DnType, ExtendedKeyUsagePurpose, Issuer, KeyPair, KeyUsagePurpose, SanType,
    SerialNumber, PKCS_ECDSA_P256_SHA256,
};
use rustls::crypto::ring::sign::any_supported_type;
use rustls::crypto::CryptoProvider;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use rustls::sign::CertifiedKey;
use std::sync::Arc;
use time::{Duration, OffsetDateTime};

const LEAF_SERIAL_LEN: usize = 20;

fn generate_leaf_serial_number() -> Result<SerialNumber> {
    let secure_random = match CryptoProvider::get_default() {
        Some(provider) => provider.secure_random,
        None => rustls::crypto::ring::default_provider().secure_random,
    };

    loop {
        let mut serial = [0u8; LEAF_SERIAL_LEN];
        secure_random
            .fill(&mut serial)
            .map_err(|_| BifrostError::Tls("Failed to generate certificate serial".to_string()))?;

        // Keep the ASN.1 INTEGER positive without requiring a 21st sign octet.
        serial[0] &= 0x7f;

        // RFC 5280 requires a positive serial. Rejection sampling preserves
        // random distribution across all non-zero values in this 159-bit space.
        if serial.iter().any(|&byte| byte != 0) {
            return Ok(SerialNumber::from_slice(&serial));
        }
    }
}

#[derive(Debug)]
pub struct DynamicCertGenerator {
    ca: Arc<CertificateAuthority>,
    // 预解析并缓存 CA Issuer，避免每次签发 leaf 都重复解析 CA 证书。
    // 如果初始化失败，会自动回退到“每次签发时临时构建 Issuer”的旧逻辑。
    ca_issuer: Option<Issuer<'static, KeyPair>>,
    // 复用同一把 leaf key，避免每次域名生成都做一次昂贵的 keypair 生成。
    // 如果初始化失败，会自动回退到“每次生成新 keypair”的旧逻辑。
    leaf_keypair_pkcs8_der: Option<Vec<u8>>,
    leaf_signing_key: Option<Arc<dyn rustls::sign::SigningKey>>,
}

impl DynamicCertGenerator {
    pub fn new(ca: Arc<CertificateAuthority>) -> Self {
        let ca_issuer = {
            // rcgen 的 Issuer 需要可拥有的 SigningKey；这里通过序列化再反序列化的方式获得。
            // 失败时回退到旧逻辑（每次签发 leaf 时临时构建 Issuer）。
            let ca_key_der = ca.key_pair.serialize_der();
            let ca_key_pair = KeyPair::try_from(ca_key_der.as_slice()).ok();
            let ca_cert_der = ca.certificate_der().ok();

            ca_key_pair.and_then(|kp| {
                ca_cert_der.and_then(|cert_der| Issuer::from_ca_cert_der(&cert_der, kp).ok())
            })
        };

        let (leaf_keypair_pkcs8_der, leaf_signing_key) =
            match KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256) {
                Ok(key_pair) => {
                    let pkcs8_der = key_pair.serialize_der();
                    let key_der: PrivateKeyDer<'static> =
                        PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(pkcs8_der.clone()));
                    match any_supported_type(&key_der) {
                        Ok(signing_key) => (Some(pkcs8_der), Some(signing_key)),
                        Err(_) => (None, None),
                    }
                }
                Err(_) => (None, None),
            };

        Self {
            ca,
            ca_issuer,
            leaf_keypair_pkcs8_der,
            leaf_signing_key,
        }
    }

    pub fn generate_for_domain(&self, domain: &str) -> Result<CertifiedKey> {
        self.issue(
            domain,
            Duration::days(1),
            Duration::days(90),
            CertificateParams::default(),
        )
    }

    pub fn issue_proxy_identity(
        ca: Arc<CertificateAuthority>,
        domain: &str,
    ) -> Result<CertifiedKey> {
        // A fresh generator gives each rotation a new leaf signing key.
        let params = CertificateParams::default();
        Self::new(ca).issue(domain, Duration::minutes(5), Duration::hours(48), params)
    }

    fn issue(
        &self,
        domain: &str,
        backdate: Duration,
        lifetime: Duration,
        mut params: CertificateParams,
    ) -> Result<CertifiedKey> {
        // Strict clients require the issuing CA key identifier for both
        // listener identities and dynamically issued interception certificates.
        params.use_authority_key_identifier_extension = true;
        params.distinguished_name.push(DnType::CommonName, domain);
        params
            .distinguished_name
            .push(DnType::OrganizationName, "Bifrost Proxy");

        if domain.parse::<std::net::IpAddr>().is_ok() {
            params.subject_alt_names =
                vec![SanType::IpAddress(domain.parse().map_err(|e| {
                    BifrostError::Tls(format!("Invalid IP address: {e}"))
                })?)];
        } else {
            params.subject_alt_names =
                vec![SanType::DnsName(domain.to_string().try_into().map_err(
                    |e| BifrostError::Tls(format!("Invalid DNS name: {e}")),
                )?)];
        }

        params.key_usages = vec![
            KeyUsagePurpose::DigitalSignature,
            KeyUsagePurpose::KeyEncipherment,
        ];
        params.extended_key_usages = vec![
            ExtendedKeyUsagePurpose::ServerAuth,
            ExtendedKeyUsagePurpose::ClientAuth,
        ];
        params.not_before = OffsetDateTime::now_utc() - backdate;
        params.not_after = OffsetDateTime::now_utc() + lifetime;
        params.serial_number = Some(generate_leaf_serial_number()?);

        let (key_pair, signing_key) = if let (Some(pkcs8_der), Some(signing_key)) =
            (&self.leaf_keypair_pkcs8_der, &self.leaf_signing_key)
        {
            let key_pair = KeyPair::from_pkcs8_der_and_sign_algo(
                &PrivatePkcs8KeyDer::from(pkcs8_der.as_slice()),
                &PKCS_ECDSA_P256_SHA256,
            )
            .map_err(|e| BifrostError::Tls(format!("Failed to load reusable key pair: {e}")))?;
            (key_pair, signing_key.clone())
        } else {
            let key_pair = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256)
                .map_err(|e| BifrostError::Tls(format!("Failed to generate key pair: {e}")))?;
            let key_der: PrivateKeyDer<'static> =
                PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key_pair.serialize_der()));
            let signing_key = any_supported_type(&key_der)
                .map_err(|e| BifrostError::Tls(format!("Failed to create signing key: {e}")))?;
            (key_pair, signing_key)
        };

        let cert = if let Some(ref issuer) = self.ca_issuer {
            params
                .signed_by(&key_pair, issuer)
                .map_err(|e| BifrostError::Tls(format!("Failed to sign certificate: {e}")))?
        } else {
            // 回退路径：每次都用 DER 临时构建 Issuer（兼容旧行为）。
            // 注意：rcgen 的 Issuer 需要可拥有的 SigningKey，因此这里同样通过序列化再反序列化获得。
            let ca_key_der = self.ca.key_pair.serialize_der();
            let ca_key_pair = KeyPair::try_from(ca_key_der.as_slice())
                .map_err(|e| BifrostError::Tls(format!("Failed to load CA key pair: {e}")))?;
            let ca_cert_der = self.ca.certificate_der()?;
            let issuer = Issuer::from_ca_cert_der(&ca_cert_der, ca_key_pair)
                .map_err(|e| BifrostError::Tls(format!("Failed to create issuer: {e}")))?;
            params
                .signed_by(&key_pair, &issuer)
                .map_err(|e| BifrostError::Tls(format!("Failed to sign certificate: {e}")))?
        };

        let cert_der = CertificateDer::from(cert.der().to_vec());
        let ca_cert_der = self.ca.certificate_der()?;

        let cert_chain = vec![cert_der, ca_cert_der];

        Ok(CertifiedKey::new(cert_chain, signing_key))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ca::{generate_root_ca, load_root_ca};
    use crate::init_crypto_provider;
    use std::fs;
    use tempfile::tempdir;
    use x509_parser::extensions::GeneralName;
    use x509_parser::parse_x509_certificate;
    use x509_parser::prelude::X509Certificate;

    fn assert_dns_identity(cert: &X509Certificate<'_>, domain: &str) {
        let common_name = cert
            .subject()
            .iter_common_name()
            .next()
            .expect("leaf certificate should contain a common name")
            .as_str()
            .expect("leaf common name should be valid UTF-8");
        assert_eq!(common_name, domain);

        let san = cert
            .subject_alternative_name()
            .expect("leaf SAN extension should parse")
            .expect("leaf certificate should contain a SAN extension");
        assert!(
            san.value
                .general_names
                .iter()
                .any(|name| matches!(name, GeneralName::DNSName(value) if *value == domain)),
            "leaf certificate should contain DNS SAN {domain}"
        );
    }

    #[test]
    fn proxy_identity_names_the_issuing_ca_on_every_issuance() {
        use x509_parser::extensions::ParsedExtension;

        init_crypto_provider();
        let ca = Arc::new(generate_root_ca().unwrap());
        let root_der = ca.certificate_der().unwrap();
        let (_, root) = parse_x509_certificate(&root_der).unwrap();
        let subject_id = root
            .extensions()
            .iter()
            .find_map(|ext| match ext.parsed_extension() {
                ParsedExtension::SubjectKeyIdentifier(id) => Some(id.0),
                _ => None,
            })
            .expect("CA subject key identifier");
        assert!(!subject_id.is_empty());

        for name in ["127.0.0.1", "localhost"] {
            let chain = DynamicCertGenerator::issue_proxy_identity(ca.clone(), name).unwrap();
            let (_, leaf) = parse_x509_certificate(&chain.cert[0]).unwrap();
            let authority_id =
                leaf.extensions()
                    .iter()
                    .find_map(|ext| match ext.parsed_extension() {
                        ParsedExtension::AuthorityKeyIdentifier(aki) => {
                            aki.key_identifier.as_ref().map(|id| id.0)
                        }
                        _ => None,
                    });
            assert_eq!(authority_id, Some(subject_id));
        }
    }

    #[test]
    fn test_generate_for_domain() {
        init_crypto_provider();
        let ca = Arc::new(generate_root_ca().expect("Failed to generate CA"));
        let generator = DynamicCertGenerator::new(ca);

        let cert_key = generator
            .generate_for_domain("example.com")
            .expect("Failed to generate certificate");
        assert_eq!(cert_key.cert.len(), 2);
        let (_, leaf) = parse_x509_certificate(&cert_key.cert[0]).unwrap();
        assert!(leaf.extensions().iter().any(|ext|matches!(ext.parsed_extension(),
            x509_parser::extensions::ParsedExtension::AuthorityKeyIdentifier(key) if key.key_identifier.is_some())));
    }

    #[test]
    fn test_generate_for_different_domains_uses_distinct_serials_with_reused_leaf_key() {
        init_crypto_provider();
        let ca = Arc::new(generate_root_ca().expect("Failed to generate CA"));
        let generator = DynamicCertGenerator::new(ca);

        let first_cert_key = generator
            .generate_for_domain("first.example.com")
            .expect("Failed to generate first certificate");
        let second_cert_key = generator
            .generate_for_domain("second.example.com")
            .expect("Failed to generate second certificate");

        let first = parse_x509_certificate(first_cert_key.cert[0].as_ref())
            .expect("Failed to parse first leaf certificate")
            .1;
        let second = parse_x509_certificate(second_cert_key.cert[0].as_ref())
            .expect("Failed to parse second leaf certificate")
            .1;

        assert_eq!(
            first.issuer(),
            second.issuer(),
            "leaf certificates should share the same issuer"
        );
        for (label, serial) in [
            ("first", first.raw_serial()),
            ("second", second.raw_serial()),
        ] {
            assert!(
                !serial.is_empty() && serial.iter().any(|&byte| byte != 0),
                "{label} leaf serial should be positive and non-zero"
            );
            assert!(
                serial.len() <= LEAF_SERIAL_LEN,
                "{label} leaf serial should be at most {LEAF_SERIAL_LEN} octets"
            );
            assert_eq!(
                serial[0] & 0x80,
                0,
                "{label} leaf serial should be encoded as a positive INTEGER"
            );
        }
        assert_ne!(
            first.raw_serial(),
            second.raw_serial(),
            "leaf certificates issued by the same CA must have distinct serial numbers"
        );
        assert_eq!(
            first.public_key().raw,
            second.public_key().raw,
            "DynamicCertGenerator should keep reusing the cached leaf keypair"
        );
        assert_dns_identity(&first, "first.example.com");
        assert_dns_identity(&second, "second.example.com");
    }

    #[test]
    fn test_generate_for_wildcard_domain() {
        init_crypto_provider();
        let ca = Arc::new(generate_root_ca().expect("Failed to generate CA"));
        let generator = DynamicCertGenerator::new(ca);

        let cert_key = generator
            .generate_for_domain("*.example.com")
            .expect("Failed to generate wildcard certificate");
        assert_eq!(cert_key.cert.len(), 2);
    }

    #[test]
    fn test_generate_for_ip() {
        init_crypto_provider();
        let ca = Arc::new(generate_root_ca().expect("Failed to generate CA"));
        let generator = DynamicCertGenerator::new(ca);

        let cert_key = generator
            .generate_for_domain("127.0.0.1")
            .expect("Failed to generate certificate for IP");
        assert_eq!(cert_key.cert.len(), 2);
    }

    #[test]
    fn test_generate_for_subdomain() {
        init_crypto_provider();
        let ca = Arc::new(generate_root_ca().expect("Failed to generate CA"));
        let generator = DynamicCertGenerator::new(ca);

        let cert_key = generator
            .generate_for_domain("api.sub.example.com")
            .expect("Failed to generate subdomain certificate");
        assert_eq!(cert_key.cert.len(), 2);
    }

    #[test]
    fn test_generate_for_domain_has_browser_safe_validity_period() {
        init_crypto_provider();
        let ca = Arc::new(generate_root_ca().expect("Failed to generate CA"));
        let generator = DynamicCertGenerator::new(ca);

        let cert_key = generator
            .generate_for_domain("example.com")
            .expect("Failed to generate certificate");
        let cert = parse_x509_certificate(cert_key.cert[0].as_ref())
            .expect("Failed to parse leaf certificate")
            .1;
        let validity_days = (cert.validity().not_after.timestamp()
            - cert.validity().not_before.timestamp())
            / 86_400;

        assert!(
            validity_days >= 80,
            "leaf validity should cover normal proxy uptime"
        );
        assert!(
            validity_days <= 100,
            "leaf validity should stay browser-safe"
        );
    }

    #[test]
    fn test_generate_for_domain_invalid_dns_name_errors() {
        init_crypto_provider();
        let ca = Arc::new(generate_root_ca().expect("Failed to generate CA"));
        let generator = DynamicCertGenerator::new(ca);

        // A name with non-ASCII bytes is not a valid IA5String DNS SAN and is
        // not parseable as an IP, so the DnsName conversion path returns a Tls
        // error.
        let err = generator
            .generate_for_domain("exämple.com")
            .expect_err("invalid DNS name should error");
        assert!(matches!(err, BifrostError::Tls(_)));
    }

    #[test]
    fn test_generate_for_domain_uses_issuer_fallback_path() {
        init_crypto_provider();
        let ca = Arc::new(generate_root_ca().expect("Failed to generate CA"));
        // Construct a generator manually with the cached issuer and reusable
        // leaf key disabled so generate_for_domain exercises BOTH fallback
        // branches (fresh keypair + per-call Issuer construction).
        let generator = DynamicCertGenerator {
            ca,
            ca_issuer: None,
            leaf_keypair_pkcs8_der: None,
            leaf_signing_key: None,
        };

        let cert_key = generator
            .generate_for_domain("fallback.example.com")
            .expect("fallback path should still produce a cert");
        assert_eq!(cert_key.cert.len(), 2);
    }

    #[test]
    fn test_generate_for_domain_with_rsa_ca() {
        init_crypto_provider();
        let dir = tempdir().expect("Failed to create temp dir");
        let cert_path = dir.path().join("ca.crt");
        let key_path = dir.path().join("ca.key");

        fs::write(&cert_path, include_str!("../testdata/test-rsa-ca.crt"))
            .expect("Failed to write RSA cert");
        fs::write(&key_path, include_str!("../testdata/test-rsa-ca-pkcs8.key"))
            .expect("Failed to write RSA key");

        let ca = Arc::new(load_root_ca(&cert_path, &key_path).expect("Failed to load RSA CA"));
        let generator = DynamicCertGenerator::new(ca);

        let cert_key = generator
            .generate_for_domain("example.com")
            .expect("Failed to generate certificate with RSA CA");

        assert_eq!(cert_key.cert.len(), 2);

        let leaf = parse_x509_certificate(cert_key.cert[0].as_ref())
            .expect("Failed to parse leaf certificate")
            .1;
        let issuer = parse_x509_certificate(cert_key.cert[1].as_ref())
            .expect("Failed to parse issuer certificate")
            .1;

        leaf.verify_signature(Some(issuer.public_key()))
            .expect("leaf certificate should verify against RSA issuer");
    }

    #[test]
    fn test_generate_for_unusual_dns_like_input_still_succeeds() {
        init_crypto_provider();
        let ca = Arc::new(generate_root_ca().expect("Failed to generate CA"));
        let generator = DynamicCertGenerator::new(ca);

        let cert_key = generator
            .generate_for_domain("not a valid domain name")
            .expect("generator should be robust to unusual hostnames");
        assert_eq!(cert_key.cert.len(), 2);
    }

    #[test]
    fn test_generate_for_domain_uses_fallback_leaf_keypair_when_cache_missing() {
        init_crypto_provider();
        let ca = Arc::new(generate_root_ca().expect("Failed to generate CA"));
        let mut generator = DynamicCertGenerator::new(ca);

        // Force slow path that generates a fresh keypair for each certificate.
        generator.leaf_keypair_pkcs8_der = None;
        generator.leaf_signing_key = None;

        let cert_key = generator
            .generate_for_domain("fallback.example.com")
            .expect("Failed to generate certificate with fallback keypair");
        assert_eq!(cert_key.cert.len(), 2);
    }

    #[test]
    fn test_generate_for_domain_without_cached_issuer_falls_back_to_der_path() {
        init_crypto_provider();
        let ca = Arc::new(generate_root_ca().expect("Failed to generate CA"));
        let mut generator = DynamicCertGenerator::new(ca);

        // Force fallback path that reconstructs Issuer from CA DER each time.
        generator.ca_issuer = None;

        let cert_key = generator
            .generate_for_domain("no-issuer.example.com")
            .expect("Failed to generate certificate without cached issuer");
        assert_eq!(cert_key.cert.len(), 2);
    }
}
