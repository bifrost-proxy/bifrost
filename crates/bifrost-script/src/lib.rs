mod builtins;
mod engine;
mod error;
mod manager;
mod pac;
mod plugin;
mod process;
pub use plugin::{run_plugin, run_plugin_with_db, validate_plugin_view};
pub use process::run_script_worker;
mod sandbox;
mod types;

pub use engine::{ScriptEngine, ScriptEngineConfig, StreamScriptWorker};
pub use error::{Result, ScriptError};
pub use manager::{ScriptManager, SharedScriptManager};
pub use pac::{parse_pac_decision, PacDecision, PacEngine, PacEngineConfig, PacProxyScheme};
pub use types::*;

/// Optional, request-scoped provider for a real JS read of request.clientApp.
/// A proxy lookup must never run on the asynchronous I/O thread.
pub type ClientAppLookup = std::sync::Arc<dyn Fn() -> Option<String> + Send + Sync>;
tokio::task_local! {
    pub static CLIENT_APP_LOOKUP: ClientAppLookup;
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    #[tokio::test]
    async fn concurrent_request_scripts_keep_client_app_lookups_lazy_and_isolated() {
        let dir = tempfile::tempdir().unwrap();
        let engine = ScriptEngine::new(ScriptEngineConfig {
            scripts_dir: dir.path().into(),
            ..Default::default()
        });
        engine
            .save_script(
                ScriptType::Request,
                "attribution",
                r#"request.body = request.path === "/skip" ? "skip"
                    : (request.clientApp || "unknown") + "/" + (request.clientApp || "unknown");"#,
            )
            .await
            .unwrap();

        let run = |id: &'static str, path: &'static str| {
            let engine = &engine;
            async move {
                let mut request = RequestData {
                    path: path.into(),
                    method: "GET".into(),
                    ..Default::default()
                };
                let context = ScriptContext {
                    request_id: id.into(),
                    script_name: "attribution".into(),
                    script_type: ScriptType::Request,
                    values: Default::default(),
                    matched_rules: vec![],
                };
                let result = engine
                    .execute_request_script("attribution", &mut request, &context)
                    .await;
                assert!(result.success, "{:?}", result.error);
                request.body.unwrap()
            }
        };
        let scoped = |app: &'static str| async move {
            let reads = Arc::new(AtomicUsize::new(0));
            let count = reads.clone();
            let lookup: ClientAppLookup = Arc::new(move || {
                count.fetch_add(1, Ordering::Relaxed);
                Some(app.into())
            });
            CLIENT_APP_LOOKUP
                .scope(lookup, async {
                    assert_eq!(run(app, "/skip").await, "skip");
                    assert_eq!(reads.load(Ordering::Relaxed), 0);
                    assert_eq!(run(app, "/read").await, format!("{app}/{app}"));
                    assert_eq!(reads.load(Ordering::Relaxed), 1);
                })
                .await;
        };

        tokio::join!(scoped("browser"), scoped("mail"));
        assert_eq!(run("unscoped", "/read").await, "unknown/unknown");
    }
}
