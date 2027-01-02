pub mod im_broker;
pub mod im_gateway;
pub mod remote_invoke;

pub use bifrost_remote::runtime::{remote_broker, remote_execution};
#[cfg(all(test, unix))]
pub(crate) use bifrost_worker_runtime::test_shell_worker_spec;
pub use bifrost_worker_runtime::{
    begin_worker_job, execution_mode, execution_mode_env, global_worker_supervisor,
    mark_worker_job_cancelled, mark_worker_job_failed, mark_worker_job_running,
    mark_worker_job_succeeded, process, protocol, read_limited_async_line, read_limited_sync_line,
    record_worker_job_event, register_worker_artifact, run_worker_stdio, worker_artifact,
    worker_execution_enabled, worker_job, worker_job_cancel_rejected, worker_job_cancel_target,
    worker_jobs, worker_now_ms, ExecutionMode, ManagedWorker, ManagedWorkerSnapshot, ParentFrame,
    SharedWorkerSupervisor, WorkerArtifactRecord, WorkerEvent, WorkerFrame, WorkerJobEventRecord,
    WorkerJobRecord, WorkerJobStatus, WorkerKind, WorkerLifecycleState, WorkerRequest,
    WorkerResponse, WorkerSpawnSpec, WorkerStdioContext, WorkerSupervisor, WORKER_MAX_FRAME_BYTES,
    WORKER_PROTOCOL_VERSION,
};
#[cfg(test)]
pub(crate) use bifrost_worker_runtime::{
    clear_worker_jobs_for_tests, worker_jobs_test_guard_async, worker_runtime_test_guard_async,
};

pub fn run_auxiliary_worker(kind: &str, admin_host: &str, admin_port: u16) -> Result<(), String> {
    match kind.trim().to_ascii_lowercase().as_str() {
        "im_gateway" | "im-gateway" => {
            im_gateway::run_im_gateway_worker_stdio(admin_host, admin_port)
        }
        "remote_invoke" | "remote-invoke" => {
            remote_invoke::run_remote_invoke_worker_stdio(admin_host, admin_port)
        }
        "remote_execution" | "remote-execution" => {
            remote_execution::run_remote_execution_worker_stdio(admin_host, admin_port)
        }
        other => Err(format!("unsupported auxiliary worker kind '{other}'")),
    }
}

pub async fn shutdown_all_workers() {
    im_gateway::stop_runtime_controller();
    remote_invoke::stop_runtime_controller();
    global_worker_supervisor()
        .stop_all(std::time::Duration::from_secs(5))
        .await;
    remote_execution::stop_all_registered_executions(std::time::Duration::from_secs(5)).await;
}

pub async fn worker_snapshots() -> Vec<ManagedWorkerSnapshot> {
    global_worker_supervisor().snapshots().await
}
