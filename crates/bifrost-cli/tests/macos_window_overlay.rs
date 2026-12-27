#![cfg(target_os = "macos")]

use std::process::{Child, Command};
use std::time::{Duration, Instant};

use bifrost_automation::computer::CuaHelperClient;
use serde_json::json;

// The AppKit tests share one WindowServer session, even with isolated data dirs.
static APPKIT: std::sync::Mutex<()> = std::sync::Mutex::new(());

struct TestProcess(Child);

impl Drop for TestProcess {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[track_caller]
fn wait_for<T>(mut probe: impl FnMut() -> Option<T>) -> T {
    let start = Instant::now();
    loop {
        if let Some(value) = probe() {
            return value;
        }
        assert!(start.elapsed() < Duration::from_secs(10), "AppKit timeout");
        std::thread::sleep(Duration::from_millis(100));
    }
}

// Requires a macOS GUI login and Swift. Only observes our own temporary window.
// No input, activation, Esc tap, permission prompt or installed Helper changes.
#[test]
fn native_marker_tracks_target_and_disappears_when_it_closes() {
    if std::env::var("BIFROST_TEST_MACOS_OVERLAY").as_deref() != Ok("1") {
        return;
    }
    let _session = APPKIT.lock().unwrap_or_else(|e| e.into_inner());
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path();
    let fixture = data.join("fixture.swift");
    let move_signal = data.join("move");
    std::fs::write(&fixture, r#"
import AppKit
let app = NSApplication.shared
app.setActivationPolicy(.accessory)
let window = NSWindow(contentRect:NSRect(x:48,y:80,width:340,height:140),styleMask:[.borderless],backing:.buffered,defer:false)
window.animationBehavior = .none
window.title = "Bifrost isolated overlay test"
window.ignoresMouseEvents = true
window.orderBack(nil)
let path = CommandLine.arguments[1]
Timer.scheduledTimer(withTimeInterval:0.05,repeats:true){ _ in
    if FileManager.default.fileExists(atPath:path+".raise") {
        try? FileManager.default.removeItem(atPath:path+".raise")
        window.orderFrontRegardless()
    }
    if FileManager.default.fileExists(atPath:path) {
        window.setFrameOrigin(NSPoint(x:160,y:140))
    }
}
app.run()
"#).unwrap();
    let target = TestProcess(
        Command::new("/usr/bin/swift")
            .arg(&fixture)
            .arg(&move_signal)
            .spawn()
            .unwrap(),
    );
    let mut helper = TestProcess(
        Command::new(env!("CARGO_BIN_EXE_bifrost"))
            .env("BIFROST_DISABLE_ESC_TAP", "1")
            .env("BIFROST_AUTOMATION_DRY_RUN_OPEN", "1")
            .env("BIFROST_DATA_DIR", data)
            .arg("__cua-helper")
            .arg("--data-dir")
            .arg(data)
            .spawn()
            .unwrap(),
    );
    let client = wait_for(|| CuaHelperClient::connect(data));
    // The Helper deliberately excludes its own marker from Computer Use.
    let observer = bifrost_automation::computer::default_computer_backend();
    let window = |pid: u32| {
        observer
            .list_windows()
            .unwrap()
            .into_iter()
            .find(|w| w.pid == pid)
    };
    let pid = target.0.id();
    let initial = wait_for(|| window(pid));
    // Rendering must not depend on whether this test executable has AX access.
    let _ = client.execute_cua("state", &json!({"pid":pid,"max_depth":1}));
    // WindowServer can briefly report the marker offscreen during order-in
    // and can scale windows while locked. Wait for the full frame, not just a PID.
    let locked = observer.is_screen_locked();
    let marker = wait_for(|| {
        window(helper.0.id()).filter(|w| {
            locked
                || (w.x, w.y, w.width, w.height)
                    == (initial.x, initial.y, initial.width, initial.height)
        })
    });
    assert_eq!(client.ping().unwrap()["overlay_window_id"], initial.id);
    assert!(marker.width <= 340.);
    assert!(marker.height <= 140.);
    // Overlay RPCs drive real AppKit layers without posting mouse events.
    let expect_cursor = |visible: bool| {
        wait_for(|| (client.ping().ok()?["overlay_cursor_visible"] == visible).then_some(()))
    };
    expect_cursor(false);
    let x = initial.x + initial.width * 0.5;
    let y = initial.y + initial.height * 0.5;
    client.cursor_move(x, y).unwrap();
    expect_cursor(true);
    client.cursor_click(x, y, "left").unwrap();
    client.cursor_drag(-40000., -40000.).unwrap();
    expect_cursor(false);
    client.cursor_move(x, y).unwrap();
    expect_cursor(true);
    client.overlay_hide().unwrap();
    wait_for(|| window(helper.0.id()).is_none().then_some(()));
    let _ = client.execute_cua("state", &json!({"pid":pid,"max_depth":1}));
    wait_for(|| window(helper.0.id()));
    expect_cursor(false);
    client.cursor_drag(x, y).unwrap();
    expect_cursor(true);
    std::fs::write(move_signal, "").unwrap();
    let moved = wait_for(|| window(helper.0.id()).filter(|w| w.x != marker.x));
    assert_ne!(moved.y, marker.y);
    expect_cursor(true);
    assert_eq!(client.ping().unwrap()["overlay_window_id"], initial.id);
    // Raising an unchanged window must not permanently hide its border.
    let raise = data.join("move.raise");
    std::fs::write(&raise, "").unwrap();
    wait_for(|| (!raise.exists()).then_some(()));
    wait_for(|| {
        let stack = observer.list_windows().unwrap();
        stack
            .windows(2)
            .any(|pair| pair[0].pid == helper.0.id() && pair[1].pid == pid)
            .then_some(())
    });
    drop(target);
    wait_for(|| (!client.ping().ok()?["overlay_visible"].as_bool()?).then_some(()));
    wait_for(|| window(helper.0.id()).is_none().then_some(()));
    expect_cursor(false);
    client.shutdown().unwrap();
    assert!(wait_for(|| helper.0.try_wait().unwrap()).success());
}

// Exercise real AX geometry with a passive titled window. Only the Helper's
// virtual pointer moves. Run on an unlocked Mac with AX access.
#[test]
fn native_controls_yield_to_virtual_pointer() {
    if std::env::var("BIFROST_TEST_MACOS_CONTROLS").as_deref() != Ok("1") {
        return;
    }
    let _session = APPKIT.lock().unwrap_or_else(|e| e.into_inner());
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path();
    let fixture = data.join("titled.swift");
    std::fs::write(
        &fixture,
        r#"
import AppKit
let app = NSApplication.shared
app.setActivationPolicy(.accessory)
let window = NSWindow(contentRect:NSRect(x:120,y:180,width:340,height:140),
  styleMask:[.titled,.closable,.miniaturizable,.resizable],backing:.buffered,defer:false)
window.title = "Bifrost isolated controls test"
window.animationBehavior = .none
if window.frame.insetBy(dx:-24,dy:-24).contains(NSEvent.mouseLocation) {
    window.setFrameOrigin(NSPoint(x:520,y:180))
}
window.orderBack(nil)
app.run()
"#,
    )
    .unwrap();
    let target = TestProcess(
        Command::new("/usr/bin/swift")
            .arg(&fixture)
            .spawn()
            .unwrap(),
    );
    let observer = bifrost_automation::computer::default_computer_backend();
    let pid = target.0.id();
    let window = wait_for(|| {
        observer
            .list_windows()
            .ok()?
            .into_iter()
            .find(|w| w.pid == pid)
    });
    let mut helper = TestProcess(
        Command::new(env!("CARGO_BIN_EXE_bifrost"))
            .env("BIFROST_DISABLE_ESC_TAP", "1")
            .env("BIFROST_AUTOMATION_DRY_RUN_OPEN", "1")
            .env("BIFROST_DATA_DIR", data)
            .arg("__cua-helper")
            .arg("--data-dir")
            .arg(data)
            .spawn()
            .unwrap(),
    );
    let client = wait_for(|| CuaHelperClient::connect(data));
    assert_eq!(client.ping().unwrap()["accessibility_trusted"], true);
    let _ = client.execute_cua(
        "state",
        &json!({"pid":pid,"window_id":window.id,"include_screenshot":false,"max_depth":1}),
    );
    let expect = |visible: bool| {
        wait_for(|| {
            let ping = client.ping().ok()?;
            (ping["overlay_window_id"] == window.id && ping["overlay_controls_visible"] == visible)
                .then_some(())
        })
    };
    expect(true);
    client.cursor_move(window.x + 16., window.y + 16.).unwrap();
    expect(false);
    client.cursor_move(window.x + 130., window.y + 80.).unwrap();
    expect(true);
    client.overlay_hide().unwrap();
    assert_eq!(client.ping().unwrap()["overlay_controls_visible"], false);
    client.shutdown().unwrap();
    assert!(wait_for(|| helper.0.try_wait().unwrap()).success());
}

// Spawned as a separate process so SIGKILL skips all Rust destructors.
#[test]
fn lifetime_owner_fixture() {
    let Some(dir) = std::env::var_os("BIFROST_TEST_CUA_OWNER_DIR") else {
        return;
    };
    let dir = std::path::PathBuf::from(dir);
    let manager = bifrost_automation::AutomationManager::new(dir.clone(), None);
    manager.retain_cua_helper();
    std::fs::write(dir.join("owner-ready"), b"ready").unwrap();
    std::thread::sleep(Duration::from_secs(30));
    drop(manager);
}

#[test]
fn native_helper_exits_on_last_owner_loss() {
    // Unlike the window tests this also works on a locked desktop.
    if std::env::var("BIFROST_TEST_MACOS_LIFETIME").as_deref() != Ok("1")
        && std::env::var("BIFROST_TEST_MACOS_OVERLAY").as_deref() != Ok("1")
    {
        return;
    }
    use bifrost_automation::computer::helper_protocol::cua_helper_endpoint_path;
    use bifrost_automation::AutomationManager;

    let _session = APPKIT.lock().unwrap_or_else(|e| e.into_inner());
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path();
    let launch = || {
        TestProcess(
            Command::new(env!("CARGO_BIN_EXE_bifrost"))
                .env("BIFROST_DISABLE_ESC_TAP", "1")
                .env("BIFROST_AUTOMATION_DRY_RUN_OPEN", "1")
                .env("BIFROST_DATA_DIR", data)
                .arg("__cua-helper")
                .arg("--data-dir")
                .arg(data)
                .spawn()
                .unwrap(),
        )
    };
    let manager = AutomationManager::new(data.into(), None);
    manager.retain_cua_helper();
    let mut helper = launch();
    let client = wait_for(|| CuaHelperClient::connect(data));
    assert_eq!(client.ping().unwrap()["pid"], helper.0.id());
    let mut duplicate = launch();
    assert!(!wait_for(|| duplicate.0.try_wait().unwrap()).success());
    let mut peer = TestProcess(
        Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "lifetime_owner_fixture"])
            .env("BIFROST_TEST_CUA_OWNER_DIR", data)
            .spawn()
            .unwrap(),
    );
    wait_for(|| data.join("owner-ready").exists().then_some(()));
    drop(manager);
    std::thread::sleep(Duration::from_secs(4));
    assert_eq!(
        CuaHelperClient::connect(data).unwrap().ping().unwrap()["pid"],
        helper.0.id()
    );
    peer.0.kill().unwrap();
    peer.0.wait().unwrap();
    assert!(wait_for(|| helper.0.try_wait().unwrap()).success());
    assert!(!cua_helper_endpoint_path(data).exists());

    let manager = AutomationManager::new(data.into(), None);
    manager.retain_cua_helper();
    let mut restarted = launch();
    let client = wait_for(|| CuaHelperClient::connect(data));
    // A client that disconnected mid-request must not extend the deadline.
    let connect = || std::net::TcpStream::connect(("127.0.0.1", client.endpoint().port)).unwrap();
    let mut incomplete = connect();
    std::io::Write::write_all(&mut incomplete, b"{").unwrap();
    incomplete.shutdown(std::net::Shutdown::Write).unwrap();
    let mut response = String::new();
    incomplete
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    std::io::Read::read_to_string(&mut incomplete, &mut response).unwrap();
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&response).unwrap()["ok"],
        false
    );
    let _silent_client = connect();
    drop(manager);
    assert!(wait_for(|| restarted.0.try_wait().unwrap()).success());
    assert!(!cua_helper_endpoint_path(data).exists());
}
