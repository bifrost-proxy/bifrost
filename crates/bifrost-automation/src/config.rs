use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use thiserror::Error;

use crate::error::{classify_automation_error, StructuredAutomationError};

const AUTOMATION_CONFIG_FILE: &str = "automation.json";
pub const DEFAULT_MANAGED_CDP_PORT: u16 = 9222;
pub const DEFAULT_SENSITIVE_BLOCKED_APPS: &[&str] = &[
    // Apple built-in credential stores
    "Keychain Access",
    "钥匙串访问",
    "com.apple.keychainaccess",
    "Passwords",
    "密码",
    "com.apple.Passwords",
    // 1Password (v7, v8, App Store, Mini)
    "1Password",
    "1Password 7",
    "1Password 8",
    "com.1password.1password",
    "com.1password.*",
    "com.agilebits.onepassword*",
    // Bitwarden
    "Bitwarden",
    "com.bitwarden.desktop",
    "com.bitwarden.*",
    // KeePassXC
    "KeePassXC",
    "org.keepassxc.keepassxc",
    "org.keepassxc.*",
    // Dashlane
    "Dashlane",
    "com.dashlane.Dashlane",
    "com.dashlane.*",
    // LastPass
    "LastPass",
    "com.lastpass.LastPass",
    "com.lastpass.*",
    // Enpass
    "Enpass",
    "in.sinew.Enpass-Desktop",
    "in.sinew.Enpass*",
];

#[derive(Debug, Error)]
pub enum AutomationError {
    #[error("automation config io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("automation serialization error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("permission denied: {0}")]
    PermissionDenied(String),
    #[error("policy denied: {0}")]
    PolicyDenied(String),
    #[error("automation aborted: {0}")]
    Aborted(String),
    #[error("unsupported on this platform: {0}")]
    Unsupported(String),
    #[error("invalid argument: {0}")]
    InvalidArgument(String),
    #[error("browser cdp error: {0}")]
    BrowserCdp(String),
    #[error("computer use execution error: {0}")]
    ComputerUse(String),
    #[error("not found: {0}")]
    NotFound(String),
    #[error("{}", .0.message)]
    Structured(Box<StructuredAutomationError>),
}

impl AutomationError {
    pub fn coded(
        error_code: impl Into<String>,
        kind: impl Into<String>,
        message: impl Into<String>,
        hint: impl Into<String>,
        retryable: bool,
        details: Option<Value>,
    ) -> Self {
        Self::Structured(Box::new(StructuredAutomationError::new(
            error_code,
            kind,
            retryable,
            message,
            Some(hint.into()),
            details,
        )))
    }

    pub fn from_structured(structured: StructuredAutomationError) -> Self {
        Self::Structured(Box::new(structured))
    }

    pub fn to_structured(&self) -> StructuredAutomationError {
        classify_automation_error(self)
    }

    pub fn error_code(&self) -> String {
        self.to_structured().error_code
    }

    pub fn kind(&self) -> String {
        self.to_structured().kind
    }

    pub fn exit_code(&self) -> i32 {
        self.to_structured().exit_code()
    }

    pub fn http_status_code(&self) -> u16 {
        self.to_structured().http_status_code()
    }

    pub fn is_aborted(&self) -> bool {
        match self {
            Self::Aborted(_) => true,
            Self::Structured(s) => s.error_code == "ABORTED" || s.kind == "aborted",
            _ => false,
        }
    }
}

pub type Result<T> = std::result::Result<T, AutomationError>;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ComputerUseConfig {
    pub enabled: bool,
    /// When non-empty, only matching app names or bundle IDs are allowed.
    pub allowed_apps: Vec<String>,
    /// Always denied app names or bundle IDs (takes precedence over `allowed_apps`).
    pub blocked_apps: Vec<String>,
    /// Maximum screenshot width in pixels when downscaling is requested (0 = original).
    pub max_screenshot_width: u32,
    /// Maximum control actions allowed per 60-second sliding window (0 = unlimited).
    pub max_actions_per_minute: u32,
    /// Default settle delay in milliseconds after control mutations (0 = disabled).
    pub settle_ms: u64,
    /// Block destructive OS shortcuts (e.g. Cmd+Q, Shift+Cmd+Q, Cmd+Opt+Esc) by default.
    pub block_high_risk_shortcuts: bool,
    /// Require explicit per-app session approval before interacting with an unapproved app.
    pub require_app_approval: bool,
    /// Maximum wait time in milliseconds for interactive per-app approval (0 = immediate PolicyDenied).
    pub approval_wait_timeout_ms: u64,
    /// Listen for physical Escape key during active Computer Use takeover to abort immediately.
    pub enable_escape_abort: bool,
    /// Abort active foreground takeover when sustained physical mouse movement is detected (opt-in; default false).
    pub abort_on_mouse_takeover: bool,
    /// Block and redact private/incognito/InPrivate browser windows by default.
    pub block_private_browser_windows: bool,
}

impl Default for ComputerUseConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            allowed_apps: Vec::new(),
            blocked_apps: DEFAULT_SENSITIVE_BLOCKED_APPS
                .iter()
                .map(|s| (*s).to_string())
                .collect(),
            max_screenshot_width: 1920,
            max_actions_per_minute: 120,
            settle_ms: 250,
            block_high_risk_shortcuts: true,
            require_app_approval: false,
            approval_wait_timeout_ms: 0,
            enable_escape_abort: true,
            abort_on_mouse_takeover: false,
            block_private_browser_windows: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct BrowserOriginPolicy {
    /// Origin pattern: exact origin (`https://example.com`), wildcard subdomain (`*.example.com`), or `*`.
    pub origin: String,
    pub allow_read: bool,
    pub allow_write: bool,
    pub allow_upload: bool,
    pub allow_download: bool,
    pub allow_raw_cdp: bool,
    pub allow_cookies: bool,
}

impl Default for BrowserOriginPolicy {
    fn default() -> Self {
        Self {
            origin: "*".to_string(),
            allow_read: true,
            allow_write: true,
            allow_upload: true,
            allow_download: true,
            allow_raw_cdp: true,
            allow_cookies: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct BrowserUseConfig {
    pub enabled: bool,
    /// Optional explicit CDP HTTP endpoint (e.g. `http://127.0.0.1:9222`).
    pub cdp_endpoint: Option<String>,
    /// Port used when launching the Bifrost-managed browser profile.
    pub managed_cdp_port: u16,
    /// Preferred browser family: `auto`, `chrome`, `edge`, `chromium`, or explicit binary path.
    pub preferred_browser: String,
    /// Custom user-data-dir override for the managed browser profile.
    pub profile_dir: Option<String>,
    /// Whether the managed browser should route traffic through the local Bifrost proxy.
    pub use_bifrost_proxy: bool,
    /// Optional origin allowlist (empty = allow any http/https origin).
    pub allowed_origins: Vec<String>,
    /// Optional per-origin fine-grained capability rules (first matching rule applies).
    pub origin_policies: Vec<BrowserOriginPolicy>,
    /// Optional default download directory for `browser downloads` / `Browser.setDownloadBehavior`.
    pub download_dir: Option<String>,
    /// Optional launch headless flag (defaults to false so users can visually supervise).
    pub headless: bool,
    /// Maximum control actions allowed per 60-second sliding window (0 = unlimited).
    pub max_actions_per_minute: u32,
    /// Automatically enable transparent Codex Chrome/Edge extension compatibility
    /// when the browser is disconnected and the Codex extension is detected locally.
    pub auto_enable_codex_compat: bool,
}

impl Default for BrowserUseConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            cdp_endpoint: None,
            managed_cdp_port: DEFAULT_MANAGED_CDP_PORT,
            preferred_browser: "auto".to_string(),
            profile_dir: None,
            use_bifrost_proxy: false,
            allowed_origins: Vec::new(),
            origin_policies: Vec::new(),
            download_dir: None,
            headless: false,
            max_actions_per_minute: 120,
            auto_enable_codex_compat: true,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct OnboardingConfig {
    /// Suppresses the startup onboarding modal/prompt once the user explicitly dismisses it.
    pub dismissed: bool,
    /// Optional timestamp (epoch ms) when the user completed or dismissed onboarding.
    pub updated_at: Option<u64>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AutomationConfig {
    pub computer_use: ComputerUseConfig,
    pub browser_use: BrowserUseConfig,
    pub onboarding: OnboardingConfig,
}

impl AutomationConfig {
    pub fn file_path(data_dir: &Path) -> PathBuf {
        data_dir.join(AUTOMATION_CONFIG_FILE)
    }

    pub fn managed_profile_dir(&self, data_dir: &Path) -> PathBuf {
        if let Some(custom) = self
            .browser_use
            .profile_dir
            .as_deref()
            .map(str::trim)
            .filter(|v| !v.is_empty())
        {
            PathBuf::from(custom)
        } else {
            data_dir.join("browser-profile")
        }
    }

    pub fn load(data_dir: &Path) -> Result<Self> {
        let path = Self::file_path(data_dir);
        if !path.exists() {
            return Ok(Self::default());
        }
        let raw = std::fs::read_to_string(&path)?;
        let parsed: Self = serde_json::from_str(&raw)?;
        Ok(parsed)
    }

    pub fn save(&self, data_dir: &Path) -> Result<()> {
        std::fs::create_dir_all(data_dir)?;
        let path = Self::file_path(data_dir);
        let tmp = data_dir.join(format!("{AUTOMATION_CONFIG_FILE}.tmp"));
        let raw = serde_json::to_string_pretty(self)?;
        std::fs::write(&tmp, raw)?;
        std::fs::rename(&tmp, &path)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn config_roundtrip_and_defaults() {
        let dir = tempdir().expect("tempdir");
        let loaded = AutomationConfig::load(dir.path()).expect("default load");
        assert!(loaded.computer_use.enabled);
        assert_eq!(loaded.computer_use.approval_wait_timeout_ms, 0);
        assert!(loaded.browser_use.enabled);
        assert_eq!(BrowserOriginPolicy::default().origin, "*");
        assert!(!loaded.onboarding.dismissed);
        assert_eq!(
            loaded.browser_use.managed_cdp_port,
            DEFAULT_MANAGED_CDP_PORT
        );
        assert_eq!(
            loaded.managed_profile_dir(dir.path()),
            dir.path().join("browser-profile")
        );

        let mut updated = loaded.clone();
        updated.onboarding.dismissed = true;
        updated.onboarding.updated_at = Some(1_700_000_000_000);
        updated.browser_use.profile_dir = Some("/tmp/custom-profile".to_string());
        updated.computer_use.allowed_apps = vec!["Safari".to_string()];
        updated.computer_use.approval_wait_timeout_ms = 15_000;
        updated.save(dir.path()).expect("save");

        let reloaded = AutomationConfig::load(dir.path()).expect("reload");
        assert_eq!(reloaded, updated);
        assert_eq!(
            reloaded.managed_profile_dir(dir.path()),
            PathBuf::from("/tmp/custom-profile")
        );
    }

    #[test]
    fn config_load_invalid_json_returns_error() {
        let dir = tempdir().expect("tempdir");
        std::fs::write(AutomationConfig::file_path(dir.path()), "{not json").expect("write");
        let err = AutomationConfig::load(dir.path()).expect_err("should fail");
        assert!(matches!(err, AutomationError::Json(_)));
    }

    #[test]
    fn default_sensitive_blocked_apps_cover_major_password_managers_and_localized_names() {
        let cfg = ComputerUseConfig::default();
        assert!(!cfg.abort_on_mouse_takeover);
        for (app, bundle) in [
            (Some("Keychain Access"), Some("com.apple.keychainaccess")),
            (Some("钥匙串访问"), None),
            (Some("Passwords"), Some("com.apple.Passwords")),
            (Some("密码"), None),
            (Some("1Password"), Some("com.1password.1password")),
            (Some("1Password 8"), Some("com.1password.browser-helper")),
            (Some("1Password 7"), Some("com.agilebits.onepassword7")),
            (Some("Bitwarden"), Some("com.bitwarden.desktop")),
            (Some("KeePassXC"), Some("org.keepassxc.keepassxc")),
            (Some("Dashlane"), Some("com.dashlane.Dashlane")),
            (Some("LastPass"), Some("com.lastpass.LastPass")),
            (Some("Enpass"), Some("in.sinew.Enpass-Desktop")),
        ] {
            assert!(
                crate::policy::enforce_app_policy(&cfg, app, bundle).is_err(),
                "expected sensitive app {app:?} / {bundle:?} to be blocked by default"
            );
            let win = crate::computer::WindowSummary {
                id: 1,
                app: app.unwrap_or("App").to_string(),
                bundle_id: bundle.map(str::to_string),
                pid: 100,
                title: String::new(),
                x: 0.0,
                y: 0.0,
                width: 400.0,
                height: 300.0,
                minimized: None,
                is_private_browser: None,
            };
            assert!(
                crate::computer::macos_capture::is_window_blocked(&cfg, &win),
                "expected screenshot redaction to block {app:?} / {bundle:?}"
            );
        }
        assert!(
            crate::policy::enforce_app_policy(&cfg, Some("Notes"), Some("com.apple.Notes")).is_ok()
        );
    }
}
