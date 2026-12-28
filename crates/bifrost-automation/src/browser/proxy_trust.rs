use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Duration;

use base64::Engine as _;
use serde_json::{json, Value};
use tracing::info;

use crate::browser::discovery::{
    build_managed_launch_args_with_spki, detect_installed_browsers, normalize_cdp_endpoint,
    select_browser_executable,
};
use crate::browser::BrowserService;
use crate::config::{AutomationConfig, AutomationError, Result};
use crate::policy::enforce_origin_policy;

/// Reads the active Bifrost proxy port from `<data_dir>/runtime.json`.
pub fn read_runtime_proxy_port(data_dir: &Path) -> Option<u16> {
    let raw = std::fs::read_to_string(data_dir.join("runtime.json")).ok()?;
    let parsed: Value = serde_json::from_str(&raw).ok()?;
    let port = parsed.get("port").and_then(Value::as_u64)?;
    u16::try_from(port).ok().filter(|&p| p > 0)
}

/// Computes the Chromium `--ignore-certificate-errors-spki-list` token
/// (`base64(sha256(DER SubjectPublicKeyInfo))`) for `<data_dir>/certs/ca.crt`.
/// Returns `None` if the CA file is absent or not a valid X.509 PEM certificate.
pub fn compute_ca_cert_spki_sha256_base64(data_dir: &Path) -> Option<String> {
    let pem = std::fs::read_to_string(data_dir.join("certs").join("ca.crt")).ok()?;
    spki_sha256_base64_from_pem(&pem)
}

pub fn spki_sha256_base64_from_pem(pem: &str) -> Option<String> {
    let der = decode_first_cert_pem(pem)?;
    let spki = extract_x509_spki_der(&der)?;
    let digest = sha256(spki);
    Some(base64::engine::general_purpose::STANDARD.encode(digest))
}

fn decode_first_cert_pem(pem: &str) -> Option<Vec<u8>> {
    let begin = "-----BEGIN CERTIFICATE-----";
    let end = "-----END CERTIFICATE-----";
    let start = pem.find(begin)? + begin.len();
    let rest = &pem[start..];
    let stop = rest.find(end)?;
    let b64: String = rest[..stop]
        .chars()
        .filter(|c| !c.is_ascii_whitespace())
        .collect();
    if b64.is_empty() {
        return None;
    }
    base64::engine::general_purpose::STANDARD.decode(b64).ok()
}

type DerTlv<'a> = (u8, &'a [u8], &'a [u8], &'a [u8]);

/// Reads one ASN.1 DER TLV element, returning `(tag, full_tlv_slice, value_slice, remaining_slice)`.
fn read_der_tlv(input: &[u8]) -> Option<DerTlv<'_>> {
    let &tag = input.first()?;
    let &len_byte = input.get(1)?;
    let (val_start, len) = if len_byte & 0x80 == 0 {
        (2usize, len_byte as usize)
    } else {
        let count = (len_byte & 0x7f) as usize;
        if count == 0 || count > 4 {
            return None;
        }
        let len_bytes = input.get(2..2 + count)?;
        let mut n = 0usize;
        for &b in len_bytes {
            n = (n << 8) | (b as usize);
        }
        (2 + count, n)
    };
    let val_end = val_start.checked_add(len)?;
    let full = input.get(..val_end)?;
    let value = input.get(val_start..val_end)?;
    let rest = input.get(val_end..)?;
    Some((tag, full, value, rest))
}

/// Extracts the full DER-encoded `SubjectPublicKeyInfo` SEQUENCE from a DER X.509 Certificate.
/// X.509 Certificate ::= SEQUENCE { tbsCertificate TBSCertificate, ... }
/// TBSCertificate ::= SEQUENCE {
///   [0] EXPLICIT version OPTIONAL,
///   serialNumber,
///   signature,
///   issuer,
///   validity,
///   subject,
///   subjectPublicKeyInfo,
///   ...
/// }
fn extract_x509_spki_der(cert_der: &[u8]) -> Option<&[u8]> {
    let (cert_tag, _, cert_body, _) = read_der_tlv(cert_der)?;
    if cert_tag != 0x30 {
        return None;
    }
    let (tbs_tag, _, mut cursor, _) = read_der_tlv(cert_body)?;
    if tbs_tag != 0x30 {
        return None;
    }
    // Optional [0] EXPLICIT version (tag 0xA0)
    if cursor.first() == Some(&0xA0) {
        let (_, _, _, rest) = read_der_tlv(cursor)?;
        cursor = rest;
    }
    // Skip serialNumber, signature, issuer, validity, subject (5 elements)
    for _ in 0..5 {
        let (_, _, _, rest) = read_der_tlv(cursor)?;
        cursor = rest;
    }
    let (spki_tag, spki_full, _, _) = read_der_tlv(cursor)?;
    if spki_tag != 0x30 {
        return None;
    }
    Some(spki_full)
}

/// Standard FIPS 180-4 / RFC 6234 SHA-256 implementation (avoids adding new crate deps).
fn sha256(data: &[u8]) -> [u8; 32] {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];

    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut padded = Vec::with_capacity((data.len() + 9).div_ceil(64) * 64);
    padded.extend_from_slice(data);
    padded.push(0x80);
    while (padded.len() % 64) != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in padded.chunks_exact(64) {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                chunk[i * 4],
                chunk[i * 4 + 1],
                chunk[i * 4 + 2],
                chunk[i * 4 + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }

    let mut out = [0u8; 32];
    for (i, word) in h.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

impl BrowserService {
    pub async fn launch_managed_browser(
        &self,
        config: &AutomationConfig,
        data_dir: &Path,
        proxy_port: Option<u16>,
        initial_url: Option<&str>,
    ) -> Result<Value> {
        self.launch_managed_browser_with_poll(
            config,
            data_dir,
            proxy_port,
            initial_url,
            30,
            Duration::from_millis(200),
        )
        .await
    }

    pub(crate) async fn launch_managed_browser_with_poll(
        &self,
        config: &AutomationConfig,
        data_dir: &Path,
        proxy_port: Option<u16>,
        initial_url: Option<&str>,
        max_attempts: usize,
        poll_interval: Duration,
    ) -> Result<Value> {
        let endpoint = normalize_cdp_endpoint(
            config.browser_use.cdp_endpoint.as_deref(),
            config.browser_use.managed_cdp_port,
        );
        if let Ok(ver) = self.http.probe_version(&endpoint).await {
            return Ok(json!({
                "already_running": true,
                "endpoint": endpoint,
                "browser": ver.browser,
            }));
        }

        if let Some(url) = initial_url {
            enforce_origin_policy(&config.browser_use, url)?;
        }

        let installed = detect_installed_browsers();
        let exe = select_browser_executable(&config.browser_use.preferred_browser, &installed)?;
        let profile_dir = config.managed_profile_dir(data_dir);
        std::fs::create_dir_all(&profile_dir)?;

        let effective_proxy = if config.browser_use.use_bifrost_proxy {
            proxy_port.or_else(|| read_runtime_proxy_port(data_dir))
        } else {
            None
        };
        let ca_spki_hash =
            effective_proxy.and_then(|_| compute_ca_cert_spki_sha256_base64(data_dir));
        let args = build_managed_launch_args_with_spki(
            config.browser_use.managed_cdp_port,
            &profile_dir,
            effective_proxy,
            ca_spki_hash.as_deref(),
            config.browser_use.headless,
            initial_url,
        );
        info!(executable = %exe.display(), port = config.browser_use.managed_cdp_port, proxy_port = ?effective_proxy, spki_trusted = ca_spki_hash.is_some(), "launching managed browser for CDP");

        let child = Command::new(&exe)
            .args(&args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| {
                AutomationError::BrowserCdp(format!(
                    "failed to launch browser '{}': {e}",
                    exe.display()
                ))
            })?;
        *self.managed_child.lock() = Some(child);

        for _ in 0..max_attempts {
            tokio::time::sleep(poll_interval).await;
            if let Ok(ver) = self.http.probe_version(&endpoint).await {
                let mut out = json!({
                    "already_running": false,
                    "endpoint": endpoint,
                    "browser": ver.browser,
                    "profile_dir": profile_dir.display().to_string(),
                });
                if let Some(p) = effective_proxy {
                    out["proxy_port"] = json!(p);
                    out["proxy_ca_spki_trusted"] = json!(ca_spki_hash.is_some());
                    if ca_spki_hash.is_none() {
                        out["proxy_ca_warning"] = json!(
                            "Bifrost proxy enabled for managed browser, but certs/ca.crt was not found or invalid; HTTPS MITM interception may fail unless the Bifrost CA is installed."
                        );
                    }
                } else if config.browser_use.use_bifrost_proxy {
                    out["proxy_warning"] = json!(
                        "use_bifrost_proxy is enabled, but no running Bifrost proxy port was provided or found in runtime.json."
                    );
                }
                return Ok(out);
            }
        }

        self.terminate_managed_child();

        Err(AutomationError::BrowserCdp(format!(
            "managed browser launched but CDP endpoint {endpoint} did not become ready in time"
        )))
    }

    pub(crate) fn terminate_managed_child(&self) {
        if let Some(mut child) = self.managed_child.lock().take() {
            #[cfg(windows)]
            {
                let pid = child.id();
                let _ = Command::new("taskkill")
                    .args(["/PID", &pid.to_string(), "/T", "/F"])
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status();
            }
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}
