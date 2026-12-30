//! Pin a proxy leaf or issuing CA, without changing trust for origin servers.
use rustls::{
    client::{
        danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
        verify_server_name,
    },
    crypto::{verify_tls12_signature, verify_tls13_signature, WebPkiSupportedAlgorithms},
    pki_types::{CertificateDer, ServerName, UnixTime},
    server::ParsedCertificate,
    CertificateError, ClientConfig, DigitallySignedStruct, Error, SignatureScheme,
};
use sha2::{Digest, Sha256};
use std::sync::Arc;
use x509_parser::parse_x509_certificate;

#[derive(Debug)]
pub enum ProxyPin {
    Leaf([u8; 32]),
    Ca([u8; 32]),
}

#[derive(Debug)]
struct PinnedVerifier {
    pin: ProxyPin,
    algorithms: WebPkiSupportedAlgorithms,
}

impl super::TlsConfig {
    pub fn build_pinned_client_config(pin: ProxyPin) -> Arc<ClientConfig> {
        crate::init_crypto_provider();
        let builder = ClientConfig::builder();
        let algorithms = builder.crypto_provider().signature_verification_algorithms;
        Arc::new(
            builder
                .dangerous()
                .with_custom_certificate_verifier(Arc::new(PinnedVerifier { pin, algorithms }))
                .with_no_client_auth(),
        )
    }
}

impl ServerCertVerifier for PinnedVerifier {
    fn verify_server_cert(
        &self,
        cert: &CertificateDer<'_>,
        chain: &[CertificateDer<'_>],
        name: &ServerName<'_>,
        _: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, Error> {
        let (trusted, digest) = match &self.pin {
            ProxyPin::Leaf(digest) => (cert, digest),
            ProxyPin::Ca(digest) => (chain.last().ok_or(CertificateError::UnknownIssuer)?, digest),
        };
        if Sha256::digest(trusted.as_ref())[..] != *digest {
            return Err(CertificateError::ApplicationVerificationFailure.into());
        }
        let parsed = ParsedCertificate::try_from(cert)?;
        verify_server_name(&parsed, name)?;
        if matches!(self.pin, ProxyPin::Ca(_)) {
            let mut roots = rustls::RootCertStore::empty();
            roots.add(trusted.clone())?;
            rustls::client::verify_server_cert_signed_by_trust_anchor(
                &parsed,
                &roots,
                &chain[..chain.len() - 1],
                now,
                self.algorithms.all,
            )?;
        }
        let (_, x509) =
            parse_x509_certificate(trusted.as_ref()).map_err(|_| CertificateError::BadEncoding)?;
        let now = now.as_secs() as i64;
        if now < x509.validity().not_before.timestamp() {
            return Err(CertificateError::NotValidYet.into());
        }
        if now > x509.validity().not_after.timestamp() {
            return Err(CertificateError::Expired.into());
        }
        Ok(ServerCertVerified::assertion())
    }
    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        verify_tls12_signature(message, cert, dss, &self.algorithms)
    }
    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        verify_tls13_signature(message, cert, dss, &self.algorithms)
    }
    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.algorithms.supported_schemes()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn pin_does_not_override_hostname_or_validity() {
        let key = rcgen::generate_simple_self_signed(vec!["proxy.test".into()]).unwrap();
        let cert = key.cert.der();
        let verifier = PinnedVerifier {
            pin: ProxyPin::Leaf(Sha256::digest(cert.as_ref()).into()),
            algorithms: rustls::crypto::ring::default_provider().signature_verification_algorithms,
        };
        let verify = |host: &'static str, epoch| {
            verifier.verify_server_cert(
                cert,
                &[],
                &ServerName::try_from(host).unwrap(),
                &[],
                UnixTime::since_unix_epoch(Duration::from_secs(epoch)),
            )
        };
        verify("proxy.test", 1_800_000_000).unwrap();
        assert!(verify("wrong.test", 1_800_000_000).is_err());
        assert!(matches!(
            verify("proxy.test", 0),
            Err(Error::InvalidCertificate(CertificateError::NotValidYet))
        ));
        assert!(matches!(
            verify(
                "proxy.test",
                parse_x509_certificate(cert.as_ref())
                    .unwrap()
                    .1
                    .validity()
                    .not_after
                    .timestamp() as u64
                    + 1
            ),
            Err(Error::InvalidCertificate(CertificateError::Expired))
        ));
    }
}
