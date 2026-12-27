//! Visual feedback only. Never synthesize an input event to move the marker.
use super::*;
use crate::computer::WindowSummary;

impl HelperRuntimeState {
    pub(super) fn show(&mut self) {
        self.revision = self.revision.wrapping_add(1);
        self.visible = true;
    }

    pub(super) fn hide(&mut self) {
        self.visible = false;
        self.dragging = false;
        self.clear_pointer();
    }

    fn clear_pointer(&mut self) {
        self.cursor_target = None;
        self.cursor_current = None;
        self.cursor_visible = false;
        self.controls_visible = false;
        self.ripple = None;
    }

    pub(super) fn track_window(&mut self, frame: Option<DisplayBounds>) {
        if self.target == frame {
            return;
        }
        self.controls_visible = false;
        if let (Some(old), Some(new)) = (&self.target, &frame) {
            if old.id == new.id {
                // Keep the pointer relative to a moving window. A switch to
                // another window must not animate across the user's desktop.
                let dx = new.x - old.x;
                let dy = new.y - old.y;
                for point in [&mut self.cursor_target, &mut self.cursor_current]
                    .into_iter()
                    .flatten()
                {
                    point.0 += dx;
                    point.1 += dy;
                }
                if let Some(ring) = &mut self.ripple {
                    ring.x += dx;
                    ring.y += dy;
                }
                self.target = frame;
                return;
            }
        }
        self.clear_pointer();
        self.target = frame;
    }
}

fn focused_point(computer: &ComputerService, window: &WindowSummary) -> Option<(f64, f64)> {
    // Reuse AX geometry; don't request text, focus or a new AX walk on a key press.
    let snapshot = computer.last_snapshot.read();
    let snapshot = snapshot.as_ref()?;
    let app = snapshot.app.as_deref()?;
    if !window.app.eq_ignore_ascii_case(app)
        && !window
            .bundle_id
            .as_deref()
            .is_some_and(|id| id.eq_ignore_ascii_case(app))
    {
        return None;
    }
    let field = snapshot
        .find_by_index(snapshot.focused_element?)?
        .bounds
        .as_ref()?;
    // Point near the end of the field, away from the leading text.
    Some((
        field.x + (field.width - 6.).max(0.),
        field.y + field.height * 0.5,
    ))
}

pub(super) fn keyboard_input(op: &str) -> bool {
    matches!(
        op,
        "type_text" | "press_key" | "key_down" | "key_up" | "paste" | "set_value" | "select_text"
    )
}

pub(super) fn after_input(
    state: &Mutex<HelperRuntimeState>,
    computer: &ComputerService,
    window: Option<&WindowSummary>,
    op: &str,
    args: &Value,
    result: &Value,
) {
    let keyboard = keyboard_input(op);
    // Prefer coordinates already resolved by the action, including scaled
    // screenshots and relative moves. AXPress can return just an element index.
    let point = match op {
        "drag" => {
            let end = &result["dragged"]["to"];
            end[0].as_f64().zip(end[1].as_f64())
        }
        "drag_start" | "drag_move" | "drag_end" | "click" | "hover" | "mouse_move" | "scroll" => [
            "clicked",
            "moved",
            "scrolled",
            "drag_started",
            "drag_moved",
            "drag_ended",
        ]
        .iter()
        .find_map(|k| result.get(*k).and_then(super::rpc::extract_xy))
        .or_else(|| computer.resolve_coordinates(args).ok()),
        "set_value" | "select_text" | "perform_action" | "perform_secondary_action" => {
            computer.resolve_coordinates(args).ok()
        }
        _ if keyboard => window.and_then(|w| focused_point(computer, w)),
        _ => return,
    };
    let mut guard = state.lock();
    if !guard.visible || guard.target.as_ref().map(|w| w.id) != window.map(|w| w.id as u32) {
        return;
    }
    let inside = |&(x, y): &(f64, f64)| {
        guard
            .target
            .as_ref()
            .is_none_or(|frame| cg_point_to_display_local(x, y, frame).is_some())
    };
    let point = point.filter(|p| !keyboard || inside(p)).or_else(|| {
        if !keyboard {
            return None;
        }
        guard.cursor_target.filter(inside).or_else(|| {
            guard.target.as_ref().map(|w| {
                (
                    w.x + (w.width - 26.).max(0.),
                    w.y + 8_f64.min(w.height / 2.),
                )
            })
        })
    });
    if let Some((x, y)) = point {
        guard.cursor_target = Some((x, y));
        guard.cursor_current.get_or_insert((x, y));
        if op == "click" {
            guard.ripple = Some(ClickRipple {
                x,
                y,
                button: args["button"].as_str().unwrap_or("left").to_string(),
                started_at: Instant::now(),
            });
        }
    }
}

pub(super) unsafe fn build_cursor_arrow_path() -> CGPathRef {
    let path = CGPathCreateMutable();
    if path.is_null() {
        return std::ptr::null_mut();
    }
    // Classic crisp pointer arrow with tip at (0, 0) in AppKit (+y up) coordinates.
    CGPathMoveToPoint(path, std::ptr::null(), 0.0, 0.0);
    CGPathAddLineToPoint(path, std::ptr::null(), 0.0, -21.0);
    CGPathAddLineToPoint(path, std::ptr::null(), 5.2, -16.2);
    CGPathAddLineToPoint(path, std::ptr::null(), 8.8, -23.5);
    CGPathAddLineToPoint(path, std::ptr::null(), 11.8, -22.1);
    CGPathAddLineToPoint(path, std::ptr::null(), 8.3, -14.8);
    CGPathAddLineToPoint(path, std::ptr::null(), 15.0, -14.8);
    CGPathCloseSubpath(path);
    path
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::computer::coverage_tests::CovMockBackend;

    #[test]
    fn virtual_pointer_for_keyboard_mouse_and_window_changes() {
        let dir = tempfile::tempdir().unwrap();
        let abort = AbortSwitch::new();
        let backend = Arc::new(CovMockBackend::new());
        let computer = Arc::new(ComputerService::new(backend.clone(), abort.clone()));
        let state = Arc::new(Mutex::new(HelperRuntimeState::new()));
        let mut cfg = AutomationConfig::default();
        cfg.computer_use.settle_ms = 0;
        let send = |op: &str, args: Value| {
            let response = rpc::handle_helper_rpc_request(
                HelperRpcRequest {
                    token: "test".into(),
                    method: "cua.execute".into(),
                    params: json!({"op":op, "args":args, "config":cfg, "approvals":computer.approvals.snapshot()}),
                },
                "test",
                &state,
                &computer,
                &abort,
                dir.path(),
                None,
            );
            assert!(response.ok, "{op}: {:?}", response.error);
            state.lock().cursor_target
        };
        // Keyboard-only sessions have an indicator even without AX geometry.
        assert_eq!(
            send("type_text", json!({"text":"sample","app":null})),
            Some((574., 8.))
        );
        assert_eq!(state.lock().target.as_ref().unwrap().id, 10);
        send("state", json!({"app":"Notes"}));
        assert_eq!(
            send("press_key", json!({"app":"Notes","key":"Tab"})),
            Some((54., 40.))
        );
        assert_eq!(
            send(
                "set_value",
                json!({"app":"Notes","element_index":1,"value":"test"})
            ),
            Some((40., 40.))
        );
        assert_eq!(
            send("click", json!({"app":"Notes","x":90,"y":70})),
            Some((90., 70.))
        );
        assert!(state.lock().ripple.is_some());
        let mut frame = state.lock().target.clone().unwrap();
        frame.x -= 100.;
        frame.y += 80.;
        {
            let mut s = state.lock();
            s.track_window(Some(frame));
            assert_eq!(s.cursor_target, Some((-10., 150.)));
            let ring = s.ripple.as_ref().unwrap();
            assert_eq!((ring.x, ring.y), (-10., 150.));
        }
        // Safari must not use the Notes snapshot or its pending click.
        assert_eq!(
            send("type_text", json!({"app":"Safari","text":"a"})),
            Some((984., 8.))
        );
        assert!(state.lock().ripple.is_none());
        assert_eq!(state.lock().cursor_current, Some((984., 8.)));
        send("hover", json!({"app":"Safari","x":720,"y":115}));
        assert_eq!(
            send("press_key", json!({"app":"Safari","key":"Tab"})),
            Some((720., 115.))
        );
        let windows = backend.windows.read();
        let drag = |window| {
            after_input(
                &state,
                &computer,
                Some(window),
                "drag",
                &json!({}),
                &json!({"dragged":{"to":[731,105]}}),
            )
        };
        drag(&windows[0]);
        assert_eq!(state.lock().cursor_target, Some((720., 115.)));
        drag(&windows[1]);
        assert_eq!(state.lock().cursor_target, Some((731., 105.)));
        state.lock().hide();
        drag(&windows[1]);
        assert!(state.lock().cursor_current.is_none());
        assert!(state.lock().cursor_target.is_none());
    }
}
