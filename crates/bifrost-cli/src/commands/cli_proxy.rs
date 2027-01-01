use std::path::{Path, PathBuf};

use bifrost_core::{
    create_combined_ca_bundle, BifrostError, CliProxyEnvironmentConfig, CliProxyEnvironmentManager,
    CliProxyEnvironmentResult, CliProxyShell,
};

use crate::cli::{CliProxyCommands, CliProxyShellArg};
use crate::commands::ca::ensure_ca_exists;
use crate::config::get_bifrost_dir;
use crate::process::{
    inspect_process_identity, is_process_running, read_runtime_info, ProcessIdentityStatus,
};

const DEFAULT_NO_PROXY: &str = "localhost,127.0.0.1,::1";

pub fn handle_cli_proxy_command(
    action: CliProxyCommands,
    effective_port: u16,
) -> bifrost_core::Result<()> {
    match action {
        CliProxyCommands::Enable {
            host,
            port,
            no_proxy,
            shell,
            ca_file,
            ca_dir,
        } => {
            let host = host.unwrap_or_else(|| "127.0.0.1".to_string());
            let port = port.unwrap_or(effective_port);
            let no_proxy = no_proxy.unwrap_or_else(|| DEFAULT_NO_PROXY.to_string());
            let result = enable_cli_proxy_environment(
                shell,
                &host,
                port,
                &no_proxy,
                ca_file.clone(),
                ca_dir.clone(),
            );
            if let Err(error) = &result {
                print_manual_enable_fallback(shell, &host, port, &no_proxy, ca_file, ca_dir, error);
            }
            result
        }
        CliProxyCommands::Disable { shell } => {
            let result = disable_cli_proxy_environment(shell);
            if let Err(error) = &result {
                print_manual_disable_fallback(shell, error);
            }
            result
        }
    }
}

fn enable_cli_proxy_environment(
    shell: Option<CliProxyShellArg>,
    host: &str,
    port: u16,
    no_proxy: &str,
    ca_file: Option<PathBuf>,
    ca_dir: Option<PathBuf>,
) -> bifrost_core::Result<()> {
    let shell = resolve_shell(shell)?;
    let data_dir = get_bifrost_dir()?;
    let cert_dir = data_dir.join("certs");
    let using_default_ca = ca_file.is_none();
    let ca_file = ca_file.unwrap_or_else(|| cert_dir.join("ca.crt"));

    if using_default_ca {
        ensure_ca_exists(&ca_file, &cert_dir.join("ca.key"))?;
    }
    let ca_file = canonical_file(&ca_file, "CA file")?;
    let ca_dir = match ca_dir {
        Some(path) => canonical_directory(&path, "CA directory")?,
        None => ca_file
            .parent()
            .map(Path::to_path_buf)
            .ok_or_else(|| BifrostError::Config("CA file has no parent directory".into()))?,
    };

    let ca_bundle = cert_dir.join("cli-proxy-ca-bundle.pem");
    let native_root_count = create_combined_ca_bundle(&ca_file, &ca_bundle)?;
    let ca_bundle = canonical_file(&ca_bundle, "Combined CA bundle")?;
    let config = CliProxyEnvironmentConfig {
        proxy_url: format_proxy_url(host, port)?,
        no_proxy: no_proxy.to_string(),
        ca_file,
        ca_bundle,
        ca_dir,
    };
    let manager = CliProxyEnvironmentManager::new(shell)?;
    let result = manager.enable(&config)?;
    ensure_lifecycle_helper_for_running_runtime(&data_dir);

    println!("✓ CLI proxy environment enabled for {}", shell.as_str());
    println!("  Proxy: {}", config.proxy_url);
    println!("  No proxy: {}", config.no_proxy);
    println!("  Bifrost CA: {}", config.ca_file.display());
    println!(
        "  Combined CA bundle: {} ({} system roots + Bifrost CA)",
        config.ca_bundle.display(),
        native_root_count
    );
    print_profile_result(&result);
    println!("  Open a new shell or reload the profile above to apply it.");
    Ok(())
}

fn ensure_lifecycle_helper_for_running_runtime(data_dir: &Path) {
    ensure_lifecycle_helper_for_runtime_info(
        data_dir,
        read_runtime_info(),
        bifrost_admin::SystemProxyLifecycleHelperState::ensure_started_for_parent,
    );
}

fn ensure_lifecycle_helper_for_runtime_info<F>(
    data_dir: &Path,
    runtime: Option<crate::process::RuntimeInfo>,
    spawn_helper: F,
) where
    F: FnOnce(&Path, u32, Option<u64>) -> std::io::Result<u32>,
{
    let Some(runtime) = runtime else {
        return;
    };
    if !is_process_running(runtime.pid) || has_live_lifecycle_helper(data_dir, runtime.pid) {
        return;
    }
    if let Err(error) = spawn_helper(data_dir, runtime.pid, runtime.started_at_ms) {
        tracing::warn!(
            error = %error,
            parent_pid = runtime.pid,
            "failed to start lifecycle helper after cli-proxy enable"
        );
    }
}

fn has_live_lifecycle_helper(data_dir: &Path, runtime_pid: u32) -> bool {
    let Ok(Some(owner)) = bifrost_core::read_system_proxy_owner_state(data_dir) else {
        return false;
    };
    if owner.pid != Some(runtime_pid) {
        return false;
    }
    let Some(helper_pid) = owner.helper_pid else {
        return false;
    };
    match inspect_process_identity(helper_pid, owner.helper_started_at_ms) {
        ProcessIdentityStatus::Alive => true,
        ProcessIdentityStatus::Unknown => is_process_running(helper_pid),
        ProcessIdentityStatus::Exited | ProcessIdentityStatus::Reused => false,
    }
}

fn disable_cli_proxy_environment(shell: Option<CliProxyShellArg>) -> bifrost_core::Result<()> {
    let shell = resolve_shell(shell)?;
    let manager = CliProxyEnvironmentManager::new(shell)?;
    let result = manager.disable()?;

    if result.changed_paths.is_empty() {
        println!(
            "✓ CLI proxy environment already disabled for {}",
            shell.as_str()
        );
    } else {
        println!("✓ CLI proxy environment disabled for {}", shell.as_str());
        print_profile_result(&result);
        println!("  Open a new shell or reload the profile above to apply it.");
    }
    Ok(())
}

fn resolve_shell(shell: Option<CliProxyShellArg>) -> bifrost_core::Result<CliProxyShell> {
    match shell {
        Some(CliProxyShellArg::Bash) => Ok(CliProxyShell::Bash),
        Some(CliProxyShellArg::Zsh) => Ok(CliProxyShell::Zsh),
        Some(CliProxyShellArg::Fish) => Ok(CliProxyShell::Fish),
        Some(CliProxyShellArg::PowerShell) => Ok(CliProxyShell::PowerShell),
        None => detect_parent_process_shell()?.map_or_else(CliProxyShell::detect, Ok),
    }
}

fn detect_parent_process_shell() -> bifrost_core::Result<Option<CliProxyShell>> {
    let system = sysinfo::System::new_all().map_err(|e| {
        bifrost_core::BifrostError::Config(format!("Cannot inspect parent process: {e}"))
    })?;
    let mut pid = sysinfo::get_current_pid()
        .ok()
        .and_then(|pid| system.process(pid))
        .and_then(|process| process.parent());

    // The direct parent is normally the current interactive shell. Walk a few wrapper levels as
    // well so `env bifrost ...`, `cargo run ...`, and similar launchers still reach that shell.
    for _ in 0..8 {
        let Some(current_pid) = pid else {
            return Ok(None);
        };
        let Some(process) = system.process(current_pid) else {
            return Ok(None);
        };
        let process_name = process.name().to_string_lossy();
        if let Some(shell) = classify_parent_process_shell(&process_name)? {
            return Ok(Some(shell));
        }
        pid = process.parent();
    }
    Ok(None)
}

fn classify_parent_process_shell(
    process_name: &str,
) -> bifrost_core::Result<Option<CliProxyShell>> {
    if let Some(shell) = shell_from_process_name(process_name) {
        return Ok(Some(shell));
    }
    if is_known_unsupported_shell(process_name) {
        return Err(BifrostError::Config(format!(
            "Current shell {process_name:?} is not supported for automatic profile editing. Use --shell bash|zsh|fish|powershell if one of those profiles is appropriate"
        )));
    }
    Ok(None)
}

fn shell_from_process_name(name: &str) -> Option<CliProxyShell> {
    let file_name = normalized_process_file_name(name);
    match file_name.as_str() {
        "bash" => Some(CliProxyShell::Bash),
        "zsh" => Some(CliProxyShell::Zsh),
        "fish" => Some(CliProxyShell::Fish),
        "powershell" | "pwsh" => Some(CliProxyShell::PowerShell),
        _ => None,
    }
}

fn is_known_unsupported_shell(name: &str) -> bool {
    matches!(
        normalized_process_file_name(name).as_str(),
        "sh" | "dash" | "ksh" | "csh" | "tcsh" | "nu" | "xonsh" | "elvish"
    )
}

fn normalized_process_file_name(name: &str) -> String {
    let normalized = name.replace('\\', "/");
    Path::new(&normalized)
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or(name)
        .trim_end_matches(".exe")
        .to_ascii_lowercase()
}

fn format_proxy_url(host: &str, port: u16) -> bifrost_core::Result<String> {
    let host = host.trim();
    if port == 0
        || host.is_empty()
        || host.contains("//")
        || host.chars().any(|character| character.is_control())
    {
        return Err(BifrostError::Config(format!(
            "Invalid proxy host: {host:?}"
        )));
    }
    let host = if host.contains(':') && !(host.starts_with('[') && host.ends_with(']')) {
        format!("[{host}]")
    } else {
        host.to_string()
    };
    let proxy_url = format!("http://{host}:{port}");
    let parsed = url::Url::parse(&proxy_url).map_err(|_| {
        BifrostError::Config(format!("Invalid proxy host or port: {host:?}:{port}"))
    })?;
    if parsed.host_str().is_none()
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.path() != "/"
        || parsed.query().is_some()
        || parsed.fragment().is_some()
    {
        return Err(BifrostError::Config(format!(
            "Invalid proxy host or port: {host:?}:{port}"
        )));
    }
    Ok(proxy_url)
}

fn canonical_file(path: &Path, label: &str) -> bifrost_core::Result<PathBuf> {
    if !path.is_file() {
        return Err(BifrostError::Config(format!(
            "{label} does not exist or is not a file: {}",
            path.display()
        )));
    }
    std::fs::canonicalize(path).map_err(Into::into)
}

fn canonical_directory(path: &Path, label: &str) -> bifrost_core::Result<PathBuf> {
    if !path.is_dir() {
        return Err(BifrostError::Config(format!(
            "{label} does not exist or is not a directory: {}",
            path.display()
        )));
    }
    std::fs::canonicalize(path).map_err(Into::into)
}

fn print_profile_result(result: &CliProxyEnvironmentResult) {
    if result.changed_paths.is_empty() {
        println!("  Profiles: already up to date");
    } else {
        println!("  Profiles:");
        for path in &result.changed_paths {
            println!("    - {}", path.display());
        }
    }
}

fn print_manual_enable_fallback(
    requested_shell: Option<CliProxyShellArg>,
    host: &str,
    port: u16,
    no_proxy: &str,
    ca_file: Option<PathBuf>,
    ca_dir: Option<PathBuf>,
    error: &BifrostError,
) {
    let data_dir = get_bifrost_dir().unwrap_or_else(|_| PathBuf::from("~/.bifrost"));
    let cert_dir = data_dir.join("certs");
    let ca_file = ca_file.unwrap_or_else(|| cert_dir.join("ca.crt"));
    let intended_bundle = cert_dir.join("cli-proxy-ca-bundle.pem");
    let ca_bundle = intended_bundle.clone();
    let ca_dir =
        ca_dir.unwrap_or_else(|| ca_file.parent().map(Path::to_path_buf).unwrap_or(cert_dir));
    let proxy_url = match format_proxy_url(host, port) {
        Ok(proxy_url) => proxy_url,
        Err(host_error) => {
            eprintln!();
            eprintln!("Automatic CLI proxy environment installation failed: {error}");
            eprintln!("Manual setup cannot be generated safely: {host_error}");
            eprintln!("Fix --host/--port, then retry the command.");
            return;
        }
    };
    let config = CliProxyEnvironmentConfig {
        proxy_url,
        no_proxy: no_proxy.to_string(),
        ca_file: ca_file.clone(),
        ca_bundle: ca_bundle.clone(),
        ca_dir,
    };

    eprintln!();
    eprintln!("Automatic CLI proxy environment installation failed: {error}");
    eprintln!("Manual setup (copy the block for your shell into every profile listed):");
    if !ca_file.is_file() {
        eprintln!("  1. Generate the CA first: bifrost ca generate");
    }
    if !intended_bundle.is_file() {
        eprintln!(
            "  Warning: do not load the block until {} exists. Retry this command after fixing the error so Bifrost can create the combined system+Bifrost CA bundle without replacing system trust.",
            intended_bundle.display()
        );
    }

    for shell in manual_shell_candidates(requested_shell) {
        match CliProxyEnvironmentManager::new(shell) {
            Ok(manager) => {
                eprintln!();
                eprintln!("  {} profiles:", shell.as_str());
                for path in shell.config_paths().unwrap_or_default() {
                    eprintln!("    - {}", path.display());
                }
                eprintln!("  ----- copy below -----");
                match manager.manual_enable_block(&config) {
                    Ok(block) => {
                        eprintln!("{block}");
                        eprintln!("  ----- copy above -----");
                    }
                    Err(render_error) => {
                        eprintln!("  Cannot render a safe block: {render_error}");
                        eprintln!("  Fix the invalid command option or path, then retry.");
                    }
                }
            }
            Err(path_error) => {
                eprintln!(
                    "  {}: could not determine profile paths: {path_error}",
                    shell.as_str()
                );
            }
        }
    }
    eprintln!("  Open a new shell or reload the edited profile afterward.");
}

fn print_manual_disable_fallback(requested_shell: Option<CliProxyShellArg>, error: &BifrostError) {
    let (start_marker, end_marker) = CliProxyEnvironmentManager::environment_markers();
    eprintln!();
    eprintln!("Automatic CLI proxy environment removal failed: {error}");
    eprintln!("Manual removal:");
    eprintln!("  Delete the complete block, including both marker lines:");
    eprintln!("    START: {start_marker}");
    eprintln!("    END:   {end_marker}");
    eprintln!("  Check these profiles:");
    for shell in manual_shell_candidates(requested_shell) {
        match shell.config_paths() {
            Ok(paths) => {
                eprintln!("    {}:", shell.as_str());
                for path in paths {
                    eprintln!("      - {}", path.display());
                }
            }
            Err(path_error) => {
                eprintln!("    {}: {path_error}", shell.as_str());
            }
        }
    }
    eprintln!("  Save the files, then open a new shell or reload the edited profile.");
}

fn manual_shell_candidates(requested_shell: Option<CliProxyShellArg>) -> Vec<CliProxyShell> {
    manual_shell_candidates_from_resolution(resolve_shell(requested_shell))
}

fn manual_shell_candidates_from_resolution(
    resolved_shell: bifrost_core::Result<CliProxyShell>,
) -> Vec<CliProxyShell> {
    if let Ok(shell) = resolved_shell {
        return vec![shell];
    }
    vec![
        CliProxyShell::Bash,
        CliProxyShell::Zsh,
        CliProxyShell::Fish,
        CliProxyShell::PowerShell,
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    struct ScopedEnv {
        key: &'static str,
        previous: Option<std::ffi::OsString>,
    }

    impl ScopedEnv {
        fn set(key: &'static str, value: &Path) -> Self {
            let previous = std::env::var_os(key);
            std::env::set_var(key, value);
            Self { key, previous }
        }
    }

    impl Drop for ScopedEnv {
        fn drop(&mut self) {
            if let Some(previous) = &self.previous {
                std::env::set_var(self.key, previous);
            } else {
                std::env::remove_var(self.key);
            }
        }
    }

    #[test]
    fn proxy_url_formats_ipv4_hostname_and_ipv6() {
        assert_eq!(
            format_proxy_url("127.0.0.1", 9900).unwrap(),
            "http://127.0.0.1:9900"
        );
        assert_eq!(
            format_proxy_url("localhost", 8811).unwrap(),
            "http://localhost:8811"
        );
        assert_eq!(format_proxy_url("::1", 9900).unwrap(), "http://[::1]:9900");
    }

    #[test]
    fn proxy_url_rejects_scheme_and_control_characters() {
        assert!(format_proxy_url("http://127.0.0.1", 9900).is_err());
        assert!(format_proxy_url("bad\nhost", 9900).is_err());
        assert!(format_proxy_url("bad host", 9900).is_err());
        assert!(format_proxy_url("user@example.com", 9900).is_err());
        assert!(format_proxy_url("example.com/path", 9900).is_err());
        assert!(format_proxy_url("127.0.0.1", 0).is_err());
    }

    #[test]
    fn process_name_detection_accepts_only_supported_shell_executables() {
        assert_eq!(
            shell_from_process_name("/bin/bash"),
            Some(CliProxyShell::Bash)
        );
        assert_eq!(shell_from_process_name("zsh"), Some(CliProxyShell::Zsh));
        assert_eq!(shell_from_process_name("fish"), Some(CliProxyShell::Fish));
        assert_eq!(
            shell_from_process_name(r"C:\Program Files\PowerShell\7\pwsh.exe"),
            Some(CliProxyShell::PowerShell)
        );
        assert_eq!(shell_from_process_name("bash-helper"), None);
        assert!(is_known_unsupported_shell("/usr/bin/nu"));
        assert!(is_known_unsupported_shell(r"C:\tools\dash.exe"));
        assert!(!is_known_unsupported_shell("cargo"));
    }

    #[test]
    fn parent_process_classification_covers_supported_unsupported_and_wrapper_processes() {
        assert_eq!(
            classify_parent_process_shell("/bin/bash").unwrap(),
            Some(CliProxyShell::Bash)
        );
        assert!(classify_parent_process_shell("/usr/bin/nu")
            .unwrap_err()
            .to_string()
            .contains("not supported"));
        assert_eq!(classify_parent_process_shell("cargo").unwrap(), None);
    }

    #[test]
    fn canonical_path_helpers_cover_files_directories_and_errors() {
        let temp = tempfile::tempdir().unwrap();
        let file = temp.path().join("ca.pem");
        let directory = temp.path().join("certs");
        std::fs::write(&file, "ca").unwrap();
        std::fs::create_dir(&directory).unwrap();

        assert!(canonical_file(&file, "CA").unwrap().is_absolute());
        assert!(canonical_directory(&directory, "certs")
            .unwrap()
            .is_absolute());
        assert!(canonical_file(&directory, "CA").is_err());
        assert!(canonical_directory(&file, "certs").is_err());
    }

    #[test]
    fn explicit_shell_enable_disable_covers_custom_ca_and_already_disabled_path() {
        let _lock = crate::commands::UPGRADE_ENV_LOCK.lock().unwrap();
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        let data = temp.path().join("data");
        let custom_certs = temp.path().join("custom-certs");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&custom_certs).unwrap();
        let _home = ScopedEnv::set("HOME", &home);
        let _data = ScopedEnv::set("BIFROST_DATA_DIR", &data);
        let ca_file = custom_certs.join("ca.crt");
        ensure_ca_exists(&ca_file, &custom_certs.join("ca.key")).unwrap();

        enable_cli_proxy_environment(
            Some(CliProxyShellArg::Bash),
            "127.0.0.1",
            19990,
            "localhost",
            Some(ca_file),
            Some(custom_certs),
        )
        .unwrap();
        disable_cli_proxy_environment(Some(CliProxyShellArg::Bash)).unwrap();
        disable_cli_proxy_environment(Some(CliProxyShellArg::Bash)).unwrap();
    }

    #[test]
    fn manual_enable_fallback_covers_invalid_options_and_unsafe_rendering() {
        let error = BifrostError::Config("automatic write failed".into());
        print_manual_enable_fallback(
            Some(CliProxyShellArg::Bash),
            "http://bad-host",
            9900,
            "localhost",
            None,
            None,
            &error,
        );
        print_manual_enable_fallback(
            Some(CliProxyShellArg::Bash),
            "127.0.0.1",
            9900,
            "localhost\nunsafe",
            Some(PathBuf::from("/missing/bifrost-ca.pem")),
            Some(PathBuf::from("/missing/certs")),
            &error,
        );
    }

    #[test]
    fn manual_shell_candidates_fall_back_to_every_supported_profile() {
        assert_eq!(
            manual_shell_candidates_from_resolution(Ok(CliProxyShell::Bash)),
            vec![CliProxyShell::Bash]
        );
        assert_eq!(
            manual_shell_candidates_from_resolution(Err(BifrostError::Config(
                "shell detection failed".into(),
            ))),
            vec![
                CliProxyShell::Bash,
                CliProxyShell::Zsh,
                CliProxyShell::Fish,
                CliProxyShell::PowerShell,
            ]
        );
    }

    #[test]
    fn has_live_lifecycle_helper_checks_owner_pid_and_helper_identity() {
        let temp = tempfile::tempdir().unwrap();
        let data_dir = temp.path();
        let current_pid = std::process::id();
        assert!(!has_live_lifecycle_helper(data_dir, current_pid));

        bifrost_core::update_system_proxy_owner_state(data_dir, |owner| {
            owner.pid = Some(current_pid + 100_000);
            owner.helper_pid = Some(current_pid);
            owner.helper_started_at_ms = bifrost_core::current_process_start_time_ms();
        })
        .unwrap();
        assert!(!has_live_lifecycle_helper(data_dir, current_pid));

        bifrost_core::update_system_proxy_owner_state(data_dir, |owner| {
            owner.pid = Some(current_pid);
            owner.helper_pid = Some(current_pid);
            owner.helper_started_at_ms = bifrost_core::current_process_start_time_ms();
        })
        .unwrap();
        assert!(has_live_lifecycle_helper(data_dir, current_pid));

        bifrost_core::update_system_proxy_owner_state(data_dir, |owner| {
            owner.helper_pid = Some(current_pid);
            owner.helper_started_at_ms = None;
        })
        .unwrap();
        assert!(has_live_lifecycle_helper(data_dir, current_pid));

        bifrost_core::update_system_proxy_owner_state(data_dir, |owner| {
            owner.helper_pid = Some(u32::MAX - 1);
            owner.helper_started_at_ms = Some(1);
        })
        .unwrap();
        assert!(!has_live_lifecycle_helper(data_dir, current_pid));

        bifrost_core::update_system_proxy_owner_state(data_dir, |owner| {
            owner.helper_pid = None;
        })
        .unwrap();
        assert!(!has_live_lifecycle_helper(data_dir, current_pid));
    }

    #[test]
    fn ensure_lifecycle_helper_for_runtime_info_handles_absent_live_and_error_paths() {
        let temp = tempfile::tempdir().unwrap();
        let data_dir = temp.path();
        let current_pid = std::process::id();

        let mut called = false;
        ensure_lifecycle_helper_for_runtime_info(data_dir, None, |_, _, _| {
            called = true;
            Ok(1)
        });
        assert!(!called);

        let dead_runtime = crate::process::RuntimeInfo {
            pid: u32::MAX - 1,
            port: 19900,
            host: Some("127.0.0.1".into()),
            socks5_port: None,
            started_at_ms: Some(1),
            start_mode: crate::process::RuntimeStartMode::Daemon,
            restartable_runtime: true,
            binary_path: None,
            system_proxy_enabled: None,
            system_proxy_config_revision: None,
            system_proxy_bypass: None,
            health_port: None,
            listener_mode: None,
            launch: Default::default(),
        };
        ensure_lifecycle_helper_for_runtime_info(data_dir, Some(dead_runtime), |_, _, _| {
            called = true;
            Ok(1)
        });
        assert!(!called);

        let live_runtime = crate::process::RuntimeInfo {
            pid: current_pid,
            port: 19900,
            host: Some("127.0.0.1".into()),
            socks5_port: None,
            started_at_ms: bifrost_core::current_process_start_time_ms(),
            start_mode: crate::process::RuntimeStartMode::Daemon,
            restartable_runtime: true,
            binary_path: None,
            system_proxy_enabled: None,
            system_proxy_config_revision: None,
            system_proxy_bypass: None,
            health_port: None,
            listener_mode: None,
            launch: Default::default(),
        };
        ensure_lifecycle_helper_for_runtime_info(
            data_dir,
            Some(live_runtime.clone()),
            |dir, pid, _| {
                called = true;
                assert_eq!(dir, data_dir);
                assert_eq!(pid, current_pid);
                Err(std::io::Error::other("spawn failed"))
            },
        );
        assert!(called);

        bifrost_core::update_system_proxy_owner_state(data_dir, |owner| {
            owner.pid = Some(current_pid);
            owner.helper_pid = Some(current_pid);
            owner.helper_started_at_ms = bifrost_core::current_process_start_time_ms();
        })
        .unwrap();
        let mut called_again = false;
        ensure_lifecycle_helper_for_runtime_info(data_dir, Some(live_runtime), |_, _, _| {
            called_again = true;
            Ok(1)
        });
        assert!(!called_again);
    }
}
