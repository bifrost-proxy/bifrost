use super::*;

impl ComputerService {
    pub(super) fn exec_window_manage(
        &self,
        args: &Value,
        cfg: &ComputerUseConfig,
        t: Target<'_>,
    ) -> Result<Value> {
        let window_id = opt_u64(args, "window_id");
        let mut focus = opt_bool(args, "focus").unwrap_or(false);
        let (x, y) = (opt_f64(args, "x"), opt_f64(args, "y"));
        let (width, height) = (opt_f64(args, "width"), opt_f64(args, "height"));
        let mut action = opt_str(args, "action")
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_ascii_lowercase);

        if let Some(act) = action.clone() {
            match act.as_str() {
                "minimize" | "close" | "fullscreen" => {}
                "focus" | "unminimize" | "restore" => {
                    focus = true;
                    action = None;
                }
                "move" => {
                    if x.is_none() || y.is_none() {
                        return Err(invalid_arg(
                            "window_manage action 'move' requires both 'x' and 'y'",
                        ));
                    }
                    action = None;
                }
                "resize" => {
                    if width.is_none() || height.is_none() {
                        return Err(invalid_arg(
                            "window_manage action 'resize' requires both 'width' and 'height'",
                        ));
                    }
                    action = None;
                }
                _ => {
                    return Err(invalid_arg(format!(
                        "invalid window_manage action '{act}' (expected 'focus', 'move', 'resize', 'minimize', 'unminimize', 'restore', 'close', or 'fullscreen')"
                    )));
                }
            }
        }
        if x.is_some() != y.is_some() {
            return Err(invalid_arg(
                "window_manage requires both 'x' and 'y' when moving a window",
            ));
        }
        if width.is_some() != height.is_some() {
            return Err(invalid_arg(
                "window_manage requires both 'width' and 'height' when resizing a window",
            ));
        }
        if let (Some(w), Some(h)) = (width, height) {
            if w <= 0.0 || h <= 0.0 || !w.is_finite() || !h.is_finite() {
                return Err(invalid_arg(
                    "window_manage 'width' and 'height' must be positive finite numbers",
                ));
            }
        }
        if !focus && x.is_none() && width.is_none() && action.is_none() {
            return Err(invalid_arg(
                "window_manage requires at least one of 'focus', ('x','y'), ('width','height'), or 'action'",
            ));
        }
        let res = self.backend.manage_window_with_action(
            window_id,
            t.app,
            focus,
            x,
            y,
            width,
            height,
            action.as_deref(),
        )?;
        self.settle_after_control(args, cfg)?;
        Ok(res)
    }

    pub(super) fn exec_state(
        &self,
        args: &Value,
        cfg: &ComputerUseConfig,
        app: Option<&str>,
    ) -> Result<Value> {
        let window_id = opt_u64(args, "window_id");
        let pid = opt_u64(args, "pid").map(|v| v as u32).or_else(|| {
            window_id.and_then(|wid| {
                self.backend
                    .list_windows()
                    .ok()?
                    .into_iter()
                    .find(|w| w.id == wid)
                    .map(|w| w.pid)
            })
        });
        let opts = AxQueryOptions {
            max_depth: opt_u64(args, "max_depth")
                .map(|v| (v as usize).clamp(1, macos_capture::MAX_AX_DEPTH_LIMIT))
                .unwrap_or(macos_capture::DEFAULT_AX_MAX_DEPTH),
            max_nodes: opt_u64(args, "max_nodes")
                .map(|v| (v as usize).clamp(10, 3000))
                .unwrap_or(1200),
            auto_launch: opt_bool(args, "auto_launch").unwrap_or(app.is_some()),
            include_menu_bar: opt_bool(args, "include_menu_bar").unwrap_or(false),
            window_id,
        };
        let query = opt_str(args, "query")
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let interactive_only = opt_bool(args, "interactive_only").unwrap_or(false);
        let disable_diff = opt_bool(args, "disable_diff").unwrap_or(false);
        let full = self.backend.get_ax_tree(app, pid, opts)?;
        let (total, focused, truncated, truncated_reason, omitted_nodes) = (
            full.elements.len(),
            full.focused_element,
            full.truncated,
            full.truncated_reason.clone(),
            full.omitted_nodes,
        );

        let scope = ax_scope::current_ax_scope();
        let base_key = snapshot_cache_key_for_window(app, pid, window_id, full.app.as_deref());
        let mode_suffix = if interactive_only { "|interactive" } else { "" };
        let cache_key = match scope.session_id.as_deref() {
            Some(sid) => format!("session:{sid}|{base_key}{mode_suffix}"),
            None => format!("{base_key}{mode_suffix}"),
        };
        let snapshot_id = self.next_snapshot_id();
        let (returned, ax_text, is_diff) = {
            let mut baselines = self.snapshot_baselines.write();
            let mut scoped_guard = self.scoped_snapshots.write();
            let mut scoped_id_guard = self.scoped_snapshot_ids.write();
            let mut last_guard = self.last_snapshot.write();
            let mut last_id_guard = self.last_snapshot_id.write();
            let prev = baselines.get(&cache_key).or_else(|| {
                (!interactive_only && scope.is_unscoped())
                    .then_some(last_guard.as_ref())
                    .flatten()
            });
            let base_view = if interactive_only {
                full.filter_interactive()
            } else {
                full.clone()
            };
            let res = if let Some(q) = query {
                let filtered = base_view.filter_query(q);
                let text = filtered.render_full();
                (filtered, text, false)
            } else if interactive_only {
                let (text, diff) = if disable_diff {
                    (base_view.render_full(), false)
                } else {
                    base_view.render_diff(prev)
                };
                (base_view.clone(), text, diff)
            } else {
                let (text, diff) = if disable_diff {
                    (full.render_full(), false)
                } else {
                    full.render_diff(prev)
                };
                (full.clone(), text, diff)
            };
            if baselines.len() >= SNAPSHOT_BASELINE_CAPACITY && !baselines.contains_key(&cache_key)
            {
                if let Some(evict_key) = baselines.keys().next().cloned() {
                    baselines.remove(&evict_key);
                }
            }
            baselines.insert(
                cache_key,
                if interactive_only {
                    base_view
                } else {
                    full.clone()
                },
            );
            scoped_guard.insert(&scope, full.app.as_deref(), pid, full.clone());
            scoped_id_guard.insert(&scope, full.app.as_deref(), pid, snapshot_id.clone());
            *last_guard = Some(full);
            *last_id_guard = Some(snapshot_id.clone());
            res
        };
        let screenshot = if opt_bool(args, "include_screenshot").unwrap_or(false) {
            Some(self.capture_screenshot(args, cfg, false)?)
        } else {
            None
        };
        let emit_snapshot = opt_bool(args, "include_snapshot").unwrap_or(false);
        let mut payload = json!({
            "snapshot_id": snapshot_id,
            "ax_text": ax_text,
            "is_diff": is_diff,
            "interactive_only": interactive_only,
            "element_count": returned.elements.len(),
            "total_element_count": total,
            "focused_element": focused,
        });
        if let Some(shot) = screenshot {
            payload["screenshot"] = json!(shot);
        }
        if truncated {
            payload["truncated"] = json!(true);
            if let Some(reason) = truncated_reason {
                payload["truncated_reason"] = json!(reason);
            }
            if let Some(omitted) = omitted_nodes {
                payload["omitted_nodes"] = json!(omitted);
            }
            payload["hint"] = json!(
                "AX tree was truncated; pass --query, --max-depth, or --max-nodes to narrow scope."
            );
        }
        if emit_snapshot {
            payload["snapshot"] = json!(returned);
        }
        if opt_bool(args, "include_document_text").unwrap_or(false) {
            let max_chars = opt_u64(args, "document_max_chars")
                .map(|v| (v as usize).clamp(1, 100_000))
                .unwrap_or(16_000);
            let doc = self.backend.get_document_text(app, pid, max_chars)?;
            payload["document_text"] = json!(doc);
        }
        Ok(payload)
    }
}

pub(super) const SNAPSHOT_BASELINE_CAPACITY: usize = 16;

pub(super) fn snapshot_cache_key_for_window(
    requested_app: Option<&str>,
    pid: Option<u32>,
    window_id: Option<u64>,
    snapshot_app: Option<&str>,
) -> String {
    if let Some(wid) = window_id {
        return format!("win:{wid}");
    }
    snapshot_cache_key(requested_app, pid, snapshot_app)
}

pub(super) fn snapshot_cache_key(
    requested_app: Option<&str>,
    pid: Option<u32>,
    snapshot_app: Option<&str>,
) -> String {
    if let Some(p) = pid {
        return format!("pid:{p}");
    }
    if let Some(name) = snapshot_app.map(str::trim).filter(|s| !s.is_empty()) {
        return format!("app:{}", name.to_ascii_lowercase());
    }
    if let Some(name) = requested_app.map(str::trim).filter(|s| !s.is_empty()) {
        return format!("app:{}", name.to_ascii_lowercase());
    }
    "frontmost".to_string()
}

/// Resolves localized or short app names (e.g. `"密码"` -> `com.apple.Passwords`) against
/// running windows, running apps, and installed app bundles so policy & approval checks
/// always inspect canonical bundle identifiers alongside raw user input.
pub(super) fn resolve_target_policy_identities(
    backend: &dyn ComputerBackend,
    t: Target<'_>,
) -> Vec<(Option<String>, Option<String>)> {
    let app_q = t.app.map(str::trim).filter(|s| !s.is_empty());
    let bundle_q = t.bundle.map(str::trim).filter(|s| !s.is_empty());
    let match_pair = |name: &str, bundle: Option<&str>| -> Option<super::app_match::AppMatchRank> {
        let a = app_q.and_then(|q| super::app_match::match_app_rank(q, Some(name), bundle, None));
        let b = bundle_q.and_then(|q| super::app_match::match_bundle_filter_rank(q, bundle));
        match (a, b) {
            (Some(ar), Some(br)) => Some(ar.min(br)),
            (Some(ar), None) => Some(ar),
            (None, Some(br)) => Some(br),
            (None, None) => None,
        }
    };

    let mut ranked: Vec<(
        super::app_match::AppMatchRank,
        Option<String>,
        Option<String>,
    )> = Vec::new();
    let push_unique = |list: &mut Vec<(
        super::app_match::AppMatchRank,
        Option<String>,
        Option<String>,
    )>,
                       rank: super::app_match::AppMatchRank,
                       name: Option<String>,
                       bundle: Option<String>| {
        if !list.iter().any(|(_, n, b)| *n == name && *b == bundle) {
            list.push((rank, name, bundle));
        }
    };

    if let Ok(windows) = backend.list_windows() {
        for w in windows {
            if let Some(rank) = match_pair(&w.app, w.bundle_id.as_deref()) {
                push_unique(&mut ranked, rank, Some(w.app), w.bundle_id);
            }
        }
    }
    if ranked.is_empty() {
        if let Ok(apps) = backend.list_apps() {
            for a in apps {
                let bid = (!a.id.trim().is_empty()).then_some(a.id);
                if let Some(rank) = match_pair(&a.name, bid.as_deref()) {
                    push_unique(&mut ranked, rank, Some(a.name), bid);
                }
            }
        }
    }
    if ranked.is_empty() {
        if let Ok(installed) = backend.list_installed_apps() {
            for a in installed {
                let bid = (!a.id.trim().is_empty()).then_some(a.id);
                if let Some(rank) = match_pair(&a.name, bid.as_deref()) {
                    push_unique(&mut ranked, rank, Some(a.name), bid);
                }
            }
        }
    }
    let has_exact = ranked.iter().any(|(r, _, _)| {
        matches!(
            r,
            super::app_match::AppMatchRank::ExactBundleId
                | super::app_match::AppMatchRank::ExactName
        )
    });
    ranked
        .into_iter()
        .filter(|(r, _, _)| {
            !has_exact
                || matches!(
                    r,
                    super::app_match::AppMatchRank::ExactBundleId
                        | super::app_match::AppMatchRank::ExactName
                )
        })
        .map(|(_, n, b)| (n, b))
        .collect()
}

#[cfg(test)]
mod cua_regression_tests {
    use super::*;
    use crate::ax::AxRect;
    use parking_lot::Mutex;

    struct TestComputerBackend {
        apps: Mutex<Vec<AppSummary>>,
        windows: Mutex<Vec<WindowSummary>>,
        snapshot: Mutex<AxSnapshot>,
        last_ax_query: Mutex<Option<(Option<u32>, Option<u64>)>>,
    }

    impl TestComputerBackend {
        fn new() -> Self {
            Self {
                apps: Mutex::new(Vec::new()),
                windows: Mutex::new(Vec::new()),
                snapshot: Mutex::new(AxSnapshot::default()),
                last_ax_query: Mutex::new(None),
            }
        }
    }

    impl ComputerBackend for TestComputerBackend {
        fn list_apps(&self) -> Result<Vec<AppSummary>> {
            Ok(self.apps.lock().clone())
        }
        fn list_windows(&self) -> Result<Vec<WindowSummary>> {
            Ok(self.windows.lock().clone())
        }
        fn activate_app(&self, _app: &str) -> Result<()> {
            Ok(())
        }
        fn get_ax_tree(
            &self,
            _app: Option<&str>,
            pid: Option<u32>,
            opts: AxQueryOptions,
        ) -> Result<AxSnapshot> {
            *self.last_ax_query.lock() = Some((pid, opts.window_id));
            Ok(self.snapshot.lock().clone())
        }
        fn screenshot(
            &self,
            _window_id: Option<u64>,
            _max_width: u32,
            _blocked_window_ids: &[u64],
        ) -> Result<ScreenshotOutput> {
            Ok(ScreenshotOutput::default())
        }
        fn click(&self, _x: f64, _y: f64, _b: MouseButton, _n: u32) -> Result<()> {
            Ok(())
        }
        fn type_text(&self, _t: &str) -> Result<()> {
            Ok(())
        }
        fn press_key(&self, _c: &KeyChord) -> Result<()> {
            Ok(())
        }
        fn scroll(
            &self,
            _x: Option<f64>,
            _y: Option<f64>,
            _d: ScrollDirection,
            _n: i32,
        ) -> Result<()> {
            Ok(())
        }
        fn drag(&self, _fx: f64, _fy: f64, _tx: f64, _ty: f64) -> Result<()> {
            Ok(())
        }
        fn paste(&self, _t: &str) -> Result<()> {
            Ok(())
        }
    }

    #[test]
    fn localized_app_name_cannot_bypass_sensitive_or_denied_policy() {
        let backend = Arc::new(TestComputerBackend::new());
        backend.windows.lock().push(WindowSummary {
            id: 777,
            app: "密码".to_string(),
            bundle_id: Some("com.apple.Passwords".to_string()),
            pid: 9001,
            title: "密码".to_string(),
            x: 0.0,
            y: 0.0,
            width: 500.0,
            height: 400.0,
            minimized: None,
            is_private_browser: None,
        });
        backend.windows.lock().push(WindowSummary {
            id: 778,
            app: "计算器".to_string(),
            bundle_id: Some("com.apple.calculator".to_string()),
            pid: 9002,
            title: "计算器".to_string(),
            x: 500.0,
            y: 0.0,
            width: 240.0,
            height: 400.0,
            minimized: None,
            is_private_browser: None,
        });

        let svc = ComputerService::new(backend, AbortSwitch::new());
        let cfg = AutomationConfig::default();

        // P0-3: localized Chinese name "密码" resolves to com.apple.Passwords and is blocked.
        let err = svc
            .execute_command(
                "state",
                &json!({ "app": "密码" }),
                AutomationScope::Observe,
                &cfg,
            )
            .expect_err("localized sensitive app name must be blocked");
        assert!(matches!(err, AutomationError::PolicyDenied(_)));

        // P0-3: deny-app on bundle ID also blocks localized display name "计算器".
        svc.approvals.deny("com.apple.calculator");
        let err = svc
            .execute_command(
                "state",
                &json!({ "app": "计算器" }),
                AutomationScope::Observe,
                &cfg,
            )
            .expect_err("denied bundle_id must block localized app name");
        assert!(matches!(err, AutomationError::PolicyDenied(_)));

        // Approving canonical bundle ID allows localized display name when require_app_approval=true.
        svc.approvals.clear("com.apple.calculator");
        svc.approvals.approve("com.apple.calculator");
        let mut strict_cfg = cfg.clone();
        strict_cfg.computer_use.require_app_approval = true;
        svc.execute_command(
            "state",
            &json!({ "app": "计算器" }),
            AutomationScope::Observe,
            &strict_cfg,
        )
        .expect("approved canonical bundle should allow localized app name");

        assert_eq!(snapshot_cache_key(None, Some(42), None), "pid:42");
        assert_eq!(snapshot_cache_key(Some("Notes"), None, None), "app:notes");
        assert_eq!(snapshot_cache_key(None, None, None), "frontmost");
    }

    #[test]
    fn pid_scoped_windowless_sensitive_app_is_blocked_via_list_apps() {
        let backend = Arc::new(TestComputerBackend::new());
        backend.apps.lock().push(AppSummary {
            id: "com.apple.Passwords".to_string(),
            name: "密码".to_string(),
            pid: 9999,
            active: false,
        });
        let svc = ComputerService::new(backend, AbortSwitch::new());
        let cfg = AutomationConfig::default();
        let err = svc
            .execute_command(
                "state",
                &json!({ "pid": 9999 }),
                AutomationScope::Observe,
                &cfg,
            )
            .expect_err("windowless sensitive app targeted by pid must be blocked");
        assert!(matches!(err, AutomationError::PolicyDenied(_)));
    }

    #[test]
    fn per_target_ax_diff_cache_survives_switching_between_apps() {
        let backend = Arc::new(TestComputerBackend::new());
        let svc = ComputerService::new(backend.clone(), AbortSwitch::new());
        let cfg = AutomationConfig::default();

        let make_snap = |app: &str, val: &str| AxSnapshot {
            app: Some(app.to_string()),
            title: Some(app.to_string()),
            elements: vec![
                AxElement {
                    index: 1,
                    depth: 0,
                    role: "AXWindow".into(),
                    subrole: None,
                    name: Some(app.to_string()),
                    value: None,
                    placeholder: None,
                    description: None,
                    focused: false,
                    disabled: false,
                    selected: false,
                    expanded: None,
                    selected_text: None,
                    actions: vec![],
                    bounds: Some(AxRect {
                        x: 0.0,
                        y: 0.0,
                        width: 400.0,
                        height: 300.0,
                    }),
                    backend_id: None,
                    frame_id: None,
                },
                AxElement {
                    index: 2,
                    depth: 1,
                    role: "AXStaticText".into(),
                    subrole: None,
                    name: Some("Display".into()),
                    value: Some(val.to_string()),
                    placeholder: None,
                    description: None,
                    focused: false,
                    disabled: false,
                    selected: false,
                    expanded: None,
                    selected_text: None,
                    actions: vec![],
                    bounds: None,
                    backend_id: None,
                    frame_id: None,
                },
                AxElement {
                    index: 3,
                    depth: 1,
                    role: "AXButton".into(),
                    subrole: None,
                    name: Some("OK".into()),
                    value: None,
                    placeholder: None,
                    description: None,
                    focused: false,
                    disabled: false,
                    selected: false,
                    expanded: None,
                    selected_text: None,
                    actions: vec!["AXPress".into()],
                    bounds: None,
                    backend_id: None,
                    frame_id: None,
                },
            ],
            ..Default::default()
        };

        *backend.snapshot.lock() = make_snap("Finder", "1 file");
        let r1 = svc
            .execute_command(
                "state",
                &json!({ "app": "Finder" }),
                AutomationScope::Observe,
                &cfg,
            )
            .unwrap();
        assert_eq!(r1["is_diff"], false);

        // Interleave a completely different app (TextEdit).
        *backend.snapshot.lock() = make_snap("TextEdit", "hello");
        let r2 = svc
            .execute_command(
                "state",
                &json!({ "app": "TextEdit" }),
                AutomationScope::Observe,
                &cfg,
            )
            .unwrap();
        assert_eq!(r2["is_diff"], false);

        // Returning to Finder must diff against Finder's cached baseline, not TextEdit's.
        *backend.snapshot.lock() = make_snap("Finder", "2 files");
        let r3 = svc
            .execute_command(
                "state",
                &json!({ "app": "Finder" }),
                AutomationScope::Observe,
                &cfg,
            )
            .unwrap();
        assert_eq!(r3["is_diff"], true);
        assert!(r3["ax_text"].as_str().unwrap().contains("2 files"));
    }

    #[test]
    fn scroll_does_not_leak_screenshot_frame_across_sessions() {
        let backend = Arc::new(TestComputerBackend::new());
        let svc = ComputerService::new(backend, AbortSwitch::new());
        let cfg = AutomationConfig::default();

        // Session A takes an all_displays screenshot (which has scale != 1 or origin != 0).
        *svc.last_screenshot_frame.write() = Some(CachedScreenshotFrame {
            frame: ScreenshotFrame {
                origin_x: -906.0,
                origin_y: 0.0,
                logical_width: 4746.0,
                logical_height: 1080.0,
                image_width: 1920,
                image_height: 437,
                scale_x: 1920.0 / 4746.0,
                scale_y: 437.0 / 1080.0,
                window_id: None,
                app: None,
            },
            captured_at: std::time::Instant::now(),
            session_id: Some("session-a".to_string()),
        });

        // Session B scrolls without taking a screenshot -> must stay in logical space!
        let res_b = svc
            .execute_command(
                "scroll",
                &json!({
                    "x": 1100.0,
                    "y": 350.0,
                    "direction": "down",
                    "settle": false,
                    "_session_id": "session-b",
                }),
                AutomationScope::Control,
                &cfg,
            )
            .unwrap();
        assert_eq!(res_b["scrolled"]["coordinate_space"], "logical");
        assert_eq!(res_b["scrolled"]["x"], 1100.0);
        assert_eq!(res_b["scrolled"]["y"], 350.0);

        // Session A itself still auto-maps image coordinates within TTL.
        let res_a = svc
            .execute_command(
                "scroll",
                &json!({
                    "x": 100.0,
                    "y": 100.0,
                    "direction": "down",
                    "settle": false,
                    "_session_id": "session-a",
                }),
                AutomationScope::Control,
                &cfg,
            )
            .unwrap();
        assert_eq!(res_a["scrolled"]["coordinate_space"], "image");
        assert!(res_a["scrolled"]["x"].as_f64().unwrap() < 0.0);

        // Clearing session-a removes its frame cleanly.
        svc.clear_session_screenshot_frame("session-a");
        assert!(svc.last_screenshot_frame.read().is_none());

        // Fresh anonymous frame (within 60s TTL, session_id=None) must NOT hijack a subsequent
        // anonymous CLI scroll/click unless `coordinate_space: "image"` is explicitly requested.
        *svc.last_screenshot_frame.write() = Some(CachedScreenshotFrame {
            frame: ScreenshotFrame {
                origin_x: 0.0,
                origin_y: 0.0,
                logical_width: 3840.0,
                logical_height: 1080.0,
                image_width: 1920,
                image_height: 540,
                scale_x: 0.5,
                scale_y: 0.5,
                window_id: None,
                app: None,
            },
            captured_at: std::time::Instant::now(),
            session_id: None,
        });
        let res_anon = svc
            .execute_command(
                "scroll",
                &json!({ "x": 466.0, "y": 316.0, "direction": "down", "settle": false }),
                AutomationScope::Control,
                &cfg,
            )
            .unwrap();
        assert_eq!(res_anon["scrolled"]["coordinate_space"], "logical");
        assert_eq!(res_anon["scrolled"]["x"], 466.0);
        assert_eq!(res_anon["scrolled"]["y"], 316.0);

        // Explicit `coordinate_space: "image"` still maps through the cached frame.
        let res_anon_img = svc
            .execute_command(
                "scroll",
                &json!({
                    "x": 466.0,
                    "y": 316.0,
                    "direction": "down",
                    "coordinate_space": "image",
                    "settle": false,
                }),
                AutomationScope::Control,
                &cfg,
            )
            .unwrap();
        assert_eq!(res_anon_img["scrolled"]["coordinate_space"], "image");
        assert_eq!(res_anon_img["scrolled"]["x"], 932.0);
        assert_eq!(res_anon_img["scrolled"]["y"], 632.0);

        // Expired session frame (older than SCREENSHOT_FRAME_AUTO_TTL) falls back to logical space.
        *svc.last_screenshot_frame.write() = Some(CachedScreenshotFrame {
            frame: ScreenshotFrame {
                origin_x: -906.0,
                origin_y: 0.0,
                logical_width: 4746.0,
                logical_height: 1080.0,
                image_width: 1920,
                image_height: 437,
                scale_x: 1920.0 / 4746.0,
                scale_y: 437.0 / 1080.0,
                window_id: None,
                app: None,
            },
            captured_at: std::time::Instant::now() - Duration::from_secs(120),
            session_id: Some("session-a".to_string()),
        });
        let res_stale = svc
            .execute_command(
                "scroll",
                &json!({
                    "x": 300.0,
                    "y": 200.0,
                    "direction": "down",
                    "settle": false,
                    "_session_id": "session-a",
                }),
                AutomationScope::Control,
                &cfg,
            )
            .unwrap();
        assert_eq!(res_stale["scrolled"]["coordinate_space"], "logical");

        // snapshot_cache_key_for_window isolates per-window AX diff baselines.
        assert_eq!(
            snapshot_cache_key_for_window(Some("Finder"), Some(1257), Some(4201), Some("Finder")),
            "win:4201"
        );
        assert_eq!(
            snapshot_cache_key_for_window(Some("Finder"), Some(1257), None, Some("Finder")),
            "pid:1257"
        );

        // Evict oldest baseline when snapshot_baselines exceeds SNAPSHOT_BASELINE_CAPACITY.
        for i in 0..=SNAPSHOT_BASELINE_CAPACITY {
            let app_name = format!("App{i}");
            let _ = svc
                .execute_command(
                    "state",
                    &json!({ "app": app_name }),
                    AutomationScope::Observe,
                    &cfg,
                )
                .unwrap();
        }
        assert!(svc.snapshot_baselines.read().len() <= SNAPSHOT_BASELINE_CAPACITY);

        // Policy empty-candidate is_approved returns false safely.
        assert!(!svc.approvals.is_approved(None, None));
    }

    #[test]
    fn state_window_id_forwards_target_window_resolves_pid_and_enforces_policy() {
        let backend = Arc::new(TestComputerBackend::new());
        *backend.windows.lock() = vec![
            WindowSummary {
                id: 5001,
                app: "Finder".into(),
                bundle_id: Some("com.apple.finder".into()),
                pid: 1257,
                title: "small_dir".into(),
                x: 0.0,
                y: 0.0,
                width: 600.0,
                height: 400.0,
                minimized: None,
                is_private_browser: None,
            },
            WindowSummary {
                id: 5002,
                app: "密码".into(),
                bundle_id: Some("com.apple.Passwords".into()),
                pid: 2222,
                title: "Passwords".into(),
                x: 100.0,
                y: 100.0,
                width: 500.0,
                height: 400.0,
                minimized: None,
                is_private_browser: None,
            },
        ];
        let svc = ComputerService::new(backend.clone(), AbortSwitch::new());
        let cfg = AutomationConfig::default();

        // Passing only --window-id resolves pid from list_windows and forwards opts.window_id.
        let _ = svc
            .execute_command(
                "state",
                &json!({ "window_id": 5001 }),
                AutomationScope::Observe,
                &cfg,
            )
            .unwrap();
        assert_eq!(
            *backend.last_ax_query.lock(),
            Some((Some(1257), Some(5001)))
        );

        // Passing --window-id pointing to a blocked app window is denied by policy.
        let err = svc
            .execute_command(
                "state",
                &json!({ "window_id": 5002 }),
                AutomationScope::Observe,
                &cfg,
            )
            .unwrap_err();
        assert!(matches!(err, AutomationError::PolicyDenied(_)));
    }

    #[test]
    fn concurrent_workers_isolate_ax_snapshots_and_reject_cross_app_element_misclick() {
        let backend = Arc::new(TestComputerBackend::new());
        *backend.windows.lock() = vec![
            WindowSummary {
                id: 1,
                app: "Calculator".to_string(),
                bundle_id: Some("com.apple.calculator".to_string()),
                pid: 101,
                title: "Calculator".to_string(),
                x: 0.0,
                y: 0.0,
                width: 300.0,
                height: 400.0,
                minimized: None,
                is_private_browser: None,
            },
            WindowSummary {
                id: 2,
                app: "Notes".to_string(),
                bundle_id: Some("com.apple.Notes".to_string()),
                pid: 202,
                title: "Notes".to_string(),
                x: 400.0,
                y: 0.0,
                width: 500.0,
                height: 400.0,
                minimized: None,
                is_private_browser: None,
            },
        ];

        let svc = ComputerService::new(backend.clone(), AbortSwitch::new());
        let mut cfg = AutomationConfig::default();
        cfg.computer_use.settle_ms = 0;

        // Worker A scans Calculator.
        *backend.snapshot.lock() = AxSnapshot {
            title: Some("Calculator".into()),
            url: None,
            app: Some("Calculator".into()),
            focused_element: Some(1),
            elements: vec![AxElement {
                index: 1,
                depth: 1,
                role: "AXButton".into(),
                subrole: None,
                name: Some("7".into()),
                value: None,
                placeholder: None,
                description: None,
                focused: true,
                disabled: false,
                selected: false,
                expanded: None,
                selected_text: None,
                actions: vec!["AXPress".into()],
                bounds: Some(AxRect {
                    x: 20.0,
                    y: 40.0,
                    width: 40.0,
                    height: 40.0,
                }),
                backend_id: None,
                frame_id: None,
            }],
            truncated: false,
            truncated_reason: None,
            omitted_nodes: None,
            bounds_omitted: None,
            skipped_frames: Vec::new(),
        };
        svc.execute_command(
            "state",
            &json!({"_session_id": "worker-a", "app": "Calculator"}),
            AutomationScope::Observe,
            &cfg,
        )
        .unwrap();

        // Worker B scans Notes, overwriting global last_snapshot with a destructive button at index 1.
        *backend.snapshot.lock() = AxSnapshot {
            title: Some("Notes".into()),
            url: None,
            app: Some("Notes".into()),
            focused_element: Some(1),
            elements: vec![AxElement {
                index: 1,
                depth: 1,
                role: "AXButton".into(),
                subrole: None,
                name: Some("Delete All".into()),
                value: None,
                placeholder: None,
                description: None,
                focused: true,
                disabled: false,
                selected: false,
                expanded: None,
                selected_text: None,
                actions: vec!["AXPress".into()],
                bounds: Some(AxRect {
                    x: 450.0,
                    y: 60.0,
                    width: 80.0,
                    height: 30.0,
                }),
                backend_id: None,
                frame_id: None,
            }],
            truncated: false,
            truncated_reason: None,
            omitted_nodes: None,
            bounds_omitted: None,
            skipped_frames: Vec::new(),
        };
        svc.execute_command(
            "state",
            &json!({"_session_id": "worker-b", "app": "Notes"}),
            AutomationScope::Observe,
            &cfg,
        )
        .unwrap();

        // Worker A clicks element_index=1 in its own session -> must target Calculator's "7", NOT Notes' "Delete All".
        let click_a = svc
            .execute_command(
                "click",
                &json!({"_session_id": "worker-a", "element_index": 1, "settle": false}),
                AutomationScope::Control,
                &cfg,
            )
            .unwrap();
        assert_eq!(click_a["clicked"]["target"]["name"], "7");

        // Worker A targeting Notes without scanning Notes must fail instead of falling back to Worker B.
        let cross_err = svc
            .execute_command(
                "click",
                &json!({"_session_id": "worker-a", "app": "Notes", "element_index": 1, "settle": false}),
                AutomationScope::Control,
                &cfg,
            )
            .unwrap_err();
        assert!(matches!(cross_err, AutomationError::InvalidArgument(_)));

        // Batch propagates _session_id into child steps when omitted on the step.
        let batch_res = svc
            .execute_command(
                "batch",
                &json!({
                    "_session_id": "worker-a",
                    "steps": [
                        {"command": "click", "args": {"element_index": 1, "settle": false}},
                        {"command": "click", "args": {"_session_id": "worker-b", "element_index": 1, "settle": false}}
                    ]
                }),
                AutomationScope::Control,
                &cfg,
            )
            .unwrap();
        assert_eq!(batch_res["ok"], true);
        assert_eq!(
            batch_res["results"][0]["result"]["clicked"]["target"]["name"],
            "7"
        );

        // Policy identity resolution covers bundle-only match, exact-over-prefix filtering,
        // and fallback to running apps when no matching window exists.
        let pb = TestComputerBackend::new();
        pb.windows.lock().push(WindowSummary {
            id: 1,
            app: "Code".into(),
            bundle_id: Some("com.microsoft.VSCode".into()),
            title: "Main".into(),
            pid: 10,
            x: 0.0,
            y: 0.0,
            width: 800.0,
            height: 600.0,
            minimized: None,
            is_private_browser: None,
        });
        pb.windows.lock().push(WindowSummary {
            id: 2,
            app: "Code Helper".into(),
            bundle_id: Some("com.microsoft.VSCode.helper".into()),
            title: "Helper".into(),
            pid: 11,
            x: 0.0,
            y: 0.0,
            width: 400.0,
            height: 300.0,
            minimized: None,
            is_private_browser: None,
        });
        pb.apps.lock().push(AppSummary {
            name: "WindowlessTool".into(),
            id: "com.example.windowless".into(),
            pid: 42,
            active: false,
        });
        let exact = resolve_target_policy_identities(
            &pb,
            Target {
                app: Some("Code"),
                bundle: None,
            },
        );
        assert_eq!(
            exact,
            vec![(Some("Code".into()), Some("com.microsoft.VSCode".into()))]
        );
        let by_bundle = resolve_target_policy_identities(
            &pb,
            Target {
                app: None,
                bundle: Some("com.microsoft.VSCode"),
            },
        );
        assert_eq!(
            by_bundle,
            vec![(Some("Code".into()), Some("com.microsoft.VSCode".into()))]
        );
        let running_only = resolve_target_policy_identities(
            &pb,
            Target {
                app: Some("WindowlessTool"),
                bundle: None,
            },
        );
        assert_eq!(
            running_only,
            vec![(
                Some("WindowlessTool".into()),
                Some("com.example.windowless".into())
            )]
        );
    }

    #[test]
    fn state_interactive_only_snapshot_id_stale_guard_and_structured_locators() {
        let backend = Arc::new(TestComputerBackend::new());
        let mut static_el = AxElement {
            index: 1,
            depth: 1,
            role: "AXStaticText".to_string(),
            subrole: None,
            name: Some("Banner".to_string()),
            value: None,
            placeholder: None,
            description: None,
            focused: false,
            disabled: false,
            selected: false,
            expanded: None,
            selected_text: None,
            actions: vec![],
            bounds: Some(AxRect {
                x: 0.0,
                y: 0.0,
                width: 100.0,
                height: 20.0,
            }),
            backend_id: Some("static-1".to_string()),
            frame_id: None,
        };
        let mut btn_el = static_el.clone();
        btn_el.index = 2;
        btn_el.role = "AXButton".to_string();
        btn_el.name = Some("Save".to_string());
        btn_el.actions = vec!["AXPress".to_string()];
        btn_el.backend_id = Some("btn-2".to_string());
        static_el.actions.clear();

        *backend.snapshot.lock() = AxSnapshot {
            title: Some("Editor".to_string()),
            url: None,
            app: Some("Notes".to_string()),
            focused_element: Some(2),
            elements: vec![static_el, btn_el],
            ..Default::default()
        };

        let svc = ComputerService::new(backend, AbortSwitch::new());
        let mut cfg = AutomationConfig::default();
        cfg.computer_use.enabled = true;
        cfg.computer_use.settle_ms = 0;

        let st = svc
            .execute_command(
                "state",
                &json!({ "app": "Notes", "interactive_only": true, "include_snapshot": true }),
                AutomationScope::Observe,
                &cfg,
            )
            .expect("state interactive_only");
        assert_eq!(st["interactive_only"], true);
        assert_eq!(st["element_count"], 1);
        assert_eq!(st["total_element_count"], 2);
        let sid = st["snapshot_id"].as_str().expect("snapshot_id").to_string();
        assert!(sid.starts_with("cs_"));
        assert_eq!(st["snapshot"]["elements"][0]["index"], 2);

        // Matching snapshot_id succeeds with structured target locator
        svc.execute_command(
            "click",
            &json!({ "app": "Notes", "target": { "index": 2, "snapshot_id": sid } }),
            AutomationScope::Control,
            &cfg,
        )
        .expect("click with matching snapshot_id");

        // Refresh state to advance snapshot_id, then old snapshot_id fails with STALE_SNAPSHOT
        let st2 = svc
            .execute_command(
                "state",
                &json!({ "app": "Notes", "query": "Save", "interactive_only": true }),
                AutomationScope::Observe,
                &cfg,
            )
            .expect("second state");
        assert_ne!(st2["snapshot_id"], st["snapshot_id"]);

        let stale_err = svc
            .execute_command(
                "click",
                &json!({ "app": "Notes", "element_index": 2, "snapshot_id": st["snapshot_id"] }),
                AutomationScope::Control,
                &cfg,
            )
            .unwrap_err();
        let structured = stale_err.to_structured();
        assert_eq!(structured.error_code, "STALE_SNAPSHOT");
        assert!(structured.retryable);

        // Structured drag locator normalization
        let norm_drag = crate::computer::normalize_computer_args(
            "drag",
            &json!({
                "from": { "x": 10, "y": 20, "space": "image" },
                "to": { "x": 30, "y": 40 }
            }),
        );
        assert_eq!(norm_drag["from_x"], 10);
        assert_eq!(norm_drag["from_y"], 20);
        assert_eq!(norm_drag["to_x"], 30);
        assert_eq!(norm_drag["to_y"], 40);
        assert_eq!(norm_drag["coordinate_space"], "image");

        let norm_target = crate::computer::normalize_computer_args(
            "click",
            &json!({ "target": { "x": 15, "y": 25, "coordinate_space": "logical" } }),
        );
        assert_eq!(norm_target["x"], 15);
        assert_eq!(norm_target["y"], 25);
        assert_eq!(norm_target["coordinate_space"], "logical");
    }

    #[test]
    fn state_interactive_only_supports_incremental_diff_with_isolated_baseline() {
        let backend = Arc::new(TestComputerBackend::new());
        let btn = AxElement {
            index: 1,
            depth: 1,
            role: "AXButton".to_string(),
            subrole: None,
            name: Some("Submit".to_string()),
            value: None,
            placeholder: None,
            description: None,
            focused: false,
            disabled: false,
            selected: false,
            expanded: None,
            selected_text: None,
            actions: vec!["AXPress".to_string()],
            bounds: Some(AxRect {
                x: 0.0,
                y: 0.0,
                width: 80.0,
                height: 24.0,
            }),
            backend_id: Some("btn-1".to_string()),
            frame_id: None,
        };
        let label = AxElement {
            index: 2,
            depth: 1,
            role: "AXStaticText".to_string(),
            subrole: None,
            name: Some("Static Note".to_string()),
            value: None,
            placeholder: None,
            description: None,
            focused: false,
            disabled: false,
            selected: false,
            expanded: None,
            selected_text: None,
            actions: vec![],
            bounds: None,
            backend_id: Some("lbl-2".to_string()),
            frame_id: None,
        };
        *backend.snapshot.lock() = AxSnapshot {
            title: Some("Form".to_string()),
            url: None,
            app: Some("Notes".to_string()),
            focused_element: None,
            elements: vec![btn, label],
            ..Default::default()
        };

        let svc = ComputerService::new(backend, AbortSwitch::new());
        let mut cfg = AutomationConfig::default();
        cfg.computer_use.enabled = true;
        cfg.computer_use.settle_ms = 0;

        let s1 = svc
            .execute_command(
                "state",
                &json!({ "app": "Notes", "interactive_only": true }),
                AutomationScope::Observe,
                &cfg,
            )
            .expect("1st interactive state");
        assert_eq!(s1["is_diff"], false);
        assert!(s1["ax_text"].as_str().unwrap().contains("Submit"));

        let s2 = svc
            .execute_command(
                "state",
                &json!({ "app": "Notes", "interactive_only": true }),
                AutomationScope::Observe,
                &cfg,
            )
            .expect("2nd interactive state");
        assert_eq!(s2["is_diff"], true);

        let s3 = svc
            .execute_command(
                "state",
                &json!({ "app": "Notes", "interactive_only": true, "disable_diff": true }),
                AutomationScope::Observe,
                &cfg,
            )
            .expect("3rd interactive state with disable_diff");
        assert_eq!(s3["is_diff"], false);

        // Full mode baseline is isolated from interactive_only baseline.
        let s_full = svc
            .execute_command(
                "state",
                &json!({ "app": "Notes", "interactive_only": false }),
                AutomationScope::Observe,
                &cfg,
            )
            .expect("full mode first call");
        assert!(s_full["ax_text"].as_str().unwrap().contains("Static Note"));
    }
}
