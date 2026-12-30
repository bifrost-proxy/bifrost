use std::ffi::OsString;
use std::path::{Path, PathBuf};

use bifrost_automation::local_host::{
    configured_idle_ttl, in_process_override_enabled, run_local_automation_host,
    LocalAutomationHostClient, LOCAL_AUTOMATION_HOST_SUBCOMMAND,
};
use bifrost_automation::permissions::PermissionState;
use bifrost_automation::policy::AutomationScope;
use bifrost_automation::AutomationManager;
use bifrost_core::{BifrostError, Result};
use serde_json::{json, Value};

#[path = "remote_automation_args.rs"]
mod args;
pub use args::*;

pub const DISABLE_AUTOMATION_PROMPT_ENV: &str = "BIFROST_DISABLE_AUTOMATION_PROMPT";
pub const CUA_HELPER_SUBCOMMAND: &str = "__cua-helper";
pub const CUA_HELPER_BIN_NAME: &str = "BifrostComputerUse";

pub(crate) fn parse_cua_helper_invocation_with_default<I, S>(
    args: I,
    default_dir: &Path,
) -> Option<PathBuf>
where
    I: IntoIterator<Item = S>,
    S: Into<OsString>,
{
    let mut iter = args.into_iter().map(Into::into);
    let arg0 = iter.next()?;
    let is_bundle_bin = Path::new(&arg0)
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|name| name == CUA_HELPER_BIN_NAME);

    let mut remaining: Vec<OsString> = Vec::new();
    if is_bundle_bin {
        remaining.extend(iter);
    } else {
        let first = iter.next()?;
        if first.to_str() != Some(CUA_HELPER_SUBCOMMAND) {
            return None;
        }
        remaining.extend(iter);
    }

    let mut data_dir = default_dir.to_path_buf();
    let mut idx = 0;
    while idx < remaining.len() {
        if let Some(flag) = remaining[idx].to_str() {
            if flag == "--data-dir" {
                if let Some(val) = remaining.get(idx + 1) {
                    data_dir = PathBuf::from(val);
                    idx += 2;
                    continue;
                }
            } else if let Some(val) = flag.strip_prefix("--data-dir=") {
                if !val.is_empty() {
                    data_dir = PathBuf::from(val);
                }
            }
        }
        idx += 1;
    }
    Some(data_dir)
}

/// Fast-path entrypoint when invoked as the signed macOS `Bifrost Computer Use.app`
/// helper binary (`argv[0]` ends with `BifrostComputerUse`) or via the hidden
/// `bifrost __cua-helper` subcommand. Runs before clap parsing and logging init.
pub fn run_if_cua_helper_process() {
    let Some(dir) =
        parse_cua_helper_invocation_with_default(std::env::args_os(), &bifrost_storage::data_dir())
    else {
        return;
    };

    #[cfg(target_os = "macos")]
    {
        let code =
            match bifrost_automation::computer::macos_helper_app::run_macos_cua_helper_app(&dir) {
                Ok(()) => 0,
                Err(e) => {
                    eprintln!("bifrost __cua-helper: {e}");
                    1
                }
            };
        std::process::exit(code);
    }

    #[cfg(not(target_os = "macos"))]
    {
        let _ = dir;
        eprintln!("error: Bifrost Computer Use.app helper is only supported on macOS");
        std::process::exit(1);
    }
}

pub(crate) fn parse_local_automation_host_invocation_with_default<I, S>(
    args: I,
    default_dir: &Path,
) -> Option<(PathBuf, Option<u64>)>
where
    I: IntoIterator<Item = S>,
    S: Into<OsString>,
{
    let mut iter = args.into_iter().map(Into::into);
    let _arg0 = iter.next()?;
    let first = iter.next()?;
    if first.to_str() != Some(LOCAL_AUTOMATION_HOST_SUBCOMMAND) {
        return None;
    }

    let remaining: Vec<OsString> = iter.collect();
    let mut data_dir = default_dir.to_path_buf();
    let mut idle_ttl_secs: Option<u64> = None;
    let mut idx = 0;
    while idx < remaining.len() {
        if let Some(flag) = remaining[idx].to_str() {
            if flag == "--data-dir" {
                if let Some(val) = remaining.get(idx + 1) {
                    data_dir = PathBuf::from(val);
                    idx += 2;
                    continue;
                }
            } else if let Some(val) = flag.strip_prefix("--data-dir=") {
                if !val.is_empty() {
                    data_dir = PathBuf::from(val);
                }
            } else if flag == "--idle-ttl-secs" {
                if let Some(val) = remaining.get(idx + 1).and_then(|v| v.to_str()) {
                    idle_ttl_secs = val.trim().parse::<u64>().ok();
                    idx += 2;
                    continue;
                }
            } else if let Some(val) = flag.strip_prefix("--idle-ttl-secs=") {
                idle_ttl_secs = val.trim().parse::<u64>().ok();
            }
        }
        idx += 1;
    }
    Some((data_dir, idle_ttl_secs))
}

pub(crate) fn build_local_automation_host_command(
    exe: &Path,
    data_dir: &Path,
) -> std::process::Command {
    let mut cmd = std::process::Command::new(exe);
    cmd.arg(LOCAL_AUTOMATION_HOST_SUBCOMMAND)
        .arg("--data-dir")
        .arg(data_dir)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NEW_PROCESS_GROUP | DETACHED_PROCESS | CREATE_NO_WINDOW);
    }
    cmd
}

pub(crate) fn run_local_automation_host_from_args<I, S>(args: I, default_dir: &Path) -> Option<i32>
where
    I: IntoIterator<Item = S>,
    S: Into<OsString>,
{
    let (dir, idle_secs) = parse_local_automation_host_invocation_with_default(args, default_dir)?;
    bifrost_storage::set_data_dir(dir.clone());
    let code = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|e| format!("runtime init failed: {e}"))
        .and_then(|rt| {
            rt.block_on(run_local_automation_host(
                dir,
                configured_idle_ttl(idle_secs),
            ))
            .map_err(|e| e.to_string())
        }) {
        Ok(()) => 0,
        Err(err) => {
            eprintln!("bifrost {LOCAL_AUTOMATION_HOST_SUBCOMMAND}: {err}");
            1
        }
    };
    Some(code)
}

/// Fast-path entrypoint when invoked as the hidden background local automation host
/// (`bifrost __automation-host --data-dir <dir>`). Must run after crypto provider init and
/// before clap parsing / update checks so stdin/stdout stay silent and detached.
pub fn run_if_local_automation_host_process() {
    if let Some(code) =
        run_local_automation_host_from_args(std::env::args_os(), &bifrost_storage::data_dir())
    {
        std::process::exit(code);
    }
}

fn should_auto_spawn_local_host() -> bool {
    !cfg!(test) && !in_process_override_enabled()
}

fn spawn_local_automation_host_process(data_dir: &Path) -> bifrost_automation::config::Result<()> {
    let exe = std::env::current_exe().map_err(bifrost_automation::config::AutomationError::Io)?;
    build_local_automation_host_command(&exe, data_dir)
        .spawn()
        .map_err(bifrost_automation::config::AutomationError::Io)?;
    Ok(())
}

pub(crate) fn repl_should_spawn_host(op: &str, payload: &Value) -> bool {
    op != "repl_docs"
        && !payload
            .get("close")
            .and_then(Value::as_bool)
            .unwrap_or(false)
}

pub(crate) fn computer_should_spawn_host(op: &str, payload: &Value) -> bool {
    match op {
        "status" | "apps" | "windows" | "clipboard_get" => false,
        "abort" => !payload
            .get("reset")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        _ => true,
    }
}

pub(crate) fn browser_should_spawn_host(op: &str, payload: &Value) -> bool {
    match op {
        "status" | "profiles" | "tabs" | "release_tab" => false,
        "history" => payload
            .get("scope")
            .and_then(Value::as_str)
            .map(|s| !s.eq_ignore_ascii_case("browser"))
            .unwrap_or(true),
        _ => true,
    }
}

async fn resolve_local_host_client(
    data_dir: &Path,
    should_spawn: bool,
) -> Result<Option<LocalAutomationHostClient>> {
    if in_process_override_enabled() {
        return Ok(None);
    }
    if let Some(client) = LocalAutomationHostClient::connect_live(data_dir).await {
        return Ok(Some(client));
    }
    if should_spawn && should_auto_spawn_local_host() {
        let client = LocalAutomationHostClient::connect_or_spawn(
            data_dir,
            spawn_local_automation_host_process,
        )
        .await
        .map_err(|e| BifrostError::Config(e.to_string()))?;
        return Ok(Some(client));
    }
    Ok(None)
}

pub fn parse_batch_steps(raw: &str, domain: &str) -> Result<Value> {
    let parsed: Value = serde_json::from_str(raw).map_err(|e| {
        BifrostError::Config(format!("invalid --steps JSON for {domain} batch: {e}"))
    })?;
    if !parsed.is_array() {
        return Err(BifrostError::Config(format!(
            "--steps for {domain} batch must be a JSON array"
        )));
    }
    Ok(parsed)
}

pub fn build_computer_remote_args(action: &RemoteComputerAction) -> (String, Value) {
    use RemoteComputerAction as A;
    match action {
        A::Status { verbose } => {
            let mut payload = json!({});
            if *verbose {
                payload["verbose"] = json!(true);
            }
            ("status".into(), payload)
        }
        A::Apps { include_installed } => (
            "apps".into(),
            json!({ "include_installed": include_installed }),
        ),
        A::Windows { app } => ("windows".into(), json!({ "app": app })),
        A::State(a) => {
            let mut payload = json!({
                "app": a.app, "pid": a.pid, "disable_diff": a.disable_diff,
                "include_screenshot": a.include_screenshot, "window_id": a.window_id,
                "query": a.query, "max_depth": a.max_depth, "max_nodes": a.max_nodes,
                "include_document_text": a.include_document_text,
            });
            if a.include_snapshot {
                payload["include_snapshot"] = json!(true);
            }
            if a.include_menu_bar {
                payload["include_menu_bar"] = json!(true);
            }
            if a.interactive_only {
                payload["interactive_only"] = json!(true);
            }
            ("state".into(), payload)
        }
        A::Screenshot(a) => {
            let inferred_format = a.format.clone().or_else(|| {
                a.output
                    .as_deref()
                    .and_then(|p| Path::new(p).extension().and_then(|e| e.to_str()))
                    .and_then(|ext| match ext.to_ascii_lowercase().as_str() {
                        "png" => Some("png".to_string()),
                        "jpg" | "jpeg" => Some("jpeg".to_string()),
                        _ => None,
                    })
            });
            let mut payload = json!({
                "window_id": a.window_id, "app": a.app, "display_index": a.display_index,
                "all_displays": a.all_displays,
            });
            if let Some(fmt) = inferred_format {
                payload["format"] = json!(fmt);
            }
            if let Some(reg) = a.region.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                payload["region"] = json!(reg);
            }
            if let Some(mw) = a.max_width {
                payload["max_width"] = json!(mw);
            }
            ("screenshot".into(), payload)
        }
        A::Activate { app } => ("activate".into(), json!({ "app": app })),
        A::LaunchApp { app } => ("launch_app".into(), json!({ "app": app })),
        A::MouseMove(a) => (
            "mouse_move".into(),
            json!({
                "element_index": a.element_index, "x": a.x, "y": a.y,
                "dx": a.dx, "dy": a.dy, "relative": a.relative,
                "coordinate_space": a.coordinate_space,
            }),
        ),
        A::WindowManage(a) => (
            "window_manage".into(),
            json!({
                "window_id": a.window_id, "app": a.app, "focus": a.focus,
                "x": a.x, "y": a.y, "width": a.width, "height": a.height,
                "action": a.action,
            }),
        ),
        A::Click(a) => {
            let mut payload = json!({
                "element_index": a.element_index, "x": a.x, "y": a.y, "button": a.button,
                "click_count": a.click_count, "app": a.app,
                "coordinate_space": a.coordinate_space, "prefer_ax": a.prefer_ax.unwrap_or(!a.no_ax_press),
                "modifiers": a.modifiers, "duration_ms": a.duration_ms,
            });
            if let Some(sid) = &a.snapshot_id {
                payload["snapshot_id"] = json!(sid);
            }
            ("click".into(), payload)
        }
        A::SetValue(a) => (
            "set_value".into(),
            json!({ "element_index": a.element_index, "value": a.value, "app": a.app }),
        ),
        A::PerformAction(a) => (
            "perform_action".into(),
            json!({ "element_index": a.element_index, "action": a.action, "app": a.app }),
        ),
        A::PerformSecondaryAction(a) => (
            "perform_secondary_action".into(),
            json!({ "element_index": a.element_index, "action": a.action, "app": a.app }),
        ),
        A::SelectText(a) => (
            "select_text".into(),
            json!({
                "element_index": a.element_index, "text": a.text, "prefix": a.prefix,
                "suffix": a.suffix, "start": a.start, "length": a.length,
                "selection_type": a.selection_type, "app": a.app,
            }),
        ),
        A::TypeText { text, app } => ("type_text".into(), json!({ "text": text, "app": app })),
        A::PressKey(a) => (
            "press_key".into(),
            json!({ "key": a.key, "app": a.app, "duration_ms": a.duration_ms, "action": a.action }),
        ),
        A::KeyDown { key, app } => ("key_down".into(), json!({ "key": key, "app": app })),
        A::KeyUp { key, app } => ("key_up".into(), json!({ "key": key, "app": app })),
        A::Scroll(a) => (
            "scroll".into(),
            json!({
                "direction": a.direction, "amount": a.amount, "element_index": a.element_index,
                "x": a.x, "y": a.y, "unit": a.unit, "pages": a.pages,
                "coordinate_space": a.coordinate_space, "app": a.app,
            }),
        ),
        A::Drag(a) => (
            "drag".into(),
            json!({
                "from_x": a.from_x, "from_y": a.from_y, "to_x": a.to_x, "to_y": a.to_y,
                "steps": a.steps, "duration_ms": a.duration_ms, "coordinate_space": a.coordinate_space,
            }),
        ),
        A::DragStart(a) => (
            "drag_start".into(),
            json!({
                "x": a.x, "y": a.y, "coordinate_space": a.coordinate_space,
                "modifiers": a.modifiers,
            }),
        ),
        A::DragMove(a) => (
            "drag_move".into(),
            json!({
                "x": a.x, "y": a.y, "steps": a.steps, "duration_ms": a.duration_ms,
                "coordinate_space": a.coordinate_space, "modifiers": a.modifiers,
            }),
        ),
        A::DragEnd(a) => (
            "drag_end".into(),
            json!({
                "x": a.x, "y": a.y, "coordinate_space": a.coordinate_space,
                "modifiers": a.modifiers,
            }),
        ),
        A::ClipboardGet => ("clipboard_get".into(), json!({})),
        A::ClipboardSet(a) => (
            "clipboard_set".into(),
            json!({ "text": a.text, "html": a.html, "markdown": a.markdown }),
        ),
        A::Paste(a) => (
            "paste".into(),
            json!({ "text": a.text, "app": a.app, "html": a.html, "markdown": a.markdown }),
        ),
        A::Batch(a) => {
            let steps = parse_batch_steps(&a.steps, "computer").unwrap_or_else(|_| json!(a.steps));
            (
                "batch".into(),
                json!({
                    "steps": steps,
                    "stop_on_error": a.stop_on_error && !a.continue_on_error,
                }),
            )
        }
        A::ApproveApp(a) => (
            "approve_app".into(),
            json!({ "app": a.app, "mode": a.mode }),
        ),
        A::DenyApp { app } => ("deny_app".into(), json!({ "app": app })),
        A::ClearAppApproval { app } => ("clear_app_approval".into(), json!({ "app": app })),
        A::Abort { reset, reason } => ("abort".into(), json!({ "reset": reset, "reason": reason })),
    }
}

pub fn build_browser_remote_args(
    action: &RemoteBrowserAction,
    endpoint: Option<&str>,
) -> Result<(String, Value)> {
    use RemoteBrowserAction as B;
    let (op, mut payload) = match action {
        B::Status { verbose } => {
            let mut payload = json!({});
            if *verbose {
                payload["verbose"] = json!(true);
            }
            ("status".into(), payload)
        }
        B::Launch {
            url,
            isolated_profile,
            profile_dir,
            profile_directory,
        } => {
            let mut body = json!({ "url": url });
            if *isolated_profile {
                body["isolated_profile"] = json!(true);
            }
            if let Some(dir) = profile_dir {
                body["profile_dir"] = json!(dir);
            }
            if let Some(dir) = profile_directory {
                body["profile_directory"] = json!(dir);
            }
            ("launch".into(), body)
        }
        B::Tabs { claimed_only } => ("tabs".into(), json!({ "claimed_only": claimed_only })),
        B::Profiles => ("profiles".into(), json!({})),
        B::ClaimTab { tab_id } => ("claim_tab".into(), json!({ "tab_id": tab_id })),
        B::ReleaseTab { tab_id } => ("release_tab".into(), json!({ "tab_id": tab_id })),
        B::FinalizeTabs => ("finalize_tabs".into(), json!({})),
        B::OpenTab { url } => ("open_tab".into(), json!({ "url": url })),
        B::CloseTab { tab_id } => ("close_tab".into(), json!({ "tab_id": tab_id })),
        B::ActivateTab { tab_id } => ("activate_tab".into(), json!({ "tab_id": tab_id })),
        B::Navigate(a) => (
            "navigate".into(),
            json!({ "url": a.url, "tab_id": a.tab_id, "wait_until": a.wait_until, "timeout_ms": a.timeout_ms }),
        ),
        B::Back { tab_id } => ("back".into(), json!({ "tab_id": tab_id })),
        B::Forward { tab_id } => ("forward".into(), json!({ "tab_id": tab_id })),
        B::History(a) => (
            "history".into(),
            json!({
                "scope": a.scope,
                "query": a.query,
                "limit": a.limit,
                "tab_id": a.tab_id,
            }),
        ),
        B::Reload(a) => (
            "reload".into(),
            json!({ "ignore_cache": a.ignore_cache, "wait_until": a.wait_until, "tab_id": a.tab_id }),
        ),
        B::SetViewport(a) => (
            "set_viewport".into(),
            json!({
                "width": a.width, "height": a.height,
                "device_scale_factor": a.device_scale_factor, "mobile": a.mobile,
                "color_scheme": a.color_scheme, "reset": a.reset, "tab_id": a.tab_id,
            }),
        ),
        B::PrintPdf(a) => (
            "print_pdf".into(),
            json!({
                "landscape": a.landscape, "print_background": !a.no_background,
                "paper_width": a.paper_width, "paper_height": a.paper_height,
                "tab_id": a.tab_id,
            }),
        ),
        B::State(a) => {
            let mut payload = json!({
                "tab_id": a.tab_id, "disable_diff": a.disable_diff, "include_screenshot": a.include_screenshot,
                "query": a.query, "max_depth": a.max_depth, "max_nodes": a.max_nodes,
            });
            if a.include_snapshot {
                payload["include_snapshot"] = json!(true);
            }
            if a.interactive_only {
                payload["interactive_only"] = json!(true);
            }
            ("state".into(), payload)
        }
        B::ExtractContent(a) => {
            let mut p = json!({
                "selector": a.selector, "max_chars": a.max_chars,
                "full_page": a.full_page, "tab_id": a.tab_id,
            });
            if let Some(fmt) = a.format.as_deref() {
                p["format"] = json!(fmt);
            }
            ("extract_content".into(), p)
        }
        B::Downloads(a) => (
            "downloads".into(),
            json!({ "download_dir": a.download_dir, "wait_ms": a.wait_ms, "tab_id": a.tab_id }),
        ),
        B::Cookies(a) => (
            "cookies".into(),
            json!({
                "action": a.action, "name": a.name, "value": a.value,
                "url": a.url, "domain": a.domain, "all": a.all, "tab_id": a.tab_id,
            }),
        ),
        B::Storage(a) => (
            "storage".into(),
            json!({
                "kind": a.kind, "action": a.action, "key": a.key,
                "value": a.value, "tab_id": a.tab_id,
            }),
        ),
        B::Screenshot(a) => {
            let mut payload = json!({ "tab_id": a.tab_id, "full_page": a.full_page });
            if let Some(reg) = a.region.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                payload["region"] = json!(reg);
            }
            if let Some(mw) = a.max_width {
                payload["max_width"] = json!(mw);
            }
            ("screenshot".into(), payload)
        }
        B::Click(a) => {
            let mut payload = json!({
                "tab_id": a.tab_id, "element_index": a.element_index, "selector": a.selector,
                "x": a.x, "y": a.y, "button": a.button, "click_count": a.click_count,
                "force": a.force,
            });
            if let Some(sid) = &a.snapshot_id {
                payload["snapshot_id"] = json!(sid);
            }
            if let Some(cs) = &a.coordinate_space {
                payload["coordinate_space"] = json!(cs);
            }
            if let Some(shid) = &a.screenshot_id {
                payload["screenshot_id"] = json!(shid);
            }
            ("click".into(), payload)
        }
        B::TypeText(a) => {
            let mut payload = json!({
                "text": a.text,
                "tab_id": a.tab_id,
                "element_index": a.element_index,
                "selector": a.selector,
            });
            if a.dispatch_key_events {
                payload["dispatch_key_events"] = json!(true);
            }
            ("type_text".into(), payload)
        }
        B::SelectText(a) => (
            "select_text".into(),
            json!({"element_index":a.element_index,"selector":a.selector,"text":a.text,
                "prefix":a.prefix,"suffix":a.suffix,"selection_type":a.selection_type,"tab_id":a.tab_id}),
        ),
        B::SetValue(a) => (
            "set_value".into(),
            json!({
                "element_index": a.element_index, "selector": a.selector,
                "value": a.value, "tab_id": a.tab_id, "force": a.force,
            }),
        ),
        B::Hover(a) => {
            let mut payload = json!({
                "element_index": a.element_index, "selector": a.selector,
                "x": a.x, "y": a.y, "tab_id": a.tab_id, "force": a.force,
            });
            if let Some(sid) = &a.snapshot_id {
                payload["snapshot_id"] = json!(sid);
            }
            if let Some(cs) = &a.coordinate_space {
                payload["coordinate_space"] = json!(cs);
            }
            if let Some(shid) = &a.screenshot_id {
                payload["screenshot_id"] = json!(shid);
            }
            ("hover".into(), payload)
        }
        B::Drag(a) => {
            let mut payload = json!({
                "from_element_index": a.from_element_index, "from_selector": a.from_selector,
                "from_x": a.from_x, "from_y": a.from_y, "to_element_index": a.to_element_index,
                "to_selector": a.to_selector, "to_x": a.to_x, "to_y": a.to_y,
                "steps": a.steps, "duration_ms": a.duration_ms, "tab_id": a.tab_id,
            });
            if let Some(sid) = &a.snapshot_id {
                payload["snapshot_id"] = json!(sid);
            }
            if let Some(cs) = &a.coordinate_space {
                payload["coordinate_space"] = json!(cs);
            }
            if let Some(shid) = &a.screenshot_id {
                payload["screenshot_id"] = json!(shid);
            }
            ("drag".into(), payload)
        }
        B::SelectOption(a) => (
            "select_option".into(),
            json!({
                "element_index": a.element_index, "selector": a.selector, "value": a.value,
                "label": a.label, "index": a.index, "tab_id": a.tab_id, "force": a.force,
            }),
        ),
        B::UploadFile(a) => (
            "upload_file".into(),
            json!({ "element_index": a.element_index, "selector": a.selector, "files": a.files, "tab_id": a.tab_id }),
        ),
        B::HandleDialog(a) => (
            "handle_dialog".into(),
            json!({ "accept": a.accept.unwrap_or(!a.dismiss), "prompt_text": a.prompt_text, "tab_id": a.tab_id }),
        ),
        B::WaitFor(a) => (
            "wait_for".into(),
            json!({
                "selector": a.selector, "text": a.text, "network_idle": a.network_idle,
                "timeout_ms": a.timeout_ms, "tab_id": a.tab_id,
            }),
        ),
        B::WaitForResponse(a) => (
            "wait_for_response".into(),
            json!({
                "url_pattern": a.url_pattern, "status": a.status,
                "include_body": a.include_body, "timeout_ms": a.timeout_ms,
                "tab_id": a.tab_id,
            }),
        ),
        B::Console(a) => (
            "console".into(),
            json!({ "level": a.level, "clear": a.clear, "tab_id": a.tab_id }),
        ),
        B::PressKey {
            key,
            tab_id,
            element_index,
            selector,
        } => (
            "press_key".into(),
            json!({ "key": key, "tab_id": tab_id, "element_index": element_index, "selector": selector }),
        ),
        B::Scroll(a) => {
            let mut payload = json!({
                "direction": a.direction, "amount": a.amount, "tab_id": a.tab_id,
                "element_index": a.element_index, "selector": a.selector, "x": a.x, "y": a.y,
            });
            if let Some(sid) = &a.snapshot_id {
                payload["snapshot_id"] = json!(sid);
            }
            if let Some(cs) = &a.coordinate_space {
                payload["coordinate_space"] = json!(cs);
            }
            if let Some(shid) = &a.screenshot_id {
                payload["screenshot_id"] = json!(shid);
            }
            ("scroll".into(), payload)
        }
        B::Eval { expression, tab_id } => (
            "eval".into(),
            json!({ "expression": expression, "tab_id": tab_id }),
        ),
        B::Batch(a) => {
            let steps = parse_batch_steps(&a.steps, "browser")?;
            (
                "batch".into(),
                json!({
                    "steps": steps,
                    "stop_on_error": a.stop_on_error && !a.continue_on_error,
                }),
            )
        }
        B::Cdp(a) => {
            let parsed: Value = serde_json::from_str(&a.params).map_err(|e| {
                BifrostError::Config(format!("invalid --params JSON for browser cdp: {e}"))
            })?;
            (
                "cdp".into(),
                json!({ "method": a.method, "params": parsed, "tab_id": a.tab_id }),
            )
        }
    };
    if let Some(ep) = endpoint {
        payload["endpoint"] = json!(ep);
    }
    Ok((op, payload))
}

pub fn build_repl_remote_args(args: &RemoteReplArgs) -> Result<(String, Value)> {
    build_repl_remote_args_with_reader(args, Some(std::io::stdin()))
}

pub(crate) fn build_repl_remote_args_with_reader<R: std::io::Read>(
    args: &RemoteReplArgs,
    stdin_reader: Option<R>,
) -> Result<(String, Value)> {
    if let Some(topic) = args.docs.as_deref() {
        return Ok(("repl_docs".into(), json!({ "topic": topic })));
    }

    let code = if let Some(inline) = args.code.as_ref() {
        Some(inline.clone())
    } else if let Some(path) = args.file.as_ref() {
        let content = std::fs::read_to_string(path).map_err(|e| {
            BifrostError::Config(format!(
                "failed to read repl --file {}: {e}",
                path.display()
            ))
        })?;
        Some(content)
    } else if !args.reset && !args.close {
        let mut buf = String::new();
        if let Some(mut reader) = stdin_reader {
            reader
                .read_to_string(&mut buf)
                .map_err(|e| BifrostError::Config(format!("failed to read repl stdin: {e}")))?;
        }
        if buf.trim().is_empty() {
            return Err(BifrostError::Config(
                "provide --code, --file, JavaScript on stdin, --reset, --close, or --docs"
                    .to_string(),
            ));
        }
        Some(buf)
    } else {
        None
    };

    let mut payload = json!({
        "session_id": args.session,
        "reset": args.reset,
        "close": args.close,
        "timeout_ms": args.timeout_ms,
    });
    if let Some(src) = code {
        payload["code"] = json!(src);
    }
    if args.include_docs {
        payload["include_docs"] = json!(true);
    }
    if let Some(ep) = args.endpoint.as_deref() {
        payload["endpoint"] = json!(ep);
    }
    Ok(("repl".into(), payload))
}

fn map_automation_err(err: bifrost_automation::config::AutomationError) -> BifrostError {
    BifrostError::Config(err.to_structured().to_compact_json())
}

fn batch_failure_error(domain: &str, result: &Value) -> Option<BifrostError> {
    if result.get("ok").and_then(Value::as_bool) != Some(false) {
        return None;
    }
    let completed = result.get("completed").and_then(Value::as_u64).unwrap_or(0);
    let total = result.get("total").and_then(Value::as_u64).unwrap_or(0);
    let failed_index = result.get("failed_index").and_then(Value::as_u64);
    let err = bifrost_automation::error::StructuredAutomationError::new(
        "BATCH_PARTIAL_FAILURE",
        domain,
        true,
        format!("{domain} batch failed ({completed}/{total} steps succeeded)"),
        Some(
            "Inspect stdout `results` and `skipped_indices` to resume from the failed step."
                .to_string(),
        ),
        Some(json!({
            "completed": completed,
            "total": total,
            "failed_index": failed_index,
            "skipped_indices": result.get("skipped_indices").cloned().unwrap_or_else(|| json!([])),
        })),
    );
    Some(BifrostError::Config(err.to_compact_json()))
}

pub async fn handle_local_repl(args: &RemoteReplArgs) -> Result<()> {
    handle_local_repl_in(&bifrost_storage::data_dir(), args).await
}

pub(crate) async fn execute_local_repl_in(data_dir: &Path, args: &RemoteReplArgs) -> Result<Value> {
    let (op, payload) = build_repl_remote_args(args)?;
    if op == "repl_docs" {
        let mgr = AutomationManager::new(data_dir.to_path_buf(), None);
        return Ok(mgr.repl_docs(
            payload.get("topic").and_then(Value::as_str),
            AutomationScope::Control,
            AutomationScope::Control,
        ));
    }

    if let Some(client) =
        resolve_local_host_client(data_dir, repl_should_spawn_host(&op, &payload)).await?
    {
        return client
            .execute_repl(&payload)
            .await
            .map_err(map_automation_err);
    }

    let mgr = AutomationManager::new(data_dir.to_path_buf(), None);
    mgr.execute_repl(&payload, AutomationScope::Control, AutomationScope::Control)
        .await
        .map_err(map_automation_err)
}

pub async fn handle_local_repl_in(data_dir: &Path, args: &RemoteReplArgs) -> Result<()> {
    let result = execute_local_repl_in(data_dir, args).await?;
    let rendered = serde_json::to_string_pretty(&result)
        .map_err(|e| BifrostError::Config(format!("format json: {e}")))?;
    write_stdout_line_ignoring_broken_pipe(&rendered)?;
    Ok(())
}

fn local_agents_diagnostics_summary() -> Value {
    let agents = bifrost_automation::agent_mcp::probe_local_agents();
    let detected = agents.iter().filter(|a| a.detected).count();
    let registered = agents.iter().filter(|a| a.registered).count();
    json!({
        "detected_count": detected,
        "registered_count": registered,
        "agents": agents,
    })
}

pub async fn handle_local_computer(args: &RemoteComputerArgs) -> Result<()> {
    handle_local_computer_in(&bifrost_storage::data_dir(), args).await
}

pub(crate) async fn execute_local_computer_in(
    data_dir: &Path,
    args: &RemoteComputerArgs,
) -> Result<Value> {
    if let RemoteComputerAction::Batch(batch_args) = &args.action {
        parse_batch_steps(&batch_args.steps, "computer")?;
    }
    let (op, payload) = build_computer_remote_args(&args.action);
    let mut result = if let Some(client) =
        resolve_local_host_client(data_dir, computer_should_spawn_host(&op, &payload)).await?
    {
        client
            .execute_computer(&op, &payload)
            .await
            .map_err(map_automation_err)?
    } else {
        let mgr = AutomationManager::new(data_dir.to_path_buf(), None);
        mgr.execute_computer(&op, &payload, AutomationScope::Control)
            .map_err(map_automation_err)?
    };

    if matches!(args.action, RemoteComputerAction::Status { verbose: true }) {
        if let Some(obj) = result.as_object_mut() {
            obj.insert(
                "local_agents".to_string(),
                local_agents_diagnostics_summary(),
            );
        }
    }

    if let RemoteComputerAction::Screenshot(shot_args) = &args.action {
        if let Some(path) = shot_args.output.as_deref() {
            write_screenshot_if_present(&mut result, path)?;
        }
    }

    Ok(result)
}

pub(crate) fn write_to_ignoring_broken_pipe<W: std::io::Write>(
    writer: &mut W,
    text: &str,
    trailing_newline: bool,
) -> Result<()> {
    let write_res = if trailing_newline {
        writeln!(writer, "{text}")
    } else {
        writer.write_all(text.as_bytes())
    };
    match write_res.and_then(|()| writer.flush()) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::BrokenPipe => Ok(()),
        Err(err) => Err(BifrostError::Io(err)),
    }
}

pub(crate) fn write_stdout_ignoring_broken_pipe(text: &str) -> Result<()> {
    let mut out = std::io::stdout().lock();
    write_to_ignoring_broken_pipe(&mut out, text, false)
}

pub(crate) fn write_stdout_line_ignoring_broken_pipe(line: &str) -> Result<()> {
    let mut out = std::io::stdout().lock();
    write_to_ignoring_broken_pipe(&mut out, line, true)
}

pub async fn handle_local_computer_in(data_dir: &Path, args: &RemoteComputerArgs) -> Result<()> {
    let result = execute_local_computer_in(data_dir, args).await?;
    let rendered = serde_json::to_string_pretty(&result)
        .map_err(|e| BifrostError::Config(format!("format json: {e}")))?;
    write_stdout_line_ignoring_broken_pipe(&rendered)?;
    if matches!(args.action, RemoteComputerAction::Batch(_)) {
        if let Some(err) = batch_failure_error("computer_use", &result) {
            return Err(err);
        }
    }
    Ok(())
}

pub async fn handle_local_browser(args: &RemoteBrowserArgs) -> Result<()> {
    handle_local_browser_in(&bifrost_storage::data_dir(), args).await
}

pub(crate) async fn execute_local_browser_in(
    data_dir: &Path,
    args: &RemoteBrowserArgs,
) -> Result<Value> {
    let (op, payload) = build_browser_remote_args(&args.action, args.endpoint.as_deref())?;
    let mut result = if let Some(client) =
        resolve_local_host_client(data_dir, browser_should_spawn_host(&op, &payload)).await?
    {
        client
            .execute_browser(&op, &payload)
            .await
            .map_err(map_automation_err)?
    } else {
        let mgr = AutomationManager::new(data_dir.to_path_buf(), None);
        mgr.execute_browser(&op, &payload, AutomationScope::Control)
            .await
            .map_err(map_automation_err)?
    };

    if matches!(args.action, RemoteBrowserAction::Status { verbose: true }) {
        if let Some(obj) = result.as_object_mut() {
            obj.insert(
                "local_agents".to_string(),
                local_agents_diagnostics_summary(),
            );
        }
    }

    write_browser_action_output_if_present(&args.action, &mut result)?;
    Ok(result)
}

pub async fn handle_local_browser_in(data_dir: &Path, args: &RemoteBrowserArgs) -> Result<()> {
    let result = execute_local_browser_in(data_dir, args).await?;
    let rendered = serde_json::to_string_pretty(&result)
        .map_err(|e| BifrostError::Config(format!("format json: {e}")))?;
    write_stdout_line_ignoring_broken_pipe(&rendered)?;
    if matches!(args.action, RemoteBrowserAction::Batch(_)) {
        if let Some(err) = batch_failure_error("browser_use", &result) {
            return Err(err);
        }
    }
    Ok(())
}

fn run_local_async<F>(future: F) -> Result<()>
where
    F: std::future::Future<Output = Result<()>>,
{
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| BifrostError::Config(format!("failed to build tokio runtime: {e}")))?;
    rt.block_on(future)
}

pub fn handle_top_level_computer(args: LocalComputerArgs, relay_url: String) -> Result<()> {
    if args.remote || args.target.is_some() {
        return crate::commands::remote::handle_remote_command(
            crate::commands::remote::RemoteOptions {
                relay_url,
                client_id: args.target,
                allow_insecure_http: false,
                action: crate::cli::RemoteCommands::Automation(
                    crate::cli::RemoteAutomationCommands::Computer(Box::new(RemoteComputerArgs {
                        local: false,
                        action: args.action,
                    })),
                ),
            },
        );
    }
    let local_args = RemoteComputerArgs {
        local: true,
        action: args.action,
    };
    run_local_async(handle_local_computer(&local_args))
}

pub fn handle_top_level_browser(args: LocalBrowserArgs, relay_url: String) -> Result<()> {
    if args.remote || args.target.is_some() {
        return crate::commands::remote::handle_remote_command(
            crate::commands::remote::RemoteOptions {
                relay_url,
                client_id: args.target,
                allow_insecure_http: false,
                action: crate::cli::RemoteCommands::Automation(
                    crate::cli::RemoteAutomationCommands::Browser(Box::new(RemoteBrowserArgs {
                        local: false,
                        endpoint: args.endpoint,
                        action: args.action,
                    })),
                ),
            },
        );
    }
    let local_args = RemoteBrowserArgs {
        local: true,
        endpoint: args.endpoint,
        action: args.action,
    };
    run_local_async(handle_local_browser(&local_args))
}

pub fn handle_top_level_repl(args: LocalReplArgs, relay_url: String) -> Result<()> {
    let converted = RemoteReplArgs::from(&args);
    if args.remote || args.target.is_some() {
        return crate::commands::remote::handle_remote_command(
            crate::commands::remote::RemoteOptions {
                relay_url,
                client_id: args.target,
                allow_insecure_http: false,
                action: crate::cli::RemoteCommands::Automation(
                    crate::cli::RemoteAutomationCommands::Repl(Box::new(converted)),
                ),
            },
        );
    }
    run_local_async(handle_local_repl(&converted))
}

pub fn handle_top_level_mcp(
    args: crate::commands::remote_mcp::RemoteMcpArgs,
    relay_url: String,
) -> Result<()> {
    let remote_opts = if args.remote || args.target.is_some() {
        Some(crate::commands::remote::RemoteOptions {
            relay_url,
            client_id: args.target.clone(),
            allow_insecure_http: false,
            action: crate::cli::RemoteCommands::Automation(
                crate::cli::RemoteAutomationCommands::Mcp(Box::new(args.clone())),
            ),
        })
    } else {
        None
    };
    run_local_async(crate::commands::remote_mcp::run_mcp_stdio_server(
        &args,
        remote_opts.as_ref(),
    ))
}

pub fn handle_install_mcp(args: &InstallMcpArgs) -> Result<()> {
    let report = apply_install_mcp(args)?;
    if args.json {
        let rendered = serde_json::to_string_pretty(&report)
            .map_err(|e| BifrostError::Config(format!("format json: {e}")))?;
        write_stdout_line_ignoring_broken_pipe(&rendered)?;
    } else {
        let rendered = bifrost_automation::agent_mcp::format_agent_mcp_apply_report(&report);
        write_stdout_ignoring_broken_pipe(&rendered)?;
    }
    Ok(())
}

pub fn apply_install_mcp(
    args: &InstallMcpArgs,
) -> Result<bifrost_automation::agent_mcp::AgentMcpApplyReport> {
    let (agents, explicit_selection) =
        bifrost_automation::agent_mcp::parse_agent_selectors(&args.agent)
            .map_err(|e| BifrostError::Config(e.to_string()))?;
    let options = bifrost_automation::agent_mcp::AgentMcpApplyOptions {
        agents,
        explicit_selection,
        mode: args.mode.clone(),
        bifrost_bin: bifrost_automation::agent_mcp::default_bifrost_bin(),
        uninstall: args.uninstall,
        dry_run: args.dry_run,
    };
    bifrost_automation::agent_mcp::apply_agent_mcp(&options)
        .map_err(|e| BifrostError::Config(e.to_string()))
}

fn write_browser_action_output_if_present(
    action: &RemoteBrowserAction,
    result: &mut Value,
) -> Result<()> {
    match action {
        RemoteBrowserAction::Screenshot(shot_args) => {
            if let Some(path) = shot_args.output.as_deref() {
                write_base64_output_if_present(result, path, "screenshot")?;
            }
        }
        RemoteBrowserAction::PrintPdf(pdf_args) => {
            if let Some(path) = pdf_args.output.as_deref() {
                write_base64_output_if_present(result, path, "PDF")?;
            }
        }
        _ => {}
    }
    Ok(())
}

pub(crate) fn write_screenshot_if_present(result: &mut Value, path: &str) -> Result<()> {
    write_base64_output_if_present(result, path, "screenshot")
}

pub(crate) fn write_base64_output_if_present(
    result: &mut Value,
    path: &str,
    kind: &str,
) -> Result<()> {
    use base64::Engine;
    if let Some(b64) = result.get("data_base64").and_then(Value::as_str) {
        let raw = base64::engine::general_purpose::STANDARD
            .decode(b64)
            .map_err(|e| BifrostError::Config(format!("decode {kind} base64: {e}")))?;
        let byte_length = raw.len();
        std::fs::write(path, &raw)?;
        if let Some(obj) = result.as_object_mut() {
            obj.remove("data_base64");
            obj.insert("saved_to".to_string(), json!(path));
            obj.insert("byte_length".to_string(), json!(byte_length));
        }
    }
    Ok(())
}

pub async fn handle_remote_setup(args: &RemoteSetupArgs) -> Result<()> {
    handle_remote_setup_in(&bifrost_storage::data_dir(), args).await
}

fn request_missing_helper_permissions(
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

#[cfg(test)]
#[path = "remote_automation_arg_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "remote_automation_tests.rs"]
mod extra_tests;
