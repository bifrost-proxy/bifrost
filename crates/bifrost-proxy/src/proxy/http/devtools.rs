use std::sync::OnceLock;

use bifrost_admin::{
    devtools::{DevtoolsMode as AdminDevtoolsMode, MatchedDevtoolsRule, RegisterPageInput},
    AdminState, TrafficRecord,
};
use bifrost_core::protocol::Protocol;
use bytes::Bytes;
use hyper::{header::HeaderName, Uri};
use regex::{Captures, Regex};
use url::Url;

use crate::server::{DevtoolsInjectMode, DevtoolsMode, DevtoolsRule, ResolvedRules};

pub(super) const DEVTOOLS_CLIENT_REQ_ID_HEADER: &str = "x-bifrost-client-request-id";
pub(super) const DEVTOOLS_CLIENT_REQ_ID_QUERY: &str = "__bifrost_client_req_id";

pub(super) fn take_devtools_client_req_id(headers: &mut hyper::HeaderMap) -> Option<String> {
    let name = HeaderName::from_static(DEVTOOLS_CLIENT_REQ_ID_HEADER);
    let value = headers
        .get(&name)
        .and_then(|value| value.to_str().ok())
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty());
    headers.remove(&name);
    value
}

pub(super) fn take_devtools_client_req_id_from_uri(uri: &mut Uri) -> Option<String> {
    if !uri.to_string().contains(DEVTOOLS_CLIENT_REQ_ID_QUERY) {
        return None;
    }

    if uri.scheme().is_some() {
        return take_devtools_client_req_id_from_absolute_uri(uri);
    }

    take_devtools_client_req_id_from_path_query(uri)
}

pub(super) fn strip_devtools_client_req_id_from_url(url: &str) -> String {
    if !url.contains(DEVTOOLS_CLIENT_REQ_ID_QUERY) {
        return url.to_string();
    }
    let Ok(mut parsed) = Url::parse(url) else {
        return url.to_string();
    };
    let Some((_, next_query)) = strip_devtools_client_req_id_query(parsed.query()) else {
        return url.to_string();
    };
    parsed.set_query(next_query.as_deref());
    parsed.to_string()
}

fn take_devtools_client_req_id_from_absolute_uri(uri: &mut Uri) -> Option<String> {
    let mut parsed = Url::parse(&uri.to_string()).ok()?;
    let (client_req_id, next_query) = strip_devtools_client_req_id_query(parsed.query())?;
    parsed.set_query(next_query.as_deref());
    if let Ok(next_uri) = parsed.as_str().parse::<Uri>() {
        *uri = next_uri;
        Some(client_req_id)
    } else {
        None
    }
}

fn take_devtools_client_req_id_from_path_query(uri: &mut Uri) -> Option<String> {
    let path = uri.path().to_string();
    let (client_req_id, next_query) = strip_devtools_client_req_id_query(uri.query())?;
    let next_path_query = match next_query {
        Some(query) if !query.is_empty() => format!("{path}?{query}"),
        _ => path,
    };
    if let Ok(next_uri) = next_path_query.parse::<Uri>() {
        *uri = next_uri;
        Some(client_req_id)
    } else {
        None
    }
}

fn strip_devtools_client_req_id_query(query: Option<&str>) -> Option<(String, Option<String>)> {
    let query = query?;
    let mut client_req_id: Option<String> = None;
    let mut kept_segments: Vec<&str> = Vec::new();
    for segment in query.split('&') {
        if segment.is_empty() {
            continue;
        }
        let (raw_key, raw_val) = match segment.split_once('=') {
            Some((k, v)) => (k, Some(v)),
            None => (segment, None),
        };
        let decoded_key = url::form_urlencoded::parse(raw_key.as_bytes())
            .next()
            .map(|(k, _)| k.into_owned())
            .unwrap_or_else(|| raw_key.to_string());
        if decoded_key == DEVTOOLS_CLIENT_REQ_ID_QUERY {
            if let Some(val) = raw_val {
                let decoded_val = url::form_urlencoded::parse(format!("v={val}").as_bytes())
                    .next()
                    .map(|(_, v)| v.trim().to_string())
                    .unwrap_or_else(|| val.trim().to_string());
                if !decoded_val.is_empty() && client_req_id.is_none() {
                    client_req_id = Some(decoded_val);
                }
            }
            continue;
        }
        kept_segments.push(segment);
    }
    let client_req_id = client_req_id?;
    let next_query = if kept_segments.is_empty() {
        None
    } else {
        Some(kept_segments.join("&"))
    };
    Some((client_req_id, next_query))
}

pub(super) fn is_devtools_client_req_id_header(name: &str) -> bool {
    name.eq_ignore_ascii_case(DEVTOOLS_CLIENT_REQ_ID_HEADER)
}

pub(super) fn attach_devtools_client_req_id(
    record: &mut TrafficRecord,
    client_req_id: &Option<String>,
) {
    if record.is_replay {
        return;
    }
    record.devtools_client_req_id = client_req_id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToString::to_string);
}

pub(super) fn devtools_bridge_requested(rules: &ResolvedRules) -> bool {
    effective_devtools_rule(rules)
        .as_ref()
        .map(|rule| {
            !rule.deny
                && matches!(
                    rule.inject,
                    DevtoolsInjectMode::Auto | DevtoolsInjectMode::Bridge
                )
        })
        .unwrap_or(false)
}

pub(super) fn devtools_bridge_applicable_for_request(
    rules: &ResolvedRules,
    req_headers: &[(String, String)],
) -> bool {
    if !devtools_bridge_requested(rules) {
        return false;
    }
    for (name, value) in req_headers {
        if name.eq_ignore_ascii_case("sec-fetch-dest") {
            let dest = value.trim().to_ascii_lowercase();
            if !dest.is_empty()
                && !matches!(
                    dest.as_str(),
                    "document" | "iframe" | "frame" | "fencedframe" | "portal"
                )
            {
                return false;
            }
        } else if name.eq_ignore_ascii_case("x-requested-with")
            && value.trim().eq_ignore_ascii_case("xmlhttprequest")
        {
            return false;
        }
    }
    true
}

pub(super) fn relax_csp_for_devtools(
    headers: &mut hyper::HeaderMap,
    rules: &ResolvedRules,
) -> Option<String> {
    let allow_eval = effective_devtools_rule(rules)
        .map(|rule| matches!(rule.mode, DevtoolsMode::Control))
        .unwrap_or(true);
    let csp_name = HeaderName::from_static("content-security-policy");
    let existing_values: Vec<String> = headers
        .get_all(&csp_name)
        .iter()
        .filter_map(|v| v.to_str().ok().map(str::to_string))
        .collect();
    if existing_values.is_empty() {
        return None;
    }

    let mut extracted_nonce: Option<String> = None;
    let mut updated_values: Vec<hyper::header::HeaderValue> =
        Vec::with_capacity(existing_values.len());
    for raw_csp in existing_values {
        let (rewritten, nonce) = rewrite_single_csp_for_devtools(&raw_csp, allow_eval);
        if extracted_nonce.is_none() {
            extracted_nonce = nonce;
        }
        if let Ok(val) = hyper::header::HeaderValue::from_str(&rewritten) {
            updated_values.push(val);
        }
    }
    if !updated_values.is_empty() {
        headers.remove(&csp_name);
        for val in updated_values {
            headers.append(&csp_name, val);
        }
    }
    extracted_nonce
}

fn rewrite_single_csp_for_devtools(csp: &str, allow_eval: bool) -> (String, Option<String>) {
    let mut directives: Vec<(String, Vec<String>)> = Vec::new();
    for segment in csp.split(';') {
        let trimmed = segment.trim();
        if trimmed.is_empty() {
            continue;
        }
        let mut tokens = trimmed.split_whitespace();
        let Some(name) = tokens.next() else {
            continue;
        };
        let values: Vec<String> = tokens.map(str::to_string).collect();
        directives.push((name.to_string(), values));
    }

    let find_idx = |directives: &[(String, Vec<String>)], target: &str| {
        directives
            .iter()
            .position(|(name, _)| name.eq_ignore_ascii_case(target))
    };

    let mut extracted_nonce: Option<String> = None;
    let script_target_idx = find_idx(&directives, "script-src-elem")
        .or_else(|| find_idx(&directives, "script-src"))
        .or_else(|| find_idx(&directives, "default-src"));

    if let Some(idx) = script_target_idx {
        let values = &mut directives[idx].1;
        for token in values.iter() {
            if let Some(inner) = token
                .strip_prefix("'nonce-")
                .and_then(|s| s.strip_suffix('\''))
            {
                if !inner.is_empty() {
                    extracted_nonce = Some(inner.to_string());
                    break;
                }
            }
        }
        if extracted_nonce.is_none()
            && !values
                .iter()
                .any(|v| v.eq_ignore_ascii_case("'unsafe-inline'"))
        {
            values.retain(|v| !v.eq_ignore_ascii_case("'none'"));
            values.push("'unsafe-inline'".to_string());
        }
    }

    if allow_eval {
        if let Some(idx) =
            find_idx(&directives, "script-src").or_else(|| find_idx(&directives, "default-src"))
        {
            let values = &mut directives[idx].1;
            if !values
                .iter()
                .any(|v| v.eq_ignore_ascii_case("'unsafe-eval'"))
            {
                values.retain(|v| !v.eq_ignore_ascii_case("'none'"));
                values.push("'unsafe-eval'".to_string());
            }
        }
    }

    if let Some(idx) =
        find_idx(&directives, "connect-src").or_else(|| find_idx(&directives, "default-src"))
    {
        let values = &mut directives[idx].1;
        values.retain(|v| !v.eq_ignore_ascii_case("'none'"));
        for required in ["'self'", "ws:", "wss:"] {
            if !values.iter().any(|v| v.eq_ignore_ascii_case(required)) {
                values.push(required.to_string());
            }
        }
    }

    let rebuilt = directives
        .into_iter()
        .map(|(name, values)| {
            if values.is_empty() {
                name
            } else {
                format!("{name} {}", values.join(" "))
            }
        })
        .collect::<Vec<_>>()
        .join("; ");
    (rebuilt, extracted_nonce)
}

fn effective_devtools_rule(rules: &ResolvedRules) -> Option<DevtoolsRule> {
    if let Some(rule) = rules.devtools.clone() {
        return Some(rule);
    }
    let matched = rules
        .rules
        .iter()
        .rev()
        .find(|rule| rule.protocol == Protocol::DevTools)?;
    Some(parse_devtools_rule_value(&matched.value))
}

fn parse_devtools_rule_value(value: &str) -> DevtoolsRule {
    let mut rule = DevtoolsRule {
        raw_value: value.to_string(),
        ..Default::default()
    };

    for part in value.split([',', '&']) {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        let (key, raw_value) = part.split_once('=').unwrap_or((part, "true"));
        let key = key.trim();
        let raw_value = raw_value.trim();
        match key {
            "mode" if raw_value.eq_ignore_ascii_case("control") => {
                rule.mode = DevtoolsMode::Control;
            }
            "mode" if raw_value.eq_ignore_ascii_case("read") => {
                rule.mode = DevtoolsMode::Read;
            }
            "inject" if raw_value.eq_ignore_ascii_case("bridge") => {
                rule.inject = DevtoolsInjectMode::Bridge;
            }
            "inject" if raw_value.eq_ignore_ascii_case("off") => {
                rule.inject = DevtoolsInjectMode::Off;
            }
            "inject" if raw_value.eq_ignore_ascii_case("auto") => {
                rule.inject = DevtoolsInjectMode::Auto;
            }
            "deny" => {
                rule.deny = matches!(
                    raw_value.to_ascii_lowercase().as_str(),
                    "1" | "true" | "yes" | "on"
                );
            }
            "evaluate_allowlist" => {
                rule.evaluate_allowlist = parse_devtools_evaluate_allowlist(raw_value);
            }
            _ => {}
        }
    }

    rule
}

fn parse_devtools_evaluate_allowlist(value: &str) -> Vec<String> {
    let trimmed = value.trim();
    let inner = trimmed
        .strip_prefix('[')
        .and_then(|value| value.strip_suffix(']'))
        .unwrap_or(trimmed);
    inner
        .split('|')
        .map(|item| item.trim().trim_matches('"').trim_matches('\''))
        .filter(|item| !item.is_empty())
        .map(|item| item.replace("\\\\", "\\"))
        .collect()
}

fn admin_devtools_mode(rule: &crate::server::DevtoolsRule) -> AdminDevtoolsMode {
    match rule.mode {
        crate::server::DevtoolsMode::Read => AdminDevtoolsMode::Read,
        crate::server::DevtoolsMode::Control => AdminDevtoolsMode::Control,
    }
}

fn devtools_matched_rule(rules: &ResolvedRules) -> Option<MatchedDevtoolsRule> {
    let effective_allowlist = effective_devtools_rule(rules)
        .map(|rule| rule.evaluate_allowlist)
        .unwrap_or_default();
    rules
        .rules
        .iter()
        .rev()
        .find(|rule| rule.protocol == Protocol::DevTools)
        .map(|rule| MatchedDevtoolsRule {
            pattern: rule.pattern.clone(),
            raw: rule.raw.clone(),
            line: rule.line,
            evaluate_allowlist: if effective_allowlist.is_empty() {
                parse_devtools_evaluate_allowlist_from_value(&rule.value)
            } else {
                effective_allowlist
            },
        })
}

fn parse_devtools_evaluate_allowlist_from_value(value: &str) -> Vec<String> {
    value
        .split([',', '&'])
        .find_map(|part| {
            let (key, raw_value) = part.trim().split_once('=')?;
            (key.trim() == "evaluate_allowlist")
                .then(|| parse_devtools_evaluate_allowlist(raw_value))
        })
        .unwrap_or_default()
}

fn origin_from_url(url: &str) -> String {
    Url::parse(url)
        .map(|parsed| {
            let scheme = parsed.scheme();
            let host = parsed.host_str().unwrap_or_default();
            if let Some(port) = parsed.port() {
                format!("{scheme}://{host}:{port}")
            } else {
                format!("{scheme}://{host}")
            }
        })
        .unwrap_or_default()
}

fn find_ascii_tag_open_end(html: &str, tag_name: &str) -> Option<usize> {
    let bytes = html.as_bytes();
    let needle = tag_name.as_bytes();
    let mut i = 0usize;
    while i + 1 + needle.len() <= bytes.len() {
        if bytes[i] == b'<'
            && bytes[i + 1..i + 1 + needle.len()].eq_ignore_ascii_case(needle)
            && bytes
                .get(i + 1 + needle.len())
                .map(|b| b.is_ascii_whitespace() || *b == b'>' || *b == b'/')
                .unwrap_or(false)
        {
            if let Some(rel_end) = html[i..].find('>') {
                return Some(i + rel_end + 1);
            }
        }
        i += 1;
    }
    None
}

fn insert_devtools_bridge_script(html: &str, script: &str) -> String {
    let mut out = html.to_string();
    if let Some(insert_at) = find_ascii_tag_open_end(&out, "head") {
        out.insert_str(insert_at, script);
        return out;
    }
    if let Some(insert_at) = find_ascii_tag_open_end(&out, "html") {
        out.insert_str(insert_at, script);
        return out;
    }
    format!("{script}{out}")
}

fn tag_should_skip_static_marking(tag_name: &str, tag: &str) -> bool {
    if tag_name.eq_ignore_ascii_case("script") {
        static SCRIPT_TYPE_RE: OnceLock<Regex> = OnceLock::new();
        let re = SCRIPT_TYPE_RE.get_or_init(|| {
            Regex::new(r#"(?is)\btype\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s>]+))"#)
                .expect("valid script type regex")
        });
        if let Some(caps) = re.captures(tag) {
            let val = caps
                .get(1)
                .or_else(|| caps.get(2))
                .or_else(|| caps.get(3))
                .map(|m| m.as_str().trim())
                .unwrap_or("");
            if val.eq_ignore_ascii_case("module") || val.eq_ignore_ascii_case("importmap") {
                return true;
            }
        }
    } else if tag_name.eq_ignore_ascii_case("link") {
        static LINK_REL_RE: OnceLock<Regex> = OnceLock::new();
        let re = LINK_REL_RE.get_or_init(|| {
            Regex::new(r#"(?is)\brel\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s>]+))"#)
                .expect("valid link rel regex")
        });
        if let Some(caps) = re.captures(tag) {
            let val = caps
                .get(1)
                .or_else(|| caps.get(2))
                .or_else(|| caps.get(3))
                .map(|m| m.as_str().to_ascii_lowercase())
                .unwrap_or_default();
            let tokens: Vec<&str> = val.split_whitespace().collect();
            let is_loadable = tokens.iter().any(|t| {
                matches!(
                    *t,
                    "stylesheet" | "preload" | "prefetch" | "modulepreload" | "icon" | "shortcut"
                )
            });
            let is_module = tokens.contains(&"modulepreload");
            if !is_loadable || is_module {
                return true;
            }
        }
    }
    false
}

fn mark_devtools_static_resource_urls(html: &str, page_id: &str, page_origin: &str) -> String {
    static SKIP_OR_RESOURCE_RE: OnceLock<Regex> = OnceLock::new();
    static RESOURCE_ATTR_RE: OnceLock<Regex> = OnceLock::new();

    let re = SKIP_OR_RESOURCE_RE.get_or_init(|| {
        Regex::new(
            r#"(?is)(<!--[\s\S]*?-->)|(<style\b[^>]*>[\s\S]*?</style>)|(<textarea\b[^>]*>[\s\S]*?</textarea>)|(<script\b[^>]*>)([\s\S]*?)(</script>)|<\s*(img|link|iframe|source|video|audio|track|embed|object)\b[^>]*>"#,
        )
        .expect("valid resource tag regex")
    });
    let attr_re = RESOURCE_ATTR_RE.get_or_init(|| {
        Regex::new(r#"(?is)\b(src|href|data|poster|srcset|imagesrcset)\s*=\s*("[^"]*"|'[^']*')"#)
            .expect("valid resource attr regex")
    });

    let mut counter = 0usize;
    let rewrite_tag_attrs = |tag_name: &str, tag: &str, counter: &mut usize| -> String {
        if tag_should_skip_static_marking(tag_name, tag) {
            return tag.to_string();
        }
        attr_re
            .replace_all(tag, |attr_caps: &Captures<'_>| {
                let name = attr_caps.get(1).map(|m| m.as_str()).unwrap_or("");
                let quoted = attr_caps.get(2).map(|m| m.as_str()).unwrap_or("\"\"");
                let quote = quoted
                    .chars()
                    .next()
                    .map(|ch| ch.to_string())
                    .unwrap_or_else(|| "\"".to_string());
                let value = quoted.get(1..quoted.len().saturating_sub(1)).unwrap_or("");
                *counter = counter.saturating_add(1);
                let marked = if name.eq_ignore_ascii_case("srcset")
                    || name.eq_ignore_ascii_case("imagesrcset")
                {
                    mark_srcset_value(value, page_id, page_origin, *counter)
                } else {
                    mark_resource_url(value, page_id, page_origin, *counter)
                };
                format!("{name}={quote}{marked}{quote}")
            })
            .into_owned()
    };

    re.replace_all(html, |caps: &Captures<'_>| {
        if caps.get(1).is_some() || caps.get(2).is_some() || caps.get(3).is_some() {
            return caps
                .get(0)
                .map(|m| m.as_str())
                .unwrap_or_default()
                .to_string();
        }
        if let Some(open_script) = caps.get(4) {
            let body = caps.get(5).map(|m| m.as_str()).unwrap_or_default();
            let close = caps.get(6).map(|m| m.as_str()).unwrap_or_default();
            let rewritten_open = rewrite_tag_attrs("script", open_script.as_str(), &mut counter);
            return format!("{rewritten_open}{body}{close}");
        }
        let tag_name = caps.get(7).map(|m| m.as_str()).unwrap_or("");
        let full_tag = caps.get(0).map(|m| m.as_str()).unwrap_or_default();
        rewrite_tag_attrs(tag_name, full_tag, &mut counter)
    })
    .into_owned()
}

fn mark_srcset_value(value: &str, page_id: &str, page_origin: &str, counter: usize) -> String {
    let mut parts: Vec<&str> = Vec::new();
    let bytes = value.as_bytes();
    let mut start = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b',' {
            let prev_is_ws = i > 0 && bytes[i - 1].is_ascii_whitespace();
            let next_is_ws = i + 1 < bytes.len() && bytes[i + 1].is_ascii_whitespace();
            let seg_has_ws = value[start..i].trim().contains(char::is_whitespace);
            if prev_is_ws || next_is_ws || seg_has_ws {
                parts.push(&value[start..i]);
                start = i + 1;
            }
        }
        i += 1;
    }
    if start <= value.len() {
        parts.push(&value[start..]);
    }
    parts
        .into_iter()
        .enumerate()
        .map(|(index, part)| {
            let trimmed = part.trim();
            if trimmed.is_empty() {
                return String::new();
            }
            let mut pieces = trimmed.splitn(2, char::is_whitespace);
            let url = pieces.next().unwrap_or_default();
            let descriptor = pieces.next().unwrap_or_default().trim();
            let marked =
                mark_resource_url(url, page_id, page_origin, counter.saturating_add(index));
            if descriptor.is_empty() {
                marked
            } else {
                format!("{marked} {descriptor}")
            }
        })
        .collect::<Vec<_>>()
        .join(", ")
}

fn mark_resource_url(value: &str, page_id: &str, page_origin: &str, counter: usize) -> String {
    let trimmed = value.trim();
    let lower = trimmed.to_ascii_lowercase();
    if trimmed.is_empty()
        || trimmed.starts_with('#')
        || lower.starts_with("data:")
        || lower.starts_with("blob:")
        || lower.starts_with("javascript:")
        || lower.starts_with("mailto:")
        || lower.starts_with("about:")
        || lower.starts_with("tel:")
        || lower.starts_with("ws:")
        || lower.starts_with("wss:")
        || trimmed.contains(DEVTOOLS_CLIENT_REQ_ID_QUERY)
    {
        return value.to_string();
    }

    if !resource_url_matches_page_origin(trimmed, page_origin) {
        return value.to_string();
    }

    let marker = format!("{page_id}-tag-{counter}");
    let hash_index = value.find('#');
    let (without_hash, hash) = match hash_index {
        Some(index) => (&value[..index], &value[index..]),
        None => (value, ""),
    };
    let separator = if without_hash.contains('?') { "&" } else { "?" };
    format!("{without_hash}{separator}{DEVTOOLS_CLIENT_REQ_ID_QUERY}={marker}{hash}")
}

fn resource_url_matches_page_origin(value: &str, page_origin: &str) -> bool {
    if page_origin.is_empty() {
        return false;
    }
    if value.starts_with("//") {
        return false;
    }
    if value.starts_with('/') || value.starts_with("./") || value.starts_with("../") {
        return true;
    }
    Url::parse(value)
        .map(|parsed| origin_from_url(parsed.as_str()) == page_origin)
        .unwrap_or(true)
}

fn devtools_bridge_script(page_id: &str, token: &str, csp_nonce: Option<&str>) -> String {
    let endpoint = format!("/_bifrost/api/devtools/bridge/{page_id}");
    let endpoint_json = serde_json::to_string(&endpoint).unwrap_or_else(|_| "\"\"".to_string());
    let page_id_json = serde_json::to_string(page_id).unwrap_or_else(|_| "\"\"".to_string());
    let token_json = serde_json::to_string(token).unwrap_or_else(|_| "\"\"".to_string());
    let nonce_attr = csp_nonce
        .map(|n| n.replace(['"', '\'', '>'], ""))
        .filter(|n| !n.is_empty())
        .map(|n| format!(" nonce=\"{n}\""))
        .unwrap_or_default();
    format!(
        r##"<script id="__bifrost_devtools_bridge__"{nonce_attr}>
(function() {{
  if (Object.prototype.hasOwnProperty.call(window, "__BIFROST_DEVTOOLS_BRIDGE__")) return;
  const endpoint = {endpoint_json};
  const token = {token_json};
  const pageId = {page_id_json};
  const bridgeWsUrls = (function() {{
    const isHttps = !!(location && location.protocol === "https:");
    const sameHost = (location && location.host) ? location.host : "";
    if (isHttps) {{
      return ["wss://" + (sameHost || "bifrost.local") + endpoint + "/ws"];
    }}
    const urls = ["ws://bifrost.local" + endpoint + "/ws"];
    if (sameHost && sameHost !== "bifrost.local") {{
      urls.push("ws://" + sameHost + endpoint + "/ws");
    }}
    return urls;
  }})();
  const clientReqHeader = "x-bifrost-client-request-id";
  const clientReqQuery = "__bifrost_client_req_id";
  const nativeFetch = window.fetch ? window.fetch.bind(window) : null;
  let bridgeSocket = null;
  let bridgeSocketReady = false;
  let bridgeSocketReconnectTimer = 0;
  let bridgeWsFailCount = 0;
  let bridgeTransport = "websocket";
  let httpPollTimer = 0;
  let httpPollBusy = false;
  let bridgeOutbox = [];
  let bridgeInflight = Object.create(null);
  let bridgeFlushTimer = 0;
  let bridgeSeq = 0;
  let consoleMsgSeq = 0;
  let domVersion = 0;
  let lastHelloArgs = null;
  let bridgeState = "connecting";
  const tabWindowNamePrefix = "__bifrost_devtools_tab_id__:";
  const tabStorageKey = "__bifrost_devtools_tab_id__";
  let tabId = "";
  try {{
    tabId = window.sessionStorage.getItem(tabStorageKey) || "";
    if (!tabId && window.name && window.name.indexOf(tabWindowNamePrefix) === 0) {{
      tabId = window.name.slice(tabWindowNamePrefix.length);
    }}
    if (!tabId) {{
      tabId = "tab_" + Math.random().toString(36).slice(2) + Date.now().toString(36);
      window.sessionStorage.setItem(tabStorageKey, tabId);
    }}
    if (!window.name || window.name.indexOf(tabWindowNamePrefix) === 0) {{
      window.name = tabWindowNamePrefix + tabId;
    }}
  }} catch (_) {{
    tabId = "tab_" + Math.random().toString(36).slice(2) + Date.now().toString(36);
    try {{
      if (!window.name || window.name.indexOf(tabWindowNamePrefix) === 0) {{
        window.name = tabWindowNamePrefix + tabId;
      }}
    }} catch (_) {{}}
  }}
  const httpPostPath = function(type) {{
    return endpoint + "/" + String(type || "").replace(/_/g, "-");
  }};
  const sendViaHttpPost = function(message) {{
    if (!nativeFetch) return;
    try {{
      nativeFetch(httpPostPath(message.type), {{
        method: "POST",
        headers: {{"content-type": "application/json"}},
        body: JSON.stringify(message),
        keepalive: message.type === "close"
      }}).catch(function() {{}});
    }} catch (_) {{}}
  }};
  const startHttpPollFallback = function() {{
    if (bridgeTransport === "http_poll" && httpPollTimer) return;
    bridgeTransport = "http_poll";
    bridgeState = "connected";
    if (lastHelloArgs) hello(lastHelloArgs.scope, lastHelloArgs.networkEvents);
    scheduleBridgeFlush(10);
    if (!httpPollTimer) {{
      httpPollTimer = window.setInterval(function() {{
        if (bridgeSocketReady || httpPollBusy || !nativeFetch) return;
        httpPollBusy = true;
        nativeFetch(endpoint + "/poll", {{
          method: "POST",
          headers: {{"content-type": "application/json"}},
          body: JSON.stringify({{token: token}})
        }}).then(function(res) {{ return res.ok ? res.json() : null; }}).then(function(data) {{
          if (!data) return;
          (data.evals || []).forEach(handleEvalCommand);
          (data.dom_queries || []).forEach(handleDomQueryCommand);
          (data.overlays || []).forEach(handleOverlayCommand);
          (data.snapshot_requests || []).forEach(function(req) {{
            const scope = (req && req.scope) || "full";
            hello(scope, networkEventsForScope(scope), req && req.request_id || null);
          }});
        }}).catch(function() {{}}).finally(function() {{ httpPollBusy = false; }});
      }}, 350);
    }}
  }};
  const stopHttpPollFallback = function() {{
    if (httpPollTimer) {{
      window.clearInterval(httpPollTimer);
      httpPollTimer = 0;
    }}
  }};
  const post = function(path, payload) {{
    try {{
      const messageType = path.replace(/^\//, "").replace(/-([a-z])/g, function(_, ch) {{ return "_" + ch; }});
      const message = Object.assign({{type: messageType, token: token}}, payload || {{}});
      message.seq = ++bridgeSeq;
      bridgeOutbox.push(message);
      if (bridgeOutbox.length > 1000) bridgeOutbox = bridgeOutbox.slice(-1000);
      scheduleBridgeFlush(25);
    }} catch (_) {{}}
  }};
  const flushBridgeOutbox = function() {{
    bridgeFlushTimer = 0;
    try {{
      if (bridgeSocketReady && bridgeSocket && bridgeSocket.readyState === 1) {{
        const batch = bridgeOutbox.splice(0, 50);
        batch.forEach(function(message) {{
          try {{
            bridgeInflight[message.seq] = message;
            bridgeSocket.send(JSON.stringify(message));
          }} catch (_) {{
            delete bridgeInflight[message.seq];
            bridgeOutbox.unshift(message);
          }}
        }});
        if (bridgeOutbox.length) scheduleBridgeFlush(16);
        return;
      }}
      if (bridgeTransport === "http_poll") {{
        const batch = bridgeOutbox.splice(0, 20);
        batch.forEach(sendViaHttpPost);
        if (bridgeOutbox.length) scheduleBridgeFlush(50);
        return;
      }}
      connectBridgeSocket();
    }} catch (_) {{}}
  }};
  const scheduleBridgeFlush = function(delay) {{
    if (bridgeFlushTimer) return;
    bridgeFlushTimer = window.setTimeout(flushBridgeOutbox, delay || 25);
  }};
  const closeBridge = function(event) {{
    try {{
      if (event && event.persisted) return;
      stopHttpPollFallback();
      const message = {{type: "close", token: token}};
      if (bridgeSocket && bridgeSocket.readyState === 1) {{
        bridgeSocket.send(JSON.stringify(message));
        bridgeSocket.close();
      }} else if (navigator.sendBeacon) {{
        navigator.sendBeacon(endpoint + "/close", new Blob([JSON.stringify(message)], {{type: "application/json"}}));
      }} else {{
        sendViaHttpPost(message);
      }}
    }} catch (_) {{}}
  }};
  const shim = Object.freeze({{
    page_id: pageId,
    tab_id: tabId,
    get state() {{ return bridgeState; }},
    send: function(msgId, payload) {{
      if (msgId !== "ping") {{
        console.warn("[Bifrost DevTools] dropped page bridge shim send", msgId);
        return false;
      }}
      return true;
    }}
  }});
  Object.defineProperty(window, "__BIFROST_DEVTOOLS_BRIDGE__", {{
    value: shim,
    enumerable: false,
    configurable: false,
    writable: false
  }});
  window.addEventListener("message", function(event) {{
    if (event.source !== window || event.origin !== window.location.origin) {{
      console.warn("[Bifrost DevTools] dropped postMessage from invalid source or origin", event.origin);
      return;
    }}
    const data = event.data || {{}};
    if (!data || data.__bifrost_devtools_bridge__ !== true) return;
    console.warn("[Bifrost DevTools] dropped unsupported postMessage", data.type || "");
  }}, false);
  window.addEventListener("pagehide", closeBridge, false);
  window.addEventListener("pageshow", function(event) {{
    if (event && event.persisted) {{
      connectBridgeSocket();
      hello("full", networkEventsForScope("full"));
    }}
  }}, false);
  document.addEventListener("visibilitychange", function() {{
    if (document.visibilityState === "visible" && !bridgeSocketReady && bridgeTransport !== "http_poll") {{
      connectBridgeSocket();
    }}
  }}, false);
  let nextNodeId = 1;
  let nodeMap = Object.create(null);
  let nodeIdMap = new WeakMap();
  let domRefreshTimer = 0;
  let storageRefreshTimer = 0;
  let lastDomSignature = "";
  let lastStorageSnapshot = "";
  let highlightedNode = null;
  let highlightOverlay = null;
  let inspectMode = false;
  let inspectNode = null;
  const observedResources = Object.create(null);
  let consoleBuffer = [];
  let networkBuffer = [];
  const internalNodeIds = {{
    "__bifrost_devtools_bridge__": true,
    "__bifrost_devtools_highlight__": true,
    "__bifrost_devtools_highlight_info__": true
  }};
  const isBridgeInternalNode = function(node) {{
    if (!node) return false;
    if (node.nodeType !== Node.ELEMENT_NODE) node = node.parentElement;
    if (!node) return false;
    if (internalNodeIds[node.id]) return true;
    try {{
      return !!(node.closest && node.closest("#__bifrost_devtools_bridge__,#__bifrost_devtools_highlight__,#__bifrost_devtools_highlight_info__"));
    }} catch (_) {{
      return false;
    }}
  }};
  const externalChildNodes = function(node) {{
    return Array.prototype.slice.call(node.childNodes || []).filter(function(child) {{
      return !isBridgeInternalNode(child);
    }});
  }};
  const cssBoxValues = function(style, prefix) {{
    return [
      style.getPropertyValue(prefix + "-top") || "0px",
      style.getPropertyValue(prefix + "-right") || "0px",
      style.getPropertyValue(prefix + "-bottom") || "0px",
      style.getPropertyValue(prefix + "-left") || "0px"
    ].join(" ");
  }};
  const nodeSelectorLabel = function(node) {{
    try {{
      if (!node || node.nodeType !== Node.ELEMENT_NODE) return "node";
      let label = String(node.tagName || "element").toLowerCase();
      if (node.id) label += "#" + node.id;
      if (node.classList && node.classList.length) {{
        label += "." + Array.prototype.slice.call(node.classList, 0, 3).join(".");
      }}
      return label;
    }} catch (_) {{
      return "node";
    }}
  }};
  const nodeInfoText = function(node, rect) {{
    try {{
      const style = window.getComputedStyle(node);
      return [
        nodeSelectorLabel(node) + "  " + Math.round(rect.width) + " x " + Math.round(rect.height),
        "Color " + (style.color || ""),
        "Font " + (style.fontSize || "") + " " + (style.fontFamily || ""),
        "Padding " + cssBoxValues(style, "padding"),
        "Margin " + cssBoxValues(style, "margin")
      ];
    }} catch (_) {{
      return [nodeSelectorLabel(node) + "  " + Math.round(rect.width) + " x " + Math.round(rect.height)];
    }}
  }};
  const renderNodeInfo = function(info, node, rect) {{
    const lines = nodeInfoText(node, rect);
    info.replaceChildren();
    const title = document.createElement("div");
    title.style.cssText = [
      "font-weight:600",
      "color:#1f1f1f",
      "margin-bottom:4px",
      "white-space:nowrap",
      "overflow:hidden",
      "text-overflow:ellipsis"
    ].join(";");
    title.textContent = lines[0] || "";
    info.appendChild(title);
    lines.slice(1).forEach(function(line) {{
      const index = String(line).indexOf(" ");
      const key = index > 0 ? String(line).slice(0, index) : "";
      const value = index > 0 ? String(line).slice(index + 1) : String(line);
      const row = document.createElement("div");
      row.style.cssText = [
        "display:grid",
        "grid-template-columns:56px minmax(0,1fr)",
        "gap:8px",
        "align-items:start",
        "min-width:0"
      ].join(";");
      const label = document.createElement("span");
      label.style.cssText = "color:#6b7280;white-space:nowrap;";
      label.textContent = key;
      const text = document.createElement("span");
      text.style.cssText = [
        "color:#202124",
        "min-width:0",
        "white-space:normal",
        "overflow-wrap:break-word",
        "word-break:normal"
      ].join(";");
      text.textContent = value;
      row.appendChild(label);
      row.appendChild(text);
      info.appendChild(row);
    }});
  }};
  const sanitizedOuterHTML = function() {{
    try {{
      if (!document.documentElement) return "";
      const clone = document.documentElement.cloneNode(true);
      Array.prototype.slice.call(clone.querySelectorAll("#__bifrost_devtools_bridge__,#__bifrost_devtools_highlight__,#__bifrost_devtools_highlight_info__")).forEach(function(node) {{
        if (node.parentNode) node.parentNode.removeChild(node);
      }});
      return clone.outerHTML.slice(0, 1048576);
    }} catch (_) {{
      return document.documentElement ? document.documentElement.outerHTML.slice(0, 1048576) : "";
    }}
  }};
  const attrList = function(node) {{
    const attrs = [];
    if (!node || !node.attributes) return attrs;
    for (let i = 0; i < node.attributes.length; i++) {{
      attrs.push(node.attributes[i].name, node.attributes[i].value);
    }}
    return attrs;
  }};
  const stableNodeId = function(node) {{
    let id = null;
    try {{ id = nodeIdMap.get(node); }} catch (_) {{}}
    if (!id) {{
      id = nextNodeId++;
      try {{ nodeIdMap.set(node, id); }} catch (_) {{}}
    }}
    nodeMap[id] = node;
    return id;
  }};
  const serializeNode = function(node) {{
    const id = stableNodeId(node);
    const children = externalChildNodes(node);
    if (node.nodeType === Node.DOCUMENT_NODE) {{
      return {{
        nodeId: id,
        backendNodeId: id,
        nodeType: 9,
        nodeName: "#document",
        localName: "",
        nodeValue: "",
        documentURL: location.href,
        baseURL: document.baseURI || location.href,
        xmlVersion: "",
        compatibilityMode: document.compatMode === "BackCompat" ? "QuirksMode" : "NoQuirksMode",
        children: children.map(serializeNode)
      }};
    }}
    if (node.nodeType === Node.TEXT_NODE) {{
      return {{
        nodeId: id,
        backendNodeId: id,
        nodeType: 3,
        nodeName: "#text",
        localName: "",
        nodeValue: (node.nodeValue || "").slice(0, 4096)
      }};
    }}
    if (node.nodeType === Node.COMMENT_NODE) {{
      return {{
        nodeId: id,
        backendNodeId: id,
        nodeType: 8,
        nodeName: "#comment",
        localName: "",
        nodeValue: (node.nodeValue || "").slice(0, 4096)
      }};
    }}
    return {{
      nodeId: id,
      backendNodeId: id,
      nodeType: node.nodeType,
      nodeName: node.nodeName || "",
      localName: node.localName || "",
      nodeValue: node.nodeValue || "",
      attributes: attrList(node),
      childNodeCount: children.length,
      children: children.slice(0, 2500).map(serializeNode)
    }};
  }};
  const storageSnapshot = function() {{
    const collect = function(storage) {{
      const entries = [];
      try {{
        for (let i = 0; i < storage.length; i++) {{
          const key = storage.key(i);
          if (key === tabStorageKey) continue;
          entries.push([key, storage.getItem(key)]);
        }}
      }} catch (_) {{}}
      return entries;
    }};
    const cookies = [];
    try {{
      if (document.cookie) {{
        document.cookie.split(";").forEach(function(part) {{
          const idx = part.indexOf("=");
          if (idx > -1) cookies.push([part.slice(0, idx).trim(), part.slice(idx + 1)]);
        }});
      }}
    }} catch (_) {{}}
    return {{
      local_storage: collect(window.localStorage),
      session_storage: collect(window.sessionStorage),
      cookies: cookies
    }};
  }};
  const networkDedupeKey = function(url) {{
    try {{
      const parsed = new URL(url, location.href);
      parsed.hash = "";
      parsed.searchParams.delete(clientReqQuery);
      return parsed.href;
    }} catch (_) {{
      return String(url || "").replace(/([?&])__bifrost_client_req_id=[^&#]*&?/g, "$1").replace(/[?&]$/, "");
    }}
  }};
  const rememberNetwork = function(event) {{
    if (!event || !event.url || event.url.indexOf("/_bifrost/api/devtools/bridge/") !== -1) return null;
    const method = event.method || "GET";
    const clientReqId = event.client_req_id || null;
    const localReqId = event.local_req_id || null;
    const hasIdentity = !!(clientReqId || localReqId);
    const dedupeKey = networkDedupeKey(event.url);
    if (!hasIdentity) {{
      for (let i = networkBuffer.length - 1; i >= Math.max(0, networkBuffer.length - 80); i--) {{
        const item = networkBuffer[i];
        if (item && (item.client_req_id || item.local_req_id) && item.dedupe_key === dedupeKey) return null;
      }}
    }} else {{
      for (let i = networkBuffer.length - 1; i >= Math.max(0, networkBuffer.length - 80); i--) {{
        const item = networkBuffer[i];
        if (item && ((clientReqId && item.client_req_id === clientReqId) || (localReqId && item.local_req_id === localReqId))) {{
          networkBuffer[i] = Object.assign({{}}, item, {{
            status: typeof event.status === "number" ? event.status : item.status,
            type: event.type || item.type,
            query_params: event.query_params || item.query_params,
            request_headers: sanitizeHeaderPairs(event.request_headers || item.request_headers || []),
            response_headers: sanitizeHeaderPairs(event.response_headers || item.response_headers || []),
            from_cache: typeof event.from_cache === "boolean" ? event.from_cache : item.from_cache,
            duration_ms: typeof event.duration_ms === "number" ? event.duration_ms : item.duration_ms,
            size_bytes: typeof event.size_bytes === "number" ? event.size_bytes : item.size_bytes,
            error_text: event.error_text || item.error_text || null
          }});
          return networkBuffer[i];
        }}
        if (item && !item.client_req_id && !item.local_req_id && item.dedupe_key === dedupeKey) {{
          networkBuffer.splice(i, 1);
        }}
      }}
    }}
    const normalized = {{
      url: event.url,
      method: method,
      status: event.status,
      type: event.type || "Other",
      at_ms: typeof event.at_ms === "number" ? event.at_ms : Date.now(),
      query_params: event.query_params || queryPairs(event.url),
      request_headers: sanitizeHeaderPairs(event.request_headers || []),
      response_headers: sanitizeHeaderPairs(event.response_headers || []),
      from_cache: typeof event.from_cache === "boolean" ? event.from_cache : null,
      client_req_id: clientReqId,
      local_req_id: localReqId,
      duration_ms: typeof event.duration_ms === "number" ? event.duration_ms : null,
      size_bytes: typeof event.size_bytes === "number" ? event.size_bytes : null,
      error_text: event.error_text || null,
      dedupe_key: dedupeKey
    }};
    networkBuffer.push(normalized);
    if (networkBuffer.length > 1000) networkBuffer = networkBuffer.slice(-1000);
    return normalized;
  }};
  const performanceNetwork = function() {{
    try {{
      return performance.getEntriesByType("resource").filter(function(entry) {{
        return entry.name && entry.name.indexOf("/_bifrost/api/devtools/bridge/") === -1;
      }}).slice(-100).filter(function(entry) {{
        const key = entry.name + "::" + entry.startTime;
        if (observedResources[key]) return false;
        observedResources[key] = true;
        return true;
      }}).map(function(entry) {{
	        const cleaned = takeClientReqIdFromUrl(entry.name);
	        return rememberNetwork({{
	          url: cleaned.url,
	          method: "GET",
	          status: resourceTimingStatus(entry),
	          type: entry.initiatorType || "Other",
	          client_req_id: cleaned.id,
	          query_params: queryPairs(cleaned.url),
	          from_cache: entry.transferSize === 0 && entry.encodedBodySize > 0
	        }});
      }}).filter(Boolean);
    }} catch (_) {{
      return [];
    }}
  }};
  const normalizeSnapshotScope = function(scope) {{
    if (scope === "dom.snapshot") return "elements";
    if (scope === "console.messages") return "console";
    if (scope === "cookie" || scope === "local_storage" || scope === "session_storage") return "storage";
    return scope || "full";
  }};
  const resourceTimingStatus = function(entry) {{
    try {{
      const status = Number(entry && entry.responseStatus);
      return Number.isFinite(status) && status > 0 ? status : 0;
    }} catch (_) {{
      return 0;
    }}
  }};
  const collectDeviceMetrics = function() {{
    try {{
      const vv = window.visualViewport;
      return {{
        viewport_width: window.innerWidth || 0,
        viewport_height: window.innerHeight || 0,
        dpr: window.devicePixelRatio || 1,
        max_touch_points: navigator.maxTouchPoints || 0,
        standalone: !!(window.navigator && window.navigator.standalone) || !!(window.matchMedia && window.matchMedia("(display-mode: standalone)").matches),
        visual_viewport: vv ? {{width: Math.round(vv.width), height: Math.round(vv.height), scale: vv.scale, offset_top: Math.round(vv.offsetTop || 0)}} : null
      }};
    }} catch (_) {{
      return null;
    }}
  }};
  const hello = function(scope, networkEvents, requestId, fromMutation) {{
    scope = normalizeSnapshotScope(scope);
    lastHelloArgs = {{scope: scope, networkEvents: networkEvents || []}};
    const includeDom = scope === "full" || scope === "elements";
    const includeStorage = scope === "full" || scope === "storage";
    const includeConsole = scope === "full" || scope === "console";
    const includeNetwork = scope === "full" || scope === "network";
    const payload = {{
      scope: scope,
      tab_id: tabId,
      title: document.title || null,
      url: location.href,
      user_agent: navigator.userAgent,
      transport: bridgeTransport,
      device_metrics: collectDeviceMetrics()
    }};
    if (requestId) payload.request_id = String(requestId);
    if (includeNetwork) {{
      (networkEvents || []).forEach(rememberNetwork);
      performanceNetwork();
    }}
    if (includeDom) {{
      domVersion += 1;
      payload.dom_version = domVersion;
      const domTree = serializeNode(document);
      payload.dom_tree = domTree;
      if (!fromMutation) {{
        payload.dom_snapshot = sanitizedOuterHTML();
      }}
    }}
    if (includeStorage) payload.storage = storageSnapshot();
    if (includeConsole) payload.console = consoleBuffer.slice(-500);
    if (includeNetwork) payload.network = networkBuffer.slice(-1000);
    post("/hello", payload);
  }};
  const sendStorageIfChanged = function() {{
    try {{
      const snapshot = storageSnapshot();
      const serialized = JSON.stringify(snapshot);
      if (serialized === lastStorageSnapshot) return;
      lastStorageSnapshot = serialized;
      hello("storage", []);
    }} catch (_) {{}}
  }};
  const scheduleStorageRefresh = function(delay) {{
    if (storageRefreshTimer) return;
    storageRefreshTimer = window.setTimeout(function() {{
      storageRefreshTimer = 0;
      sendStorageIfChanged();
    }}, delay || 50);
  }};
  try {{
    Object.defineProperty(window, "__BIFROST_DEVTOOLS_BRIDGE_SYNC_STORAGE__", {{
      value: function() {{ scheduleStorageRefresh(1); }},
      enumerable: false,
      configurable: false,
      writable: false
    }});
  }} catch (_) {{}}
  const scheduleDomRefresh = function(delay) {{
    if (domRefreshTimer) return;
    domRefreshTimer = window.setTimeout(function() {{
      domRefreshTimer = 0;
      hello("elements", [], null, true);
    }}, delay || 350);
  }};
  const isExternalStructuralMutation = function(mutation) {{
    if (!mutation || mutation.type !== "childList") return false;
    if (isBridgeInternalNode(mutation.target)) return false;
    const added = Array.prototype.slice.call(mutation.addedNodes || []);
    const removed = Array.prototype.slice.call(mutation.removedNodes || []);
    return added.concat(removed).some(function(node) {{
      return !isBridgeInternalNode(node);
    }});
  }};
  const ensureHighlightOverlay = function() {{
    if (highlightOverlay && document.documentElement.contains(highlightOverlay)) return highlightOverlay;
    highlightOverlay = document.createElement("div");
    highlightOverlay.id = "__bifrost_devtools_highlight__";
    highlightOverlay.style.cssText = [
      "position:fixed",
      "z-index:2147483647",
      "pointer-events:none",
      "border:2px solid #1677ff",
      "box-shadow:0 0 0 99999px rgba(22,119,255,0.08),0 0 0 1px rgba(255,255,255,0.85) inset",
      "border-radius:2px",
      "box-sizing:border-box",
      "display:none"
    ].join(";");
    const info = document.createElement("div");
    info.id = "__bifrost_devtools_highlight_info__";
    info.style.cssText = [
      "position:absolute",
      "left:0",
      "top:-8px",
      "transform:translateY(-100%)",
      "width:min(340px,calc(100vw - 24px))",
      "max-width:calc(100vw - 24px)",
      "padding:8px 10px",
      "background:rgba(255,255,255,0.96)",
      "color:#202124",
      "border:1px solid rgba(0,0,0,0.15)",
      "border-radius:4px",
      "box-shadow:0 4px 18px rgba(0,0,0,0.18)",
      "font:12px/1.45 -apple-system,BlinkMacSystemFont,Segoe UI,Arial,sans-serif",
      "white-space:normal",
      "overflow-wrap:normal",
      "word-break:normal",
      "text-align:left",
      "box-sizing:border-box",
      "pointer-events:none"
    ].join(";");
    highlightOverlay.appendChild(info);
    (document.documentElement || document.body).appendChild(highlightOverlay);
    return highlightOverlay;
  }};
  const updateHighlightOverlay = function() {{
    if (!highlightedNode || !highlightedNode.getBoundingClientRect) return;
    const rect = highlightedNode.getBoundingClientRect();
    const overlay = ensureHighlightOverlay();
    if (rect.width <= 0 && rect.height <= 0) {{
      overlay.style.display = "none";
      return;
    }}
    overlay.style.display = "block";
    overlay.style.left = Math.max(0, rect.left) + "px";
    overlay.style.top = Math.max(0, rect.top) + "px";
    overlay.style.width = Math.max(1, rect.width) + "px";
    overlay.style.height = Math.max(1, rect.height) + "px";
    const info = overlay.querySelector("#__bifrost_devtools_highlight_info__");
    if (info) {{
      const infoWidth = Math.max(220, Math.min(340, window.innerWidth - 24));
      info.style.width = infoWidth + "px";
      const viewportLeft = Math.min(Math.max(12, rect.left), Math.max(12, window.innerWidth - infoWidth - 12));
      info.style.left = (viewportLeft - rect.left) + "px";
      renderNodeInfo(info, highlightedNode, rect);
      const tooltipTop = rect.top - 8;
      if (tooltipTop < 12) {{
        info.style.top = Math.max(1, rect.height + 8) + "px";
        info.style.transform = "none";
      }} else {{
        info.style.top = "-8px";
        info.style.transform = "translateY(-100%)";
      }}
    }}
  }};
  const highlightNode = function(nodeId) {{
    const node = nodeMap[nodeId];
    highlightedNode = node && node.nodeType === Node.TEXT_NODE ? node.parentElement : node;
    updateHighlightOverlay();
  }};
  const hideHighlight = function() {{
    highlightedNode = null;
    if (highlightOverlay) highlightOverlay.style.display = "none";
  }};
  const nodeIdForElement = function(node) {{
    try {{
      if (!node) return null;
      if (node.nodeType !== Node.ELEMENT_NODE) node = node.parentElement;
      if (!node || isBridgeInternalNode(node)) return null;
      let id = nodeIdMap.get(node);
      if (id) return id;
      hello("elements", []);
      id = nodeIdMap.get(node);
      return id || null;
    }} catch (_) {{
      return null;
    }}
  }};
  const inspectMouseMove = function(event) {{
    if (!inspectMode) return;
    const target = event.target;
    if (!target || isBridgeInternalNode(target)) return;
    inspectNode = target.nodeType === Node.TEXT_NODE ? target.parentElement : target;
    highlightedNode = inspectNode;
    updateHighlightOverlay();
  }};
  const inspectTouch = function(event) {{
    if (!inspectMode) return;
    const touch = (event.touches && event.touches[0]) || (event.changedTouches && event.changedTouches[0]);
    const target = touch ? document.elementFromPoint(touch.clientX, touch.clientY) : event.target;
    if (!target || isBridgeInternalNode(target)) return;
    inspectNode = target.nodeType === Node.TEXT_NODE ? target.parentElement : target;
    highlightedNode = inspectNode;
    updateHighlightOverlay();
    if (event.type === "touchend") {{
      const nodeId = nodeIdForElement(inspectNode);
      if (!nodeId) return;
      event.preventDefault();
      event.stopPropagation();
      stopInspectMode();
      post("/node-selected", {{node_id: nodeId}});
    }}
  }};
  const stopInspectMode = function() {{
    if (!inspectMode) return;
    inspectMode = false;
    document.removeEventListener("mousemove", inspectMouseMove, true);
    document.removeEventListener("mouseover", inspectMouseMove, true);
    document.removeEventListener("click", inspectClick, true);
    document.removeEventListener("keydown", inspectKeyDown, true);
    document.removeEventListener("touchstart", inspectTouch, true);
    document.removeEventListener("touchmove", inspectTouch, true);
    document.removeEventListener("touchend", inspectTouch, true);
    try {{ document.documentElement.removeAttribute("data-bifrost-devtools-inspecting"); }} catch (_) {{}}
  }};
  const inspectKeyDown = function(event) {{
    if (!inspectMode) return;
    if (event.key === "Escape") {{
      event.preventDefault();
      event.stopPropagation();
      stopInspectMode();
      hideHighlight();
    }}
  }};
  const inspectClick = function(event) {{
    if (!inspectMode) return;
    const target = inspectNode || event.target;
    const nodeId = nodeIdForElement(target);
    if (!nodeId) return;
    event.preventDefault();
    event.stopPropagation();
    highlightedNode = target.nodeType === Node.TEXT_NODE ? target.parentElement : target;
    updateHighlightOverlay();
    stopInspectMode();
    post("/node-selected", {{node_id: nodeId}});
  }};
  const startInspectMode = function() {{
    inspectMode = true;
    try {{ document.documentElement.setAttribute("data-bifrost-devtools-inspecting", "true"); }} catch (_) {{}}
    document.addEventListener("mousemove", inspectMouseMove, true);
    document.addEventListener("mouseover", inspectMouseMove, true);
    document.addEventListener("click", inspectClick, true);
    document.addEventListener("keydown", inspectKeyDown, true);
    document.addEventListener("touchstart", inspectTouch, {{capture: true, passive: false}});
    document.addEventListener("touchmove", inspectTouch, {{capture: true, passive: false}});
    document.addEventListener("touchend", inspectTouch, {{capture: true, passive: false}});
  }};
  const handleOverlayCommand = function(command) {{
    if (!command) return;
    if (command.type === "highlight_node") highlightNode(command.node_id);
    if (command.type === "start_inspect") startInspectMode();
    if (command.type === "hide_highlight") hideHighlight();
  }};
  const truncateText = function(value, limit) {{
    value = String(value);
    limit = limit || 160;
    return value.length > limit ? value.slice(0, limit - 1) + "..." : value;
  }};
  const rawConsoleArg = function(value) {{
    try {{
      if (typeof value === "string") return value;
      if (value === undefined) return "undefined";
      if (typeof value === "function") return String(value);
      if (value instanceof Error) {{
        return value.stack || (value.name + ": " + value.message);
      }}
      const seen = new WeakSet();
      return JSON.stringify(value, function(_, item) {{
        if (item instanceof Error) {{
          return {{name: item.name, message: item.message, stack: item.stack || null}};
        }}
        if (typeof item === "bigint") return String(item) + "n";
        if (typeof item === "function") return String(item);
        if (typeof item === "object" && item !== null) {{
          if (seen.has(item)) return "[Circular]";
          seen.add(item);
        }}
        return item;
      }});
    }} catch (_) {{
      try {{ return String(value); }} catch (_) {{ return "[Unserializable]"; }}
    }}
  }};
  const consolePreview = function(value) {{
    try {{
      if (value === null) return "null";
      if (value === undefined) return "undefined";
      if (typeof value === "string") return JSON.stringify(truncateText(value, 120));
      if (typeof value === "number" || typeof value === "boolean" || typeof value === "bigint") return String(value);
      if (typeof value === "function") return truncateText(String(value), 120);
      if (Array.isArray(value)) {{
        return "Array(" + value.length + ") [" + value.slice(0, 3).map(consolePreview).join(", ") + (value.length > 3 ? ", ..." : "") + "]";
      }}
      if (value instanceof Error) return value.name + ": " + value.message;
      if (value instanceof Date) return "Date " + value.toISOString();
      if (value && value.nodeType === 1) return "<" + String(value.tagName || "element").toLowerCase() + (value.id ? "#" + value.id : "") + ">";
      const keys = Object.keys(value || {{}});
      return "Object {{" + keys.slice(0, 4).map(function(key) {{
        return key + ": " + consolePreview(value[key]);
      }}).join(", ") + (keys.length > 4 ? ", ..." : "") + "}}";
    }} catch (_) {{
      return "[Preview unavailable]";
    }}
  }};
  const serializeConsoleArg = function(value, depth, seen) {{
    depth = depth || 0;
    seen = seen || new WeakSet();
    const valueType = value === null ? "null" : typeof value;
    const result = {{
      type: valueType,
      preview: consolePreview(value),
      raw: rawConsoleArg(value)
    }};
    if (value === null || value === undefined || valueType === "string" || valueType === "number" || valueType === "boolean") {{
      result.value = value;
      return result;
    }}
    if (valueType === "bigint") {{
      result.value = String(value) + "n";
      return result;
    }}
    if (valueType === "function") {{
      result.subtype = "function";
      result.value = truncateText(String(value), 4096);
      return result;
    }}
    if (value instanceof Date) result.subtype = "date";
    if (value instanceof Error) result.subtype = "error";
    if (Array.isArray(value)) result.subtype = "array";
    if (value && value.nodeType) result.subtype = "node";
    if (depth >= 3 || !value || valueType !== "object") return result;
    if (seen.has(value)) {{
      result.subtype = "circular";
      result.preview = "[Circular]";
      return result;
    }}
    seen.add(value);
    try {{
      const names = Array.isArray(value)
        ? value.map(function(_, index) {{ return String(index); }})
        : (value instanceof Error
            ? ["name", "message", "stack", "cause"].filter(function(k) {{ return value[k] !== undefined; }}).concat(Object.keys(value))
            : Object.keys(value));
      result.properties = names.slice(0, 80).map(function(name) {{
        let child;
        try {{ child = value[name]; }} catch (error) {{ child = String(error); }}
        return {{name: name, value: serializeConsoleArg(child, depth + 1, seen)}};
      }});
      if (Array.isArray(value)) {{
        result.properties.push({{name: "length", value: {{type: "number", value: value.length, preview: String(value.length), raw: String(value.length)}}}});
      }}
      if (names.length > 80) result.overflow = names.length - 80;
    }} catch (_) {{}}
    return result;
  }};
  const serializeConsoleArgs = function(args) {{
    return Array.prototype.slice.call(args).map(function(value) {{
      return serializeConsoleArg(value, 0, new WeakSet());
    }});
  }};
  const stringifyArgs = function(args) {{
    return Array.prototype.slice.call(args).map(function(value) {{
      return consolePreview(value);
    }}).join(" ");
  }};
  const pushConsoleEntry = function(level, text, args, raw, source, stack) {{
    try {{
      const msgId = ++consoleMsgSeq;
      const atMs = Date.now();
      const message = {{
        msg_id: msgId,
        level: level,
        text: text,
        at_ms: atMs,
        args: args || [],
        raw: raw || text,
        source: source || "console_api",
        stack: stack || null
      }};
      consoleBuffer.push(message);
      if (consoleBuffer.length > 500) consoleBuffer = consoleBuffer.slice(-500);
      post("/console", message);
    }} catch (_) {{}}
  }};
  ["log", "info", "warn", "error", "debug"].forEach(function(level) {{
    const original = console[level];
    if (typeof original !== "function") return;
    console[level] = function() {{
      try {{
        const serializedArgs = serializeConsoleArgs(arguments);
        const raw = serializedArgs.map(function(arg) {{ return arg.raw || arg.preview || ""; }}).join(" ");
        let errStack = null;
        for (let i = 0; i < arguments.length; i++) {{
          if (arguments[i] instanceof Error && arguments[i].stack) {{
            errStack = String(arguments[i].stack);
            break;
          }}
        }}
        pushConsoleEntry(level, stringifyArgs(arguments), serializedArgs, raw, "console_api", errStack);
      }} catch (_) {{}}
      return original.apply(console, arguments);
    }};
  }});
  window.addEventListener("error", function(event) {{
    try {{
      if (event && event.target && event.target !== window && event.target.nodeType === 1) {{
        const el = event.target;
        const srcUrl = el.src || el.href || "";
        if (srcUrl && srcUrl.indexOf("/_bifrost/api/devtools/bridge/") === -1) {{
          const tag = String(el.tagName || "element").toLowerCase();
          pushConsoleEntry("error", "Failed to load <" + tag + "> resource: " + srcUrl, [], srcUrl, "resource_error", null);
        }}
        return;
      }}
      const err = event && event.error;
      const msg = (err && (err.name + ": " + err.message)) || (event && event.message) || "Uncaught error";
      const loc = event && event.filename ? (" (" + event.filename + ":" + (event.lineno || 0) + ":" + (event.colno || 0) + ")") : "";
      const stack = (err && err.stack) ? String(err.stack) : (msg + loc);
      const serialized = err ? [serializeConsoleArg(err, 0, new WeakSet())] : [];
      pushConsoleEntry("error", msg + loc, serialized, stack, "exception", stack);
    }} catch (_) {{}}
  }}, true);
  window.addEventListener("unhandledrejection", function(event) {{
    try {{
      const reason = event && event.reason;
      const isErr = reason instanceof Error;
      const msg = isErr ? (reason.name + ": " + reason.message) : ("Unhandled Promise rejection: " + consolePreview(reason));
      const stack = isErr && reason.stack ? String(reason.stack) : msg;
      const serialized = [serializeConsoleArg(reason, 0, new WeakSet())];
      pushConsoleEntry("error", msg, serialized, stack, "unhandledrejection", stack);
    }} catch (_) {{}}
  }}, false);
  const recordNetwork = function(event) {{
    const normalized = rememberNetwork(event);
    if (!normalized) return;
    post("/network", {{event: normalized}});
  }};
  const nextClientReqId = function() {{
    return pageId + "-" + Date.now().toString(36) + "-" + Math.random().toString(36).slice(2, 10);
  }};
  const takeClientReqIdFromUrl = function(url) {{
    try {{
      const parsed = new URL(url, location.href);
      const id = parsed.searchParams.get(clientReqQuery);
      if (!id) return {{url: url, id: null}};
      parsed.searchParams.delete(clientReqQuery);
      if (String(url).charAt(0) === "/") {{
        return {{url: parsed.pathname + parsed.search + parsed.hash, id: id}};
      }}
      return {{url: parsed.href, id: id}};
    }} catch (_) {{
      return {{url: url, id: null}};
    }}
  }};
  const canMarkResourceUrl = function(parsed, raw) {{
    try {{
      if (navigator.serviceWorker && navigator.serviceWorker.controller) return false;
      if (String(raw || "").indexOf("//") === 0) return false;
      return parsed.origin === location.origin;
    }} catch (_) {{
      return false;
    }}
  }};
  const markResourceUrl = function(url) {{
    try {{
      const raw = String(url || "");
      if (!raw || raw.indexOf(clientReqQuery + "=") !== -1 || raw.charAt(0) === "#") return url;
      if (/^(data|blob|javascript|mailto):/i.test(raw)) return url;
      const parsed = new URL(raw, location.href);
      if (!/^https?:$/i.test(parsed.protocol)) return url;
      if (!canMarkResourceUrl(parsed, raw)) return url;
      parsed.searchParams.set(clientReqQuery, pageId + "-tag-" + Date.now().toString(36) + "-" + Math.random().toString(36).slice(2, 8));
      if (raw.charAt(0) === "/") return parsed.pathname + parsed.search + parsed.hash;
      return parsed.href;
    }} catch (_) {{
      return url;
    }}
  }};
  const markSrcsetValue = function(value) {{
    try {{
      return String(value || "").split(",").map(function(part) {{
        const trimmed = part.trim();
        if (!trimmed) return "";
        const match = trimmed.match(/^(\S+)(\s+.+)?$/);
        if (!match) return trimmed;
        return markResourceUrl(match[1]) + (match[2] || "");
      }}).join(", ");
    }} catch (_) {{
      return value;
    }}
  }};
  const shouldMarkElementAttr = function(el, attrLower) {{
    try {{
      if (!el || !el.tagName) return false;
      const tag = String(el.tagName).toUpperCase();
      if (tag === "SCRIPT") {{
        const t = String(el.type || (el.getAttribute && el.getAttribute("type")) || "").toLowerCase();
        if (t === "module" || t === "importmap") return false;
        return attrLower === "src";
      }}
      if (tag === "LINK") {{
        const rel = String(el.rel || (el.getAttribute && el.getAttribute("rel")) || "").toLowerCase();
        if (rel.indexOf("modulepreload") !== -1) return false;
        if (rel && !/(stylesheet|preload|prefetch|icon|shortcut)/.test(rel)) return false;
        return attrLower === "href" || attrLower === "imagesrcset";
      }}
      if (tag === "IMG") return attrLower === "src" || attrLower === "srcset";
      if (tag === "SOURCE") return attrLower === "src" || attrLower === "srcset";
      if (tag === "IFRAME" || tag === "AUDIO" || tag === "TRACK" || tag === "EMBED") return attrLower === "src";
      if (tag === "VIDEO") return attrLower === "src" || attrLower === "poster";
      if (tag === "OBJECT") return attrLower === "data";
      return false;
    }} catch (_) {{
      return false;
    }}
  }};
  try {{
    const originalSetAttribute = Element.prototype.setAttribute;
    Element.prototype.setAttribute = function(name, value) {{
      const lower = String(name || "").toLowerCase();
      if (shouldMarkElementAttr(this, lower)) {{
        if (lower === "srcset" || lower === "imagesrcset") {{
          value = markSrcsetValue(value);
        }} else {{
          value = markResourceUrl(value);
        }}
      }}
      return originalSetAttribute.call(this, name, value);
    }};
  }} catch (_) {{}}
  const patchUrlProperty = function(proto, prop, multi) {{
    try {{
      if (!proto) return;
      const descriptor = Object.getOwnPropertyDescriptor(proto, prop);
      if (!descriptor || typeof descriptor.set !== "function") return;
      Object.defineProperty(proto, prop, {{
        configurable: descriptor.configurable,
        enumerable: descriptor.enumerable,
        get: descriptor.get,
        set: function(value) {{
          if (!shouldMarkElementAttr(this, prop)) {{
            return descriptor.set.call(this, value);
          }}
          return descriptor.set.call(this, multi ? markSrcsetValue(value) : markResourceUrl(value));
        }}
      }});
    }} catch (_) {{}}
  }};
  patchUrlProperty(window.HTMLImageElement && window.HTMLImageElement.prototype, "src", false);
  patchUrlProperty(window.HTMLImageElement && window.HTMLImageElement.prototype, "srcset", true);
  patchUrlProperty(window.HTMLScriptElement && window.HTMLScriptElement.prototype, "src", false);
  patchUrlProperty(window.HTMLLinkElement && window.HTMLLinkElement.prototype, "href", false);
  patchUrlProperty(window.HTMLIFrameElement && window.HTMLIFrameElement.prototype, "src", false);
  patchUrlProperty(window.HTMLSourceElement && window.HTMLSourceElement.prototype, "src", false);
  patchUrlProperty(window.HTMLSourceElement && window.HTMLSourceElement.prototype, "srcset", true);
  patchUrlProperty(window.HTMLVideoElement && window.HTMLVideoElement.prototype, "poster", false);
  patchUrlProperty(window.HTMLObjectElement && window.HTMLObjectElement.prototype, "data", false);
	  const canAttachClientReqHeader = function(url) {{
	    try {{
	      const parsed = new URL(url, location.href);
	      return parsed.origin === location.origin;
	    }} catch (_) {{
	      return false;
	    }}
	  }};
	  const sanitizeHeaderPairs = function(pairs) {{
	    const output = [];
	    try {{
	      (pairs || []).forEach(function(pair) {{
	        if (!pair || pair.length < 2) return;
	        const key = String(pair[0] || "");
	        if (!key || key.toLowerCase() === clientReqHeader.toLowerCase()) return;
	        output.push([key, String(pair[1] == null ? "" : pair[1])]);
	      }});
	    }} catch (_) {{}}
	    return output.slice(0, 120);
	  }};
	  const headerPairsFromHeaders = function(headers) {{
	    const pairs = [];
	    try {{
	      if (!headers) return pairs;
	      const normalized = new Headers(headers);
	      normalized.forEach(function(value, key) {{
	        pairs.push([String(key), String(value)]);
	      }});
	    }} catch (_) {{}}
	    return sanitizeHeaderPairs(pairs);
	  }};
	  const queryPairs = function(url) {{
	    const pairs = [];
	    try {{
	      const parsed = new URL(url, location.href);
	      parsed.searchParams.forEach(function(value, key) {{
	        pairs.push([String(key), String(value)]);
	      }});
	    }} catch (_) {{}}
	    return pairs.slice(0, 120);
	  }};
	  const xhrResponseHeaders = function(xhr) {{
	    const pairs = [];
	    try {{
	      const raw = xhr.getAllResponseHeaders && xhr.getAllResponseHeaders();
	      if (!raw) return pairs;
	      raw.trim().split(/[\r\n]+/).forEach(function(line) {{
	        const index = line.indexOf(":");
	        if (index <= 0) return;
	        pairs.push([line.slice(0, index).trim(), line.slice(index + 1).trim()]);
	      }});
	    }} catch (_) {{}}
	    return sanitizeHeaderPairs(pairs);
	  }};
	  try {{
	    if (window.PerformanceObserver) {{
	      const resourceObserver = new PerformanceObserver(function(list) {{
	        list.getEntries().forEach(function(entry) {{
	          if (!entry || !entry.name || entry.name.indexOf("/_bifrost/api/devtools/bridge/") !== -1) return;
	          const key = entry.name + "::" + entry.startTime;
	          if (observedResources[key]) return;
	          observedResources[key] = true;
	          const cleaned = takeClientReqIdFromUrl(entry.name);
	          recordNetwork({{url: cleaned.url, method: "GET", status: resourceTimingStatus(entry), type: entry.initiatorType || "Other", client_req_id: cleaned.id, query_params: queryPairs(cleaned.url), from_cache: entry.transferSize === 0 && entry.encodedBodySize > 0}});
	        }});
	      }});
      resourceObserver.observe({{type: "resource", buffered: true}});
    }}
  }} catch (_) {{}}
  try {{
    if (window.Storage && window.Storage.prototype) {{
      ["setItem", "removeItem", "clear"].forEach(function(method) {{
        const original = window.Storage.prototype[method];
        if (typeof original !== "function") return;
        window.Storage.prototype[method] = function() {{
          const result = original.apply(this, arguments);
          scheduleStorageRefresh(50);
          return result;
        }};
      }});
    }}
  }} catch (_) {{}}
  window.addEventListener("storage", function() {{ scheduleStorageRefresh(50); }}, true);
  const remoteObject = function(value, maxChars) {{
    const limit = Math.max(64, Math.min(Number(maxChars) || 4096, 262144));
    if (value === undefined) return {{type: "undefined", description: "undefined"}};
    if (value === null) return {{type: "object", subtype: "null", value: null, description: "null"}};
    const valueType = typeof value;
    if (valueType === "boolean" || valueType === "number") {{
      return {{type: valueType, value: value, description: String(value)}};
    }}
    if (valueType === "string") {{
      const sliced = value.length > limit ? value.slice(0, limit) : value;
      return {{type: "string", value: sliced, description: sliced, truncated: value.length > limit}};
    }}
    if (valueType === "bigint") {{
      return {{type: "bigint", unserializableValue: String(value) + "n", description: String(value) + "n"}};
    }}
    if (valueType === "function") {{
      const raw = String(value);
      return {{type: "function", description: raw.slice(0, limit), truncated: raw.length > limit}};
    }}
    let description = "";
    try {{ description = JSON.stringify(value); }} catch (_) {{ description = String(value); }}
    const finalText = description || String(value);
    return {{type: "object", description: finalText.slice(0, limit), truncated: finalText.length > limit}};
  }};
  const handleEvalCommand = function(command) {{
    if (!command) return;
    try {{
      const value = (0, eval)(command.expression);
      const maxChars = command.max_result_chars || 4096;
      Promise.resolve(value).then(function(resolved) {{
        post("/eval-result", {{eval_id: command.eval_id, result: remoteObject(resolved, maxChars)}});
      }}, function(error) {{
        post("/eval-result", {{eval_id: command.eval_id, exception: String(error && error.stack || error)}});
      }});
    }} catch (error) {{
      post("/eval-result", {{eval_id: command.eval_id, exception: String(error && error.stack || error)}});
    }}
  }};
  const resolveDomTarget = function(command) {{
    if (command.node_id && nodeMap[command.node_id]) return nodeMap[command.node_id];
    if (command.selector) return document.querySelector(command.selector);
    return null;
  }};
  const elementSummary = function(el, includeRect, includeAttrs, maxChars) {{
    const id = nodeIdMap.get(el) || null;
    const tag = (el.localName || el.nodeName || "").toLowerCase();
    const attrs = {{}};
    if (includeAttrs && el.attributes) {{
      for (let i = 0; i < el.attributes.length; i++) {{
        attrs[el.attributes[i].name] = String(el.attributes[i].value || "").slice(0, 256);
      }}
    }}
    const rawText = String(el.textContent || "").replace(/\s+/g, " ").trim();
    const limit = Math.max(32, Math.min(Number(maxChars) || 240, 65536));
    const item = {{
      node_id: id,
      tag: tag,
      id: el.id || null,
      class_name: typeof el.className === "string" ? el.className : null,
      text: rawText.slice(0, limit),
      text_truncated: rawText.length > limit,
      child_count: el.children ? el.children.length : 0
    }};
    if (includeAttrs) item.attributes = attrs;
    if (includeRect && typeof el.getBoundingClientRect === "function") {{
      const rect = el.getBoundingClientRect();
      item.rect = {{
        x: Math.round(rect.left),
        y: Math.round(rect.top),
        width: Math.round(rect.width),
        height: Math.round(rect.height)
      }};
      item.visible = rect.width > 0 && rect.height > 0;
    }}
    return item;
  }};
  const handleDomQueryCommand = function(command) {{
    if (!command || !command.eval_id) return;
    try {{
      const action = command.action || "query";
      if (action === "query") {{
        const selector = command.selector || "*";
        const limit = Math.max(1, Math.min(Number(command.limit) || 20, 200));
        const textFilter = command.text ? String(command.text).toLowerCase() : null;
        const nodes = Array.prototype.slice.call(document.querySelectorAll(selector));
        const filtered = textFilter ? nodes.filter(function(el) {{
          return String(el.textContent || "").toLowerCase().indexOf(textFilter) !== -1;
        }}) : nodes;
        const items = filtered.slice(0, limit).map(function(el) {{
          return elementSummary(el, !!command.include_rect, command.include_attrs !== false, command.max_chars);
        }});
        post("/eval-result", {{eval_id: command.eval_id, result: {{
          selector: selector,
          total: filtered.length,
          returned: items.length,
          truncated: filtered.length > items.length,
          nodes: items
        }}}});
        return;
      }}
      if (action === "get") {{
        const target = resolveDomTarget(command);
        if (!target) {{
          post("/eval-result", {{eval_id: command.eval_id, exception: "DOM node not found"}});
          return;
        }}
        const maxChars = Math.max(64, Math.min(Number(command.max_chars) || 4000, 131072));
        const summary = elementSummary(target, true, true, maxChars);
        if (command.outer_html && typeof target.outerHTML === "string") {{
          const rawHtml = target.outerHTML;
          summary.outer_html = rawHtml.slice(0, maxChars);
          summary.outer_html_truncated = rawHtml.length > maxChars;
        }}
        post("/eval-result", {{eval_id: command.eval_id, result: summary}});
        return;
      }}
      if (action === "styles") {{
        const target = resolveDomTarget(command);
        if (!target || target.nodeType !== Node.ELEMENT_NODE) {{
          post("/eval-result", {{eval_id: command.eval_id, exception: "DOM element not found"}});
          return;
        }}
        const computed = window.getComputedStyle(target);
        const defaultProps = [
          "display", "position", "visibility", "opacity", "z-index",
          "width", "height", "margin", "padding", "border",
          "color", "background-color", "font-family", "font-size", "font-weight",
          "flex-direction", "justify-content", "align-items", "overflow"
        ];
        const props = (command.props && command.props.length > 0) ? command.props : (command.all_styles ? Array.prototype.slice.call(computed) : defaultProps);
        const styles = {{}};
        for (let i = 0; i < props.length; i++) {{
          const prop = String(props[i]);
          styles[prop] = computed.getPropertyValue(prop);
        }}
        const rect = target.getBoundingClientRect();
        const cx = Math.round(rect.left + rect.width / 2);
        const cy = Math.round(rect.top + rect.height / 2);
        let occludedBy = null;
        try {{
          if (rect.width > 0 && rect.height > 0 && typeof document.elementsFromPoint === "function") {{
            const stack = document.elementsFromPoint(cx, cy).filter(function(el) {{ return !isBridgeInternalNode(el); }});
            if (stack.length > 0 && stack[0] !== target && !target.contains(stack[0])) {{
              occludedBy = nodeSelectorLabel(stack[0]);
            }}
          }}
        }} catch (_) {{}}
        post("/eval-result", {{eval_id: command.eval_id, result: {{
          node_id: nodeIdMap.get(target) || null,
          dom_version: domVersion,
          tag: (target.localName || target.nodeName || "").toLowerCase(),
          rect: {{
            x: Math.round(rect.left),
            y: Math.round(rect.top),
            width: Math.round(rect.width),
            height: Math.round(rect.height)
          }},
          box_model: {{
            margin: cssBoxValues(computed, "margin"),
            border: (computed.borderTopWidth || "0px") + " " + (computed.borderRightWidth || "0px") + " " + (computed.borderBottomWidth || "0px") + " " + (computed.borderLeftWidth || "0px"),
            padding: cssBoxValues(computed, "padding"),
            client_width: target.clientWidth || 0,
            client_height: target.clientHeight || 0,
            scroll_width: target.scrollWidth || 0,
            scroll_height: target.scrollHeight || 0,
            overflow_x: (target.scrollWidth || 0) > (target.clientWidth || 0),
            overflow_y: (target.scrollHeight || 0) > (target.clientHeight || 0)
          }},
          occluded_by: occludedBy,
          styles: styles
        }}}});
        return;
      }}
      post("/eval-result", {{eval_id: command.eval_id, exception: "unsupported dom_query action: " + action}});
    }} catch (error) {{
      post("/eval-result", {{eval_id: command.eval_id, exception: String(error && error.message || error)}});
    }}
  }};
  const networkEventsForScope = function(scope) {{
    const normalized = normalizeSnapshotScope(scope);
    return normalized === "full" || normalized === "network" ? performanceNetwork() : [];
  }};
  const connectBridgeSocket = function() {{
    try {{
      if (!window.WebSocket) {{
        startHttpPollFallback();
        return;
      }}
      if (bridgeSocketReconnectTimer || bridgeSocketReady || (bridgeSocket && bridgeSocket.readyState === 0)) return;
      const wsUrl = bridgeWsUrls[bridgeWsFailCount % bridgeWsUrls.length];
      bridgeSocket = new WebSocket(wsUrl);
      bridgeSocket.onopen = function() {{
        bridgeSocketReady = true;
        bridgeWsFailCount = 0;
        bridgeTransport = "websocket";
        bridgeState = "connected";
        stopHttpPollFallback();
        if (bridgeOutbox.length === 0 && lastHelloArgs) hello(lastHelloArgs.scope, lastHelloArgs.networkEvents);
        scheduleBridgeFlush(1);
      }};
      bridgeSocket.onmessage = function(event) {{
        try {{
          const message = JSON.parse(event.data || "{{}}");
          if (message.type === "ack" && message.seq) delete bridgeInflight[message.seq];
          if (message.type === "eval") handleEvalCommand(message.command);
          if (message.type === "dom_query") handleDomQueryCommand(message.command);
          if (message.type === "overlay") handleOverlayCommand(message.command);
          if (message.type === "snapshot_request") {{
            const scope = message.scope || "full";
            hello(scope, networkEventsForScope(scope), message.request_id || null);
          }}
        }} catch (_) {{}}
      }};
      bridgeSocket.onclose = function() {{
        const wasReady = bridgeSocketReady;
        bridgeSocketReady = false;
        bridgeSocket = null;
        if (!wasReady) bridgeWsFailCount += 1;
        const retry = Object.keys(bridgeInflight).map(function(key) {{ return bridgeInflight[key]; }});
        bridgeInflight = Object.create(null);
        if (retry.length) bridgeOutbox = retry.concat(bridgeOutbox).slice(-1000);
        if (bridgeWsFailCount >= Math.max(2, bridgeWsUrls.length)) {{
          startHttpPollFallback();
          return;
        }}
        bridgeState = "connecting";
        const retryDelay = bridgeWsFailCount < bridgeWsUrls.length ? 150 : 1200;
        bridgeSocketReconnectTimer = window.setTimeout(function() {{
          bridgeSocketReconnectTimer = 0;
          connectBridgeSocket();
        }}, retryDelay);
      }};
      bridgeSocket.onerror = function() {{
        try {{ bridgeSocket.close(); }} catch (_) {{}}
      }};
    }} catch (_) {{
      bridgeWsFailCount += 1;
      if (bridgeWsFailCount >= Math.max(2, bridgeWsUrls.length)) {{
        startHttpPollFallback();
        return;
      }}
      bridgeSocketReconnectTimer = window.setTimeout(function() {{
        bridgeSocketReconnectTimer = 0;
        connectBridgeSocket();
      }}, 150);
    }}
  }};
  const originalFetch = window.fetch;
  if (originalFetch) {{
    window.fetch = function(input, init) {{
      const startedAt = Date.now();
      const url = typeof input === "string" ? input : (input && input.url) || "";
      const method = (init && init.method) || (input && input.method) || "GET";
      const localReqId = nextClientReqId();
      let clientReqId = null;
      let nextInput = input;
      let nextInit = init;
      let requestHeaders = [];
      try {{
        if (typeof Request !== "undefined" && input instanceof Request) {{
          requestHeaders = headerPairsFromHeaders(init && init.headers ? init.headers : input.headers);
        }} else {{
          requestHeaders = headerPairsFromHeaders(init && init.headers ? init.headers : undefined);
        }}
        if (canAttachClientReqHeader(url)) {{
          clientReqId = localReqId;
          if (typeof Request !== "undefined" && input instanceof Request) {{
            const headers = new Headers(init && init.headers ? init.headers : input.headers);
            headers.set(clientReqHeader, clientReqId);
            nextInput = new Request(input, Object.assign({{}}, init || {{}}, {{headers: headers}}));
            nextInit = undefined;
          }} else {{
            const headers = new Headers(init && init.headers ? init.headers : undefined);
            headers.set(clientReqHeader, clientReqId);
            nextInit = Object.assign({{}}, init || {{}}, {{headers: headers}});
          }}
        }}
      }} catch (_) {{
        clientReqId = null;
        nextInput = input;
        nextInit = init;
      }}
      return originalFetch.call(this, nextInput, nextInit).then(function(response) {{
        try {{
          const cl = response.headers && response.headers.get ? Number(response.headers.get("content-length")) : NaN;
          recordNetwork({{
            url: response.url || url,
            method: method,
            status: response.status,
            type: "Fetch",
            at_ms: startedAt,
            duration_ms: Math.max(0, Date.now() - startedAt),
            size_bytes: Number.isFinite(cl) && cl >= 0 ? cl : null,
            client_req_id: clientReqId,
            local_req_id: localReqId,
            query_params: queryPairs(response.url || url),
            request_headers: requestHeaders,
            response_headers: headerPairsFromHeaders(response.headers),
            from_cache: response.status === 304
          }});
        }} catch (_) {{}}
        return response;
      }}, function(err) {{
        try {{
          recordNetwork({{
            url: url,
            method: method,
            status: 0,
            type: "Fetch",
            at_ms: startedAt,
            duration_ms: Math.max(0, Date.now() - startedAt),
            client_req_id: clientReqId,
            local_req_id: localReqId,
            query_params: queryPairs(url),
            request_headers: requestHeaders,
            response_headers: [],
            error_text: String(err && err.message || err || "Network error")
          }});
        }} catch (_) {{}}
        throw err;
      }});
    }};
  }}
  if (window.XMLHttpRequest && window.XMLHttpRequest.prototype) {{
    const xhrProto = window.XMLHttpRequest.prototype;
    const origOpen = xhrProto.open;
    const origSetHeader = xhrProto.setRequestHeader;
    const origSend = xhrProto.send;
    const xhrStateMap = new WeakMap();
    xhrProto.open = function(m, u) {{
      xhrStateMap.set(this, {{
        method: m || "GET",
        url: u || "",
        requestHeaders: [],
        clientReqId: null,
        localReqId: nextClientReqId(),
        startedAt: Date.now()
      }});
      return origOpen.apply(this, arguments);
    }};
    xhrProto.setRequestHeader = function(name, value) {{
      const st = xhrStateMap.get(this);
      if (st) {{
        try {{ st.requestHeaders.push([String(name), String(value)]); }} catch (_) {{}}
      }}
      return origSetHeader.apply(this, arguments);
    }};
    xhrProto.send = function() {{
      const xhr = this;
      const st = xhrStateMap.get(xhr);
      if (st) {{
        st.startedAt = Date.now();
        try {{
          if (canAttachClientReqHeader(st.url)) {{
            st.clientReqId = st.localReqId;
            origSetHeader.call(xhr, clientReqHeader, st.clientReqId);
          }}
        }} catch (_) {{
          st.clientReqId = null;
        }}
        if (!xhr.__bifrost_devtools_hooked__) {{
          xhr.__bifrost_devtools_hooked__ = true;
          xhr.addEventListener("loadend", function() {{
            const cur = xhrStateMap.get(xhr);
            if (!cur) return;
            try {{
              const respUrl = xhr.responseURL || cur.url;
              const respHeaders = xhrResponseHeaders(xhr);
              const cl = Number(xhr.getResponseHeader && xhr.getResponseHeader("content-length"));
              recordNetwork({{
                url: respUrl,
                method: cur.method,
                status: xhr.status,
                type: "XHR",
                at_ms: cur.startedAt,
                duration_ms: Math.max(0, Date.now() - cur.startedAt),
                size_bytes: Number.isFinite(cl) && cl >= 0 ? cl : null,
                client_req_id: cur.clientReqId,
                local_req_id: cur.localReqId,
                query_params: queryPairs(respUrl),
                request_headers: cur.requestHeaders.slice(),
                response_headers: respHeaders,
                from_cache: xhr.status === 304,
                error_text: xhr.status === 0 ? "XHR network/abort error" : null
              }});
            }} catch (_) {{}}
          }});
        }}
      }}
      return origSend.apply(this, arguments);
    }};
  }}
  try {{
    const notifyRouteChange = function() {{
      window.setTimeout(function() {{ hello("meta", []); }}, 50);
    }};
    if (window.history) {{
      ["pushState", "replaceState"].forEach(function(fnName) {{
        const orig = window.history[fnName];
        if (typeof orig !== "function") return;
        window.history[fnName] = function() {{
          const res = orig.apply(this, arguments);
          notifyRouteChange();
          return res;
        }};
      }});
    }}
    window.addEventListener("popstate", notifyRouteChange, false);
    window.addEventListener("hashchange", notifyRouteChange, false);
  }} catch (_) {{}}
  try {{
    const isExternalMutation = function(mutation) {{
      if (!mutation || isBridgeInternalNode(mutation.target)) return false;
      if (mutation.type === "childList") return isExternalStructuralMutation(mutation);
      return mutation.type === "attributes" || mutation.type === "characterData";
    }};
    const observer = new MutationObserver(function(mutations) {{
      if (mutations.some(isExternalMutation)) scheduleDomRefresh(350);
    }});
    observer.observe(document.documentElement || document, {{
      childList: true,
      attributes: true,
      characterData: true,
      subtree: true
    }});
  }} catch (_) {{}}
  window.addEventListener("resize", updateHighlightOverlay, true);
  window.addEventListener("scroll", updateHighlightOverlay, true);
  if (document.readyState === "loading") {{
    document.addEventListener("DOMContentLoaded", function() {{
      lastStorageSnapshot = JSON.stringify(storageSnapshot());
      connectBridgeSocket();
      hello("full", networkEventsForScope("full"));
    }}, {{once: true}});
  }} else {{
    lastStorageSnapshot = JSON.stringify(storageSnapshot());
    connectBridgeSocket();
    hello("full", networkEventsForScope("full"));
  }}
}})();
</script>"##
    )
}

pub(super) fn maybe_inject_devtools_bridge_html_with_nonce(
    body: Bytes,
    content_type: &str,
    rules: &ResolvedRules,
    state: Option<&AdminState>,
    record_url: &str,
    traffic_id: &str,
    csp_nonce: Option<&str>,
) -> Bytes {
    if !content_type.to_ascii_lowercase().starts_with("text/html")
        || !devtools_bridge_requested(rules)
    {
        return body;
    }
    let Some(state) = state else {
        return body;
    };
    let Some(devtools_rule) = effective_devtools_rule(rules) else {
        return body;
    };

    let input = RegisterPageInput {
        url: record_url.to_string(),
        origin: origin_from_url(record_url),
        traffic_id: traffic_id.to_string(),
        mode: admin_devtools_mode(&devtools_rule),
        matched_rule: devtools_matched_rule(rules),
    };
    let (page_id, token) = state.devtools_broker.register_page_candidate(input);
    let script = devtools_bridge_script(&page_id, &token, csp_nonce);
    let html = String::from_utf8_lossy(&body);
    let html = mark_devtools_static_resource_urls(&html, &page_id, &origin_from_url(record_url));
    Bytes::from(insert_devtools_bridge_script(&html, &script))
}

#[allow(dead_code)]
pub(super) fn maybe_inject_devtools_bridge_html(
    body: Bytes,
    content_type: &str,
    rules: &ResolvedRules,
    state: Option<&AdminState>,
    record_url: &str,
    traffic_id: &str,
) -> Bytes {
    maybe_inject_devtools_bridge_html_with_nonce(
        body,
        content_type,
        rules,
        state,
        record_url,
        traffic_id,
        None,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::server::RuleValue;
    use bifrost_core::Protocol;
    use hyper::header::HeaderValue;

    #[test]
    fn test_bare_devtools_rule_defaults_to_control_bridge() {
        let rule = parse_devtools_rule_value("");
        assert_eq!(rule.mode, DevtoolsMode::Control);
        assert_eq!(rule.inject, DevtoolsInjectMode::Auto);
        assert!(!rule.deny);
    }

    #[test]
    fn test_devtools_client_request_id_header_is_internal_only() {
        let mut headers = hyper::HeaderMap::new();
        headers.insert(
            HeaderName::from_static(DEVTOOLS_CLIENT_REQ_ID_HEADER),
            HeaderValue::from_static("pg_1-req"),
        );
        headers.insert("x-user-header", HeaderValue::from_static("visible"));

        assert_eq!(
            take_devtools_client_req_id(&mut headers),
            Some("pg_1-req".to_string())
        );
        assert!(!headers.contains_key(DEVTOOLS_CLIENT_REQ_ID_HEADER));
        assert_eq!(
            super::super::headers_to_pairs(&headers),
            vec![("x-user-header".to_string(), "visible".to_string())]
        );
    }

    #[test]
    fn test_devtools_client_request_id_query_is_stripped_from_uri() {
        let mut uri: Uri = "/asset/app.js?x=1&__bifrost_client_req_id=pg_1-tag-1&y=2"
            .parse()
            .unwrap();

        assert_eq!(
            take_devtools_client_req_id_from_uri(&mut uri),
            Some("pg_1-tag-1".to_string())
        );
        assert_eq!(uri.to_string(), "/asset/app.js?x=1&y=2");
    }

    #[test]
    fn test_static_resource_marking_stays_same_origin() {
        let html = r#"<html><head>
<script src="/same.js"></script>
<script src="relative.js"></script>
<script src="https://example.test/app.js"></script>
<script src="https://cdn.example.test/cdn.js"></script>
<img src="//cdn.example.test/image.png">
</head></html>"#;

        let marked = mark_devtools_static_resource_urls(html, "pg_test", "https://example.test");

        assert!(marked.contains("/same.js?__bifrost_client_req_id=pg_test-tag-1"));
        assert!(marked.contains("relative.js?__bifrost_client_req_id=pg_test-tag-2"));
        assert!(
            marked.contains("https://example.test/app.js?__bifrost_client_req_id=pg_test-tag-3")
        );
        assert!(marked.contains(r#"src="https://cdn.example.test/cdn.js""#));
        assert!(marked.contains(r#"src="//cdn.example.test/image.png""#));
    }

    fn matched_rule(value: &str) -> RuleValue {
        RuleValue {
            pattern: "example.test".to_string(),
            protocol: Protocol::DevTools,
            value: value.to_string(),
            options: std::collections::HashMap::new(),
            rule_name: Some("devtools-rule".to_string()),
            raw: Some(format!("example.test devtools://{value}")),
            line: Some(7),
            auto_tls_intercept: false,
        }
    }

    #[test]
    fn devtools_rule_parser_and_effective_rule_cover_modes_deny_and_allowlist() {
        let parsed = parse_devtools_rule_value(
            "mode=read,inject=off&deny=yes,evaluate_allowlist=['document.title'|'location.href'],unknown=x",
        );
        assert_eq!(parsed.mode, DevtoolsMode::Read);
        assert_eq!(parsed.inject, DevtoolsInjectMode::Off);
        assert!(parsed.deny);
        assert_eq!(
            parsed.evaluate_allowlist,
            ["document.title", "location.href"]
        );

        let mut rules = ResolvedRules {
            rules: vec![matched_rule(
                "mode=control,inject=bridge,evaluate_allowlist=[a|b]",
            )],
            ..Default::default()
        };
        assert!(devtools_bridge_requested(&rules));
        let matched = devtools_matched_rule(&rules).unwrap();
        assert_eq!(matched.pattern, "example.test");
        assert_eq!(matched.line, Some(7));
        assert_eq!(matched.evaluate_allowlist, ["a", "b"]);

        rules.devtools = Some(DevtoolsRule {
            deny: true,
            inject: DevtoolsInjectMode::Bridge,
            ..Default::default()
        });
        assert!(!devtools_bridge_requested(&rules));
        assert_eq!(
            admin_devtools_mode(rules.devtools.as_ref().unwrap()),
            AdminDevtoolsMode::Control
        );
    }

    #[test]
    fn client_request_id_helpers_cover_absolute_url_empty_duplicate_and_replay_cases() {
        let mut absolute: Uri = "https://example.test/a?__bifrost_client_req_id=first&x=1&__bifrost_client_req_id=second"
            .parse()
            .unwrap();
        assert_eq!(
            take_devtools_client_req_id_from_uri(&mut absolute),
            Some("first".to_string())
        );
        assert_eq!(absolute.to_string(), "https://example.test/a?x=1");
        assert_eq!(
            strip_devtools_client_req_id_from_url(
                "https://example.test/a?x=1&__bifrost_client_req_id=url-id#frag"
            ),
            "https://example.test/a?x=1#frag"
        );
        assert_eq!(
            strip_devtools_client_req_id_from_url("not a url?__bifrost_client_req_id=x"),
            "not a url?__bifrost_client_req_id=x"
        );
        assert!(strip_devtools_client_req_id_query(Some("__bifrost_client_req_id=%20")).is_none());
        assert!(is_devtools_client_req_id_header(
            "X-BIFROST-CLIENT-REQUEST-ID"
        ));

        let mut record = TrafficRecord::new(
            "id".to_string(),
            "GET".to_string(),
            "https://example.test".to_string(),
        );
        attach_devtools_client_req_id(&mut record, &Some(" value ".to_string()));
        assert_eq!(record.devtools_client_req_id.as_deref(), Some("value"));
        record.is_replay = true;
        attach_devtools_client_req_id(&mut record, &Some("replacement".to_string()));
        assert_eq!(record.devtools_client_req_id.as_deref(), Some("value"));
    }

    #[test]
    fn bridge_html_helpers_cover_insertion_resource_markers_and_origin_edges() {
        assert_eq!(
            origin_from_url("https://example.test:8443/a"),
            "https://example.test:8443"
        );
        assert_eq!(origin_from_url("invalid"), "");
        assert_eq!(
            insert_devtools_bridge_script("<head></head>", "<script>x</script>"),
            "<head><script>x</script></head>"
        );
        let turkish = "<!-- İİİ --><HEAD lang=\"tr\"></HEAD>";
        let injected_tr = insert_devtools_bridge_script(turkish, "<script>x</script>");
        assert!(injected_tr.contains("<HEAD lang=\"tr\"><script>x</script></HEAD>"));
        assert!(
            insert_devtools_bridge_script("<html><body>x</body></html>", "<script>x</script>")
                .contains("<html><script>")
        );
        assert!(
            insert_devtools_bridge_script("fragment", "<script>x</script>").starts_with("<script>")
        );

        let html = r#"<img srcset="/one.png 1x, /two.png 2x"><link imagesrcset="data:image/png,x 1x"><video poster="/poster.png#part"></video>"#;
        let marked = mark_devtools_static_resource_urls(html, "page", "https://example.test");
        assert!(marked.contains("/one.png?__bifrost_client_req_id=page-tag-1 1x"));
        assert!(marked.contains("/two.png?__bifrost_client_req_id=page-tag-2 2x"));
        assert!(marked.contains("/poster.png?__bifrost_client_req_id=page-tag-3#part"));
        assert_eq!(
            mark_resource_url("#anchor", "p", "https://example.test", 1),
            "#anchor"
        );
        assert_eq!(
            mark_resource_url("mailto:a@example.test", "p", "https://example.test", 1),
            "mailto:a@example.test"
        );
        assert!(!resource_url_matches_page_origin("/a", ""));
        assert!(!resource_url_matches_page_origin(
            "//cdn.test/a",
            "https://example.test"
        ));
    }

    #[test]
    fn maybe_inject_devtools_bridge_registers_page_and_marks_resources() {
        let state = AdminState::new(9900);
        let rules = ResolvedRules {
            rules: vec![matched_rule(
                "mode=read,inject=bridge,evaluate_allowlist=[document.title]",
            )],
            ..Default::default()
        };
        let body = Bytes::from_static(
            br#"<!doctype html><html><head><script src="/app.js"></script></head><body>ok</body></html>"#,
        );
        let injected = maybe_inject_devtools_bridge_html(
            body,
            "text/html; charset=utf-8",
            &rules,
            Some(&state),
            "https://example.test/page",
            "traffic-1",
        );
        let html = String::from_utf8(injected.to_vec()).unwrap();
        assert!(html.contains("__bifrost_devtools_bridge__"));
        assert!(html.contains("/_bifrost/api/devtools/bridge/"));
        assert!(html.contains("handleDomQueryCommand"));
        assert!(html.contains("payload.request_id"));
        assert!(html.contains("max_result_chars"));
        assert!(html.contains("/app.js?__bifrost_client_req_id="));

        let unchanged = maybe_inject_devtools_bridge_html(
            Bytes::from_static(b"{}"),
            "application/json",
            &rules,
            Some(&state),
            "https://example.test/page",
            "traffic-2",
        );
        assert_eq!(unchanged, Bytes::from_static(b"{}"));
        let no_state = maybe_inject_devtools_bridge_html(
            Bytes::from_static(b"<html></html>"),
            "text/html",
            &rules,
            None,
            "https://example.test/page",
            "traffic-3",
        );
        assert_eq!(no_state, Bytes::from_static(b"<html></html>"));
    }

    #[test]
    fn test_static_marking_skips_es_modules_canonical_links_comments_and_inline_scripts() {
        let html = r#"<html><head>
<!-- <img src="/comment.png"> -->
<link rel="canonical" href="https://example.test/page">
<link rel="stylesheet" href="/app.css">
<script type="module" src="/entry.mjs"></script>
<script>const s = '<img src="/inside-script.png">';</script>
<img srcset="/cdn/w_400,f_auto/pic.png 1x, /cdn/w_800,f_auto/pic.png 2x">
</head></html>"#;
        let marked = mark_devtools_static_resource_urls(html, "pg_safe", "https://example.test");
        assert!(marked.contains(r#"<!-- <img src="/comment.png"> -->"#));
        assert!(marked.contains(r#"<link rel="canonical" href="https://example.test/page">"#));
        assert!(marked.contains(r#"/app.css?__bifrost_client_req_id=pg_safe-tag-"#));
        assert!(marked.contains(r#"<script type="module" src="/entry.mjs"></script>"#));
        assert!(marked.contains(r#"const s = '<img src="/inside-script.png">';"#));
        assert!(marked.contains("/cdn/w_400,f_auto/pic.png?__bifrost_client_req_id="));
        assert!(marked.contains("/cdn/w_800,f_auto/pic.png?__bifrost_client_req_id="));
    }

    #[test]
    fn test_strip_query_preserves_untouched_encoding_and_bare_flags() {
        let mut uri: Uri = "/api/s3?flag&name=hello%20world&__bifrost_client_req_id=pg-1&sig=a%2Bb"
            .parse()
            .unwrap();
        assert_eq!(
            take_devtools_client_req_id_from_uri(&mut uri),
            Some("pg-1".to_string())
        );
        assert_eq!(uri.to_string(), "/api/s3?flag&name=hello%20world&sig=a%2Bb");
    }

    #[test]
    fn test_sec_fetch_dest_guard_skips_fetch_html_fragments() {
        let rules = ResolvedRules {
            rules: vec![matched_rule("")],
            ..Default::default()
        };
        assert!(devtools_bridge_applicable_for_request(
            &rules,
            &[("sec-fetch-dest".to_string(), "document".to_string())]
        ));
        assert!(devtools_bridge_applicable_for_request(&rules, &[]));
        assert!(!devtools_bridge_applicable_for_request(
            &rules,
            &[("sec-fetch-dest".to_string(), "empty".to_string())]
        ));
        assert!(!devtools_bridge_applicable_for_request(
            &rules,
            &[("X-Requested-With".to_string(), "XMLHttpRequest".to_string())]
        ));
    }

    #[test]
    fn test_csp_relaxation_reuses_nonce_and_respects_read_mode() {
        let mut headers = hyper::HeaderMap::new();
        headers.insert(
            "content-security-policy",
            HeaderValue::from_static(
                "default-src 'self'; script-src 'nonce-abc123'; connect-src 'self'",
            ),
        );
        let control_rules = ResolvedRules {
            rules: vec![matched_rule("")],
            ..Default::default()
        };
        let nonce = relax_csp_for_devtools(&mut headers, &control_rules);
        assert_eq!(nonce.as_deref(), Some("abc123"));
        let csp = headers
            .get("content-security-policy")
            .unwrap()
            .to_str()
            .unwrap();
        assert!(csp.contains("'unsafe-eval'"));
        assert!(csp.contains("wss:"));
        assert!(
            !csp.contains("'unsafe-inline'"),
            "nonce present should avoid unsafe-inline"
        );

        let mut ro_headers = hyper::HeaderMap::new();
        ro_headers.insert(
            "content-security-policy",
            HeaderValue::from_static("script-src 'self'"),
        );
        let read_rules = ResolvedRules {
            rules: vec![matched_rule("mode=read")],
            ..Default::default()
        };
        let ro_nonce = relax_csp_for_devtools(&mut ro_headers, &read_rules);
        assert!(ro_nonce.is_none());
        let ro_csp = ro_headers
            .get("content-security-policy")
            .unwrap()
            .to_str()
            .unwrap();
        assert!(ro_csp.contains("'unsafe-inline'"));
        assert!(
            !ro_csp.contains("'unsafe-eval'"),
            "read mode must not add unsafe-eval"
        );
    }

    #[test]
    fn test_bridge_script_contains_mobile_same_origin_http_fallback_and_safety_hooks() {
        let script = devtools_bridge_script("pg_mob", "tok_mob", Some("n123"));
        assert!(script.contains(r#"nonce="n123""#));
        assert!(script.contains("location.host"));
        assert!(script.contains("startHttpPollFallback"));
        assert!(script.contains("pageshow"));
        assert!(script.contains("touchstart"));
        assert!(script.contains("unhandledrejection"));
        assert!(script.contains("shouldMarkElementAttr"));
        assert!(script.contains("XMLHttpRequest.prototype"));
        assert!(script.contains("occluded_by"));
    }
}
