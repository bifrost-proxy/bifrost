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
