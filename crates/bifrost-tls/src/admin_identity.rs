//! Server identity supplied by the operator. Never loads or issues an interception CA.
use bifrost_core::{BifrostError, Result};
use rustls::{
    client::verify_server_name,
    pki_types::{pem::PemObject, CertificateDer, PrivateKeyDer, ServerName},
    server::ParsedCertificate,
    ServerConfig,
};
use x509_parser::parse_x509_certificate;

fn invalid(reason: &str) -> BifrostError {
    BifrostError::Config(format!("Admin HTTPS: {reason}"))
}

/// Only admit PEM blocks of the expected type. In particular, never publish a
/// bundle that also contains a private key. The rustls iterators skip other types.
fn blocks(data: &[u8], allowed: &[&str]) -> Result<usize> {
    let error = || invalid("invalid PEM envelope");
    let mut end = None;
    let mut count = 0;
    for line in std::str::from_utf8(data)
        .map_err(|_| error())?
        .lines()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if let Some(ref marker) = end {
            if line == marker {
                count += 1;
                end = None;
            } else if line.starts_with('-') {
                return Err(error());
            }
        } else {
            let label = line
                .strip_prefix("-----BEGIN ")
                .and_then(|s| s.strip_suffix("-----"))
                .ok_or_else(error)?;
            if !allowed.contains(&label) {
                return Err(error());
            }
            end = Some(format!("-----END {label}-----"));
        }
    }
    if count == 0 || end.is_some() {
        return Err(error());
    }
    Ok(count)
}

/// Check identity and local chain shape at startup. Trust anchors remain the
/// client's responsibility; the served chain never becomes a trust store.
pub fn admin_server_config(name: &str, chain: &[u8], key: &[u8]) -> Result<ServerConfig> {
    let name = ServerName::try_from(name).map_err(|_| invalid("invalid server name"))?;
    let count = blocks(chain, &["CERTIFICATE"])?;
    let certs = CertificateDer::pem_slice_iter(chain)
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(|_| invalid("invalid certificate chain"))?;
    if count != certs.len() {
        return Err(invalid("invalid certificate count"));
    }
    let mut issuer = None;
    for (index, der) in certs.iter().enumerate() {
        let (rest, cert) =
            parse_x509_certificate(der).map_err(|_| invalid("invalid X.509 certificate"))?;
        if !rest.is_empty() || !cert.validity().is_valid() || cert.is_ca() != (index != 0) {
            return Err(invalid(
                "expected a current server leaf followed by current intermediates",
            ));
        }
        if issuer
            .as_ref()
            .is_some_and(|dn| dn != cert.subject().as_raw())
        {
            return Err(invalid("certificate chain is out of order"));
        }
        if cert
            .key_usage()
            .map_err(|_| invalid("invalid key usage"))?
            .is_some_and(|usage| {
                if index == 0 {
                    !usage.value.digital_signature()
                } else {
                    !usage.value.key_cert_sign()
                }
            })
        {
            return Err(invalid("key usage does not permit this certificate role"));
        }
        if cert
            .extended_key_usage()
            .map_err(|_| invalid("invalid extended key usage"))?
            .is_some_and(|eku| !eku.value.any && !eku.value.server_auth)
        {
            return Err(invalid("certificate does not allow server authentication"));
        }
        issuer = Some(cert.issuer().as_raw().to_vec());
    }
    let leaf = ParsedCertificate::try_from(&certs[0])
        .map_err(|_| invalid("invalid server certificate"))?;
    verify_server_name(&leaf, &name)
        .map_err(|_| invalid("server name does not match certificate SAN"))?;
    if blocks(key, &["PRIVATE KEY", "EC PRIVATE KEY", "RSA PRIVATE KEY"])? != 1 {
        return Err(invalid("expected exactly one private key"));
    }
    let key = PrivateKeyDer::from_pem_slice(key).map_err(|_| invalid("invalid private key"))?;
    crate::init_crypto_provider();
    let mut config = crate::server_config_builder()
        .with_no_client_auth()
        .with_single_cert(certs, key)
        .map_err(|_| invalid("invalid or mismatched server key"))?;
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(config)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rcgen::{BasicConstraints, CertificateParams, ExtendedKeyUsagePurpose, IsCa, KeyPair};

    #[test]
    fn admin_https_identity_requires_server_leaf_and_matching_key() {
        crate::init_crypto_provider();
        let key = KeyPair::generate().unwrap();
        let key_pem = key.serialize_pem();
        let names = vec![
            "localhost".to_owned(),
            "127.0.0.1".to_owned(),
            "::1".to_owned(),
        ];
        let mut params = CertificateParams::new(names).unwrap();
        let cert = params.self_signed(&key).unwrap().pem();
        let check = |host: &str, chain: &str, key: &str| {
            admin_server_config(host, chain.as_bytes(), key.as_bytes()).is_ok()
        };
        for host in ["localhost", "127.0.0.1", "::1"] {
            assert!(check(host, &cert, &key_pem));
        }
        for host in ["bad name", "wrong.test", "127.0.0.2"] {
            assert!(!check(host, &cert, &key_pem));
        }
        for bad in [
            "".to_owned(),
            "not PEM".to_owned(),
            cert.clone(),
            key_pem.repeat(2),
            KeyPair::generate().unwrap().serialize_pem(),
        ] {
            assert!(!check("localhost", &cert, &bad));
        }
        for bad in [
            String::new(),
            cert.repeat(2),
            format!("{cert}{key_pem}"),
            format!("{cert}-----BEGIN CERTIFICATE-----\n"),
            "-----BEGIN CERTIFICATE-----\neA==\n-----END CERTIFICATE-----".to_owned(),
        ] {
            assert!(!check("localhost", &bad, &key_pem));
        }
        params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ClientAuth];
        assert!(!check(
            "localhost",
            &params.self_signed(&key).unwrap().pem(),
            &key_pem
        ));
        params.extended_key_usages.clear();
        params.key_usages = vec![rcgen::KeyUsagePurpose::KeyEncipherment];
        assert!(!check(
            "localhost",
            &params.self_signed(&key).unwrap().pem(),
            &key_pem
        ));
        params.key_usages.clear();
        params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        assert!(!check(
            "localhost",
            &params.self_signed(&key).unwrap().pem(),
            &key_pem
        ));
    }
}
