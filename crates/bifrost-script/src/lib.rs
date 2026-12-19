mod builtins;
mod engine;
mod error;
mod pac;
mod sandbox;
mod types;

pub use engine::{ScriptEngine, ScriptEngineConfig, StreamScriptWorker};
pub use error::{Result, ScriptError};
pub use pac::{parse_pac_decision, PacDecision, PacEngine, PacEngineConfig, PacProxyScheme};
pub use types::*;

/// Optional, request-scoped provider for a real JS read of request.clientApp.
/// A proxy lookup must never run on the asynchronous I/O thread.
pub type ClientAppLookup = std::sync::Arc<dyn Fn() -> Option<String> + Send + Sync>;
tokio::task_local! {
    pub static CLIENT_APP_LOOKUP: ClientAppLookup;
}
