//! Targeting for the native Helper. Each synchronous RPC has its own thread.
//! Never infer a destination PID from a caller-provided number or fuzzy name.
use super::{opt_str, opt_u64, DisplayBounds, WindowSummary};
use serde_json::Value;
use std::cell::Cell;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct Destination {
    pub pid: i32,
    pub chromium_window: Option<u32>,
    pub window_id: u32,
    pub origin: (f64, f64),
}

thread_local! {
    static DESTINATION: Cell<Option<Destination>> = const { Cell::new(None) };
}

// The overlay follows its window. Persist the virtual input point in the
// same window-local space so relative motion and implicit scroll follow too.
pub(super) fn to_local((x, y): (f64, f64)) -> (f64, f64) {
    let (ox, oy) = DESTINATION.get().unwrap_or_default().origin;
    (x - ox, y - oy)
}

pub(super) fn to_screen((x, y): (f64, f64)) -> (f64, f64) {
    let (ox, oy) = DESTINATION.get().unwrap_or_default().origin;
    (x + ox, y + oy)
}

#[cfg(target_os = "macos")]
pub(super) fn target_window() -> Option<(i32, u32)> {
    DESTINATION.get().map(|d| (d.pid, d.window_id))
}

pub(super) fn destination() -> Option<i32> {
    DESTINATION.get().map(|d| d.pid)
}

#[cfg(target_os = "macos")]
pub(super) fn chromium_target() -> Option<(i32, u32)> {
    let d = DESTINATION.get()?;
    Some((d.pid, d.chromium_window?))
}

pub(super) fn with_destination<T>(pid: Option<Destination>, execute: impl FnOnce() -> T) -> T {
    struct Reset(Option<Destination>);
    impl Drop for Reset {
        fn drop(&mut self) {
            DESTINATION.set(self.0);
        }
    }
    let _reset = Reset(DESTINATION.replace(pid));
    execute()
}

pub(super) fn resolve<'a>(args: &Value, windows: &'a [WindowSummary]) -> Option<&'a WindowSummary> {
    let app = opt_str(args, "app");
    let bundle = opt_str(args, "bundle_id");
    let id = opt_u64(args, "window_id");
    let pid = opt_u64(args, "pid");
    if app.is_none() && bundle.is_none() && id.is_none() && pid.is_none() {
        return None;
    }
    windows.iter().find(|w| {
        let matches_bundle = |s: &str| {
            w.bundle_id
                .as_deref()
                .is_some_and(|b| b.eq_ignore_ascii_case(s))
        };
        w.pid > 0
            && w.pid <= i32::MAX as u32
            && w.width > 0.
            && w.height > 0.
            && app.is_none_or(|s| w.app.eq_ignore_ascii_case(s) || matches_bundle(s))
            && bundle.is_none_or(matches_bundle)
            && id.is_none_or(|id| w.id == id)
            && pid.is_none_or(|pid| u64::from(w.pid) == pid)
    })
}

pub(super) fn frame(w: &WindowSummary) -> DisplayBounds {
    DisplayBounds {
        id: w.id as u32,
        index: 0,
        x: w.x,
        y: w.y,
        width: w.width,
        height: w.height,
        is_main: false,
    }
}

// Split gestures must stay on the same global event stream through release,
// including emergency abort. Only complete, targeted actions are eligible.
pub(super) fn route(op: &str, args: &Value, window: Option<&WindowSummary>) -> Option<Destination> {
    let w = window?;
    opt_str(args, "app").or_else(|| opt_str(args, "bundle_id"))?;
    let supported = match op {
        "type_text"
        | "mouse_move"
        | "hover"
        | "scroll"
        | "set_value"
        | "perform_action"
        | "perform_secondary_action"
        | "select_text" => true,
        "press_key" => opt_str(args, "action").unwrap_or("press") == "press",
        "click" => {
            super::opt_bool(args, "prefer_ax").unwrap_or(true)
                && opt_u64(args, "click_count").unwrap_or(1) == 1
                && opt_u64(args, "duration_ms").unwrap_or(0) == 0
                && matches!(opt_str(args, "button"), None | Some("left" | "l"))
        }
        _ => false,
    };
    // Chromium can discard process-directed keys while inactive. Use the
    // resolved owner, never an untrusted name supplied in the request.
    let chromium = matches!(op, "type_text" | "press_key")
        && w.bundle_id.as_deref().is_some_and(|id| {
            matches!(
                id.to_ascii_lowercase().as_str(),
                "com.google.chrome"
                    | "com.google.chrome.for.testing"
                    | "com.google.chrome.canary"
                    | "com.google.chrome.beta"
                    | "com.google.chrome.dev"
                    | "org.chromium.chromium"
                    | "com.microsoft.edgemac"
                    | "com.brave.browser"
            )
        });
    supported.then_some(Destination {
        pid: w.pid as i32,
        window_id: w.id as u32,
        origin: (w.x, w.y),
        chromium_window: chromium.then_some(w.id as u32),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn exact_visible_window_in_z_order_and_scoped_geometry() {
        let first = WindowSummary {
            app: "Editor".into(),
            bundle_id: Some("org.editor".into()),
            pid: 42,
            id: 12,
            title: String::new(),
            x: -250.,
            y: 20.,
            width: 100.,
            height: 90.,
        };
        let windows = [
            WindowSummary {
                width: 0.,
                ..first.clone()
            },
            first.clone(),
            WindowSummary {
                id: 14,
                ..first.clone()
            },
        ];
        for args in [
            json!({}),
            json!({"app":"Edit"}),
            json!({"app":"Editor","pid":4}),
            json!({"bundle_id":"org.other"}),
            json!({"window_id":99}),
        ] {
            assert!(resolve(&args, &windows).is_none());
        }
        for args in [
            json!({"app":"editor"}),
            json!({"app":"org.EDITOR"}),
            json!({"pid":42}),
            json!({"bundle_id":"org.editor"}),
        ] {
            assert_eq!(resolve(&args, &windows), Some(&first));
        }
        let w = resolve(&json!({"app":"Editor","window_id":14}), &windows).unwrap();
        let b = frame(w);
        assert_eq!(
            (b.id, b.x, b.y, b.width, b.height),
            (14, -250., 20., 100., 90.)
        );
        let args = json!({"app":"Editor"});
        for op in [
            "type_text",
            "click",
            "set_value",
            "perform_secondary_action",
            "press_key",
            "scroll",
            "hover",
            "mouse_move",
            "select_text",
            "perform_action",
        ] {
            assert_eq!(route(op, &args, Some(w)).map(|d| d.pid), Some(42));
        }
        for op in [
            "drag",
            "key_down",
            "key_up",
            "drag_move",
            "activate",
            "paste",
        ] {
            assert_eq!(route(op, &args, Some(w)), None);
        }
        for other in [
            json!({"app":"Editor","prefer_ax":false}),
            json!({"app":"Editor","button":"right"}),
            json!({"app":"Editor","click_count":2}),
            json!({"app":"Editor","duration_ms":10}),
            json!({"pid":42}),
        ] {
            assert_eq!(route("click", &other, Some(w)), None);
        }
        assert_eq!(
            route("press_key", &json!({"app":"Editor","action":"up"}), Some(w)),
            None
        );
        assert_eq!(route("type_text", &args, None), None);
        let mut browser = w.clone();
        browser.bundle_id = Some("com.google.Chrome".into());
        for op in ["type_text", "press_key", "click"] {
            let d = route(op, &args, Some(&browser)).unwrap();
            assert_eq!(d.window_id, 14);
            assert_eq!(d.chromium_window, (op != "click").then_some(14));
        }
        assert_eq!(
            route("type_text", &args, Some(w)).unwrap().chromium_window,
            None
        );
    }

    #[test]
    fn nested_foreground_fallback_is_local_to_one_rpc() {
        with_destination(
            Some(Destination {
                pid: 42,
                ..Default::default()
            }),
            || {
                assert_eq!(std::thread::spawn(destination).join().unwrap(), None);
                assert_eq!(with_destination(None, destination), None);
                assert_eq!(destination(), Some(42));
            },
        );
        assert_eq!(destination(), None);
    }
}
