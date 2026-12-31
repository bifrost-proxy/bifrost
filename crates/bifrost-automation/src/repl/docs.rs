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
         Persistent QuickJS session (`session_id` keeps bindings; top-level `const`/`let` redeclarable; `reset:true` clears; final expression is return value, no top-level `return`).\n\
         Scopes -> {comp} | {brow}\n\
         Runtime -> 32 MiB mem, 1 MiB stack, `timeout_ms` (default 30000, 100..=120000) & Esc/AbortSwitch interrupt loops/awaits immediately.\n\
         Errors -> Host calls throw/reject `Error` (`e.code`, `e.error_code`, `e.retryable`, `e.hint`).\n\
         Async -> Promises & top-level `await` auto-resolve; screenshots lift into `images`. Use `*.async.*`, `asyncSleep(ms)`, `parallel(tasks)` for concurrency.\n\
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
        "Observe: `status()`, `apps(opts?)`, `windows(appOrOpts?)`, `state(opts?)` (`{app,query,interactive_only,max_depth,max_nodes,disable_diff,include_snapshot,include_screenshot}` -> `snapshot_id`), `waitForElement({app?,query,timeout_ms?,interactive_only?})`, `screenshot({window_id,display_index,all_displays,format:'jpeg'|'png',max_width,region})`.\n",
    );
    if scope.allows_control() {
        out.push_str(
            "Control: `activate(app)`, `launchApp(app)`, `click({element_index,snapshot_id?}|{x,y,coordinate_space?:'logical'|'image',button?,modifiers?}|{target})`, `mouseMove(opts)`, `setValue({element_index,value,snapshot_id?})`, `performAction({element_index,action,snapshot_id?})`, `performSecondaryAction(opts)`, `selectText(opts)`, `typeText(text,opts?)`, `pressKey(key,opts?)`, `keyDown/keyUp(key,opts?)`, `scroll({direction,amount,x,y,coordinate_space?:'logical'|'image',app?})`, `drag({from,to,coordinate_space?:'logical'|'image',...})`, `dragStart/dragMove/dragEnd(opts)`, `paste(text,opts?)`, `clipboardGet()`, `clipboardSet(text,opts?)`, `windowManage(opts)`, `approveApp/denyApp/clearAppApproval(app)`, `abort(opts?)`, `batch(steps,opts?)`, `call(op,args)`.\n",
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
        "Observe: `status()`, `tabs()` -> `{endpoint,tabs:[...]}` (array is `.tabs`), `state({tab_id,query,interactive_only,disable_diff,include_snapshot,include_screenshot})` -> `{snapshot_id,ax_text,element_count,snapshot?:{elements}}`, `waitForElement`, `screenshot`, `console/network/networkDetail/inspectStyle/diagnose/perf`, `extractContent()`, `profiles()`, `history()`, `printPdf()`, `waitForResponse()`.\n",
    );
    if scope.allows_control() {
        out.push_str(
            "Control: `launch({url?,isolated_profile?,profile_dir?,profile_directory?,proxy_port?}?)` (reuses already-open browser / default profile unless `isolated_profile:true`), `openTab(url,opts?)` (alias `newTab`) -> `{tab_id,id,url,claimed}`, `closeTab/activateTab(tabId)`, `navigate(url,opts?)`, `back/forward/reload(opts?)`, `click({element_index,snapshot_id?}|{selector}|{x,y,coordinate_space?:'viewport'|'document'|'image',screenshot_id?}|{target})`, `hover(opts)`, `drag({from,to}|{from_selector,from_x,from_y,to_selector,to_x,to_y},coordinate_space?,steps?,duration_ms?)`, `typeText(text,{dispatch_key_events?})`, `setValue(opts)`, `selectText(opts)`, `selectOption({element_index|selector,value|label|index|values|labels|indices/*single or array*/,additive?})`, `uploadFile(opts)`, `pressKey(key,opts?)`, `scroll(opts)`, `handleDialog({accept?,prompt_text?,tab_id?})`, `waitFor(opts)`, `downloads(opts?)`, `cookies({action:\"get\"|\"set\"|\"clear\",url?,name?,value?,domain?,all?})`, `storage({storage_type|kind:\"local\"|\"session\",action,key?,value?})`, `setViewport(opts)`, `emulate(opts)`, `claimTab/releaseTab(tabId)`, `finalizeTabs()`, `eval(expr,opts?)`, `cdp(method,params?,opts?)`, `batch(steps,opts?)`, `call(op,args)`.\n",
        );
    } else {
        out.push_str("Control methods require `browser_use=control`.\n");
    }
    out.push_str("Proxy: `devtools.*` (pages/diagnose/console/network/domQuery/inspectStyle/eval), `traffic.*` (list/get/matchCandidates).\n");
    out.push_str("Recovery: `status()` auto-enables `codex_compat` / returns `recommended_actions`. Codex ~10s per-CDP-command timeout; `browser.async.*` concurrent.\n");
    out
}

fn examples_section() -> &'static str {
    "\n## Examples\n\
     1) Wait for an interactive element, click with stale-snapshot protection, and emit screenshot:\n\
     ```js\n\
     const hit = browser.waitForElement({ query: 'Submit', timeout_ms: 3000 });\n\
     if (hit.found) {\n\
       browser.click({ element_index: hit.element.index, snapshot_id: hit.snapshot_id });\n\
       emitImage(browser.screenshot());\n\
     }\n\
     ({ clicked: hit.found, attempts: hit.attempts });\n\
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
      if (typeof parsed.__bifrost_err_retryable === 'boolean') {
        err.retryable = parsed.__bifrost_err_retryable;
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

  function pickMatchedElement(st, query) {
    const els = (st && st.snapshot && Array.isArray(st.snapshot.elements)) ? st.snapshot.elements : [];
    if (!els.length) return null;
    if (!query) return els[0];
    const needle = String(query).trim().toLowerCase();
    return els.find(function (e) {
      const hay = ((e.name || '') + ' ' + (e.value || '') + ' ' + (e.placeholder || '') + ' ' + (e.role || '')).toLowerCase();
      return hay.indexOf(needle) !== -1;
    }) || els[0];
  }

  function makeWaitForElementSync(invoke, defaultOpts) {
    return function (opts) {
      const cfg = strOrObj(opts, 'query');
      const timeoutMs = Math.max(100, Math.min(Number(cfg.timeout_ms || 5000), 60000));
      const pollMs = Math.max(50, Math.min(Number(cfg.poll_ms || 200), 2000));
      const deadline = Date.now() + timeoutMs;
      const stateArgs = Object.assign({
        disable_diff: true,
        include_snapshot: true,
        interactive_only: cfg.interactive_only !== undefined ? !!cfg.interactive_only : true,
      }, defaultOpts || {});
      if (cfg.app !== undefined) stateArgs.app = cfg.app;
      if (cfg.tab_id !== undefined) stateArgs.tab_id = cfg.tab_id;
      if (cfg.query !== undefined) stateArgs.query = cfg.query;
      if (cfg.max_depth !== undefined) stateArgs.max_depth = cfg.max_depth;
      if (cfg.max_nodes !== undefined) stateArgs.max_nodes = cfg.max_nodes;
      if (cfg.selector && !cfg.query) {
        invoke('wait_for', { selector: cfg.selector, tab_id: cfg.tab_id, timeout_ms: timeoutMs });
      }
      let attempts = 0;
      let lastSnapshotId = null;
      while (true) {
        attempts += 1;
        const st = invoke('state', stateArgs);
        if (st && st.snapshot_id) lastSnapshotId = st.snapshot_id;
        const el = pickMatchedElement(st, cfg.query);
        if (el) {
          return { found: true, element: el, snapshot_id: lastSnapshotId, attempts: attempts, state: st };
        }
        if (Date.now() >= deadline) {
          if (cfg.throw_on_timeout) {
            const err = new Error('waitForElement timed out after ' + timeoutMs + 'ms');
            err.code = 'timeout';
            err.retryable = true;
            throw err;
          }
          return { found: false, element: null, snapshot_id: lastSnapshotId, attempts: attempts };
        }
        sleep(Math.min(pollMs, Math.max(10, deadline - Date.now())));
      }
    };
  }

  function makeWaitForElementAsync(invoke, defaultOpts) {
    return async function (opts) {
      const cfg = strOrObj(opts, 'query');
      const timeoutMs = Math.max(100, Math.min(Number(cfg.timeout_ms || 5000), 60000));
      const pollMs = Math.max(50, Math.min(Number(cfg.poll_ms || 200), 2000));
      const deadline = Date.now() + timeoutMs;
      const stateArgs = Object.assign({
        disable_diff: true,
        include_snapshot: true,
        interactive_only: cfg.interactive_only !== undefined ? !!cfg.interactive_only : true,
      }, defaultOpts || {});
      if (cfg.app !== undefined) stateArgs.app = cfg.app;
      if (cfg.tab_id !== undefined) stateArgs.tab_id = cfg.tab_id;
      if (cfg.query !== undefined) stateArgs.query = cfg.query;
      if (cfg.max_depth !== undefined) stateArgs.max_depth = cfg.max_depth;
      if (cfg.max_nodes !== undefined) stateArgs.max_nodes = cfg.max_nodes;
      if (cfg.selector && !cfg.query) {
        await invoke('wait_for', { selector: cfg.selector, tab_id: cfg.tab_id, timeout_ms: timeoutMs });
      }
      let attempts = 0;
      let lastSnapshotId = null;
      while (true) {
        attempts += 1;
        const st = await invoke('state', stateArgs);
        if (st && st.snapshot_id) lastSnapshotId = st.snapshot_id;
        const el = pickMatchedElement(st, cfg.query);
        if (el) {
          return { found: true, element: el, snapshot_id: lastSnapshotId, attempts: attempts, state: st };
        }
        if (Date.now() >= deadline) {
          if (cfg.throw_on_timeout) {
            const err = new Error('waitForElement timed out after ' + timeoutMs + 'ms');
            err.code = 'timeout';
            err.retryable = true;
            throw err;
          }
          return { found: false, element: null, snapshot_id: lastSnapshotId, attempts: attempts };
        }
        await asyncSleep(Math.min(pollMs, Math.max(10, deadline - Date.now())));
      }
    };
  }

  function buildComputerApi(invoke, isAsync) {
    return {
      call: invoke,
      status: function () { return invoke('status', {}); },
      apps: function (opts) { return invoke('apps', opts || {}); },
      windows: function (opts) { return invoke('windows', strOrObj(opts, 'app')); },
      activate: function (app) { return invoke('activate', strOrObj(app, 'app')); },
      launchApp: function (app) { return invoke('launch_app', strOrObj(app, 'app')); },
      state: function (opts) { return invoke('state', strOrObj(opts, 'app')); },
      waitForElement: isAsync ? makeWaitForElementAsync(invoke) : makeWaitForElementSync(invoke),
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

  globalThis.computer = buildComputerApi(computerCall, false);
  globalThis.computer.async = buildComputerApi(computerCallAsync, true);

  function buildBrowserApi(invoke, isAsync) {
    return {
      call: invoke,
      status: function (opts) { return invoke('status', opts || {}); },
      launch: function (opts) { return invoke('launch', strOrObj(opts, 'url')); },
      tabs: function (opts) { return invoke('tabs', opts || {}); },
      openTab: function (url, opts) { return invoke('open_tab', strOrObj(url, 'url', opts)); },
      newTab: function (url, opts) { return invoke('open_tab', strOrObj(url, 'url', opts)); },
      closeTab: function (tabId) { return invoke('close_tab', strOrObj(tabId, 'tab_id')); },
      activateTab: function (tabId) { return invoke('activate_tab', strOrObj(tabId, 'tab_id')); },
      navigate: function (url, opts) { return invoke('navigate', strOrObj(url, 'url', opts)); },
      back: function (opts) { return invoke('back', opts || {}); },
      forward: function (opts) { return invoke('forward', opts || {}); },
      reload: function (opts) { return invoke('reload', opts || {}); },
      state: function (opts) { return invoke('state', opts || {}); },
      waitForElement: isAsync ? makeWaitForElementAsync(invoke) : makeWaitForElementSync(invoke),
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
      network: function (opts) { return invoke('network', opts || {}); },
      networkDetail: function (requestId, opts) { return invoke('network_detail', strOrObj(requestId, 'request_id', opts)); },
      inspectStyle: function (opts) { return invoke('inspect_style', strOrObj(opts, 'selector')); },
      diagnose: function (opts) { return invoke('diagnose', opts || {}); },
      perf: function (opts) { return invoke('perf', opts || {}); },
      emulate: function (opts) { return invoke('emulate', opts || {}); },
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

  globalThis.browser = buildBrowserApi(browserCall, false);
  globalThis.browser.async = buildBrowserApi(browserCallAsync, true);

  function proxyCall(surface, op, args) {
    return unwrapHost(__bifrost_proxy_api(String(surface), String(op), JSON.stringify(args || {})));
  }

  function proxyCallAsync(surface, op, args) {
    return __bifrost_proxy_api_async(String(surface), String(op), JSON.stringify(args || {})).then(unwrapHostAsync);
  }

  function buildDevtoolsApi(invoke) {
    return {
      status: function (opts) { return invoke('devtools', 'status', opts || {}); },
      pages: function (opts) { return invoke('devtools', 'pages', opts || {}); },
      page: function (pageId, opts) { return invoke('devtools', 'page', strOrObj(pageId, 'page_id', opts)); },
      snapshot: function (pageId, opts) { return invoke('devtools', 'snapshot', strOrObj(pageId, 'page_id', opts)); },
      diagnose: function (pageId, opts) { return invoke('devtools', 'diagnose', strOrObj(pageId, 'page_id', opts)); },
      console: function (pageId, opts) { return invoke('devtools', 'console', strOrObj(pageId, 'page_id', opts)); },
      network: function (pageId, opts) { return invoke('devtools', 'network', strOrObj(pageId, 'page_id', opts)); },
      domQuery: function (pageId, opts) { return invoke('devtools', 'dom_query', strOrObj(pageId, 'page_id', opts)); },
      domGet: function (pageId, opts) { return invoke('devtools', 'dom_get', strOrObj(pageId, 'page_id', opts)); },
      inspectStyle: function (pageId, opts) { return invoke('devtools', 'inspect_style', strOrObj(pageId, 'page_id', opts)); },
      eval: function (pageId, expression, opts) {
        return invoke('devtools', 'eval', mergeArgs({ page_id: pageId, expression: expression }, opts));
      },
    };
  }

  function buildTrafficApi(invoke) {
    return {
      list: function (opts) { return invoke('traffic', 'list', opts || {}); },
      get: function (id, opts) { return invoke('traffic', 'get', strOrObj(id, 'id', opts)); },
      byClientReqId: function (id, opts) { return invoke('traffic', 'by_client_req_id', strOrObj(id, 'client_req_id', opts)); },
      matchCandidates: function (opts) { return invoke('traffic', 'match_candidates', strOrObj(opts, 'url')); },
    };
  }

  globalThis.devtools = buildDevtoolsApi(proxyCall);
  globalThis.devtools.async = buildDevtoolsApi(proxyCallAsync);
  globalThis.traffic = buildTrafficApi(proxyCall);
  globalThis.traffic.async = buildTrafficApi(proxyCallAsync);
})();
"#;
