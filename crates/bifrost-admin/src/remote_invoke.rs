use std::sync::Arc;

use async_trait::async_trait;
use bifrost_command::{SearchArgs, TrafficGetArgs, TrafficListArgs};
use bifrost_core::{BifrostError, Result};
use bifrost_sync::SyncManagerHandle;
use tokio::sync::mpsc;

use crate::query_service::AdminQueryService;
use crate::state::SharedAdminState;

pub use bifrost_remote::{
    admin_http_proxy, automation, call_history_store, config, executor, file_access_roots,
    file_ops, file_policy_store, file_transfer, grant_crypto_store, grant_info_store,
    grant_policy_store, host, identity, relay_client, runtime, session_ring,
    shared_automation_manager, ssh_keys, stream_emit, types, worker, GrantInfoStore, Identity,
    RelayClient, RemoteHostContext, RemoteInvokeConfig, RemoteInvokeExecutor, RemoteInvokeRequest,
    RemoteInvokeResponse, RemoteInvokeWorker, RemoteQueryBackend, RemoteSearchDone,
    RemoteSearchEvent, RemoteSearchProgress,
};

struct AdminQueryBackend {
    service: AdminQueryService,
}

#[async_trait]
impl RemoteQueryBackend for AdminQueryBackend {
    async fn list_traffic_json(&self, args: &TrafficListArgs) -> Result<String> {
        serde_json::to_string(&self.service.list_traffic(args).await?)
            .map_err(|e| BifrostError::Config(format!("serialize traffic list: {e}")))
    }

    async fn get_traffic_json(&self, args: &TrafficGetArgs) -> Result<String> {
        serde_json::to_string(&self.service.get_traffic_json(args).await?)
            .map_err(|e| BifrostError::Config(format!("serialize traffic detail: {e}")))
    }

    async fn search_stream(
        &self,
        args: &SearchArgs,
        event_tx: mpsc::Sender<RemoteSearchEvent>,
    ) -> Result<RemoteSearchDone> {
        let tx_results = event_tx.clone();
        let tx_progress = event_tx;
        let response = self
            .service
            .search_stream(
                args,
                move |item| {
                    if let Ok(payload) = serde_json::to_string(item) {
                        let _ = tx_results.blocking_send(RemoteSearchEvent::ResultJson(payload));
                    }
                },
                move |progress| {
                    let _ = tx_progress.blocking_send(RemoteSearchEvent::Progress(
                        RemoteSearchProgress {
                            total_searched: progress.total_searched,
                            total_matched: progress.total_matched,
                            next_cursor: progress.cursor,
                            has_more_hint: progress.has_more_hint,
                            iterations: progress.iterations,
                        },
                    ));
                },
            )
            .await?;

        Ok(RemoteSearchDone {
            total_searched: response.total_searched,
            total_matched: response.total_matched,
            next_cursor: response.next_cursor,
            has_more: response.has_more,
            partial_reason: response.partial_reason,
            search_id: response.search_id,
        })
    }
}

/// Builds a [`RemoteHostContext`] backed by `SharedAdminState` (in-process
/// traffic/search query service and keep-awake manager).
pub fn admin_host_context(state: SharedAdminState) -> RemoteHostContext {
    RemoteHostContext {
        query_backend: Some(Arc::new(AdminQueryBackend {
            service: AdminQueryService::new(state.clone()),
        })),
        keepawake_manager: state.keepawake_manager.clone(),
    }
}

pub fn new_executor_with_state(
    admin_host: &str,
    admin_port: u16,
    state: SharedAdminState,
) -> RemoteInvokeExecutor {
    RemoteInvokeExecutor::new_with_host(admin_host, admin_port, admin_host_context(state))
}

pub fn new_worker_with_state(
    config: RemoteInvokeConfig,
    identity: Identity,
    sync_manager: Option<SyncManagerHandle>,
    state: SharedAdminState,
    admin_host: &str,
    admin_port: u16,
) -> Arc<RemoteInvokeWorker> {
    RemoteInvokeWorker::new(
        config,
        identity,
        sync_manager,
        admin_host_context(state),
        admin_host,
        admin_port,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use bifrost_command::{CanonicalQueryCommand, SearchArgs, TrafficGetArgs, TrafficListArgs};

    #[tokio::test]
    async fn admin_query_backend_executes_traffic_list_get_and_search_stream() {
        let admin = crate::test_support::TestAdminState::builder().build();
        if let Some(db) = admin.state().traffic_db_store.as_ref() {
            let mut rec = crate::TrafficRecord::new(
                "rec-remote-1".to_string(),
                "GET".to_string(),
                "https://needle.example.test/ping".to_string(),
            );
            rec.status = 200;
            db.record(rec);
        }
        let executor = new_executor_with_state("127.0.0.1", 1, admin.state());

        let list_cmd = types::RemoteCommand {
            kind: types::CommandKind::QueryReadonly,
            query: Some(CanonicalQueryCommand::TrafficList(
                TrafficListArgs::default(),
            )),
            ..Default::default()
        };
        let list_resp = executor.execute(&list_cmd).await.expect("list traffic");
        assert_eq!(list_resp.exit_code, 0);

        let search_cmd = types::RemoteCommand {
            kind: types::CommandKind::QueryReadonly,
            query: Some(CanonicalQueryCommand::Search(SearchArgs {
                keyword: "needle.example.test".to_string(),
                ..Default::default()
            })),
            ..Default::default()
        };
        let search_resp = executor.execute(&search_cmd).await.expect("search stream");
        assert_eq!(search_resp.exit_code, 0);
        assert!(search_resp
            .stdout
            .as_deref()
            .unwrap_or("")
            .contains("event: done"));

        let backend = AdminQueryBackend {
            service: AdminQueryService::new(admin.state()),
        };
        let found = backend
            .get_traffic_json(&TrafficGetArgs {
                id: "rec-remote-1".to_string(),
                ..Default::default()
            })
            .await
            .expect("existing traffic record");
        assert!(found.contains("rec-remote-1"));

        let missing = backend
            .get_traffic_json(&TrafficGetArgs {
                id: "missing-id".to_string(),
                ..Default::default()
            })
            .await;
        assert!(missing.is_err());
    }
}
