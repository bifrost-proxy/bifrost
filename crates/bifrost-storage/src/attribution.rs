//! Runtime overrides are local to one instance. Only the configured default
//! belongs in config.toml. No process lookup participates in the decision.
use serde::{Deserialize, Serialize};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    OnceLock, RwLock,
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ProcessAttribution {
    #[default]
    Full,
    PolicyOnly,
}

impl std::str::FromStr for ProcessAttribution {
    type Err = String;
    fn from_str(value: &str) -> Result<Self, String> {
        match value {
            "full" => Ok(Self::Full),
            "policy-only" => Ok(Self::PolicyOnly),
            _ => Err("process attribution must be full or policy-only".into()),
        }
    }
}

impl std::fmt::Display for ProcessAttribution {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        out.write_str(match self {
            Self::Full => "full",
            Self::PolicyOnly => "policy-only",
        })
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum AttributionSource {
    #[default]
    Settings,
    Environment,
    Startup,
    Rule,
    Unsupported,
}

pub struct AttributionSettings {
    enabled: AtomicBool,
    startup: OnceLock<(ProcessAttribution, AttributionSource)>,
    // Read only for the settings page. Traffic reads the active rule book.
    rule: RwLock<Option<bool>>,
}

impl AttributionSettings {
    pub const SUPPORTED: bool = cfg!(any(
        target_os = "linux",
        target_os = "macos",
        target_os = "windows"
    ));

    pub fn new(mode: ProcessAttribution) -> Self {
        Self {
            enabled: AtomicBool::new(mode == ProcessAttribution::Full),
            startup: OnceLock::new(),
            rule: RwLock::new(None),
        }
    }

    pub fn initialize(&self, flag: Option<ProcessAttribution>, env: Option<&str>) {
        let source = flag
            .map(|m| (m, AttributionSource::Startup))
            .or_else(|| Some((env?.parse().ok()?, AttributionSource::Environment)));
        if let Some(pair) = source {
            let _ = self.startup.set(pair);
        }
    }

    pub(crate) fn set_default(&self, mode: ProcessAttribution) {
        self.enabled
            .store(mode == ProcessAttribution::Full, Ordering::Release);
    }

    pub fn publish_rule(&self, value: Option<bool>) {
        *self.rule.write().unwrap_or_else(|e| e.into_inner()) = value;
    }

    fn decide(&self, enabled: Option<bool>) -> (bool, AttributionSource) {
        if !Self::SUPPORTED {
            (false, AttributionSource::Unsupported)
        } else if let Some(on) = enabled {
            (on, AttributionSource::Rule)
        } else if let Some((mode, source)) = self.startup.get() {
            (*mode == ProcessAttribution::Full, *source)
        } else {
            (
                self.enabled.load(Ordering::Acquire),
                AttributionSource::Settings,
            )
        }
    }

    pub fn enabled(&self, rule: Option<bool>) -> bool {
        self.decide(rule).0
    }

    pub fn status(&self) -> (ProcessAttribution, AttributionSource) {
        let (enabled, source) = self.decide(*self.rule.read().unwrap_or_else(|e| e.into_inner()));
        (
            if enabled {
                ProcessAttribution::Full
            } else {
                ProcessAttribution::PolicyOnly
            },
            source,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::{AttributionSettings as Controls, AttributionSource::*, ProcessAttribution::*};
    #[test]
    fn process_attribution_is_instance_scoped_and_overrides_do_not_write_defaults() {
        for mode in [Full, PolicyOnly] {
            assert_eq!(mode.to_string().parse(), Ok(mode));
        }
        assert!("true".parse::<super::ProcessAttribution>().is_err());
        let runtime = Controls::new(Full);
        if !Controls::SUPPORTED {
            assert!(matches!(runtime.status(), (PolicyOnly, Unsupported)));
            return;
        }
        runtime.initialize(None, Some("unknown"));
        assert!(matches!(runtime.status(), (Full, Settings)));
        runtime.set_default(PolicyOnly);
        assert!(!runtime.enabled(None));
        runtime.initialize(Some(Full), Some("policy-only"));
        assert!(matches!(runtime.status(), (Full, Startup)));
        runtime.publish_rule(Some(false));
        assert!(matches!(runtime.status(), (PolicyOnly, Rule)));
        assert!(!runtime.enabled(Some(false)));
        runtime.publish_rule(None);
        assert!(runtime.enabled(None));
        let separate = Controls::new(Full);
        separate.initialize(None, Some("policy-only"));
        assert!(matches!(separate.status(), (PolicyOnly, Environment)));
        assert!(separate.enabled(Some(true)));
    }
}
