use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};

use super::desktop_companion;

pub(crate) const MAX_ANCESTOR_WALK_DEPTH: usize = 256;
const PARENT_START_TIME_TOLERANCE_MS: u64 = 1_000;
const EXTERNAL_CLI_WORKER_BOOTSTRAP_RUNS_ROOT_ENV: &str =
    "BIFROST_EXTERNAL_CLI_WORKER_BOOTSTRAP_RUNS_ROOT";

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ProcessNode {
    pub(crate) pid: u32,
    pub(crate) parent_pid: Option<u32>,
    pub(crate) started_at_ms: Option<u64>,
    pub(crate) exe: Option<PathBuf>,
    pub(crate) cmd: Vec<String>,
    pub(crate) env_data_dir: Option<PathBuf>,
    pub(crate) env_runs_root: Option<PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ProcessTreeTarget {
    pub(crate) data_dir: PathBuf,
    pub(crate) default_data_dir: Option<PathBuf>,
    pub(crate) target_core_pids: Vec<u32>,
    pub(crate) target_desktop_app_path: Option<PathBuf>,
    pub(crate) has_live_target_runtime: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum SelfTerminationRisk {
    ExternalWorkerEnv,
    TargetCoreAncestor {
        pid: u32,
    },
    AuxiliaryWorkerAncestor {
        pid: u32,
        kind: Option<String>,
        admin_port: Option<u16>,
    },
    ExternalRunnerWorkerAncestor {
        pid: u32,
    },
    TargetDesktopAncestor {
        pid: u32,
        exe: PathBuf,
    },
}

impl SelfTerminationRisk {
    pub(crate) fn admin_port_hint(&self) -> Option<u16> {
        match self {
            Self::AuxiliaryWorkerAncestor { admin_port, .. } => *admin_port,
            _ => None,
        }
    }

    pub(crate) fn describe(&self) -> String {
        match self {
            Self::ExternalWorkerEnv => "BIFROST_EXTERNAL_CLI_WORKER environment marker".to_string(),
            Self::TargetCoreAncestor { pid } => {
                format!("target Bifrost core ancestor process (PID {pid})")
            }
            Self::AuxiliaryWorkerAncestor { pid, kind, .. } => match kind {
                Some(kind) => format!("Bifrost auxiliary-worker ({kind}) ancestor (PID {pid})"),
                None => format!("Bifrost auxiliary-worker ancestor (PID {pid})"),
            },
            Self::ExternalRunnerWorkerAncestor { pid } => {
                format!("Bifrost external-runner-worker ancestor (PID {pid})")
            }
            Self::TargetDesktopAncestor { pid, exe } => format!(
                "target Bifrost Desktop ancestor (PID {pid}, {})",
                exe.display()
            ),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct AuxiliaryWorkerInvocation {
    kind: Option<String>,
    data_dir: Option<PathBuf>,
    admin_port: Option<u16>,
}

fn lookup_process_start_time_ms(system: &System, pid: u32) -> Option<u64> {
    bifrost_core::get_process_start_time_ms(pid).or_else(|| {
        system
            .process(Pid::from_u32(pid))
            .map(|process| process.start_time().saturating_mul(1_000))
            .filter(|started_ms| *started_ms > 0)
    })
}

fn resolve_live_parent_pid_with(
    child_pid: u32,
    raw_parent_pid: Option<u32>,
    visited: &HashSet<u32>,
    check_windows_pid_reuse: bool,
    mut start_time_ms: impl FnMut(u32) -> Option<u64>,
) -> Option<u32> {
    let parent_pid = raw_parent_pid.filter(|p| *p != 0)?;
    if check_windows_pid_reuse {
        // Windows never reparents orphaned processes when a parent exits, and
        // aggressively recycles PIDs under high spawn churn (such as nextest).
        // If the OS-reported parent PID already appears lower in the live
        // ancestry chain or now belongs to a strictly younger process, the
        // original parent has exited and this PID was recycled.
        if visited.contains(&parent_pid) {
            return None;
        }
        if let (Some(child_ms), Some(parent_ms)) =
            (start_time_ms(child_pid), start_time_ms(parent_pid))
        {
            if parent_ms > child_ms {
                return None;
            }
        }
    }
    Some(parent_pid)
}

pub(crate) fn collect_current_ancestry_snapshot() -> Option<(u32, HashMap<u32, ProcessNode>)> {
    let self_pid = sysinfo::get_current_pid().ok()?;
    let mut system = System::new().ok()?;
    let refresh_kind = ProcessRefreshKind::nothing()
        .with_exe(UpdateKind::Always)
        .with_cmd(UpdateKind::Always)
        .with_environ(UpdateKind::Always);
    system.refresh_processes_specifics(ProcessesToUpdate::All, true, refresh_kind);

    let mut nodes = HashMap::new();
    let mut visited = HashSet::new();
    let mut cursor = Some(self_pid);

    for _ in 0..=MAX_ANCESTOR_WALK_DEPTH {
        let Some(pid) = cursor else {
            break;
        };
        let pid_u32 = pid.as_u32();
        if pid_u32 == 0 || !visited.insert(pid_u32) {
            break;
        }
        let Some(process) = system.process(pid) else {
            break;
        };
        let parent_pid = resolve_live_parent_pid_with(
            pid_u32,
            process.parent().map(Pid::as_u32),
            &visited,
            cfg!(windows),
            |target_pid| lookup_process_start_time_ms(&system, target_pid),
        );
        let started_at_ms = lookup_process_start_time_ms(&system, pid_u32);
        let exe = process.exe().map(Path::to_path_buf);
        let cmd = process
            .cmd()
            .iter()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        let (env_data_dir, env_runs_root) = extract_process_env_dirs(process.environ());
        nodes.insert(
            pid_u32,
            ProcessNode {
                pid: pid_u32,
                parent_pid,
                started_at_ms,
                exe,
                cmd,
                env_data_dir,
                env_runs_root,
            },
        );
        cursor = parent_pid.map(Pid::from_u32);
    }

    Some((self_pid.as_u32(), nodes))
}

fn extract_process_env_dirs(environ: &[std::ffi::OsString]) -> (Option<PathBuf>, Option<PathBuf>) {
    let mut data_dir = None;
    let mut runs_root = None;
    for entry in environ {
        let text = entry.to_string_lossy();
        if let Some(value) = text.strip_prefix("BIFROST_DATA_DIR=") {
            if !value.is_empty() {
                data_dir = Some(PathBuf::from(value));
            }
        } else if let Some(value) =
            text.strip_prefix(&format!("{EXTERNAL_CLI_WORKER_BOOTSTRAP_RUNS_ROOT_ENV}="))
        {
            if !value.is_empty() {
                runs_root = Some(PathBuf::from(value));
            }
        }
    }
    (data_dir, runs_root)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AncestorRiskInspection {
    pub(crate) risk: Option<SelfTerminationRisk>,
    pub(crate) complete_chain: bool,
    pub(crate) saw_unscoped_external_runner: bool,
}

pub(crate) fn resolve_self_termination_risk(
    ancestry_snapshot: Option<(u32, &HashMap<u32, ProcessNode>)>,
    target: &ProcessTreeTarget,
    external_worker_env: bool,
) -> Option<SelfTerminationRisk> {
    resolve_self_termination_risk_with_root_policy(
        ancestry_snapshot,
        target,
        external_worker_env,
        cfg!(unix),
    )
}

pub(crate) fn resolve_self_termination_risk_with_root_policy(
    ancestry_snapshot: Option<(u32, &HashMap<u32, ProcessNode>)>,
    target: &ProcessTreeTarget,
    external_worker_env: bool,
    require_root_termination: bool,
) -> Option<SelfTerminationRisk> {
    let Some((self_pid, snapshot)) = ancestry_snapshot else {
        return external_worker_env.then_some(SelfTerminationRisk::ExternalWorkerEnv);
    };

    let inspection = inspect_ancestor_self_termination_risk(
        self_pid,
        snapshot,
        target,
        require_root_termination,
    );
    if let Some(risk) = inspection.risk {
        return Some(risk);
    }

    if !external_worker_env {
        return None;
    }

    // Only ignore a stale BIFROST_EXTERNAL_CLI_WORKER marker when all three
    // safety preconditions hold simultaneously:
    // 1. A complete OS ancestry snapshot was collected (not failed, cyclic, or
    //    truncated).
    // 2. The ancestry chain contains no target Bifrost core, auxiliary-worker,
    //    external-runner-worker (including unscoped non-foreign workers), or
    //    target Desktop process.
    // 3. No live target Bifrost runtime exists in target data_dir.
    if inspection.complete_chain
        && !inspection.saw_unscoped_external_runner
        && !target.has_live_target_runtime
    {
        return None;
    }

    Some(SelfTerminationRisk::ExternalWorkerEnv)
}

#[cfg(test)]
pub(crate) fn detect_ancestor_self_termination_risk(
    self_pid: u32,
    processes: &HashMap<u32, ProcessNode>,
    target: &ProcessTreeTarget,
) -> Option<SelfTerminationRisk> {
    inspect_ancestor_self_termination_risk(self_pid, processes, target, cfg!(unix)).risk
}

fn candidate_parent_is_reused_pid(
    oldest_ancestor_started_at_ms: Option<u64>,
    parent_started_at_ms: Option<u64>,
) -> bool {
    let (Some(oldest_ms), Some(parent_ms)) = (oldest_ancestor_started_at_ms, parent_started_at_ms)
    else {
        return false;
    };
    parent_ms > oldest_ms.saturating_add(PARENT_START_TIME_TOLERANCE_MS)
}

fn inspect_ancestor_self_termination_risk(
    self_pid: u32,
    processes: &HashMap<u32, ProcessNode>,
    target: &ProcessTreeTarget,
    require_root_termination: bool,
) -> AncestorRiskInspection {
    let Some(self_node) = processes.get(&self_pid) else {
        return AncestorRiskInspection {
            risk: None,
            complete_chain: false,
            saw_unscoped_external_runner: false,
        };
    };

    let mut visited = HashSet::new();
    visited.insert(self_pid);
    let mut cursor = self_node.parent_pid;
    let mut oldest_ancestor_started_at_ms = self_node.started_at_ms;
    let mut unscoped_external_runner_pid: Option<u32> = None;
    let mut saw_foreign_bifrost_scope = false;
    let mut complete_chain = false;

    for _ in 0..MAX_ANCESTOR_WALK_DEPTH {
        let Some(pid) = cursor else {
            complete_chain = true;
            break;
        };
        if pid == 0 {
            complete_chain = true;
            break;
        }
        if !visited.insert(pid) {
            break;
        }
        let Some(node) = processes.get(&pid) else {
            complete_chain = !require_root_termination;
            break;
        };
        if candidate_parent_is_reused_pid(oldest_ancestor_started_at_ms, node.started_at_ms) {
            // On Windows, exiting parents leave stale InheritedFromUniqueProcessId
            // values that can later be recycled by younger processes (even forming
            // apparent cycles back through services.exe / wininit.exe). Stop before
            // inspecting an unrelated younger process and treat this as reaching
            // the top of the live ancestor chain on Windows.
            complete_chain = !require_root_termination;
            break;
        }
        if let Some(node_ms) = node.started_at_ms {
            let updated = oldest_ancestor_started_at_ms.map_or(node_ms, |prev| prev.min(node_ms));
            oldest_ancestor_started_at_ms = Some(updated);
        }

        if target.target_core_pids.contains(&node.pid) {
            return AncestorRiskInspection {
                risk: Some(SelfTerminationRisk::TargetCoreAncestor { pid: node.pid }),
                complete_chain: false,
                saw_unscoped_external_runner: false,
            };
        }

        if let (Some(app_path), Some(exe)) = (
            target.target_desktop_app_path.as_deref(),
            node.exe.as_deref(),
        ) {
            if exe_belongs_to_desktop_app(exe, app_path) {
                return AncestorRiskInspection {
                    risk: Some(SelfTerminationRisk::TargetDesktopAncestor {
                        pid: node.pid,
                        exe: exe.to_path_buf(),
                    }),
                    complete_chain: false,
                    saw_unscoped_external_runner: false,
                };
            }
        }

        if let Some(aux) = parse_auxiliary_worker_invocation(&node.cmd, node.exe.as_deref()) {
            let scoped_dir = aux.data_dir.as_deref().or(node.env_data_dir.as_deref());
            if matches_target_data_dir(scoped_dir, target) {
                return AncestorRiskInspection {
                    risk: Some(SelfTerminationRisk::AuxiliaryWorkerAncestor {
                        pid: node.pid,
                        kind: aux.kind,
                        admin_port: aux.admin_port,
                    }),
                    complete_chain: false,
                    saw_unscoped_external_runner: false,
                };
            }
            saw_foreign_bifrost_scope = true;
        }

        if is_external_runner_worker_invocation(&node.cmd, node.exe.as_deref()) {
            if let Some(runs_root) = node.env_runs_root.as_deref() {
                if path_is_within_dir(runs_root, &target.data_dir) {
                    return AncestorRiskInspection {
                        risk: Some(SelfTerminationRisk::ExternalRunnerWorkerAncestor {
                            pid: node.pid,
                        }),
                        complete_chain: false,
                        saw_unscoped_external_runner: false,
                    };
                }
                saw_foreign_bifrost_scope = true;
            } else if let Some(scoped_dir) = extract_flag_value(&node.cmd, "--data-dir")
                .map(PathBuf::from)
                .or_else(|| node.env_data_dir.clone())
            {
                if paths_equivalent(&scoped_dir, &target.data_dir) {
                    return AncestorRiskInspection {
                        risk: Some(SelfTerminationRisk::ExternalRunnerWorkerAncestor {
                            pid: node.pid,
                        }),
                        complete_chain: false,
                        saw_unscoped_external_runner: false,
                    };
                }
                saw_foreign_bifrost_scope = true;
            } else if unscoped_external_runner_pid.is_none() {
                unscoped_external_runner_pid = Some(node.pid);
            }
        }

        cursor = node.parent_pid;
    }

    let saw_unscoped_external_runner =
        unscoped_external_runner_pid.is_some() && !saw_foreign_bifrost_scope;

    // Fallback for an orphaned/reparented external-runner-worker whose
    // environment could not be read: only flag when targeting the default data
    // dir with a live runtime and no ancestor proved it belongs to a foreign dir.
    if let Some(pid) = unscoped_external_runner_pid {
        if !saw_foreign_bifrost_scope
            && target.has_live_target_runtime
            && target
                .default_data_dir
                .as_deref()
                .is_some_and(|default_dir| paths_equivalent(default_dir, &target.data_dir))
        {
            return AncestorRiskInspection {
                risk: Some(SelfTerminationRisk::ExternalRunnerWorkerAncestor { pid }),
                complete_chain,
                saw_unscoped_external_runner,
            };
        }
    }

    AncestorRiskInspection {
        risk: None,
        complete_chain,
        saw_unscoped_external_runner,
    }
}

fn matches_target_data_dir(scoped_dir: Option<&Path>, target: &ProcessTreeTarget) -> bool {
    match scoped_dir {
        Some(dir) => paths_equivalent(dir, &target.data_dir),
        None => target
            .default_data_dir
            .as_deref()
            .is_some_and(|default_dir| paths_equivalent(default_dir, &target.data_dir)),
    }
}

pub(crate) fn exe_belongs_to_desktop_app(exe: &Path, app_path: &Path) -> bool {
    let app_str = app_path.to_string_lossy();
    let is_macos_bundle = app_path
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("app"));
    if is_macos_bundle {
        return path_is_within_dir(exe, app_path);
    }

    let is_windows_app = app_path
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"))
        || app_str.contains('\\');
    if is_windows_app {
        if desktop_companion::windows_paths_match(exe, app_path) {
            return true;
        }
        if let Some(install_dir) = windows_parent_dir(app_path) {
            return windows_path_is_within(exe, &install_dir);
        }
        return false;
    }

    paths_equivalent(exe, app_path) || path_is_within_dir(exe, app_path)
}

fn is_bifrost_binary_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    let stem = lower.strip_suffix(".exe").unwrap_or(&lower);
    stem == "bifrost" || stem.starts_with("bifrost-")
}

fn command_looks_like_bifrost(cmd: &[String], exe: Option<&Path>) -> bool {
    if let Some(exe_name) = exe
        .and_then(|path| path.file_name())
        .and_then(|n| n.to_str())
    {
        if is_bifrost_binary_name(exe_name) {
            return true;
        }
    }
    cmd.first()
        .and_then(|arg0| Path::new(arg0).file_name().and_then(|n| n.to_str()))
        .is_some_and(is_bifrost_binary_name)
}

fn parse_auxiliary_worker_invocation(
    cmd: &[String],
    exe: Option<&Path>,
) -> Option<AuxiliaryWorkerInvocation> {
    if !command_looks_like_bifrost(cmd, exe) {
        return None;
    }
    if !cmd.iter().skip(1).any(|arg| arg == "auxiliary-worker") {
        return None;
    }
    let kind = extract_flag_value(cmd, "--kind").map(str::to_owned);
    let data_dir = extract_flag_value(cmd, "--data-dir").map(PathBuf::from);
    let admin_port = extract_flag_value(cmd, "--admin-port")
        .and_then(|value| value.parse::<u16>().ok())
        .filter(|port| *port != 0);
    Some(AuxiliaryWorkerInvocation {
        kind,
        data_dir,
        admin_port,
    })
}

fn is_external_runner_worker_invocation(cmd: &[String], exe: Option<&Path>) -> bool {
    if !command_looks_like_bifrost(cmd, exe) {
        return false;
    }
    cmd.windows(2)
        .any(|pair| pair[0] == "agent" && pair[1] == "external-runner-worker")
}

fn extract_flag_value<'a>(cmd: &'a [String], flag: &str) -> Option<&'a str> {
    let prefix = format!("{flag}=");
    let mut iter = cmd.iter().skip(1);
    while let Some(arg) = iter.next() {
        if arg == flag {
            return iter.next().map(String::as_str).filter(|v| !v.is_empty());
        }
        if let Some(value) = arg.strip_prefix(&prefix) {
            if !value.is_empty() {
                return Some(value);
            }
        }
    }
    None
}

fn normalize_path_for_compare(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

pub(crate) fn paths_equivalent(left: &Path, right: &Path) -> bool {
    if left == right {
        return true;
    }
    if desktop_companion::windows_paths_match(left, right)
        && (cfg!(windows) || is_windows_style_path(left) || is_windows_style_path(right))
    {
        return true;
    }
    normalize_path_for_compare(left) == normalize_path_for_compare(right)
}

fn is_windows_style_path(path: &Path) -> bool {
    let text = path.to_string_lossy();
    text.contains('\\')
        || (text.len() >= 2
            && text.as_bytes()[0].is_ascii_alphabetic()
            && text.as_bytes()[1] == b':')
}

fn path_is_within_dir(candidate: &Path, root: &Path) -> bool {
    if is_windows_style_path(candidate) || is_windows_style_path(root) {
        return windows_path_is_within(candidate, root);
    }
    candidate.starts_with(root)
        || normalize_path_for_compare(candidate).starts_with(normalize_path_for_compare(root))
}

fn windows_parent_dir(path: &Path) -> Option<PathBuf> {
    let normalized = path
        .to_string_lossy()
        .replace('/', "\\")
        .trim_end_matches('\\')
        .to_string();
    let idx = normalized.rfind('\\')?;
    let parent = &normalized[..idx];
    let is_drive_root = parent.len() == 2
        && parent.as_bytes()[0].is_ascii_alphabetic()
        && parent.as_bytes()[1] == b':';
    (!parent.is_empty() && !is_drive_root).then(|| PathBuf::from(parent))
}

fn windows_path_is_within(candidate: &Path, root: &Path) -> bool {
    fn normalize(path: &Path) -> String {
        path.to_string_lossy()
            .replace('/', "\\")
            .trim_start_matches(r"\\?\")
            .trim_end_matches('\\')
            .to_ascii_lowercase()
    }
    let candidate = normalize(candidate);
    let root = normalize(root);
    if root.is_empty() {
        return false;
    }
    candidate == root
        || candidate
            .strip_prefix(&root)
            .is_some_and(|rest| rest.starts_with('\\'))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(pid: u32, parent_pid: Option<u32>, exe: Option<&str>, cmd: &[&str]) -> ProcessNode {
        ProcessNode {
            pid,
            parent_pid,
            started_at_ms: None,
            exe: exe.map(PathBuf::from),
            cmd: cmd.iter().map(|s| (*s).to_string()).collect(),
            env_data_dir: None,
            env_runs_root: None,
        }
    }

    fn node_with_start(
        pid: u32,
        parent_pid: Option<u32>,
        started_at_ms: Option<u64>,
        exe: Option<&str>,
        cmd: &[&str],
    ) -> ProcessNode {
        ProcessNode {
            started_at_ms,
            ..node(pid, parent_pid, exe, cmd)
        }
    }

    fn debug_ancestry_chain(self_pid: u32, snapshot: &HashMap<u32, ProcessNode>) -> Vec<String> {
        let mut out = Vec::new();
        let mut seen = HashSet::new();
        let mut cursor = Some(self_pid);
        for _ in 0..=MAX_ANCESTOR_WALK_DEPTH {
            let Some(pid) = cursor else {
                break;
            };
            if !seen.insert(pid) {
                out.push(format!("{pid}:<cycle>"));
                break;
            }
            let Some(n) = snapshot.get(&pid) else {
                out.push(format!("{pid}:<missing>"));
                break;
            };
            out.push(format!(
                "pid={} ppid={:?} start={:?} exe={:?}",
                n.pid, n.parent_pid, n.started_at_ms, n.exe
            ));
            cursor = n.parent_pid;
        }
        out
    }

    fn map(nodes: Vec<ProcessNode>) -> HashMap<u32, ProcessNode> {
        nodes.into_iter().map(|n| (n.pid, n)).collect()
    }

    #[test]
    fn detects_target_core_ancestor_even_without_env_marker() {
        let data_dir = PathBuf::from("/tmp/bifrost-target");
        let target = ProcessTreeTarget {
            data_dir: data_dir.clone(),
            default_data_dir: Some(PathBuf::from("/home/u/.bifrost")),
            target_core_pids: vec![100],
            target_desktop_app_path: None,
            has_live_target_runtime: true,
        };
        let tree = map(vec![
            node(
                100,
                Some(1),
                Some("/usr/local/bin/bifrost"),
                &["bifrost", "start"],
            ),
            node(
                200,
                Some(100),
                Some("/bin/zsh"),
                &[
                    "zsh",
                    "-c",
                    "env -u BIFROST_EXTERNAL_CLI_WORKER bifrost upgrade",
                ],
            ),
            node(
                300,
                Some(200),
                Some("/usr/local/bin/bifrost"),
                &["bifrost", "upgrade"],
            ),
        ]);

        let risk = detect_ancestor_self_termination_risk(300, &tree, &target);
        assert_eq!(
            risk,
            Some(SelfTerminationRisk::TargetCoreAncestor { pid: 100 })
        );
        assert!(risk.unwrap().describe().contains("PID 100"));
    }

    #[test]
    fn detects_target_desktop_ancestor_on_macos_and_windows_paths() {
        let mac_target = ProcessTreeTarget {
            data_dir: PathBuf::from("/Users/u/.bifrost"),
            default_data_dir: Some(PathBuf::from("/Users/u/.bifrost")),
            target_core_pids: vec![],
            target_desktop_app_path: Some(PathBuf::from("/Applications/Bifrost.app")),
            has_live_target_runtime: true,
        };
        let mac_tree = map(vec![
            node(
                50,
                Some(1),
                Some("/Applications/Bifrost.app/Contents/MacOS/bifrost-desktop"),
                &["bifrost-desktop"],
            ),
            node(60, Some(50), Some("/bin/sh"), &["sh"]),
            node(
                70,
                Some(60),
                Some("/usr/local/bin/bifrost"),
                &["bifrost", "upgrade"],
            ),
        ]);
        let risk = detect_ancestor_self_termination_risk(70, &mac_tree, &mac_target)
            .expect("macOS desktop ancestor must be detected");
        assert!(matches!(
            risk,
            SelfTerminationRisk::TargetDesktopAncestor { pid: 50, .. }
        ));
        assert!(risk.describe().contains("PID 50"));

        let win_target = ProcessTreeTarget {
            data_dir: PathBuf::from(r"C:\Users\u\.bifrost"),
            default_data_dir: Some(PathBuf::from(r"C:\Users\u\.bifrost")),
            target_core_pids: vec![],
            target_desktop_app_path: Some(PathBuf::from(
                r"C:\Users\u\AppData\Local\Bifrost\bifrost-desktop.exe",
            )),
            has_live_target_runtime: true,
        };
        let win_tree = map(vec![
            node(
                51,
                Some(1),
                Some(r"\\?\c:\users\u\appdata\local\bifrost\resources\bin\bifrost.exe"),
                &["bifrost.exe", "start"],
            ),
            node(
                61,
                Some(51),
                Some(r"C:\Windows\System32\cmd.exe"),
                &["cmd.exe"],
            ),
            node(
                71,
                Some(61),
                Some(r"C:\Users\u\.local\bin\bifrost.exe"),
                &["bifrost.exe", "app", "upgrade"],
            ),
        ]);
        let win_risk = detect_ancestor_self_termination_risk(71, &win_tree, &win_target)
            .expect("Windows desktop install directory ancestor must be detected");
        assert!(matches!(
            win_risk,
            SelfTerminationRisk::TargetDesktopAncestor { pid: 51, .. }
        ));
    }

    #[test]
    fn detects_auxiliary_worker_for_matching_data_dir_and_ignores_foreign_data_dir() {
        let target = ProcessTreeTarget {
            data_dir: PathBuf::from("/Users/u/.bifrost"),
            default_data_dir: Some(PathBuf::from("/Users/u/.bifrost")),
            target_core_pids: vec![],
            target_desktop_app_path: None,
            has_live_target_runtime: true,
        };
        let tree = map(vec![
            node(
                400,
                Some(1),
                Some("/Users/u/.bifrost/workers/bifrost-remote-invoke-worker"),
                &[
                    "bifrost-remote-invoke-worker",
                    "auxiliary-worker",
                    "--kind",
                    "remote_invoke",
                    "--data-dir",
                    "/Users/u/.bifrost",
                    "--admin-port=9900",
                ],
            ),
            node(
                401,
                Some(400),
                Some("/bin/sh"),
                &["sh", "-c", "bifrost upgrade"],
            ),
            node(
                402,
                Some(401),
                Some("/usr/local/bin/bifrost"),
                &["bifrost", "upgrade"],
            ),
        ]);

        let risk = detect_ancestor_self_termination_risk(402, &tree, &target)
            .expect("remote_invoke auxiliary-worker ancestor must trigger delegation");
        assert_eq!(
            risk,
            SelfTerminationRisk::AuxiliaryWorkerAncestor {
                pid: 400,
                kind: Some("remote_invoke".to_string()),
                admin_port: Some(9900),
            }
        );
        assert_eq!(risk.admin_port_hint(), Some(9900));
        assert!(risk.describe().contains("remote_invoke"));

        // An isolated test targeting a different BIFROST_DATA_DIR must NOT be
        // flagged by the outer production auxiliary-worker.
        let isolated_target = ProcessTreeTarget {
            data_dir: PathBuf::from("/tmp/bifrost-e2e-isolated"),
            default_data_dir: Some(PathBuf::from("/Users/u/.bifrost")),
            target_core_pids: vec![99999],
            target_desktop_app_path: Some(PathBuf::from("/tmp/isolated-apps/Bifrost.app")),
            has_live_target_runtime: true,
        };
        assert_eq!(
            detect_ancestor_self_termination_risk(402, &tree, &isolated_target),
            None
        );
    }

    #[test]
    fn detects_orphaned_external_runner_worker_with_scope_isolation() {
        let mut worker = node(
            500,
            Some(1),
            Some("/usr/local/bin/bifrost"),
            &["bifrost", "agent", "external-runner-worker"],
        );
        worker.env_runs_root = Some(PathBuf::from("/Users/u/.bifrost/im-gateway/runs"));
        let tree = map(vec![
            worker,
            node(501, Some(500), Some("/usr/local/bin/codex"), &["codex"]),
            node(
                502,
                Some(501),
                Some("/usr/local/bin/bifrost"),
                &["bifrost", "upgrade"],
            ),
        ]);

        let matching_target = ProcessTreeTarget {
            data_dir: PathBuf::from("/Users/u/.bifrost"),
            default_data_dir: Some(PathBuf::from("/Users/u/.bifrost")),
            target_core_pids: vec![],
            target_desktop_app_path: None,
            has_live_target_runtime: true,
        };
        assert_eq!(
            detect_ancestor_self_termination_risk(502, &tree, &matching_target),
            Some(SelfTerminationRisk::ExternalRunnerWorkerAncestor { pid: 500 })
        );

        let foreign_target = ProcessTreeTarget {
            data_dir: PathBuf::from("/tmp/other-data-dir"),
            default_data_dir: Some(PathBuf::from("/Users/u/.bifrost")),
            target_core_pids: vec![],
            target_desktop_app_path: None,
            has_live_target_runtime: true,
        };
        assert_eq!(
            detect_ancestor_self_termination_risk(502, &tree, &foreign_target),
            None
        );

        // Unscoped orphaned external-runner-worker falls back conservatively
        // only when targeting the live default data dir.
        let unscoped_tree = map(vec![
            node(
                600,
                Some(1),
                Some("/usr/local/bin/bifrost"),
                &["bifrost", "agent", "external-runner-worker"],
            ),
            node(601, Some(600), Some("/bin/sh"), &["sh"]),
            node(
                602,
                Some(601),
                Some("/usr/local/bin/bifrost"),
                &["bifrost", "upgrade"],
            ),
        ]);
        assert_eq!(
            detect_ancestor_self_termination_risk(602, &unscoped_tree, &matching_target),
            Some(SelfTerminationRisk::ExternalRunnerWorkerAncestor { pid: 600 })
        );
        assert_eq!(
            detect_ancestor_self_termination_risk(602, &unscoped_tree, &foreign_target),
            None
        );

        // External runner scoped via env_data_dir matches target and ignores foreign dir.
        let mut env_scoped_worker = node(
            700,
            Some(1),
            Some("/usr/local/bin/bifrost"),
            &["bifrost", "agent", "external-runner-worker"],
        );
        env_scoped_worker.env_data_dir = Some(PathBuf::from("/Users/u/.bifrost"));
        let env_scoped_tree = map(vec![
            env_scoped_worker,
            node(701, Some(700), Some("/bin/sh"), &["sh"]),
        ]);
        assert_eq!(
            detect_ancestor_self_termination_risk(701, &env_scoped_tree, &matching_target),
            Some(SelfTerminationRisk::ExternalRunnerWorkerAncestor { pid: 700 })
        );
        assert_eq!(
            detect_ancestor_self_termination_risk(701, &env_scoped_tree, &foreign_target),
            None
        );

        // Auxiliary worker without --data-dir falls back to default_data_dir.
        let aux_default_tree = map(vec![
            node(
                800,
                Some(1),
                Some("/usr/local/bin/bifrost"),
                &["bifrost", "auxiliary-worker", "--kind", "im_gateway"],
            ),
            node(801, Some(800), Some("/bin/sh"), &["sh"]),
        ]);
        assert_eq!(
            detect_ancestor_self_termination_risk(801, &aux_default_tree, &matching_target),
            Some(SelfTerminationRisk::AuxiliaryWorkerAncestor {
                pid: 800,
                kind: Some("im_gateway".to_string()),
                admin_port: None,
            })
        );
        assert_eq!(
            detect_ancestor_self_termination_risk(801, &aux_default_tree, &foreign_target),
            None
        );
    }

    #[test]
    fn handles_cycles_self_references_missing_parents_and_depth_limit() {
        let target = ProcessTreeTarget {
            data_dir: PathBuf::from("/Users/u/.bifrost"),
            default_data_dir: Some(PathBuf::from("/Users/u/.bifrost")),
            target_core_pids: vec![99999],
            target_desktop_app_path: Some(PathBuf::from("/Applications/Bifrost.app")),
            has_live_target_runtime: true,
        };

        // Direct self-reference
        let self_cycle = map(vec![node(10, Some(10), Some("/bin/sh"), &["sh"])]);
        assert_eq!(
            detect_ancestor_self_termination_risk(10, &self_cycle, &target),
            None
        );

        // Two-node parent cycle
        let two_cycle = map(vec![
            node(10, Some(20), Some("/bin/sh"), &["sh"]),
            node(20, Some(30), Some("/bin/sh"), &["sh"]),
            node(30, Some(20), Some("/bin/sh"), &["sh"]),
        ]);
        assert_eq!(
            detect_ancestor_self_termination_risk(10, &two_cycle, &target),
            None
        );

        // Missing parent PID and zero parent PID
        let missing_parent = map(vec![
            node(10, Some(20), Some("/bin/sh"), &["sh"]),
            node(20, Some(999), Some("/bin/sh"), &["sh"]),
        ]);
        assert_eq!(
            detect_ancestor_self_termination_risk(10, &missing_parent, &target),
            None
        );
        let zero_parent = map(vec![node(10, Some(0), Some("/bin/sh"), &["sh"])]);
        assert_eq!(
            detect_ancestor_self_termination_risk(10, &zero_parent, &target),
            None
        );

        // Deep chain exceeding MAX_ANCESTOR_WALK_DEPTH terminates cleanly
        let mut deep_nodes = Vec::new();
        for pid in 1..=(MAX_ANCESTOR_WALK_DEPTH as u32 + 20) {
            deep_nodes.push(node(pid + 1, Some(pid), Some("/bin/sh"), &["sh"]));
        }
        deep_nodes.push(node(1, None, Some("/sbin/launchd"), &["launchd"]));
        let deep_tree = map(deep_nodes);
        assert_eq!(
            detect_ancestor_self_termination_risk(
                MAX_ANCESTOR_WALK_DEPTH as u32 + 21,
                &deep_tree,
                &target
            ),
            None
        );
    }

    #[test]
    fn ordinary_terminal_ancestry_is_not_flagged() {
        let target = ProcessTreeTarget {
            data_dir: PathBuf::from("/Users/u/.bifrost"),
            default_data_dir: Some(PathBuf::from("/Users/u/.bifrost")),
            target_core_pids: vec![8888],
            target_desktop_app_path: Some(PathBuf::from("/Applications/Bifrost.app")),
            has_live_target_runtime: true,
        };
        let tree = map(vec![
            node(1, None, Some("/sbin/launchd"), &["launchd"]),
            node(
                10,
                Some(1),
                Some("/Applications/iTerm.app/Contents/MacOS/iTerm2"),
                &["iTerm2"],
            ),
            node(20, Some(10), Some("/bin/zsh"), &["-zsh"]),
            node(
                30,
                Some(20),
                Some("/usr/local/bin/bifrost"),
                &["bifrost", "upgrade"],
            ),
        ]);
        assert_eq!(
            detect_ancestor_self_termination_risk(30, &tree, &target),
            None
        );
    }

    #[test]
    fn live_ancestry_snapshot_includes_current_process() {
        let (self_pid, snapshot) =
            collect_current_ancestry_snapshot().expect("collect live ancestry");
        assert_eq!(self_pid, std::process::id());
        assert!(snapshot.contains_key(&self_pid));
        let inspection = inspect_ancestor_self_termination_risk(
            self_pid,
            &snapshot,
            &ProcessTreeTarget {
                data_dir: PathBuf::from("/tmp/bifrost-live-snapshot-check"),
                default_data_dir: None,
                target_core_pids: vec![],
                target_desktop_app_path: None,
                has_live_target_runtime: false,
            },
            cfg!(unix),
        );
        assert!(
            inspection.complete_chain,
            "live OS ancestry snapshot should terminate cleanly at root; self_pid={self_pid} chain={:?}",
            debug_ancestry_chain(self_pid, &snapshot)
        );
    }

    #[test]
    fn windows_live_parent_resolution_ignores_recycled_and_cyclic_pids() {
        let visited = HashSet::from([100, 200]);

        assert_eq!(
            resolve_live_parent_pid_with(200, Some(0), &visited, true, |_| None),
            None
        );
        assert_eq!(
            resolve_live_parent_pid_with(200, Some(100), &visited, true, |_| Some(50)),
            None
        );
        assert_eq!(
            resolve_live_parent_pid_with(200, Some(300), &visited, true, |pid| match pid {
                200 => Some(1_000),
                300 => Some(2_000),
                _ => None,
            }),
            None
        );
        assert_eq!(
            resolve_live_parent_pid_with(200, Some(300), &visited, true, |pid| match pid {
                200 => Some(2_000),
                300 => Some(1_000),
                _ => None,
            }),
            Some(300)
        );
        assert_eq!(
            resolve_live_parent_pid_with(200, Some(300), &visited, true, |_| None),
            Some(300)
        );
        assert_eq!(
            resolve_live_parent_pid_with(200, Some(100), &visited, false, |_| None),
            Some(100)
        );

        let mut system = System::new().unwrap();
        system.refresh_processes_specifics(
            ProcessesToUpdate::All,
            true,
            ProcessRefreshKind::nothing(),
        );
        let current_pid = std::process::id();
        assert!(lookup_process_start_time_ms(&system, current_pid).is_some());
    }

    #[test]
    fn helper_parsers_handle_env_flags_and_edge_cases() {
        let (data_dir, runs_root) = extract_process_env_dirs(&[
            std::ffi::OsString::from("BIFROST_DATA_DIR="),
            std::ffi::OsString::from("BIFROST_DATA_DIR=/tmp/a"),
            std::ffi::OsString::from(format!(
                "{EXTERNAL_CLI_WORKER_BOOTSTRAP_RUNS_ROOT_ENV}=/tmp/a/runs"
            )),
        ]);
        assert_eq!(data_dir, Some(PathBuf::from("/tmp/a")));
        assert_eq!(runs_root, Some(PathBuf::from("/tmp/a/runs")));

        assert_eq!(
            extract_flag_value(
                &[
                    "bifrost".to_string(),
                    "auxiliary-worker".to_string(),
                    "--data-dir=/tmp/b".to_string(),
                    "--kind".to_string(),
                    "im_gateway".to_string(),
                ],
                "--data-dir"
            ),
            Some("/tmp/b")
        );
        assert_eq!(
            extract_flag_value(&["bifrost".to_string(), "--kind=".to_string()], "--kind"),
            None
        );

        assert!(!is_external_runner_worker_invocation(
            &[
                "python3".to_string(),
                "agent".to_string(),
                "external-runner-worker".to_string()
            ],
            Some(Path::new("/usr/bin/python3"))
        ));
        assert!(parse_auxiliary_worker_invocation(
            &["python3".to_string(), "auxiliary-worker".to_string()],
            Some(Path::new("/usr/bin/python3"))
        )
        .is_none());
        assert!(!windows_path_is_within(Path::new(r"C:\Foo"), Path::new("")));
        assert_eq!(
            windows_parent_dir(Path::new(r"C:\bifrost-desktop.exe")),
            None
        );
        assert!(!exe_belongs_to_desktop_app(
            Path::new(r"C:\Windows\System32\cmd.exe"),
            Path::new(r"C:\bifrost-desktop.exe")
        ));
        assert!(exe_belongs_to_desktop_app(
            Path::new(r"c:\users\u\appdata\local\bifrost\bifrost-desktop.exe"),
            Path::new(r"C:\Users\u\AppData\Local\Bifrost\bifrost-desktop.exe")
        ));
        assert!(paths_equivalent(
            Path::new(r"C:\Users\U\.bifrost"),
            Path::new("c:/users/u/.bifrost")
        ));
        assert!(is_windows_style_path(Path::new("C:/Users/u")));
        assert!(path_is_within_dir(
            Path::new(r"C:\Users\u\.bifrost\im-gateway\runs"),
            Path::new(r"c:\users\u\.bifrost")
        ));
        assert!(exe_belongs_to_desktop_app(
            Path::new("/opt/bifrost/bifrost-desktop"),
            Path::new("/opt/bifrost/bifrost-desktop")
        ));
        assert!(!exe_belongs_to_desktop_app(
            Path::new("/usr/bin/zsh"),
            Path::new("/Applications/Bifrost.app")
        ));
        assert_eq!(
            SelfTerminationRisk::ExternalWorkerEnv.admin_port_hint(),
            None
        );
        assert!(SelfTerminationRisk::ExternalWorkerEnv
            .describe()
            .contains("BIFROST_EXTERNAL_CLI_WORKER"));
        assert!(SelfTerminationRisk::AuxiliaryWorkerAncestor {
            pid: 7,
            kind: None,
            admin_port: None,
        }
        .describe()
        .contains("PID 7"));
        assert!(SelfTerminationRisk::ExternalRunnerWorkerAncestor { pid: 8 }
            .describe()
            .contains("PID 8"));
    }

    #[test]
    fn resolve_self_termination_risk_ignores_stale_worker_env_only_when_all_three_safety_preconditions_hold(
    ) {
        let offline_target = ProcessTreeTarget {
            data_dir: PathBuf::from("/Users/u/.bifrost"),
            default_data_dir: Some(PathBuf::from("/Users/u/.bifrost")),
            target_core_pids: vec![],
            target_desktop_app_path: Some(PathBuf::from("/Applications/Bifrost.app")),
            has_live_target_runtime: false,
        };
        let live_target = ProcessTreeTarget {
            has_live_target_runtime: true,
            ..offline_target.clone()
        };

        let clean_detached_tree = map(vec![
            node(1, None, Some("/sbin/launchd"), &["launchd"]),
            node(10, Some(1), Some("/usr/bin/python3"), &["python3"]),
            node(
                20,
                Some(10),
                Some("/usr/local/bin/bifrost"),
                &["bifrost", "upgrade"],
            ),
        ]);

        // 1. All 3 preconditions met: complete snapshot + no Bifrost ancestor + no live runtime
        //    => stale BIFROST_EXTERNAL_CLI_WORKER marker is safely ignored.
        assert_eq!(
            resolve_self_termination_risk(Some((20, &clean_detached_tree)), &offline_target, true),
            None
        );

        // 2. Live target runtime present => MUST still delegate via ExternalWorkerEnv.
        assert_eq!(
            resolve_self_termination_risk(Some((20, &clean_detached_tree)), &live_target, true),
            Some(SelfTerminationRisk::ExternalWorkerEnv)
        );

        // 3. Snapshot collection failed (None) => fail-closed when env marker is set,
        //    and None when env marker is unset.
        assert_eq!(
            resolve_self_termination_risk(None, &offline_target, true),
            Some(SelfTerminationRisk::ExternalWorkerEnv)
        );
        assert_eq!(
            resolve_self_termination_risk(None, &offline_target, false),
            None
        );

        // 4. Incomplete snapshots (missing self, missing parent on Unix, cycle, depth overflow)
        //    => MUST fail closed even when target runtime is offline.
        let empty_tree = HashMap::new();
        assert_eq!(
            resolve_self_termination_risk_with_root_policy(
                Some((20, &empty_tree)),
                &offline_target,
                true,
                true,
            ),
            Some(SelfTerminationRisk::ExternalWorkerEnv)
        );

        let missing_parent_tree = map(vec![
            node(10, Some(999), Some("/bin/sh"), &["sh"]),
            node(
                20,
                Some(10),
                Some("/usr/local/bin/bifrost"),
                &["bifrost", "upgrade"],
            ),
        ]);
        assert_eq!(
            resolve_self_termination_risk_with_root_policy(
                Some((20, &missing_parent_tree)),
                &offline_target,
                true,
                true,
            ),
            Some(SelfTerminationRisk::ExternalWorkerEnv)
        );
        // On Windows (require_root_termination = false), an exited parent PID is normal
        // for detached processes and still safely allows offline upgrade.
        assert_eq!(
            resolve_self_termination_risk_with_root_policy(
                Some((20, &missing_parent_tree)),
                &offline_target,
                true,
                false,
            ),
            None
        );

        let cyclic_tree = map(vec![
            node(10, Some(20), Some("/bin/sh"), &["sh"]),
            node(20, Some(10), Some("/bin/sh"), &["sh"]),
        ]);
        assert_eq!(
            resolve_self_termination_risk_with_root_policy(
                Some((20, &cyclic_tree)),
                &offline_target,
                true,
                true,
            ),
            Some(SelfTerminationRisk::ExternalWorkerEnv)
        );

        let mut deep_nodes = Vec::new();
        for pid in 1..=(MAX_ANCESTOR_WALK_DEPTH as u32 + 5) {
            deep_nodes.push(node(pid + 1, Some(pid), Some("/bin/sh"), &["sh"]));
        }
        deep_nodes.push(node(1, None, Some("/sbin/launchd"), &["launchd"]));
        let deep_tree = map(deep_nodes);
        assert_eq!(
            resolve_self_termination_risk_with_root_policy(
                Some((MAX_ANCESTOR_WALK_DEPTH as u32 + 6, &deep_tree)),
                &offline_target,
                true,
                true,
            ),
            Some(SelfTerminationRisk::ExternalWorkerEnv)
        );

        // 5. Active Bifrost ancestors MUST still be blocked even when target core is offline.
        let desktop_ancestor_tree = map(vec![
            node(1, None, Some("/sbin/launchd"), &["launchd"]),
            node(
                50,
                Some(1),
                Some("/Applications/Bifrost.app/Contents/MacOS/bifrost-desktop"),
                &["bifrost-desktop"],
            ),
            node(
                60,
                Some(50),
                Some("/usr/local/bin/bifrost"),
                &["bifrost", "upgrade"],
            ),
        ]);
        assert!(matches!(
            resolve_self_termination_risk(
                Some((60, &desktop_ancestor_tree)),
                &offline_target,
                true,
            ),
            Some(SelfTerminationRisk::TargetDesktopAncestor { pid: 50, .. })
        ));

        let unscoped_worker_tree = map(vec![
            node(1, None, Some("/sbin/launchd"), &["launchd"]),
            node(
                70,
                Some(1),
                Some("/usr/local/bin/bifrost"),
                &["bifrost", "agent", "external-runner-worker"],
            ),
            node(
                80,
                Some(70),
                Some("/usr/local/bin/bifrost"),
                &["bifrost", "upgrade"],
            ),
        ]);
        assert_eq!(
            resolve_self_termination_risk(Some((80, &unscoped_worker_tree)), &offline_target, true,),
            Some(SelfTerminationRisk::ExternalWorkerEnv)
        );

        // 6. Foreign worker ancestor targeting a different data_dir does not block
        //    offline upgrade of an unrelated data_dir.
        let mut foreign_worker = node(
            90,
            Some(1),
            Some("/usr/local/bin/bifrost"),
            &["bifrost", "agent", "external-runner-worker"],
        );
        foreign_worker.env_runs_root = Some(PathBuf::from("/tmp/other-bifrost/im-gateway/runs"));
        let foreign_worker_tree = map(vec![
            node(1, None, Some("/sbin/launchd"), &["launchd"]),
            foreign_worker,
            node(
                91,
                Some(90),
                Some("/usr/local/bin/bifrost"),
                &["bifrost", "upgrade"],
            ),
        ]);
        assert_eq!(
            resolve_self_termination_risk(Some((91, &foreign_worker_tree)), &offline_target, true,),
            None
        );

        // Zero parent PID terminates cleanly as root.
        let zero_parent_tree = map(vec![node(10, Some(0), Some("/bin/sh"), &["sh"])]);
        assert_eq!(
            resolve_self_termination_risk_with_root_policy(
                Some((10, &zero_parent_tree)),
                &offline_target,
                true,
                true,
            ),
            None
        );
    }

    #[test]
    fn missing_parent_and_reused_parent_pid_terminate_cleanly_on_windows_but_fail_closed_on_unix() {
        let offline_target = ProcessTreeTarget {
            data_dir: PathBuf::from(r"C:\Users\u\.bifrost"),
            default_data_dir: Some(PathBuf::from(r"C:\Users\u\.bifrost")),
            target_core_pids: vec![560],
            target_desktop_app_path: Some(PathBuf::from(
                r"C:\Users\u\AppData\Local\Bifrost\bifrost-desktop.exe",
            )),
            has_live_target_runtime: false,
        };

        // 1. Exited parent PID absent from process table: clean root on Windows,
        //    incomplete (fail-closed) on Unix.
        let exited_parent_tree = map(vec![
            node_with_start(
                7000,
                Some(6000),
                Some(500_000),
                Some(r"C:\cargo-nextest.exe"),
                &["cargo-nextest.exe"],
            ),
            node_with_start(
                8000,
                Some(7000),
                Some(510_000),
                Some(r"C:\bifrost.exe"),
                &["bifrost.exe", "upgrade"],
            ),
        ]);
        assert_eq!(
            resolve_self_termination_risk_with_root_policy(
                Some((8000, &exited_parent_tree)),
                &offline_target,
                true,
                false,
            ),
            None
        );
        assert_eq!(
            resolve_self_termination_risk_with_root_policy(
                Some((8000, &exited_parent_tree)),
                &offline_target,
                true,
                true,
            ),
            Some(SelfTerminationRisk::ExternalWorkerEnv)
        );

        // 2. Windows PID reuse cycle: wininit.exe (unreadable start_time = None) points to
        //    exited boot smss.exe PID 560, which was later reused by a younger descendant
        //    of services.exe (and even matches target_core_pids). Monotonic oldest_ancestor
        //    timestamp stops cleanly before PID 560 without entering the cycle or flagging
        //    the unrelated younger process.
        let reused_pid_cycle_tree = map(vec![
            node_with_start(
                560,
                Some(700),
                Some(600_000),
                Some(r"C:\Users\u\.local\bin\bifrost.exe"),
                &["bifrost.exe", "start"],
            ),
            node_with_start(
                620,
                Some(560),
                None,
                Some(r"C:\Windows\System32\wininit.exe"),
                &["wininit.exe"],
            ),
            node_with_start(
                700,
                Some(620),
                Some(2_000),
                Some(r"C:\Windows\System32\services.exe"),
                &["services.exe"],
            ),
            node_with_start(
                4000,
                Some(700),
                Some(500_000),
                Some(r"C:\actions-runner\Runner.Worker.exe"),
                &["Runner.Worker.exe"],
            ),
            node_with_start(
                8000,
                Some(4000),
                Some(700_000),
                Some(r"C:\bifrost.exe"),
                &["bifrost.exe", "upgrade"],
            ),
        ]);
        assert_eq!(
            resolve_self_termination_risk_with_root_policy(
                Some((8000, &reused_pid_cycle_tree)),
                &offline_target,
                true,
                false,
            ),
            None
        );
        assert_eq!(
            resolve_self_termination_risk_with_root_policy(
                Some((8000, &reused_pid_cycle_tree)),
                &offline_target,
                true,
                true,
            ),
            Some(SelfTerminationRisk::ExternalWorkerEnv)
        );

        // 3. Even on Windows (require_root_termination = false), an unverified cycle,
        //    missing self_pid, and depth truncation remain strictly fail-closed.
        let unverified_cycle = map(vec![
            node(10, Some(20), Some("a.exe"), &["a.exe"]),
            node(20, Some(10), Some("b.exe"), &["b.exe"]),
        ]);
        assert_eq!(
            resolve_self_termination_risk_with_root_policy(
                Some((20, &unverified_cycle)),
                &offline_target,
                true,
                false,
            ),
            Some(SelfTerminationRisk::ExternalWorkerEnv)
        );
        let empty = HashMap::new();
        assert_eq!(
            resolve_self_termination_risk_with_root_policy(
                Some((20, &empty)),
                &offline_target,
                true,
                false,
            ),
            Some(SelfTerminationRisk::ExternalWorkerEnv)
        );
        let mut deep_nodes = Vec::new();
        for pid in 1..=(MAX_ANCESTOR_WALK_DEPTH as u32 + 5) {
            deep_nodes.push(node(pid + 1, Some(pid), Some("sh.exe"), &["sh.exe"]));
        }
        deep_nodes.push(node(1, None, Some("System"), &["System"]));
        let deep_tree = map(deep_nodes);
        assert_eq!(
            resolve_self_termination_risk_with_root_policy(
                Some((MAX_ANCESTOR_WALK_DEPTH as u32 + 6, &deep_tree)),
                &offline_target,
                true,
                false,
            ),
            Some(SelfTerminationRisk::ExternalWorkerEnv)
        );
    }
}
