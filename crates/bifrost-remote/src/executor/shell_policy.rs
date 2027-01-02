use super::*;

#[derive(Debug, Clone)]
pub(super) struct ResolvedShellPolicy {
    pub(super) policy_id: String,
    pub(super) allowed_exec_modes: Vec<ShellExecMode>,
    pub(super) reject_reason: Option<String>,
    pub(super) allow_any_executable: bool,
    pub(super) allowed_executables: Vec<String>,
    pub(super) allowed_shell_patterns: Vec<String>,
    pub(super) cwd_allowlist: Vec<String>,
    pub(super) env_allowlist: Vec<String>,
    pub(super) default_cwd: Option<String>,
    pub(super) shell: Option<String>,
    pub(super) max_timeout_ms: Option<u64>,
    /// PR#3a: idle timeout (None => DEFAULT_IDLE_TIMEOUT_MS)
    pub(super) max_idle_ms: Option<u64>,
    pub(super) max_output_bytes: usize,
    /// PR#7: wall-clock ceiling independent of idle timeout. `None` means unbounded.
    /// PR#7b: enforced via independent select arm in both streaming and legacy paths.
    pub(super) max_wall_clock_ms: Option<u64>,
    /// PR#7: hard cap on cumulative streamed stdout+stderr bytes. `None` means
    /// fall back to legacy `max_output_bytes` (which only bounds the inline preview).
    /// PR#7b: enforced in both streaming and legacy exec paths.
    pub(super) max_output_bytes_total: Option<u64>,
    /// PR#7: whether this policy permits `Resume(call_id, from_offset)` subscriptions
    /// on the streaming endpoint. Defaults to false until operators opt in.
    /// PR#7b: enforced via enforce_allow_resume() at subscription dispatch.
    pub(super) allow_resume: bool,
    pub(super) stdin_allowed: bool,
    pub(super) interactive_allowed: bool,
    pub(super) inherit_env: bool,
    pub(super) default_env: BTreeMap<String, String>,
}

#[derive(Debug, Clone, serde::Deserialize, Default)]
#[serde(default)]
pub(super) struct ShellPolicyMetadata {
    pub(super) exec_mode: Option<ShellExecMode>,
    pub(super) allowed_exec_modes: Vec<ShellExecMode>,
    pub(super) reject_reason: Option<String>,
    pub(super) allow_any_executable: Option<bool>,
    pub(super) allowed_executables: Vec<String>,
    pub(super) allowed_shell_patterns: Vec<String>,
    pub(super) cwd_allowlist: Vec<String>,
    pub(super) env_allowlist: Vec<String>,
    pub(super) default_cwd: Option<String>,
    pub(super) shell: Option<String>,
    pub(super) max_timeout_ms: Option<u64>,
    pub(super) max_idle_ms: Option<u64>,
    pub(super) max_output_bytes: Option<usize>,
    pub(super) max_wall_clock_ms: Option<u64>,
    pub(super) max_output_bytes_total: Option<u64>,
    pub(super) allow_resume: Option<bool>,
    pub(super) stdin_allowed: Option<bool>,
    pub(super) interactive_allowed: Option<bool>,
    pub(super) inherit_env: Option<bool>,
    pub(super) default_env: BTreeMap<String, String>,
}

#[derive(Debug, Clone)]
pub(super) struct ShellExecProcessSpec {
    pub(super) program: String,
    pub(super) args: Vec<String>,
    pub(super) cwd: Option<String>,
    pub(super) inherit_env: bool,
    pub(super) env: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Copy)]
pub(super) struct EffectiveTimeouts {
    pub(super) requested_ms: Option<u64>,
    pub(super) policy_cap_ms: Option<u64>,
    pub(super) effective_wall_clock_ms: Option<u64>,
    pub(super) capped_by_policy: bool,
}

/// RAII guard that reaps the spawned Unix process group (`kill(-pgid, SIGKILL)`)
/// when dropped while still armed (e.g. caller Ctrl-C cancellation or timeout).
pub(super) struct ShellProcessGroupGuard {
    #[cfg(unix)]
    pgid: Option<i32>,
}

impl ShellProcessGroupGuard {
    pub(super) fn new(child_pid: Option<u32>) -> Self {
        #[cfg(unix)]
        {
            let pgid = child_pid
                .and_then(|p| i32::try_from(p).ok())
                .filter(|&p| p > 0);
            Self { pgid }
        }
        #[cfg(not(unix))]
        {
            let _ = child_pid;
            Self {}
        }
    }

    pub(super) fn disarm(&mut self) {
        #[cfg(unix)]
        {
            self.pgid = None;
        }
    }

    pub(super) fn kill_now(&mut self) {
        #[cfg(unix)]
        if let Some(pgid) = self.pgid.take() {
            extern "C" {
                fn kill(pid: i32, sig: i32) -> i32;
            }
            const SIGKILL: i32 = 9;
            // SAFETY: Negative PID targets the dedicated process group created via process_group(0).
            unsafe {
                let _ = kill(-pgid, SIGKILL);
            }
        }
    }
}

impl Drop for ShellProcessGroupGuard {
    fn drop(&mut self) {
        self.kill_now();
    }
}

pub(super) fn effective_timeouts(
    command_timeout_ms: Option<u64>,
    policy_cap_ms: Option<u64>,
) -> EffectiveTimeouts {
    let effective_wall_clock_ms = match (command_timeout_ms, policy_cap_ms) {
        (Some(c), Some(p)) => Some(c.min(p)),
        (Some(c), None) => Some(c),
        (None, Some(p)) => Some(p),
        (None, None) => None,
    };
    EffectiveTimeouts {
        requested_ms: command_timeout_ms,
        policy_cap_ms,
        effective_wall_clock_ms,
        capped_by_policy: matches!((command_timeout_ms, policy_cap_ms), (Some(c), Some(p)) if p < c),
    }
}

pub(super) fn timeout_policy_note(t: EffectiveTimeouts) -> String {
    match (t.requested_ms, t.policy_cap_ms) {
        (Some(requested), Some(policy)) if t.capped_by_policy => {
            format!(" requested={requested}ms, capped_by_policy={policy}ms")
        }
        (Some(requested), Some(policy)) => {
            format!(" requested={requested}ms, policy_cap={policy}ms")
        }
        (Some(requested), None) => format!(" requested={requested}ms"),
        (None, Some(policy)) => format!(" policy_cap={policy}ms"),
        (None, None) => String::new(),
    }
}

impl RemoteInvokeExecutor {
    pub(super) fn build_shell_exec_process(
        &self,
        command: &RemoteCommand,
        policy: &ResolvedShellPolicy,
    ) -> Result<TokioCommand> {
        let spec = self.build_shell_exec_process_spec(command, policy)?;
        let mut process = TokioCommand::new(&spec.program);
        process.args(&spec.args);
        if let Some(cwd) = &spec.cwd {
            process.current_dir(cwd);
        }
        if !spec.inherit_env {
            process.env_clear();
            // On Windows, processes (especially .NET apps like PowerShell) need
            // critical system env vars to start. Preserve them after env_clear().
            #[cfg(windows)]
            {
                for key in &["SystemRoot", "SystemDrive"] {
                    if let Ok(val) = std::env::var(key) {
                        process.env(key, &val);
                    }
                }
            }
        }
        process.envs(spec.env);
        for key in self.private_shell_env() {
            process.env_remove(key);
        }

        #[cfg(unix)]
        {
            // Place shell.exec child into its own process group so cancelling or timing out
            // can SIGKILL the entire subprocess tree rather than only the direct `sh` shell.
            process.process_group(0);
        }
        Ok(process)
    }

    pub(super) fn build_shell_exec_process_spec(
        &self,
        command: &RemoteCommand,
        policy: &ResolvedShellPolicy,
    ) -> Result<ShellExecProcessSpec> {
        Self::validate_shell_command_against_policy(policy, command)?;
        if let Some(reason) = &policy.reject_reason {
            return Err(BifrostError::Config(format!(
                "policy '{}' is not executable: {}",
                policy.policy_id, reason
            )));
        }

        let exec_mode = command
            .exec_mode
            .ok_or_else(|| BifrostError::Config("shell.exec requires exec_mode".to_string()))?;

        let (program, args) = match exec_mode {
            ShellExecMode::ArgvExec => {
                let argv = command.argv.as_ref().ok_or_else(|| {
                    BifrostError::Config("shell.exec argv_exec requires argv".to_string())
                })?;
                let (program, args) = argv.split_first().ok_or_else(|| {
                    BifrostError::Config("shell.exec argv_exec requires non-empty argv".to_string())
                })?;
                (program.clone(), args.to_vec())
            }
            ShellExecMode::ShellText | ShellExecMode::Template => {
                let mut shell_text = command.command_text.clone().ok_or_else(|| {
                    BifrostError::Config("shell.exec requires command_text".to_string())
                })?;
                let effective_cwd = command.cwd.as_ref().or(policy.default_cwd.as_ref());
                if let Some(cwd) = effective_cwd {
                    shell_text = prefix_shell_text_with_cwd(cwd, &shell_text);
                }
                build_shell_text_argv(
                    command.shell.as_deref().or(policy.shell.as_deref()),
                    &shell_text,
                    command.login,
                )
            }
        };

        let effective_cwd = command.cwd.as_ref().or(policy.default_cwd.as_ref());
        let mut merged_env = policy.default_env.clone();
        // Apply shell-exec hygiene env unconditionally (defense-in-depth):
        // `TERM=dumb` and the integration toggles suppress OSC shell-
        // integration noise, and `BIFROST_REMOTE=1` lets remote rc files opt
        // out of interactive decorations. These are most important on the
        // `--login` path (where rc files run), but are harmless and beneficial
        // for the non-login default too. `or_insert_with` keeps policy/user
        // `--env` overrides authoritative.
        merged_env
            .entry("BIFROST_REMOTE".to_string())
            .or_insert_with(|| "1".to_string());
        merged_env
            .entry("TERM".to_string())
            .or_insert_with(|| "dumb".to_string());
        merged_env
            .entry("ITERM_ENABLE_SHELL_INTEGRATION_WITH_TMUX".to_string())
            .or_insert_with(|| "NO".to_string());
        if let Some(command_env) = &command.env {
            for (key, value) in command_env {
                merged_env.insert(key.clone(), value.clone());
            }
        }

        Ok(ShellExecProcessSpec {
            program,
            args,
            cwd: effective_cwd.cloned(),
            inherit_env: policy.inherit_env,
            env: merged_env,
        })
    }

    pub fn select_policy_id_for_command(
        &self,
        command: &RemoteCommand,
        binding: Option<&serde_json::Value>,
    ) -> Result<String> {
        let store = RemoteShellStore::new()?;
        let set = store.load()?;
        let candidate_ids = Self::candidate_policy_ids(&set, binding)?;
        let mut matching_ids = Vec::new();
        let mut candidate_errors: Vec<(String, BifrostError)> = Vec::new();

        for policy_id in candidate_ids {
            let policy = Self::resolve_shell_policy_from_set(&set, &policy_id)?;
            match Self::validate_shell_command_against_policy(&policy, command) {
                Ok(()) => matching_ids.push(policy.policy_id),
                Err(error) => candidate_errors.push((policy_id, error)),
            }
        }

        match matching_ids.len() {
            1 => Ok(matching_ids.remove(0)),
            0 => {
                if candidate_errors.len() == 1 {
                    return Err(candidate_errors.remove(0).1);
                }
                let candidate_list = candidate_errors
                    .iter()
                    .map(|(policy_id, _)| policy_id.as_str())
                    .collect::<Vec<_>>()
                    .join(", ");
                Err(BifrostError::Config(format!(
                    "target Shell Access did not find a unique policy for this command among [{}]",
                    candidate_list
                )))
            }
            _ => Err(BifrostError::Config(format!(
                "target Shell Access matched multiple policies for this command: {}",
                matching_ids.join(", ")
            ))),
        }
    }

    pub(super) fn resolve_shell_policy(
        &self,
        command: &RemoteCommand,
    ) -> Result<ResolvedShellPolicy> {
        let policy_id = command
            .policy_id
            .as_deref()
            .ok_or_else(|| BifrostError::Config("shell.exec requires policy_id".to_string()))?;
        let store = RemoteShellStore::new()?;
        let set = store.load()?;
        Self::resolve_shell_policy_from_set(&set, policy_id)
    }

    pub(super) fn candidate_policy_ids(
        set: &RemoteShellSet,
        binding: Option<&serde_json::Value>,
    ) -> Result<Vec<String>> {
        let enabled_policy_ids = set
            .policies
            .iter()
            .filter(|policy| policy.enabled)
            .map(|policy| policy.id.clone())
            .collect::<Vec<_>>();
        if enabled_policy_ids.is_empty() {
            return Err(BifrostError::Config(
                "no enabled shell policy exists on this device".to_string(),
            ));
        }

        let Some(binding) = binding else {
            return Ok(enabled_policy_ids);
        };

        let mode = binding
            .get("mode")
            .and_then(|value| value.as_str())
            .unwrap_or("all");
        if mode == "all" {
            return Ok(enabled_policy_ids);
        }

        let Some(policy_ids) = binding.get("policy_ids").and_then(|value| value.as_array()) else {
            return Err(BifrostError::Config(
                "shell policy binding requires a non-empty policy_ids array".to_string(),
            ));
        };

        let selected = policy_ids
            .iter()
            .filter_map(|value| value.as_str())
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(ToOwned::to_owned)
            .collect::<Vec<_>>();
        if selected.is_empty() {
            return Err(BifrostError::Config(
                "shell policy binding requires at least one policy id".to_string(),
            ));
        }

        Ok(selected)
    }

    pub(super) fn resolve_shell_policy_from_set(
        set: &RemoteShellSet,
        policy_id: &str,
    ) -> Result<ResolvedShellPolicy> {
        let policy = set.find_policy(policy_id).ok_or_else(|| {
            BifrostError::Config(format!("remote shell policy '{}' not found", policy_id))
        })?;
        if !policy.enabled {
            return Err(BifrostError::Config(format!(
                "remote shell policy '{}' is disabled",
                policy_id
            )));
        }

        let policy_meta: ShellPolicyMetadata = serde_json::from_value(policy.metadata.clone())
            .map_err(|error| {
                BifrostError::Config(format!(
                    "parse metadata for remote shell policy '{}': {}",
                    policy_id, error
                ))
            })?;
        let profile_meta = if let Some(profile_id) = policy.profile_id.as_deref() {
            let profile = set.find_profile(profile_id).ok_or_else(|| {
                BifrostError::Config(format!(
                    "remote shell profile '{}' referenced by policy '{}' was not found",
                    profile_id, policy_id
                ))
            })?;
            if !profile.enabled {
                return Err(BifrostError::Config(format!(
                    "remote shell profile '{}' is disabled",
                    profile_id
                )));
            }
            serde_json::from_value::<ShellPolicyMetadata>(profile.metadata.clone()).map_err(
                |error| {
                    BifrostError::Config(format!(
                        "parse metadata for remote shell profile '{}': {}",
                        profile_id, error
                    ))
                },
            )?
        } else {
            ShellPolicyMetadata::default()
        };

        let exec_mode = policy_meta
            .exec_mode
            .or(profile_meta.exec_mode)
            .ok_or_else(|| {
                BifrostError::Config(format!(
                    "remote shell policy '{}' is missing metadata.exec_mode",
                    policy_id
                ))
            })?;

        let mut allowed_exec_modes = if policy_meta.allowed_exec_modes.is_empty() {
            profile_meta.allowed_exec_modes
        } else {
            policy_meta.allowed_exec_modes
        };
        if allowed_exec_modes.is_empty() {
            let can_argv = policy_meta
                .allow_any_executable
                .or(profile_meta.allow_any_executable)
                .unwrap_or(false)
                || !policy_meta.allowed_executables.is_empty()
                || !profile_meta.allowed_executables.is_empty();
            let can_shell = !policy_meta.allowed_shell_patterns.is_empty()
                || !profile_meta.allowed_shell_patterns.is_empty();
            if can_argv {
                allowed_exec_modes.push(ShellExecMode::ArgvExec);
            }
            if can_shell {
                allowed_exec_modes.push(ShellExecMode::ShellText);
            }
            if !allowed_exec_modes.contains(&exec_mode) {
                allowed_exec_modes.push(exec_mode);
            }
        } else {
            dedupe_shell_exec_modes(&mut allowed_exec_modes);
        }

        let resolved = ResolvedShellPolicy {
            policy_id: policy_id.to_string(),
            allowed_exec_modes,
            reject_reason: policy_meta.reject_reason.or(profile_meta.reject_reason),
            allow_any_executable: policy_meta
                .allow_any_executable
                .or(profile_meta.allow_any_executable)
                .unwrap_or(false),
            allowed_executables: if policy_meta.allowed_executables.is_empty() {
                profile_meta.allowed_executables
            } else {
                policy_meta.allowed_executables
            },
            allowed_shell_patterns: if policy_meta.allowed_shell_patterns.is_empty() {
                profile_meta.allowed_shell_patterns
            } else {
                policy_meta.allowed_shell_patterns
            },
            cwd_allowlist: if policy_meta.cwd_allowlist.is_empty() {
                profile_meta.cwd_allowlist
            } else {
                policy_meta.cwd_allowlist
            },
            env_allowlist: if policy_meta.env_allowlist.is_empty() {
                profile_meta.env_allowlist
            } else {
                policy_meta.env_allowlist
            },
            default_cwd: policy_meta.default_cwd.or(profile_meta.default_cwd),
            shell: policy_meta.shell.or(profile_meta.shell),
            max_timeout_ms: policy_meta.max_timeout_ms.or(profile_meta.max_timeout_ms),
            max_idle_ms: policy_meta.max_idle_ms.or(profile_meta.max_idle_ms),
            max_output_bytes: policy_meta
                .max_output_bytes
                .or(profile_meta.max_output_bytes)
                .unwrap_or(DEFAULT_SHELL_OUTPUT_MAX_BYTES),
            max_wall_clock_ms: policy_meta
                .max_wall_clock_ms
                .or(profile_meta.max_wall_clock_ms),
            max_output_bytes_total: policy_meta
                .max_output_bytes_total
                .or(profile_meta.max_output_bytes_total),
            allow_resume: policy_meta
                .allow_resume
                .or(profile_meta.allow_resume)
                .unwrap_or(false),
            stdin_allowed: policy_meta
                .stdin_allowed
                .unwrap_or(profile_meta.stdin_allowed.unwrap_or(false)),
            interactive_allowed: policy_meta
                .interactive_allowed
                .unwrap_or(profile_meta.interactive_allowed.unwrap_or(false)),
            inherit_env: policy_meta
                .inherit_env
                .unwrap_or(profile_meta.inherit_env.unwrap_or(false)),
            default_env: if policy_meta.default_env.is_empty() {
                profile_meta.default_env
            } else {
                policy_meta.default_env
            },
        };

        Ok(resolved)
    }

    pub(super) fn validate_shell_command_against_policy(
        policy: &ResolvedShellPolicy,
        command: &RemoteCommand,
    ) -> Result<()> {
        let exec_mode = command
            .exec_mode
            .ok_or_else(|| BifrostError::Config("shell.exec requires exec_mode".to_string()))?;
        if !policy.allowed_exec_modes.contains(&exec_mode) {
            let allowed_modes = policy
                .allowed_exec_modes
                .iter()
                .map(shell_exec_mode_label)
                .collect::<Vec<_>>()
                .join(", ");
            return Err(BifrostError::Config(format!(
                "policy '{}' allows exec_mode [{}], got {}. Use '--shell-text <cmd>' for shell text, or 'bifrost remote exec -- <program> [args...]' for argv execution.",
                policy.policy_id,
                allowed_modes,
                shell_exec_mode_label(&exec_mode)
            )));
        }
        if command.pty.as_ref().map(|pty| pty.enabled).unwrap_or(false)
            && !policy.interactive_allowed
        {
            return Err(BifrostError::Config(format!(
                "policy '{}' does not allow PTY/interactive shell execution",
                policy.policy_id
            )));
        }
        if command
            .stdin_mode
            .is_some_and(|mode| mode != crate::types::StdinMode::None)
            && !policy.stdin_allowed
        {
            return Err(BifrostError::Config(format!(
                "policy '{}' does not allow stdin for shell.exec",
                policy.policy_id
            )));
        }

        match exec_mode {
            ShellExecMode::ArgvExec => {
                let argv = command.argv.as_ref().ok_or_else(|| {
                    BifrostError::Config("shell.exec argv_exec requires argv".to_string())
                })?;
                let (program, _) = argv.split_first().ok_or_else(|| {
                    BifrostError::Config("shell.exec argv_exec requires non-empty argv".to_string())
                })?;
                if !policy.allow_any_executable
                    && !policy
                        .allowed_executables
                        .iter()
                        .any(|allowed| allowed == program)
                {
                    return Err(BifrostError::Config(format!(
                        "program '{}' is not allowed by policy '{}'",
                        program, policy.policy_id
                    )));
                }
            }
            ShellExecMode::ShellText | ShellExecMode::Template => {
                let shell_text = command.command_text.as_deref().ok_or_else(|| {
                    BifrostError::Config("shell.exec requires command_text".to_string())
                })?;
                let allowed = policy
                    .allowed_shell_patterns
                    .iter()
                    .any(|pattern| shell_text_matches_allow_pattern(pattern, shell_text));
                if !allowed {
                    return Err(BifrostError::Config(format!(
                        "shell_text does not match any allowlist rule in policy '{}'",
                        policy.policy_id
                    )));
                }
            }
        }

        let effective_cwd = command.cwd.as_ref().or(policy.default_cwd.as_ref());
        if let Some(cwd) = effective_cwd {
            if !policy.cwd_allowlist.is_empty()
                && !policy
                    .cwd_allowlist
                    .iter()
                    .any(|allowed| path_is_within(cwd, allowed))
            {
                return Err(BifrostError::Config(format!(
                    "cwd '{}' is not allowed by policy '{}'",
                    cwd, policy.policy_id
                )));
            }
        }
        if let Some(env) = &command.env {
            for key in env.keys() {
                if !policy.env_allowlist.is_empty()
                    && !policy.env_allowlist.iter().any(|allowed| allowed == key)
                {
                    return Err(BifrostError::Config(format!(
                        "environment key '{}' is not allowed by policy '{}'",
                        key, policy.policy_id
                    )));
                }
            }
        }

        Ok(())
    }
}

pub(super) fn shell_exec_mode_label(mode: &ShellExecMode) -> &'static str {
    match mode {
        ShellExecMode::ArgvExec => "argv_exec",
        ShellExecMode::ShellText => "shell_text",
        ShellExecMode::Template => "template",
    }
}

pub(super) fn dedupe_shell_exec_modes(modes: &mut Vec<ShellExecMode>) {
    let mut deduped = Vec::new();
    for mode in modes.drain(..) {
        if !deduped.contains(&mode) {
            deduped.push(mode);
        }
    }
    *modes = deduped;
}

pub(super) fn shell_text_matches_allow_pattern(pattern: &str, shell_text: &str) -> bool {
    Regex::new(pattern).is_ok_and(|re| {
        re.find(shell_text)
            .is_some_and(|m| m.start() == 0 && m.end() == shell_text.len())
    })
}

#[cfg(test)]
pub(super) fn build_shell_text_process(shell: Option<&str>, shell_text: &str) -> TokioCommand {
    let (program, args) = build_shell_text_argv(shell, shell_text, false);
    let mut command = TokioCommand::new(program);
    command.args(args);
    command
}

pub(super) fn build_shell_text_argv(
    shell: Option<&str>,
    shell_text: &str,
    login: bool,
) -> (String, Vec<String>) {
    #[cfg(windows)]
    {
        // Resolve the effective shell: skip Unix-style paths that don't exist on Windows
        // (e.g. "/bin/bash" from a cross-platform default) and fall back to cmd.
        let effective_shell = shell.filter(|s| !is_unix_only_shell_path(s));

        if let Some(shell) = effective_shell {
            if windows_shell_uses_command_flag(shell) {
                // Force UTF-8 output encoding for PowerShell to avoid garbled
                // non-ASCII text (e.g. Chinese chars from ipconfig).
                let utf8_shell_text = format!(
                    "[Console]::OutputEncoding = [Text.Encoding]::UTF8; {}",
                    shell_text
                );
                return (
                    shell.to_string(),
                    vec![
                        "-NoLogo".to_string(),
                        "-NoProfile".to_string(),
                        "-Command".to_string(),
                        utf8_shell_text,
                    ],
                );
            } else if windows_shell_uses_login_flag(shell) {
                return (
                    shell.to_string(),
                    vec!["-lc".to_string(), shell_text.to_string()],
                );
            } else {
                // cmd.exe: prepend chcp 65001 to switch console to UTF-8
                let utf8_shell_text = format!("chcp 65001 > nul && {}", shell_text);
                return (shell.to_string(), vec!["/C".to_string(), utf8_shell_text]);
            }
        }

        // Default: cmd with UTF-8 code page
        let utf8_shell_text = format!("chcp 65001 > nul && {}", shell_text);
        ("cmd".to_string(), vec!["/C".to_string(), utf8_shell_text])
    }

    #[cfg(not(windows))]
    {
        let login_shell = std::env::var("SHELL").ok().filter(|s| !s.trim().is_empty());
        let shell = if login {
            shell.or(login_shell.as_deref()).unwrap_or("/bin/sh")
        } else {
            shell.unwrap_or("/bin/sh")
        };
        // Default to a non-login shell (`-c`) so rc/profile files are not
        // sourced: rc files are the main source of OSC shell-integration
        // noise (e.g. iTerm2/VS Code `ESC]1337;`/`ESC]133;`) leaking into
        // captured stdout. `--login` (`-lc`) is opt-in for callers who need
        // their interactive rc environment.
        let flag = if login { "-lc" } else { "-c" };
        (
            shell.to_string(),
            vec![flag.to_string(), shell_text.to_string()],
        )
    }
}

#[cfg(not(windows))]
fn shell_single_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

#[cfg(not(windows))]
pub(super) fn prefix_shell_text_with_cwd(cwd: &str, shell_text: &str) -> String {
    format!("cd -- {} && {}", shell_single_quote(cwd), shell_text)
}

#[cfg(windows)]
pub(super) fn prefix_shell_text_with_cwd(_cwd: &str, shell_text: &str) -> String {
    shell_text.to_string()
}

/// Returns true if the shell path looks like a Unix-only absolute path
/// (e.g. "/bin/bash", "/usr/bin/zsh") that would never exist on Windows.
#[cfg(windows)]
pub(super) fn is_unix_only_shell_path(shell: &str) -> bool {
    shell.starts_with('/')
}

#[cfg(windows)]
pub(super) fn windows_shell_uses_command_flag(shell: &str) -> bool {
    windows_shell_file_name(shell).is_some_and(|name| {
        matches!(
            name.as_str(),
            "powershell" | "powershell.exe" | "pwsh" | "pwsh.exe"
        )
    })
}

#[cfg(windows)]
pub(super) fn windows_shell_uses_login_flag(shell: &str) -> bool {
    windows_shell_file_name(shell).is_some_and(|name| {
        matches!(
            name.as_str(),
            "bash" | "bash.exe" | "sh" | "sh.exe" | "zsh" | "zsh.exe"
        )
    })
}

#[cfg(windows)]
fn windows_shell_file_name(shell: &str) -> Option<String> {
    std::path::Path::new(shell)
        .file_name()
        .and_then(|name| name.to_str())
        .map(|name| name.to_ascii_lowercase())
}
