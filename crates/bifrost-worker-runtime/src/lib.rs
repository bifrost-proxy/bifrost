pub mod jobs;
pub mod mode;
pub mod process;
pub mod protocol;
pub mod supervisor;
pub mod worker_stdio;

pub use jobs::{
    artifact as worker_artifact, begin_request as begin_worker_job,
    cancel_rejected as worker_job_cancel_rejected, cancel_target as worker_job_cancel_target,
    get_job as worker_job, list_jobs as worker_jobs, mark_cancelled as mark_worker_job_cancelled,
    mark_failed as mark_worker_job_failed, mark_running as mark_worker_job_running,
    mark_succeeded as mark_worker_job_succeeded, record_named_event as record_worker_job_event,
    register_artifact as register_worker_artifact, WorkerArtifactRecord, WorkerJobEventRecord,
    WorkerJobRecord, WorkerJobStatus,
};
#[cfg(any(test, feature = "test-support"))]
pub use jobs::{
    clear_for_tests as clear_worker_jobs_for_tests,
    test_guard_async as worker_jobs_test_guard_async,
    test_guard_async as worker_runtime_test_guard_async,
};
pub use mode::{execution_mode, execution_mode_env, worker_execution_enabled, ExecutionMode};
#[cfg(all(any(test, feature = "test-support"), unix))]
pub use process::test_shell_worker_spec;
pub use process::{
    ManagedWorker, ManagedWorkerSnapshot, WorkerSpawnSpec, WORKER_KIND_ENV,
    WORKER_STARTUP_TOKEN_ENV,
};
pub use protocol::{
    now_ms as worker_now_ms, read_limited_async_line, read_limited_sync_line, ParentFrame,
    WorkerEvent, WorkerFrame, WorkerKind, WorkerLifecycleState, WorkerRequest, WorkerResponse,
    WORKER_MAX_FRAME_BYTES, WORKER_MAX_ID_BYTES, WORKER_PROTOCOL_VERSION,
};
pub use supervisor::{global_worker_supervisor, SharedWorkerSupervisor, WorkerSupervisor};
pub use worker_stdio::{run_worker_stdio, WorkerStdioContext};
