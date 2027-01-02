pub mod admin_http_proxy;
pub(crate) mod audit_log;
pub mod automation;
pub mod call_history_store;
pub mod config;
pub mod executor;
pub mod file_access_roots;
pub mod file_ops;
pub mod file_policy_store;
pub mod file_transfer;
pub mod grant_crypto_store;
pub mod grant_info_store;
pub mod grant_policy_store;
pub mod host;
pub mod identity;
pub mod relay_client;
pub mod runtime;
pub mod session_ring;
pub mod ssh_keys;
#[allow(dead_code)]
pub mod stream_emit;
pub mod types;
pub mod worker;

pub use automation::shared_automation_manager;
pub use config::RemoteInvokeConfig;
pub use executor::RemoteInvokeExecutor;
pub use grant_info_store::GrantInfoStore;
pub use host::{
    RemoteHostContext, RemoteQueryBackend, RemoteSearchDone, RemoteSearchEvent,
    RemoteSearchProgress,
};
pub use identity::Identity;
pub use relay_client::RelayClient;
pub use types::{RemoteInvokeRequest, RemoteInvokeResponse};
pub use worker::RemoteInvokeWorker;

#[cfg(test)]
pub(crate) fn remote_shell_test_guard() -> std::sync::MutexGuard<'static, ()> {
    use std::sync::{Mutex, OnceLock};
    static DATA_DIR_LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    DATA_DIR_LOCK
        .get_or_init(|| Mutex::new(()))
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}
