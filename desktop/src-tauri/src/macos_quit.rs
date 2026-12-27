//! Dock and AppleEvent Quit go directly through AppKit, bypassing the menu
//! and sometimes Tao's ExitRequested event. Defer AppKit's decision until
//! the same shutdown coordinator has finished or cancelled the stop.
use super::*;
use objc2::runtime::{AnyObject, MethodImplementation, Sel};
use objc2::{sel, MainThreadMarker};
use objc2_app_kit::{NSApplication, NSApplicationTerminateReply as Reply};
use std::sync::OnceLock;

static APP: OnceLock<AppHandle> = OnceLock::new();
static PENDING: AtomicBool = AtomicBool::new(false);

pub(super) fn install(app: &AppHandle) {
    let native = NSApplication::sharedApplication(MainThreadMarker::new().expect("AppKit setup"));
    let Some(delegate) = native.delegate() else {
        return;
    };
    let object: &AnyObject = delegate.as_ref();
    let class = object.class();
    let selector = sel!(applicationShouldTerminate:);
    let callback = should_terminate as extern "C" fn(*mut AnyObject, Sel, *mut AnyObject) -> Reply;
    // SAFETY: Tao's application delegate lives for the whole event loop. Only
    // add a missing optional method, never replace a framework implementation.
    // NSApplicationTerminateReply is NSUInteger on both supported Mac ABIs.
    let added = class.instance_method(selector).is_none()
        && unsafe {
            objc2::ffi::class_addMethod(
                std::ptr::from_ref(class).cast_mut(),
                selector,
                callback.__imp(),
                c"Q@:@".as_ptr(),
            )
            .as_bool()
        };
    if added {
        let _ = APP.set(app.clone());
    } else {
        append_desktop_bootstrap_log(
            &app.state::<BackendState>().data_dir,
            "native Quit delegate unavailable; relying on service owner monitoring",
        );
    }
}

extern "C" fn should_terminate(_: *mut AnyObject, _: Sel, _: *mut AnyObject) -> Reply {
    let Some(app) = APP.get() else {
        return Reply::TerminateNow;
    };
    let state = app.state::<BackendState>();
    if state.force_exit.load(Ordering::SeqCst) || state.launcher_only {
        return Reply::TerminateNow;
    }
    if !PENDING.swap(true, Ordering::SeqCst) {
        request_desktop_shutdown(app);
    }
    Reply::TerminateLater
}

// AppKit runs a nested loop while termination is deferred. Dispatch directly
// to the main queue rather than depending on a subsequent Tao event.
pub(super) fn reply(allow: bool) -> bool {
    if !PENDING.load(Ordering::SeqCst) {
        return false;
    }
    dispatch2::DispatchQueue::main().exec_async(move || {
        if PENDING.swap(false, Ordering::SeqCst) {
            NSApplication::sharedApplication(MainThreadMarker::new().expect("main queue"))
                .replyToApplicationShouldTerminate(allow);
        }
    });
    true
}
