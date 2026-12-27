use crate::policy::AutomationScope;

fn scope_label(scope: AutomationScope) -> &'static str {
    match scope {
        AutomationScope::None => "none",
        AutomationScope::Observe => "observe",
        AutomationScope::Control => "control",
    }
}

fn scope_note(surface: &str, scope: AutomationScope) -> &'static str {
    match (surface, scope) {
        ("computer", AutomationScope::None) => {
            "computer: NONE (all computer.* calls throw PolicyDenied)"
        }
        ("computer", AutomationScope::Observe) => {
            "computer: OBSERVE (read-only: status, apps, windows, state, screenshot; mutations denied)"
        }
        ("computer", AutomationScope::Control) => "computer: CONTROL (full read + input control)",
        ("browser", AutomationScope::None) => {
            "browser: NONE (all browser.* calls throw PolicyDenied)"
        }
        ("browser", AutomationScope::Observe) => {
            "browser: OBSERVE (read-only: status, tabs, state, screenshot, console, extractContent, profiles, history, printPdf, waitForResponse; mutations denied)"
        }
        ("browser", AutomationScope::Control) => "browser: CONTROL (full read + page control)",
        _ => "",
    }
}

fn header_section(computer_scope: AutomationScope, browser_scope: AutomationScope) -> String {
    format!(
        "# Bifrost Automation JS REPL\n\
         Persistent sandboxed QuickJS session (`let`/`const`/`var`/`function`/`globalThis` survive calls in same `session_id`; top-level `const`/`let` may be safely redeclared across turns; wrap temporary `class` declarations in `{{ ... }}` or pass `reset: true`).\n\
         Scopes -> {comp} | {brow}\n\
         Runtime -> 32 MiB mem, 1 MiB stack, `timeout_ms` (default 30000, 100..=120000) & Esc/AbortSwitch interrupt loops immediately.\n\
         Errors -> Host failures throw `Error` (catchable via `try/catch`; `e.code` holds error kind).\n\
         Async -> Promises and top-level `await` resolve automatically; returning a screenshot lifts it into `images` and omits `data_base64` from `value`.\n\
         Globals -> `sleep(ms)` (abort-aware), `emitImage(shot)` (up to 8/call), `console.log|info|warn|error(...)`, `help(topic?)` (`all|computer|browser|examples`).\n",
        comp = scope_note("computer", computer_scope),
        brow = scope_note("browser", browser_scope),
    )
}

fn computer_section(scope: AutomationScope) -> String {
    let tag = scope_label(scope);
    let mut out = format!("\n## `computer` (scope={tag})\n");
    if scope == AutomationScope::None {
        out.push_str("Disabled for this session (`computer_use=none`).\n");
        return out;
    }
    out.push_str(
        "Observe: `status()`, `apps(opts?)`, `windows(appOrOpts?)`, `state(appOrOpts?)` (`{app,query,max_depth,max_nodes,disable_diff,include_snapshot,include_screenshot}`), `screenshot(opts?)` (`{window_id,display_index,all_displays}`).\n",
    );
    if scope.allows_control() {
        out.push_str(
            "Control: `activate(app)`, `launchApp(app)`, `click(opts)` (`{element_index}` or `{x,y,button,click_count,modifiers}`), `mouseMove(opts)`, `setValue({element_index,value})`, `performAction({element_index,action})`, `performSecondaryAction(opts)`, `selectText(opts)`, `typeText(text,opts?)`, `pressKey(key,opts?)`, `keyDown(key,opts?)`, `keyUp(key,opts?)`, `scroll({direction,amount,x,y})`, `drag(opts)`, `dragStart/dragMove/dragEnd(opts)`, `paste(text,opts?)`, `clipboardGet()`, `clipboardSet(text,opts?)`, `windowManage(opts)`, `approveApp(app,mode?)`, `denyApp(app)`, `clearAppApproval(app)`, `abort(opts?)`, `batch(steps,opts?)`, `call(op,args)`.\n",
        );
    } else {
        out.push_str("Control methods require `computer_use=control`.\n");
    }
    out
}

fn browser_section(scope: AutomationScope) -> String {
    let tag = scope_label(scope);
    let mut out = format!("\n## `browser` (scope={tag})\n");
    if scope == AutomationScope::None {
        out.push_str("Disabled for this session (`browser_use=none`).\n");
        return out;
    }
    out.push_str(
        "Observe: `status(opts?)`, `tabs(opts?)`, `state(opts?)` (`{tab_id,query,disable_diff,include_snapshot,include_screenshot}`), `screenshot(opts?)`, `console(opts?)`, `extractContent(opts?)`, `profiles()`, `history(opts?)`, `printPdf(opts?)`, `waitForResponse(opts?)`.\n",
    );
    if scope.allows_control() {
        out.push_str(
            "Control: `launch(opts?)`, `openTab(url,opts?)`, `closeTab(tabId)`, `activateTab(tabId)`, `navigate(url,opts?)`, `back/forward/reload(opts?)`, `click(opts)` (`{element_index}` or `{selector}` or `{x,y}`), `hover(opts)`, `drag(opts)`, `typeText(text,opts?)`, `setValue(opts)`, `selectText({selector|element_index,text,prefix?,suffix?,selection_type?})`, `selectOption(opts)`, `uploadFile(opts)`, `pressKey(key,opts?)`, `scroll(opts)`, `handleDialog(opts)`, `waitFor(opts)`, `downloads(opts?)`, `cookies(opts)`, `storage(opts)`, `setViewport(opts)`, `claimTab/releaseTab(tabId)`, `finalizeTabs()`, `eval(expr,opts?)`, `cdp(method,params?,opts?)`, `batch(steps,opts?)`, `call(op,args)`.\n",
        );
    } else {
        out.push_str("Control methods require `browser_use=control`.\n");
    }
    out
}

fn examples_section() -> &'static str {
    "\n## Examples\n\
     1) Poll browser until element appears, click, and emit screenshot:\n\
     ```js\n\
     let found = null;\n\
     for (let i = 0; i < 6; i++) {\n\
       const st = browser.state({ query: 'Submit', disable_diff: true });\n\
       found = (st.snapshot?.elements || []).find(e => /submit/i.test(e.name || ''));\n\
       if (found) break;\n\
       sleep(300);\n\
     }\n\
     if (found) { browser.click({ element_index: found.index }); emitImage(browser.screenshot()); }\n\
     ({ clicked: !!found });\n\
     ```\n\
     2) Desktop app state check with `try/catch` fallback:\n\
     ```js\n\
     const wins = computer.windows('Notes').windows || [];\n\
     if (!wins.length) computer.launchApp('Notes');\n\
     try { computer.click({ x: 120, y: 120 }); } catch (e) { console.warn(e.code, e.message); }\n\
     computer.state({ app: 'Notes', max_depth: 6 }).element_count;\n\
     ```\n\
     3) Persistent session helper across turns:\n\
     ```js\n\
     // Turn 1: define helper & state\n\
     function snapTab(id) { const s = browser.screenshot({ tab_id: id }); emitImage(s); return s.width; }\n\
     let activeTab = browser.tabs().tabs[0]?.id;\n\
     // Turn 2: reuse `activeTab` and `snapTab(activeTab)` directly\n\
     ```\n"
}

pub fn render_repl_docs(
    topic: Option<&str>,
    computer_scope: AutomationScope,
    browser_scope: AutomationScope,
) -> String {
    let normalized = topic
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_lowercase);

    match normalized.as_deref() {
        Some("computer") => {
            let mut doc = header_section(computer_scope, browser_scope);
            doc.push_str(&computer_section(computer_scope));
            doc
        }
        Some("browser") => {
            let mut doc = header_section(computer_scope, browser_scope);
            doc.push_str(&browser_section(browser_scope));
            doc
        }
        Some("examples") => {
            let mut doc = header_section(computer_scope, browser_scope);
            doc.push_str(examples_section());
            doc
        }
        _ => {
            let mut doc = header_section(computer_scope, browser_scope);
            doc.push_str(&computer_section(computer_scope));
            doc.push_str(&browser_section(browser_scope));
            doc.push_str(examples_section());
            doc
        }
    }
}

pub(crate) const BOOTSTRAP_JS: &str = r#"
(function () {
  function mergeArgs(base, opts) {
    if (opts && typeof opts === 'object' && !Array.isArray(opts)) {
      return Object.assign({}, opts, base);
    }
    return base;
  }

  function strOrObj(val, key, opts) {
    if (val && typeof val === 'object' && !Array.isArray(val)) {
      return opts && typeof opts === 'object' ? Object.assign({}, opts, val) : val;
    }
    if (val === undefined || val === null) {
      return (opts && typeof opts === 'object') ? Object.assign({}, opts) : {};
    }
    const base = {};
    base[key] = val;
    return mergeArgs(base, opts);
  }

  function unwrapHost(raw) {
    const parsed = JSON.parse(raw);
    if (parsed && typeof parsed === 'object' && typeof parsed.__bifrost_err === 'string') {
      const err = new Error(parsed.__bifrost_err);
      if (parsed.__bifrost_err_kind) {
        err.code = parsed.__bifrost_err_kind;
      }
      if (parsed.__bifrost_err_code) {
        err.error_code = parsed.__bifrost_err_code;
      }
      if (parsed.__bifrost_err_hint) {
        err.hint = parsed.__bifrost_err_hint;
      }
      if (parsed.__bifrost_err_details !== undefined && parsed.__bifrost_err_details !== null) {
        err.details = parsed.__bifrost_err_details;
      }
      throw err;
    }
    return parsed;
  }

  function formatArg(v) {
    if (typeof v === 'string') return v;
    if (v instanceof Error) return v.stack || v.message || String(v);
    if (v === null) return 'null';
    if (v === undefined) return 'undefined';
    if (typeof v === 'object') {
      try { return JSON.stringify(v); } catch (_) { return String(v); }
    }
    return String(v);
  }

  function logWith(level, args) {
    const parts = [];
    for (let i = 0; i < args.length; i++) {
      parts.push(formatArg(args[i]));
    }
    __bifrost_log(level, parts.join(' '));
  }

  globalThis.console = {
    log: function () { logWith('log', arguments); },
    info: function () { logWith('info', arguments); },
    warn: function () { logWith('warn', arguments); },
    error: function () { logWith('error', arguments); },
  };

  globalThis.sleep = function (ms) {
    const n = Number(ms);
    if (!Number.isFinite(n) || n <= 0) return;
    unwrapHost(__bifrost_sleep(n));
  };

  globalThis.emitImage = function (shot) {
    if (!shot || typeof shot !== 'object') return false;
    const target = (shot.screenshot && typeof shot.screenshot === 'object') ? shot.screenshot : shot;
    if (typeof target.data_base64 !== 'string' || target.data_base64.length === 0) return false;
    const mime = (typeof target.mime_type === 'string' && target.mime_type.length > 0)
      ? target.mime_type
      : 'image/png';
    return !!__bifrost_emit_image(mime, target.data_base64);
  };

  globalThis.help = function (topic) {
    return __bifrost_help(topic == null ? 'all' : String(topic));
  };

  function computerCall(op, args) {
    return unwrapHost(__bifrost_computer(String(op), JSON.stringify(args || {})));
  }

  globalThis.computer = {
    call: computerCall,
    status: function () { return computerCall('status', {}); },
    apps: function (opts) { return computerCall('apps', opts || {}); },
    windows: function (opts) { return computerCall('windows', strOrObj(opts, 'app')); },
    activate: function (app) { return computerCall('activate', strOrObj(app, 'app')); },
    launchApp: function (app) { return computerCall('launch_app', strOrObj(app, 'app')); },
    state: function (opts) { return computerCall('state', strOrObj(opts, 'app')); },
    screenshot: function (opts) { return computerCall('screenshot', opts || {}); },
    click: function (opts, y) {
      if (typeof opts === 'number' && typeof y === 'number') {
        return computerCall('click', { x: opts, y: y });
      }
      return computerCall('click', opts || {});
    },
    mouseMove: function (opts) { return computerCall('mouse_move', opts || {}); },
    setValue: function (opts) { return computerCall('set_value', opts || {}); },
    performAction: function (opts) { return computerCall('perform_action', opts || {}); },
    performSecondaryAction: function (opts) { return computerCall('perform_secondary_action', opts || {}); },
    selectText: function (opts) { return computerCall('select_text', opts || {}); },
    typeText: function (text, opts) { return computerCall('type_text', strOrObj(text, 'text', opts)); },
    pressKey: function (key, opts) { return computerCall('press_key', strOrObj(key, 'key', opts)); },
    keyDown: function (key, opts) { return computerCall('key_down', strOrObj(key, 'key', opts)); },
    keyUp: function (key, opts) { return computerCall('key_up', strOrObj(key, 'key', opts)); },
    scroll: function (opts) { return computerCall('scroll', opts || {}); },
    drag: function (opts) { return computerCall('drag', opts || {}); },
    dragStart: function (opts) { return computerCall('drag_start', opts || {}); },
    dragMove: function (opts) { return computerCall('drag_move', opts || {}); },
    dragEnd: function (opts) { return computerCall('drag_end', opts || {}); },
    paste: function (text, opts) { return computerCall('paste', strOrObj(text, 'text', opts)); },
    clipboardGet: function () { return computerCall('clipboard_get', {}); },
    clipboardSet: function (text, opts) { return computerCall('clipboard_set', strOrObj(text, 'text', opts)); },
    windowManage: function (opts) { return computerCall('window_manage', opts || {}); },
    approveApp: function (app, mode) {
      if (app && typeof app === 'object') return computerCall('approve_app', app);
      const opts = typeof mode === 'string' ? { mode: mode } : mode;
      return computerCall('approve_app', strOrObj(app, 'app', opts));
    },
    denyApp: function (app) { return computerCall('deny_app', strOrObj(app, 'app')); },
    clearAppApproval: function (app) { return computerCall('clear_app_approval', strOrObj(app, 'app')); },
    abort: function (opts) { return computerCall('abort', strOrObj(opts, 'reason')); },
    batch: function (steps, opts) {
      if (Array.isArray(steps)) return computerCall('batch', mergeArgs({ steps: steps }, opts));
      return computerCall('batch', steps || {});
    },
  };

  function browserCall(op, args) {
    return unwrapHost(__bifrost_browser(String(op), JSON.stringify(args || {})));
  }

  globalThis.browser = {
    call: browserCall,
    status: function (opts) { return browserCall('status', opts || {}); },
    launch: function (opts) { return browserCall('launch', strOrObj(opts, 'url')); },
    tabs: function (opts) { return browserCall('tabs', opts || {}); },
    openTab: function (url, opts) { return browserCall('open_tab', strOrObj(url, 'url', opts)); },
    closeTab: function (tabId) { return browserCall('close_tab', strOrObj(tabId, 'tab_id')); },
    activateTab: function (tabId) { return browserCall('activate_tab', strOrObj(tabId, 'tab_id')); },
    navigate: function (url, opts) { return browserCall('navigate', strOrObj(url, 'url', opts)); },
    back: function (opts) { return browserCall('back', opts || {}); },
    forward: function (opts) { return browserCall('forward', opts || {}); },
    reload: function (opts) { return browserCall('reload', opts || {}); },
    state: function (opts) { return browserCall('state', opts || {}); },
    screenshot: function (opts) { return browserCall('screenshot', opts || {}); },
    click: function (opts) { return browserCall('click', opts || {}); },
    hover: function (opts) { return browserCall('hover', opts || {}); },
    drag: function (opts) { return browserCall('drag', opts || {}); },
    typeText: function (text, opts) { return browserCall('type_text', strOrObj(text, 'text', opts)); },
    selectText: function (opts) { return browserCall('select_text', opts || {}); },
    setValue: function (opts) { return browserCall('set_value', opts || {}); },
    selectOption: function (opts) { return browserCall('select_option', opts || {}); },
    uploadFile: function (opts) { return browserCall('upload_file', opts || {}); },
    pressKey: function (key, opts) { return browserCall('press_key', strOrObj(key, 'key', opts)); },
    scroll: function (opts) { return browserCall('scroll', opts || {}); },
    handleDialog: function (opts) { return browserCall('handle_dialog', opts || {}); },
    waitFor: function (opts) { return browserCall('wait_for', opts || {}); },
    waitForResponse: function (opts) { return browserCall('wait_for_response', opts || {}); },
    console: function (opts) { return browserCall('console', opts || {}); },
    extractContent: function (opts) { return browserCall('extract_content', opts || {}); },
    downloads: function (opts) { return browserCall('downloads', opts || {}); },
    cookies: function (opts) { return browserCall('cookies', opts || {}); },
    storage: function (opts) { return browserCall('storage', opts || {}); },
    setViewport: function (opts) { return browserCall('set_viewport', opts || {}); },
    printPdf: function (opts) { return browserCall('print_pdf', opts || {}); },
    profiles: function () { return browserCall('profiles', {}); },
    claimTab: function (tabId) { return browserCall('claim_tab', strOrObj(tabId, 'tab_id')); },
    releaseTab: function (tabId) { return browserCall('release_tab', strOrObj(tabId, 'tab_id')); },
    finalizeTabs: function () { return browserCall('finalize_tabs', {}); },
    history: function (opts) { return browserCall('history', opts || {}); },
    eval: function (expression, opts) { return browserCall('eval', strOrObj(expression, 'expression', opts)); },
    cdp: function (method, params, opts) {
      if (method && typeof method === 'object') return browserCall('cdp', method);
      return browserCall('cdp', mergeArgs({ method: method, params: params || {} }, opts));
    },
    batch: function (steps, opts) {
      if (Array.isArray(steps)) return browserCall('batch', mergeArgs({ steps: steps }, opts));
      return browserCall('batch', steps || {});
    },
  };
})();
"#;
