use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use parking_lot::RwLock;
use serde::{Deserialize, Serialize};
use url::Url;

use crate::config::{AutomationError, BrowserUseConfig, ComputerUseConfig, Result};
use crate::keymap::KeyChord;

/// Orthogonal access level for both Computer Use and Browser Use remote scopes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AutomationScope {
    #[default]
    None,
    Observe,
    Control,
}

impl AutomationScope {
    pub fn allows_observe(self) -> bool {
        matches!(self, Self::Observe | Self::Control)
    }

    pub fn allows_control(self) -> bool {
        matches!(self, Self::Control)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActionTier {
    Observe,
    Control,
}

pub fn computer_action_tier(op: &str) -> ActionTier {
    match op {
        "status" | "apps" | "windows" | "state" | "screenshot" => ActionTier::Observe,
        _ => ActionTier::Control,
    }
}

pub fn browser_action_tier(op: &str) -> ActionTier {
    match op {
        "status" | "tabs" | "state" | "screenshot" | "console" | "extract_content" | "profiles"
        | "history" | "print_pdf" | "wait_for_response" | "network" | "network_detail"
        | "inspect_style" | "diagnose" | "perf" => ActionTier::Observe,
        _ => ActionTier::Control,
    }
}

/// Detects destructive OS shortcuts that should be blocked when
/// `ComputerUseConfig::block_high_risk_shortcuts` is enabled.
pub fn is_high_risk_shortcut(chord: &KeyChord) -> bool {
    let key = chord.dom_key.to_ascii_lowercase();
    let m = chord.modifiers;
    // Cmd+Q / Shift+Cmd+Q (quit app / logout)
    if m.meta && key == "q" {
        return true;
    }
    // Cmd+Opt+Esc (Force Quit Applications)
    if m.meta && m.alt && key == "escape" {
        return true;
    }
    // Ctrl+Alt+Delete / Ctrl+Cmd+Q (lock screen)
    if (m.ctrl && m.alt && (key == "delete" || key == "backspace"))
        || (m.ctrl && m.meta && key == "q")
    {
        return true;
    }
    // Shift+Cmd+Delete / Shift+Cmd+Backspace (Finder Empty Trash; plain Cmd+Backspace stays allowed for text editing)
    if m.meta && m.shift && (key == "backspace" || key == "delete") {
        return true;
    }
    false
}

pub fn enforce_high_risk_shortcut(cfg: &ComputerUseConfig, chord: &KeyChord) -> Result<()> {
    if cfg.block_high_risk_shortcuts && is_high_risk_shortcut(chord) {
        return Err(AutomationError::PolicyDenied(format!(
            "high-risk shortcut '{}' is blocked by local computer_use.block_high_risk_shortcuts policy",
            chord.dom_key
        )));
    }
    Ok(())
}

pub use crate::rate_limit::ActionRateLimiter;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalDecision {
    Always,
    Session,
    Deny,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppApprovalsSnapshot {
    pub always: Vec<String>,
    pub session: Vec<String>,
    pub denied: Vec<String>,
    #[serde(default)]
    pub pending: Vec<String>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct PersistedApprovals {
    #[serde(default)]
    always: Vec<String>,
    #[serde(default)]
    denied: Vec<String>,
}

/// Persistent + per-session application approval state used when `require_app_approval` is enabled.
#[derive(Debug, Default, Clone)]
pub struct AppApprovalStore {
    always: Arc<RwLock<HashSet<String>>>,
    session: Arc<RwLock<HashSet<String>>>,
    denied: Arc<RwLock<HashSet<String>>>,
    pending: Arc<RwLock<HashSet<String>>>,
    storage_path: Arc<Option<PathBuf>>,
}

impl AppApprovalStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_storage(path: PathBuf) -> Self {
        let mut always = HashSet::new();
        let mut denied = HashSet::new();
        if let Ok(raw) = std::fs::read_to_string(&path) {
            if let Ok(parsed) = serde_json::from_str::<PersistedApprovals>(&raw) {
                for a in parsed.always {
                    let k = a.trim().to_ascii_lowercase();
                    if !k.is_empty() {
                        always.insert(k);
                    }
                }
                for d in parsed.denied {
                    let k = d.trim().to_ascii_lowercase();
                    if !k.is_empty() {
                        always.remove(&k);
                        denied.insert(k);
                    }
                }
            }
        }
        Self {
            always: Arc::new(RwLock::new(always)),
            session: Arc::new(RwLock::new(HashSet::new())),
            denied: Arc::new(RwLock::new(denied)),
            pending: Arc::new(RwLock::new(HashSet::new())),
            storage_path: Arc::new(Some(path)),
        }
    }

    fn persist(&self) {
        let Some(path) = self.storage_path.as_ref() else {
            return;
        };
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let mut always: Vec<String> = self.always.read().iter().cloned().collect();
        always.sort();
        let mut denied: Vec<String> = self.denied.read().iter().cloned().collect();
        denied.sort();
        let payload = PersistedApprovals { always, denied };
        if let Ok(raw) = serde_json::to_string_pretty(&payload) {
            let _ = std::fs::write(path, raw);
        }
    }

    pub fn approve(&self, app_or_bundle: &str) {
        self.set_decision(app_or_bundle, ApprovalDecision::Session);
    }

    pub fn approve_always(&self, app_or_bundle: &str) {
        self.set_decision(app_or_bundle, ApprovalDecision::Always);
    }

    pub fn deny(&self, app_or_bundle: &str) {
        self.set_decision(app_or_bundle, ApprovalDecision::Deny);
    }

    pub fn set_decision(&self, app_or_bundle: &str, decision: ApprovalDecision) {
        let key = app_or_bundle.trim().to_ascii_lowercase();
        if key.is_empty() {
            return;
        }
        self.pending.write().remove(&key);
        match decision {
            ApprovalDecision::Always => {
                self.denied.write().remove(&key);
                self.session.write().remove(&key);
                self.always.write().insert(key);
                self.persist();
            }
            ApprovalDecision::Session => {
                self.denied.write().remove(&key);
                self.session.write().insert(key);
                self.persist();
            }
            ApprovalDecision::Deny => {
                self.always.write().remove(&key);
                self.session.write().remove(&key);
                self.denied.write().insert(key);
                self.persist();
            }
        }
    }

    pub fn clear(&self, app_or_bundle: &str) {
        let key = app_or_bundle.trim().to_ascii_lowercase();
        if key.is_empty() {
            return;
        }
        let changed = self.always.write().remove(&key) | self.denied.write().remove(&key);
        self.session.write().remove(&key);
        self.pending.write().remove(&key);
        if changed {
            self.persist();
        }
    }

    pub fn list_approved(&self) -> Vec<String> {
        let mut combined: HashSet<String> = self.always.read().iter().cloned().collect();
        combined.extend(self.session.read().iter().cloned());
        let mut v: Vec<String> = combined.into_iter().collect();
        v.sort();
        v
    }

    pub fn list_denied(&self) -> Vec<String> {
        let mut v: Vec<String> = self.denied.read().iter().cloned().collect();
        v.sort();
        v
    }

    pub fn snapshot(&self) -> AppApprovalsSnapshot {
        let mut always: Vec<String> = self.always.read().iter().cloned().collect();
        always.sort();
        let mut session: Vec<String> = self.session.read().iter().cloned().collect();
        session.sort();
        let mut denied: Vec<String> = self.denied.read().iter().cloned().collect();
        denied.sort();
        let mut pending: Vec<String> = self.pending.read().iter().cloned().collect();
        pending.sort();
        AppApprovalsSnapshot {
            always,
            session,
            denied,
            pending,
        }
    }

    fn normalize_candidates(app_name: Option<&str>, bundle_id: Option<&str>) -> Vec<String> {
        [app_name, bundle_id]
            .into_iter()
            .flatten()
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty())
            .collect()
    }

    fn is_any_denied(&self, candidates: &[String]) -> bool {
        let denied = self.denied.read();
        candidates.iter().any(|c| denied.contains(c))
    }

    pub fn is_denied(&self, app_name: Option<&str>, bundle_id: Option<&str>) -> bool {
        let candidates = Self::normalize_candidates(app_name, bundle_id);
        !candidates.is_empty() && self.is_any_denied(&candidates)
    }

    pub fn is_approved(&self, app_name: Option<&str>, bundle_id: Option<&str>) -> bool {
        let candidates = Self::normalize_candidates(app_name, bundle_id);
        if candidates.is_empty() {
            return false;
        }
        let always = self.always.read();
        let session = self.session.read();
        candidates
            .iter()
            .any(|c| always.contains(c) || session.contains(c))
    }

    pub fn check(
        &self,
        cfg: &ComputerUseConfig,
        app_name: Option<&str>,
        bundle_id: Option<&str>,
    ) -> Result<()> {
        let candidates = Self::normalize_candidates(app_name, bundle_id);
        if candidates.is_empty() {
            return Ok(());
        }
        if self.is_any_denied(&candidates) {
            return Err(AutomationError::PolicyDenied(format!(
                "target app '{}' was explicitly denied by local approval policy",
                app_name.or(bundle_id).unwrap_or("unknown")
            )));
        }
        if !cfg.require_app_approval {
            return Ok(());
        }
        let always = self.always.read();
        let session = self.session.read();
        if candidates
            .iter()
            .any(|c| always.contains(c) || session.contains(c))
        {
            return Ok(());
        }
        let pending_key = bundle_id
            .or(app_name)
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty());
        if let Some(k) = pending_key {
            self.pending.write().insert(k);
        }
        Err(AutomationError::PolicyDenied(format!(
            "target app '{}' requires per-app approval (approve via WebUI Pending Approvals, `approve_app`, or disable computer_use.require_app_approval)",
            app_name.or(bundle_id).unwrap_or("unknown")
        )))
    }

    pub fn check_or_wait(
        &self,
        cfg: &ComputerUseConfig,
        app_name: Option<&str>,
        bundle_id: Option<&str>,
        wait_ms: u64,
        abort: &AbortSwitch,
    ) -> Result<()> {
        let mut last_err = match self.check(cfg, app_name, bundle_id) {
            Ok(()) => return Ok(()),
            Err(err) => err,
        };
        let candidates = Self::normalize_candidates(app_name, bundle_id);
        if wait_ms == 0 || self.is_any_denied(&candidates) {
            return Err(last_err);
        }
        let deadline = Instant::now() + Duration::from_millis(wait_ms.min(60_000));
        loop {
            abort.check()?;
            let now = Instant::now();
            if now >= deadline {
                return Err(last_err);
            }
            std::thread::sleep(Duration::from_millis(50).min(deadline - now));
            abort.check()?;
            match self.check(cfg, app_name, bundle_id) {
                Ok(()) => return Ok(()),
                Err(err) => {
                    last_err = err;
                    if self.is_any_denied(&candidates) {
                        return Err(last_err);
                    }
                }
            }
        }
    }
}

pub fn enforce_scope(
    scope: AutomationScope,
    tier: ActionTier,
    surface: &str,
    op: &str,
) -> Result<()> {
    match tier {
        ActionTier::Observe if scope.allows_observe() => Ok(()),
        ActionTier::Control if scope.allows_control() => Ok(()),
        _ => Err(AutomationError::PolicyDenied(format!(
            "{surface} scope '{scope:?}' does not allow operation '{op}'"
        ))),
    }
}

fn matches_app_pattern(pattern: &str, candidate: &str) -> bool {
    let p = pattern.trim().to_ascii_lowercase();
    let c = candidate.trim().to_ascii_lowercase();
    if p.is_empty() || c.is_empty() {
        return false;
    }
    if p == "*" {
        return true;
    }
    if let Some(prefix) = p.strip_suffix('*') {
        return c.starts_with(prefix);
    }
    c == p
}

/// Evaluates whether a target application (name and/or bundle ID) is allowed by
/// the local `ComputerUseConfig`. Blocked apps always take precedence.
pub fn enforce_app_policy(
    cfg: &ComputerUseConfig,
    app_name: Option<&str>,
    bundle_id: Option<&str>,
) -> Result<()> {
    if !cfg.enabled {
        return Err(AutomationError::PolicyDenied(
            "computer use is disabled on target device".to_string(),
        ));
    }

    let candidates: Vec<&str> = [app_name, bundle_id]
        .into_iter()
        .flatten()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();

    if candidates.is_empty() {
        if !cfg.allowed_apps.is_empty() {
            return Err(AutomationError::PolicyDenied(
                "target app must be specified when computer_use.allowed_apps is configured"
                    .to_string(),
            ));
        }
        return Ok(());
    }

    for blocked in &cfg.blocked_apps {
        if candidates.iter().any(|c| matches_app_pattern(blocked, c)) {
            return Err(AutomationError::PolicyDenied(format!(
                "target app '{}' is blocked by local computer_use policy",
                candidates[0]
            )));
        }
    }

    if !cfg.allowed_apps.is_empty() {
        let allowed = cfg
            .allowed_apps
            .iter()
            .any(|pat| candidates.iter().any(|c| matches_app_pattern(pat, c)));
        if !allowed {
            return Err(AutomationError::PolicyDenied(format!(
                "target app '{}' is not in local computer_use.allowed_apps",
                candidates[0]
            )));
        }
    }

    Ok(())
}

/// Returns `true` when the application name or bundle ID identifies a web browser.
pub fn is_browser_app(app: Option<&str>, bundle_id: Option<&str>) -> bool {
    let mut candidates = Vec::new();
    if let Some(a) = app.map(str::trim).filter(|s| !s.is_empty()) {
        candidates.push(a.to_ascii_lowercase());
    }
    if let Some(b) = bundle_id.map(str::trim).filter(|s| !s.is_empty()) {
        candidates.push(b.to_ascii_lowercase());
    }
    candidates.iter().any(|c| {
        matches!(
            c.as_str(),
            "google chrome"
                | "google chrome canary"
                | "google chrome beta"
                | "google chrome dev"
                | "chromium"
                | "microsoft edge"
                | "microsoft edge beta"
                | "microsoft edge dev"
                | "microsoft edge canary"
                | "safari"
                | "safari technology preview"
                | "firefox"
                | "firefox developer edition"
                | "firefox nightly"
                | "brave browser"
                | "arc"
                | "vivaldi"
                | "opera"
                | "zen"
                | "zen browser"
                | "orion"
                | "dia"
                | "comet"
        ) || c.starts_with("com.google.chrome")
            || c.starts_with("org.chromium.")
            || c.starts_with("com.microsoft.edgemac")
            || c.starts_with("com.apple.safari")
            || c.starts_with("org.mozilla.firefox")
            || c.starts_with("com.brave.browser")
            || c.starts_with("company.thebrowser.")
            || c.starts_with("com.vivaldi.vivaldi")
            || c.starts_with("com.operasoftware.")
            || c.starts_with("app.zen-browser.")
    })
}

/// Returns `true` when a browser window title carries standard private/incognito markers
/// across Chrome, Edge, Safari, Firefox, Brave, Arc, and localized CJK titles.
pub fn is_private_browser_window_title(title: &str) -> bool {
    let t = title.trim();
    if t.is_empty() {
        return false;
    }
    let lower = t.to_ascii_lowercase();
    lower.contains("incognito")
        || lower.contains("inprivate")
        || lower.contains("private browsing")
        || lower.contains("private window")
        || t.contains("无痕")
        || t.contains("無痕")
        || t.contains("隐私浏览")
        || t.contains("隱私瀏覽")
        || t.contains("私密浏览")
        || t.contains("私密瀏覽")
}

/// Returns `true` when the given window belongs to a web browser in private/incognito mode,
/// combining title heuristics with optional OS-level private-mode hints (argv / AX chrome).
pub fn is_private_browser_window_with_hint(
    app: Option<&str>,
    bundle_id: Option<&str>,
    title: Option<&str>,
    is_private_hint: Option<bool>,
) -> bool {
    is_browser_app(app, bundle_id)
        && (is_private_hint == Some(true) || title.is_some_and(is_private_browser_window_title))
}

/// Returns `true` when the given window belongs to a web browser in private/incognito mode.
pub fn is_private_browser_window(
    app: Option<&str>,
    bundle_id: Option<&str>,
    title: Option<&str>,
) -> bool {
    is_private_browser_window_with_hint(app, bundle_id, title, None)
}

/// Blocks interaction or capture on private/incognito browser windows when
/// `ComputerUseConfig::block_private_browser_windows` is enabled, honoring OS-level
/// private-window hints when a navigated tab title omits `"Incognito"` / `"InPrivate"` / `"无痕"`.
pub fn enforce_window_privacy_policy_with_hint(
    cfg: &ComputerUseConfig,
    app: Option<&str>,
    bundle_id: Option<&str>,
    title: Option<&str>,
    is_private_hint: Option<bool>,
) -> Result<()> {
    if cfg.block_private_browser_windows
        && is_private_browser_window_with_hint(app, bundle_id, title, is_private_hint)
    {
        let label = app.or(bundle_id).unwrap_or("browser");
        return Err(AutomationError::PolicyDenied(format!(
            "private/incognito browser window for '{label}' is blocked by local computer_use.block_private_browser_windows policy"
        )));
    }
    Ok(())
}

/// Blocks interaction or capture on private/incognito browser windows when
/// `ComputerUseConfig::block_private_browser_windows` is enabled.
pub fn enforce_window_privacy_policy(
    cfg: &ComputerUseConfig,
    app: Option<&str>,
    bundle_id: Option<&str>,
    title: Option<&str>,
) -> Result<()> {
    enforce_window_privacy_policy_with_hint(cfg, app, bundle_id, title, None)
}

/// Evaluates whether navigating or interacting with `target_url` is permitted by
/// `BrowserUseConfig.allowed_origins`.
pub fn enforce_origin_policy(cfg: &BrowserUseConfig, target_url: &str) -> Result<()> {
    if !cfg.enabled {
        return Err(AutomationError::PolicyDenied(
            "browser use is disabled on target device".to_string(),
        ));
    }

    let trimmed = target_url.trim();
    if trimmed.is_empty() || trimmed == "about:blank" {
        return Ok(());
    }

    let parsed = Url::parse(trimmed)
        .map_err(|e| AutomationError::InvalidArgument(format!("invalid url '{trimmed}': {e}")))?;

    let scheme = parsed.scheme();
    if !matches!(scheme, "http" | "https" | "about") {
        return Err(AutomationError::PolicyDenied(format!(
            "unsupported url scheme '{scheme}' (only http/https/about are allowed)"
        )));
    }

    if cfg.allowed_origins.is_empty() || scheme == "about" {
        return Ok(());
    }

    let origin = parsed.origin().ascii_serialization().to_ascii_lowercase();
    let allowed = cfg
        .allowed_origins
        .iter()
        .any(|rule| origin_rule_matches(rule, &parsed, &origin));

    if !allowed {
        return Err(AutomationError::PolicyDenied(format!(
            "origin '{origin}' is not permitted by browser_use.allowed_origins"
        )));
    }

    Ok(())
}

fn normalize_origin_rule(rule: &str) -> String {
    let trimmed = rule.trim();
    if let Ok(parsed_rule) = Url::parse(trimmed) {
        if matches!(parsed_rule.scheme(), "http" | "https")
            && (parsed_rule.path().is_empty() || parsed_rule.path() == "/")
            && parsed_rule.query().is_none()
            && parsed_rule.fragment().is_none()
            && parsed_rule.username().is_empty()
            && parsed_rule.password().is_none()
        {
            return parsed_rule
                .origin()
                .ascii_serialization()
                .to_ascii_lowercase();
        }
    }
    trimmed.trim_end_matches('/').to_ascii_lowercase()
}

fn origin_rule_matches(rule: &str, parsed: &Url, origin: &str) -> bool {
    let r = normalize_origin_rule(rule);
    if r == "*" {
        return true;
    }
    if let Some(suffix) = r.strip_prefix("*.") {
        return parsed
            .host_str()
            .map(|h| {
                let hl = h.to_ascii_lowercase();
                hl == suffix || hl.ends_with(&format!(".{suffix}"))
            })
            .unwrap_or(false);
    }
    r == origin
}

fn is_blank_or_about_url(target_url: &str) -> bool {
    let trimmed = target_url.trim();
    if trimmed.is_empty() {
        return true;
    }
    if trimmed.eq_ignore_ascii_case("about:blank") {
        return true;
    }
    Url::parse(trimmed)
        .map(|u| u.scheme().eq_ignore_ascii_case("about"))
        .unwrap_or(false)
}

fn has_origin_restrictions(cfg: &BrowserUseConfig) -> bool {
    (!cfg.allowed_origins.is_empty() && !allows_wildcard_origin(cfg))
        || !cfg.origin_policies.is_empty()
}

fn allows_wildcard_origin(cfg: &BrowserUseConfig) -> bool {
    cfg.allowed_origins.is_empty() || cfg.allowed_origins.iter().any(|r| r.trim() == "*")
}

fn is_blank_tab_bypass_op(op: &str) -> bool {
    matches!(op, "cookies" | "storage" | "eval" | "cdp")
}

/// Evaluates fine-grained per-origin capabilities (`BrowserUseConfig.origin_policies`)
/// for a specific browser operation on `target_url`.
pub fn enforce_origin_capability(cfg: &BrowserUseConfig, target_url: &str, op: &str) -> Result<()> {
    let trimmed = target_url.trim();
    if is_blank_or_about_url(trimmed) {
        if has_origin_restrictions(cfg) && is_blank_tab_bypass_op(op) {
            let label = if trimmed.is_empty() {
                "about:blank"
            } else {
                trimmed
            };
            return Err(AutomationError::PolicyDenied(format!(
                "operation '{op}' is denied on '{label}' while browser_use.allowed_origins or origin_policies is configured; navigate to an allowed origin first"
            )));
        }
        return Ok(());
    }
    if cfg.origin_policies.is_empty() {
        return Ok(());
    }
    let Ok(parsed) = Url::parse(trimmed) else {
        return Ok(());
    };
    if !matches!(parsed.scheme(), "http" | "https") {
        return Ok(());
    }
    let origin = parsed.origin().ascii_serialization().to_ascii_lowercase();
    let Some(rule) = cfg
        .origin_policies
        .iter()
        .find(|p| origin_rule_matches(&p.origin, &parsed, &origin))
    else {
        return Ok(());
    };

    let allowed = match op {
        "state" | "screenshot" | "console" | "extract_content" => rule.allow_read,
        "upload_file" => rule.allow_upload,
        "downloads" => rule.allow_download,
        "cdp" => rule.allow_raw_cdp,
        "cookies" | "storage" => rule.allow_cookies,
        "click" | "hover" | "drag" | "type_text" | "select_text" | "set_value"
        | "select_option" | "press_key" | "scroll" | "handle_dialog" | "eval" => rule.allow_write,
        _ => true,
    };
    if !allowed {
        return Err(AutomationError::PolicyDenied(format!(
            "operation '{op}' on origin '{origin}' is denied by browser_use.origin_policies"
        )));
    }
    Ok(())
}

fn validate_cookie_domain_against_policy(cfg: &BrowserUseConfig, domain: &str) -> Result<()> {
    let host = domain.trim().trim_start_matches('.');
    if host.is_empty() {
        return Ok(());
    }
    let synthetic = format!("https://{host}/");
    enforce_origin_policy(cfg, &synthetic)?;
    enforce_origin_capability(cfg, &synthetic, "cookies")
}

/// Enforces both tab-level origin allowlists/capabilities and argument-level cross-origin
/// guardrails (e.g. `cookies` domain/url/all and `cdp` `Page.navigate` / `Network.*Cookie*`).
pub fn enforce_browser_operation_origin_policy(
    cfg: &BrowserUseConfig,
    target_url: &str,
    op: &str,
    args: &serde_json::Value,
) -> Result<()> {
    enforce_origin_policy(cfg, target_url)?;
    enforce_origin_capability(cfg, target_url, op)?;

    if !has_origin_restrictions(cfg) {
        return Ok(());
    }

    match op {
        "cookies" => {
            if let Some(url) = args
                .get("url")
                .and_then(serde_json::Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                enforce_origin_policy(cfg, url)?;
                enforce_origin_capability(cfg, url, "cookies")?;
            }
            if let Some(urls) = args.get("urls").and_then(serde_json::Value::as_array) {
                for item in urls {
                    if let Some(u) = item.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                        enforce_origin_policy(cfg, u)?;
                        enforce_origin_capability(cfg, u, "cookies")?;
                    }
                }
            }
            if let Some(domain) = args
                .get("domain")
                .and_then(serde_json::Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                validate_cookie_domain_against_policy(cfg, domain)?;
            }
            let clear_all = args
                .get("action")
                .and_then(serde_json::Value::as_str)
                .is_some_and(|a| a.eq_ignore_ascii_case("clear"))
                && args
                    .get("all")
                    .and_then(serde_json::Value::as_bool)
                    .unwrap_or(false);
            if clear_all && !allows_wildcard_origin(cfg) {
                return Err(AutomationError::PolicyDenied(
                    "clearing all browser cookies across origins is denied while browser_use.allowed_origins is configured".to_string(),
                ));
            }
        }
        "cdp" => {
            let method = args
                .get("method")
                .and_then(serde_json::Value::as_str)
                .map(str::trim)
                .unwrap_or("");
            let params = args.get("params");
            match method {
                "Page.navigate" | "Target.createTarget" | "Page.createIsolatedWorld" => {
                    if let Some(url) = params
                        .and_then(|p| p.get("url"))
                        .and_then(serde_json::Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        enforce_origin_policy(cfg, url)?;
                        enforce_origin_capability(cfg, url, "navigate")?;
                    }
                }
                "Network.getAllCookies"
                | "Network.clearBrowserCookies"
                | "Storage.clearCookies"
                    if !allows_wildcard_origin(cfg) =>
                {
                    return Err(AutomationError::PolicyDenied(format!(
                        "CDP method '{method}' operates across all origins and is denied while browser_use.allowed_origins is configured"
                    )));
                }
                "Network.setCookie"
                | "Network.setCookies"
                | "Network.deleteCookies"
                | "Network.getCookies"
                | "Storage.getCookies"
                | "Storage.setCookies" => {
                    if let Some(url) = params
                        .and_then(|p| p.get("url"))
                        .and_then(serde_json::Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        enforce_origin_policy(cfg, url)?;
                        enforce_origin_capability(cfg, url, "cookies")?;
                    }
                    if let Some(urls) = params
                        .and_then(|p| p.get("urls"))
                        .and_then(serde_json::Value::as_array)
                    {
                        for item in urls {
                            if let Some(u) = item.as_str().map(str::trim).filter(|s| !s.is_empty())
                            {
                                enforce_origin_policy(cfg, u)?;
                                enforce_origin_capability(cfg, u, "cookies")?;
                            }
                        }
                    }
                    if let Some(domain) = params
                        .and_then(|p| p.get("domain"))
                        .and_then(serde_json::Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        validate_cookie_domain_against_policy(cfg, domain)?;
                    }
                    if let Some(cookies) = params
                        .and_then(|p| p.get("cookies"))
                        .and_then(serde_json::Value::as_array)
                    {
                        for cookie in cookies {
                            if let Some(u) = cookie
                                .get("url")
                                .and_then(serde_json::Value::as_str)
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                            {
                                enforce_origin_policy(cfg, u)?;
                                enforce_origin_capability(cfg, u, "cookies")?;
                            }
                            if let Some(d) = cookie
                                .get("domain")
                                .and_then(serde_json::Value::as_str)
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                            {
                                validate_cookie_domain_against_policy(cfg, d)?;
                            }
                        }
                    }
                }
                _ => {}
            }
        }
        _ => {}
    }

    Ok(())
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AbortStatus {
    pub aborted: bool,
    pub reason: Option<String>,
    #[serde(default)]
    pub takeover_active: bool,
    #[serde(default)]
    pub escape_listener_active: bool,
}

fn now_epoch_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Thread-safe emergency kill-switch inspired by Codex Computer Use's Esc-to-cancel guard.
#[derive(Debug, Clone, Default)]
pub struct AbortSwitch {
    aborted: Arc<AtomicBool>,
    reason: Arc<RwLock<Option<String>>>,
    takeover_until_ms: Arc<AtomicU64>,
    escape_listener_active: Arc<AtomicBool>,
}

impl AbortSwitch {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn trigger(&self, reason: impl Into<String>) {
        *self.reason.write() = Some(reason.into());
        self.aborted.store(true, Ordering::SeqCst);
        self.takeover_until_ms.store(0, Ordering::SeqCst);
    }

    pub fn reset(&self) {
        self.aborted.store(false, Ordering::SeqCst);
        *self.reason.write() = None;
    }

    pub fn is_aborted(&self) -> bool {
        self.aborted.load(Ordering::SeqCst)
    }

    /// Marks remote takeover as active for the next `duration_ms` milliseconds so the
    /// physical Escape key listener knows an automation session is underway.
    pub fn mark_takeover_active(&self, duration_ms: u64) {
        let until = now_epoch_ms().saturating_add(duration_ms);
        self.takeover_until_ms.store(until, Ordering::SeqCst);
    }

    pub fn clear_takeover(&self) {
        self.takeover_until_ms.store(0, Ordering::SeqCst);
    }

    pub fn is_takeover_active(&self) -> bool {
        let until = self.takeover_until_ms.load(Ordering::SeqCst);
        until > 0 && now_epoch_ms() <= until
    }

    pub fn set_escape_listener_active(&self, active: bool) {
        self.escape_listener_active.store(active, Ordering::SeqCst);
    }

    pub fn escape_listener_active(&self) -> bool {
        self.escape_listener_active.load(Ordering::SeqCst)
    }

    pub fn status(&self) -> AbortStatus {
        AbortStatus {
            aborted: self.is_aborted(),
            reason: self.reason.read().clone(),
            takeover_active: self.is_takeover_active(),
            escape_listener_active: self.escape_listener_active(),
        }
    }

    pub fn check(&self) -> Result<()> {
        if self.is_aborted() {
            let reason = self
                .reason
                .read()
                .clone()
                .unwrap_or_else(|| "stopped by local user".to_string());
            return Err(AutomationError::Aborted(reason));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scope_and_action_tier_matrix() {
        assert_eq!(computer_action_tier("status"), ActionTier::Observe);
        assert_eq!(computer_action_tier("screenshot"), ActionTier::Observe);
        assert_eq!(computer_action_tier("click"), ActionTier::Control);
        assert_eq!(browser_action_tier("tabs"), ActionTier::Observe);
        assert_eq!(browser_action_tier("select_text"), ActionTier::Control);
        assert_eq!(browser_action_tier("state"), ActionTier::Observe);
        assert_eq!(browser_action_tier("navigate"), ActionTier::Control);

        assert!(enforce_scope(
            AutomationScope::None,
            ActionTier::Observe,
            "computer",
            "status"
        )
        .is_err());
        assert!(enforce_scope(
            AutomationScope::Observe,
            ActionTier::Observe,
            "computer",
            "status"
        )
        .is_ok());
        assert!(enforce_scope(
            AutomationScope::Observe,
            ActionTier::Control,
            "computer",
            "click"
        )
        .is_err());
        assert!(enforce_scope(
            AutomationScope::Control,
            ActionTier::Control,
            "computer",
            "click"
        )
        .is_ok());
    }

    #[test]
    fn app_policy_enforces_blocklist_and_allowlist() {
        let mut cfg = ComputerUseConfig::default();
        assert!(enforce_app_policy(&cfg, Some("Safari"), Some("com.apple.Safari")).is_ok());
        assert!(enforce_app_policy(&cfg, Some("1Password"), None).is_err());
        assert!(enforce_app_policy(&cfg, None, Some("com.apple.keychainaccess")).is_err());
        assert!(enforce_app_policy(&cfg, None, None).is_ok());

        cfg.allowed_apps = vec!["com.google.*".to_string(), "Notes".to_string()];
        assert!(enforce_app_policy(&cfg, Some("Notes"), None).is_ok());
        assert!(enforce_app_policy(&cfg, Some("Chrome"), Some("com.google.Chrome")).is_ok());
        assert!(enforce_app_policy(&cfg, Some("Safari"), Some("com.apple.Safari")).is_err());
        assert!(enforce_app_policy(&cfg, None, None).is_err());

        // Blocklist wins over wildcard allowlist.
        cfg.allowed_apps = vec!["*".to_string()];
        assert!(enforce_app_policy(&cfg, Some("Keychain Access"), None).is_err());

        cfg.enabled = false;
        assert!(enforce_app_policy(&cfg, Some("Notes"), None).is_err());
    }

    #[test]
    fn origin_policy_validates_scheme_and_allowlist() {
        let mut cfg = BrowserUseConfig::default();
        assert!(enforce_origin_policy(&cfg, "https://example.com/path").is_ok());
        assert!(enforce_origin_policy(&cfg, "about:blank").is_ok());
        assert!(enforce_origin_policy(&cfg, "file:///etc/passwd").is_err());
        assert!(enforce_origin_policy(&cfg, "javascript:alert(1)").is_err());
        assert!(enforce_origin_policy(&cfg, "not a url").is_err());

        cfg.allowed_origins = vec![
            "http://127.0.0.1:8080".to_string(),
            "*.example.com".to_string(),
        ];
        assert!(enforce_origin_policy(&cfg, "http://127.0.0.1:8080/app").is_ok());
        assert!(enforce_origin_policy(&cfg, "https://sub.example.com/a").is_ok());
        assert!(enforce_origin_policy(&cfg, "https://example.com/a").is_ok());
        assert!(enforce_origin_policy(&cfg, "https://evil.com/a").is_err());

        cfg.allowed_origins = vec!["*".to_string()];
        assert!(enforce_origin_policy(&cfg, "https://any.dev").is_ok());

        cfg.enabled = false;
        assert!(enforce_origin_policy(&cfg, "https://any.dev").is_err());
    }

    #[test]
    fn abort_switch_triggers_and_resets() {
        let sw = AbortSwitch::new();
        assert!(!sw.is_aborted());
        assert!(sw.check().is_ok());

        sw.trigger("user pressed Esc");
        assert!(sw.is_aborted());
        let status = sw.status();
        assert!(status.aborted);
        assert_eq!(status.reason.as_deref(), Some("user pressed Esc"));
        assert!(matches!(sw.check(), Err(AutomationError::Aborted(_))));

        sw.reset();
        assert!(!sw.is_aborted());
        assert!(sw.check().is_ok());

        assert!(!sw.is_takeover_active());
        sw.mark_takeover_active(5_000);
        assert!(sw.is_takeover_active());
        sw.set_escape_listener_active(true);
        assert!(sw.status().escape_listener_active);
        sw.clear_takeover();
        assert!(!sw.is_takeover_active());
    }

    #[test]
    fn rate_limiter_high_risk_shortcuts_and_app_approval_work() {
        let limiter = ActionRateLimiter::new();
        assert!(limiter.check_and_record(0).is_ok());
        assert!(limiter.check_and_record(2).is_ok());
        assert!(limiter.check_and_record(2).is_ok());
        assert!(matches!(
            limiter.check_and_record(2),
            Err(AutomationError::PolicyDenied(_))
        ));

        let cfg = ComputerUseConfig::default();
        let cmd_q = crate::keymap::parse_key_chord("Super+q").unwrap();
        let cmd_c = crate::keymap::parse_key_chord("Super+c").unwrap();
        let force_quit = crate::keymap::parse_key_chord("Super+Alt+Escape").unwrap();
        let empty_trash_del = crate::keymap::parse_key_chord("Shift+Super+Delete").unwrap();
        let empty_trash_bs = crate::keymap::parse_key_chord("Shift+Super+Backspace").unwrap();
        let plain_cmd_bs = crate::keymap::parse_key_chord("Super+Backspace").unwrap();
        let lock_screen = crate::keymap::parse_key_chord("Ctrl+Super+q").unwrap();
        let ctrl_alt_del = crate::keymap::parse_key_chord("Ctrl+Alt+Delete").unwrap();
        assert!(is_high_risk_shortcut(&cmd_q));
        assert!(is_high_risk_shortcut(&force_quit));
        assert!(is_high_risk_shortcut(&empty_trash_del));
        assert!(is_high_risk_shortcut(&empty_trash_bs));
        assert!(is_high_risk_shortcut(&lock_screen));
        assert!(is_high_risk_shortcut(&ctrl_alt_del));
        assert!(!is_high_risk_shortcut(&plain_cmd_bs));
        assert!(!is_high_risk_shortcut(&cmd_c));
        assert!(enforce_high_risk_shortcut(&cfg, &cmd_q).is_err());
        assert!(enforce_high_risk_shortcut(&cfg, &empty_trash_del).is_err());
        assert!(enforce_high_risk_shortcut(&cfg, &plain_cmd_bs).is_ok());
        assert!(enforce_high_risk_shortcut(&cfg, &cmd_c).is_ok());

        let approvals = AppApprovalStore::new();
        let req_cfg = ComputerUseConfig {
            require_app_approval: true,
            ..Default::default()
        };
        assert!(approvals
            .check(&req_cfg, Some("Notes"), Some("com.apple.Notes"))
            .is_err());
        approvals.approve("com.apple.Notes");
        assert!(approvals
            .check(&req_cfg, Some("Notes"), Some("com.apple.Notes"))
            .is_ok());
        assert_eq!(approvals.list_approved(), vec!["com.apple.notes"]);
        approvals.deny("Notes");
        assert!(approvals
            .check(&req_cfg, Some("Notes"), Some("com.apple.Notes"))
            .is_err());
        assert_eq!(approvals.list_denied(), vec!["notes"]);
    }

    #[test]
    fn app_approval_store_persists_always_and_denied_decisions_and_clears() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("nested").join("approvals.json");
        let req_cfg = ComputerUseConfig {
            require_app_approval: true,
            ..Default::default()
        };

        // Missing file initializes cleanly.
        let store = AppApprovalStore::with_storage(path.clone());
        assert_eq!(store.snapshot(), AppApprovalsSnapshot::default());
        assert!(store.check(&req_cfg, None, None).is_ok());

        // Blank names are ignored.
        store.set_decision("   ", ApprovalDecision::Always);
        store.clear("   ");
        assert_eq!(store.snapshot(), AppApprovalsSnapshot::default());

        // Always, Session, and Deny decisions.
        store.approve_always("com.apple.Notes");
        store.approve("Safari");
        store.deny("Terminal");
        let snap = store.snapshot();
        assert_eq!(snap.always, vec!["com.apple.notes"]);
        assert_eq!(snap.session, vec!["safari"]);
        assert_eq!(snap.denied, vec!["terminal"]);
        assert_eq!(store.list_approved(), vec!["com.apple.notes", "safari"]);
        assert!(store
            .check(&req_cfg, Some("Notes"), Some("com.apple.Notes"))
            .is_ok());
        assert!(store.check(&req_cfg, Some("Safari"), None).is_ok());
        assert!(store.check(&req_cfg, Some("Terminal"), None).is_err());

        // Explicit deny still applies when require_app_approval is false.
        let open_cfg = ComputerUseConfig {
            require_app_approval: false,
            ..Default::default()
        };
        assert!(store.check(&open_cfg, Some("Terminal"), None).is_err());
        assert!(store.check(&open_cfg, Some("Unknown"), None).is_ok());

        // Reloading from disk keeps `always` and `denied`, drops `session`.
        let reloaded = AppApprovalStore::with_storage(path.clone());
        let snap2 = reloaded.snapshot();
        assert_eq!(snap2.always, vec!["com.apple.notes"]);
        assert!(snap2.session.is_empty());
        assert_eq!(snap2.denied, vec!["terminal"]);
        assert!(reloaded.check(&req_cfg, Some("Safari"), None).is_err());
        assert_eq!(reloaded.snapshot().pending, vec!["safari"]);

        // Clear removes decisions (including pending) and persists the removal.
        reloaded.clear("Terminal");
        reloaded.clear("com.apple.Notes");
        reloaded.clear("Safari");
        assert_eq!(reloaded.snapshot(), AppApprovalsSnapshot::default());
        let reloaded2 = AppApprovalStore::with_storage(path.clone());
        assert_eq!(reloaded2.snapshot(), AppApprovalsSnapshot::default());

        // Corrupt JSON file is tolerated gracefully, and deny wins over always when both appear.
        std::fs::write(&path, "{bad json").unwrap();
        assert_eq!(
            AppApprovalStore::with_storage(path.clone()).snapshot(),
            AppApprovalsSnapshot::default()
        );

        std::fs::write(
            &path,
            r#"{"always":["Notes","  "],"denied":["notes","  "]}"#,
        )
        .unwrap();
        let conflict = AppApprovalStore::with_storage(path);
        assert!(conflict.snapshot().always.is_empty());
        assert_eq!(conflict.snapshot().denied, vec!["notes"]);
    }

    #[test]
    fn origin_capability_policy_enforces_fine_grained_operations() {
        use crate::config::BrowserOriginPolicy;

        let mut cfg = BrowserUseConfig::default();
        // Empty origin_policies allows everything.
        assert!(enforce_origin_capability(&cfg, "https://example.com", "click").is_ok());

        cfg.origin_policies = vec![
            BrowserOriginPolicy {
                origin: "https://readonly.example.com".to_string(),
                allow_read: true,
                allow_write: false,
                allow_upload: false,
                allow_download: false,
                allow_raw_cdp: false,
                allow_cookies: false,
            },
            BrowserOriginPolicy {
                origin: "*.blockedread.test".to_string(),
                allow_read: false,
                allow_write: true,
                allow_upload: true,
                allow_download: true,
                allow_raw_cdp: true,
                allow_cookies: true,
            },
            BrowserOriginPolicy {
                origin: "*".to_string(),
                allow_read: true,
                allow_write: true,
                allow_upload: true,
                allow_download: true,
                allow_raw_cdp: false,
                allow_cookies: true,
            },
        ];

        // Non-http/empty/invalid URLs bypass origin_policies.
        assert!(enforce_origin_capability(&cfg, "", "click").is_ok());
        assert!(enforce_origin_capability(&cfg, "about:blank", "click").is_ok());
        assert!(enforce_origin_capability(&cfg, "not a url", "click").is_ok());
        assert!(enforce_origin_capability(&cfg, "file:///tmp/a", "click").is_ok());

        // Exact origin readonly rule.
        for op in ["state", "screenshot", "console", "extract_content", "tabs"] {
            assert!(
                enforce_origin_capability(&cfg, "https://readonly.example.com/a", op).is_ok(),
                "op {op} should be allowed"
            );
        }
        for op in [
            "click",
            "hover",
            "drag",
            "type_text",
            "set_value",
            "select_text",
            "select_option",
            "press_key",
            "scroll",
            "handle_dialog",
            "eval",
            "upload_file",
            "downloads",
            "cdp",
            "cookies",
            "storage",
        ] {
            assert!(
                enforce_origin_capability(&cfg, "https://readonly.example.com/a", op).is_err(),
                "op {op} should be denied"
            );
        }

        // Wildcard subdomain rule.
        assert!(
            enforce_origin_capability(&cfg, "https://app.blockedread.test/x", "state").is_err()
        );
        assert!(
            enforce_origin_capability(&cfg, "https://blockedread.test/x", "screenshot").is_err()
        );
        assert!(enforce_origin_capability(&cfg, "https://app.blockedread.test/x", "click").is_ok());

        // Catch-all `*` rule denies raw CDP while allowing writes.
        assert!(enforce_origin_capability(&cfg, "https://other.dev/", "cdp").is_err());
        assert!(enforce_origin_capability(&cfg, "https://other.dev/", "click").is_ok());

        // Unmatched origin when no wildcard fallback exists.
        cfg.origin_policies.pop();
        assert!(enforce_origin_capability(&cfg, "https://unmatched.dev/", "cdp").is_ok());
    }

    #[test]
    fn check_or_wait_unblocks_on_approve_and_handles_deny_abort_and_timeout() {
        let store = AppApprovalStore::new();
        let abort = AbortSwitch::new();
        let req_cfg = ComputerUseConfig {
            require_app_approval: true,
            ..Default::default()
        };

        // wait_ms == 0 fails immediately and records pending.
        assert!(matches!(
            store.check_or_wait(&req_cfg, Some("Notes"), Some("com.apple.Notes"), 0, &abort),
            Err(AutomationError::PolicyDenied(_))
        ));
        assert_eq!(store.snapshot().pending, vec!["com.apple.notes"]);

        // Background approval unblocks check_or_wait promptly.
        let store_bg = store.clone();
        let handle = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(100));
            store_bg.approve("com.apple.Notes");
        });
        let started = Instant::now();
        assert!(store
            .check_or_wait(
                &req_cfg,
                Some("Notes"),
                Some("com.apple.Notes"),
                2_000,
                &abort
            )
            .is_ok());
        assert!(started.elapsed() < Duration::from_millis(1_500));
        handle.join().unwrap();

        // Already approved returns Ok immediately.
        assert!(store
            .check_or_wait(
                &req_cfg,
                Some("Notes"),
                Some("com.apple.Notes"),
                2_000,
                &abort
            )
            .is_ok());

        // Already denied returns PolicyDenied immediately without waiting.
        store.deny("Terminal");
        let t_denied = Instant::now();
        assert!(matches!(
            store.check_or_wait(&req_cfg, Some("Terminal"), None, 2_000, &abort),
            Err(AutomationError::PolicyDenied(_))
        ));
        assert!(t_denied.elapsed() < Duration::from_millis(500));

        // Explicit deny while waiting returns PolicyDenied immediately.
        let store_deny = store.clone();
        let h_deny = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(80));
            store_deny.deny("Safari");
        });
        let t_wait_deny = Instant::now();
        assert!(matches!(
            store.check_or_wait(&req_cfg, Some("Safari"), None, 2_000, &abort),
            Err(AutomationError::PolicyDenied(_))
        ));
        assert!(t_wait_deny.elapsed() < Duration::from_millis(1_500));
        h_deny.join().unwrap();

        // Abort while waiting returns Aborted immediately.
        let abort_bg = abort.clone();
        let h_abort = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(80));
            abort_bg.trigger("user cancelled");
        });
        let t_wait_abort = Instant::now();
        assert!(matches!(
            store.check_or_wait(&req_cfg, Some("Mail"), None, 2_000, &abort),
            Err(AutomationError::Aborted(_))
        ));
        assert!(t_wait_abort.elapsed() < Duration::from_millis(1_500));
        h_abort.join().unwrap();
        abort.reset();

        // Timeout without approval returns PolicyDenied.
        assert!(matches!(
            store.check_or_wait(&req_cfg, Some("Mail"), None, 120, &abort),
            Err(AutomationError::PolicyDenied(_))
        ));
    }
}
