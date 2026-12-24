use std::ffi::OsString;
use std::path::{Path, PathBuf};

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
        A::Status => ("status".into(), json!({})),
        A::Apps { include_installed } => (
            "apps".into(),
            json!({ "include_installed": include_installed }),
        ),
        A::Windows { app } => ("windows".into(), json!({ "app": app })),
        A::State(a) => (
            "state".into(),
            json!({
                "app": a.app, "pid": a.pid, "disable_diff": a.disable_diff,
                "include_screenshot": a.include_screenshot, "window_id": a.window_id,
                "query": a.query, "max_depth": a.max_depth, "max_nodes": a.max_nodes,
                "include_document_text": a.include_document_text,
            }),
        ),
        A::Screenshot(a) => (
            "screenshot".into(),
            json!({
                "window_id": a.window_id, "app": a.app, "display_index": a.display_index,
                "all_displays": a.all_displays,
            }),
        ),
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
        A::Click(a) => (
            "click".into(),
            json!({
                "element_index": a.element_index, "x": a.x, "y": a.y, "button": a.button,
                "click_count": a.click_count, "app": a.app,
                "coordinate_space": a.coordinate_space, "prefer_ax": !a.no_ax_press,
                "modifiers": a.modifiers, "duration_ms": a.duration_ms,
            }),
        ),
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
        B::Status => ("status".into(), json!({})),
        B::Launch { url } => ("launch".into(), json!({ "url": url })),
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
        B::State(a) => (
            "state".into(),
            json!({
                "tab_id": a.tab_id, "disable_diff": a.disable_diff, "include_screenshot": a.include_screenshot,
                "query": a.query, "max_depth": a.max_depth, "max_nodes": a.max_nodes,
            }),
        ),
        B::ExtractContent(a) => (
            "extract_content".into(),
            json!({
                "selector": a.selector, "max_chars": a.max_chars,
                "full_page": a.full_page, "tab_id": a.tab_id,
            }),
        ),
        B::Downloads(a) => (
            "downloads".into(),
            json!({ "download_dir": a.download_dir, "wait_ms": a.wait_ms, "tab_id": a.tab_id }),
        ),
        B::Cookies(a) => (
            "cookies".into(),
            json!({
                "action": a.action, "name": a.name, "value": a.value,
                "url": a.url, "domain": a.domain, "tab_id": a.tab_id,
            }),
        ),
        B::Storage(a) => (
            "storage".into(),
            json!({
                "kind": a.kind, "action": a.action, "key": a.key,
                "value": a.value, "tab_id": a.tab_id,
            }),
        ),
        B::Screenshot(a) => (
            "screenshot".into(),
            json!({ "tab_id": a.tab_id, "full_page": a.full_page }),
        ),
        B::Click(a) => (
            "click".into(),
            json!({
                "tab_id": a.tab_id, "element_index": a.element_index, "selector": a.selector,
                "x": a.x, "y": a.y, "button": a.button, "click_count": a.click_count,
                "force": a.force,
            }),
        ),
        B::TypeText(a) => (
            "type_text".into(),
            json!({ "text": a.text, "tab_id": a.tab_id, "element_index": a.element_index, "selector": a.selector }),
        ),
        B::SetValue(a) => (
            "set_value".into(),
            json!({
                "element_index": a.element_index, "selector": a.selector,
                "value": a.value, "tab_id": a.tab_id, "force": a.force,
            }),
        ),
        B::Hover(a) => (
            "hover".into(),
            json!({
                "element_index": a.element_index, "selector": a.selector,
                "x": a.x, "y": a.y, "tab_id": a.tab_id, "force": a.force,
            }),
        ),
        B::Drag(a) => (
            "drag".into(),
            json!({
                "from_element_index": a.from_element_index, "from_selector": a.from_selector,
                "from_x": a.from_x, "from_y": a.from_y, "to_element_index": a.to_element_index,
                "to_selector": a.to_selector, "to_x": a.to_x, "to_y": a.to_y,
                "steps": a.steps, "duration_ms": a.duration_ms, "tab_id": a.tab_id,
            }),
        ),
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
            json!({ "accept": !a.dismiss, "prompt_text": a.prompt_text, "tab_id": a.tab_id }),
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
        } => (
            "press_key".into(),
            json!({ "key": key, "tab_id": tab_id, "element_index": element_index }),
        ),
        B::Scroll(a) => (
            "scroll".into(),
            json!({
                "direction": a.direction, "amount": a.amount, "tab_id": a.tab_id,
                "element_index": a.element_index, "x": a.x, "y": a.y,
            }),
        ),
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
    if let Some(ep) = args.endpoint.as_deref() {
        payload["endpoint"] = json!(ep);
    }
    Ok(("repl".into(), payload))
}

pub async fn handle_local_repl(args: &RemoteReplArgs) -> Result<()> {
    handle_local_repl_in(&bifrost_storage::data_dir(), args).await
}

pub async fn handle_local_repl_in(data_dir: &Path, args: &RemoteReplArgs) -> Result<()> {
    let (op, payload) = build_repl_remote_args(args)?;
    let mgr = AutomationManager::new(data_dir.to_path_buf(), None);
    let result = if op == "repl_docs" {
        mgr.repl_docs(
            payload.get("topic").and_then(Value::as_str),
            AutomationScope::Control,
            AutomationScope::Control,
        )
    } else {
        mgr.execute_repl(&payload, AutomationScope::Control, AutomationScope::Control)
            .await
            .map_err(|e| BifrostError::Config(e.to_string()))?
    };

    println!(
        "{}",
        serde_json::to_string_pretty(&result)
            .map_err(|e| BifrostError::Config(format!("format json: {e}")))?
    );
    Ok(())
}

pub async fn handle_local_computer(args: &RemoteComputerArgs) -> Result<()> {
    handle_local_computer_in(&bifrost_storage::data_dir(), args).await
}

pub async fn handle_local_computer_in(data_dir: &Path, args: &RemoteComputerArgs) -> Result<()> {
    if let RemoteComputerAction::Batch(batch_args) = &args.action {
        parse_batch_steps(&batch_args.steps, "computer")?;
    }
    let mgr = AutomationManager::new(data_dir.to_path_buf(), None);
    let (op, payload) = build_computer_remote_args(&args.action);
    let result = mgr
        .execute_computer(&op, &payload, AutomationScope::Control)
        .map_err(|e| BifrostError::Config(e.to_string()))?;

    if let RemoteComputerAction::Screenshot(shot_args) = &args.action {
        if let Some(path) = shot_args.output.as_deref() {
            write_screenshot_if_present(&result, path)?;
        }
    }

    println!(
        "{}",
        serde_json::to_string_pretty(&result)
            .map_err(|e| BifrostError::Config(format!("format json: {e}")))?
    );
    Ok(())
}

pub async fn handle_local_browser(args: &RemoteBrowserArgs) -> Result<()> {
    handle_local_browser_in(&bifrost_storage::data_dir(), args).await
}

pub async fn handle_local_browser_in(data_dir: &Path, args: &RemoteBrowserArgs) -> Result<()> {
    let mgr = AutomationManager::new(data_dir.to_path_buf(), None);
    let (op, payload) = build_browser_remote_args(&args.action, args.endpoint.as_deref())?;
    let result = mgr
        .execute_browser(&op, &payload, AutomationScope::Control)
        .await
        .map_err(|e| BifrostError::Config(e.to_string()))?;

    write_browser_action_output_if_present(&args.action, &result)?;

    println!(
        "{}",
        serde_json::to_string_pretty(&result)
            .map_err(|e| BifrostError::Config(format!("format json: {e}")))?
    );
    Ok(())
}

fn write_browser_action_output_if_present(
    action: &RemoteBrowserAction,
    result: &Value,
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

fn write_screenshot_if_present(result: &Value, path: &str) -> Result<()> {
    write_base64_output_if_present(result, path, "screenshot")
}

fn write_base64_output_if_present(result: &Value, path: &str, kind: &str) -> Result<()> {
    use base64::Engine;
    if let Some(b64) = result.get("data_base64").and_then(Value::as_str) {
        let raw = base64::engine::general_purpose::STANDARD
            .decode(b64)
            .map_err(|e| BifrostError::Config(format!("decode {kind} base64: {e}")))?;
        std::fs::write(path, raw)?;
    }
    Ok(())
}

pub async fn handle_remote_setup(args: &RemoteSetupArgs) -> Result<()> {
    handle_remote_setup_in(&bifrost_storage::data_dir(), args).await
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
    if args.install_helper {
        let exe = std::env::current_exe().unwrap_or_else(|_| std::path::PathBuf::from("bifrost"));
        bifrost_automation::computer::helper_protocol::install_cua_helper_app(data_dir, &exe)
            .map_err(|e| BifrostError::Config(e.to_string()))?;
    }
    if args.launch_helper {
        bifrost_automation::computer::helper_protocol::launch_cua_helper_app(data_dir)
            .map_err(|e| BifrostError::Config(e.to_string()))?;
    }

    let mut report = mgr.status_report().await;
    if args.open {
        for item in &report.permissions.items {
            if item.state != PermissionState::Granted && item.settings_url.is_some() {
                let _ = mgr.open_permission_settings(&item.id);
            }
        }
    }
    if args.launch_browser && !report.browser.connected {
        let _ = mgr
            .execute_browser("launch", &json!({}), AutomationScope::Control)
            .await;
        report = mgr.status_report().await;
    }

    if args.json {
        println!(
            "{}",
            serde_json::to_string_pretty(&report)
                .map_err(|e| BifrostError::Config(format!("format json: {e}")))?
        );
    } else {
        print!("{}", format_doctor_report(&report));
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
        println!(
            "{}",
            serde_json::to_string_pretty(&report)
                .map_err(|e| BifrostError::Config(format!("format json: {e}")))?
        );
    } else {
        print!("{}", format_doctor_report(&report));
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
    if !report.browser.connected {
        lines.push(format!("    Guidance: {}", report.browser.setup_guidance));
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
    if report.should_prompt_onboarding {
        lines.push(
            "  Tip: Run `bifrost remote setup --open --launch-browser` to grant OS permissions and launch the managed browser."
                .to_string(),
        );
    } else {
        lines.push("  Status: Ready for remote Computer Use & Browser Use.".to_string());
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
    let perms = bifrost_automation::permissions::probe_permissions();
    if let Some(hint) = format_startup_automation_hint(&cfg, &perms) {
        println!("{hint}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;
    use tempfile::tempdir;

    #[derive(Parser)]
    struct TestComputerCli {
        #[command(flatten)]
        args: RemoteComputerArgs,
    }

    #[derive(Parser)]
    struct TestBrowserCli {
        #[command(flatten)]
        args: RemoteBrowserArgs,
    }

    fn parse_computer(cmdline: &str) -> (String, Value) {
        let mut full = vec!["computer"];
        full.extend(cmdline.split_whitespace());
        let parsed = TestComputerCli::try_parse_from(full).expect("parse computer cli");
        build_computer_remote_args(&parsed.args.action)
    }

    fn parse_browser(cmdline: &str) -> (String, Value) {
        let mut full = vec!["browser", "--endpoint", "http://127.0.0.1:9222"];
        full.extend(cmdline.split_whitespace());
        let parsed = TestBrowserCli::try_parse_from(full).expect("parse browser cli");
        build_browser_remote_args(&parsed.args.action, parsed.args.endpoint.as_deref())
            .expect("build browser args")
    }

    #[test]
    fn builds_computer_and_browser_remote_args() {
        let computer_cases = [
            ("status", "status"),
            ("apps --include-installed", "apps"),
            ("windows --app Safari", "windows"),
            ("state --app Notes --pid 12 --disable-diff --window-id 7 --query Save --max-depth 6 --max-nodes 300 --include-document-text", "state"),
            ("screenshot --window-id 7 --app Notes --display-index 1 --all-displays", "screenshot"),
            ("activate Notes", "activate"),
            ("launch-app com.apple.Notes", "launch_app"),
            ("mouse-move --element-index 2 --x 100 --y 200 --dx 5 --dy -5 --relative --coordinate-space image", "mouse_move"),
            ("window-manage --window-id 9 --app Safari --focus --x 10 --y 20 --width 800 --height 600 --action minimize", "window_manage"),
            ("click --element-index 3 --app Notes --coordinate-space image --no-ax-press --modifiers Super --modifiers Shift --duration-ms 120", "click"),
            ("set-value --element-index 4 --value abc --app Notes", "set_value"),
            ("perform-action --element-index 4 --action AXPress", "perform_action"),
            ("perform-secondary-action --element-index 4 --action AXShowMenu", "perform_secondary_action"),
            ("select-text --element-index 4 --text hello --prefix pre --suffix suf --start 0 --length 5 --selection-type cursor_after", "select_text"),
            ("type-text hi", "type_text"),
            ("press-key Return --duration-ms 150 --action press", "press_key"),
            ("key-down Shift", "key_down"),
            ("key-up Shift", "key_up"),
            ("scroll --direction down --amount 4 --x 10 --y 20 --unit page --pages 1.5", "scroll"),
            ("drag --from-x 1 --from-y 2 --to-x 3 --to-y 4 --steps 10 --duration-ms 200 --coordinate-space logical", "drag"),
            ("drag-start --x 10 --y 20 --coordinate-space image --modifiers Shift", "drag_start"),
            ("drag-move --x 30 --y 40 --steps 6 --duration-ms 150 --coordinate-space image --modifiers Shift", "drag_move"),
            ("drag-end --x 50 --y 60 --coordinate-space image --modifiers Shift", "drag_end"),
            ("clipboard-get", "clipboard_get"),
            ("clipboard-set hello --html <b>hello</b> --markdown **hello**", "clipboard_set"),
            ("paste p --html <b>p</b> --markdown **p**", "paste"),
            (r#"batch --steps [{"command":"status","args":{}}] --continue-on-error"#, "batch"),
            ("approve-app Notes --mode always", "approve_app"),
            ("deny-app 1Password", "deny_app"),
            ("clear-app-approval Notes", "clear_app_approval"),
            ("abort --reason esc", "abort"),
        ];
        for (cmdline, expected_op) in computer_cases {
            let (op, args) = parse_computer(cmdline);
            assert_eq!(op, expected_op);
            match op.as_str() {
                "apps" => assert_eq!(args["include_installed"], true),
                "state" => {
                    assert_eq!(args["query"], "Save");
                    assert_eq!(args["max_depth"], 6);
                    assert_eq!(args["max_nodes"], 300);
                    assert_eq!(args["include_document_text"], true);
                }
                "screenshot" => {
                    assert_eq!(args["app"], "Notes");
                    assert_eq!(args["display_index"], 1);
                    assert_eq!(args["all_displays"], true);
                }
                "launch_app" => assert_eq!(args["app"], "com.apple.Notes"),
                "mouse_move" => {
                    assert_eq!(args["element_index"], 2);
                    assert_eq!(args["x"], 100.0);
                    assert_eq!(args["y"], 200.0);
                    assert_eq!(args["dx"], 5.0);
                    assert_eq!(args["dy"], -5.0);
                    assert_eq!(args["relative"], true);
                    assert_eq!(args["coordinate_space"], "image");
                }
                "window_manage" => {
                    assert_eq!(args["window_id"], 9);
                    assert_eq!(args["app"], "Safari");
                    assert_eq!(args["focus"], true);
                    assert_eq!(args["width"], 800.0);
                    assert_eq!(args["height"], 600.0);
                    assert_eq!(args["action"], "minimize");
                }
                "click" => {
                    assert_eq!(args["prefer_ax"], false);
                    assert_eq!(args["coordinate_space"], "image");
                    assert_eq!(args["modifiers"], json!(["Super", "Shift"]));
                    assert_eq!(args["duration_ms"], 120);
                }
                "select_text" => assert_eq!(args["selection_type"], "cursor_after"),
                "scroll" => {
                    assert_eq!(args["unit"], "page");
                    assert_eq!(args["pages"], 1.5);
                }
                "press_key" => {
                    assert_eq!(args["duration_ms"], 150);
                    assert_eq!(args["action"], "press");
                }
                "drag" => {
                    assert_eq!(args["steps"], 10);
                    assert_eq!(args["duration_ms"], 200);
                    assert_eq!(args["coordinate_space"], "logical");
                }
                "drag_start" => {
                    assert_eq!(args["x"], 10.0);
                    assert_eq!(args["y"], 20.0);
                    assert_eq!(args["coordinate_space"], "image");
                    assert_eq!(args["modifiers"], json!(["Shift"]));
                }
                "drag_move" => {
                    assert_eq!(args["x"], 30.0);
                    assert_eq!(args["y"], 40.0);
                    assert_eq!(args["steps"], 6);
                    assert_eq!(args["duration_ms"], 150);
                    assert_eq!(args["coordinate_space"], "image");
                    assert_eq!(args["modifiers"], json!(["Shift"]));
                }
                "drag_end" => {
                    assert_eq!(args["x"], 50.0);
                    assert_eq!(args["y"], 60.0);
                    assert_eq!(args["coordinate_space"], "image");
                    assert_eq!(args["modifiers"], json!(["Shift"]));
                }
                "clipboard_set" => {
                    assert_eq!(args["text"], "hello");
                    assert_eq!(args["html"], "<b>hello</b>");
                    assert_eq!(args["markdown"], "**hello**");
                }
                "paste" => {
                    assert_eq!(args["html"], "<b>p</b>");
                    assert_eq!(args["markdown"], "**p**");
                }
                "batch" => {
                    assert_eq!(args["steps"], json!([{"command": "status", "args": {}}]));
                    assert_eq!(args["stop_on_error"], false);
                }
                "approve_app" => {
                    assert_eq!(args["app"], "Notes");
                    assert_eq!(args["mode"], "always");
                }
                "clear_app_approval" => assert_eq!(args["app"], "Notes"),
                _ => {}
            }
        }
        let (batch_default_op, batch_default_args) =
            parse_computer(r#"batch --steps [{"command":"status"}]"#);
        assert_eq!(batch_default_op, "batch");
        assert_eq!(batch_default_args["stop_on_error"], true);

        let (approve_default_op, approve_default_args) = parse_computer("approve-app Safari");
        assert_eq!(approve_default_op, "approve_app");
        assert_eq!(approve_default_args["app"], "Safari");
        assert_eq!(approve_default_args["mode"], "session");

        let browser_cases = [
            ("status", "status"),
            ("launch --url https://example.com", "launch"),
            ("tabs --claimed-only", "tabs"),
            ("profiles", "profiles"),
            ("claim-tab t1", "claim_tab"),
            ("release-tab t1", "release_tab"),
            ("finalize-tabs", "finalize_tabs"),
            ("open-tab https://example.com", "open_tab"),
            ("close-tab t1", "close_tab"),
            ("activate-tab t1", "activate_tab"),
            ("navigate https://example.com --tab-id t1 --wait-until domcontentloaded --timeout-ms 5000", "navigate"),
            ("back --tab-id t1", "back"),
            ("forward --tab-id t1", "forward"),
            ("history --scope browser --query github --limit 25 --tab-id t1", "history"),
            ("reload --ignore-cache --wait-until load --tab-id t1", "reload"),
            ("set-viewport --width 390 --height 844 --device-scale-factor 3 --mobile --color-scheme dark --reset --tab-id t1", "set_viewport"),
            ("print-pdf --landscape --no-background --paper-width 8.5 --paper-height 11 --output out.pdf --tab-id t1", "print_pdf"),
            ("state --tab-id t1 --include-screenshot --query submit --max-depth 8 --max-nodes 500", "state"),
            ("extract-content --selector article --max-chars 4000 --full-page --tab-id t1", "extract_content"),
            ("downloads --download-dir ./dl --wait-ms 2500 --tab-id t1", "downloads"),
            ("cookies --action set --name sid --value abc --url https://example.com --domain example.com --tab-id t1", "cookies"),
            ("storage --kind session --action set --key theme --value dark --tab-id t1", "storage"),
            ("screenshot --tab-id t1 --full-page", "screenshot"),
            ("click --element-index 2 --selector #go --force", "click"),
            ("type-text hi --selector #q", "type_text"),
            ("set-value --selector #q --value v --force", "set_value"),
            ("hover --selector .menu --tab-id t1 --force", "hover"),
            ("drag --from-selector #a --to-selector #b --steps 8 --duration-ms 250", "drag"),
            ("select-option --selector select#city --value sg --force", "select_option"),
            ("upload-file --selector input[type=file] --files a.txt b.txt", "upload_file"),
            ("handle-dialog --dismiss --prompt-text ok", "handle_dialog"),
            ("wait-for --selector #done --text Ready --network-idle --timeout-ms 3000", "wait_for"),
            ("wait-for-response --url-pattern /api/items --status 200 --include-body --timeout-ms 4000 --tab-id t1", "wait_for_response"),
            ("console --level error --clear --tab-id t1", "console"),
            ("press-key Return", "press_key"),
            ("scroll --direction up --amount 200 --x 10 --y 20", "scroll"),
            ("eval 1+1", "eval"),
            (r#"batch --steps [{"command":"tabs","args":{}}] --continue-on-error"#, "batch"),
            (r#"cdp Page.reload --params {"ignoreCache":true} --tab-id t1"#, "cdp"),
        ];
        for (cmdline, expected_op) in browser_cases {
            let (op, args) = parse_browser(cmdline);
            assert_eq!(op, expected_op);
            assert_eq!(args["endpoint"], "http://127.0.0.1:9222");
            match op.as_str() {
                "tabs" => assert_eq!(args["claimed_only"], true),
                "claim_tab" | "release_tab" => assert_eq!(args["tab_id"], "t1"),
                "activate_tab" => assert_eq!(args["tab_id"], "t1"),
                "back" | "forward" => assert_eq!(args["tab_id"], "t1"),
                "history" => {
                    assert_eq!(args["scope"], "browser");
                    assert_eq!(args["query"], "github");
                    assert_eq!(args["limit"], 25);
                    assert_eq!(args["tab_id"], "t1");
                }
                "reload" => {
                    assert_eq!(args["ignore_cache"], true);
                    assert_eq!(args["wait_until"], "load");
                    assert_eq!(args["tab_id"], "t1");
                }
                "set_viewport" => {
                    assert_eq!(args["width"], 390);
                    assert_eq!(args["height"], 844);
                    assert_eq!(args["device_scale_factor"], 3.0);
                    assert_eq!(args["mobile"], true);
                    assert_eq!(args["color_scheme"], "dark");
                    assert_eq!(args["reset"], true);
                    assert_eq!(args["tab_id"], "t1");
                }
                "print_pdf" => {
                    assert_eq!(args["landscape"], true);
                    assert_eq!(args["print_background"], false);
                    assert_eq!(args["paper_width"], 8.5);
                    assert_eq!(args["paper_height"], 11.0);
                    assert_eq!(args["tab_id"], "t1");
                }
                "navigate" => {
                    assert_eq!(args["wait_until"], "domcontentloaded");
                    assert_eq!(args["timeout_ms"], 5000);
                }
                "state" => {
                    assert_eq!(args["query"], "submit");
                    assert_eq!(args["max_depth"], 8);
                    assert_eq!(args["max_nodes"], 500);
                }
                "extract_content" => {
                    assert_eq!(args["selector"], "article");
                    assert_eq!(args["max_chars"], 4000);
                    assert_eq!(args["full_page"], true);
                    assert_eq!(args["tab_id"], "t1");
                }
                "downloads" => {
                    assert_eq!(args["download_dir"], "./dl");
                    assert_eq!(args["wait_ms"], 2500);
                    assert_eq!(args["tab_id"], "t1");
                }
                "cookies" => {
                    assert_eq!(args["action"], "set");
                    assert_eq!(args["name"], "sid");
                    assert_eq!(args["value"], "abc");
                    assert_eq!(args["url"], "https://example.com");
                    assert_eq!(args["domain"], "example.com");
                    assert_eq!(args["tab_id"], "t1");
                }
                "storage" => {
                    assert_eq!(args["kind"], "session");
                    assert_eq!(args["action"], "set");
                    assert_eq!(args["key"], "theme");
                    assert_eq!(args["value"], "dark");
                    assert_eq!(args["tab_id"], "t1");
                }
                "click" | "hover" | "select_option" => assert_eq!(args["force"], true),
                "set_value" => {
                    assert_eq!(args["selector"], "#q");
                    assert_eq!(args["value"], "v");
                    assert_eq!(args["force"], true);
                }
                "upload_file" => assert_eq!(args["files"], json!(["a.txt", "b.txt"])),
                "handle_dialog" => {
                    assert_eq!(args["accept"], false);
                    assert_eq!(args["prompt_text"], "ok");
                }
                "wait_for" => {
                    assert_eq!(args["network_idle"], true);
                    assert_eq!(args["timeout_ms"], 3000);
                }
                "wait_for_response" => {
                    assert_eq!(args["url_pattern"], "/api/items");
                    assert_eq!(args["status"], 200);
                    assert_eq!(args["include_body"], true);
                    assert_eq!(args["timeout_ms"], 4000);
                    assert_eq!(args["tab_id"], "t1");
                }
                "console" => {
                    assert_eq!(args["level"], "error");
                    assert_eq!(args["clear"], true);
                }
                "batch" => {
                    assert_eq!(args["steps"], json!([{"command": "tabs", "args": {}}]));
                    assert_eq!(args["stop_on_error"], false);
                }
                _ => {}
            }
        }

        // Verify default extract-content keeps full_page=false (enabling Readability main_only), print-pdf enables print_background, and invalid history --scope fails clap.
        let (_, ec_default) = parse_browser("extract-content");
        assert_eq!(ec_default["full_page"], false);
        let (_, pdf_default) = parse_browser("print-pdf");
        assert_eq!(pdf_default["print_background"], true);
        let (_, hist_default) = parse_browser("history");
        assert!(hist_default["scope"].is_null());
        assert!(
            TestBrowserCli::try_parse_from(["browser", "history", "--scope", "bogus"]).is_err()
        );

        // Verify invalid batch --steps JSON and non-array JSON fail both at CLI parse and builder level.
        assert!(TestComputerCli::try_parse_from(["computer", "batch", "--steps", "{bad"]).is_err());
        assert!(TestComputerCli::try_parse_from(["computer", "batch", "--steps", "{}"]).is_err());
        assert!(TestBrowserCli::try_parse_from(["browser", "batch", "--steps", "{bad"]).is_err());
        assert!(build_browser_remote_args(
            &RemoteBrowserAction::Batch(Box::new(AutomationBatchArgs {
                steps: "{bad".to_string(),
                stop_on_error: true,
                continue_on_error: false,
            })),
            None
        )
        .is_err());
        assert!(build_browser_remote_args(
            &RemoteBrowserAction::Batch(Box::new(AutomationBatchArgs {
                steps: r#"{"not":"array"}"#.to_string(),
                stop_on_error: true,
                continue_on_error: false,
            })),
            None
        )
        .is_err());

        assert!(build_browser_remote_args(
            &RemoteBrowserAction::Cdp(Box::new(BrowserCdpArgs {
                method: "Page.reload".to_string(),
                params: "{bad".to_string(),
                tab_id: None,
            })),
            None
        )
        .is_err());

        let dir = tempdir().unwrap();
        let shot_path = dir.path().join("shot.png");
        write_screenshot_if_present(
            &json!({"data_base64": "aGVsbG8="}),
            shot_path.to_str().unwrap(),
        )
        .expect("write png");
        assert_eq!(std::fs::read(&shot_path).unwrap(), b"hello");

        let pdf_path = dir.path().join("page.pdf");
        write_browser_action_output_if_present(
            &RemoteBrowserAction::PrintPdf(Box::new(BrowserPrintPdfArgs {
                landscape: false,
                no_background: false,
                paper_width: None,
                paper_height: None,
                output: Some(pdf_path.to_str().unwrap().to_string()),
                tab_id: None,
            })),
            &json!({"mime_type": "application/pdf", "data_base64": "JVBERi0xLjQK"}),
        )
        .expect("write pdf");
        assert_eq!(std::fs::read(&pdf_path).unwrap(), b"%PDF-1.4\n");
    }

    #[tokio::test]
    async fn format_doctor_report_and_startup_hint_work() {
        let dir = tempdir().unwrap();
        let mgr = AutomationManager::new(dir.path().to_path_buf(), None);
        let report = mgr.status_report().await;
        let text = format_doctor_report(&report);
        assert!(text.contains("Bifrost Remote Automation Doctor"));
        assert!(text.contains("Browser Use (CDP)"));

        std::env::set_var(DISABLE_AUTOMATION_PROMPT_ENV, "1");
        print_startup_automation_hint(dir.path());
        std::env::remove_var(DISABLE_AUTOMATION_PROMPT_ENV);

        std::env::set_var("BIFROST_AUTOMATION_DRY_RUN_OPEN", "1");
        handle_remote_setup_in(
            dir.path(),
            &RemoteSetupArgs {
                open: true,
                launch_browser: false,
                install_extension: false,
                enable_codex_compat: false,
                restore_codex_host: false,
                install_helper: false,
                launch_helper: false,
                dismiss: true,
                reset_onboarding: false,
                json: true,
            },
        )
        .await
        .expect("setup dismiss");
        handle_remote_setup_in(
            dir.path(),
            &RemoteSetupArgs {
                open: false,
                launch_browser: false,
                install_extension: false,
                enable_codex_compat: false,
                restore_codex_host: false,
                install_helper: false,
                launch_helper: false,
                dismiss: false,
                reset_onboarding: true,
                json: false,
            },
        )
        .await
        .expect("setup reset");
        std::env::remove_var("BIFROST_AUTOMATION_DRY_RUN_OPEN");

        handle_remote_doctor_in(dir.path(), &RemoteDoctorArgs { json: true })
            .await
            .expect("doctor json");
        handle_remote_doctor_in(dir.path(), &RemoteDoctorArgs { json: false })
            .await
            .expect("doctor text");

        handle_local_computer_in(
            dir.path(),
            &RemoteComputerArgs {
                local: true,
                action: RemoteComputerAction::Status,
            },
        )
        .await
        .expect("local computer status");
        handle_local_browser_in(
            dir.path(),
            &RemoteBrowserArgs {
                local: true,
                endpoint: None,
                action: RemoteBrowserAction::Status,
            },
        )
        .await
        .expect("local browser status");
    }
}

#[cfg(test)]
#[path = "remote_automation_tests.rs"]
mod extra_tests;
