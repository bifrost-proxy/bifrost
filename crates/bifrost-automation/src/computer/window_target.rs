//! Targeting for the native Helper. Each synchronous RPC has its own thread.
//! Never infer a destination PID from a caller-provided number or fuzzy name.
use super::{opt_str, opt_u64, DisplayBounds, WindowSummary};
use parking_lot::Mutex;
use serde_json::Value;
use std::cell::Cell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct Destination {
    pub pid: i32,
    pub chromium_window: Option<u32>,
    pub window_id: u32,
    pub origin: (f64, f64),
}

thread_local! {
    static DESTINATION: Cell<Option<Destination>> = const { Cell::new(None) };
    #[cfg(target_os = "macos")]
    static REQUEST_WINDOWS: std::cell::RefCell<Option<Vec<WindowSummary>>> =
        const { std::cell::RefCell::new(None) };
}

#[cfg(target_os = "macos")]
pub(crate) fn cached_request_windows() -> Option<Vec<WindowSummary>> {
    REQUEST_WINDOWS.with(|slot| slot.borrow().clone())
}

/// Binds a pre-fetched window list for the duration of a single read-only request (e.g. `state`)
/// so policy checks and AX root resolution do not re-enumerate CoreGraphics & offscreen AXWindows
/// multiple times within the same RPC.
#[cfg(target_os = "macos")]
pub(crate) fn with_cached_windows<T>(
    windows: Option<Vec<WindowSummary>>,
    execute: impl FnOnce() -> T,
) -> T {
    struct Reset(Option<Vec<WindowSummary>>);
    impl Drop for Reset {
        fn drop(&mut self) {
            REQUEST_WINDOWS.with(|slot| *slot.borrow_mut() = self.0.take());
        }
    }
    let prev = REQUEST_WINDOWS.with(|slot| std::mem::replace(&mut *slot.borrow_mut(), windows));
    let _reset = Reset(prev);
    execute()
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
    windows
        .iter()
        .enumerate()
        .filter_map(|(z_order, w)| {
            if w.pid == 0 || w.pid > i32::MAX as u32 || w.width <= 0. || w.height <= 0. {
                return None;
            }
            if id.is_some_and(|target_id| w.id != target_id)
                || pid.is_some_and(|target_pid| u64::from(w.pid) != target_pid)
            {
                return None;
            }
            let rank = if app.is_some() || bundle.is_some() {
                super::app_match::match_window_rank(w, app, bundle, None)?
            } else {
                super::app_match::AppMatchRank::ExactBundleId
            };
            Some(((rank, z_order), w))
        })
        .min_by_key(|(key, _)| *key)
        .map(|(_, w)| w)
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

static CHROMIUM_BUNDLE_CACHE: LazyLock<Mutex<HashMap<PathBuf, bool>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
const MAX_CHROMIUM_BUNDLE_CACHE_ENTRIES: usize = 128;

fn entry_name_lower(entry: &std::fs::DirEntry) -> Option<String> {
    entry.file_name().to_str().map(str::to_ascii_lowercase)
}

fn dir_has_chromium_renderer_helper(dir: &Path) -> bool {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return false;
    };
    for entry in entries.flatten() {
        let Some(name) = entry_name_lower(&entry) else {
            continue;
        };
        if name.ends_with(".app") && name.contains("helper") && name.contains("renderer") {
            return true;
        }
    }
    false
}

/// Inspects an `.app` bundle's `Contents/Frameworks` (and Electron `app.asar`) to detect
/// Chromium, Electron, or CEF runtimes structurally without relying on a hardcoded app list.
pub(crate) fn bundle_uses_chromium_or_electron_framework(bundle_path: &Path) -> bool {
    if bundle_path.join("Contents/Resources/app.asar").is_file() {
        return true;
    }
    let frameworks_dir = bundle_path.join("Contents/Frameworks");
    let Ok(entries) = std::fs::read_dir(&frameworks_dir) else {
        return false;
    };
    for entry in entries.flatten() {
        let Some(name) = entry_name_lower(&entry) else {
            continue;
        };
        // Electron & CEF apps place renderer helper apps directly in Contents/Frameworks/
        if name.ends_with(".app") && name.contains("helper") && name.contains("renderer") {
            return true;
        }
        if !name.ends_with(".framework") {
            continue;
        }
        if name.contains("electron")
            || name.contains("chromium")
            || name.contains("chrome framework")
            || name.contains("edge framework")
            || name.contains("brave browser framework")
        {
            return true;
        }
        // Custom-branded Chromium/CEF frameworks (e.g. Lark/Feishu, Arc, internal forks)
        // ship a Chromium multi-process `Helpers/*Helper (Renderer).app` or `chrome_100_percent.pak`.
        let fw_path = entry.path();
        if dir_has_chromium_renderer_helper(&fw_path.join("Helpers"))
            || fw_path.join("Resources/chrome_100_percent.pak").is_file()
            || fw_path
                .join("Versions/Current/Resources/chrome_100_percent.pak")
                .is_file()
        {
            return true;
        }
    }
    false
}

fn bundle_is_chromium_or_electron_cached(bundle_path: &Path) -> bool {
    let mut cache = CHROMIUM_BUNDLE_CACHE.lock();
    if let Some(&cached) = cache.get(bundle_path) {
        return cached;
    }
    let detected = bundle_uses_chromium_or_electron_framework(bundle_path);
    if cache.len() >= MAX_CHROMIUM_BUNDLE_CACHE_ENTRIES {
        cache.clear();
    }
    cache.insert(bundle_path.to_path_buf(), detected);
    detected
}

/// Minimal generic fallback used only when a process bundle path cannot be resolved
/// (for example synthetic windows in unit tests or non-macOS test targets).
fn fallback_chromium_bundle_id(bundle_id: Option<&str>) -> bool {
    bundle_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .is_some_and(|id| {
            let lower = id.to_ascii_lowercase();
            lower.starts_with("com.google.chrome")
                || lower.starts_with("com.microsoft.edgemac")
                || lower.starts_with("com.brave.browser")
                || lower.starts_with("org.chromium.")
                || lower.starts_with("com.electron.")
        })
}

/// Detects whether a running application uses a Chromium/Electron/CEF renderer by inspecting
/// its on-disk `.app/Contents/Frameworks/` bundle (with lightweight path caching), falling
/// back to minimal generic bundle-ID prefixes only when no bundle path is available.
pub(crate) fn is_chromium_or_electron_process(pid: Option<u32>, bundle_id: Option<&str>) -> bool {
    #[cfg(target_os = "macos")]
    if let Some(path) = pid.and_then(super::macos_objc::running_application_bundle_path) {
        return bundle_is_chromium_or_electron_cached(&path);
    }
    #[cfg(not(target_os = "macos"))]
    let _ = pid;
    fallback_chromium_bundle_id(bundle_id)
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
    // Chromium and Electron apps can discard process-directed keys while inactive.
    // Use the resolved owner, never an untrusted name supplied in the request.
    let chromium = matches!(op, "type_text" | "press_key")
        && is_chromium_or_electron_process(Some(w.pid), w.bundle_id.as_deref());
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
            minimized: None,
            is_private_browser: None,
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
        // Synthetic bundle-ID fallback works when no on-disk bundle path exists.
        for (app_name, bid) in [
            ("Edge", Some("com.microsoft.edgemac")),
            ("Brave", Some("com.brave.browser")),
            ("CustomElectron", Some("com.electron.internal-tool")),
            ("Chromium", Some("org.chromium.Chromium")),
        ] {
            let synthetic = WindowSummary {
                app: app_name.into(),
                bundle_id: bid.map(str::to_string),
                pid: u32::MAX,
                ..w.clone()
            };
            let dest = route("type_text", &json!({"app": app_name}), Some(&synthetic)).unwrap();
            assert_eq!(dest.chromium_window, Some(14));
        }
        assert!(!is_chromium_or_electron_process(
            Some(u32::MAX),
            Some("com.apple.TextEdit")
        ));

        // Structural bundle detection identifies Electron, CEF, and branded Chromium forks
        // (including internal/future apps) without any hardcoded app list.
        let tmp = tempfile::tempdir().unwrap();
        let electron_app = tmp.path().join("InternalTool.app");
        std::fs::create_dir_all(
            electron_app.join("Contents/Frameworks/Electron Framework.framework"),
        )
        .unwrap();
        assert!(bundle_is_chromium_or_electron_cached(&electron_app));
        // Second call hits cache.
        assert!(bundle_is_chromium_or_electron_cached(&electron_app));

        let cef_app = tmp.path().join("BrandedApp.app");
        std::fs::create_dir_all(cef_app.join(
            "Contents/Frameworks/Branded Framework.framework/Helpers/Branded Helper (Renderer).app",
        ))
        .unwrap();
        assert!(bundle_uses_chromium_or_electron_framework(&cef_app));

        let asar_app = tmp.path().join("AsarApp.app");
        std::fs::create_dir_all(asar_app.join("Contents/Resources")).unwrap();
        std::fs::write(asar_app.join("Contents/Resources/app.asar"), b"asar").unwrap();
        assert!(bundle_uses_chromium_or_electron_framework(&asar_app));

        let helper_app = tmp.path().join("DirectHelper.app");
        std::fs::create_dir_all(
            helper_app.join("Contents/Frameworks/Direct Helper (Renderer).app"),
        )
        .unwrap();
        assert!(bundle_uses_chromium_or_electron_framework(&helper_app));

        let native_app = tmp.path().join("NativeApp.app");
        std::fs::create_dir_all(native_app.join("Contents/Frameworks/SomeNative.framework"))
            .unwrap();
        assert!(!bundle_uses_chromium_or_electron_framework(&native_app));
        std::fs::write(native_app.join("Contents/Frameworks/libfoo.dylib"), b"").unwrap();
        assert!(!bundle_uses_chromium_or_electron_framework(&native_app));
        assert!(!bundle_uses_chromium_or_electron_framework(
            &tmp.path().join("Missing.app")
        ));
        let pak_app = tmp.path().join("PakApp.app");
        std::fs::create_dir_all(pak_app.join("Contents/Frameworks/Custom.framework/Resources"))
            .unwrap();
        std::fs::write(
            pak_app.join("Contents/Frameworks/Custom.framework/Resources/chrome_100_percent.pak"),
            b"pak",
        )
        .unwrap();
        assert!(bundle_uses_chromium_or_electron_framework(&pak_app));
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
