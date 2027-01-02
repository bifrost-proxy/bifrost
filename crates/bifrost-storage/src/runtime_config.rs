use std::sync::Arc;
use tokio::sync::RwLock;

use crate::TlsConfig;

pub type SharedRuntimeConfig = Arc<RwLock<RuntimeConfig>>;

#[derive(Debug, Clone)]
pub struct RuntimeConfig {
    pub enable_tls_interception: bool,
    pub intercept_exclude: Vec<String>,
    pub intercept_include: Vec<String>,
    pub app_intercept_exclude: Vec<String>,
    pub app_intercept_include: Vec<String>,
    pub ip_intercept_exclude: Vec<String>,
    pub ip_intercept_include: Vec<String>,
    pub unsafe_ssl: bool,
    pub disconnect_on_config_change: bool,
}

impl Default for RuntimeConfig {
    fn default() -> Self {
        Self {
            enable_tls_interception: true,
            intercept_exclude: Vec::new(),
            intercept_include: Vec::new(),
            app_intercept_exclude: Vec::new(),
            app_intercept_include: Vec::new(),
            ip_intercept_exclude: Vec::new(),
            ip_intercept_include: Vec::new(),
            unsafe_ssl: false,
            disconnect_on_config_change: true,
        }
    }
}

impl RuntimeConfig {
    pub fn from_tls_config(tls: &TlsConfig) -> Self {
        Self {
            enable_tls_interception: tls.enable_interception,
            intercept_exclude: tls.intercept_exclude.clone(),
            intercept_include: tls.intercept_include.clone(),
            app_intercept_exclude: tls.app_intercept_exclude.clone(),
            app_intercept_include: tls.app_intercept_include.clone(),
            ip_intercept_exclude: tls.ip_intercept_exclude.clone(),
            ip_intercept_include: tls.ip_intercept_include.clone(),
            unsafe_ssl: tls.unsafe_ssl,
            disconnect_on_config_change: tls.disconnect_on_change,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runtime_config_default_and_from_tls_config() {
        let def = RuntimeConfig::default();
        assert!(def.enable_tls_interception);
        assert!(!def.unsafe_ssl);
        assert!(def.disconnect_on_config_change);
        assert!(def.intercept_exclude.is_empty());

        let tls = TlsConfig {
            enable_interception: false,
            unsafe_ssl: true,
            disconnect_on_change: false,
            intercept_exclude: vec!["a.test".into()],
            intercept_include: vec!["b.test".into()],
            app_intercept_exclude: vec!["app1".into()],
            app_intercept_include: vec!["app2".into()],
            ip_intercept_exclude: vec!["10.0.0.1".into()],
            ip_intercept_include: vec!["10.0.0.2".into()],
        };
        let from = RuntimeConfig::from_tls_config(&tls);
        assert!(!from.enable_tls_interception);
        assert!(from.unsafe_ssl);
        assert!(!from.disconnect_on_config_change);
        assert_eq!(from.intercept_exclude, vec!["a.test"]);
        assert_eq!(from.intercept_include, vec!["b.test"]);
        assert_eq!(from.app_intercept_exclude, vec!["app1"]);
        assert_eq!(from.app_intercept_include, vec!["app2"]);
        assert_eq!(from.ip_intercept_exclude, vec!["10.0.0.1"]);
        assert_eq!(from.ip_intercept_include, vec!["10.0.0.2"]);
    }
}
