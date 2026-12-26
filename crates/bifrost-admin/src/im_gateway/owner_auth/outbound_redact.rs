use std::borrow::Cow;
use std::sync::OnceLock;

use regex::Regex;

const REDACTED_MARKER: &str = "[REDACTED]";

struct RedactionRules {
    pem_block: Regex,
    pem_truncated: Regex,
    known_prefix_tokens: Regex,
    jwt_token: Regex,
    auth_header: Regex,
    bearer_token: Regex,
    cookie_header: Regex,
    named_secret_kv: Regex,
    url_userinfo: Regex,
}

fn rules() -> &'static RedactionRules {
    static RULES: OnceLock<RedactionRules> = OnceLock::new();
    RULES.get_or_init(|| RedactionRules {
        // Complete PEM private key block across multiple lines.
        pem_block: Regex::new(
            r"(?s)-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----.*?-----END [A-Z0-9 ]*PRIVATE KEY-----",
        )
        .expect("valid pem_block regex"),
        // Truncated PEM private key header + key body (e.g. streamed progress card chunk).
        pem_truncated: Regex::new(r"-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----[A-Za-z0-9+/=\r\n\s]{16,}")
            .expect("valid pem_truncated regex"),
        // High-entropy known credential prefixes (OpenAI/Anthropic sk-, GitHub ghp_/gho_/...,
        // Slack xox*, AWS AKIA/ASIA, Google AIza, Feishu t-/u- long access tokens).
        known_prefix_tokens: Regex::new(
            r"\b(?:sk-(?:proj-|ant-[A-Za-z0-9_-]{2,}-)?[A-Za-z0-9_-]{20,}|(?:ghp|gho|ghu|ghs|ghr)_[A-Za-z0-9]{20,}|github_pat_[A-Za-z0-9_]{22,}|xox[baprs]-[A-Za-z0-9-]{16,}|(?:AKIA|ASIA)[0-9A-Z]{16}|AIza[0-9A-Za-z_-]{35}|(?:t|u)-[a-z0-9]{24,})\b",
        )
        .expect("valid known_prefix_tokens regex"),
        // 3-segment JWT tokens (`eyJ... . eyJ... . sig`).
        jwt_token: Regex::new(
            r"\beyJ[A-Za-z0-9_-]{10,}\.eyJ[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}\b",
        )
        .expect("valid jwt_token regex"),
        // HTTP Authorization headers (`Authorization: Bearer/Basic/Token <secret>`).
        auth_header: Regex::new(
            r"(?i)(\bAuthorization\s*:\s*(?:Bearer|Basic|Token)\s+)([^\s'`\x22,;]{8,})",
        )
        .expect("valid auth_header regex"),
        // Standalone `Bearer <high-entropy token>` outside explicit `Authorization:` prefix.
        bearer_token: Regex::new(
            r"(?i)(\bBearer\s+)(eyJ[A-Za-z0-9_.-]{16,}|[A-Za-z0-9_./+=-]{20,})",
        )
        .expect("valid bearer_token regex"),
        // HTTP Cookie / Set-Cookie header lines containing `key=value` cookie pairs.
        cookie_header: Regex::new(r"(?im)((?:^|\b)(?:Set-)?Cookie\s*:\s*)([^\r\n]*=[^\r\n]{4,})")
            .expect("valid cookie_header regex"),
        // Explicit credential assignments (`app_secret=...`, `openai_api_key: ...`, etc.).
        named_secret_kv: Regex::new(
            r"(?i)((?:\b(?:feishu_app_secret|lark_app_secret|app_secret|secret_ref|client_secret|openai_api_key|anthropic_api_key|aws_secret_access_key|github_token|gh_token|private_key)\b)\s*['\x22]?\s*[:=]\s*['\x22]?)([A-Za-z0-9_./+=-]{12,})",
        )
        .expect("valid named_secret_kv regex"),
        // URL embedded credentials (`https://user:pass@host`).
        url_userinfo: Regex::new(
            r"([a-zA-Z][a-zA-Z0-9+.-]*://)([^/\s:@'\x22]{2,}:[^/\s@'\x22]{4,})@",
        )
        .expect("valid url_userinfo regex"),
    })
}

/// 0ms outbound credential redaction for non-owner group messages.
///
/// Redacts high-confidence credential patterns in-place with `[REDACTED]`
/// without blocking or distorting normal technical content, log IDs, code
/// snippets, or code review feedback.
pub fn redact_outbound_credentials<'a>(text: &'a str, extra_secrets: &[&str]) -> Cow<'a, str> {
    if text.is_empty() {
        return Cow::Borrowed(text);
    }

    let r = rules();
    let mut current: Cow<'a, str> = Cow::Borrowed(text);

    // 1. Exact runtime provider secrets (e.g. Feishu app_secret) when >= 8 chars.
    for raw_secret in extra_secrets {
        let secret = raw_secret.trim();
        if secret.len() >= 8 && current.contains(secret) {
            current = Cow::Owned(current.replace(secret, REDACTED_MARKER));
        }
    }

    // 2. PEM private keys (complete block first, then truncated streaming blocks).
    if current.contains("PRIVATE KEY-----") {
        if let Cow::Owned(replaced) = r.pem_block.replace_all(&current, REDACTED_MARKER) {
            current = Cow::Owned(replaced);
        }
        if let Cow::Owned(replaced) = r.pem_truncated.replace_all(&current, REDACTED_MARKER) {
            current = Cow::Owned(replaced);
        }
    }

    // 3. Known high-entropy token prefixes.
    if let Cow::Owned(replaced) = r.known_prefix_tokens.replace_all(&current, REDACTED_MARKER) {
        current = Cow::Owned(replaced);
    }

    // 4. JWT tokens (`eyJ...eyJ...`).
    if current.contains("eyJ") {
        if let Cow::Owned(replaced) = r.jwt_token.replace_all(&current, REDACTED_MARKER) {
            current = Cow::Owned(replaced);
        }
    }

    // 5. Authorization headers & standalone Bearer tokens.
    if let Cow::Owned(replaced) = r.auth_header.replace_all(&current, "${1}[REDACTED]") {
        current = Cow::Owned(replaced);
    }
    if let Cow::Owned(replaced) = r.bearer_token.replace_all(&current, "${1}[REDACTED]") {
        current = Cow::Owned(replaced);
    }

    // 6. Cookie / Set-Cookie headers.
    if let Cow::Owned(replaced) = r.cookie_header.replace_all(&current, "${1}[REDACTED]") {
        current = Cow::Owned(replaced);
    }

    // 7. Explicit secret key-value assignments (app_secret, client_secret, etc.).
    if let Cow::Owned(replaced) = r.named_secret_kv.replace_all(&current, "${1}[REDACTED]") {
        current = Cow::Owned(replaced);
    }

    // 8. URL userinfo (`https://user:pass@host`).
    if current.contains("://") && current.contains('@') {
        if let Cow::Owned(replaced) = r.url_userinfo.replace_all(&current, "${1}[REDACTED]@") {
            current = Cow::Owned(replaced);
        }
    }

    current
}

/// Recursively redact credential strings inside an outbound Feishu card / JSON payload.
pub fn redact_outbound_json_value(value: &mut serde_json::Value, extra_secrets: &[&str]) {
    match value {
        serde_json::Value::String(text) => {
            if let Cow::Owned(redacted) = redact_outbound_credentials(text, extra_secrets) {
                *text = redacted;
            }
        }
        serde_json::Value::Array(items) => {
            for item in items {
                redact_outbound_json_value(item, extra_secrets);
            }
        }
        serde_json::Value::Object(map) => {
            for (_, v) in map.iter_mut() {
                redact_outbound_json_value(v, extra_secrets);
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_high_risk_credentials_in_place() {
        let openai = "export KEY=sk-proj-abc1234567890ABCDEFGHIJKL";
        assert_eq!(
            redact_outbound_credentials(openai, &[]),
            "export KEY=[REDACTED]"
        );

        let gh =
            "token ghp_1234567890abcdefghij1234567890abcd and gho_ABCDEFGHIJKLMNOPQRSTUVWXYZ1234";
        let gh_out = redact_outbound_credentials(gh, &[]);
        assert_eq!(gh_out, "token [REDACTED] and [REDACTED]");

        let jwt = "jwt=eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.eyJzdWIiOiIxMjM0NTY3ODkwIiwibmFtZSI6IkFsaWNlIn0.SflKxwRJSMeKKF2QT4fwpMeJf36POk6yJV_adQssw5c";
        assert_eq!(redact_outbound_credentials(jwt, &[]), "jwt=[REDACTED]");

        let pem = "key:\n-----BEGIN RSA PRIVATE KEY-----\nMIIEpAIBAAKCAQEA1234567890abcdef\n-----END RSA PRIVATE KEY-----\ndone";
        assert_eq!(
            redact_outbound_credentials(pem, &[]),
            "key:\n[REDACTED]\ndone"
        );

        let auth = "Authorization: Bearer super_secret_token_9876543210";
        assert_eq!(
            redact_outbound_credentials(auth, &[]),
            "Authorization: Bearer [REDACTED]"
        );

        let cookie = "Cookie: session_id=xyz987654321; csrf=abc123\nNext line";
        assert_eq!(
            redact_outbound_credentials(cookie, &[]),
            "Cookie: [REDACTED]\nNext line"
        );

        let feishu_secret = r#"{"app_secret": "myFeishuSecretValue12345"}"#;
        assert_eq!(
            redact_outbound_credentials(feishu_secret, &[]),
            r#"{"app_secret": "[REDACTED]"}"#
        );

        // Exact provider secret match even without label or known prefix
        let exact = "Leaked secret value: customRawSecret9988";
        assert_eq!(
            redact_outbound_credentials(exact, &["customRawSecret9988"]),
            "Leaked secret value: [REDACTED]"
        );

        let url = "https://alice:s3cr3tPass@internal.example.com/api";
        assert_eq!(
            redact_outbound_credentials(url, &[]),
            "https://[REDACTED]@internal.example.com/api"
        );
    }

    #[test]
    fn preserves_normal_technical_content_log_ids_and_code_review() {
        let normal = concat!(
            "## MR #1982 Code Review\n",
            "- Log ID: `202612262230150100190830451A2B3C`\n",
            "- Commit SHA: `7e00a7ad40ea275482230f42f57c824d65fabf75`\n",
            "- File: `crates/bifrost-admin/src/token_parser.rs:42`\n",
            "```rust\n",
            "let token_count = parse_tokens(&input);\n",
            "let cookie_header = req.headers().get(\"cookie\");\n",
            "assert_eq!(status, 200);\n",
            "```\n",
            "Conclusion: LGTM, no P0/P1 defects found. Approved!"
        );
        let result = redact_outbound_credentials(normal, &["different_provider_secret_xyz"]);
        assert!(matches!(result, Cow::Borrowed(_)));
        assert_eq!(result, normal);
    }

    #[test]
    fn redacts_nested_json_card_strings() {
        assert_eq!(redact_outbound_credentials("", &[]), "");
        let truncated_pem = "-----BEGIN EC PRIVATE KEY-----\nMHcCAQEEIGf1234567890abcdefghijk";
        assert_eq!(
            redact_outbound_credentials(truncated_pem, &[]),
            "[REDACTED]"
        );

        let mut card = serde_json::json!({
            "schema": "2.0",
            "body": {
                "elements": [
                    {
                        "tag": "markdown",
                        "content": "Found header Authorization: Bearer abcd1234efgh5678ijkl"
                    },
                    ["nested sk-proj-abcdefghijklmnopqrstuvwxyz12345", 42]
                ]
            }
        });
        redact_outbound_json_value(&mut card, &[]);
        assert_eq!(
            card["body"]["elements"][0]["content"],
            "Found header Authorization: Bearer [REDACTED]"
        );
        assert_eq!(card["body"]["elements"][1][0], "nested [REDACTED]");
    }
}
