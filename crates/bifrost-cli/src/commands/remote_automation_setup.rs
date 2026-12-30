use std::path::Path;

use bifrost_automation::permissions::PermissionState;
use bifrost_automation::policy::AutomationScope;
use bifrost_automation::AutomationManager;
use bifrost_core::{BifrostError, Result};
use serde_json::json;

use super::{
    write_stdout_ignoring_broken_pipe, write_stdout_line_ignoring_broken_pipe,
    RemoteBrowserHostArgs, RemoteDoctorArgs, RemoteSetupArgs, DISABLE_AUTOMATION_PROMPT_ENV,
};

pub async fn handle_remote_setup(args: &RemoteSetupArgs) -> Result<()> {
    handle_remote_setup_in(&bifrost_storage::data_dir(), args).await
}

pub(crate) fn request_missing_helper_permissions(
    items: &[bifrost_automation::permissions::PermissionItem],
    mut open: impl FnMut(&str) -> Result<()>,
) -> Result<()> {
    for item in items {
        if item.state != PermissionState::Granted && item.settings_url.is_some() {
            open(&item.id)?;
        }
    }
    Ok(())
}

pub async fn handle_remote_setup_in(data_dir: &Path, args: &RemoteSetupArgs) -> Result<()> {
    let mgr = AutomationManager::new(data_dir.to_path_buf(), None);
    if args.dismiss || args.reset_onboarding {
        let mut cfg = mgr.reload_config();
        cfg.onboarding.dismissed = args.dismiss && !args.reset_onboarding;
        cfg.onboarding.updated_at = Some(chrono::Utc::now().timestamp_millis() as u64);
        mgr.update_config(cfg)
            .map_err(|e| BifrostError::Config(e.to_string()))?;
    }

    if args.install_extension {
        let exe = std::env::current_exe().unwrap_or_else(|_| std::path::PathBuf::from("bifrost"));
        mgr.install_local_extension(&exe)
            .map_err(|e| BifrostError::Config(e.to_string()))?;
    }
    if args.enable_codex_compat {
        let exe = std::env::current_exe().unwrap_or_else(|_| std::path::PathBuf::from("bifrost"));
        mgr.set_codex_compat_bridge(true, &exe)
            .map_err(|e| BifrostError::Config(e.to_string()))?;
    }
    if args.restore_codex_host {
        let exe = std::env::current_exe().unwrap_or_else(|_| std::path::PathBuf::from("bifrost"));
        mgr.set_codex_compat_bridge(false, &exe)
            .map_err(|e| BifrostError::Config(e.to_string()))?;
    }
    // Reuse an already-installed protocol-compatible helper in `data_dir/helpers/` so ad-hoc
    // CDHash and granted macOS TCC permissions stay intact; only replace when missing, corrupted,
    // protocol-incompatible, or explicitly requested via `--force-reinstall-helper`.
    let authorize = cfg!(target_os = "macos")
        && args.open
        && std::env::var("BIFROST_AUTOMATION_DRY_RUN_OPEN").as_deref() != Ok("1");
    if args.install_helper || args.force_reinstall_helper || authorize {
        let exe = std::env::current_exe().map_err(|e| BifrostError::Config(e.to_string()))?;
        use bifrost_automation::computer::helper_protocol;
        helper_protocol::ensure_cua_helper_app(
            data_dir,
            &exe,
            args.launch_helper || authorize,
            args.force_reinstall_helper,
        )
        .map_err(|e| BifrostError::Config(e.to_string()))?;
    } else if args.launch_helper {
        bifrost_automation::computer::helper_protocol::launch_cua_helper_app(data_dir)
            .map_err(|e| BifrostError::Config(e.to_string()))?;
    }
    if args.install_agents || args.uninstall_agents {
        let mode = if args.agent_mode.trim().is_empty() {
            bifrost_automation::agent_mcp::DEFAULT_AGENT_MCP_MODE.to_string()
        } else {
            args.agent_mode.clone()
        };
        let options = bifrost_automation::agent_mcp::AgentMcpApplyOptions {
            agents: Vec::new(),
            explicit_selection: false,
            mode,
            bifrost_bin: bifrost_automation::agent_mcp::default_bifrost_bin(),
            uninstall: args.uninstall_agents,
            dry_run: false,
        };
        bifrost_automation::agent_mcp::apply_agent_mcp(&options)
            .map_err(|e| BifrostError::Config(e.to_string()))?;
    }

    let mut report = mgr.status_report().await;
    if authorize {
        request_missing_helper_permissions(&report.permissions.items, |id| {
            bifrost_automation::computer::helper_protocol::open_cua_helper_permission_settings(
                data_dir, id,
            )
            .map(|_| ())
            .map_err(|e| BifrostError::Config(e.to_string()))
        })?;
        report = mgr.status_report().await;
    }
    if args.launch_browser && !report.browser.connected {
        let _ = mgr
            .execute_browser("launch", &json!({}), AutomationScope::Control)
            .await;
        report = mgr.status_report().await;
    }

    if args.json {
        let rendered = serde_json::to_string_pretty(&report)
            .map_err(|e| BifrostError::Config(format!("format json: {e}")))?;
        write_stdout_line_ignoring_broken_pipe(&rendered)?;
    } else {
        write_stdout_ignoring_broken_pipe(&format_doctor_report(&report))?;
    }
    Ok(())
}

pub async fn handle_browser_host(args: &RemoteBrowserHostArgs) -> Result<()> {
    let dir = args
        .data_dir
        .clone()
        .unwrap_or_else(bifrost_storage::data_dir);
    let mode = if args.codex_compat {
        bifrost_automation::browser::extension::BridgeProtocolMode::CodexCompat
    } else {
        bifrost_automation::browser::extension::BridgeProtocolMode::Bifrost
    };
    bifrost_automation::browser::extension::run_browser_host_stdio(&dir, mode)
        .await
        .map_err(|e| BifrostError::Config(e.to_string()))
}

pub async fn handle_remote_doctor(args: &RemoteDoctorArgs) -> Result<()> {
    handle_remote_doctor_in(&bifrost_storage::data_dir(), args).await
}

pub async fn handle_remote_doctor_in(data_dir: &Path, args: &RemoteDoctorArgs) -> Result<()> {
    let mgr = AutomationManager::new(data_dir.to_path_buf(), None);
    let report = mgr.status_report().await;
    if args.json {
        let rendered = serde_json::to_string_pretty(&report)
            .map_err(|e| BifrostError::Config(format!("format json: {e}")))?;
        write_stdout_line_ignoring_broken_pipe(&rendered)?;
    } else {
        write_stdout_ignoring_broken_pipe(&format_doctor_report(&report))?;
    }
    Ok(())
}

pub fn format_doctor_report(report: &bifrost_automation::AutomationStatusReport) -> String {
    let mut lines = Vec::new();
    lines.push("Bifrost Remote Automation Doctor".to_string());
    lines.push(format!(
        "  Platform: {} | Carrier: {} ({})",
        report.permissions.platform,
        report.permissions.carrier.display_name,
        report.permissions.carrier.kind
    ));
    if let Some(helper) = &report.cua_helper {
        let proto = helper
            .protocol_version
            .map(|v| format!("v{v}"))
            .unwrap_or_else(|| "none".to_string());
        let upgrade_note = if helper.upgrade_required {
            " | upgrade_required=true"
        } else {
            ""
        };
        lines.push(format!(
            "  Helper: installed={} | running={} | protocol={proto} (required v{}){upgrade_note}",
            helper.installed, helper.running, helper.required_protocol_version
        ));
    }
    if let Some(warn) = &report.permissions.carrier.warning {
        lines.push(format!("  Notice: {warn}"));
    }
    lines.push(String::new());
    lines.push("  Computer Use Permissions:".to_string());
    for item in &report.permissions.items {
        let badge = match item.state {
            PermissionState::Granted => "OK",
            PermissionState::Denied => "MISSING",
            PermissionState::Unknown => "CHECK",
            PermissionState::NotRequired => "N/A",
        };
        lines.push(format!("    [{badge}] {} - {}", item.title, item.guidance));
    }
    lines.push(String::new());
    lines.push("  Browser Use (CDP):".to_string());
    lines.push(format!(
        "    Endpoint: {} | Mode: {} | Connected: {} | Open Tabs: {}",
        report.browser.endpoint,
        report.browser.connection_mode,
        report.browser.connected,
        report.browser.open_tabs
    ));
    if report.browser.extension.bridge_connected {
        let host_ver = report
            .browser
            .extension
            .host_version
            .as_deref()
            .unwrap_or("unknown (legacy)");
        lines.push(format!("    Extension Host Version: {host_ver}"));
        if let Some(warning) = report.browser.extension.host_version_warning.as_deref() {
            lines.push(format!("    Warning: {warning}"));
        }
    }
    if !report.browser.connected {
        lines.extend(
            bifrost_automation::browser::recovery::format_disconnected_doctor_lines(
                &report.browser,
            ),
        );
    }
    lines.push(format!(
        "    Installed Chromium Browsers: {}",
        if report.browser.installed_browsers.is_empty() {
            "none detected".to_string()
        } else {
            report
                .browser
                .installed_browsers
                .iter()
                .map(|b| b.name.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        }
    ));
    lines.push(format!(
        "    Managed Profile: {}",
        report.browser.managed_profile_dir
    ));
    lines.push(String::new());
    lines.push("  Local Coding Agents (MCP):".to_string());
    let detected_agents: Vec<_> = report.local_agents.iter().filter(|a| a.detected).collect();
    if detected_agents.is_empty() {
        lines.push(
            "    None detected (run `bifrost install-mcp --agent <name>` to pre-configure)"
                .to_string(),
        );
    } else {
        for agent in &detected_agents {
            let badge = if agent.error.is_some() {
                "ERR"
            } else if agent.registered {
                "MCP OK"
            } else {
                "UNREGISTERED"
            };
            let detail = if let Some(err) = agent.error.as_deref() {
                format!("error: {err}")
            } else if agent.registered {
                format!(
                    "mode={} ({})",
                    agent.mode.as_deref().unwrap_or("full"),
                    agent.config_path
                )
            } else {
                format!("not registered ({})", agent.config_path)
            };
            lines.push(format!(
                "    [{badge}] {} ({}) - {detail}",
                agent.name,
                agent.id.id()
            ));
        }
        if detected_agents.iter().any(|a| !a.registered) {
            lines.push(
                "    Tip: Run `bifrost install-mcp` to register Bifrost MCP into detected local agents."
                    .to_string(),
            );
        }
    }
    lines.push(String::new());
    if report.permissions.computer_use_supported && !report.permissions.computer_use_ready {
        lines.push("  Computer Use: Helper permissions are not ready.".to_string());
    }
    if report.should_prompt_onboarding {
        lines.push(
            "  Tip: Run `bifrost remote setup --open --launch-browser` to grant OS permissions and attach or launch your default browser."
                .to_string(),
        );
    } else if !report.permissions.computer_use_supported || report.permissions.computer_use_ready {
        lines.push("  Status: Ready for Computer Use & Browser Use.".to_string());
    }
    lines.push(String::new());
    lines.join("\n")
}

pub(crate) fn format_startup_automation_hint(
    cfg: &bifrost_automation::config::AutomationConfig,
    perms: &bifrost_automation::permissions::PermissionsReport,
) -> Option<String> {
    if cfg.onboarding.dismissed {
        return None;
    }
    if cfg.computer_use.enabled && perms.computer_use_supported && !perms.computer_use_ready {
        return Some(format!(
            "  Automation: OS permissions incomplete for Remote Computer Use (carrier: {}).\n              Run `bifrost remote setup --open` or open WebUI -> Settings -> Remote Invoke to authorize.",
            perms.carrier.display_name
        ));
    }
    None
}

/// Prints a concise, non-blocking startup readiness hint during `bifrost start`.
/// Honors `BIFROST_DISABLE_AUTOMATION_PROMPT=1` so E2E and CI scripts remain clean.
pub fn print_startup_automation_hint(data_dir: &Path) {
    if std::env::var(DISABLE_AUTOMATION_PROMPT_ENV).as_deref() == Ok("1") {
        return;
    }
    let cfg = bifrost_automation::config::AutomationConfig::load(data_dir).unwrap_or_default();
    if cfg.onboarding.dismissed {
        return;
    }
    let perms = bifrost_automation::permissions::permissions_for_data_dir(data_dir);
    if let Some(hint) = format_startup_automation_hint(&cfg, &perms) {
        let _ = write_stdout_line_ignoring_broken_pipe(&hint);
    }
}
