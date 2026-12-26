use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use futures_util::StreamExt;
use sha1::{Digest, Sha1};
use tracing::warn;
use url::Url;

use crate::im_gateway::feishu::FeishuProvider;
use crate::im_gateway::types::ImProviderConfig;

const MAX_IMAGE_BYTES: u64 = 10 * 1024 * 1024;
const MAX_IMAGE_CACHE_ENTRIES: usize = 256;
const MAX_REMOTE_IMAGE_REDIRECTS: usize = 5;
static IMAGE_KEY_CACHE: OnceLock<Mutex<HashMap<String, String>>> = OnceLock::new();

#[derive(Debug, Clone, Default)]
pub struct MarkdownImagePolicy {
    /// When true (e.g., non-owner Feishu group replies), local Markdown images
    /// are restricted strictly to canonicalized allowed workspace roots or
    /// explicit OS temp directories, blocking arbitrary `$HOME` private reads.
    pub restrict_local_to_workspace: bool,
    pub allowed_local_roots: Vec<PathBuf>,
    #[cfg(test)]
    pub allow_loopback_remote_for_test: bool,
}

/// Resolve Markdown image references into Feishu `image_key` references.
///
/// Fenced code blocks are preserved. Existing `img_*` references are already
/// valid Feishu resources and pass through unchanged. Failures are isolated to
/// the affected image so progress-card updates and terminal delivery continue.
#[cfg(test)]
pub async fn render_markdown_images(
    feishu: &FeishuProvider,
    provider: &ImProviderConfig,
    markdown: &str,
    base_dir: Option<&Path>,
) -> String {
    render_markdown_images_with_policy(
        feishu,
        provider,
        markdown,
        base_dir,
        &MarkdownImagePolicy::default(),
    )
    .await
}

pub async fn render_markdown_images_with_policy(
    feishu: &FeishuProvider,
    provider: &ImProviderConfig,
    markdown: &str,
    base_dir: Option<&Path>,
    policy: &MarkdownImagePolicy,
) -> String {
    if !markdown.contains("![") {
        return markdown.to_string();
    }

    let mut output = String::with_capacity(markdown.len());
    let mut code_fence: Option<String> = None;
    for line in markdown.split('\n') {
        let trimmed = line.trim_start();
        if let Some(fence) = code_fence.as_ref() {
            output.push_str(line);
            output.push('\n');
            if trimmed.starts_with(fence.as_str()) && trimmed[fence.len()..].trim().is_empty() {
                code_fence = None;
            }
            continue;
        }
        if let Some(fence) = detect_code_fence(trimmed) {
            code_fence = Some(fence);
            output.push_str(line);
            output.push('\n');
            continue;
        }
        output.push_str(&render_line(feishu, provider, line, base_dir, policy).await);
        output.push('\n');
    }
    if output.ends_with('\n') && !markdown.ends_with('\n') {
        output.pop();
    }
    output
}

async fn render_line(
    feishu: &FeishuProvider,
    provider: &ImProviderConfig,
    line: &str,
    base_dir: Option<&Path>,
    policy: &MarkdownImagePolicy,
) -> String {
    let mut result = String::with_capacity(line.len());
    let mut pos = 0;
    while pos < line.len() {
        if line.as_bytes()[pos] == b'!' && pos + 1 < line.len() && line.as_bytes()[pos + 1] == b'['
        {
            if let Some((alt, raw_destination, end)) =
                crate::im_gateway::markdown_converter::parse_image_syntax(line, pos + 2)
            {
                let destination = markdown_destination(&raw_destination);
                if destination.starts_with("img_") {
                    result.push_str(&line[pos..end]);
                    pos = end;
                    continue;
                }
                let uploaded = if destination.starts_with("http://")
                    || destination.starts_with("https://")
                {
                    upload_remote_image_with_policy(feishu, provider, destination, policy).await
                } else if let Some(path) = resolve_local_path(destination, base_dir) {
                    upload_local_image_with_policy(feishu, provider, path, base_dir, policy).await
                } else {
                    Err(bifrost_core::BifrostError::Config(
                        "relative image has no runner work directory".to_string(),
                    ))
                };
                match uploaded {
                    Ok(image_key) => result.push_str(&format!("![{}]({})", alt, image_key)),
                    Err(error) => {
                        warn!(
                            provider_id = %provider.id,
                            image_source = %safe_image_source(destination),
                            error = %error,
                            "failed to resolve Feishu Markdown image"
                        );
                        result.push_str(&failed_image_markdown(&alt));
                    }
                }
                pos = end;
                continue;
            }
        }
        let ch = line[pos..].chars().next().expect("valid UTF-8 boundary");
        result.push(ch);
        pos += ch.len_utf8();
    }
    result
}

#[cfg(test)]
async fn upload_local_image(
    feishu: &FeishuProvider,
    provider: &ImProviderConfig,
    path: PathBuf,
) -> bifrost_core::Result<String> {
    upload_local_image_with_policy(
        feishu,
        provider,
        path,
        None,
        &MarkdownImagePolicy::default(),
    )
    .await
}

async fn upload_local_image_with_policy(
    feishu: &FeishuProvider,
    provider: &ImProviderConfig,
    path: PathBuf,
    base_dir: Option<&Path>,
    policy: &MarkdownImagePolicy,
) -> bifrost_core::Result<String> {
    let canonical = tokio::fs::canonicalize(&path).await.map_err(|error| {
        bifrost_core::BifrostError::Io(std::io::Error::new(
            error.kind(),
            format!("failed to resolve Feishu Markdown image: {error}"),
        ))
    })?;
    if policy.restrict_local_to_workspace
        && !is_local_image_path_allowed(&canonical, base_dir, policy)
    {
        return Err(bifrost_core::BifrostError::Config(
            "Feishu Markdown image path is outside allowed workspace/temp directories".to_string(),
        ));
    }
    let metadata = tokio::fs::metadata(&canonical).await.map_err(|error| {
        bifrost_core::BifrostError::Io(std::io::Error::new(
            error.kind(),
            format!("failed to stat Feishu Markdown image: {error}"),
        ))
    })?;
    if !metadata.is_file() {
        return Err(bifrost_core::BifrostError::Config(
            "Feishu Markdown image is not a file".to_string(),
        ));
    }
    if metadata.len() > MAX_IMAGE_BYTES {
        return Err(bifrost_core::BifrostError::Config(format!(
            "Feishu Markdown image exceeds {MAX_IMAGE_BYTES} bytes"
        )));
    }
    let modified_ms = metadata
        .modified()
        .ok()
        .and_then(|value| value.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|value| value.as_millis())
        .unwrap_or_default();
    let cache_key = format!(
        "{}:local:{}:{}:{}",
        provider.id,
        canonical.display(),
        metadata.len(),
        modified_ms
    );
    if let Some(image_key) = cached_image_key(&cache_key) {
        return Ok(image_key);
    }
    let bytes = tokio::fs::read(&canonical).await.map_err(|error| {
        bifrost_core::BifrostError::Io(std::io::Error::new(
            error.kind(),
            format!("failed to read Feishu Markdown image: {error}"),
        ))
    })?;
    let file_name = canonical
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or("agent-image.png");
    let uploaded = feishu
        .upload_image(
            provider,
            "message",
            file_name,
            bytes,
            mime_type_for_path(&canonical),
        )
        .await?;
    cache_image_key(cache_key, uploaded.image_key.clone());
    Ok(uploaded.image_key)
}

pub fn is_local_image_path_allowed(
    canonical_path: &Path,
    base_dir: Option<&Path>,
    policy: &MarkdownImagePolicy,
) -> bool {
    if !policy.restrict_local_to_workspace {
        return true;
    }
    let norm_lower = canonical_path
        .display()
        .to_string()
        .replace('\\', "/")
        .to_ascii_lowercase();
    for forbidden in [
        "/.ssh/",
        "/.bifrost/",
        "/.aws/",
        "/.kube/",
        "/.gnupg/",
        "/.config/",
        "/library/keychains/",
    ] {
        if norm_lower.contains(forbidden) {
            return false;
        }
    }

    let canonical_home = dirs::home_dir().and_then(|h| h.canonicalize().ok());
    let mut allowed_roots = Vec::<PathBuf>::new();
    for root in policy
        .allowed_local_roots
        .iter()
        .map(PathBuf::as_path)
        .chain(base_dir)
    {
        if let Ok(canon_root) = root.canonicalize() {
            // Never treat bare `$HOME` or internal `~/.bifrost` as an open workspace root.
            if canonical_home.as_ref().is_some_and(|h| h == &canon_root) {
                continue;
            }
            let root_lower = canon_root
                .display()
                .to_string()
                .replace('\\', "/")
                .to_ascii_lowercase();
            if root_lower.contains("/.bifrost") || root_lower.contains("/.ssh") {
                continue;
            }
            allowed_roots.push(canon_root);
        }
    }

    // Explicit OS temporary output directories (outside `$HOME`).
    for temp_candidate in [std::env::temp_dir(), PathBuf::from("/tmp")] {
        if let Ok(canon_temp) = temp_candidate.canonicalize() {
            let under_home = canonical_home
                .as_ref()
                .is_some_and(|home| canon_temp.starts_with(home));
            if !under_home && !allowed_roots.contains(&canon_temp) {
                allowed_roots.push(canon_temp);
            }
        }
    }

    allowed_roots
        .iter()
        .any(|root| canonical_path.starts_with(root))
}

/// Returns true when `ip` is a loopback, RFC1918 private, link-local, CGNAT,
/// unique-local, unspecified, broadcast, multicast, or IPv4-mapped internal address.
pub fn is_private_or_internal_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_private_or_internal_ipv4(v4),
        IpAddr::V6(v6) => is_private_or_internal_ipv6(v6),
    }
}

fn is_private_or_internal_ipv4(v4: Ipv4Addr) -> bool {
    let octets = v4.octets();
    let is_cgnat = octets[0] == 100 && (octets[1] & 0b1100_0000) == 64;
    let is_benchmark = octets[0] == 198 && matches!(octets[1], 18 | 19);
    v4.is_loopback()
        || v4.is_private()
        || v4.is_link_local()
        || v4.is_unspecified()
        || v4.is_broadcast()
        || v4.is_multicast()
        || v4.is_documentation()
        || is_cgnat
        || is_benchmark
}

fn is_private_or_internal_ipv6(v6: Ipv6Addr) -> bool {
    if let Some(mapped_v4) = v6.to_ipv4_mapped() {
        return is_private_or_internal_ipv4(mapped_v4);
    }
    let seg0 = v6.segments()[0];
    let is_unique_local = (seg0 & 0xfe00) == 0xfc00;
    let is_link_local = (seg0 & 0xffc0) == 0xfe80;
    v6.is_loopback() || v6.is_unspecified() || v6.is_multicast() || is_unique_local || is_link_local
}

pub async fn validate_remote_image_url(
    parsed: &Url,
    #[cfg(test)] allow_loopback_for_test: bool,
) -> bifrost_core::Result<()> {
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(bifrost_core::BifrostError::Config(
            "remote image URL must use HTTP or HTTPS".to_string(),
        ));
    }
    let host = parsed.host_str().ok_or_else(|| {
        bifrost_core::BifrostError::Config("remote image URL is missing host".to_string())
    })?;
    let host_clean = host.trim_matches(|ch| matches!(ch, '[' | ']'));
    let host_lower = host_clean.to_ascii_lowercase();

    #[cfg(test)]
    if allow_loopback_for_test
        && (host_lower == "127.0.0.1" || host_lower == "::1" || host_lower == "localhost")
    {
        return Ok(());
    }

    if host_lower == "localhost"
        || host_lower.ends_with(".localhost")
        || host_lower.ends_with(".local")
        || host_lower.ends_with(".internal")
    {
        return Err(bifrost_core::BifrostError::Config(
            "remote image URL points to a blocked internal/loopback host (SSRF protection)"
                .to_string(),
        ));
    }

    if let Ok(ip) = host_clean.parse::<IpAddr>() {
        if is_private_or_internal_ip(ip) {
            return Err(bifrost_core::BifrostError::Config(format!(
                "remote image URL points to blocked private/internal IP {ip} (SSRF protection)"
            )));
        }
        return Ok(());
    }

    let port = parsed.port_or_known_default().unwrap_or(80);
    let addrs = tokio::net::lookup_host((host_clean, port))
        .await
        .map_err(|error| {
            bifrost_core::BifrostError::Network(format!(
                "resolve remote image host failed: {error}"
            ))
        })?;
    let mut resolved_any = false;
    for sock in addrs {
        resolved_any = true;
        if is_private_or_internal_ip(sock.ip()) {
            return Err(bifrost_core::BifrostError::Config(format!(
                "remote image URL resolved to blocked private/internal IP {} (SSRF protection)",
                sock.ip()
            )));
        }
    }
    if !resolved_any {
        return Err(bifrost_core::BifrostError::Network(
            "remote image host resolved to no addresses".to_string(),
        ));
    }
    Ok(())
}

#[cfg(test)]
async fn upload_remote_image(
    feishu: &FeishuProvider,
    provider: &ImProviderConfig,
    source: &str,
) -> bifrost_core::Result<String> {
    upload_remote_image_with_policy(feishu, provider, source, &MarkdownImagePolicy::default()).await
}

async fn upload_remote_image_with_policy(
    feishu: &FeishuProvider,
    provider: &ImProviderConfig,
    source: &str,
    policy: &MarkdownImagePolicy,
) -> bifrost_core::Result<String> {
    let mut current_url = Url::parse(source).map_err(|error| {
        bifrost_core::BifrostError::Config(format!("invalid remote image URL: {error}"))
    })?;
    #[cfg(test)]
    let allow_loopback = policy.allow_loopback_remote_for_test;
    #[cfg(not(test))]
    let _ = policy;

    let http = bifrost_core::outbound_reqwest_client_builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(30))
        .build()
        .map_err(|error| {
            bifrost_core::BifrostError::Network(format!("build image downloader failed: {error}"))
        })?;

    let mut response = None;
    for redirect_step in 0..=MAX_REMOTE_IMAGE_REDIRECTS {
        #[cfg(test)]
        validate_remote_image_url(&current_url, allow_loopback).await?;
        #[cfg(not(test))]
        validate_remote_image_url(&current_url).await?;

        let resp = http
            .get(current_url.as_str())
            .timeout(Duration::from_secs(30))
            .send()
            .await
            .map_err(|error| {
                bifrost_core::BifrostError::Network(format!(
                    "download remote image failed: {}",
                    bifrost_core::format_reqwest_error(&error)
                ))
            })?;
        if resp.status().is_redirection() {
            if redirect_step == MAX_REMOTE_IMAGE_REDIRECTS {
                return Err(bifrost_core::BifrostError::Network(
                    "remote image exceeded maximum redirect hops".to_string(),
                ));
            }
            let location = resp
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|v| v.to_str().ok())
                .ok_or_else(|| {
                    bifrost_core::BifrostError::Network(
                        "remote image redirect missing Location header".to_string(),
                    )
                })?;
            current_url = current_url.join(location).map_err(|error| {
                bifrost_core::BifrostError::Config(format!(
                    "invalid remote image redirect URL: {error}"
                ))
            })?;
            continue;
        }
        response = Some(resp);
        break;
    }
    let response = response.ok_or_else(|| {
        bifrost_core::BifrostError::Network("remote image download did not complete".to_string())
    })?;
    let parsed = current_url;
    if !response.status().is_success() {
        return Err(bifrost_core::BifrostError::Network(format!(
            "download remote image returned HTTP {}",
            response.status()
        )));
    }
    let content_type = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .map(|value| value.split(';').next().unwrap_or(value).trim().to_string());
    if content_type
        .as_deref()
        .is_some_and(|value| !value.starts_with("image/"))
    {
        return Err(bifrost_core::BifrostError::Network(
            "remote Markdown image did not return an image Content-Type".to_string(),
        ));
    }
    if response
        .content_length()
        .is_some_and(|length| length > MAX_IMAGE_BYTES)
    {
        return Err(bifrost_core::BifrostError::Config(format!(
            "remote Markdown image exceeds {MAX_IMAGE_BYTES} bytes"
        )));
    }
    let mut bytes = Vec::new();
    let mut body = response.bytes_stream();
    while let Some(chunk) = body.next().await {
        let chunk = chunk.map_err(|error| {
            bifrost_core::BifrostError::Network(format!("read remote image failed: {error}"))
        })?;
        if bytes.len().saturating_add(chunk.len()) > MAX_IMAGE_BYTES as usize {
            return Err(bifrost_core::BifrostError::Config(format!(
                "remote Markdown image exceeds {MAX_IMAGE_BYTES} bytes"
            )));
        }
        bytes.extend_from_slice(&chunk);
    }
    if bytes.is_empty() {
        return Err(bifrost_core::BifrostError::Config(
            "remote Markdown image is empty".to_string(),
        ));
    }
    let mut hasher = Sha1::new();
    hasher.update(source.as_bytes());
    hasher.update(&bytes);
    let digest = format!("{:x}", hasher.finalize());
    let cache_key = format!("{}:remote:{digest}", provider.id);
    if let Some(image_key) = cached_image_key(&cache_key) {
        return Ok(image_key);
    }
    let file_name = parsed
        .path_segments()
        .and_then(|mut parts| parts.next_back())
        .filter(|value| !value.is_empty())
        .unwrap_or("agent-remote-image.png");
    let uploaded = feishu
        .upload_image(
            provider,
            "message",
            file_name,
            bytes,
            content_type.as_deref(),
        )
        .await?;
    cache_image_key(cache_key, uploaded.image_key.clone());
    Ok(uploaded.image_key)
}

fn resolve_local_path(destination: &str, base_dir: Option<&Path>) -> Option<PathBuf> {
    if let Some(path) = destination.strip_prefix("file://") {
        return Some(PathBuf::from(path));
    }
    let path = PathBuf::from(destination);
    if path.is_absolute() {
        Some(path)
    } else {
        base_dir.map(|base| base.join(path))
    }
}

fn detect_code_fence(trimmed: &str) -> Option<String> {
    let marker = trimmed.chars().next()?;
    if marker != '`' && marker != '~' {
        return None;
    }
    let length = trimmed.chars().take_while(|value| *value == marker).count();
    (length >= 3).then(|| trimmed[..length].to_string())
}

fn markdown_destination(raw: &str) -> &str {
    let trimmed = raw.trim();
    let trimmed = trimmed
        .strip_prefix('<')
        .and_then(|value| value.strip_suffix('>'))
        .unwrap_or(trimmed);
    trimmed
        .split_once(" \"")
        .or_else(|| trimmed.split_once(" '"))
        .map(|(path, _)| path.trim())
        .unwrap_or(trimmed)
}

fn mime_type_for_path(path: &Path) -> Option<&'static str> {
    match path
        .extension()
        .and_then(|value| value.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase()
        .as_str()
    {
        "png" => Some("image/png"),
        "jpg" | "jpeg" => Some("image/jpeg"),
        "gif" => Some("image/gif"),
        "webp" => Some("image/webp"),
        "bmp" => Some("image/bmp"),
        "ico" => Some("image/x-icon"),
        "tif" | "tiff" => Some("image/tiff"),
        "heic" => Some("image/heic"),
        _ => None,
    }
}

fn failed_image_markdown(alt: &str) -> String {
    let label = if alt.trim().is_empty() {
        "图片"
    } else {
        alt.trim()
    };
    format!("[{label} 未能上传]")
}

fn safe_image_source(source: &str) -> String {
    if source.starts_with("http://") || source.starts_with("https://") {
        Url::parse(source)
            .ok()
            .and_then(|url| url.host_str().map(str::to_string))
            .unwrap_or_else(|| "remote-url".to_string())
    } else {
        Path::new(source)
            .file_name()
            .and_then(|value| value.to_str())
            .unwrap_or("local-image")
            .to_string()
    }
}

fn cached_image_key(key: &str) -> Option<String> {
    IMAGE_KEY_CACHE
        .get_or_init(|| Mutex::new(HashMap::new()))
        .lock()
        .ok()
        .and_then(|cache| cache.get(key).cloned())
}

fn cache_image_key(key: String, image_key: String) {
    if let Ok(mut cache) = IMAGE_KEY_CACHE
        .get_or_init(|| Mutex::new(HashMap::new()))
        .lock()
    {
        insert_image_key(&mut cache, key, image_key);
    }
}

fn insert_image_key(cache: &mut HashMap<String, String>, key: String, image_key: String) {
    if cache.len() >= MAX_IMAGE_CACHE_ENTRIES && !cache.contains_key(&key) {
        if let Some(eviction_key) = cache.keys().next().cloned() {
            cache.remove(&eviction_key);
        }
    }
    cache.insert(key, image_key);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::im_gateway::progress_card::tests::{
        mock_feishu_provider, spawn_mock_feishu_progress_server,
    };

    #[test]
    fn markdown_destination_strips_wrappers_and_titles() {
        assert_eq!(markdown_destination("<./chart.png>"), "./chart.png");
        assert_eq!(markdown_destination("./chart.png \"Chart\""), "./chart.png");
        assert_eq!(markdown_destination("./chart.png 'Chart'"), "./chart.png");
    }

    #[test]
    fn fallback_does_not_expose_image_source() {
        assert_eq!(failed_image_markdown("chart"), "[chart 未能上传]");
        assert_eq!(failed_image_markdown(" "), "[图片 未能上传]");
        assert_eq!(
            safe_image_source("https://example.com/private/chart.png?token=secret"),
            "example.com"
        );
        assert_eq!(safe_image_source("https://"), "remote-url");
        assert_eq!(safe_image_source("/private/path/chart.png"), "chart.png");
        assert_eq!(safe_image_source("/"), "local-image");
    }

    #[test]
    fn local_path_and_mime_helpers_cover_supported_variants() {
        let base = Path::new("/runner");
        let absolute = std::env::temp_dir().join("b.jpg");
        assert_eq!(
            resolve_local_path("file:///tmp/a.png", None),
            Some(PathBuf::from("/tmp/a.png"))
        );
        assert_eq!(
            resolve_local_path(absolute.to_str().expect("UTF-8 temp path"), None),
            Some(absolute)
        );
        assert_eq!(
            resolve_local_path("c.gif", Some(base)),
            Some(PathBuf::from("/runner/c.gif"))
        );
        assert_eq!(resolve_local_path("c.gif", None), None);

        for (name, expected) in [
            ("a.png", Some("image/png")),
            ("a.JPG", Some("image/jpeg")),
            ("a.jpeg", Some("image/jpeg")),
            ("a.gif", Some("image/gif")),
            ("a.webp", Some("image/webp")),
            ("a.bmp", Some("image/bmp")),
            ("a.ico", Some("image/x-icon")),
            ("a.tif", Some("image/tiff")),
            ("a.tiff", Some("image/tiff")),
            ("a.heic", Some("image/heic")),
            ("a.bin", None),
        ] {
            assert_eq!(mime_type_for_path(Path::new(name)), expected, "{name}");
        }
    }

    #[test]
    fn image_cache_is_bounded_and_updates_existing_keys() {
        // Capacity pressure must not evict images used by concurrent async tests.
        let mut cache = HashMap::new();
        let prefix = format!("bounded-cache-{}", std::process::id());
        for index in 0..=MAX_IMAGE_CACHE_ENTRIES {
            insert_image_key(
                &mut cache,
                format!("{prefix}-{index}"),
                format!("img_{index}"),
            );
        }
        insert_image_key(
            &mut cache,
            format!("{prefix}-256"),
            "img_updated".to_string(),
        );
        assert_eq!(
            cache.get(&format!("{prefix}-256")).map(String::as_str),
            Some("img_updated")
        );
        assert_eq!(cache.len(), MAX_IMAGE_CACHE_ENTRIES);
    }

    #[test]
    fn updating_image_key_at_capacity_preserves_other_images() {
        let mut cache = HashMap::new();
        for index in 0..MAX_IMAGE_CACHE_ENTRIES {
            insert_image_key(&mut cache, format!("key-{index}"), format!("img_{index}"));
        }
        let before = cache.clone();
        insert_image_key(&mut cache, "key-128".to_string(), "img_updated".to_string());
        assert_eq!(cache.len(), MAX_IMAGE_CACHE_ENTRIES);
        for (key, value) in before {
            let expected = if key == "key-128" {
                "img_updated"
            } else {
                value.as_str()
            };
            assert_eq!(cache.get(&key).map(String::as_str), Some(expected));
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn existing_image_key_and_fenced_example_do_not_upload() {
        let server = spawn_mock_feishu_progress_server().await;
        let provider = mock_feishu_provider(&server.base_url);
        let markdown = "![ready](img_v3_existing)\n```md\n![sample](./missing.png)\n```";

        let rendered =
            render_markdown_images(&FeishuProvider::new(), &provider, markdown, None).await;

        assert_eq!(rendered, markdown);
        assert!(server
            .image_upload_payloads
            .lock()
            .expect("image upload payloads lock")
            .is_empty());
    }

    #[tokio::test(flavor = "current_thread")]
    async fn missing_local_image_degrades_only_the_image() {
        let server = spawn_mock_feishu_progress_server().await;
        let provider = mock_feishu_provider(&server.base_url);
        let temp = tempfile::tempdir().expect("temp image dir");

        let rendered = render_markdown_images(
            &FeishuProvider::new(),
            &provider,
            "before ![chart](missing.png) after",
            Some(temp.path()),
        )
        .await;

        assert_eq!(rendered, "before [chart 未能上传] after");
        assert!(server
            .image_upload_payloads
            .lock()
            .expect("image upload payloads lock")
            .is_empty());
    }

    #[tokio::test(flavor = "current_thread")]
    async fn relative_image_without_base_directory_degrades() {
        let server = spawn_mock_feishu_progress_server().await;
        let provider = mock_feishu_provider(&server.base_url);
        let rendered = render_markdown_images(
            &FeishuProvider::new(),
            &provider,
            "![relative](chart.png)",
            None,
        )
        .await;
        assert_eq!(rendered, "[relative 未能上传]");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn directory_and_oversized_local_images_are_rejected() {
        let server = spawn_mock_feishu_progress_server().await;
        let provider = mock_feishu_provider(&server.base_url);
        let temp = tempfile::tempdir().expect("temp image dir");
        let oversized = temp.path().join("oversized.png");
        std::fs::File::create(&oversized)
            .unwrap()
            .set_len(MAX_IMAGE_BYTES + 1)
            .unwrap();
        let markdown = format!(
            "![directory]({})\n![oversized]({})",
            temp.path().display(),
            oversized.display()
        );
        let rendered =
            render_markdown_images(&FeishuProvider::new(), &provider, &markdown, None).await;
        assert_eq!(rendered, "[directory 未能上传]\n[oversized 未能上传]");
        assert!(server.image_upload_payloads.lock().unwrap().is_empty());
    }

    #[tokio::test(flavor = "current_thread")]
    async fn file_url_and_absolute_local_path_upload_and_cache() {
        let server = spawn_mock_feishu_progress_server().await;
        let mut provider = mock_feishu_provider(&server.base_url);
        provider.id = "feishu-local-variants-test".to_string();
        let temp = tempfile::tempdir().expect("temp image dir");
        let path = temp.path().join("variant.PNG");
        tokio::fs::write(&path, b"variant-image").await.unwrap();
        let markdown = format!(
            "![file](file://{})\n![absolute]({})",
            path.display(),
            path.display()
        );
        let rendered =
            render_markdown_images(&FeishuProvider::new(), &provider, &markdown, None).await;
        assert_eq!(
            rendered,
            "![file](img_v3_progress_inline)\n![absolute](img_v3_progress_inline)"
        );
        assert_eq!(server.image_upload_payloads.lock().unwrap().len(), 1);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn remote_image_is_downloaded_uploaded_and_cached() {
        let server = spawn_mock_feishu_progress_server().await;
        let mut provider = mock_feishu_provider(&server.base_url);
        provider.id = "feishu-remote-image-test".to_string();
        let origin = server
            .base_url
            .strip_suffix("/open-apis")
            .expect("mock origin");
        let markdown = format!("![remote]({origin}/remote.png)");
        let policy = MarkdownImagePolicy {
            allow_loopback_remote_for_test: true,
            ..Default::default()
        };

        let first = render_markdown_images_with_policy(
            &FeishuProvider::new(),
            &provider,
            &markdown,
            None,
            &policy,
        )
        .await;
        let second = render_markdown_images_with_policy(
            &FeishuProvider::new(),
            &provider,
            &markdown,
            None,
            &policy,
        )
        .await;

        assert_eq!(first, "![remote](img_v3_progress_inline)");
        assert_eq!(second, first);
        assert_eq!(
            server
                .image_upload_payloads
                .lock()
                .expect("image upload payloads lock")
                .len(),
            1
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn oversized_remote_image_is_rejected_before_body_buffering() {
        let server = spawn_mock_feishu_progress_server().await;
        let mut provider = mock_feishu_provider(&server.base_url);
        provider.id = "feishu-oversized-remote-image-test".to_string();
        let origin = server
            .base_url
            .strip_suffix("/open-apis")
            .expect("mock origin");
        let policy = MarkdownImagePolicy {
            allow_loopback_remote_for_test: true,
            ..Default::default()
        };

        let rendered = render_markdown_images_with_policy(
            &FeishuProvider::new(),
            &provider,
            &format!("![large]({origin}/too-large.png)"),
            None,
            &policy,
        )
        .await;

        assert_eq!(rendered, "[large 未能上传]");
        assert!(server
            .image_upload_payloads
            .lock()
            .expect("image upload payloads lock")
            .is_empty());
    }

    #[tokio::test(flavor = "current_thread")]
    async fn remote_http_content_type_and_empty_body_errors_degrade() {
        let server = spawn_mock_feishu_progress_server().await;
        let mut provider = mock_feishu_provider(&server.base_url);
        provider.id = "feishu-remote-errors-test".to_string();
        let origin = server.base_url.strip_suffix("/open-apis").unwrap();
        let markdown = format!(
            "![missing]({origin}/missing.png)\n![text]({origin}/not-image.png)\n![empty]({origin}/empty.png)"
        );
        let policy = MarkdownImagePolicy {
            allow_loopback_remote_for_test: true,
            ..Default::default()
        };
        let rendered = render_markdown_images_with_policy(
            &FeishuProvider::new(),
            &provider,
            &markdown,
            None,
            &policy,
        )
        .await;
        assert_eq!(
            rendered,
            "[missing 未能上传]\n[text 未能上传]\n[empty 未能上传]"
        );
        assert!(server.image_upload_payloads.lock().unwrap().is_empty());
    }

    #[tokio::test(flavor = "current_thread")]
    async fn invalid_and_non_http_remote_urls_are_rejected() {
        let server = spawn_mock_feishu_progress_server().await;
        let provider = mock_feishu_provider(&server.base_url);
        assert!(
            upload_remote_image(&FeishuProvider::new(), &provider, "not a url")
                .await
                .is_err()
        );
        assert!(
            upload_remote_image(&FeishuProvider::new(), &provider, "ftp://example.com/a.png")
                .await
                .is_err()
        );
        let unused_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let unused_address = unused_listener.local_addr().unwrap();
        drop(unused_listener);
        assert!(upload_remote_image(
            &FeishuProvider::new(),
            &provider,
            &format!("http://{unused_address}/unreachable.png"),
        )
        .await
        .is_err());
    }

    #[tokio::test(flavor = "current_thread")]
    async fn ssrf_blocks_loopback_rfc1918_link_local_and_ipv6_internal_urls() {
        let server = spawn_mock_feishu_progress_server().await;
        let mut provider = mock_feishu_provider(&server.base_url);
        provider.id = "feishu-ssrf-test".to_string();
        let origin = server.base_url.strip_suffix("/open-apis").unwrap();

        // Even a live local mock server returning a valid PNG must be blocked under default policy.
        let rendered = render_markdown_images(
            &FeishuProvider::new(),
            &provider,
            &format!("![loopback]({origin}/remote.png)"),
            None,
        )
        .await;
        assert_eq!(rendered, "[loopback 未能上传]");
        assert!(server.image_upload_payloads.lock().unwrap().is_empty());

        for blocked in [
            "http://127.0.0.1/a.png",
            "http://localhost/a.png",
            "http://sub.localhost/a.png",
            "http://metadata.internal/a.png",
            "http://10.0.0.1/a.png",
            "http://172.16.0.5/a.png",
            "http://192.168.1.10/a.png",
            "http://169.254.169.254/latest/meta-data/",
            "http://100.64.0.1/a.png",
            "http://0.0.0.0/a.png",
            "http://[::1]/a.png",
            "http://[fe80::1]/a.png",
            "http://[fc00::1]/a.png",
            "http://[::ffff:127.0.0.1]/a.png",
            "http://[::ffff:10.0.0.1]/a.png",
        ] {
            let parsed = Url::parse(blocked).expect("valid test url");
            let err = validate_remote_image_url(&parsed, false).await;
            assert!(err.is_err(), "expected SSRF block for {blocked}");
        }

        // Public IP literal is allowed by IP validation.
        let public = Url::parse("https://93.184.216.34/chart.png").unwrap();
        assert!(validate_remote_image_url(&public, false).await.is_ok());

        // Cover additional IPv4/IPv6 private/reserved predicates, unrestricted local policy,
        // non-HTTP scheme, and unresolvable DNS error paths.
        assert!(is_private_or_internal_ip(
            "255.255.255.255".parse().unwrap()
        ));
        assert!(is_private_or_internal_ip("224.0.0.1".parse().unwrap()));
        assert!(is_private_or_internal_ip("198.18.0.1".parse().unwrap()));
        assert!(is_private_or_internal_ip("192.0.2.1".parse().unwrap()));
        assert!(is_private_or_internal_ip("::".parse().unwrap()));
        assert!(is_private_or_internal_ip("ff02::1".parse().unwrap()));
        assert!(!is_private_or_internal_ip(
            "2606:2800:220:1::1".parse().unwrap()
        ));
        assert!(is_local_image_path_allowed(
            Path::new("/anywhere/file.png"),
            None,
            &MarkdownImagePolicy::default(),
        ));
        let ftp = Url::parse("ftp://example.com/a.png").unwrap();
        assert!(validate_remote_image_url(&ftp, false).await.is_err());
        let bad_dns = Url::parse("https://nonexistent.invalid.localtest/a.png").unwrap();
        assert!(validate_remote_image_url(&bad_dns, false).await.is_err());
    }

    #[tokio::test(flavor = "current_thread")]
    async fn restricted_non_owner_policy_allows_workspace_and_blocks_private_home_paths() {
        let server = spawn_mock_feishu_progress_server().await;
        let mut provider = mock_feishu_provider(&server.base_url);
        provider.id = "feishu-local-policy-test".to_string();

        let ws = tempfile::tempdir().unwrap();
        let ws_img = ws.path().join("chart.png");
        tokio::fs::write(&ws_img, b"ws-png").await.unwrap();

        let policy = MarkdownImagePolicy {
            restrict_local_to_workspace: true,
            allowed_local_roots: vec![ws.path().to_path_buf()],
            allow_loopback_remote_for_test: false,
        };

        // Workspace image is allowed
        let ok_md = render_markdown_images_with_policy(
            &FeishuProvider::new(),
            &provider,
            "![chart](./chart.png)",
            Some(ws.path()),
            &policy,
        )
        .await;
        assert_eq!(ok_md, "![chart](img_v3_progress_inline)");

        // Simulated private path outside allowed workspace & temp dirs
        assert!(!is_local_image_path_allowed(
            Path::new("/Users/owner/.ssh/id_rsa"),
            Some(ws.path()),
            &policy,
        ));
        assert!(!is_local_image_path_allowed(
            Path::new("/Users/owner/.bifrost/secret.png"),
            Some(ws.path()),
            &policy,
        ));
        assert!(!is_local_image_path_allowed(
            Path::new("/Users/owner/Desktop/private-shot.png"),
            Some(ws.path()),
            &policy,
        ));

        // Bare `$HOME` passed as workspace root must not open private paths
        if let Some(home) = dirs::home_dir() {
            let broad_policy = MarkdownImagePolicy {
                restrict_local_to_workspace: true,
                allowed_local_roots: vec![home.clone(), home.join(".bifrost")],
                allow_loopback_remote_for_test: false,
            };
            assert!(!is_local_image_path_allowed(
                &home.join("private_screenshot.png"),
                Some(&home),
                &broad_policy,
            ));
        }

        // Actual restricted local upload rejects a file outside workspace/temp via real policy check
        #[cfg(unix)]
        {
            let restricted_empty = MarkdownImagePolicy {
                restrict_local_to_workspace: true,
                allowed_local_roots: Vec::new(),
                allow_loopback_remote_for_test: false,
            };
            assert!(upload_local_image_with_policy(
                &FeishuProvider::new(),
                &provider,
                PathBuf::from("/etc/hosts"),
                None,
                &restricted_empty,
            )
            .await
            .is_err());
        }

        // Remote redirect chain: valid redirect works (with loopback test flag),
        // missing Location & excessive redirects fail cleanly.
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let origin = server
            .base_url
            .strip_suffix("/open-apis")
            .unwrap()
            .to_string();
        let redirect_task = tokio::spawn(async move {
            for _ in 0..8 {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let origin = origin.clone();
                tokio::spawn(async move {
                    let mut buf = [0u8; 1024];
                    let n = stream.read(&mut buf).await.unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let resp = if req.contains("GET /to-img ") {
                        format!("HTTP/1.1 302 Found\r\nLocation: {origin}/remote.png\r\nContent-Length: 0\r\n\r\n")
                    } else if req.contains("GET /no-loc ") {
                        "HTTP/1.1 302 Found\r\nContent-Length: 0\r\n\r\n".to_string()
                    } else {
                        "HTTP/1.1 302 Found\r\nLocation: /loop\r\nContent-Length: 0\r\n\r\n"
                            .to_string()
                    };
                    let _ = stream.write_all(resp.as_bytes()).await;
                });
            }
        });

        let loopback_policy = MarkdownImagePolicy {
            allow_loopback_remote_for_test: true,
            ..Default::default()
        };
        assert!(upload_remote_image_with_policy(
            &FeishuProvider::new(),
            &provider,
            &format!("http://{addr}/to-img"),
            &loopback_policy,
        )
        .await
        .is_ok());
        assert!(upload_remote_image_with_policy(
            &FeishuProvider::new(),
            &provider,
            &format!("http://{addr}/no-loc"),
            &loopback_policy,
        )
        .await
        .is_err());
        assert!(upload_remote_image_with_policy(
            &FeishuProvider::new(),
            &provider,
            &format!("http://{addr}/loop"),
            &loopback_policy,
        )
        .await
        .is_err());
        redirect_task.abort();
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "current_thread")]
    async fn unreadable_local_image_returns_a_read_error() {
        use std::os::unix::fs::PermissionsExt;

        let server = spawn_mock_feishu_progress_server().await;
        let provider = mock_feishu_provider(&server.base_url);
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("unreadable.png");
        tokio::fs::write(&path, b"image").await.unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o000)).unwrap();

        let result = upload_local_image(&FeishuProvider::new(), &provider, path.clone()).await;

        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        assert!(result.is_err());
    }

    #[tokio::test(flavor = "current_thread")]
    async fn truncated_chunked_remote_image_returns_a_body_read_error() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let task = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut request = [0u8; 1024];
            let _ = stream.read(&mut request).await;
            stream
                .write_all(
                    b"HTTP/1.1 200 OK\r\ncontent-type: image/png\r\ntransfer-encoding: chunked\r\nconnection: close\r\n\r\n10\r\nabc",
                )
                .await
                .unwrap();
            let _ = stream.shutdown().await;
        });
        let server = spawn_mock_feishu_progress_server().await;
        let provider = mock_feishu_provider(&server.base_url);

        let result = upload_remote_image_with_policy(
            &FeishuProvider::new(),
            &provider,
            &format!("http://{address}/truncated.png"),
            &MarkdownImagePolicy {
                allow_loopback_remote_for_test: true,
                ..Default::default()
            },
        )
        .await;

        assert!(result.is_err());
        task.await.unwrap();
    }
}
