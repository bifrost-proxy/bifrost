#[cfg(test)]
pub(crate) use bifrost_remote::runtime::remote_invoke::ControlPlaneFallbackTestGuard;
pub use bifrost_remote::runtime::remote_invoke::{
    admin_proxy_ready, control_plane_worker, has_active_client, is_remote_invoke_worker_process,
    proxy_admin_request, request_standby, runtime_configured, stop_runtime_controller,
    RemoteInvokeTarget,
};

pub fn configure_runtime_targets(
    targets: Vec<RemoteInvokeTarget>,
    admin_host: String,
    admin_port: u16,
    state: crate::state::SharedAdminState,
) {
    let data_dir = state
        .config_manager
        .as_ref()
        .map(|manager| manager.data_dir().to_path_buf());
    let host = crate::remote_invoke::admin_host_context(state);
    bifrost_remote::runtime::remote_invoke::configure_runtime_targets(
        targets, admin_host, admin_port, host, data_dir,
    );
}

#[cfg(test)]
pub(crate) fn configure_control_plane_fallback_for_test(
    target: RemoteInvokeTarget,
    state: crate::state::SharedAdminState,
) -> ControlPlaneFallbackTestGuard {
    let port = state.port();
    let data_dir = state
        .config_manager
        .as_ref()
        .map(|manager| manager.data_dir().to_path_buf());
    let host = crate::remote_invoke::admin_host_context(state);
    bifrost_remote::runtime::remote_invoke::configure_control_plane_fallback_for_test(
        target, port, host, data_dir,
    )
}

pub fn run_remote_invoke_worker_stdio(admin_host: &str, admin_port: u16) -> Result<(), String> {
    bifrost_remote::runtime::remote_invoke::run_remote_invoke_worker_stdio_with_handler(
        admin_host,
        admin_port,
        |req, worker, path| async move {
            crate::handlers::remote_invoke::handle_remote_invoke(req, Some(worker), &path).await
        },
    )
}
