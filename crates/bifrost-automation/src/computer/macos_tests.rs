use super::*;

#[test]
fn macos_window_and_app_listing_succeeds_safely() {
    let backend = MacOsComputerBackend::new();
    let windows = backend.list_windows().expect("list_windows");
    let apps = backend.list_apps().expect("list_apps");
    assert!(apps.len() <= windows.len());
    let displays = backend.list_displays().expect("list_displays");
    assert!(!displays.is_empty());
    let (cx, cy) = backend.cursor_position().expect("cursor_position");
    assert!(cx.is_finite() && cy.is_finite());
    let _ = backend.frontmost_app().expect("frontmost");
    let _ = backend.is_screen_locked();
    let _ = backend.list_installed_apps().expect("installed_apps");
    let _ = backend.ui_busy_and_signature().expect("ui_busy");
    let sw = AbortSwitch::new();
    backend.on_takeover_start(&sw);
    backend.on_takeover_end();
    assert_eq!(
        truncate_document_text("hello world", 5).as_deref(),
        Some("hello")
    );
    assert_eq!(truncate_document_text("   ", 5), None);
    assert_eq!(truncate_document_text("hello", 0), None);
}

#[test]
fn macos_modifier_flags_maps_all_modifiers() {
    let chord = crate::keymap::parse_key_chord("Ctrl+Alt+Shift+Super+c").unwrap();
    assert_eq!(
        modifier_flags_from_modifiers(chord.modifiers),
        K_CG_EVENT_FLAG_MASK_CONTROL
            | K_CG_EVENT_FLAG_MASK_ALTERNATE
            | K_CG_EVENT_FLAG_MASK_SHIFT
            | K_CG_EVENT_FLAG_MASK_COMMAND
    );
}

#[test]
fn macos_held_key_tracking_dedups_and_drains_cleanly() {
    let backend = MacOsComputerBackend::new();
    backend.record_key_down(56, K_CG_EVENT_FLAG_MASK_SHIFT);
    backend.record_key_down(56, K_CG_EVENT_FLAG_MASK_SHIFT);
    backend.record_key_down(55, K_CG_EVENT_FLAG_MASK_COMMAND);
    assert_eq!(backend.held_keys.lock().len(), 2);

    backend.record_key_up(56);
    assert_eq!(
        *backend.held_keys.lock(),
        vec![(55, K_CG_EVENT_FLAG_MASK_COMMAND)]
    );

    let drained = backend.drain_held_keys();
    assert_eq!(drained, vec![(55, K_CG_EVENT_FLAG_MASK_COMMAND)]);
    assert!(backend.held_keys.lock().is_empty());

    // Release tracked inputs releases both held keys and any dangling active drag.
    backend.record_key_down(59, K_CG_EVENT_FLAG_MASK_CONTROL);
    *backend.active_drag.lock() = Some((120.0, 240.0));
    let mut released_keys = Vec::new();
    let mut released_drags = Vec::new();
    backend.release_tracked_inputs_with(
        |kc, fl| released_keys.push((kc, fl)),
        |x, y| released_drags.push((x, y)),
    );
    assert_eq!(released_keys, vec![(59, K_CG_EVENT_FLAG_MASK_CONTROL)]);
    assert_eq!(released_drags, vec![(120.0, 240.0)]);
    assert!(backend.held_keys.lock().is_empty());
    assert!(backend.active_drag.lock().is_none());

    // Prior active drag is released before starting a new drag.
    *backend.active_drag.lock() = Some((10.0, 20.0));
    let mut prior_drags = Vec::new();
    backend.release_prior_drag_with(|x, y| prior_drags.push((x, y)));
    assert_eq!(prior_drags, vec![(10.0, 20.0)]);
    assert!(backend.active_drag.lock().is_none());
}

#[test]
fn owned_ax_ref_and_walk_ax_deduplicate_cyclic_elements() {
    let pid = std::process::id() as i32;
    // SAFETY: Creating valid owned CoreFoundation AXUIElementRefs for current process + system-wide.
    let raw_a = unsafe { AXUIElementCreateApplication(pid) };
    let raw_b = unsafe { AXUIElementCreateApplication(pid) };
    let raw_sys = unsafe { AXUIElementCreateSystemWide() };
    assert!(!raw_a.is_null() && !raw_b.is_null() && !raw_sys.is_null());

    let ref_a = OwnedAxRef(raw_a);
    let ref_b = OwnedAxRef(raw_b);
    let ref_sys = OwnedAxRef(raw_sys);

    assert_eq!(ref_a, ref_b);
    assert_ne!(ref_a, ref_sys);
    let null_a = OwnedAxRef(std::ptr::null_mut());
    let null_b = OwnedAxRef(std::ptr::null_mut());
    assert_eq!(null_a, null_b);
    assert_ne!(null_a, ref_a);
    assert_ne!(ref_a, null_a);

    let mut set = HashSet::new();
    assert!(set.insert(OwnedAxRef(std::ptr::null_mut())));
    assert!(set.insert(unsafe { OwnedAxRef::retain(ref_a.0) }));
    assert!(
        !set.insert(unsafe { OwnedAxRef::retain(ref_b.0) }),
        "CFEqual AXUIElementRef must be deduplicated in HashSet"
    );
    assert!(set.insert(unsafe { OwnedAxRef::retain(ref_sys.0) }));
    assert_eq!(set.len(), 3);

    let mut walk_state = AxWalkState {
        max_depth: 3,
        max_nodes: 50,
        include_menu_bar: false,
        focused_ref: None,
        focused_index: None,
        elements: Vec::new(),
        handles: Vec::new(),
        visited: HashSet::new(),
        truncated_by_nodes: false,
        truncated_by_depth: false,
        omitted_nodes: 0,
    };
    walk_ax(std::ptr::null_mut(), 0, &mut walk_state);
    assert!(walk_state.elements.is_empty());

    walk_ax(ref_a.0, 0, &mut walk_state);
    let count_after_first = walk_state.elements.len();
    assert!(count_after_first >= 1);
    walk_ax(ref_b.0, 1, &mut walk_state);
    assert_eq!(walk_state.elements.len(), count_after_first);

    let mut doc_visited_count = 0usize;
    let mut doc_visited_refs = HashSet::new();
    doc_visited_refs.insert(unsafe { OwnedAxRef::retain(ref_a.0) });
    assert_eq!(
        find_document_text_in_tree(
            ref_b.0,
            0,
            &mut doc_visited_count,
            &mut doc_visited_refs,
            256
        ),
        None
    );
    assert_eq!(doc_visited_count, 0);
    assert_eq!(
        find_document_text_in_tree(
            std::ptr::null_mut(),
            0,
            &mut doc_visited_count,
            &mut doc_visited_refs,
            256
        ),
        None
    );

    let backend = MacOsComputerBackend::new();
    let _ = backend.screenshot_with_options(None, Some(999), false, 320, &[]);
    let _ = backend.screenshot_with_format(None, Some(999), false, ScreenshotFormat::Png, 320, &[]);
    let _ = backend.screenshot_with_context(
        None,
        Some(999),
        false,
        ScreenshotFormat::Png,
        320,
        &[],
        &["1Password".to_string()],
    );
}

#[test]
fn ax_press_falls_back_only_on_explicit_unsupported_action() {
    assert!(MacOsComputerBackend::press_result(0).unwrap());
    for rc in [-25206, -25208] {
        assert!(!MacOsComputerBackend::press_result(rc).unwrap());
    }
    for rc in [-25204, -25202, -25211, -1] {
        assert!(MacOsComputerBackend::press_result(rc).is_err());
    }
    // A point outside any display cannot have an actionable element in this test process.
    let backend = MacOsComputerBackend::new();
    let hit = backend.ax_press_at(std::process::id() as i32, -1_000_000., -1_000_000.);
    if macos_is_accessibility_trusted() {
        assert!(!hit.unwrap());
    } else {
        assert!(hit.is_err());
    }
}

#[test]
fn macos_modifier_helpers_and_menu_bar_pruning_behave_accurately() {
    assert_eq!(standalone_modifier_flag(55), K_CG_EVENT_FLAG_MASK_COMMAND);
    assert_eq!(standalone_modifier_flag(54), K_CG_EVENT_FLAG_MASK_COMMAND);
    assert_eq!(standalone_modifier_flag(56), K_CG_EVENT_FLAG_MASK_SHIFT);
    assert_eq!(standalone_modifier_flag(60), K_CG_EVENT_FLAG_MASK_SHIFT);
    assert_eq!(standalone_modifier_flag(58), K_CG_EVENT_FLAG_MASK_ALTERNATE);
    assert_eq!(standalone_modifier_flag(61), K_CG_EVENT_FLAG_MASK_ALTERNATE);
    assert_eq!(standalone_modifier_flag(59), K_CG_EVENT_FLAG_MASK_CONTROL);
    assert_eq!(standalone_modifier_flag(62), K_CG_EVENT_FLAG_MASK_CONTROL);
    assert_eq!(standalone_modifier_flag(0), 0);

    let all_mods = Modifiers {
        ctrl: true,
        alt: true,
        shift: true,
        meta: true,
    };
    assert_eq!(
        modifier_keycodes_from_modifiers(all_mods),
        vec![59, 58, 56, 55]
    );
    assert!(modifier_keycodes_from_modifiers(Modifiers::default()).is_empty());

    assert!(ax_tree::should_skip_ax_subtree("AXMenuBar", false));
    assert!(ax_tree::should_skip_ax_subtree("AXMenuBarItem", false));
    assert!(!ax_tree::should_skip_ax_subtree("AXMenuBar", true));
    assert!(!ax_tree::should_skip_ax_subtree("AXMenuBarItem", true));
    assert!(!ax_tree::should_skip_ax_subtree("AXWindow", false));
    assert!(!ax_tree::should_skip_ax_subtree("AXMenu", false));
}

#[test]
fn plan_key_events_and_synthetic_event_stamping_prevent_sticky_modifiers_and_self_abort() {
    // Super+s Press: keyDown with Command, keyUp with 0, then Command keyUp with 0.
    let chord = crate::keymap::parse_key_chord("Super+s").unwrap();
    let (down, ups) = plan_key_events(
        chord.mac_keycode.unwrap(),
        chord.modifiers,
        KeyAction::Press,
    );
    assert_eq!(down, Some((1, true, K_CG_EVENT_FLAG_MASK_COMMAND)));
    assert_eq!(ups, vec![(1, false, 0), (55, false, 0)]);

    // Standalone key-down / key-up Super (P2-4).
    let super_chord = crate::keymap::parse_key_chord("Super").unwrap();
    let (d_down, d_ups) = plan_key_events(
        super_chord.mac_keycode.unwrap(),
        super_chord.modifiers,
        KeyAction::Down,
    );
    assert_eq!(d_down, Some((55, true, K_CG_EVENT_FLAG_MASK_COMMAND)));
    assert!(d_ups.is_empty());

    let (u_down, u_ups) = plan_key_events(
        super_chord.mac_keycode.unwrap(),
        super_chord.modifiers,
        KeyAction::Up,
    );
    assert!(u_down.is_none());
    assert_eq!(u_ups, vec![(55, false, 0)]);

    // Plain Escape Press has zero flags and no extra modifier releases.
    let esc = crate::keymap::parse_key_chord("Escape").unwrap();
    let (e_down, e_ups) =
        plan_key_events(esc.mac_keycode.unwrap(), esc.modifiers, KeyAction::Press);
    assert_eq!(e_down, Some((53, true, 0)));
    assert_eq!(e_ups, vec![(53, false, 0)]);

    // Exercise private CGEventSource + synthetic event stamping on an unposted CGEvent.
    #[link(name = "CoreGraphics", kind = "framework")]
    extern "C" {
        fn CGEventGetFlags(event: CGEventRef) -> u64;
        fn CGEventGetIntegerValueField(event: CGEventRef, field: u32) -> i64;
    }
    unsafe {
        let key_ev = build_key_event(53, true, 0, Some(&[b'x' as u16]));
        assert!(!key_ev.is_null());
        assert_eq!(CGEventGetFlags(key_ev), 0);
        assert_eq!(
            CGEventGetIntegerValueField(key_ev, macos_objc::K_CG_EVENT_SOURCE_USER_DATA),
            macos_objc::BIFROST_SYNTHETIC_EVENT_USER_DATA
        );
        CFRelease(key_ev.cast());

        let mouse_ev = build_mouse_event(
            K_CG_EVENT_LEFT_MOUSE_DOWN,
            CGPoint { x: 100.0, y: 200.0 },
            0,
            K_CG_EVENT_FLAG_MASK_SHIFT,
            Some(1),
        );
        assert!(!mouse_ev.is_null());
        assert_eq!(CGEventGetFlags(mouse_ev), K_CG_EVENT_FLAG_MASK_SHIFT);
        assert_eq!(
            CGEventGetIntegerValueField(mouse_ev, macos_objc::K_CG_EVENT_SOURCE_USER_DATA),
            macos_objc::BIFROST_SYNTHETIC_EVENT_USER_DATA
        );
        CFRelease(mouse_ev.cast());

        let scroll_ev = build_scroll_event(1, -3, 0);
        assert!(!scroll_ev.is_null());
        assert_eq!(CGEventGetFlags(scroll_ev), 0);
        assert_eq!(
            CGEventGetIntegerValueField(scroll_ev, macos_objc::K_CG_EVENT_SOURCE_USER_DATA),
            macos_objc::BIFROST_SYNTHETIC_EVENT_USER_DATA
        );
        CFRelease(scroll_ev.cast());
    }
}

#[test]
fn input_cleanup_guard_always_releases_modifiers_and_restores_cursor() {
    let mut released = false;
    let mut restored = None;
    {
        let _guard = InputCleanupGuard::with_hooks(
            Some((123.0, 456.0)),
            Modifiers {
                meta: true,
                ..Modifiers::default()
            },
            |_| released = true,
            |x, y| restored = Some((x, y)),
        );
    }
    assert!(released);
    assert_eq!(restored, Some((123.0, 456.0)));

    let mut released_none = false;
    let mut restored_none = None;
    {
        let _guard = InputCleanupGuard::with_hooks(
            Some((10.0, 20.0)),
            Modifiers::default(),
            |_| released_none = true,
            |x, y| restored_none = Some((x, y)),
        );
    }
    assert!(!released_none);
    assert_eq!(restored_none, Some((10.0, 20.0)));

    let _noop = input_cleanup_guard(None, Modifiers::default());
}

#[test]
fn select_ax_window_index_matches_requested_window_id_and_handles_missing_entries() {
    assert_eq!(
        ax_tree::select_ax_window_index(&[Some(101), None, Some(202), Some(303)], 202),
        Some(2)
    );
    assert_eq!(
        ax_tree::select_ax_window_index(&[Some(101), None, Some(303)], 999),
        None
    );
    assert_eq!(ax_tree::select_ax_window_index(&[], 101), None);
    assert!(ax_tree::find_target_ax_window(std::ptr::null_mut(), 101).is_none());
    // Exercise non-null AXUIElementRef safely on the current test process (no AXWindows).
    let self_app = unsafe { AXUIElementCreateApplication(std::process::id() as i32) };
    assert!(ax_tree::find_target_ax_window(self_app, u64::MAX).is_none());
    unsafe { CFRelease(self_app.cast()) };
}

#[test]
fn electron_ax_retry_and_scoped_ax_handles_behave_safely() {
    // Readiness retry runs ONLY on first_activation, up to 2 times for hollow shells.
    assert!(should_retry_ax_walk(true, 1, 0));
    assert!(should_retry_ax_walk(true, 3, 1));
    assert!(!should_retry_ax_walk(true, 4, 0));
    assert!(!should_retry_ax_walk(true, 1, 2));
    assert!(!should_retry_ax_walk(false, 1, 0));
    assert!(!should_retry_ax_walk(false, 2, 1));

    // Null element safely returns false; valid process AXUIElementRef does not panic.
    assert!(!enable_ax_accessibility_for_app(std::ptr::null_mut()));
    let pid = std::process::id() as i32;
    let raw_app = unsafe { AXUIElementCreateApplication(pid) };
    let owned_app = OwnedAxRef(raw_app);
    let walked = walk_ax_once(
        owned_app.0,
        AxQueryOptions {
            max_depth: 2,
            max_nodes: 20,
            auto_launch: false,
            include_menu_bar: false,
            window_id: None,
        },
    );
    assert!(!walked.elements.is_empty());
    let _ = enable_ax_accessibility_for_app(owned_app.0);

    // Scoped ax_handles prevent Worker B from overwriting Worker A's retained AXUIElementRefs.
    let backend = MacOsComputerBackend::new();
    let sys_ref = OwnedAxRef(unsafe { AXUIElementCreateSystemWide() });
    let scope_a = crate::computer::ax_scope::AxScopeContext::from_args(&json!({
        "_session_id": "worker-a",
        "app": "Calculator"
    }));
    let scope_b = crate::computer::ax_scope::AxScopeContext::from_args(&json!({
        "_session_id": "worker-b",
        "app": "Notes"
    }));
    backend.ax_handles.lock().insert(
        &scope_a,
        Some("Calculator"),
        Some(pid as u32),
        Arc::new(vec![unsafe { OwnedAxRef::retain(owned_app.0) }]),
    );
    backend.ax_handles.lock().insert(
        &scope_b,
        Some("Notes"),
        Some(999_999),
        Arc::new(vec![unsafe { OwnedAxRef::retain(sys_ref.0) }]),
    );

    let got_a = crate::computer::ax_scope::with_ax_scope(scope_a.clone(), || {
        backend.get_retained_handle(1)
    })
    .expect("worker A handle preserved");
    let got_b = crate::computer::ax_scope::with_ax_scope(scope_b.clone(), || {
        backend.get_retained_handle(1)
    })
    .expect("worker B handle preserved");
    assert_eq!(got_a, owned_app);
    assert_eq!(got_b, sys_ref);
    assert_ne!(got_a, got_b);
}

#[test]
fn typed_key_steps_and_ax_walk_retry_driver_cover_all_branches() {
    let steps = plan_typed_key_steps("a\r\nb\nc\rd\t你🌱");
    assert_eq!(steps.len(), 10);
    assert_eq!(steps[1], TypedKeyStep::Return);
    assert_eq!(steps[3], TypedKeyStep::Return);
    assert_eq!(steps[5], TypedKeyStep::Return);
    assert_eq!(steps[7], TypedKeyStep::Tab);
    assert!(matches!(steps[8], TypedKeyStep::Unicode(_, 1)));
    assert!(matches!(steps[9], TypedKeyStep::Unicode(_, 2)));
    let mut posted = Vec::new();
    dispatch_typed_key_steps(&steps, |kc, down, flags, uni| {
        posted.push((kc, down, flags, uni.map(|u| u.to_vec())));
        Ok(())
    })
    .unwrap();
    assert_eq!(posted.len(), steps.len() * 2);
    assert_eq!(posted[2], (36, true, 0, None));
    assert_eq!(posted[3], (36, false, 0, None));
    assert_eq!(posted[14], (48, true, 0, None));
    assert_eq!(posted[15], (48, false, 0, None));
    assert_eq!(posted[18].3.as_deref().map(<[u16]>::len), Some(2));

    // Retry driver retries hollow tree on first_activation and stops as soon as elements materialize.
    let mut walks = 0usize;
    let mut delays = Vec::new();
    let result = run_ax_walk_with_retries(
        true,
        &[100, 150],
        || {
            walks += 1;
            if walks < 3 {
                1usize
            } else {
                12usize
            }
        },
        |count| *count,
        |d| delays.push(d),
    );
    assert_eq!(result, 12);
    assert_eq!(walks, 3);
    assert_eq!(delays, vec![100, 150]);

    // Caps at 2 retries on first_activation when tree stays hollow; zero retries after first activation.
    let mut hollow_walks = 0usize;
    let mut hollow_delays = Vec::new();
    let hollow = run_ax_walk_with_retries(
        true,
        &[100, 150],
        || {
            hollow_walks += 1;
            2usize
        },
        |count| *count,
        |d| hollow_delays.push(d),
    );
    assert_eq!(hollow, 2);
    assert_eq!(hollow_walks, 3);
    assert_eq!(hollow_delays, vec![100, 150]);

    let mut repeat_walks = 0usize;
    let mut repeat_delays = Vec::new();
    let repeat = run_ax_walk_with_retries(
        false,
        &[100, 150],
        || {
            repeat_walks += 1;
            1usize
        },
        |count| *count,
        |d| repeat_delays.push(d),
    );
    assert_eq!(repeat, 1);
    assert_eq!(repeat_walks, 1);
    assert!(repeat_delays.is_empty());

    let backend = MacOsComputerBackend::new();
    let (pid_opt, _) = backend.resolve_target_pid_and_bundle(None, Some(std::process::id()));
    assert_eq!(pid_opt, Some(std::process::id()));
    let _ = backend.resolve_target_pid_and_bundle(None, None);

    let pid = std::process::id() as i32;
    let raw_app = unsafe { AXUIElementCreateApplication(pid) };
    let owned_app = OwnedAxRef(raw_app);
    let scope =
        crate::computer::ax_scope::AxScopeContext::from_args(&json!({"_session_id": "s-meta"}));
    backend.store_scoped_ax_handles(
        scope.clone(),
        Some("TestApp"),
        Some(pid as u32),
        Some("com.example.TestApp".into()),
        vec![unsafe { OwnedAxRef::retain(owned_app.0) }],
    );
    let got = crate::computer::ax_scope::with_ax_scope(
        crate::computer::ax_scope::AxScopeContext::from_args(&json!({
            "_session_id": "s-meta",
            "bundle_id": "com.example.TestApp"
        })),
        || backend.get_retained_handle(1),
    );
    assert_eq!(got, Some(owned_app));
}

#[test]
fn collect_ax_tree_and_ime_strategy_and_synthetic_mouse_tap_callback_execute_cleanly() {
    let backend = MacOsComputerBackend::new();
    let pid = std::process::id() as i32;
    let raw_app = unsafe { AXUIElementCreateApplication(pid) };
    let owned_app = OwnedAxRef(raw_app);
    let scope = crate::computer::ax_scope::AxScopeContext::from_args(&json!({
        "_session_id": "worker-collect",
        "app": "TestRunner"
    }));
    let snap = backend.collect_ax_tree_for_root(
        owned_app.0,
        Some("TestRunner"),
        Some(pid as u32),
        AxQueryOptions {
            max_depth: 2,
            max_nodes: 20,
            auto_launch: false,
            include_menu_bar: false,
            window_id: None,
        },
        scope.clone(),
    );
    assert!(!snap.elements.is_empty());
    let retained =
        crate::computer::ax_scope::with_ax_scope(scope, || backend.get_retained_handle(1));
    assert!(retained.is_some());

    let snap_nodes = build_ax_snapshot(
        Some("VSCode".into()),
        AxWalkState {
            max_depth: 1,
            max_nodes: 1,
            include_menu_bar: false,
            focused_ref: None,
            focused_index: None,
            elements: Vec::new(),
            handles: Vec::new(),
            visited: HashSet::new(),
            truncated_by_nodes: true,
            truncated_by_depth: false,
            omitted_nodes: 5,
        },
    );
    assert_eq!(snap_nodes.truncated_reason.as_deref(), Some("max_nodes"));
    assert_eq!(snap_nodes.omitted_nodes, Some(5));

    let snap_depth = build_ax_snapshot(
        Some("VSCode".into()),
        AxWalkState {
            max_depth: 1,
            max_nodes: 10,
            include_menu_bar: false,
            focused_ref: None,
            focused_index: None,
            elements: Vec::new(),
            handles: Vec::new(),
            visited: HashSet::new(),
            truncated_by_nodes: false,
            truncated_by_depth: true,
            omitted_nodes: 2,
        },
    );
    assert_eq!(snap_depth.truncated_reason.as_deref(), Some("max_depth"));

    // Electron target triggers readiness retry path safely on hollow tree.
    let _electron_snap = backend.collect_ax_tree_for_root(
        owned_app.0,
        Some("Visual Studio Code"),
        Some(pid as u32),
        AxQueryOptions {
            max_depth: 1,
            max_nodes: 10,
            auto_launch: false,
            include_menu_bar: false,
            window_id: None,
        },
        crate::computer::ax_scope::AxScopeContext::from_args(&json!({"_session_id": "electron"})),
    );

    // Exercise macos_objc::escape_tap_callback directly with real in-memory CGEvents (never posted to OS).
    let sw = AbortSwitch::new();
    sw.mark_takeover_active(15_000);
    macos_objc::ensure_escape_listener(&sw);
    macos_objc::reset_mouse_takeover_tracker();
    unsafe {
        // Without ForegroundMouseTakeoverGuard armed (default), physical mouse motion never aborts.
        for x in [100.0, 200.0, 320.0] {
            let phys = CGEventCreateMouseEvent(
                std::ptr::null_mut(),
                K_CG_EVENT_MOUSE_MOVED,
                CGPoint { x, y: 100.0 },
                0,
            );
            assert_eq!(
                macos_objc::invoke_escape_tap_for_test(K_CG_EVENT_MOUSE_MOVED, phys),
                phys
            );
            CFRelease(phys.cast());
        }
        assert!(!sw.is_aborted());

        // When opted-in foreground takeover is armed, synthetic events are ignored while sustained physical motion aborts.
        let _armed = macos_objc::ForegroundMouseTakeoverGuard::enter(true, false);
        let syn_ev = build_mouse_event(
            K_CG_EVENT_MOUSE_MOVED,
            CGPoint { x: 400.0, y: 400.0 },
            0,
            0,
            None,
        );
        assert_eq!(
            macos_objc::invoke_escape_tap_for_test(K_CG_EVENT_MOUSE_MOVED, syn_ev),
            syn_ev
        );
        CFRelease(syn_ev.cast());
        assert!(!sw.is_aborted());

        for x in [100.0, 170.0, 240.0] {
            let phys = CGEventCreateMouseEvent(
                std::ptr::null_mut(),
                K_CG_EVENT_MOUSE_MOVED,
                CGPoint { x, y: 100.0 },
                0,
            );
            assert_eq!(
                macos_objc::invoke_escape_tap_for_test(K_CG_EVENT_MOUSE_MOVED, phys),
                phys
            );
            CFRelease(phys.cast());
        }
        assert!(sw.is_aborted());
    }
}

#[test]
fn prioritized_pid_selection_chromium_retry_count_and_cached_window_list_work() {
    use std::collections::HashMap;

    let mut running = HashMap::new();
    running.insert(
        100,
        macos_objc::RunningAppInfo {
            pid: 100,
            name: Some("ChatGPT".into()),
            bundle_id: Some("com.openai.codex".into()),
            executable_name: Some("ChatGPT".into()),
            active: true,
        },
    );
    let chatgpt_win = WindowSummary {
        id: 1,
        app: "ChatGPT".into(),
        bundle_id: Some("com.openai.codex".into()),
        pid: 100,
        title: "ChatGPT".into(),
        x: 0.0,
        y: 0.0,
        width: 900.0,
        height: 700.0,
        minimized: None,
        is_private_browser: None,
    };

    // Empty query and --app Code when only ChatGPT (com.openai.codex) is running -> None.
    assert_eq!(
        select_best_app_pid("   ", std::slice::from_ref(&chatgpt_win), &running),
        None
    );
    assert_eq!(
        select_best_app_pid("Code", std::slice::from_ref(&chatgpt_win), &running),
        None
    );

    // Add VS Code windowless running app -> resolved via running apps even without window.
    running.insert(
        200,
        macos_objc::RunningAppInfo {
            pid: 200,
            name: Some("Code".into()),
            bundle_id: Some("com.microsoft.VSCode".into()),
            executable_name: Some("Code".into()),
            active: false,
        },
    );
    assert_eq!(
        select_best_app_pid("Code", std::slice::from_ref(&chatgpt_win), &running),
        Some(200)
    );

    // Exact running app outranks token-matched window; exact window beats running app on tie.
    let vs_insiders_win = WindowSummary {
        id: 2,
        app: "Visual Studio Code".into(),
        bundle_id: Some("com.microsoft.VSCodeInsiders".into()),
        pid: 201,
        title: "Insiders".into(),
        x: 0.0,
        y: 0.0,
        width: 1000.0,
        height: 800.0,
        minimized: None,
        is_private_browser: None,
    };
    assert_eq!(
        select_best_app_pid(
            "Code",
            &[chatgpt_win.clone(), vs_insiders_win.clone()],
            &running
        ),
        Some(200)
    );
    assert_eq!(
        select_best_app_pid(
            "Visual Studio Code",
            std::slice::from_ref(&vs_insiders_win),
            &running
        ),
        Some(201)
    );
    let vs_code_win = WindowSummary {
        id: 3,
        app: "Code".into(),
        bundle_id: Some("com.microsoft.VSCode".into()),
        pid: 200,
        title: "bg_target.txt".into(),
        x: 0.0,
        y: 0.0,
        width: 1200.0,
        height: 800.0,
        minimized: None,
        is_private_browser: None,
    };
    assert_eq!(
        select_best_app_pid("Code", &[chatgpt_win, vs_code_win.clone()], &running),
        Some(200)
    );

    // Effective AX walk count treats hollow Electron chrome (<=8 without AXWebArea) as 0.
    let chrome_el = AxElement {
        index: 1,
        depth: 0,
        role: "AXWindow".into(),
        subrole: None,
        name: None,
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
        backend_id: None,
        frame_id: None,
    };
    assert_eq!(
        effective_ax_walk_count(true, std::slice::from_ref(&chrome_el)),
        0
    );
    assert_eq!(
        effective_ax_walk_count(false, std::slice::from_ref(&chrome_el)),
        1
    );
    let mut web_el = chrome_el.clone();
    web_el.role = "AXWebArea".into();
    assert_eq!(effective_ax_walk_count(true, &[chrome_el, web_el]), 2);

    // Request-scoped cached window list short-circuits MacOsComputerBackend::list_windows.
    let backend = MacOsComputerBackend::new();
    let cached = crate::computer::window_target::with_cached_windows(
        Some(vec![vs_code_win.clone()]),
        || backend.list_windows().unwrap(),
    );
    assert_eq!(cached.len(), 1);
    assert_eq!(cached[0].id, 3);

    // Adaptive depth + CG window bounds + O(1) bundle ID lookup.
    assert_eq!(macos_capture::effective_ax_max_depth(16, true), 36);
    assert_eq!(macos_capture::effective_ax_max_depth(16, false), 16);
    assert_eq!(macos_capture::effective_ax_max_depth(40, true), 40);
    assert_eq!(macos_capture::effective_ax_max_depth(100, false), 64);
    assert!(macos_capture::cg_window_bounds(0).is_none());
    if let Ok(wins) = macos_capture::list_on_screen_windows_checked() {
        if let Some(w) = wins.first() {
            let _ = macos_capture::cg_window_bounds(w.id);
        }
    }
    assert!(macos_objc::running_application_bundle_id(0).is_none());
    let _ = macos_objc::running_application_bundle_id(std::process::id());

    // Null OwnedAxRef clone & live resolve_app_pid on nonexistent app.
    let null_ax = OwnedAxRef(std::ptr::null_mut());
    assert!(null_ax.clone().0.is_null());
    assert!(backend
        .resolve_app_pid("__bifrost_nonexistent_test_app_xyz__")
        .is_none());

    // macos_window settle timeout, multi-step animation drift, and post-resize set_pos error.
    assert!(
        !crate::computer::macos_window::wait_for_window_fullscreen_state(
            true,
            &mut || Some(false),
            &mut |_| {},
        )
    );
    let before_rect = crate::ax::AxRect {
        x: 100.0,
        y: 100.0,
        width: 500.0,
        height: 400.0,
    };
    let mut drift_step = 0usize;
    let drifted = crate::computer::macos_window::wait_for_window_pos_settle(
        Some(&before_rect),
        300.0,
        200.0,
        &mut || {
            drift_step += 1;
            let x = match drift_step {
                1 => 150.0,
                2 => 210.0,
                _ => 240.0,
            };
            Some(crate::ax::AxRect {
                x,
                y: 160.0,
                width: 500.0,
                height: 400.0,
            })
        },
        &mut |_| {},
    );
    assert_eq!(drifted.unwrap().x, 240.0);

    let pos_attempts = std::cell::Cell::new(0usize);
    let size_called = std::cell::Cell::new(false);
    let post_err = crate::computer::macos_window::apply_window_geometry_with(
        Some((2800.0, 140.0)),
        Some((600.0, 420.0)),
        |_, _| {
            size_called.set(true);
            0
        },
        |_, _| {
            let n = pos_attempts.get() + 1;
            pos_attempts.set(n);
            if n == 1 {
                0
            } else {
                -25204
            }
        },
        || {
            if !size_called.get() {
                Some(crate::ax::AxRect {
                    x: 2400.0,
                    y: 140.0,
                    width: 1100.0,
                    height: 800.0,
                })
            } else {
                Some(crate::ax::AxRect {
                    x: 2740.0,
                    y: 140.0,
                    width: 600.0,
                    height: 420.0,
                })
            }
        },
        |_| {},
    );
    assert!(post_err.is_err());
}
