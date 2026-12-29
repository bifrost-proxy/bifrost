use std::collections::HashMap;
use std::ffi::{c_char, c_void, CStr, CString};
use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicUsize, Ordering};
use std::sync::Once;
use std::time::{Duration, Instant};

use core_foundation::base::{CFType, CFTypeRef, TCFType};
use core_foundation::boolean::CFBoolean;
use core_foundation::dictionary::CFDictionary;
use core_foundation::number::CFNumber;
use core_foundation::string::CFString;
use core_foundation_sys::base::kCFAllocatorDefault;
use core_foundation_sys::runloop::kCFRunLoopCommonModes;
use parking_lot::{Mutex, RwLock};
use serde_json::{json, Value};
use tracing::{debug, warn};

use crate::config::Result;
use crate::policy::AbortSwitch;

type ObjcId = *mut c_void;
type ObjcClass = *mut c_void;
type ObjcSel = *mut c_void;
type CGEventRef = *mut c_void;
type CGEventTapProxy = *mut c_void;
type CFMachPortRef = *mut c_void;
type CFRunLoopSourceRef = *mut c_void;
type CFRunLoopRef = *mut c_void;

type CGEventTapCallBack = extern "C" fn(
    proxy: CGEventTapProxy,
    event_type: u32,
    event: CGEventRef,
    user_info: *mut c_void,
) -> CGEventRef;

const NS_UTF8_STRING_ENCODING: usize = 4;
const NS_APPLICATION_ACTIVATE_IGNORING_OTHER_APPS: usize = 1 << 1;
const K_IOPM_ASSERTION_LEVEL_ON: u32 = 255;

const K_CG_HID_EVENT_TAP: u32 = 0;
const K_CG_HEAD_INSERT_EVENT_TAP: u32 = 0;
const K_CG_EVENT_TAP_OPTION_DEFAULT: u32 = 0;
const K_CG_EVENT_TAP_OPTION_LISTEN_ONLY: u32 = 1;
const K_CG_EVENT_MOUSE_MOVED: u32 = 5;
const K_CG_EVENT_LEFT_MOUSE_DRAGGED: u32 = 6;
const K_CG_EVENT_RIGHT_MOUSE_DRAGGED: u32 = 7;
const K_CG_EVENT_KEY_DOWN: u32 = 10;
const K_CG_EVENT_OTHER_MOUSE_DRAGGED: u32 = 27;
pub(crate) const MOUSE_TAKEOVER_DISTANCE_THRESHOLD_PT: f64 = 120.0;
pub(crate) const MOUSE_TAKEOVER_MIN_EVENTS: u32 = 3;
pub(crate) const MOUSE_TAKEOVER_WINDOW: Duration = Duration::from_millis(1_500);

#[repr(C)]
#[derive(Clone, Copy)]
struct CGPointC {
    x: f64,
    y: f64,
}
const K_CG_EVENT_TAP_DISABLED_BY_TIMEOUT: u32 = 0xFFFF_FFFE;
const K_CG_EVENT_TAP_DISABLED_BY_USER_INPUT: u32 = 0xFFFF_FFFF;
const K_CG_KEYBOARD_EVENT_KEYCODE: u32 = 9;
pub(crate) const K_CG_EVENT_SOURCE_USER_DATA: u32 = 42;
pub(crate) const BIFROST_SYNTHETIC_EVENT_USER_DATA: i64 = 0x4249_4652_4F53_5431;
const MAC_KEYCODE_ESCAPE: i64 = 53;
const CTRL_OPT_CMD_MASK: u64 = 0x0004_0000 | 0x0008_0000 | 0x0010_0000;

#[link(name = "objc", kind = "dylib")]
extern "C" {
    fn objc_getClass(name: *const c_char) -> ObjcClass;
    fn sel_registerName(name: *const c_char) -> ObjcSel;
    fn objc_msgSend();
    fn objc_autoreleasePoolPush() -> *mut c_void;
    fn objc_autoreleasePoolPop(pool: *mut c_void);
}

#[link(name = "AppKit", kind = "framework")]
extern "C" {}

#[link(name = "Foundation", kind = "framework")]
extern "C" {}

#[link(name = "IOKit", kind = "framework")]
extern "C" {
    fn IOPMAssertionCreateWithName(
        assertion_type: CFTypeRef,
        assertion_level: u32,
        assertion_name: CFTypeRef,
        assertion_id: *mut u32,
    ) -> i32;
    fn IOPMAssertionRelease(assertion_id: u32) -> i32;
}

#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    fn CGSessionCopyCurrentDictionary() -> CFTypeRef;
    fn CGEventTapCreate(
        tap: u32,
        place: u32,
        options: u32,
        events_of_interest: u64,
        callback: CGEventTapCallBack,
        user_info: *mut c_void,
    ) -> CFMachPortRef;
    fn CGEventTapEnable(tap: CFMachPortRef, enable: bool);
    fn CGEventGetIntegerValueField(event: CGEventRef, field: u32) -> i64;
    fn CGEventGetFlags(event: CGEventRef) -> u64;
    fn CGEventGetLocation(event: CGEventRef) -> CGPointC;
}

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    fn CFMachPortCreateRunLoopSource(
        allocator: core_foundation_sys::base::CFAllocatorRef,
        port: CFMachPortRef,
        order: isize,
    ) -> CFRunLoopSourceRef;
    fn CFRunLoopGetCurrent() -> CFRunLoopRef;
    fn CFRunLoopAddSource(
        rl: CFRunLoopRef,
        source: CFRunLoopSourceRef,
        mode: core_foundation_sys::string::CFStringRef,
    );
    fn CFRunLoopRun();
}

struct AutoreleasePool(*mut c_void);

impl AutoreleasePool {
    fn new() -> Self {
        // SAFETY: Balanced with objc_autoreleasePoolPop in Drop.
        Self(unsafe { objc_autoreleasePoolPush() })
    }
}

impl Drop for AutoreleasePool {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: Token came from objc_autoreleasePoolPush on this thread.
            unsafe { objc_autoreleasePoolPop(self.0) };
        }
    }
}

#[derive(Debug, Clone)]
pub struct RunningAppInfo {
    pub pid: u32,
    pub name: Option<String>,
    pub bundle_id: Option<String>,
    pub executable_name: Option<String>,
    pub active: bool,
}

#[derive(Debug, Clone)]
pub struct SavedPasteboardItem {
    pub entries: Vec<(String, Vec<u8>)>,
}

#[derive(Debug, Clone, Default)]
pub struct SavedPasteboard {
    pub items: Vec<SavedPasteboardItem>,
}

fn get_class(name: &str) -> ObjcClass {
    let Ok(cstr) = CString::new(name) else {
        return std::ptr::null_mut();
    };
    // SAFETY: Null-terminated ASCII class name passed to libobjc.
    unsafe { objc_getClass(cstr.as_ptr()) }
}

fn get_sel(name: &str) -> ObjcSel {
    let Ok(cstr) = CString::new(name) else {
        return std::ptr::null_mut();
    };
    // SAFETY: Null-terminated ASCII selector name passed to libobjc.
    unsafe { sel_registerName(cstr.as_ptr()) }
}

unsafe fn msg_send_id0(obj: ObjcId, sel: ObjcSel) -> ObjcId {
    let f: extern "C" fn(ObjcId, ObjcSel) -> ObjcId =
        std::mem::transmute(objc_msgSend as *const c_void);
    f(obj, sel)
}

unsafe fn msg_send_void0(obj: ObjcId, sel: ObjcSel) {
    let f: extern "C" fn(ObjcId, ObjcSel) = std::mem::transmute(objc_msgSend as *const c_void);
    f(obj, sel);
}

unsafe fn msg_send_i32_0(obj: ObjcId, sel: ObjcSel) -> i32 {
    let f: extern "C" fn(ObjcId, ObjcSel) -> i32 =
        std::mem::transmute(objc_msgSend as *const c_void);
    f(obj, sel)
}

unsafe fn msg_send_bool0(obj: ObjcId, sel: ObjcSel) -> bool {
    let f: extern "C" fn(ObjcId, ObjcSel) -> i8 =
        std::mem::transmute(objc_msgSend as *const c_void);
    f(obj, sel) != 0
}

unsafe fn msg_send_usize0(obj: ObjcId, sel: ObjcSel) -> usize {
    let f: extern "C" fn(ObjcId, ObjcSel) -> usize =
        std::mem::transmute(objc_msgSend as *const c_void);
    f(obj, sel)
}

unsafe fn msg_send_cstr0(obj: ObjcId, sel: ObjcSel) -> *const c_char {
    let f: extern "C" fn(ObjcId, ObjcSel) -> *const c_char =
        std::mem::transmute(objc_msgSend as *const c_void);
    f(obj, sel)
}

unsafe fn msg_send_ptr0(obj: ObjcId, sel: ObjcSel) -> *const u8 {
    let f: extern "C" fn(ObjcId, ObjcSel) -> *const u8 =
        std::mem::transmute(objc_msgSend as *const c_void);
    f(obj, sel)
}

unsafe fn msg_send_bool_usize(obj: ObjcId, sel: ObjcSel, arg: usize) -> bool {
    let f: extern "C" fn(ObjcId, ObjcSel, usize) -> i8 =
        std::mem::transmute(objc_msgSend as *const c_void);
    f(obj, sel, arg) != 0
}

unsafe fn msg_send_id_usize(obj: ObjcId, sel: ObjcSel, arg: usize) -> ObjcId {
    let f: extern "C" fn(ObjcId, ObjcSel, usize) -> ObjcId =
        std::mem::transmute(objc_msgSend as *const c_void);
    f(obj, sel, arg)
}

unsafe fn msg_send_id_id(obj: ObjcId, sel: ObjcSel, arg: ObjcId) -> ObjcId {
    let f: extern "C" fn(ObjcId, ObjcSel, ObjcId) -> ObjcId =
        std::mem::transmute(objc_msgSend as *const c_void);
    f(obj, sel, arg)
}

unsafe fn msg_send_void_id(obj: ObjcId, sel: ObjcSel, arg: ObjcId) {
    let f: extern "C" fn(ObjcId, ObjcSel, ObjcId) =
        std::mem::transmute(objc_msgSend as *const c_void);
    f(obj, sel, arg);
}

unsafe fn msg_send_bool_id(obj: ObjcId, sel: ObjcSel, arg: ObjcId) -> bool {
    let f: extern "C" fn(ObjcId, ObjcSel, ObjcId) -> i8 =
        std::mem::transmute(objc_msgSend as *const c_void);
    f(obj, sel, arg) != 0
}

unsafe fn msg_send_bool_id_id(obj: ObjcId, sel: ObjcSel, a1: ObjcId, a2: ObjcId) -> bool {
    let f: extern "C" fn(ObjcId, ObjcSel, ObjcId, ObjcId) -> i8 =
        std::mem::transmute(objc_msgSend as *const c_void);
    f(obj, sel, a1, a2) != 0
}

unsafe fn msg_send_id_ptr_usize(obj: ObjcId, sel: ObjcSel, ptr: *const u8, len: usize) -> ObjcId {
    let f: extern "C" fn(ObjcId, ObjcSel, *const u8, usize) -> ObjcId =
        std::mem::transmute(objc_msgSend as *const c_void);
    f(obj, sel, ptr, len)
}

unsafe fn msg_send_id_ptr_usize_usize(
    obj: ObjcId,
    sel: ObjcSel,
    ptr: *const u8,
    len: usize,
    enc: usize,
) -> ObjcId {
    let f: extern "C" fn(ObjcId, ObjcSel, *const u8, usize, usize) -> ObjcId =
        std::mem::transmute(objc_msgSend as *const c_void);
    f(obj, sel, ptr, len, enc)
}

unsafe fn nsstring_to_rust(ns_str: ObjcId) -> Option<String> {
    if ns_str.is_null() {
        return None;
    }
    let ptr = msg_send_cstr0(ns_str, get_sel("UTF8String"));
    if ptr.is_null() {
        return None;
    }
    Some(CStr::from_ptr(ptr).to_string_lossy().into_owned())
}

unsafe fn rust_to_nsstring(s: &str) -> ObjcId {
    let cls = get_class("NSString");
    if cls.is_null() {
        return std::ptr::null_mut();
    }
    let alloc = msg_send_id0(cls, get_sel("alloc"));
    if alloc.is_null() {
        return std::ptr::null_mut();
    }
    let init = msg_send_id_ptr_usize_usize(
        alloc,
        get_sel("initWithBytes:length:encoding:"),
        s.as_ptr(),
        s.len(),
        NS_UTF8_STRING_ENCODING,
    );
    if init.is_null() {
        return std::ptr::null_mut();
    }
    msg_send_id0(init, get_sel("autorelease"))
}

unsafe fn bytes_to_nsdata(bytes: &[u8]) -> ObjcId {
    let cls = get_class("NSData");
    if cls.is_null() {
        return std::ptr::null_mut();
    }
    msg_send_id_ptr_usize(
        cls,
        get_sel("dataWithBytes:length:"),
        bytes.as_ptr(),
        bytes.len(),
    )
}

unsafe fn extract_running_app(app_obj: ObjcId) -> Option<RunningAppInfo> {
    if app_obj.is_null() {
        return None;
    }
    let pid_raw = msg_send_i32_0(app_obj, get_sel("processIdentifier"));
    if pid_raw <= 0 {
        return None;
    }
    let name = nsstring_to_rust(msg_send_id0(app_obj, get_sel("localizedName")));
    let bundle_id = nsstring_to_rust(msg_send_id0(app_obj, get_sel("bundleIdentifier")));
    let exec_url = msg_send_id0(app_obj, get_sel("executableURL"));
    let executable_name = if exec_url.is_null() {
        None
    } else {
        nsstring_to_rust(msg_send_id0(exec_url, get_sel("lastPathComponent")))
    };
    let active = msg_send_bool0(app_obj, get_sel("isActive"));
    Some(RunningAppInfo {
        pid: pid_raw as u32,
        name,
        bundle_id,
        executable_name,
        active,
    })
}

pub fn frontmost_application() -> Option<RunningAppInfo> {
    let _pool = AutoreleasePool::new();
    let ws_cls = get_class("NSWorkspace");
    if ws_cls.is_null() {
        return None;
    }
    // SAFETY: Standard AppKit NSWorkspace singleton and property selectors.
    unsafe {
        let ws = msg_send_id0(ws_cls, get_sel("sharedWorkspace"));
        if ws.is_null() {
            return None;
        }
        let app_obj = msg_send_id0(ws, get_sel("frontmostApplication"));
        extract_running_app(app_obj)
    }
}

unsafe fn msg_send_id_i32(obj: ObjcId, sel: ObjcSel, arg: i32) -> ObjcId {
    let f: unsafe extern "C" fn(ObjcId, ObjcSel, i32) -> ObjcId =
        std::mem::transmute(objc_msgSend as *const ());
    f(obj, sel, arg)
}

/// Resolves the `.app` bundle path on disk for a running process ID, if it is a bundled macOS app.
pub fn running_application_bundle_path(pid: u32) -> Option<PathBuf> {
    if pid == 0 || pid > i32::MAX as u32 {
        return None;
    }
    let _pool = AutoreleasePool::new();
    let cls = get_class("NSRunningApplication");
    if cls.is_null() {
        return None;
    }
    // SAFETY: Standard AppKit +[NSRunningApplication runningApplicationWithProcessIdentifier:].
    unsafe {
        let app = msg_send_id_i32(
            cls,
            get_sel("runningApplicationWithProcessIdentifier:"),
            pid as i32,
        );
        if app.is_null() {
            return None;
        }
        let url = msg_send_id0(app, get_sel("bundleURL"));
        if url.is_null() {
            return None;
        }
        nsstring_to_rust(msg_send_id0(url, get_sel("path"))).map(PathBuf::from)
    }
}

/// O(1) lookup for a single running process's bundle identifier without enumerating all apps.
pub fn running_application_bundle_id(pid: u32) -> Option<String> {
    if pid == 0 || pid > i32::MAX as u32 {
        return None;
    }
    let _pool = AutoreleasePool::new();
    let cls = get_class("NSRunningApplication");
    if cls.is_null() {
        return None;
    }
    // SAFETY: Standard AppKit +[NSRunningApplication runningApplicationWithProcessIdentifier:].
    unsafe {
        let app = msg_send_id_i32(
            cls,
            get_sel("runningApplicationWithProcessIdentifier:"),
            pid as i32,
        );
        if app.is_null() {
            return None;
        }
        nsstring_to_rust(msg_send_id0(app, get_sel("bundleIdentifier")))
    }
}

pub fn running_applications() -> HashMap<u32, RunningAppInfo> {
    let _pool = AutoreleasePool::new();
    let mut map = HashMap::new();
    let ws_cls = get_class("NSWorkspace");
    if ws_cls.is_null() {
        return map;
    }
    // SAFETY: Standard AppKit NSWorkspace.sharedWorkspace.runningApplications NSArray traversal.
    unsafe {
        let ws = msg_send_id0(ws_cls, get_sel("sharedWorkspace"));
        if ws.is_null() {
            return map;
        }
        let arr = msg_send_id0(ws, get_sel("runningApplications"));
        if arr.is_null() {
            return map;
        }
        let count = msg_send_usize0(arr, get_sel("count"));
        let obj_at = get_sel("objectAtIndex:");
        for i in 0..count {
            let app_obj = msg_send_id_usize(arr, obj_at, i);
            if let Some(info) = extract_running_app(app_obj) {
                map.insert(info.pid, info);
            }
        }
    }
    map
}

/// Activates an already-running macOS application matching `bundle_id` (case-insensitive)
/// via `NSWorkspace.sharedWorkspace.runningApplications` and `activateWithOptions:`.
pub fn activate_running_application_by_bundle_id(bundle_id: &str) -> bool {
    let target = bundle_id.trim().to_ascii_lowercase();
    if target.is_empty() {
        return false;
    }
    let _pool = AutoreleasePool::new();
    let ws_cls = get_class("NSWorkspace");
    if ws_cls.is_null() {
        return false;
    }
    // SAFETY: Standard AppKit NSWorkspace runningApplications traversal + activateWithOptions:.
    unsafe {
        let ws = msg_send_id0(ws_cls, get_sel("sharedWorkspace"));
        if ws.is_null() {
            return false;
        }
        let arr = msg_send_id0(ws, get_sel("runningApplications"));
        if arr.is_null() {
            return false;
        }
        let count = msg_send_usize0(arr, get_sel("count"));
        let sel_obj_at = get_sel("objectAtIndex:");
        let sel_bundle = get_sel("bundleIdentifier");
        let sel_activate = get_sel("activateWithOptions:");
        for i in 0..count {
            let app_obj = msg_send_id_usize(arr, sel_obj_at, i);
            if app_obj.is_null() {
                continue;
            }
            if let Some(bid) = nsstring_to_rust(msg_send_id0(app_obj, sel_bundle)) {
                if bid.to_ascii_lowercase() == target {
                    return msg_send_bool_usize(
                        app_obj,
                        sel_activate,
                        NS_APPLICATION_ACTIVATE_IGNORING_OTHER_APPS,
                    );
                }
            }
        }
    }
    false
}

/// Activates an already-running macOS application using prioritized matching:
/// exact bundle ID > exact localized/executable name > exact token/segment > word-boundary prefix.
pub fn activate_running_application(app_or_bundle: &str) -> bool {
    let target = app_or_bundle.trim();
    if target.is_empty() {
        return false;
    }
    if activate_running_application_by_bundle_id(target) {
        return true;
    }
    let best_pid = running_applications()
        .into_values()
        .filter_map(|info| {
            let rank = super::app_match::match_app_rank(
                target,
                info.name.as_deref(),
                info.bundle_id.as_deref(),
                info.executable_name.as_deref(),
            )?;
            Some((rank, !info.active, info.pid))
        })
        .min()
        .map(|(_, _, pid)| pid);
    best_pid.is_some_and(activate_running_application_by_pid)
}

/// Activates a running macOS application by PID using `NSRunningApplication.activateWithOptions:`.
pub fn activate_running_application_by_pid(pid: u32) -> bool {
    let _pool = AutoreleasePool::new();
    let ws_cls = get_class("NSWorkspace");
    if ws_cls.is_null() {
        return false;
    }
    // SAFETY: Standard AppKit NSWorkspace runningApplications traversal + activateWithOptions:.
    unsafe {
        let ws = msg_send_id0(ws_cls, get_sel("sharedWorkspace"));
        if ws.is_null() {
            return false;
        }
        let arr = msg_send_id0(ws, get_sel("runningApplications"));
        if arr.is_null() {
            return false;
        }
        let count = msg_send_usize0(arr, get_sel("count"));
        let sel_obj_at = get_sel("objectAtIndex:");
        let sel_pid = get_sel("processIdentifier");
        let sel_activate = get_sel("activateWithOptions:");
        for i in 0..count {
            let app_obj = msg_send_id_usize(arr, sel_obj_at, i);
            if app_obj.is_null() {
                continue;
            }
            if msg_send_i32_0(app_obj, sel_pid) == pid as i32 {
                return msg_send_bool_usize(
                    app_obj,
                    sel_activate,
                    NS_APPLICATION_ACTIVATE_IGNORING_OTHER_APPS,
                );
            }
        }
    }
    false
}

pub fn is_screen_locked() -> bool {
    // SAFETY: CoreGraphics returns an owned CFDictionaryRef or null.
    let raw = unsafe { CGSessionCopyCurrentDictionary() };
    if raw.is_null() {
        return false;
    }
    // SAFETY: Ownership transferred under Copy rule.
    let dict: CFDictionary<CFString, CFType> =
        unsafe { CFDictionary::wrap_under_create_rule(raw.cast()) };
    let key = CFString::new("CGSSessionScreenIsLocked");
    let Some(val) = dict.find(&key) else {
        return false;
    };
    if let Some(b) = val.downcast::<CFBoolean>() {
        return bool::from(b);
    }
    if let Some(n) = val.downcast::<CFNumber>() {
        return n.to_i64().unwrap_or(0) != 0;
    }
    false
}

pub fn save_pasteboard() -> Option<SavedPasteboard> {
    let _pool = AutoreleasePool::new();
    let pb_cls = get_class("NSPasteboard");
    if pb_cls.is_null() {
        return None;
    }
    // SAFETY: Standard AppKit NSPasteboard generalPasteboard read-only traversal.
    unsafe {
        let pb = msg_send_id0(pb_cls, get_sel("generalPasteboard"));
        if pb.is_null() {
            return None;
        }
        let items_arr = msg_send_id0(pb, get_sel("pasteboardItems"));
        if items_arr.is_null() {
            return Some(SavedPasteboard::default());
        }
        let item_count = msg_send_usize0(items_arr, get_sel("count"));
        let sel_obj_at = get_sel("objectAtIndex:");
        let sel_types = get_sel("types");
        let sel_count = get_sel("count");
        let sel_data_for_type = get_sel("dataForType:");
        let sel_length = get_sel("length");
        let sel_bytes = get_sel("bytes");

        let mut saved_items = Vec::with_capacity(item_count);
        for i in 0..item_count {
            let item = msg_send_id_usize(items_arr, sel_obj_at, i);
            if item.is_null() {
                continue;
            }
            let types_arr = msg_send_id0(item, sel_types);
            if types_arr.is_null() {
                continue;
            }
            let type_count = msg_send_usize0(types_arr, sel_count);
            let mut entries = Vec::with_capacity(type_count);
            for j in 0..type_count {
                let ns_type = msg_send_id_usize(types_arr, sel_obj_at, j);
                let Some(type_name) = nsstring_to_rust(ns_type) else {
                    continue;
                };
                let ns_data = msg_send_id_id(item, sel_data_for_type, ns_type);
                if ns_data.is_null() {
                    continue;
                }
                let len = msg_send_usize0(ns_data, sel_length);
                let ptr = msg_send_ptr0(ns_data, sel_bytes);
                let bytes = if len == 0 || ptr.is_null() {
                    Vec::new()
                } else {
                    std::slice::from_raw_parts(ptr, len).to_vec()
                };
                entries.push((type_name, bytes));
            }
            if !entries.is_empty() {
                saved_items.push(SavedPasteboardItem { entries });
            }
        }
        Some(SavedPasteboard { items: saved_items })
    }
}

pub fn write_pasteboard_rich(text: &str, html: Option<&str>, markdown: Option<&str>) -> bool {
    let _pool = AutoreleasePool::new();
    let pb_cls = get_class("NSPasteboard");
    let item_cls = get_class("NSPasteboardItem");
    let arr_cls = get_class("NSArray");
    if pb_cls.is_null() || item_cls.is_null() || arr_cls.is_null() {
        return false;
    }
    // SAFETY: Standard AppKit NSPasteboard writeObjects with owned NSPasteboardItem released after write.
    unsafe {
        let pb = msg_send_id0(pb_cls, get_sel("generalPasteboard"));
        if pb.is_null() {
            return false;
        }
        let _ = msg_send_usize0(pb, get_sel("clearContents"));
        let item = msg_send_id0(msg_send_id0(item_cls, get_sel("alloc")), get_sel("init"));
        if item.is_null() {
            return false;
        }
        let sel_set_data = get_sel("setData:forType:");
        let plain_ty = rust_to_nsstring("public.utf8-plain-text");
        let plain_data = bytes_to_nsdata(text.as_bytes());
        if !plain_ty.is_null() && !plain_data.is_null() {
            let _ = msg_send_bool_id_id(item, sel_set_data, plain_data, plain_ty);
        }
        if let Some(h) = html {
            let html_ty = rust_to_nsstring("public.html");
            let html_data = bytes_to_nsdata(h.as_bytes());
            if !html_ty.is_null() && !html_data.is_null() {
                let _ = msg_send_bool_id_id(item, sel_set_data, html_data, html_ty);
            }
        }
        if let Some(md) = markdown {
            let md_ty = rust_to_nsstring("net.daringfireball.markdown");
            let md_data = bytes_to_nsdata(md.as_bytes());
            if !md_ty.is_null() && !md_data.is_null() {
                let _ = msg_send_bool_id_id(item, sel_set_data, md_data, md_ty);
            }
        }
        let arr = msg_send_id_id(arr_cls, get_sel("arrayWithObject:"), item);
        let ok = if !arr.is_null() {
            msg_send_bool_id(pb, get_sel("writeObjects:"), arr)
        } else {
            false
        };
        msg_send_void0(item, get_sel("release"));
        ok
    }
}

pub fn restore_pasteboard(saved: &SavedPasteboard) -> bool {
    let _pool = AutoreleasePool::new();
    let pb_cls = get_class("NSPasteboard");
    let item_cls = get_class("NSPasteboardItem");
    let mut_arr_cls = get_class("NSMutableArray");
    if pb_cls.is_null() || item_cls.is_null() || mut_arr_cls.is_null() {
        return false;
    }
    // SAFETY: Reconstructs saved NSPasteboardItems and writes them back to generalPasteboard.
    unsafe {
        let pb = msg_send_id0(pb_cls, get_sel("generalPasteboard"));
        if pb.is_null() {
            return false;
        }
        let _ = msg_send_usize0(pb, get_sel("clearContents"));
        if saved.items.is_empty() {
            return true;
        }
        let arr = msg_send_id_usize(
            mut_arr_cls,
            get_sel("arrayWithCapacity:"),
            saved.items.len(),
        );
        if arr.is_null() {
            return false;
        }
        let sel_alloc = get_sel("alloc");
        let sel_init = get_sel("init");
        let sel_release = get_sel("release");
        let sel_set_data = get_sel("setData:forType:");
        let sel_add_object = get_sel("addObject:");

        for saved_item in &saved.items {
            let item = msg_send_id0(msg_send_id0(item_cls, sel_alloc), sel_init);
            if item.is_null() {
                continue;
            }
            for (ty, data) in &saved_item.entries {
                let ns_ty = rust_to_nsstring(ty);
                let ns_data = bytes_to_nsdata(data);
                if !ns_ty.is_null() && !ns_data.is_null() {
                    let _ = msg_send_bool_id_id(item, sel_set_data, ns_data, ns_ty);
                }
            }
            msg_send_void_id(arr, sel_add_object, item);
            msg_send_void0(item, sel_release);
        }
        msg_send_bool_id(pb, get_sel("writeObjects:"), arr)
    }
}

static ESCAPE_TAP_ONCE: Once = Once::new();
static ESCAPE_TAP_ACTIVE: AtomicBool = AtomicBool::new(false);
static ESCAPE_TAP_SWALLOWS: AtomicBool = AtomicBool::new(false);
static ESCAPE_TAP_PORT: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
static ACTIVE_ABORT: RwLock<Option<AbortSwitch>> = RwLock::new(None);

#[derive(Debug, Default)]
pub(crate) struct MouseTakeoverTracker {
    last_point: Option<(f64, f64)>,
    last_at: Option<Instant>,
    travel_distance: f64,
    event_count: u32,
}

impl MouseTakeoverTracker {
    pub(crate) const fn new() -> Self {
        Self {
            last_point: None,
            last_at: None,
            travel_distance: 0.0,
            event_count: 0,
        }
    }

    pub(crate) fn reset(&mut self) {
        self.last_point = None;
        self.last_at = None;
        self.travel_distance = 0.0;
        self.event_count = 0;
    }

    /// Evaluates one mouse movement event and returns `true` when sustained physical
    /// movement during active automation indicates user takeover.
    /// Synthetic events stamped with `BIFROST_SYNTHETIC_EVENT_USER_DATA` reset the anchor
    /// so pointer warps or injected clicks never contribute to physical travel distance.
    pub(crate) fn record_event(
        &mut self,
        x: f64,
        y: f64,
        user_data: i64,
        takeover_active: bool,
        now: Instant,
    ) -> bool {
        if !takeover_active
            || user_data == BIFROST_SYNTHETIC_EVENT_USER_DATA
            || !x.is_finite()
            || !y.is_finite()
        {
            self.reset();
            return false;
        }
        if let Some(prev_at) = self.last_at {
            if now.saturating_duration_since(prev_at) > MOUSE_TAKEOVER_WINDOW {
                self.reset();
            }
        }
        match self.last_point {
            None => {
                self.last_point = Some((x, y));
                self.last_at = Some(now);
                self.event_count = 1;
                self.travel_distance = 0.0;
                false
            }
            Some((px, py)) => {
                self.travel_distance += (x - px).hypot(y - py);
                self.last_point = Some((x, y));
                self.last_at = Some(now);
                self.event_count = self.event_count.saturating_add(1);
                if self.event_count >= MOUSE_TAKEOVER_MIN_EVENTS
                    && self.travel_distance >= MOUSE_TAKEOVER_DISTANCE_THRESHOLD_PT
                {
                    self.reset();
                    true
                } else {
                    false
                }
            }
        }
    }
}

static MOUSE_TAKEOVER_TRACKER: Mutex<MouseTakeoverTracker> =
    Mutex::new(MouseTakeoverTracker::new());
static FOREGROUND_MOUSE_TAKEOVER_DEPTH: AtomicUsize = AtomicUsize::new(0);
static MOUSE_TAKEOVER_POLICY_ENABLED: AtomicBool = AtomicBool::new(false);
static MOUSE_TAKEOVER_WINDOW_UNTIL_MS: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);

fn mouse_takeover_now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

pub(crate) fn reset_mouse_takeover_tracker() {
    MOUSE_TAKEOVER_TRACKER.lock().reset();
}

/// Hot-syncs `computer_use.abort_on_mouse_takeover` into the running CUA Helper process
/// without requiring a Helper restart. Turning the policy off immediately disarms any
/// active foreground mouse takeover window.
pub(crate) fn sync_mouse_takeover_policy(enabled: bool) {
    let prev = MOUSE_TAKEOVER_POLICY_ENABLED.swap(enabled, Ordering::SeqCst);
    if !enabled {
        MOUSE_TAKEOVER_WINDOW_UNTIL_MS.store(0, Ordering::SeqCst);
        reset_mouse_takeover_tracker();
    } else if !prev {
        reset_mouse_takeover_tracker();
    }
}

pub(crate) fn mouse_takeover_policy_enabled() -> bool {
    MOUSE_TAKEOVER_POLICY_ENABLED.load(Ordering::SeqCst)
}

/// Arms foreground physical mouse takeover detection for `ttl_ms` so external unmarked
/// mouse moves arriving between consecutive actions in a foreground loop also abort cleanly.
pub(crate) fn arm_foreground_mouse_takeover_window(ttl_ms: u64) {
    if !MOUSE_TAKEOVER_POLICY_ENABLED.load(Ordering::SeqCst) {
        return;
    }
    let until = mouse_takeover_now_ms().saturating_add(ttl_ms);
    MOUSE_TAKEOVER_WINDOW_UNTIL_MS.store(until, Ordering::SeqCst);
}

pub(crate) fn disarm_foreground_mouse_takeover_window() {
    MOUSE_TAKEOVER_WINDOW_UNTIL_MS.store(0, Ordering::SeqCst);
    reset_mouse_takeover_tracker();
}

pub(crate) fn is_foreground_mouse_takeover_armed() -> bool {
    if FOREGROUND_MOUSE_TAKEOVER_DEPTH.load(Ordering::SeqCst) > 0 {
        return true;
    }
    if !MOUSE_TAKEOVER_POLICY_ENABLED.load(Ordering::SeqCst) {
        return false;
    }
    MOUSE_TAKEOVER_WINDOW_UNTIL_MS.load(Ordering::SeqCst) > mouse_takeover_now_ms()
}

/// RAII scope arming physical mouse takeover abort strictly while an opted-in
/// foreground Computer Use action is executing (never during background `--app`
/// actions).
pub(crate) struct ForegroundMouseTakeoverGuard {
    active: bool,
}

impl ForegroundMouseTakeoverGuard {
    pub(crate) fn enter(enabled: bool, is_background_targeted: bool) -> Self {
        let active = enabled && !is_background_targeted;
        if active {
            let prev = FOREGROUND_MOUSE_TAKEOVER_DEPTH.fetch_add(1, Ordering::SeqCst);
            if prev == 0
                && MOUSE_TAKEOVER_WINDOW_UNTIL_MS.load(Ordering::SeqCst) <= mouse_takeover_now_ms()
            {
                reset_mouse_takeover_tracker();
            }
        }
        Self { active }
    }
}

impl Drop for ForegroundMouseTakeoverGuard {
    fn drop(&mut self) {
        if self.active {
            let prev = FOREGROUND_MOUSE_TAKEOVER_DEPTH.fetch_sub(1, Ordering::SeqCst);
            if prev == 1
                && (!MOUSE_TAKEOVER_POLICY_ENABLED.load(Ordering::SeqCst)
                    || MOUSE_TAKEOVER_WINDOW_UNTIL_MS.load(Ordering::SeqCst)
                        <= mouse_takeover_now_ms())
            {
                reset_mouse_takeover_tracker();
            }
        }
    }
}

pub(crate) fn is_mouse_move_event_type(event_type: u32) -> bool {
    matches!(
        event_type,
        K_CG_EVENT_MOUSE_MOVED
            | K_CG_EVENT_LEFT_MOUSE_DRAGGED
            | K_CG_EVENT_RIGHT_MOUSE_DRAGGED
            | K_CG_EVENT_OTHER_MOUSE_DRAGGED
    )
}

pub(crate) fn event_tap_mask(enable_mouse_takeover: bool) -> u64 {
    let base = 1u64 << K_CG_EVENT_KEY_DOWN;
    if enable_mouse_takeover {
        base | (1u64 << K_CG_EVENT_MOUSE_MOVED)
            | (1u64 << K_CG_EVENT_LEFT_MOUSE_DRAGGED)
            | (1u64 << K_CG_EVENT_RIGHT_MOUSE_DRAGGED)
            | (1u64 << K_CG_EVENT_OTHER_MOUSE_DRAGGED)
    } else {
        base
    }
}

pub(crate) fn should_trigger_escape_abort(
    keycode: i64,
    flags: u64,
    user_data: i64,
    takeover_active: bool,
) -> bool {
    if user_data == BIFROST_SYNTHETIC_EVENT_USER_DATA {
        return false;
    }
    keycode == MAC_KEYCODE_ESCAPE
        && (takeover_active || (flags & CTRL_OPT_CMD_MASK) == CTRL_OPT_CMD_MASK)
}

pub(crate) fn handle_mouse_takeover_event(
    x: f64,
    y: f64,
    user_data: i64,
    abort: Option<&AbortSwitch>,
    foreground_mouse_armed: bool,
    tracker: &mut MouseTakeoverTracker,
    now: Instant,
) -> bool {
    if !foreground_mouse_armed || user_data == BIFROST_SYNTHETIC_EVENT_USER_DATA {
        tracker.reset();
        return false;
    }
    let Some(abort) = abort else {
        return false;
    };
    if !abort.is_aborted() && tracker.record_event(x, y, user_data, abort.is_takeover_active(), now)
    {
        abort.trigger(
            "physical mouse takeover detected (user moved mouse during active automation)",
        );
        return true;
    }
    false
}

extern "C" fn escape_tap_callback(
    _proxy: CGEventTapProxy,
    event_type: u32,
    event: CGEventRef,
    _user_info: *mut c_void,
) -> CGEventRef {
    if event_type == K_CG_EVENT_TAP_DISABLED_BY_TIMEOUT
        || event_type == K_CG_EVENT_TAP_DISABLED_BY_USER_INPUT
    {
        let port = ESCAPE_TAP_PORT.load(Ordering::SeqCst);
        if !port.is_null() {
            // SAFETY: Re-enabling our active CGEventTap mach port.
            unsafe { CGEventTapEnable(port, true) };
        }
        return event;
    }

    if is_mouse_move_event_type(event_type) && !event.is_null() {
        // SAFETY: Valid CGEventRef supplied by CoreGraphics event tap callback.
        let (user_data, loc) = unsafe {
            (
                CGEventGetIntegerValueField(event, K_CG_EVENT_SOURCE_USER_DATA),
                CGEventGetLocation(event),
            )
        };
        let abort = ACTIVE_ABORT.read().clone();
        let triggered = {
            let mut tracker = MOUSE_TAKEOVER_TRACKER.lock();
            handle_mouse_takeover_event(
                loc.x,
                loc.y,
                user_data,
                abort.as_ref(),
                is_foreground_mouse_takeover_armed(),
                &mut tracker,
                Instant::now(),
            )
        };
        if triggered {
            end_takeover_session();
        }
        return event;
    }

    if event_type == K_CG_EVENT_KEY_DOWN && !event.is_null() {
        // SAFETY: Valid CGEventRef supplied by CoreGraphics event tap callback.
        let (keycode, flags, user_data) = unsafe {
            (
                CGEventGetIntegerValueField(event, K_CG_KEYBOARD_EVENT_KEYCODE),
                CGEventGetFlags(event),
                CGEventGetIntegerValueField(event, K_CG_EVENT_SOURCE_USER_DATA),
            )
        };
        if keycode == MAC_KEYCODE_ESCAPE {
            if let Some(abort) = ACTIVE_ABORT.read().clone() {
                if should_trigger_escape_abort(
                    keycode,
                    flags,
                    user_data,
                    abort.is_takeover_active(),
                ) {
                    abort.trigger("physical Escape key pressed");
                    end_takeover_session();
                    if ESCAPE_TAP_SWALLOWS.load(Ordering::SeqCst) {
                        return std::ptr::null_mut();
                    }
                }
            }
        }
    }
    event
}

#[cfg(test)]
pub(crate) fn invoke_escape_tap_for_test(event_type: u32, event: CGEventRef) -> CGEventRef {
    escape_tap_callback(
        std::ptr::null_mut(),
        event_type,
        event,
        std::ptr::null_mut(),
    )
}

pub fn ensure_escape_listener(abort: &AbortSwitch) {
    *ACTIVE_ABORT.write() = Some(abort.clone());
    if cfg!(test) || std::env::var("BIFROST_DISABLE_ESC_TAP").is_ok() {
        return;
    }
    if ESCAPE_TAP_ACTIVE.load(Ordering::SeqCst) {
        abort.set_escape_listener_active(true);
        return;
    }

    ESCAPE_TAP_ONCE.call_once(|| {
        let abort_clone = abort.clone();
        let spawn_res = std::thread::Builder::new()
            .name("bifrost-cua-esc-tap".to_string())
            .spawn(move || {
                // SAFETY: First tries active HID event tap (OptionDefault) to swallow Esc during
                // takeover so foreground dialogs aren't closed; falls back to ListenOnly if restricted.
                unsafe {
                    let mouse_takeover =
                        std::env::var("BIFROST_DISABLE_MOUSE_TAKEOVER_ABORT").as_deref() != Ok("1");
                    let mask = event_tap_mask(mouse_takeover);
                    let mut swallows = true;
                    let mut port = CGEventTapCreate(
                        K_CG_HID_EVENT_TAP,
                        K_CG_HEAD_INSERT_EVENT_TAP,
                        K_CG_EVENT_TAP_OPTION_DEFAULT,
                        mask,
                        escape_tap_callback,
                        std::ptr::null_mut(),
                    );
                    if port.is_null() {
                        swallows = false;
                        port = CGEventTapCreate(
                            K_CG_HID_EVENT_TAP,
                            K_CG_HEAD_INSERT_EVENT_TAP,
                            K_CG_EVENT_TAP_OPTION_LISTEN_ONLY,
                            mask,
                            escape_tap_callback,
                            std::ptr::null_mut(),
                        );
                    }
                    if port.is_null() {
                        debug!("CGEventTapCreate returned null; Escape abort listener unavailable");
                        return;
                    }
                    ESCAPE_TAP_SWALLOWS.store(swallows, Ordering::SeqCst);
                    ESCAPE_TAP_PORT.store(port, Ordering::SeqCst);
                    let source = CFMachPortCreateRunLoopSource(kCFAllocatorDefault, port, 0);
                    if source.is_null() {
                        return;
                    }
                    let rl = CFRunLoopGetCurrent();
                    CFRunLoopAddSource(rl, source, kCFRunLoopCommonModes);
                    CGEventTapEnable(port, true);
                    ESCAPE_TAP_ACTIVE.store(true, Ordering::SeqCst);
                    abort_clone.set_escape_listener_active(true);
                    debug!(
                        active_swallow = swallows,
                        "macOS physical Escape abort listener active"
                    );
                    CFRunLoopRun();
                }
            });
        if let Err(err) = spawn_res {
            warn!(error = %err, "failed to spawn Escape abort listener thread");
        }
    });
}

pub const DEFAULT_CLIPBOARD_MAX_CHARS: usize = 8_000;

fn truncate_clipboard_str(s: &str, max_chars: usize) -> (String, bool, usize) {
    let total = s.chars().count();
    if max_chars == 0 || total <= max_chars {
        return (s.to_string(), false, total);
    }
    let out: String = s.chars().take(max_chars).collect();
    (out, true, total)
}

#[cfg(test)]
pub(crate) fn summarize_saved_pasteboard(saved: &SavedPasteboard) -> Value {
    summarize_saved_pasteboard_with_options(saved, true, 0)
}

pub(crate) fn summarize_saved_pasteboard_with_options(
    saved: &SavedPasteboard,
    include_rich: bool,
    max_chars: usize,
) -> Value {
    let mut types: Vec<String> = Vec::new();
    let mut text: Option<String> = None;
    let mut html: Option<String> = None;
    let mut markdown: Option<String> = None;

    for item in &saved.items {
        for (ty, bytes) in &item.entries {
            if !types.iter().any(|existing| existing == ty) {
                types.push(ty.clone());
            }
            if text.is_none() && (ty == "public.utf8-plain-text" || ty == "NSStringPboardType") {
                text = Some(String::from_utf8_lossy(bytes).into_owned());
            } else if include_rich && html.is_none() && ty == "public.html" {
                html = Some(String::from_utf8_lossy(bytes).into_owned());
            } else if include_rich && markdown.is_none() && ty == "net.daringfireball.markdown" {
                markdown = Some(String::from_utf8_lossy(bytes).into_owned());
            }
        }
    }

    let raw_text = text.unwrap_or_default();
    let (clipped_text, mut truncated, total_chars) = truncate_clipboard_str(&raw_text, max_chars);
    let mut out = json!({
        "text": clipped_text,
        "types": types,
    });
    if include_rich {
        if let Some(h) = html {
            let (ch, ht, _) = truncate_clipboard_str(&h, max_chars);
            truncated |= ht;
            out["html"] = json!(ch);
        } else {
            out["html"] = Value::Null;
        }
        if let Some(m) = markdown {
            let (cm, mt, _) = truncate_clipboard_str(&m, max_chars);
            truncated |= mt;
            out["markdown"] = json!(cm);
        } else {
            out["markdown"] = Value::Null;
        }
    }
    if truncated {
        out["truncated"] = json!(true);
        out["total_chars"] = json!(total_chars);
    }
    out
}

pub fn read_pasteboard_summary_with_options(include_rich: bool, max_chars: usize) -> Result<Value> {
    if let Some(saved) = save_pasteboard() {
        return Ok(summarize_saved_pasteboard_with_options(
            &saved,
            include_rich,
            max_chars,
        ));
    }
    let output = Command::new("pbpaste").output()?;
    if !output.status.success() {
        return Err(crate::config::AutomationError::ComputerUse(format!(
            "pbpaste failed with exit {}",
            output.status
        )));
    }
    let raw_text = String::from_utf8_lossy(&output.stdout).into_owned();
    let (clipped, truncated, total_chars) = truncate_clipboard_str(&raw_text, max_chars);
    let types = if raw_text.is_empty() {
        Vec::<&str>::new()
    } else {
        vec!["public.utf8-plain-text"]
    };
    let mut out = json!({
        "text": clipped,
        "types": types,
        "method": "pbpaste_fallback",
    });
    if include_rich {
        out["html"] = Value::Null;
        out["markdown"] = Value::Null;
    }
    if truncated {
        out["truncated"] = json!(true);
        out["total_chars"] = json!(total_chars);
    }
    Ok(out)
}

pub fn read_pasteboard_summary() -> Result<Value> {
    read_pasteboard_summary_with_options(false, DEFAULT_CLIPBOARD_MAX_CHARS)
}

pub fn write_pasteboard_with_fallback(
    text: &str,
    html: Option<&str>,
    markdown: Option<&str>,
) -> Result<()> {
    if cfg!(test) {
        return Ok(());
    }
    if write_pasteboard_rich(text, html, markdown) {
        return Ok(());
    }
    write_pbcopy(text.as_bytes())
}

/// Safety settle window between dispatching `Cmd+V` and restoring the user's prior
/// `NSPasteboard` contents, widened for high-concurrency multi-app desktop loads where
/// the target app reads `NSPasteboard` asynchronously.
pub(crate) const PASTE_RESTORE_SETTLE_DELAY: Duration = Duration::from_millis(150);

/// Returns `NSPasteboard.generalPasteboard.changeCount` (monotonically incremented on every write).
pub fn pasteboard_change_count() -> Option<isize> {
    let _pool = AutoreleasePool::new();
    let pb_cls = get_class("NSPasteboard");
    if pb_cls.is_null() {
        return None;
    }
    // SAFETY: Standard AppKit read-only NSPasteboard changeCount query.
    unsafe {
        let pb = msg_send_id0(pb_cls, get_sel("generalPasteboard"));
        if pb.is_null() {
            return None;
        }
        Some(msg_send_usize0(pb, get_sel("changeCount")) as isize)
    }
}

/// Generic clipboard save/write/paste/settle/guarded-restore state machine.
/// Returns `Ok(None)` when `write` fails so callers can fall back to `pbpaste`/`pbcopy`.
pub(crate) fn paste_with_clipboard_restore_ops<S, F>(
    save: impl FnOnce() -> Option<S>,
    write: impl FnOnce() -> bool,
    change_count: impl Fn() -> Option<isize>,
    trigger_paste: F,
    sleep: impl FnOnce(Duration),
    restore: impl FnOnce(&S) -> bool,
) -> crate::config::Result<Option<bool>>
where
    F: FnOnce() -> crate::config::Result<()>,
{
    let saved = save();
    if !write() {
        return Ok(None);
    }
    let written_change_count = change_count();
    let res = trigger_paste();
    let restored = if let Some(ref original) = saved {
        if res.is_ok() {
            sleep(PASTE_RESTORE_SETTLE_DELAY);
        }
        let external_write = written_change_count
            .zip(change_count())
            .is_some_and(|(expected, current)| current != expected);
        if external_write {
            false
        } else {
            restore(original)
        }
    } else {
        false
    };
    res?;
    Ok(Some(restored))
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn paste_with_clipboard_restore_with_fallback<P, B, F>(
    save_primary: impl FnOnce() -> Option<P>,
    write_primary: impl FnOnce() -> bool,
    restore_primary: impl FnOnce(&P) -> bool,
    save_fallback: impl FnOnce() -> Option<B>,
    write_fallback: impl FnOnce() -> crate::config::Result<()>,
    restore_fallback: impl FnOnce(&B) -> bool,
    change_count: impl Fn() -> Option<isize>,
    trigger_paste: F,
    sleep: impl FnMut(Duration),
) -> crate::config::Result<bool>
where
    F: FnOnce() -> crate::config::Result<()>,
{
    let mut trigger_paste = Some(trigger_paste);
    let mut sleep = sleep;
    if let Some(restored) = paste_with_clipboard_restore_ops(
        save_primary,
        write_primary,
        &change_count,
        || trigger_paste.take().expect("trigger_paste invoked once")(),
        &mut sleep,
        restore_primary,
    )? {
        return Ok(restored);
    }

    let mut write_err: Option<crate::config::AutomationError> = None;
    let restored = paste_with_clipboard_restore_ops(
        save_fallback,
        || match write_fallback() {
            Ok(()) => true,
            Err(err) => {
                write_err = Some(err);
                false
            }
        },
        &change_count,
        || trigger_paste.take().expect("trigger_paste invoked once")(),
        &mut sleep,
        restore_fallback,
    )?;
    if let Some(err) = write_err {
        return Err(err);
    }
    Ok(restored.unwrap_or(false))
}

fn read_pbpaste_bytes() -> Option<Vec<u8>> {
    Command::new("pbpaste")
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| o.stdout)
}

pub fn paste_with_clipboard_restore<F>(
    text: &str,
    html: Option<&str>,
    markdown: Option<&str>,
    trigger_paste: F,
) -> crate::config::Result<bool>
where
    F: FnOnce() -> crate::config::Result<()>,
{
    paste_with_clipboard_restore_with_fallback(
        save_pasteboard,
        || write_pasteboard_rich(text, html, markdown),
        restore_pasteboard,
        read_pbpaste_bytes,
        || write_pbcopy(text.as_bytes()),
        |orig| write_pbcopy(orig).is_ok(),
        pasteboard_change_count,
        trigger_paste,
        std::thread::sleep,
    )
}

fn write_pbcopy(bytes: &[u8]) -> crate::config::Result<()> {
    let mut copy = Command::new("pbcopy").stdin(Stdio::piped()).spawn()?;
    if let Some(mut stdin) = copy.stdin.take() {
        stdin.write_all(bytes)?;
    }
    let status = copy.wait()?;
    if !status.success() {
        return Err(crate::config::AutomationError::ComputerUse(format!(
            "pbcopy failed with exit {status}"
        )));
    }
    Ok(())
}

/// RAII guard for a macOS IOKit display sleep prevention assertion during active CUA takeover.
/// Best-effort and non-fatal; automatically disabled under `#[cfg(test)]`.
pub struct KeepAwakeGuard {
    assertion_id: Option<u32>,
}

impl KeepAwakeGuard {
    pub fn acquire(reason: &str) -> Self {
        if cfg!(test)
            || std::env::var("BIFROST_DISABLE_KEEP_AWAKE")
                .as_deref()
                .is_ok_and(|v| v == "1")
        {
            return Self { assertion_id: None };
        }
        let assertion_type = CFString::new("PreventUserIdleDisplaySleep");
        let assertion_name = CFString::new(reason);
        let mut assertion_id: u32 = 0;
        // SAFETY: Valid CFStringRefs and mutable u32 pointer passed to IOKit.
        let rc = unsafe {
            IOPMAssertionCreateWithName(
                assertion_type.as_concrete_TypeRef() as CFTypeRef,
                K_IOPM_ASSERTION_LEVEL_ON,
                assertion_name.as_concrete_TypeRef() as CFTypeRef,
                &mut assertion_id,
            )
        };
        if rc == 0 {
            debug!(
                assertion_id,
                "acquired macOS PreventUserIdleDisplaySleep assertion"
            );
            Self {
                assertion_id: Some(assertion_id),
            }
        } else {
            debug!(
                rc,
                "IOPMAssertionCreateWithName returned non-zero; continuing without keep-awake"
            );
            Self { assertion_id: None }
        }
    }

    pub fn is_active(&self) -> bool {
        self.assertion_id.is_some()
    }
}

impl Drop for KeepAwakeGuard {
    fn drop(&mut self) {
        if let Some(id) = self.assertion_id.take() {
            // SAFETY: Releases the IOKit assertion acquired by IOPMAssertionCreateWithName.
            let _ = unsafe { IOPMAssertionRelease(id) };
            debug!(assertion_id = id, "released macOS keep-awake assertion");
        }
    }
}

static ACTIVE_KEEP_AWAKE: Mutex<Option<KeepAwakeGuard>> = Mutex::new(None);
static TAKEOVER_WATCHER_RUNNING: AtomicBool = AtomicBool::new(false);

/// Shows or clears the persistent macOS takeover HUD indicator.
/// Strictly a no-op under `#[cfg(test)]` or when `BIFROST_DISABLE_TAKEOVER_OVERLAY=1`.
pub fn show_takeover_indicator(active: bool) {
    crate::computer::macos_overlay::show_takeover_hud(active);
}

/// Acquires keep-awake and shows the takeover banner while `abort.is_takeover_active()` remains true.
/// Automatically releases both when takeover expires or abort is triggered.
pub fn begin_takeover_session(abort: &AbortSwitch) {
    reset_mouse_takeover_tracker();
    if cfg!(test) {
        return;
    }
    {
        let mut guard = ACTIVE_KEEP_AWAKE.lock();
        if guard.is_none() {
            let acquired = KeepAwakeGuard::acquire("Bifrost Remote Computer Use");
            if acquired.is_active() {
                *guard = Some(acquired);
            }
        }
    }
    show_takeover_indicator(true);
    if !TAKEOVER_WATCHER_RUNNING.swap(true, Ordering::SeqCst) {
        let abort_clone = abort.clone();
        let spawn_res = std::thread::Builder::new()
            .name("bifrost-cua-takeover-guard".to_string())
            .spawn(move || {
                while abort_clone.is_takeover_active() && !abort_clone.is_aborted() {
                    std::thread::sleep(Duration::from_millis(500));
                }
                end_takeover_session();
                TAKEOVER_WATCHER_RUNNING.store(false, Ordering::SeqCst);
            });
        if spawn_res.is_err() {
            TAKEOVER_WATCHER_RUNNING.store(false, Ordering::SeqCst);
        }
    }
}

/// Immediately releases any active keep-awake assertion and clears takeover indicator state.
pub fn end_takeover_session() {
    crate::computer::macos::ime::restore_pending_ime_now();
    disarm_foreground_mouse_takeover_window();
    *ACTIVE_KEEP_AWAKE.lock() = None;
    show_takeover_indicator(false);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn objc_queries_run_safely_in_test_env() {
        let running = running_applications();
        // macOS always has at least one running NSRunningApplication.
        assert!(!running.is_empty());
        let _ = frontmost_application();
        let _ = is_screen_locked();
        let sw = AbortSwitch::new();
        // In #[cfg(test)], ensure_escape_listener is a safe no-op that does not spawn a tap thread.
        ensure_escape_listener(&sw);
        assert!(!sw.escape_listener_active());

        // Activation helpers return false safely on empty or nonexistent targets.
        assert!(!activate_running_application_by_bundle_id(""));
        assert!(!activate_running_application_by_bundle_id(
            "com.nonexistent.bifrost.test.app"
        ));
        assert!(!activate_running_application(""));
        assert!(!activate_running_application("BifrostNonExistentApp12345"));
        assert!(!activate_running_application_by_pid(u32::MAX));

        // Keep-awake and takeover indicator are safe no-ops in #[cfg(test)].
        let guard = KeepAwakeGuard::acquire("test");
        assert!(!guard.is_active());
        drop(guard);
        show_takeover_indicator(true);
        show_takeover_indicator(false);
        begin_takeover_session(&sw);
        end_takeover_session();

        // Escape interception triggers on physical Esc during takeover or Ctrl+Opt+Cmd+Esc,
        // while ignoring synthetic Escape events injected by Bifrost itself.
        assert!(should_trigger_escape_abort(MAC_KEYCODE_ESCAPE, 0, 0, true));
        assert!(!should_trigger_escape_abort(
            MAC_KEYCODE_ESCAPE,
            0,
            0,
            false
        ));
        assert!(should_trigger_escape_abort(
            MAC_KEYCODE_ESCAPE,
            CTRL_OPT_CMD_MASK,
            0,
            false
        ));
        assert!(!should_trigger_escape_abort(0, CTRL_OPT_CMD_MASK, 0, true));
        assert!(!should_trigger_escape_abort(
            MAC_KEYCODE_ESCAPE,
            0,
            BIFROST_SYNTHETIC_EVENT_USER_DATA,
            true
        ));
        assert!(!should_trigger_escape_abort(
            MAC_KEYCODE_ESCAPE,
            CTRL_OPT_CMD_MASK,
            BIFROST_SYNTHETIC_EVENT_USER_DATA,
            false
        ));

        // Pasteboard summary extracts plain text, rich formats, and deduplicated UTIs.
        let saved = SavedPasteboard {
            items: vec![SavedPasteboardItem {
                entries: vec![
                    ("public.utf8-plain-text".into(), b"hello".to_vec()),
                    ("public.html".into(), b"<b>hello</b>".to_vec()),
                    ("net.daringfireball.markdown".into(), b"**hello**".to_vec()),
                    ("public.utf8-plain-text".into(), b"dup".to_vec()),
                ],
            }],
        };
        let summary = summarize_saved_pasteboard(&saved);
        assert_eq!(summary["text"], "hello");
        assert_eq!(summary["html"], "<b>hello</b>");
        assert_eq!(summary["markdown"], "**hello**");
        assert_eq!(summary["types"].as_array().unwrap().len(), 3);

        // write_pasteboard_with_fallback is strictly a no-op under #[cfg(test)].
        write_pasteboard_with_fallback("never mutated", None, None).unwrap();
    }

    #[test]
    fn mouse_takeover_tracker_distinguishes_synthetic_jitter_and_real_takeover() {
        let mut tracker = MouseTakeoverTracker::new();
        let t0 = Instant::now();

        // Inactive takeover ignores physical movement completely.
        assert!(!tracker.record_event(0.0, 0.0, 0, false, t0));
        assert!(!tracker.record_event(500.0, 500.0, 0, false, t0 + Duration::from_millis(20)));

        // Micro-jitter below distance threshold does not trigger false aborts.
        assert!(!tracker.record_event(100.0, 100.0, 0, true, t0));
        assert!(!tracker.record_event(108.0, 105.0, 0, true, t0 + Duration::from_millis(20)));
        assert!(!tracker.record_event(115.0, 110.0, 0, true, t0 + Duration::from_millis(40)));
        assert!(!tracker.record_event(118.0, 112.0, 0, true, t0 + Duration::from_millis(60)));

        // Bifrost synthetic mouse movement resets the anchor so a subsequent 1px bump never triggers.
        assert!(!tracker.record_event(
            900.0,
            700.0,
            BIFROST_SYNTHETIC_EVENT_USER_DATA,
            true,
            t0 + Duration::from_millis(80)
        ));
        assert!(!tracker.record_event(901.0, 700.0, 0, true, t0 + Duration::from_millis(90)));
        assert!(!tracker.record_event(902.0, 700.0, 0, true, t0 + Duration::from_millis(100)));

        // Stale movement beyond rolling window resets cleanly.
        assert!(!tracker.record_event(10.0, 10.0, 0, true, t0 + Duration::from_secs(5)));
        assert!(!tracker.record_event(
            90.0,
            10.0,
            0,
            true,
            t0 + Duration::from_secs(5) + Duration::from_millis(20)
        ));
        assert!(!tracker.record_event(150.0, 10.0, 0, true, t0 + Duration::from_secs(8)));

        // Sustained deliberate physical mouse movement triggers takeover abort.
        let t1 = t0 + Duration::from_secs(10);
        assert!(!tracker.record_event(100.0, 100.0, 0, true, t1));
        assert!(!tracker.record_event(170.0, 100.0, 0, true, t1 + Duration::from_millis(30)));
        assert!(tracker.record_event(240.0, 100.0, 0, true, t1 + Duration::from_millis(60)));

        // Non-finite coordinates reset safely without triggering.
        assert!(!tracker.record_event(f64::NAN, 100.0, 0, true, t1 + Duration::from_millis(80)));

        // Event type helpers and mask cover mouse move + drag events.
        assert!(is_mouse_move_event_type(K_CG_EVENT_MOUSE_MOVED));
        assert!(is_mouse_move_event_type(K_CG_EVENT_LEFT_MOUSE_DRAGGED));
        assert!(is_mouse_move_event_type(K_CG_EVENT_RIGHT_MOUSE_DRAGGED));
        assert!(is_mouse_move_event_type(K_CG_EVENT_OTHER_MOUSE_DRAGGED));
        assert!(!is_mouse_move_event_type(K_CG_EVENT_KEY_DOWN));
        assert_eq!(event_tap_mask(false), 1u64 << K_CG_EVENT_KEY_DOWN);
        assert_ne!(event_tap_mask(true), event_tap_mask(false));

        // Disarmed state (default opt-out, background --app, or post-action 15s tail window)
        // never triggers abort even during sustained physical mouse movement.
        let sw = AbortSwitch::new();
        sw.mark_takeover_active(15_000);
        let mut cb_tracker = MouseTakeoverTracker::new();
        let t2 = Instant::now();
        for (i, x) in [10.0, 120.0, 260.0].into_iter().enumerate() {
            assert!(!handle_mouse_takeover_event(
                x,
                10.0,
                0,
                Some(&sw),
                false,
                &mut cb_tracker,
                t2 + Duration::from_millis(i as u64 * 20),
            ));
        }
        assert!(!sw.is_aborted());

        // ForegroundMouseTakeoverGuard arms only when opted-in AND not background-targeted.
        assert!(!is_foreground_mouse_takeover_armed());
        {
            let _disabled = ForegroundMouseTakeoverGuard::enter(false, false);
            assert!(!is_foreground_mouse_takeover_armed());
            let _background = ForegroundMouseTakeoverGuard::enter(true, true);
            assert!(!is_foreground_mouse_takeover_armed());
            let _armed = ForegroundMouseTakeoverGuard::enter(true, false);
            assert!(is_foreground_mouse_takeover_armed());
            assert!(!handle_mouse_takeover_event(
                10.0,
                10.0,
                0,
                None,
                true,
                &mut cb_tracker,
                t2,
            ));
            assert!(!handle_mouse_takeover_event(
                10.0,
                10.0,
                BIFROST_SYNTHETIC_EVENT_USER_DATA,
                Some(&sw),
                true,
                &mut cb_tracker,
                t2,
            ));
            assert!(!handle_mouse_takeover_event(
                10.0,
                10.0,
                0,
                Some(&sw),
                true,
                &mut cb_tracker,
                t2,
            ));
            assert!(!handle_mouse_takeover_event(
                80.0,
                10.0,
                0,
                Some(&sw),
                true,
                &mut cb_tracker,
                t2 + Duration::from_millis(20),
            ));
            assert!(handle_mouse_takeover_event(
                150.0,
                10.0,
                0,
                Some(&sw),
                true,
                &mut cb_tracker,
                t2 + Duration::from_millis(40),
            ));
            assert!(sw.is_aborted());
            assert!(sw
                .status()
                .reason
                .unwrap_or_default()
                .contains("physical mouse takeover"));
        }
        assert!(!is_foreground_mouse_takeover_armed());
        assert!(running_application_bundle_path(0).is_none());
        let _ = running_application_bundle_path(std::process::id());
    }

    #[test]
    fn paste_restore_uses_widened_settle_window_and_change_count_guard() {
        assert!(PASTE_RESTORE_SETTLE_DELAY >= Duration::from_millis(120));
        assert!(PASTE_RESTORE_SETTLE_DELAY <= Duration::from_millis(180));
        // Read-only AppKit changeCount query never panics or mutates clipboard.
        let _ = pasteboard_change_count();

        // 1. Normal flow waits PASTE_RESTORE_SETTLE_DELAY and restores original when changeCount is unchanged.
        let mut slept = None;
        let mut restored_val = None;
        let res = paste_with_clipboard_restore_ops(
            || Some("SENTINEL".to_string()),
            || true,
            || Some(42),
            || Ok(()),
            |d| slept = Some(d),
            |orig| {
                restored_val = Some(orig.clone());
                true
            },
        )
        .unwrap();
        assert_eq!(res, Some(true));
        assert_eq!(slept, Some(PASTE_RESTORE_SETTLE_DELAY));
        assert_eq!(restored_val.as_deref(), Some("SENTINEL"));

        // 2. Concurrent external clipboard write (changeCount advanced) skips restore to avoid clobbering.
        let calls = std::cell::Cell::new(0usize);
        let mut restore_called = false;
        let res_ext = paste_with_clipboard_restore_ops(
            || Some("SENTINEL".to_string()),
            || true,
            || {
                let n = calls.get();
                calls.set(n + 1);
                Some(if n == 0 { 100 } else { 101 })
            },
            || Ok(()),
            |_| {},
            |_| {
                restore_called = true;
                true
            },
        )
        .unwrap();
        assert_eq!(res_ext, Some(false));
        assert!(!restore_called);

        // 3. Write failure returns Ok(None) so caller falls back to pbcopy without invoking trigger_paste.
        let res_fallback = paste_with_clipboard_restore_ops(
            || Some("SENTINEL".to_string()),
            || false,
            || Some(1),
            || panic!("trigger_paste must not run when write fails"),
            |_| panic!("sleep must not run when write fails"),
            |_| panic!("restore must not run when write fails"),
        )
        .unwrap();
        assert_eq!(res_fallback, None);

        // 4. Missing saved snapshot skips sleep/restore and returns Ok(Some(false)).
        let res_no_saved = paste_with_clipboard_restore_ops(
            || None::<String>,
            || true,
            || Some(7),
            || Ok(()),
            |_| panic!("no sleep when nothing saved"),
            |_| panic!("no restore when nothing saved"),
        )
        .unwrap();
        assert_eq!(res_no_saved, Some(false));

        // 5. trigger_paste error restores original immediately without waiting settle delay and propagates error.
        let mut err_slept = false;
        let mut err_restored = false;
        let res_err = paste_with_clipboard_restore_ops(
            || Some("SENTINEL".to_string()),
            || true,
            || Some(9),
            || {
                Err(crate::config::AutomationError::ComputerUse(
                    "synthetic paste error".into(),
                ))
            },
            |_| err_slept = true,
            |_| {
                err_restored = true;
                true
            },
        );
        assert!(res_err.is_err());
        assert!(!err_slept);
        assert!(err_restored);

        // 6. Primary write failure transparently falls back to pbcopy path with widened settle + changeCount guard.
        let mut fb_slept = None;
        let mut fb_restored = None;
        let fb_ok = paste_with_clipboard_restore_with_fallback(
            || Some("unused".to_string()),
            || false,
            |_| panic!("primary restore must not run"),
            || Some(b"FALLBACK_SENTINEL".to_vec()),
            || Ok(()),
            |orig| {
                fb_restored = Some(orig.clone());
                true
            },
            || Some(55),
            || Ok(()),
            |d| fb_slept = Some(d),
        )
        .unwrap();
        assert!(fb_ok);
        assert_eq!(fb_slept, Some(PASTE_RESTORE_SETTLE_DELAY));
        assert_eq!(
            fb_restored.as_deref(),
            Some(b"FALLBACK_SENTINEL".as_slice())
        );

        // 7. Primary success short-circuits fallback completely.
        let primary_ok = paste_with_clipboard_restore_with_fallback(
            || Some("ORIG".to_string()),
            || true,
            |_| true,
            || panic!("fallback save must not run"),
            || panic!("fallback write must not run"),
            |_: &Vec<u8>| panic!("fallback restore must not run"),
            || Some(12),
            || Ok(()),
            |_| {},
        )
        .unwrap();
        assert!(primary_ok);

        // 8. Fallback write error propagates cleanly without invoking trigger_paste.
        let fb_err = paste_with_clipboard_restore_with_fallback(
            || Some("unused".to_string()),
            || false,
            |_| false,
            || Some(b"ORIG".to_vec()),
            || {
                Err(crate::config::AutomationError::ComputerUse(
                    "pbcopy failed".into(),
                ))
            },
            |_| false,
            || Some(1),
            || panic!("trigger_paste must not run on fallback write error"),
            |_| {},
        );
        assert!(fb_err.is_err());
    }
}
