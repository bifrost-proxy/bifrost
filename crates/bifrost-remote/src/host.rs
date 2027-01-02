use std::sync::Arc;

use async_trait::async_trait;
use bifrost_command::{SearchArgs, TrafficGetArgs, TrafficListArgs};
use bifrost_core::Result;
use serde::Serialize;
use tokio::sync::mpsc;

/// Progress snapshot emitted during a streamed traffic search.
#[derive(Debug, Clone, Serialize)]
pub struct RemoteSearchProgress {
    pub total_searched: usize,
    pub total_matched: usize,
    pub next_cursor: Option<u64>,
    pub has_more_hint: bool,
    pub iterations: usize,
}

/// Terminal summary emitted when a streamed traffic search completes.
#[derive(Debug, Clone, Serialize)]
pub struct RemoteSearchDone {
    pub total_searched: usize,
    pub total_matched: usize,
    pub next_cursor: Option<u64>,
    pub has_more: bool,
    pub partial_reason: Option<String>,
    pub search_id: String,
}

/// Events produced by [`RemoteQueryBackend::search_stream`].
#[derive(Debug, Clone)]
pub enum RemoteSearchEvent {
    ResultJson(String),
    Progress(RemoteSearchProgress),
}

/// Narrow in-process query backend implemented by the host (e.g.
/// `bifrost-admin::query_service::AdminQueryService`) to avoid HTTP loopback
/// hops for readonly traffic/search remote queries.
#[async_trait]
pub trait RemoteQueryBackend: Send + Sync {
    async fn list_traffic_json(&self, args: &TrafficListArgs) -> Result<String>;
    async fn get_traffic_json(&self, args: &TrafficGetArgs) -> Result<String>;
    async fn search_stream(
        &self,
        args: &SearchArgs,
        event_tx: mpsc::Sender<RemoteSearchEvent>,
    ) -> Result<RemoteSearchDone>;
}

/// Optional host services injected into [`crate::RemoteInvokeExecutor`] and
/// [`crate::RemoteInvokeWorker`].
#[derive(Clone, Default)]
pub struct RemoteHostContext {
    pub query_backend: Option<Arc<dyn RemoteQueryBackend>>,
    pub keepawake_manager: Option<bifrost_power::SharedKeepAwakeManager>,
}

impl RemoteHostContext {
    pub fn with_query_backend(mut self, backend: Arc<dyn RemoteQueryBackend>) -> Self {
        self.query_backend = Some(backend);
        self
    }

    pub fn with_keepawake_manager(
        mut self,
        manager: Option<bifrost_power::SharedKeepAwakeManager>,
    ) -> Self {
        self.keepawake_manager = manager;
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct DummyQueryBackend;

    #[async_trait]
    impl RemoteQueryBackend for DummyQueryBackend {
        async fn list_traffic_json(&self, _args: &TrafficListArgs) -> Result<String> {
            Ok("[]".to_string())
        }

        async fn get_traffic_json(&self, _args: &TrafficGetArgs) -> Result<String> {
            Ok("{}".to_string())
        }

        async fn search_stream(
            &self,
            _args: &SearchArgs,
            event_tx: mpsc::Sender<RemoteSearchEvent>,
        ) -> Result<RemoteSearchDone> {
            let _ = event_tx
                .send(RemoteSearchEvent::Progress(RemoteSearchProgress {
                    total_searched: 1,
                    total_matched: 1,
                    next_cursor: Some(1),
                    has_more_hint: false,
                    iterations: 1,
                }))
                .await;
            let _ = event_tx
                .send(RemoteSearchEvent::ResultJson("{\"id\":\"1\"}".to_string()))
                .await;
            Ok(RemoteSearchDone {
                total_searched: 1,
                total_matched: 1,
                next_cursor: None,
                has_more: false,
                partial_reason: None,
                search_id: "s1".to_string(),
            })
        }
    }

    #[tokio::test]
    async fn host_context_builders_wire_query_backend_and_keepawake() {
        let manager = bifrost_power::KeepAwakeManager::new(
            bifrost_power::Mode::Off,
            Arc::new(bifrost_power::NoopPersister),
        );
        let host = RemoteHostContext::default()
            .with_query_backend(Arc::new(DummyQueryBackend))
            .with_keepawake_manager(Some(manager));
        assert!(host.query_backend.is_some());
        assert!(host.keepawake_manager.is_some());

        let backend = host.query_backend.as_ref().unwrap();
        assert_eq!(
            backend
                .list_traffic_json(&TrafficListArgs::default())
                .await
                .unwrap(),
            "[]"
        );
        assert_eq!(
            backend
                .get_traffic_json(&TrafficGetArgs::default())
                .await
                .unwrap(),
            "{}"
        );
        let (tx, mut rx) = mpsc::channel(4);
        let done = backend
            .search_stream(&SearchArgs::default(), tx)
            .await
            .unwrap();
        assert_eq!(done.search_id, "s1");
        assert!(matches!(
            rx.recv().await,
            Some(RemoteSearchEvent::Progress(_))
        ));
        assert!(matches!(
            rx.recv().await,
            Some(RemoteSearchEvent::ResultJson(_))
        ));
    }
}
