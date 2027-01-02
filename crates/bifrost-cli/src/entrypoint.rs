use bifrost_command::operation::Operation;
use bifrost_core::{
    init_logging_with_config, init_stderr_logging, install_panic_hook, BifrostError, LogConfig,
    LogGuard, LogOutput,
};
use bifrost_storage::{data_dir, set_data_dir, ConfigManager, DEFAULT_REMOTE_BASE_URL};
use bifrost_tls::init_crypto_provider;
use clap::CommandFactory;
#[cfg(test)]
use clap::Parser;
use clap_complete::generate;
use std::io::IsTerminal;
use std::path::Path;

use crate::cli::{self, CaptureCommands, Cli, Commands, ImportArgs, SyncCommands, TrafficCommands};
use crate::commands::{
    self, check_and_print_update_notice, handle_account_command, handle_admin_command,
    handle_app_command, handle_ca_command_with_port, handle_cli_proxy_command,
    handle_config_command, handle_export_command, handle_group_command, handle_import_command,
    handle_install_skill_with_options, handle_metrics_command, handle_port_command,
    handle_rule_command, handle_rule_command_with_port, handle_script_command_with_port,
    handle_sync_command, handle_system_proxy_command, handle_upgrade, handle_value_command,
    handle_whitelist_command, remote, run_restart, run_search, run_start, run_status,
    run_status_tui, run_stop_on_port, run_traffic_auth_status, run_traffic_clear,
    run_traffic_export, run_traffic_get, run_traffic_list, run_traffic_replay,
    spawn_update_check_notice, OutputFormat, RestartOptions, SearchOptions,
    TrafficAuthStatusOptions, TrafficExportOptions, TrafficGetOptions, TrafficListOptions,
    TrafficReplayOptions,
};
use crate::process::read_runtime_port;

const DEFAULT_PORT: u16 = 9900;

fn is_non_local_device(dev: &str) -> bool {
    let trimmed = dev.trim();
    !trimmed.is_empty() && !trimmed.eq_ignore_ascii_case("local")
}

fn activate_cli_device_or_exit(dev: &str, cli_port: u16) {
    if let Err(err) = commands::client::activate_device_target_with_relay_resolver(dev, || {
        Some(resolve_remote_relay_url(None, cli_port))
    }) {
        eprintln!("Error: {err}");
        std::process::exit(1);
    }
}

fn get_effective_port(cli_port: u16) -> u16 {
    // Client child commands address the selected remote origin through the
    // injected Admin endpoint. Do not consult this machine's runtime file.
    if commands::client::is_active() {
        return cli_port;
    }
    if cli_port != DEFAULT_PORT {
        return cli_port;
    }
    read_runtime_port().unwrap_or(DEFAULT_PORT)
}

fn normalize_relay_url(value: Option<String>) -> Option<String> {
    value.and_then(|url| {
        let trimmed = url.trim();
        (!trimmed.is_empty()).then(|| trimmed.to_string())
    })
}

fn select_remote_relay_url(
    explicit: Option<String>,
    runtime: Option<String>,
    configured: Option<String>,
) -> String {
    normalize_relay_url(explicit)
        .or_else(|| normalize_relay_url(runtime))
        .or_else(|| normalize_relay_url(configured))
        .unwrap_or_else(|| DEFAULT_REMOTE_BASE_URL.to_string())
}

fn read_runtime_relay_url(port: u16) -> Option<String> {
    let client = commands::config::client::ConfigApiClient::new("127.0.0.1", port);
    client
        .get_sync_status()
        .ok()
        .and_then(|status| normalize_relay_url(Some(status.remote_base_url)))
}

fn read_configured_relay_url(data_dir_path: &Path) -> Option<String> {
    let config_path = data_dir_path.join("config.toml");
    if !config_path.exists() {
        return None;
    }

    ConfigManager::new(data_dir_path.to_path_buf())
        .ok()
        .and_then(|manager| manager.try_config())
        .and_then(|config| normalize_relay_url(Some(config.sync.remote_base_url)))
}

fn resolve_remote_relay_url_with(
    explicit: Option<String>,
    read_runtime: impl FnOnce() -> Option<String>,
    read_configured: impl FnOnce() -> Option<String>,
) -> String {
    if let Some(explicit) = normalize_relay_url(explicit) {
        return explicit;
    }
    if let Some(runtime) = normalize_relay_url(read_runtime()) {
        return runtime;
    }
    select_remote_relay_url(None, None, read_configured())
}

fn resolve_remote_relay_url(explicit: Option<String>, cli_port: u16) -> String {
    resolve_remote_relay_url_with(
        explicit,
        || {
            let effective_port = get_effective_port(cli_port);
            read_runtime_relay_url(effective_port)
        },
        || read_configured_relay_url(&data_dir()),
    )
}

fn resolve_local_first_relay_url() -> String {
    let configured = read_configured_relay_url(&data_dir());
    select_remote_relay_url(None, None, configured)
}

fn resolve_top_level_automation_relay_url(
    remote: bool,
    target: Option<&str>,
    cli_port: u16,
) -> String {
    if remote || target.is_some() {
        resolve_remote_relay_url(None, cli_port)
    } else {
        resolve_local_first_relay_url()
    }
}

fn dispatch_top_level_automation_command(
    command: Commands,
    cli_port: u16,
    cli_device: Option<String>,
) -> Result<(), BifrostError> {
    match command {
        Commands::InstallMcp(args) => commands::remote_automation::handle_install_mcp(&args),
        Commands::Browser(mut args) => {
            if args.target.is_none() {
                args.target = cli_device;
            }
            let relay_url = resolve_top_level_automation_relay_url(
                args.remote,
                args.target.as_deref(),
                cli_port,
            );
            commands::remote_automation::handle_top_level_browser(*args, relay_url)
        }
        Commands::Computer(mut args) => {
            if args.target.is_none() {
                args.target = cli_device;
            }
            let relay_url = resolve_top_level_automation_relay_url(
                args.remote,
                args.target.as_deref(),
                cli_port,
            );
            commands::remote_automation::handle_top_level_computer(*args, relay_url)
        }
        Commands::Repl(mut args) => {
            if args.target.is_none() {
                args.target = cli_device;
            }
            let relay_url = resolve_top_level_automation_relay_url(
                args.remote,
                args.target.as_deref(),
                cli_port,
            );
            commands::remote_automation::handle_top_level_repl(*args, relay_url)
        }
        Commands::Mcp(mut args) => {
            if args.target.is_none() {
                args.target = cli_device;
            }
            let relay_url = resolve_top_level_automation_relay_url(
                args.remote,
                args.target.as_deref(),
                cli_port,
            );
            commands::remote_automation::handle_top_level_mcp((*args).into(), relay_url)
        }
        _ => Err(BifrostError::Config(
            "expected top-level automation command".to_string(),
        )),
    }
}

fn should_run_update_notice(stdout_is_terminal: bool, command: Option<&Commands>) -> bool {
    if !stdout_is_terminal && std::env::var_os("BIFROST_FORCE_UPDATE_CHECK").is_none() {
        return false;
    }

    !matches!(
        command,
        Some(Commands::VersionCheck)
            | Some(Commands::Vpn { .. })
            | Some(Commands::Client(_))
            | Some(Commands::Upgrade { .. })
            | Some(Commands::App { .. })
            | Some(Commands::SelfUpdate { .. })
            | Some(Commands::WindowsUpgradeHandoff { .. })
            | Some(Commands::Devtools(_))
            | Some(Commands::Breakpoint(_))
            | Some(Commands::Replay(_))
            | Some(Commands::Workers(_))
            | Some(Commands::Notify(_))
            | Some(Commands::Diagnostics(_))
            | Some(Commands::Plugin(_))
            | Some(Commands::Mcp(_))
            | Some(Commands::Browser(_))
            | Some(Commands::Computer(_))
            | Some(Commands::Repl(_))
            | Some(Commands::Remote {
                action: cli::RemoteCommands::Automation(
                    cli::RemoteAutomationCommands::Mcp(_)
                        | cli::RemoteAutomationCommands::BrowserHost(_)
                ),
                ..
            })
    ) && !matches!(command, Some(Commands::InstallMcp(args)) if args.json)
}

fn handle_windows_upgrade_handoff_command(command: Commands) -> Result<(), BifrostError> {
    let Commands::WindowsUpgradeHandoff {
        parent_pid,
        pending_path,
        target_path,
        target_version,
        restart_arg,
        deferred_status_path,
        handoff_ready_path,
    } = command
    else {
        return Err(BifrostError::Config(
            "expected Windows upgrade handoff command".to_string(),
        ));
    };
    commands::handle_windows_upgrade_handoff(
        parent_pid,
        pending_path,
        target_path,
        target_version,
        restart_arg,
        deferred_status_path,
        handoff_ready_path,
    )
}

fn command_uses_stdout_protocol(command: Option<&Commands>) -> bool {
    matches!(
        command,
        Some(Commands::Agent {
            action: cli::AgentCommands::ExternalRunnerWorker,
        }) | Some(Commands::AuxiliaryWorker { .. })
            | Some(Commands::Plugin(_))
            | Some(Commands::Mcp(_))
            | Some(Commands::Remote {
                action: cli::RemoteCommands::Automation(
                    cli::RemoteAutomationCommands::Mcp(_)
                        | cli::RemoteAutomationCommands::BrowserHost(_)
                ),
                ..
            })
    )
}

fn command_needs_console_logs(command: Option<&Commands>) -> bool {
    #[cfg(target_os = "macos")]
    {
        matches!(
            command,
            Some(Commands::SystemProxy {
                action: cli::SystemProxyCommands::CleanupDaemon { .. },
            })
        )
    }

    #[cfg(not(target_os = "macos"))]
    {
        let _ = command;
        false
    }
}

fn allows_stderr_logging_fallback(cli: &Cli) -> bool {
    cli.log_output.is_none() && cli.log_dir.is_none()
}

fn effective_log_level(log_level: Option<&str>) -> &str {
    log_level.unwrap_or("info")
}

fn fallback_stderr_log_level(log_level: Option<&str>) -> &str {
    log_level.unwrap_or("warn")
}

fn init_cli_logging(cli: &Cli) -> bifrost_core::Result<LogGuard> {
    let log_dir = cli
        .log_dir
        .clone()
        .unwrap_or_else(|| data_dir().join("logs"));

    let log_outputs = effective_log_outputs(cli);

    let log_config = LogConfig::new(
        effective_log_level(cli.log_level.as_deref()).to_string(),
        log_dir,
    )
    .with_outputs(log_outputs)
    .with_retention_days(cli.log_retention_days);

    let log_dir_display = log_config.log_dir.display().to_string();
    match init_logging_with_config(&log_config) {
        Ok(guard) => {
            let msg = format!(
                "logging initialized (log_dir={log_dir_display}, outputs={:?})",
                log_config.outputs
            );
            tracing::info!(target: "bifrost_cli::logging", "{msg}");
            Ok(guard)
        }
        Err(file_error) if allows_stderr_logging_fallback(cli) => {
            let guard = init_stderr_logging(fallback_stderr_log_level(cli.log_level.as_deref()))?;
            let msg = format!(
                "default log directory unavailable; logging initialized on stderr (log_dir={log_dir_display}, error={file_error})"
            );
            tracing::info!(target: "bifrost_cli::logging", "{msg}");
            Ok(guard)
        }
        Err(error) => Err(error),
    }
}

fn effective_log_outputs(cli: &Cli) -> Vec<LogOutput> {
    if command_uses_stdout_protocol(cli.command.as_ref()) {
        vec![LogOutput::File]
    } else if command_needs_console_logs(cli.command.as_ref()) {
        vec![LogOutput::Console, LogOutput::File]
    } else {
        LogOutput::parse(cli.log_output.as_deref().unwrap_or("file"))
    }
}

pub fn run_cli_main() {
    if std::env::args_os().nth(1).as_deref()
        == Some(std::ffi::OsStr::new(bifrost_sandbox::pool::WORKER_ARG))
    {
        crate::operation::guard_helper(Operation::Script);
        init_crypto_provider();
        let result = match std::env::args_os()
            .nth(2)
            .and_then(|v| v.into_string().ok())
            .as_deref()
        {
            Some("script") => bifrost_script::run_script_worker(),
            Some("repl") => bifrost_automation::repl::run_repl_worker(),
            Some("probe") => bifrost_sandbox::os_sandbox::probe::run_probe_worker(),
            _ => Err(std::io::Error::other("invalid sandbox worker")),
        };
        if result.is_err() {
            std::process::exit(1);
        }
        return;
    }
    if let Err(e) = bifrost_sandbox::pool::configure_current() {
        eprintln!("Invalid sandbox configuration: {e}");
        std::process::exit(2);
    }
    run_cli_main_with_parser(|| {
        crate::operation::parse(std::env::args_os(), &[]).unwrap_or_else(|e| e.exit())
    });
}

fn sync_admin_runtime_version() {
    bifrost_admin::set_runtime_version(env!("CARGO_PKG_VERSION"));
}

pub(crate) fn run_cli_main_with_parser(parse_cli: impl FnOnce() -> (Cli, Operation)) {
    sync_admin_runtime_version();

    let mut args = std::env::args_os();
    let bin = args.next().unwrap_or_default();
    let first = args.next();
    let name = first.as_ref().and_then(|v| v.to_str());
    #[cfg(target_os = "macos")]
    if matches!(
        name,
        Some("__bifrost_proxy_snapshot" | "__bifrost_restore_dormant_proxy")
    ) {
        crate::operation::guard_helper(Operation::Proxy);
        if bifrost_core::system_proxy::run_macos_proxy_restore_helper() {
            return;
        }
    }

    // If invoked as the hidden tray subcommand (`bifrost __tray ...`), run the
    // tray helper in this process and never return. Must run before clap
    // parsing and logging init (the tray installs its own tracing subscriber).
    commands::tray::run_if_tray_process();
    if name == Some(commands::remote_automation::CUA_HELPER_SUBCOMMAND)
        || Path::new(&bin).file_name().and_then(|v| v.to_str())
            == Some(commands::remote_automation::CUA_HELPER_BIN_NAME)
    {
        crate::operation::guard_helper(Operation::RemoteExec);
        commands::remote_automation::run_if_cua_helper_process();
    }

    install_panic_hook();
    init_crypto_provider();
    bifrost_admin::vpn_client::register(|request| bifrost_vpn::toolbox(data_dir(), request));
    if name == Some(bifrost_automation::local_host::LOCAL_AUTOMATION_HOST_SUBCOMMAND) {
        crate::operation::guard_helper(Operation::RemoteExec);
        commands::remote_automation::run_if_local_automation_host_process();
    }

    let (cli, op) = parse_cli();
    // Never let stdio or a delegated operation discover the runtime port,
    // activate a Client target, initialize file logging or check for updates.
    let direct = crate::operation::caller() == bifrost_command::operation::Caller::Direct;
    let early = match cli.command {
        Some(Commands::Mcp(args)) => {
            commands::remote_automation::handle_top_level_mcp((*args).into(), String::new())
        }
        Some(Commands::Remote {
            action: cli::RemoteCommands::Automation(cli::RemoteAutomationCommands::Mcp(args)),
            ..
        }) => commands::remote_automation::handle_top_level_mcp(*args, String::new()),
        Some(Commands::Plugin(args)) if !direct => commands::plugin::handle(*args, cli.port),
        Some(Commands::Im { args }) if !direct => {
            commands::handle_im_command("127.0.0.1", cli.port, &args)
        }
        Some(Commands::Agent {
            action: action @ (cli::AgentCommands::Mailbox { .. } | cli::AgentCommands::Report(_)),
        }) if !direct => {
            commands::agent::handle_agent_command("127.0.0.1", get_effective_port(cli.port), action)
                .map_err(|_| BifrostError::Config("delegated mailbox operation failed".into()))
        }
        _ => return dispatch_authorized(cli, direct, op),
    };
    if let Err(e) = early {
        eprintln!("Error: {e}");
        std::process::exit(1);
    }
}

fn dispatch_authorized(cli: Cli, direct: bool, op: Operation) {
    // The IM gateway may live in the host's dedicated auxiliary process.
    // Only install the pure parser here. It grants no authority to the worker.
    if direct
        || matches!(&cli.command,Some(Commands::AuxiliaryWorker {kind,..}) if kind=="im_gateway")
    {
        crate::operation::register();
    }

    // Offline verification must not initialize logs/storage or run update checks.
    if let Some(Commands::Rule {
        action: action @ cli::RuleCommands::Verify { .. },
    }) = cli.command.as_ref()
    {
        if let Err(error) = handle_rule_command(action.clone()) {
            eprintln!("Error: {error}");
            std::process::exit(1);
        }
        return;
    }

    // Auxiliary workers must bind their isolated data directory before the
    // logger derives its file path. Applying it later would leak worker logs
    // into the user's default data directory and make isolated test/runtime
    // profiles rotate unrelated logs.
    if let Some(Commands::AuxiliaryWorker {
        data_dir: worker_data_dir,
        ..
    }) = cli.command.as_ref()
    {
        set_data_dir(worker_data_dir.clone());
    }

    let is_detached_daemon_child = commands::is_detached_daemon_child_process();
    let is_daemon_mode = matches!(&cli.command, Some(Commands::Start(args)) if args.daemon)
        && !is_detached_daemon_child;

    let is_client_mode =
        matches!(&cli.command, Some(Commands::Client(_))) || commands::client::is_active();
    // Elevated VPN service operations must never create root-owned log files in
    // the invoking user's directory or depend on a writable proxy log directory.
    let is_vpn = matches!(&cli.command, Some(Commands::Vpn { .. }));
    let _log_guard = if is_daemon_mode || is_client_mode || is_vpn {
        None
    } else {
        match init_cli_logging(&cli) {
            Ok(guard) => Some(guard),
            Err(e) => {
                eprintln!("Failed to initialize logging: {}", e);
                std::process::exit(1);
            }
        }
    };

    if op.audit() {
        tracing::info!(target:"bifrost_cli::operation", operation=op.id(), risk=?op.risk(), outcome="authorized");
    }
    if should_run_update_notice(std::io::stdout().is_terminal(), cli.command.as_ref()) {
        match &cli.command {
            Some(Commands::Start(args)) if !args.daemon => spawn_update_check_notice(),
            Some(Commands::Start(_)) => {}
            _ => check_and_print_update_notice(),
        }
    }

    let cli_device = cli.device.clone();
    if let Some(ref dev) = cli_device {
        let is_own_device_transport = matches!(
            cli.command,
            Some(
                Commands::Browser(_)
                    | Commands::Computer(_)
                    | Commands::Repl(_)
                    | Commands::Mcp(_)
                    | Commands::Remote { .. }
                    | Commands::Client(_)
            )
        );
        if !is_own_device_transport {
            if is_non_local_device(dev) {
                match cli.command.as_ref() {
                    Some(cmd) => {
                        if let Err(err) = commands::client::validate_client_command(cmd) {
                            eprintln!("Error: {err}");
                            std::process::exit(1);
                        }
                    }
                    None => {
                        eprintln!("Error: command is not supported with remote --device: service lifecycle commands require local access");
                        std::process::exit(1);
                    }
                }
            }
            activate_cli_device_or_exit(dev, cli.port);
        }
    }

    let result = match cli.command {
        Some(Commands::Client(invocation)) => commands::handle_client(invocation),
        Some(Commands::AuxiliaryWorker {
            kind,
            data_dir: _,
            admin_host,
            admin_port,
        }) => {
            crate::process::owner::stdio(&format!("Bifrost Worker {kind}"));
            bifrost_admin::worker_runtime::run_auxiliary_worker(&kind, &admin_host, admin_port)
                .map_err(BifrostError::Config)
        }
        Some(Commands::AppIconWorker { path, output }) => {
            bifrost_admin::run_app_icon_worker(&path, &output).map_err(BifrostError::Config)
        }
        Some(Commands::Start(start_args)) => {
            let cli::StartCommandArgs {
                ref listeners,
                port,
                host,
                socks5_port,
                daemon,
                skip_cert_check,
                ref access_mode,
                ref whitelist,
                allow_lan,
                ref proxy_user,
                intercept,
                no_intercept,
                ref intercept_exclude,
                ref intercept_include,
                ref app_intercept_exclude,
                ref app_intercept_include,
                unsafe_ssl,
                super_performance_mode,
                process_attribution,
                enable_badge_injection,
                disable_badge_injection,
                no_disconnect_on_config_change,
                ref rules,
                ref rules_file,
                system_proxy,
                no_system_proxy,
                ref proxy_bypass,
                cli_proxy,
                ref cli_proxy_no_proxy,
                yes,
                #[cfg(not(target_os = "linux"))]
                no_tray,
            } = *start_args;
            let effective_port = port.unwrap_or(cli.port);
            let effective_host = host.clone().unwrap_or_else(|| {
                if listeners.enabled() && cli.host == "0.0.0.0" {
                    "127.0.0.1".into()
                } else {
                    cli.host.clone()
                }
            });
            let effective_socks5_port = socks5_port.or(cli.socks5_port);
            #[cfg(not(target_os = "linux"))]
            let no_tray_flag = no_tray;
            #[cfg(target_os = "linux")]
            let no_tray_flag = true;
            let daemon_flag = daemon && !is_detached_daemon_child;
            run_start(
                effective_port,
                effective_host,
                effective_socks5_port,
                effective_log_level(cli.log_level.as_deref()),
                daemon_flag,
                cli.log_dir
                    .clone()
                    .unwrap_or_else(|| data_dir().join("logs")),
                cli.log_retention_days,
                skip_cert_check,
                access_mode.clone(),
                whitelist.clone(),
                allow_lan,
                proxy_user.clone(),
                intercept,
                no_intercept,
                intercept_exclude.clone(),
                intercept_include.clone(),
                app_intercept_exclude.clone(),
                app_intercept_include.clone(),
                unsafe_ssl,
                super_performance_mode,
                process_attribution,
                enable_badge_injection,
                disable_badge_injection,
                no_disconnect_on_config_change,
                rules.clone(),
                rules_file.clone(),
                system_proxy,
                no_system_proxy,
                proxy_bypass.clone(),
                cli_proxy,
                cli_proxy_no_proxy.clone(),
                yes,
                no_tray_flag,
                listeners.clone(),
            )
        }
        Some(Commands::Stop) => run_stop_on_port(cli.port),
        Some(Commands::Restart {
            port,
            host,
            log_level,
            force,
        }) => run_restart(RestartOptions {
            port: port.or((cli.port != 9900).then_some(cli.port)),
            host,
            log_level,
            force,
        }),
        Some(Commands::Status { tui, format }) => {
            if tui {
                if commands::client::is_active() {
                    Err(BifrostError::Config(
                        "status --tui is not supported in Client mode yet".to_string(),
                    ))
                } else {
                    run_status_tui()
                }
            } else {
                run_status(format, cli.port)
            }
        }
        Some(Commands::Rule { action }) => {
            handle_rule_command_with_port(action, get_effective_port(cli.port))
        }
        Some(Commands::Group { action }) => handle_group_command(action),
        Some(Commands::Port { action }) => handle_port_command(action),
        Some(Commands::Vpn { action, system }) => {
            let dir = data_dir();
            let _vpn_cm = dir
                .join("config.toml")
                .exists()
                .then(|| bifrost_storage::ConfigManager::new(dir.clone()).ok())
                .flatten()
                .map(std::sync::Arc::new);
            if let Some(cm) = &_vpn_cm {
                bifrost_proxy::vpn_egress::register_config_manager(cm);
            }
            bifrost_vpn::run_scoped(action, dir, system)
                .map_err(|err| BifrostError::Config(format!("Private VPN: {err}")))
        }
        Some(Commands::Device { action }) => {
            commands::device::run(action, get_effective_port(cli.port))
        }
        Some(Commands::Policy { action }) => {
            commands::policy::run(action, get_effective_port(cli.port))
        }
        Some(Commands::Ca { action }) => {
            handle_ca_command_with_port(action, get_effective_port(cli.port))
        }
        Some(Commands::CliProxy { action }) => {
            handle_cli_proxy_command(action, get_effective_port(cli.port))
        }
        Some(Commands::Whitelist { action }) => handle_whitelist_command(action),
        Some(Commands::Account { action }) => {
            handle_account_command(action, "127.0.0.1", get_effective_port(cli.port))
        }
        Some(Commands::SystemProxy { ref action }) => {
            handle_system_proxy_command(&cli, action.clone())
        }
        Some(Commands::Value { action }) => handle_value_command(action),
        Some(Commands::Admin { action }) => handle_admin_command(action),
        Some(Commands::KeepAwake { action }) => {
            commands::keepawake::handle_local(action, get_effective_port(cli.port))
        }
        Some(Commands::Im { args }) => {
            commands::handle_im_command("127.0.0.1", get_effective_port(cli.port), &args)
        }
        Some(Commands::Agent { action }) => {
            commands::agent::handle_agent_command("127.0.0.1", get_effective_port(cli.port), action)
        }
        Some(Commands::Plugin(args)) => {
            commands::plugin::handle(*args, get_effective_port(cli.port))
        }
        Some(Commands::Script { action }) => {
            handle_script_command_with_port(action, get_effective_port(cli.port))
        }
        Some(Commands::Upgrade { yes, local_assets }) => handle_upgrade(yes, local_assets),
        Some(Commands::App { action }) => handle_app_command(action),
        Some(command @ Commands::SelfUpdate { .. }) => {
            commands::handle_upgrade_background_command(command)
        }
        Some(command @ Commands::WindowsUpgradeHandoff { .. }) => {
            handle_windows_upgrade_handoff_command(command)
        }
        Some(Commands::InstallSkill {
            tool,
            dir,
            cwd,
            with_mcp,
            yes,
        }) => handle_install_skill_with_options(tool, dir, cwd, yes, with_mcp),
        Some(
            command @ (Commands::InstallMcp(_)
            | Commands::Browser(_)
            | Commands::Computer(_)
            | Commands::Repl(_)
            | Commands::Mcp(_)),
        ) => dispatch_top_level_automation_command(command, cli.port, cli_device),
        Some(Commands::Config { action }) => {
            handle_config_command(action, "127.0.0.1", get_effective_port(cli.port))
        }
        Some(Commands::Search(search_args)) => {
            let cli::SearchCommandArgs {
                keyword,
                interactive,
                limit,
                format,
                url,
                headers,
                body,
                req_header,
                res_header,
                req_body,
                res_body,
                status,
                method,
                host,
                path,
                protocol,
                content_type,
                domain,
                listener_port,
                no_color,
                max_scan,
                max_results,
                req_json,
                res_json,
                req_header_eq,
                res_header_eq,
                since,
                until,
                latest,
                include,
                max_body,
            } = *search_args;
            let is_interactive = interactive
                || (keyword.is_none() && std::io::stdin().is_terminal() && format == "table");
            let (inc_req_body, inc_res_body, inc_req_hdr, inc_res_hdr) =
                commands::parse_include_tokens(&include);
            let options = SearchOptions {
                keyword: keyword.unwrap_or_default(),
                port: get_effective_port(cli.port),
                limit,
                format: format.parse().unwrap_or(OutputFormat::Table),
                interactive: is_interactive,
                scope_url: url,
                scope_headers: headers,
                scope_body: body,
                scope_request_headers: req_header,
                scope_response_headers: res_header,
                scope_request_body: req_body,
                scope_response_body: res_body,
                filter_status: status,
                filter_method: method,
                filter_protocol: protocol,
                filter_content_type: content_type,
                filter_domain: domain,
                filter_host: host,
                filter_path: path,
                filter_listener_port: listener_port,
                no_color,
                max_scan,
                max_results,
                req_json,
                res_json,
                req_header_eq,
                res_header_eq,
                since,
                until,
                latest,
                include_request_body: inc_req_body,
                include_response_body: inc_res_body,
                include_request_headers: inc_req_hdr,
                include_response_headers: inc_res_hdr,
                max_body,
            };
            let exit_code = run_search(options);
            std::process::exit(exit_code);
        }
        Some(Commands::Completions { shell }) => {
            let mut cmd = Cli::command();
            generate(shell, &mut cmd, "bifrost", &mut std::io::stdout());
            Ok(())
        }
        Some(Commands::Metrics { action }) => {
            handle_metrics_command(action, "127.0.0.1", get_effective_port(cli.port))
        }
        Some(Commands::Login { token, url }) => handle_sync_command(
            SyncCommands::Login { token, url },
            "127.0.0.1",
            get_effective_port(cli.port),
        ),
        Some(Commands::Sync { action }) => {
            handle_sync_command(action, "127.0.0.1", get_effective_port(cli.port))
        }
        Some(Commands::Import { file, detect_only }) => {
            let args = ImportArgs { file, detect_only };
            handle_import_command(args, "127.0.0.1", get_effective_port(cli.port))
        }
        Some(Commands::Export { action }) => {
            handle_export_command(action, "127.0.0.1", get_effective_port(cli.port))
        }
        Some(Commands::VersionCheck) => {
            commands::handle_version_check("127.0.0.1", get_effective_port(cli.port))
        }
        Some(Commands::Setting { action }) => match action {
            cli::SettingCommands::Shell { action } => {
                commands::handle_remote_shell_command(*action)
            }
            cli::SettingCommands::SshKey { action } => commands::handle_remote_ssh_key_command(
                *action,
                "127.0.0.1",
                get_effective_port(cli.port),
            ),
            cli::SettingCommands::Grant { action } => commands::handle_remote_grant_command(
                *action,
                "127.0.0.1",
                get_effective_port(cli.port),
            ),
        },
        Some(Commands::Remote {
            action,
            relay_url,
            client_id,
            allow_insecure_http,
        }) => {
            let relay_url = resolve_remote_relay_url(relay_url, cli.port);
            let client_id = client_id.or(cli_device).or_else(|| {
                std::env::var("BIFROST_REMOTE_CLIENT_ID")
                    .ok()
                    .map(|value| value.trim().to_string())
                    .filter(|value| !value.is_empty())
            });
            remote::handle_remote_command(remote::RemoteOptions {
                relay_url,
                client_id,
                allow_insecure_http,
                action,
            })
        }
        Some(Commands::Capture { action }) => match action {
            CaptureCommands::Wait {
                host,
                method,
                path,
                timeout,
                open,
                format,
            } => {
                let timeout_dur = match commands::parse_duration(&timeout) {
                    Ok(d) => d,
                    Err(e) => {
                        eprintln!("error: {e}");
                        std::process::exit(2);
                    }
                };
                let fmt = match commands::CaptureOutputFormat::parse(&format) {
                    Ok(f) => f,
                    Err(e) => {
                        eprintln!("error: {e}");
                        std::process::exit(2);
                    }
                };
                let options = commands::CaptureWaitOptions {
                    host,
                    method,
                    path,
                    timeout: timeout_dur,
                    open,
                    format: fmt,
                    port: get_effective_port(cli.port),
                };
                let exit_code = commands::run_capture_wait(options);
                std::process::exit(exit_code);
            }
        },
        Some(Commands::Devtools(invocation)) => {
            if let Some(dev) = invocation.global.device.as_deref() {
                activate_cli_device_or_exit(dev, cli.port);
            }
            let exit_code =
                commands::handle_devtools_command(get_effective_port(cli.port), *invocation);
            std::process::exit(exit_code);
        }
        Some(Commands::Breakpoint(invocation)) => {
            if let Some(dev) = invocation.common.device.as_deref() {
                activate_cli_device_or_exit(dev, cli.port);
            }
            let exit_code =
                commands::handle_breakpoint_command(get_effective_port(cli.port), *invocation);
            std::process::exit(exit_code);
        }
        Some(Commands::Replay(invocation)) => {
            if let Some(dev) = invocation.common.device.as_deref() {
                activate_cli_device_or_exit(dev, cli.port);
            }
            let exit_code =
                commands::handle_replay_command(get_effective_port(cli.port), *invocation);
            std::process::exit(exit_code);
        }
        Some(Commands::Workers(invocation)) => {
            if let Some(dev) = invocation.common.device.as_deref() {
                activate_cli_device_or_exit(dev, cli.port);
            }
            let exit_code =
                commands::handle_workers_command(get_effective_port(cli.port), *invocation);
            std::process::exit(exit_code);
        }
        Some(Commands::Notify(invocation)) => {
            if let Some(dev) = invocation.common.device.as_deref() {
                activate_cli_device_or_exit(dev, cli.port);
            }
            let exit_code =
                commands::handle_notify_command(get_effective_port(cli.port), *invocation);
            std::process::exit(exit_code);
        }
        Some(Commands::Diagnostics(invocation)) => {
            if let Some(dev) = invocation.common.device.as_deref() {
                activate_cli_device_or_exit(dev, cli.port);
            }
            let exit_code =
                commands::handle_diagnostics_command(get_effective_port(cli.port), *invocation);
            std::process::exit(exit_code);
        }
        Some(Commands::Traffic { action }) => match *action {
            TrafficCommands::List {
                port,
                limit,
                cursor,
                direction,
                method,
                status,
                status_min,
                status_max,
                protocol,
                host,
                url,
                path,
                content_type,
                client_ip,
                client_app,
                listener_port,
                has_rule_hit,
                is_websocket,
                is_sse,
                is_tunnel,
                format,
                no_color,
            } => {
                let options = TrafficListOptions {
                    port: port.unwrap_or_else(|| get_effective_port(cli.port)),
                    limit,
                    cursor,
                    direction,
                    method,
                    status,
                    status_min,
                    status_max,
                    protocol,
                    host,
                    url,
                    path,
                    content_type,
                    client_ip,
                    client_app,
                    listener_port,
                    has_rule_hit,
                    is_websocket,
                    is_sse,
                    is_tunnel,
                    format: format.parse().unwrap_or(OutputFormat::Table),
                    no_color,
                };
                run_traffic_list(options)
            }
            TrafficCommands::Get {
                port,
                id,
                ids,
                request_body,
                response_body,
                max_body,
                format,
            } => {
                let effective_format = format.unwrap_or_else(|| {
                    if ids.is_empty() {
                        "json-pretty"
                    } else {
                        "ndjson"
                    }
                    .to_string()
                });
                let options = TrafficGetOptions {
                    port: port.unwrap_or_else(|| get_effective_port(cli.port)),
                    id,
                    ids,
                    request_body,
                    response_body,
                    max_body,
                    format: effective_format.parse().unwrap_or(OutputFormat::JsonPretty),
                };
                run_traffic_get(options)
            }
            TrafficCommands::Search {
                keyword,
                interactive,
                limit,
                format,
                url,
                headers,
                body,
                req_header,
                res_header,
                req_body,
                res_body,
                status,
                method,
                host,
                path,
                protocol,
                content_type,
                domain,
                listener_port,
                no_color,
                max_scan,
                max_results,
                req_json,
                res_json,
                req_header_eq,
                res_header_eq,
                since,
                until,
                latest,
                include,
                max_body,
            } => {
                let is_interactive = interactive
                    || (keyword.is_none() && std::io::stdin().is_terminal() && format == "table");
                let (inc_req_body, inc_res_body, inc_req_hdr, inc_res_hdr) =
                    commands::parse_include_tokens(&include);
                let options = SearchOptions {
                    keyword: keyword.unwrap_or_default(),
                    port: get_effective_port(cli.port),
                    limit,
                    format: format.parse().unwrap_or(OutputFormat::Table),
                    interactive: is_interactive,
                    scope_url: url,
                    scope_headers: headers,
                    scope_body: body,
                    scope_request_headers: req_header,
                    scope_response_headers: res_header,
                    scope_request_body: req_body,
                    scope_response_body: res_body,
                    filter_status: status,
                    filter_method: method,
                    filter_protocol: protocol,
                    filter_content_type: content_type,
                    filter_domain: domain,
                    filter_host: host,
                    filter_path: path,
                    filter_listener_port: listener_port,
                    no_color,
                    max_scan,
                    max_results,
                    req_json,
                    res_json,
                    req_header_eq,
                    res_header_eq,
                    since,
                    until,
                    latest,
                    include_request_body: inc_req_body,
                    include_response_body: inc_res_body,
                    include_request_headers: inc_req_hdr,
                    include_response_headers: inc_res_hdr,
                    max_body,
                };
                let exit_code = run_search(options);
                std::process::exit(exit_code);
            }
            TrafficCommands::Clear { ids, yes } => {
                run_traffic_clear(get_effective_port(cli.port), ids, yes)
            }
            TrafficCommands::AuthStatus { port, id, format } => {
                let options = TrafficAuthStatusOptions {
                    port: port.unwrap_or_else(|| get_effective_port(cli.port)),
                    id,
                    format: format.parse().unwrap_or(OutputFormat::Compact),
                };
                run_traffic_auth_status(options)
            }
            TrafficCommands::Export {
                port,
                id,
                as_format,
                output,
            } => {
                let options = TrafficExportOptions {
                    port: port.unwrap_or_else(|| get_effective_port(cli.port)),
                    id,
                    as_format,
                    output,
                };
                run_traffic_export(options)
            }
            TrafficCommands::Frames {
                port,
                id,
                frame_id,
                after,
                limit,
                direction,
                opcode,
                max_bytes,
                format,
                json,
            } => {
                let eff_fmt = commands::agent_cli_http::effective_format(format, json);
                let exit_code = commands::handle_traffic_frames(commands::TrafficFramesOptions {
                    port: port.unwrap_or_else(|| get_effective_port(cli.port)),
                    id,
                    frame_id,
                    after,
                    limit,
                    direction,
                    opcode,
                    max_bytes,
                    format: eff_fmt,
                });
                std::process::exit(exit_code);
            }
            TrafficCommands::Replay {
                port,
                id,
                patch,
                patch_json,
                refresh_auth,
                timeout,
                format,
            } => {
                let options = TrafficReplayOptions {
                    port: port.unwrap_or_else(|| get_effective_port(cli.port)),
                    id,
                    patch,
                    patch_json,
                    refresh_auth,
                    timeout,
                    format: format.parse().unwrap_or(OutputFormat::Table),
                };
                run_traffic_replay(options)
            }
        },
        None => run_start(
            cli.port,
            cli.host.clone(),
            cli.socks5_port,
            effective_log_level(cli.log_level.as_deref()),
            false,
            cli.log_dir
                .clone()
                .unwrap_or_else(|| data_dir().join("logs")),
            cli.log_retention_days,
            false,
            None,
            None,
            false,
            vec![],
            false,
            false,
            None,
            None,
            None,
            None,
            false,
            false,
            None,
            false,
            false,
            false,
            vec![],
            None,
            false,
            false,
            None,
            false,
            None,
            false,
            false,
            Default::default(),
        ),
    };

    if op.audit() {
        tracing::info!(target:"bifrost_cli::operation", operation=op.id(), success=result.is_ok(), outcome="finished");
    }
    if let Err(e) = result {
        if let BifrostError::Config(ref raw) = e {
            if let Some(structured) =
                bifrost_automation::error::StructuredAutomationError::from_json_str(raw)
            {
                eprintln!("{raw}");
                std::process::exit(structured.exit_code());
            }
        }
        eprintln!("Error: {}", e);
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::{RemoteCommands, RemoteConnCommands};
    use bifrost_storage::UnifiedConfig;
    use tempfile::TempDir;

    fn lock_update_notice_env() -> tokio::sync::MutexGuard<'static, ()> {
        // These tests read and mutate process-wide env vars, so serialize with all CLI env tests.
        crate::TEST_ENV_LOCK.blocking_lock()
    }

    #[test]
    fn should_run_update_notice_when_forced_even_without_tty() {
        let _env_lock = lock_update_notice_env();
        let previous = std::env::var_os("BIFROST_FORCE_UPDATE_CHECK");
        unsafe {
            std::env::set_var("BIFROST_FORCE_UPDATE_CHECK", "1");
        }

        let should_run = should_run_update_notice(
            false,
            Some(&Commands::Status {
                tui: false,
                format: cli::StatusFormat::Text,
            }),
        );

        match previous {
            Some(value) => unsafe {
                std::env::set_var("BIFROST_FORCE_UPDATE_CHECK", value);
            },
            None => unsafe {
                std::env::remove_var("BIFROST_FORCE_UPDATE_CHECK");
            },
        }

        assert!(should_run);
    }

    #[test]
    fn normalize_relay_url_trims_and_rejects_empty_values() {
        assert_eq!(normalize_relay_url(None), None);
        assert_eq!(normalize_relay_url(Some("".to_string())), None);
        assert_eq!(normalize_relay_url(Some("   ".to_string())), None);
        assert_eq!(
            normalize_relay_url(Some(" https://relay.example.com/path ".to_string())),
            Some("https://relay.example.com/path".to_string())
        );
    }

    #[test]
    fn select_remote_relay_url_honors_precedence_order() {
        assert_eq!(
            select_remote_relay_url(
                Some("https://cli.example.com".to_string()),
                Some("https://runtime.example.com".to_string()),
                Some("https://config.example.com".to_string()),
            ),
            "https://cli.example.com"
        );

        assert_eq!(
            select_remote_relay_url(
                Some("   ".to_string()),
                Some("https://runtime.example.com".to_string()),
                Some("https://config.example.com".to_string()),
            ),
            "https://runtime.example.com"
        );

        assert_eq!(
            select_remote_relay_url(
                None,
                Some("".to_string()),
                Some("https://config.example.com".to_string()),
            ),
            "https://config.example.com"
        );

        assert_eq!(
            select_remote_relay_url(None, None, None),
            DEFAULT_REMOTE_BASE_URL.as_str()
        );
    }

    #[test]
    fn read_configured_relay_url_uses_sync_remote_base_url_from_config_file() {
        let temp_dir = TempDir::new().unwrap();
        let manager = ConfigManager::new(temp_dir.path().to_path_buf()).unwrap();

        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            manager
                .update_config(|config: &mut UnifiedConfig| {
                    config.sync.remote_base_url = "https://config.example.com".to_string();
                })
                .await
                .unwrap();
        });

        assert_eq!(
            read_configured_relay_url(temp_dir.path()),
            Some("https://config.example.com".to_string())
        );
    }

    #[test]
    fn read_configured_relay_url_treats_empty_config_as_missing() {
        let temp_dir = TempDir::new().unwrap();
        let manager = ConfigManager::new(temp_dir.path().to_path_buf()).unwrap();

        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            manager
                .update_config(|config: &mut UnifiedConfig| {
                    config.sync.remote_base_url = "   ".to_string();
                })
                .await
                .unwrap();
        });

        assert_eq!(read_configured_relay_url(temp_dir.path()), None);
    }

    #[test]
    fn read_configured_relay_url_returns_none_when_config_file_is_missing() {
        let temp_dir = TempDir::new().unwrap();
        assert_eq!(read_configured_relay_url(temp_dir.path()), None);
    }

    #[test]
    fn should_run_update_notice_skips_non_tty_output() {
        let _env_lock = lock_update_notice_env();
        let previous = std::env::var_os("BIFROST_FORCE_UPDATE_CHECK");
        unsafe {
            std::env::remove_var("BIFROST_FORCE_UPDATE_CHECK");
        }

        assert!(!should_run_update_notice(
            false,
            Some(&Commands::Status {
                tui: false,
                format: cli::StatusFormat::Text
            })
        ));

        if let Some(value) = previous {
            unsafe {
                std::env::set_var("BIFROST_FORCE_UPDATE_CHECK", value);
            }
        }
    }

    #[test]
    fn should_run_update_notice_skips_explicit_version_related_commands() {
        assert!(!should_run_update_notice(
            true,
            Some(&Commands::VersionCheck)
        ));
        assert!(!should_run_update_notice(
            true,
            Some(&Commands::Upgrade {
                yes: false,
                local_assets: None,
            })
        ));
        assert!(!should_run_update_notice(
            true,
            Some(&Commands::WindowsUpgradeHandoff {
                parent_pid: 123,
                pending_path: "pending.exe".into(),
                target_path: "bifrost.exe".into(),
                target_version: "0.0.181-alpha.8".to_string(),
                restart_arg: Vec::new(),
                deferred_status_path: None,
                handoff_ready_path: "handoff.ready".into(),
            })
        ));
        assert!(should_run_update_notice(
            true,
            Some(&Commands::Status {
                tui: false,
                format: cli::StatusFormat::Text
            })
        ));
    }

    #[test]
    fn default_logging_allows_stderr_fallback_across_commands_unless_explicitly_configured() {
        for args in [
            vec!["bifrost", "remote", "job", "list"],
            vec!["bifrost", "remote", "mcp"],
            vec!["bifrost", "start"],
            vec!["bifrost", "status"],
            vec!["bifrost", "mcp"],
            vec!["bifrost", "completions", "zsh"],
        ] {
            let cli = Cli::parse_from(args);
            assert!(allows_stderr_logging_fallback(&cli));
            assert_eq!(effective_log_level(cli.log_level.as_deref()), "info");
            assert_eq!(fallback_stderr_log_level(cli.log_level.as_deref()), "warn");
        }
        for args in [
            vec!["bifrost", "--log-output", "file", "remote", "job", "list"],
            vec![
                "bifrost",
                "--log-output",
                "console",
                "remote",
                "job",
                "list",
            ],
            vec!["bifrost", "--log-dir", ".", "remote", "job", "list"],
            vec!["bifrost", "--log-output", "file", "status"],
            vec!["bifrost", "--log-dir", ".", "completions", "zsh"],
        ] {
            assert!(!allows_stderr_logging_fallback(&Cli::parse_from(args)));
        }

        let explicit_level = Cli::parse_from(["bifrost", "--log-level", "debug", "status"]);
        assert_eq!(
            effective_log_level(explicit_level.log_level.as_deref()),
            "debug"
        );
        assert_eq!(
            fallback_stderr_log_level(explicit_level.log_level.as_deref()),
            "debug"
        );
    }

    #[test]
    fn default_log_output_writes_file_only() {
        let cli = Cli::parse_from(["bifrost", "start", "--no-system-proxy"]);

        assert!(cli.log_output.is_none());
        assert_eq!(effective_log_outputs(&cli), vec![LogOutput::File]);
    }

    #[test]
    fn explicit_log_output_can_enable_console() {
        let cli = Cli::parse_from([
            "bifrost",
            "--log-output",
            "console,file",
            "start",
            "--no-system-proxy",
        ]);
        let outputs = effective_log_outputs(&cli);

        assert!(outputs.contains(&LogOutput::Console));
        assert!(outputs.contains(&LogOutput::File));
    }

    #[test]
    fn explicit_console_log_output_keeps_file_logging() {
        let cli = Cli::parse_from([
            "bifrost",
            "--log-output",
            "console",
            "start",
            "--no-system-proxy",
        ]);
        let outputs = effective_log_outputs(&cli);

        assert!(outputs.contains(&LogOutput::Console));
        assert!(outputs.contains(&LogOutput::File));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn launchd_cleanup_daemon_keeps_console_logs_for_standard_paths() {
        let cli = Cli::parse_from([
            "bifrost",
            "system-proxy",
            "cleanup-daemon",
            "--data-dir",
            "/tmp/bifrost-launchd-log-test",
        ]);
        let outputs = effective_log_outputs(&cli);

        assert!(outputs.contains(&LogOutput::Console));
        assert!(outputs.contains(&LogOutput::File));
    }

    #[test]
    fn remote_conn_up_ssh_key_without_value_uses_fixed_env_source() {
        let cli = Cli::parse_from([
            "bifrost",
            "remote",
            "conn",
            "up",
            "--ssh-key",
            "--label",
            "ci-agent",
        ]);

        let Some(Commands::Remote { action, .. }) = cli.command else {
            panic!("expected remote command");
        };
        let RemoteCommands::Conn { action } = action else {
            panic!("expected remote conn command");
        };
        let RemoteConnCommands::Up { ssh_key, label, .. } = action else {
            panic!("expected remote conn up command");
        };

        assert_eq!(ssh_key.as_deref(), Some("env:BIFROST_REMOTE_SSH_KEY"));
        assert_eq!(label.as_deref(), Some("ci-agent"));
    }

    #[test]
    fn mcp_commands_suppress_stdout_logs_and_update_notice() {
        let top_mcp = Cli::parse_from([
            "bifrost",
            "--log-output",
            "console",
            "mcp",
            "--mode",
            "repl",
        ]);
        assert!(command_uses_stdout_protocol(top_mcp.command.as_ref()));
        assert_eq!(effective_log_outputs(&top_mcp), vec![LogOutput::File]);
        assert!(!should_run_update_notice(true, top_mcp.command.as_ref()));

        let remote_mcp = Cli::parse_from(["bifrost", "remote", "mcp", "--mode", "full"]);
        assert!(command_uses_stdout_protocol(remote_mcp.command.as_ref()));
        assert!(!should_run_update_notice(true, remote_mcp.command.as_ref()));

        // JSON-producing automation CLI commands must never pollute stdout with update notices.
        for argv in [
            vec!["bifrost", "install-mcp", "--json"],
            vec!["bifrost", "browser", "status"],
            vec!["bifrost", "computer", "status"],
            vec!["bifrost", "repl", "--docs", "all"],
        ] {
            let parsed = Cli::parse_from(argv);
            assert!(!should_run_update_notice(true, parsed.command.as_ref()));
        }

        assert!(!resolve_top_level_automation_relay_url(false, None, 19999).is_empty());
        assert!(!resolve_top_level_automation_relay_url(true, Some("dev"), 19999).is_empty());

        let fake_home = TempDir::new().unwrap();
        let fake_data = TempDir::new().unwrap();
        let _env_lock = lock_update_notice_env();
        let prev_home = std::env::var_os(bifrost_automation::agent_mcp::AGENT_HOME_DIR_ENV);
        let prev_data = std::env::var_os("BIFROST_DATA_DIR");
        unsafe {
            std::env::set_var(
                bifrost_automation::agent_mcp::AGENT_HOME_DIR_ENV,
                fake_home.path(),
            );
            std::env::set_var("BIFROST_DATA_DIR", fake_data.path());
        }
        for argv in [
            vec!["bifrost", "install-mcp", "--dry-run", "--json"],
            vec!["bifrost", "browser", "status"],
            vec!["bifrost", "computer", "status"],
            vec!["bifrost", "repl", "--docs", "browser"],
        ] {
            let parsed = Cli::parse_from(argv);
            dispatch_top_level_automation_command(parsed.command.unwrap(), 19999, None)
                .expect("top-level automation dispatch should succeed");
        }
        assert!(
            dispatch_top_level_automation_command(Commands::VersionCheck, 19999, None).is_err()
        );
        match prev_home {
            Some(v) => unsafe {
                std::env::set_var(bifrost_automation::agent_mcp::AGENT_HOME_DIR_ENV, v);
            },
            None => unsafe {
                std::env::remove_var(bifrost_automation::agent_mcp::AGENT_HOME_DIR_ENV);
            },
        }
        match prev_data {
            Some(v) => unsafe {
                std::env::set_var("BIFROST_DATA_DIR", v);
            },
            None => unsafe {
                std::env::remove_var("BIFROST_DATA_DIR");
            },
        }
    }

    #[test]
    fn get_effective_port_prefers_cli_port_when_not_default() {
        // When CLI port differs from DEFAULT_PORT, runtime detection is skipped.
        assert_eq!(get_effective_port(DEFAULT_PORT + 1), DEFAULT_PORT + 1);
    }

    #[test]
    fn should_run_update_notice_respects_command_filters() {
        assert!(!should_run_update_notice(
            true,
            Some(&Commands::VersionCheck)
        ));
        assert!(!should_run_update_notice(
            true,
            Some(&Commands::Upgrade {
                yes: false,
                local_assets: None,
            }),
        ));
        assert!(should_run_update_notice(
            true,
            Some(&Commands::Status {
                tui: false,
                format: cli::StatusFormat::Text
            })
        ));
    }

    #[test]
    fn windows_upgrade_handoff_dispatch_rejects_other_commands_and_non_windows_hosts() {
        let unexpected = super::handle_windows_upgrade_handoff_command(Commands::VersionCheck)
            .expect_err("dispatch helper must reject unrelated commands");
        assert!(unexpected
            .to_string()
            .contains("expected Windows upgrade handoff command"));

        #[cfg(not(windows))]
        {
            let error =
                super::handle_windows_upgrade_handoff_command(Commands::WindowsUpgradeHandoff {
                    parent_pid: 123,
                    pending_path: "pending.exe".into(),
                    target_path: "bifrost.exe".into(),
                    target_version: "0.0.181-alpha.8".to_string(),
                    restart_arg: vec!["start".to_string()],
                    deferred_status_path: None,
                    handoff_ready_path: "handoff.ready".into(),
                })
                .expect_err("Windows-only command must fail closed on other hosts");
            assert!(error.to_string().contains("only available on Windows"));
        }
    }

    #[test]
    fn sync_admin_runtime_version_propagates_cli_package_version() {
        super::sync_admin_runtime_version();
        assert_eq!(bifrost_admin::runtime_version(), env!("CARGO_PKG_VERSION"));
    }

    #[test]
    fn resolve_remote_relay_url_short_circuits_runtime_and_config_reads() {
        let mut runtime_calls = 0usize;
        let mut config_calls = 0usize;
        let explicit = super::resolve_remote_relay_url_with(
            Some("  https://relay.explicit.example  ".to_string()),
            || {
                runtime_calls += 1;
                Some("https://relay.runtime.example".to_string())
            },
            || {
                config_calls += 1;
                Some("https://relay.config.example".to_string())
            },
        );
        assert_eq!(explicit, "https://relay.explicit.example");
        assert_eq!(runtime_calls, 0);
        assert_eq!(config_calls, 0);

        let from_runtime = super::resolve_remote_relay_url_with(
            None,
            || {
                runtime_calls += 1;
                Some("https://relay.runtime.example".to_string())
            },
            || {
                config_calls += 1;
                Some("https://relay.config.example".to_string())
            },
        );
        assert_eq!(from_runtime, "https://relay.runtime.example");
        assert_eq!(runtime_calls, 1);
        assert_eq!(config_calls, 0);

        let from_config = super::resolve_remote_relay_url_with(
            Some("   ".to_string()),
            || {
                runtime_calls += 1;
                None
            },
            || {
                config_calls += 1;
                Some("https://relay.config.example".to_string())
            },
        );
        assert_eq!(from_config, "https://relay.config.example");
        assert_eq!(runtime_calls, 2);
        assert_eq!(config_calls, 1);
    }
}
