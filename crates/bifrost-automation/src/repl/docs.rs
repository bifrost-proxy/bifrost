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
         Runtime -> 32 MiB mem, 1 MiB stack, `timeout_ms` (default 30000, 100..=120000) & Esc/AbortSwitch interrupt loops/awaits immediately.\n\
         Errors -> Host failures throw/reject `Error` (catchable via `try/catch`; `e.code` holds error kind).\n\
         Async -> Promises & top-level `await` resolve automatically; returning a screenshot lifts it into `images` and omits `data_base64` from `value`. Use `browser.async.*`, `computer.async.*`, `asyncSleep(ms)` (`sleep.async(ms)`), and `parallel(tasks)` with `Promise.all`/`allSettled`/`race` for true concurrent multi-tab & desktop+browser I/O; sync `browser.*`, `computer.*`, and `sleep(ms)` stay blocking for backward compatibility.\n\
         Globals -> `sleep(ms)`, `asyncSleep(ms)`, `parallel(tasks)`, `emitImage(shot)` (up to 8/call), `console.log|info|warn|error(...)`, `help(topic?)` (`all|computer|browser|examples`).\n",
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
        "Observe: `status()`, `apps(opts?)`, `windows(appOrOpts?)`, `state(appOrOpts?)` (`{app,query,max_depth,max_nodes,disable_diff,include_snapshot,include_screenshot,include_menu_bar}`), `screenshot(opts?)` (`{window_id,display_index,all_displays,format,max_width,region}`; HiDPI tiny targets: `max_width:1920` overview then `region` 1:1 crop).\n",
    );
    if scope.allows_control() {
        out.push_str(
            "Control: `activate(app)`, `launchApp(app)`, `click(opts)` (`{element_index}` or `{x,y,button,click_count,modifiers,coordinate_space}`), `mouseMove(opts)`, `setValue({element_index,value})`, `performAction({element_index,action})`, `performSecondaryAction(opts)`, `selectText(opts)`, `typeText(text,opts?)`, `pressKey(key,opts?)`, `keyDown(key,opts?)`, `keyUp(key,opts?)`, `scroll({direction,amount,x,y,coordinate_space,app})`, `drag(opts)`, `dragStart/dragMove/dragEnd(opts)`, `paste(text,opts?)`, `clipboardGet()`, `clipboardSet(text,opts?)`, `windowManage(opts)`, `approveApp(app,mode?)`, `denyApp(app)`, `clearAppApproval(app)`, `abort(opts?)`, `batch(steps,opts?)`, `call(op,args)`.\n",
        );
    } else {
        out.push_str("Control methods require `computer_use=control`.\n");
    }
    out.push_str(
        "Async mirror: `computer.async.*` returns Promises running concurrently on Tokio.\n",
    );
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
        "Observe: `status(opts?)`, `tabs(opts?)`, `state(opts?)` (`{tab_id,query,disable_diff,include_snapshot,include_screenshot}`), `screenshot(opts?)` (`{tab_id,full_page,max_width,region,clip}`; returns `image/viewport/scale/origin` metadata; HiDPI: `max_width:1920` + `region` 1:1 crop), `console(opts?)`, `extractContent(opts?)`, `profiles()`, `history(opts?)`, `printPdf(opts?)`, `waitForResponse(opts?)`.\n",
    );
    if scope.allows_control() {
        out.push_str(
            "Control: `launch(opts?)`, `openTab(url,opts?)` (returns `{id,tab_id,...}`), `closeTab(tabId)`, `activateTab(tabId)`, `navigate(url,opts?)`, `back/forward/reload(opts?)`, `click(opts)` (`{element_index}` or `{selector}` or `{x,y}`), `hover(opts)`, `drag({from_element_index|from_selector|from_x,from_y,to_element_index|to_selector|to_x,to_y,steps?,duration_ms?})`, `typeText(text,opts?)` (`{dispatch_key_events?}`), `setValue(opts)`, `selectText({selector|element_index,text,prefix?,suffix?,selection_type?})`, `selectOption({element_index|selector,value|label|index|values|labels|indices,additive?})`, `uploadFile(opts)`, `pressKey(key,opts?)`, `scroll(opts)`, `handleDialog(opts)`, `waitFor(opts)`, `downloads(opts?)`, `cookies({action:\"get\"|\"set\"|\"clear\",url?,name?,value?,domain?,path?,all?})`, `storage({storage_type|kind:\"local\"|\"session\",action:\"get\"|\"set\"|\"remove\"|\"clear\",key?,value?})`, `setViewport(opts)`, `claimTab/releaseTab(tabId)`, `finalizeTabs()`, `eval(expr,opts?)`, `cdp(method,params?,opts?)`, `batch(steps,opts?)`, `call(op,args)`.\n",
        );
    } else {
        out.push_str("Control methods require `browser_use=control`.\n");
    }
    out.push_str("Async mirror: `browser.async.*` returns Promises running concurrently across independent tabs.\n");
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
     2) Concurrent multi-tab reads + desktop query via `Promise.all`:\n\
     ```js\n\
     const [t1, t2, apps] = await Promise.all([\n\
       browser.async.extractContent({ tab_id: id1 }),\n\
       browser.async.extractContent({ tab_id: id2 }),\n\
       computer.async.apps(),\n\
     ]);\n\
     ({ titles: [t1.title, t2.title], appCount: apps.apps.length });\n\
     ```\n\
     3) Persistent session helper across turns:\n\
     ```js\n\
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

  function unwrapHostAsync(raw) {
    if (raw === undefined || raw === null) return undefined;
    return unwrapHost(raw);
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

  globalThis.asyncSleep = function (ms) {
    const n = Number(ms);
    if (!Number.isFinite(n) || n <= 0) return Promise.resolve();
    return __bifrost_sleep_async(n).then(unwrapHostAsync);
  };

  globalThis.sleep = function (ms) {
    const n = Number(ms);
    if (!Number.isFinite(n) || n <= 0) return;
    unwrapHost(__bifrost_sleep(n));
  };
  globalThis.sleep.async = globalThis.asyncSleep;

  globalThis.parallel = function (tasks) {
    if (!Array.isArray(tasks)) {
      throw new TypeError('parallel(tasks) requires an array of promises or functions');
    }
    return Promise.all(tasks.map(function (task) {
      return typeof task === 'function' ? task() : task;
    }));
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

  function buildComputerApi(invoke) {
    return {
      call: invoke,
      status: function () { return invoke('status', {}); },
      apps: function (opts) { return invoke('apps', opts || {}); },
      windows: function (opts) { return invoke('windows', strOrObj(opts, 'app')); },
      activate: function (app) { return invoke('activate', strOrObj(app, 'app')); },
      launchApp: function (app) { return invoke('launch_app', strOrObj(app, 'app')); },
      state: function (opts) { return invoke('state', strOrObj(opts, 'app')); },
      screenshot: function (opts) { return invoke('screenshot', opts || {}); },
      click: function (opts, y) {
        if (typeof opts === 'number' && typeof y === 'number') {
          return invoke('click', { x: opts, y: y });
        }
        return invoke('click', opts || {});
      },
      mouseMove: function (opts) { return invoke('mouse_move', opts || {}); },
      setValue: function (opts) { return invoke('set_value', opts || {}); },
      performAction: function (opts) { return invoke('perform_action', opts || {}); },
      performSecondaryAction: function (opts) { return invoke('perform_secondary_action', opts || {}); },
      selectText: function (opts) { return invoke('select_text', opts || {}); },
      typeText: function (text, opts) { return invoke('type_text', strOrObj(text, 'text', opts)); },
      pressKey: function (key, opts) { return invoke('press_key', strOrObj(key, 'key', opts)); },
      keyDown: function (key, opts) { return invoke('key_down', strOrObj(key, 'key', opts)); },
      keyUp: function (key, opts) { return invoke('key_up', strOrObj(key, 'key', opts)); },
      scroll: function (opts) { return invoke('scroll', opts || {}); },
      drag: function (opts) { return invoke('drag', opts || {}); },
      dragStart: function (opts) { return invoke('drag_start', opts || {}); },
      dragMove: function (opts) { return invoke('drag_move', opts || {}); },
      dragEnd: function (opts) { return invoke('drag_end', opts || {}); },
      paste: function (text, opts) { return invoke('paste', strOrObj(text, 'text', opts)); },
      clipboardGet: function () { return invoke('clipboard_get', {}); },
      clipboardSet: function (text, opts) { return invoke('clipboard_set', strOrObj(text, 'text', opts)); },
      windowManage: function (opts) { return invoke('window_manage', opts || {}); },
      approveApp: function (app, mode) {
        if (app && typeof app === 'object') return invoke('approve_app', app);
        const opts = typeof mode === 'string' ? { mode: mode } : mode;
        return invoke('approve_app', strOrObj(app, 'app', opts));
      },
      denyApp: function (app) { return invoke('deny_app', strOrObj(app, 'app')); },
      clearAppApproval: function (app) { return invoke('clear_app_approval', strOrObj(app, 'app')); },
      abort: function (opts) { return invoke('abort', strOrObj(opts, 'reason')); },
      batch: function (steps, opts) {
        if (Array.isArray(steps)) return invoke('batch', mergeArgs({ steps: steps }, opts));
        return invoke('batch', steps || {});
      },
    };
  }

  function computerCall(op, args) {
    return unwrapHost(__bifrost_computer(String(op), JSON.stringify(args || {})));
  }

  function computerCallAsync(op, args) {
    return __bifrost_computer_async(String(op), JSON.stringify(args || {})).then(unwrapHostAsync);
  }

  globalThis.computer = buildComputerApi(computerCall);
  globalThis.computer.async = buildComputerApi(computerCallAsync);

  function buildBrowserApi(invoke) {
    return {
      call: invoke,
      status: function (opts) { return invoke('status', opts || {}); },
      launch: function (opts) { return invoke('launch', strOrObj(opts, 'url')); },
      tabs: function (opts) { return invoke('tabs', opts || {}); },
      openTab: function (url, opts) { return invoke('open_tab', strOrObj(url, 'url', opts)); },
      closeTab: function (tabId) { return invoke('close_tab', strOrObj(tabId, 'tab_id')); },
      activateTab: function (tabId) { return invoke('activate_tab', strOrObj(tabId, 'tab_id')); },
      navigate: function (url, opts) { return invoke('navigate', strOrObj(url, 'url', opts)); },
      back: function (opts) { return invoke('back', opts || {}); },
      forward: function (opts) { return invoke('forward', opts || {}); },
      reload: function (opts) { return invoke('reload', opts || {}); },
      state: function (opts) { return invoke('state', opts || {}); },
      screenshot: function (opts) { return invoke('screenshot', opts || {}); },
      click: function (opts) { return invoke('click', opts || {}); },
      hover: function (opts) { return invoke('hover', opts || {}); },
      drag: function (opts) { return invoke('drag', opts || {}); },
      typeText: function (text, opts) { return invoke('type_text', strOrObj(text, 'text', opts)); },
      selectText: function (opts) { return invoke('select_text', opts || {}); },
      setValue: function (opts) { return invoke('set_value', opts || {}); },
      selectOption: function (opts) { return invoke('select_option', opts || {}); },
      uploadFile: function (opts) { return invoke('upload_file', opts || {}); },
      pressKey: function (key, opts) { return invoke('press_key', strOrObj(key, 'key', opts)); },
      scroll: function (opts) { return invoke('scroll', opts || {}); },
      handleDialog: function (opts) { return invoke('handle_dialog', opts || {}); },
      waitFor: function (opts) { return invoke('wait_for', opts || {}); },
      waitForResponse: function (opts) { return invoke('wait_for_response', opts || {}); },
      console: function (opts) { return invoke('console', opts || {}); },
      extractContent: function (opts) { return invoke('extract_content', opts || {}); },
      downloads: function (opts) { return invoke('downloads', opts || {}); },
      cookies: function (opts) { return invoke('cookies', opts || {}); },
      storage: function (opts) { return invoke('storage', opts || {}); },
      setViewport: function (opts) { return invoke('set_viewport', opts || {}); },
      printPdf: function (opts) { return invoke('print_pdf', opts || {}); },
      profiles: function () { return invoke('profiles', {}); },
      claimTab: function (tabId) { return invoke('claim_tab', strOrObj(tabId, 'tab_id')); },
      releaseTab: function (tabId) { return invoke('release_tab', strOrObj(tabId, 'tab_id')); },
      finalizeTabs: function () { return invoke('finalize_tabs', {}); },
      history: function (opts) { return invoke('history', opts || {}); },
      eval: function (expression, opts) { return invoke('eval', strOrObj(expression, 'expression', opts)); },
      cdp: function (method, params, opts) {
        if (method && typeof method === 'object') return invoke('cdp', method);
        return invoke('cdp', mergeArgs({ method: method, params: params || {} }, opts));
      },
      batch: function (steps, opts) {
        if (Array.isArray(steps)) return invoke('batch', mergeArgs({ steps: steps }, opts));
        return invoke('batch', steps || {});
      },
    };
  }

  function browserCall(op, args) {
    return unwrapHost(__bifrost_browser(String(op), JSON.stringify(args || {})));
  }

  function browserCallAsync(op, args) {
    return __bifrost_browser_async(String(op), JSON.stringify(args || {})).then(unwrapHostAsync);
  }

  globalThis.browser = buildBrowserApi(browserCall);
  globalThis.browser.async = buildBrowserApi(browserCallAsync);
})();
"#;
