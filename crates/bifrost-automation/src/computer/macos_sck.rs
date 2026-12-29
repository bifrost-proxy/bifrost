use std::collections::HashSet;
use std::ffi::{c_char, c_void, CStr, CString};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use parking_lot::{Condvar, Mutex};
use tracing::debug;

use crate::computer::image_meta::{ScreenshotFormat, WindowSummary};
use crate::computer::macos_capture::cg::{
    CGBitmapContextCreateImage, CGColorSpaceCreateDeviceRGB, CGColorSpaceRelease,
    CGContextDrawImage, CGContextRelease, CGImageGetHeight, CGImageGetWidth, CGImageRelease,
    CGMainDisplayID, CGRect,
};
use crate::computer::macos_capture::{
    collect_blocked_windows, compute_redaction_rects, compute_sck_target_pixel_size,
    create_rgba_bitmap_ctx, encode_cgimage, find_unexcluded_blocked_window_ids,
    redact_and_encode_cgimage, DisplayBounds,
};
use crate::computer::macos_objc;
use crate::config::ComputerUseConfig;
use crate::policy::enforce_app_policy;

type ObjcId = *mut c_void;
type ObjcClass = *mut c_void;
type ObjcSel = *mut c_void;
type CGImageRef = *mut c_void;
type CGDisplayModeRef = *mut c_void;
type CGColorSpaceRef = *mut c_void;
type CGDataProviderRef = *mut c_void;
type DispatchQueue = *mut c_void;
type CMSampleBufferRef = *mut c_void;
type CVImageBufferRef = *mut c_void;
type CFArrayRef = *const c_void;
type CFDictionaryRef = *const c_void;
type CFTypeRef = *const c_void;
type RedactionRect = (f64, f64, f64, f64);

const RTLD_LAZY: i32 = 0x1;
const RTLD_LOCAL: i32 = 0x4;
const BLOCK_HAS_COPY_DISPOSE: i32 = 1 << 25;

const SC_CAPTURE_RESOLUTION_BEST: isize = 1;
const SC_STREAM_OUTPUT_TYPE_SCREEN: isize = 0;
const SC_FRAME_STATUS_COMPLETE: i64 = 0;
const PIXEL_FORMAT_BGRA: u32 = u32::from_be_bytes(*b"BGRA");
const K_CV_PIXEL_BUFFER_LOCK_READ_ONLY: u64 = 1;
const K_CG_BITMAP_BYTE_ORDER_32_LITTLE: u32 = 2 << 12;
const K_CG_IMAGE_ALPHA_PREMULTIPLIED_FIRST: u32 = 2;

const SCK_CALLBACK_TIMEOUT: Duration = Duration::from_secs(3);
const WARM_STREAM_REPEAT_WINDOW: Duration = Duration::from_secs(10);
const WARM_STREAM_IDLE_TTL: Duration = Duration::from_secs(15);
const WARM_STREAM_MAX_FRAME_AGE: Duration = Duration::from_secs(15);

#[repr(C)]
#[derive(Debug, Clone, Copy)]
struct CMTime {
    value: i64,
    timescale: i32,
    flags: u32,
    epoch: i64,
}

impl CMTime {
    fn from_fraction(value: i64, timescale: i32) -> Self {
        Self {
            value,
            timescale,
            flags: 1, // kCMTimeFlags_Valid
            epoch: 0,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub struct SckCapabilities {
    pub available: bool,
    pub screenshot_manager_available: bool,
    pub stream_available: bool,
}

#[derive(Debug)]
pub(crate) struct SckCaptureBytes {
    pub bytes: Vec<u8>,
    pub from_stream: bool,
}

extern "C" {
    fn dlopen(path: *const c_char, mode: i32) -> *mut c_void;
    fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
    static _NSConcreteStackBlock: *const c_void;
    fn dispatch_queue_create(label: *const c_char, attr: *const c_void) -> DispatchQueue;
}

#[link(name = "objc", kind = "dylib")]
extern "C" {
    fn objc_getClass(name: *const c_char) -> ObjcClass;
    fn sel_registerName(name: *const c_char) -> ObjcSel;
    fn objc_msgSend();
    fn objc_autoreleasePoolPush() -> *mut c_void;
    fn objc_autoreleasePoolPop(pool: *mut c_void);
    fn objc_allocateClassPair(
        superclass: ObjcClass,
        name: *const c_char,
        extra_bytes: usize,
    ) -> ObjcClass;
    fn class_addMethod(
        cls: ObjcClass,
        name: ObjcSel,
        imp: *const c_void,
        types: *const c_char,
    ) -> i8;
    fn objc_registerClassPair(cls: ObjcClass);
}

#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    fn CGDisplayCopyDisplayMode(display: u32) -> CGDisplayModeRef;
    fn CGDisplayModeGetPixelWidth(mode: CGDisplayModeRef) -> usize;
    fn CGDisplayModeGetPixelHeight(mode: CGDisplayModeRef) -> usize;
    fn CGDisplayModeGetWidth(mode: CGDisplayModeRef) -> usize;
    fn CGDisplayModeGetHeight(mode: CGDisplayModeRef) -> usize;
    fn CGDisplayModeRelease(mode: CGDisplayModeRef);
    fn CGDataProviderCreateWithData(
        info: *mut c_void,
        data: *const c_void,
        size: usize,
        release_data: Option<extern "C" fn(*mut c_void, *const c_void, usize)>,
    ) -> CGDataProviderRef;
    fn CGDataProviderRelease(provider: CGDataProviderRef);
    fn CGImageCreate(
        width: usize,
        height: usize,
        bits_per_component: usize,
        bits_per_pixel: usize,
        bytes_per_row: usize,
        space: CGColorSpaceRef,
        bitmap_info: u32,
        provider: CGDataProviderRef,
        decode: *const f64,
        should_interpolate: bool,
        intent: i32,
    ) -> CGImageRef;
}

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    fn CFRetain(cf: CFTypeRef) -> CFTypeRef;
    fn CFArrayGetCount(the_array: CFArrayRef) -> isize;
    fn CFArrayGetValueAtIndex(the_array: CFArrayRef, idx: isize) -> *const c_void;
    fn CFDictionaryGetValue(the_dict: CFDictionaryRef, key: *const c_void) -> *const c_void;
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

struct OwnedCgImage(CGImageRef);

// SAFETY: CGImageRef is an immutable CoreGraphics object safe to transfer across threads.
unsafe impl Send for OwnedCgImage {}
unsafe impl Sync for OwnedCgImage {}

impl Drop for OwnedCgImage {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: Balanced with CFRetain on receipt from ScreenCaptureKit callback.
            unsafe { CGImageRelease(self.0) };
        }
    }
}

struct OwnedObjcId(ObjcId);

// SAFETY: Retained Objective-C object transferred between callback queue and waiter thread.
unsafe impl Send for OwnedObjcId {}

impl Drop for OwnedObjcId {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: Balanced with retain on receipt from ScreenCaptureKit.
            unsafe { msg_void0(self.0, get_sel("release")) };
        }
    }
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

unsafe fn msg_id0(obj: ObjcId, sel: ObjcSel) -> ObjcId {
    let f: extern "C" fn(ObjcId, ObjcSel) -> ObjcId =
        std::mem::transmute(objc_msgSend as *const c_void);
    f(obj, sel)
}

unsafe fn msg_void0(obj: ObjcId, sel: ObjcSel) {
    let f: extern "C" fn(ObjcId, ObjcSel) = std::mem::transmute(objc_msgSend as *const c_void);
    f(obj, sel);
}

unsafe fn msg_bool_sel(obj: ObjcId, sel: ObjcSel, query: ObjcSel) -> bool {
    let f: extern "C" fn(ObjcId, ObjcSel, ObjcSel) -> i8 =
        std::mem::transmute(objc_msgSend as *const c_void);
    f(obj, sel, query) != 0
}

unsafe fn msg_usize0(obj: ObjcId, sel: ObjcSel) -> usize {
    let f: extern "C" fn(ObjcId, ObjcSel) -> usize =
        std::mem::transmute(objc_msgSend as *const c_void);
    f(obj, sel)
}

unsafe fn msg_u32_0(obj: ObjcId, sel: ObjcSel) -> u32 {
    let f: extern "C" fn(ObjcId, ObjcSel) -> u32 =
        std::mem::transmute(objc_msgSend as *const c_void);
    f(obj, sel)
}

unsafe fn msg_i64_0(obj: ObjcId, sel: ObjcSel) -> i64 {
    let f: extern "C" fn(ObjcId, ObjcSel) -> i64 =
        std::mem::transmute(objc_msgSend as *const c_void);
    f(obj, sel)
}

unsafe fn msg_cstr0(obj: ObjcId, sel: ObjcSel) -> *const c_char {
    let f: extern "C" fn(ObjcId, ObjcSel) -> *const c_char =
        std::mem::transmute(objc_msgSend as *const c_void);
    f(obj, sel)
}

unsafe fn msg_id_usize(obj: ObjcId, sel: ObjcSel, idx: usize) -> ObjcId {
    let f: extern "C" fn(ObjcId, ObjcSel, usize) -> ObjcId =
        std::mem::transmute(objc_msgSend as *const c_void);
    f(obj, sel, idx)
}

unsafe fn msg_id_id(obj: ObjcId, sel: ObjcSel, a: ObjcId) -> ObjcId {
    let f: extern "C" fn(ObjcId, ObjcSel, ObjcId) -> ObjcId =
        std::mem::transmute(objc_msgSend as *const c_void);
    f(obj, sel, a)
}

unsafe fn msg_id_id_id(obj: ObjcId, sel: ObjcSel, a: ObjcId, b: ObjcId) -> ObjcId {
    let f: extern "C" fn(ObjcId, ObjcSel, ObjcId, ObjcId) -> ObjcId =
        std::mem::transmute(objc_msgSend as *const c_void);
    f(obj, sel, a, b)
}

unsafe fn msg_id_id_id_id(obj: ObjcId, sel: ObjcSel, a: ObjcId, b: ObjcId, c: ObjcId) -> ObjcId {
    let f: extern "C" fn(ObjcId, ObjcSel, ObjcId, ObjcId, ObjcId) -> ObjcId =
        std::mem::transmute(objc_msgSend as *const c_void);
    f(obj, sel, a, b, c)
}

unsafe fn msg_void_id(obj: ObjcId, sel: ObjcSel, a: ObjcId) {
    let f: extern "C" fn(ObjcId, ObjcSel, ObjcId) =
        std::mem::transmute(objc_msgSend as *const c_void);
    f(obj, sel, a);
}

unsafe fn msg_void_usize(obj: ObjcId, sel: ObjcSel, v: usize) {
    let f: extern "C" fn(ObjcId, ObjcSel, usize) =
        std::mem::transmute(objc_msgSend as *const c_void);
    f(obj, sel, v);
}

unsafe fn msg_void_isize(obj: ObjcId, sel: ObjcSel, v: isize) {
    let f: extern "C" fn(ObjcId, ObjcSel, isize) =
        std::mem::transmute(objc_msgSend as *const c_void);
    f(obj, sel, v);
}

unsafe fn msg_void_u32(obj: ObjcId, sel: ObjcSel, v: u32) {
    let f: extern "C" fn(ObjcId, ObjcSel, u32) = std::mem::transmute(objc_msgSend as *const c_void);
    f(obj, sel, v);
}

unsafe fn msg_void_bool(obj: ObjcId, sel: ObjcSel, v: bool) {
    let f: extern "C" fn(ObjcId, ObjcSel, i8) = std::mem::transmute(objc_msgSend as *const c_void);
    f(obj, sel, i8::from(v));
}

unsafe fn msg_void_cmtime(obj: ObjcId, sel: ObjcSel, t: CMTime) {
    let f: extern "C" fn(ObjcId, ObjcSel, CMTime) =
        std::mem::transmute(objc_msgSend as *const c_void);
    f(obj, sel, t);
}

unsafe fn msg_void_bool_bool_id(obj: ObjcId, sel: ObjcSel, a: bool, b: bool, c: ObjcId) {
    let f: extern "C" fn(ObjcId, ObjcSel, i8, i8, ObjcId) =
        std::mem::transmute(objc_msgSend as *const c_void);
    f(obj, sel, i8::from(a), i8::from(b), c);
}

unsafe fn msg_void_id_id_id(obj: ObjcId, sel: ObjcSel, a: ObjcId, b: ObjcId, c: ObjcId) {
    let f: extern "C" fn(ObjcId, ObjcSel, ObjcId, ObjcId, ObjcId) =
        std::mem::transmute(objc_msgSend as *const c_void);
    f(obj, sel, a, b, c);
}

unsafe fn msg_bool_add_stream_output(
    stream: ObjcId,
    sel: ObjcSel,
    output: ObjcId,
    output_type: isize,
    queue: DispatchQueue,
    error_out: *mut ObjcId,
) -> bool {
    let f: extern "C" fn(ObjcId, ObjcSel, ObjcId, isize, DispatchQueue, *mut ObjcId) -> i8 =
        std::mem::transmute(objc_msgSend as *const c_void);
    f(stream, sel, output, output_type, queue, error_out) != 0
}

unsafe fn nsstring_to_rust(ns: ObjcId) -> Option<String> {
    if ns.is_null() {
        return None;
    }
    let ptr = msg_cstr0(ns, get_sel("UTF8String"));
    if ptr.is_null() {
        return None;
    }
    Some(CStr::from_ptr(ptr).to_string_lossy().into_owned())
}

unsafe fn nserror_to_string(err: ObjcId) -> String {
    if err.is_null() {
        return "unknown ScreenCaptureKit error".to_string();
    }
    let desc = msg_id0(err, get_sel("localizedDescription"));
    nsstring_to_rust(desc).unwrap_or_else(|| "unknown ScreenCaptureKit error".to_string())
}

// ============================================================================
// Dynamic framework symbols (zero hard-linking to ScreenCaptureKit / CoreMedia / CoreVideo)
// ============================================================================

struct DynamicSymbols {
    caps: SckCapabilities,
    cm_sample_buffer_get_image_buffer:
        Option<unsafe extern "C" fn(CMSampleBufferRef) -> CVImageBufferRef>,
    cm_sample_buffer_get_attachments:
        Option<unsafe extern "C" fn(CMSampleBufferRef, u8) -> CFArrayRef>,
    cv_pixel_buffer_lock: Option<unsafe extern "C" fn(CVImageBufferRef, u64) -> i32>,
    cv_pixel_buffer_unlock: Option<unsafe extern "C" fn(CVImageBufferRef, u64) -> i32>,
    cv_pixel_buffer_get_width: Option<unsafe extern "C" fn(CVImageBufferRef) -> usize>,
    cv_pixel_buffer_get_height: Option<unsafe extern "C" fn(CVImageBufferRef) -> usize>,
    cv_pixel_buffer_get_bytes_per_row: Option<unsafe extern "C" fn(CVImageBufferRef) -> usize>,
    cv_pixel_buffer_get_base_address: Option<unsafe extern "C" fn(CVImageBufferRef) -> *const u8>,
    sc_frame_info_status_key: Option<CFTypeRef>,
}

// SAFETY: Function pointers and immutable CFString constants loaded once via dlopen/dlsym.
unsafe impl Send for DynamicSymbols {}
unsafe impl Sync for DynamicSymbols {}

unsafe fn dlopen_path(path: &str) -> *mut c_void {
    let Ok(cstr) = CString::new(path) else {
        return std::ptr::null_mut();
    };
    dlopen(cstr.as_ptr(), RTLD_LAZY | RTLD_LOCAL)
}

unsafe fn dlsym_name(handle: *mut c_void, name: &str) -> *mut c_void {
    if handle.is_null() {
        return std::ptr::null_mut();
    }
    let Ok(cstr) = CString::new(name) else {
        return std::ptr::null_mut();
    };
    dlsym(handle, cstr.as_ptr())
}

fn load_dynamic_symbols() -> &'static DynamicSymbols {
    static SYMS: OnceLock<DynamicSymbols> = OnceLock::new();
    SYMS.get_or_init(|| {
        // SAFETY: Dynamic framework loading + runtime ObjC class/selector probing.
        unsafe {
            // Ensure CoreGraphics WindowServer connection is initialized before any
            // ScreenCaptureKit call (prevents CGS_REQUIRE_INIT assertions in CLI processes).
            let _ = CGMainDisplayID();
            let sck = dlopen_path(
                "/System/Library/Frameworks/ScreenCaptureKit.framework/ScreenCaptureKit",
            );
            let cm = dlopen_path("/System/Library/Frameworks/CoreMedia.framework/CoreMedia");
            let cv = dlopen_path("/System/Library/Frameworks/CoreVideo.framework/CoreVideo");

            let sc_content_cls = get_class("SCShareableContent");
            let sc_filter_cls = get_class("SCContentFilter");
            let sc_config_cls = get_class("SCStreamConfiguration");
            let sc_shot_cls = get_class("SCScreenshotManager");
            let sc_stream_cls = get_class("SCStream");

            let has_content = !sck.is_null()
                && !sc_content_cls.is_null()
                && !sc_filter_cls.is_null()
                && !sc_config_cls.is_null()
                && msg_bool_sel(
                    sc_content_cls,
                    get_sel("respondsToSelector:"),
                    get_sel("getShareableContentExcludingDesktopWindows:onScreenWindowsOnly:completionHandler:"),
                );

            let has_shot_mgr = has_content
                && !sc_shot_cls.is_null()
                && msg_bool_sel(
                    sc_shot_cls,
                    get_sel("respondsToSelector:"),
                    get_sel("captureImageWithFilter:configuration:completionHandler:"),
                );

            let cm_get_img: Option<unsafe extern "C" fn(CMSampleBufferRef) -> CVImageBufferRef> = {
                let p = dlsym_name(cm, "CMSampleBufferGetImageBuffer");
                (!p.is_null()).then(|| std::mem::transmute(p))
            };
            let cm_get_att: Option<unsafe extern "C" fn(CMSampleBufferRef, u8) -> CFArrayRef> = {
                let p = dlsym_name(cm, "CMSampleBufferGetSampleAttachmentsArray");
                (!p.is_null()).then(|| std::mem::transmute(p))
            };
            let cv_lock: Option<unsafe extern "C" fn(CVImageBufferRef, u64) -> i32> = {
                let p = dlsym_name(cv, "CVPixelBufferLockBaseAddress");
                (!p.is_null()).then(|| std::mem::transmute(p))
            };
            let cv_unlock: Option<unsafe extern "C" fn(CVImageBufferRef, u64) -> i32> = {
                let p = dlsym_name(cv, "CVPixelBufferUnlockBaseAddress");
                (!p.is_null()).then(|| std::mem::transmute(p))
            };
            let cv_w: Option<unsafe extern "C" fn(CVImageBufferRef) -> usize> = {
                let p = dlsym_name(cv, "CVPixelBufferGetWidth");
                (!p.is_null()).then(|| std::mem::transmute(p))
            };
            let cv_h: Option<unsafe extern "C" fn(CVImageBufferRef) -> usize> = {
                let p = dlsym_name(cv, "CVPixelBufferGetHeight");
                (!p.is_null()).then(|| std::mem::transmute(p))
            };
            let cv_bpr: Option<unsafe extern "C" fn(CVImageBufferRef) -> usize> = {
                let p = dlsym_name(cv, "CVPixelBufferGetBytesPerRow");
                (!p.is_null()).then(|| std::mem::transmute(p))
            };
            let cv_base: Option<unsafe extern "C" fn(CVImageBufferRef) -> *const u8> = {
                let p = dlsym_name(cv, "CVPixelBufferGetBaseAddress");
                (!p.is_null()).then(|| std::mem::transmute(p))
            };
            let status_key_sym = dlsym_name(sck, "SCStreamFrameInfoStatus");
            let sc_frame_info_status_key = if !status_key_sym.is_null() {
                let val = *(status_key_sym as *const CFTypeRef);
                (!val.is_null()).then_some(val)
            } else {
                None
            };

            let has_stream = has_content
                && !sc_stream_cls.is_null()
                && cm_get_img.is_some()
                && cv_lock.is_some()
                && cv_unlock.is_some()
                && cv_w.is_some()
                && cv_h.is_some()
                && cv_bpr.is_some()
                && cv_base.is_some();

            DynamicSymbols {
                caps: SckCapabilities {
                    available: has_shot_mgr || has_stream,
                    screenshot_manager_available: has_shot_mgr,
                    stream_available: has_stream,
                },
                cm_sample_buffer_get_image_buffer: cm_get_img,
                cm_sample_buffer_get_attachments: cm_get_att,
                cv_pixel_buffer_lock: cv_lock,
                cv_pixel_buffer_unlock: cv_unlock,
                cv_pixel_buffer_get_width: cv_w,
                cv_pixel_buffer_get_height: cv_h,
                cv_pixel_buffer_get_bytes_per_row: cv_bpr,
                cv_pixel_buffer_get_base_address: cv_base,
                sc_frame_info_status_key,
            }
        }
    })
}

pub fn probe_sck_capabilities() -> SckCapabilities {
    if std::env::var("BIFROST_DISABLE_SCK").as_deref() == Ok("1") {
        return SckCapabilities::default();
    }
    load_dynamic_symbols().caps
}

// ============================================================================
// Safe Objective-C Block ABI bridge for async ScreenCaptureKit callbacks
// ============================================================================

#[repr(C)]
struct BlockDescriptor {
    reserved: usize,
    size: usize,
    copy_helper: unsafe extern "C" fn(dst: *mut c_void, src: *const c_void),
    dispose_helper: unsafe extern "C" fn(src: *mut c_void),
}

#[repr(C)]
struct ObjCBlock<T> {
    isa: *const c_void,
    flags: i32,
    reserved: i32,
    invoke: *const c_void,
    descriptor: *const BlockDescriptor,
    ctx: *const T,
}

struct AsyncSlot<T> {
    result: Mutex<Option<std::result::Result<T, String>>>,
    cvar: Condvar,
}

impl<T> AsyncSlot<T> {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            result: Mutex::new(None),
            cvar: Condvar::new(),
        })
    }

    fn complete(&self, res: std::result::Result<T, String>) {
        let mut guard = self.result.lock();
        if guard.is_none() {
            *guard = Some(res);
            self.cvar.notify_all();
        }
    }

    fn wait_timeout(&self, timeout: Duration) -> std::result::Result<T, String> {
        let mut guard = self.result.lock();
        if guard.is_none() {
            let _ = self.cvar.wait_for(&mut guard, timeout);
        }
        guard
            .take()
            .unwrap_or_else(|| Err("ScreenCaptureKit callback timed out".to_string()))
    }
}

unsafe extern "C" fn block_copy_arc<T>(dst: *mut c_void, src: *const c_void) {
    let src_block = &*(src as *const ObjCBlock<T>);
    let dst_block = &mut *(dst as *mut ObjCBlock<T>);
    if !src_block.ctx.is_null() {
        Arc::increment_strong_count(src_block.ctx);
    }
    dst_block.ctx = src_block.ctx;
}

unsafe extern "C" fn block_dispose_arc<T>(src: *mut c_void) {
    let src_block = &*(src as *const ObjCBlock<T>);
    if !src_block.ctx.is_null() {
        Arc::decrement_strong_count(src_block.ctx);
    }
}

unsafe extern "C" fn invoke_shareable_content(block: *mut c_void, content: ObjcId, error: ObjcId) {
    let _pool = AutoreleasePool::new();
    let blk = &*(block as *const ObjCBlock<AsyncSlot<OwnedObjcId>>);
    if blk.ctx.is_null() {
        return;
    }
    let slot = &*blk.ctx;
    if !error.is_null() {
        slot.complete(Err(nserror_to_string(error)));
    } else if content.is_null() {
        slot.complete(Err("SCShareableContent returned nil".to_string()));
    } else {
        let retained = msg_id0(content, get_sel("retain"));
        slot.complete(Ok(OwnedObjcId(retained)));
    }
}

unsafe extern "C" fn invoke_capture_image(block: *mut c_void, image: CGImageRef, error: ObjcId) {
    let _pool = AutoreleasePool::new();
    let blk = &*(block as *const ObjCBlock<AsyncSlot<OwnedCgImage>>);
    if blk.ctx.is_null() {
        return;
    }
    let slot = &*blk.ctx;
    if !error.is_null() {
        slot.complete(Err(nserror_to_string(error)));
    } else if image.is_null() {
        slot.complete(Err("SCScreenshotManager returned nil image".to_string()));
    } else {
        CFRetain(image.cast());
        slot.complete(Ok(OwnedCgImage(image)));
    }
}

unsafe extern "C" fn invoke_error_only(block: *mut c_void, error: ObjcId) {
    let _pool = AutoreleasePool::new();
    let blk = &*(block as *const ObjCBlock<AsyncSlot<()>>);
    if blk.ctx.is_null() {
        return;
    }
    let slot = &*blk.ctx;
    if !error.is_null() {
        slot.complete(Err(nserror_to_string(error)));
    } else {
        slot.complete(Ok(()));
    }
}

static CONTENT_BLOCK_DESC: BlockDescriptor = BlockDescriptor {
    reserved: 0,
    size: std::mem::size_of::<ObjCBlock<AsyncSlot<OwnedObjcId>>>(),
    copy_helper: block_copy_arc::<AsyncSlot<OwnedObjcId>>,
    dispose_helper: block_dispose_arc::<AsyncSlot<OwnedObjcId>>,
};

static IMAGE_BLOCK_DESC: BlockDescriptor = BlockDescriptor {
    reserved: 0,
    size: std::mem::size_of::<ObjCBlock<AsyncSlot<OwnedCgImage>>>(),
    copy_helper: block_copy_arc::<AsyncSlot<OwnedCgImage>>,
    dispose_helper: block_dispose_arc::<AsyncSlot<OwnedCgImage>>,
};

static ERR_BLOCK_DESC: BlockDescriptor = BlockDescriptor {
    reserved: 0,
    size: std::mem::size_of::<ObjCBlock<AsyncSlot<()>>>(),
    copy_helper: block_copy_arc::<AsyncSlot<()>>,
    dispose_helper: block_dispose_arc::<AsyncSlot<()>>,
};

fn fetch_shareable_content(
    exclude_desktop_windows: bool,
    on_screen_only: bool,
) -> std::result::Result<OwnedObjcId, String> {
    let cls = get_class("SCShareableContent");
    if cls.is_null() {
        return Err("SCShareableContent class unavailable".to_string());
    }
    let slot = AsyncSlot::<OwnedObjcId>::new();
    let block = ObjCBlock {
        // SAFETY: External libclosure stack block isa symbol.
        isa: unsafe { &_NSConcreteStackBlock as *const *const c_void as *const c_void },
        flags: BLOCK_HAS_COPY_DISPOSE,
        reserved: 0,
        invoke: invoke_shareable_content as *const c_void,
        descriptor: &CONTENT_BLOCK_DESC,
        ctx: Arc::as_ptr(&slot),
    };
    // SAFETY: Stack block has copy/dispose helpers that increment/decrement Arc refcount.
    unsafe {
        msg_void_bool_bool_id(
            cls,
            get_sel(
                "getShareableContentExcludingDesktopWindows:onScreenWindowsOnly:completionHandler:",
            ),
            exclude_desktop_windows,
            on_screen_only,
            &block as *const _ as ObjcId,
        );
    }
    slot.wait_timeout(SCK_CALLBACK_TIMEOUT)
}

fn capture_image_with_screenshot_manager(
    filter: ObjcId,
    config: ObjcId,
) -> std::result::Result<OwnedCgImage, String> {
    let cls = get_class("SCScreenshotManager");
    if cls.is_null() {
        return Err("SCScreenshotManager class unavailable".to_string());
    }
    let slot = AsyncSlot::<OwnedCgImage>::new();
    let block = ObjCBlock {
        // SAFETY: External libclosure stack block isa symbol.
        isa: unsafe { &_NSConcreteStackBlock as *const *const c_void as *const c_void },
        flags: BLOCK_HAS_COPY_DISPOSE,
        reserved: 0,
        invoke: invoke_capture_image as *const c_void,
        descriptor: &IMAGE_BLOCK_DESC,
        ctx: Arc::as_ptr(&slot),
    };
    // SAFETY: Stack block has copy/dispose helpers that increment/decrement Arc refcount.
    unsafe {
        msg_void_id_id_id(
            cls,
            get_sel("captureImageWithFilter:configuration:completionHandler:"),
            filter,
            config,
            &block as *const _ as ObjcId,
        );
    }
    slot.wait_timeout(SCK_CALLBACK_TIMEOUT)
}

// ============================================================================
// Display scale, filter construction, and blocked-window exclusion helpers
// ============================================================================

fn display_native_scale(display: &DisplayBounds) -> (f64, f64) {
    // SAFETY: CoreGraphics display mode query; mode is always released.
    unsafe {
        let mode = CGDisplayCopyDisplayMode(display.id);
        if mode.is_null() {
            return (1.0, 1.0);
        }
        let pw = CGDisplayModeGetPixelWidth(mode) as f64;
        let ph = CGDisplayModeGetPixelHeight(mode) as f64;
        let lw = CGDisplayModeGetWidth(mode) as f64;
        let lh = CGDisplayModeGetHeight(mode) as f64;
        CGDisplayModeRelease(mode);
        let sx = if lw > 0.0 && pw > 0.0 {
            (pw / lw).clamp(1.0, 4.0)
        } else {
            1.0
        };
        let sy = if lh > 0.0 && ph > 0.0 {
            (ph / lh).clamp(1.0, 4.0)
        } else {
            1.0
        };
        (sx, sy)
    }
}

fn display_scale_for_window(displays: &[DisplayBounds], win: &WindowSummary) -> (f64, f64) {
    let cx = win.x + win.width * 0.5;
    let cy = win.y + win.height * 0.5;
    let target = displays
        .iter()
        .find(|d| cx >= d.x && cx <= d.x + d.width && cy >= d.y && cy <= d.y + d.height)
        .or_else(|| displays.iter().find(|d| d.is_main))
        .or_else(|| displays.first());
    target.map(display_native_scale).unwrap_or((1.0, 1.0))
}

unsafe fn build_stream_config(
    pixel_w: u32,
    pixel_h: u32,
    single_window: bool,
    for_stream: bool,
) -> Option<OwnedObjcId> {
    let cls = get_class("SCStreamConfiguration");
    if cls.is_null() {
        return None;
    }
    let cfg = msg_id0(msg_id0(cls, get_sel("alloc")), get_sel("init"));
    if cfg.is_null() {
        return None;
    }
    msg_void_usize(cfg, get_sel("setWidth:"), pixel_w.max(1) as usize);
    msg_void_usize(cfg, get_sel("setHeight:"), pixel_h.max(1) as usize);
    msg_void_u32(cfg, get_sel("setPixelFormat:"), PIXEL_FORMAT_BGRA);
    msg_void_bool(cfg, get_sel("setShowsCursor:"), false);
    msg_void_bool(cfg, get_sel("setScalesToFit:"), true);

    let sel_preserve = get_sel("setPreservesAspectRatio:");
    if msg_bool_sel(cfg, get_sel("respondsToSelector:"), sel_preserve) {
        msg_void_bool(cfg, sel_preserve, true);
    }
    let sel_res = get_sel("setCaptureResolution:");
    if msg_bool_sel(cfg, get_sel("respondsToSelector:"), sel_res) {
        msg_void_isize(cfg, sel_res, SC_CAPTURE_RESOLUTION_BEST);
    }
    if single_window {
        let sel_shadow = get_sel("setIgnoreShadowsSingleWindow:");
        if msg_bool_sel(cfg, get_sel("respondsToSelector:"), sel_shadow) {
            msg_void_bool(cfg, sel_shadow, true);
        }
        let sel_clip = get_sel("setIgnoreGlobalClipSingleWindow:");
        if msg_bool_sel(cfg, get_sel("respondsToSelector:"), sel_clip) {
            msg_void_bool(cfg, sel_clip, true);
        }
    }
    if for_stream {
        msg_void_isize(cfg, get_sel("setQueueDepth:"), 2);
        msg_void_cmtime(
            cfg,
            get_sel("setMinimumFrameInterval:"),
            CMTime::from_fraction(1, 30),
        );
    }
    Some(OwnedObjcId(cfg))
}

unsafe fn find_sc_display(content: ObjcId, display_id: u32) -> Option<ObjcId> {
    let displays_arr = msg_id0(content, get_sel("displays"));
    if displays_arr.is_null() {
        return None;
    }
    let count = msg_usize0(displays_arr, get_sel("count"));
    let sel_at = get_sel("objectAtIndex:");
    let sel_id = get_sel("displayID");
    for i in 0..count {
        let d = msg_id_usize(displays_arr, sel_at, i);
        if !d.is_null() && msg_u32_0(d, sel_id) == display_id {
            return Some(d);
        }
    }
    None
}

unsafe fn find_sc_window(content: ObjcId, window_id: u64) -> Option<ObjcId> {
    let wins_arr = msg_id0(content, get_sel("windows"));
    if wins_arr.is_null() {
        return None;
    }
    let count = msg_usize0(wins_arr, get_sel("count"));
    let sel_at = get_sel("objectAtIndex:");
    let sel_id = get_sel("windowID");
    for i in 0..count {
        let w = msg_id_usize(wins_arr, sel_at, i);
        if !w.is_null() && u64::from(msg_u32_0(w, sel_id)) == window_id {
            return Some(w);
        }
    }
    None
}

/// Builds an `NSArray<SCWindow*>` containing every window in `content.windows` whose `windowID`
/// is in `blocked_window_ids` OR whose owning application matches `blocked_apps`.
/// Returns `(ns_array, excluded_window_ids)` so callers can verify completeness and fail closed.
unsafe fn build_excluded_sc_windows(
    content: ObjcId,
    blocked_window_ids: &[u64],
    blocked_apps: &[String],
) -> Option<(OwnedObjcId, HashSet<u64>)> {
    let arr_cls = get_class("NSMutableArray");
    if arr_cls.is_null() {
        return None;
    }
    let excluded = msg_id0(msg_id0(arr_cls, get_sel("alloc")), get_sel("init"));
    if excluded.is_null() {
        return None;
    }
    let excluded_guard = OwnedObjcId(excluded);
    let mut excluded_ids = HashSet::new();

    if blocked_window_ids.is_empty() && blocked_apps.is_empty() {
        return Some((excluded_guard, excluded_ids));
    }

    let blocked_set: HashSet<u64> = blocked_window_ids.iter().copied().collect();
    let blocked_cfg = ComputerUseConfig {
        enabled: true,
        allowed_apps: Vec::new(),
        blocked_apps: blocked_apps.to_vec(),
        ..ComputerUseConfig::default()
    };

    let wins_arr = msg_id0(content, get_sel("windows"));
    if wins_arr.is_null() {
        return Some((excluded_guard, excluded_ids));
    }
    let count = msg_usize0(wins_arr, get_sel("count"));
    let sel_at = get_sel("objectAtIndex:");
    let sel_wid = get_sel("windowID");
    let sel_owner = get_sel("owningApplication");
    let sel_bundle = get_sel("bundleIdentifier");
    let sel_name = get_sel("applicationName");
    let sel_add = get_sel("addObject:");

    for i in 0..count {
        let w = msg_id_usize(wins_arr, sel_at, i);
        if w.is_null() {
            continue;
        }
        let wid = u64::from(msg_u32_0(w, sel_wid));
        let mut is_blocked = blocked_set.contains(&wid);
        if !is_blocked && !blocked_apps.is_empty() {
            let owner = msg_id0(w, sel_owner);
            if !owner.is_null() {
                let bundle = nsstring_to_rust(msg_id0(owner, sel_bundle));
                let name = nsstring_to_rust(msg_id0(owner, sel_name));
                if enforce_app_policy(&blocked_cfg, name.as_deref(), bundle.as_deref()).is_err() {
                    is_blocked = true;
                }
            }
        }
        if is_blocked {
            msg_void_id(excluded_guard.0, sel_add, w);
            excluded_ids.insert(wid);
        }
    }
    Some((excluded_guard, excluded_ids))
}

unsafe fn build_display_filter(
    sc_display: ObjcId,
    excluded_windows: ObjcId,
) -> Option<OwnedObjcId> {
    let cls = get_class("SCContentFilter");
    if cls.is_null() {
        return None;
    }
    let filter = msg_id_id_id(
        msg_id0(cls, get_sel("alloc")),
        get_sel("initWithDisplay:excludingWindows:"),
        sc_display,
        excluded_windows,
    );
    if filter.is_null() {
        return None;
    }
    let sel_menu = get_sel("setIncludeMenuBar:");
    if msg_bool_sel(filter, get_sel("respondsToSelector:"), sel_menu) {
        msg_void_bool(filter, sel_menu, true);
    }
    Some(OwnedObjcId(filter))
}

// ============================================================================
// Warm lightweight SCStream frame cache for low-latency repeat captures
// ============================================================================

struct CachedBgraFrame {
    width: usize,
    height: usize,
    bytes_per_row: usize,
    pixels: Arc<Vec<u8>>,
    captured_at: Instant,
}

struct StreamSlot {
    latest: Mutex<Option<Arc<CachedBgraFrame>>>,
    cvar: Condvar,
}

impl StreamSlot {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            latest: Mutex::new(None),
            cvar: Condvar::new(),
        })
    }
}

/// Filters `blocked_window_ids` to windows whose bounds intersect `display`, plus any
/// blocked ID absent from `windows` (fail-closed) so blocked windows on other displays
/// never disable warm SCK streaming on an unrelated display.
pub(crate) fn filter_blocked_window_ids_for_display(
    display: &DisplayBounds,
    blocked_window_ids: &[u64],
    windows: &[WindowSummary],
) -> Vec<u64> {
    let mut out = Vec::new();
    let d_right = display.x + display.width;
    let d_bottom = display.y + display.height;
    for &wid in blocked_window_ids {
        let keep = match windows.iter().find(|w| w.id == wid) {
            Some(w) => {
                let w_right = w.x + w.width;
                let w_bottom = w.y + w.height;
                w.width > 0.0
                    && w.height > 0.0
                    && w.x < d_right
                    && w_right > display.x
                    && w.y < d_bottom
                    && w_bottom > display.y
            }
            // Fail-closed: keep unknown blocked IDs so we never skip exclusion on missing metadata.
            None => true,
        };
        if keep && !out.contains(&wid) {
            out.push(wid);
        }
    }
    out.sort_unstable();
    out
}

pub(crate) fn warm_stream_key_matches(
    a: (u32, u32, u32, &[u64]),
    b: (u32, u32, u32, &[u64]),
) -> bool {
    a.0 == b.0 && a.1 == b.1 && a.2 == b.2 && a.3 == b.3
}

pub(crate) fn record_and_check_warm_repeat(
    last: &mut Option<(u32, u32, u32, Vec<u64>, Instant)>,
    display_id: u32,
    pixel_w: u32,
    pixel_h: u32,
    excluded_window_ids: &[u64],
    now: Instant,
) -> bool {
    let is_repeat = last.as_ref().is_some_and(|(d, w, h, ex, ts)| {
        warm_stream_key_matches(
            (*d, *w, *h, ex.as_slice()),
            (display_id, pixel_w, pixel_h, excluded_window_ids),
        ) && now.saturating_duration_since(*ts) <= WARM_STREAM_REPEAT_WINDOW
    });
    *last = Some((
        display_id,
        pixel_w,
        pixel_h,
        excluded_window_ids.to_vec(),
        now,
    ));
    is_repeat
}

struct ActiveWarmStream {
    display_id: u32,
    pixel_w: u32,
    pixel_h: u32,
    excluded_window_ids: Vec<u64>,
    stream: OwnedObjcId,
    _delegate: OwnedObjcId,
    slot: Arc<StreamSlot>,
    last_used_at: Instant,
}

struct WarmStreamManager {
    active: Option<ActiveWarmStream>,
    last_single_display: Option<(u32, u32, u32, Vec<u64>, Instant)>,
    reaper_started: bool,
}

impl WarmStreamManager {
    const fn new() -> Self {
        Self {
            active: None,
            last_single_display: None,
            reaper_started: false,
        }
    }
}

static WARM_STREAM_MGR: Mutex<WarmStreamManager> = Mutex::new(WarmStreamManager::new());
static ACTIVE_STREAM_SLOT: Mutex<Option<Arc<StreamSlot>>> = Mutex::new(None);
static STREAM_OUTPUT_CLASS_REGISTERED: AtomicBool = AtomicBool::new(false);

extern "C" fn sc_stream_did_output_sample_buffer(
    _self: ObjcId,
    _cmd: ObjcSel,
    _stream: ObjcId,
    sample_buffer: CMSampleBufferRef,
    output_type: isize,
) {
    if output_type != SC_STREAM_OUTPUT_TYPE_SCREEN || sample_buffer.is_null() {
        return;
    }
    let _pool = AutoreleasePool::new();
    let syms = load_dynamic_symbols();
    let (
        Some(get_img),
        Some(lock),
        Some(unlock),
        Some(get_w),
        Some(get_h),
        Some(get_bpr),
        Some(get_base),
    ) = (
        syms.cm_sample_buffer_get_image_buffer,
        syms.cv_pixel_buffer_lock,
        syms.cv_pixel_buffer_unlock,
        syms.cv_pixel_buffer_get_width,
        syms.cv_pixel_buffer_get_height,
        syms.cv_pixel_buffer_get_bytes_per_row,
        syms.cv_pixel_buffer_get_base_address,
    )
    else {
        return;
    };

    // SAFETY: Dynamic CoreMedia/CoreVideo calls on callback-owned CMSampleBufferRef.
    unsafe {
        if let (Some(get_att), Some(status_key)) = (
            syms.cm_sample_buffer_get_attachments,
            syms.sc_frame_info_status_key,
        ) {
            let arr = get_att(sample_buffer, 0);
            if !arr.is_null() && CFArrayGetCount(arr) > 0 {
                let dict = CFArrayGetValueAtIndex(arr, 0) as CFDictionaryRef;
                if !dict.is_null() {
                    let status_num = CFDictionaryGetValue(dict, status_key) as ObjcId;
                    if !status_num.is_null() {
                        let status = msg_i64_0(status_num, get_sel("integerValue"));
                        if status != SC_FRAME_STATUS_COMPLETE {
                            return;
                        }
                    }
                }
            }
        }

        let pb = get_img(sample_buffer);
        if pb.is_null() {
            return;
        }
        if lock(pb, K_CV_PIXEL_BUFFER_LOCK_READ_ONLY) != 0 {
            return;
        }
        let w = get_w(pb);
        let h = get_h(pb);
        let bpr = get_bpr(pb);
        let base = get_base(pb);
        let frame = if w > 0 && h > 0 && bpr >= w * 4 && !base.is_null() {
            let total = bpr.saturating_mul(h);
            let pixels = std::slice::from_raw_parts(base, total).to_vec();
            Some((w, h, bpr, pixels))
        } else {
            None
        };
        let _ = unlock(pb, K_CV_PIXEL_BUFFER_LOCK_READ_ONLY);

        let Some((w, h, bpr, pixels)) = frame else {
            return;
        };
        let slot_opt = ACTIVE_STREAM_SLOT.lock().clone();
        if let Some(slot) = slot_opt {
            let cached = Arc::new(CachedBgraFrame {
                width: w,
                height: h,
                bytes_per_row: bpr,
                pixels: Arc::new(pixels),
                captured_at: Instant::now(),
            });
            *slot.latest.lock() = Some(cached);
            slot.cvar.notify_all();
        }
    }
}

unsafe fn register_stream_output_class() -> ObjcClass {
    let existing = get_class("BifrostSckStreamOutput");
    if !existing.is_null() {
        STREAM_OUTPUT_CLASS_REGISTERED.store(true, Ordering::SeqCst);
        return existing;
    }
    let super_cls = get_class("NSObject");
    if super_cls.is_null() {
        return std::ptr::null_mut();
    }
    let Ok(cls_name) = CString::new("BifrostSckStreamOutput") else {
        return std::ptr::null_mut();
    };
    let cls = objc_allocateClassPair(super_cls, cls_name.as_ptr(), 0);
    if cls.is_null() {
        return get_class("BifrostSckStreamOutput");
    }
    let Ok(sig) = CString::new("v@:@^vq") else {
        return std::ptr::null_mut();
    };
    let _ = class_addMethod(
        cls,
        get_sel("stream:didOutputSampleBuffer:ofType:"),
        sc_stream_did_output_sample_buffer as *const c_void,
        sig.as_ptr(),
    );
    objc_registerClassPair(cls);
    STREAM_OUTPUT_CLASS_REGISTERED.store(true, Ordering::SeqCst);
    cls
}

fn stream_sample_queue() -> DispatchQueue {
    static QUEUE: OnceLock<usize> = OnceLock::new();
    let ptr = *QUEUE.get_or_init(|| {
        let label = CString::new("com.bifrost.cua.sck.stream").expect("static label");
        // SAFETY: Creates a persistent serial GCD queue for SCStream frame callbacks.
        unsafe { dispatch_queue_create(label.as_ptr(), std::ptr::null()) as usize }
    });
    ptr as DispatchQueue
}

extern "C" fn release_arc_pixels(info: *mut c_void, _data: *const c_void, _size: usize) {
    if !info.is_null() {
        // SAFETY: Pointer was created via Arc::into_raw in bgra_frame_to_cgimage.
        unsafe {
            let _ = Arc::from_raw(info as *const Vec<u8>);
        }
    }
}

fn bgra_frame_to_cgimage(frame: &CachedBgraFrame) -> Option<OwnedCgImage> {
    if frame.width == 0
        || frame.height == 0
        || frame.pixels.len() < frame.bytes_per_row * frame.height
    {
        return None;
    }
    // SAFETY: Creates a zero-copy CGImage backed by Arc<Vec<u8>> released by CGDataProvider.
    unsafe {
        let cs = CGColorSpaceCreateDeviceRGB();
        if cs.is_null() {
            return None;
        }
        let cloned = Arc::clone(&frame.pixels);
        let data_ptr = cloned.as_ptr() as *const c_void;
        let data_len = cloned.len();
        let raw_arc = Arc::into_raw(cloned) as *mut c_void;
        let provider =
            CGDataProviderCreateWithData(raw_arc, data_ptr, data_len, Some(release_arc_pixels));
        if provider.is_null() {
            let _ = Arc::from_raw(raw_arc as *const Vec<u8>);
            CGColorSpaceRelease(cs);
            return None;
        }
        let img = CGImageCreate(
            frame.width,
            frame.height,
            8,
            32,
            frame.bytes_per_row,
            cs,
            K_CG_BITMAP_BYTE_ORDER_32_LITTLE | K_CG_IMAGE_ALPHA_PREMULTIPLIED_FIRST,
            provider,
            std::ptr::null(),
            true,
            0, // kCGRenderingIntentDefault
        );
        CGDataProviderRelease(provider);
        CGColorSpaceRelease(cs);
        (!img.is_null()).then_some(OwnedCgImage(img))
    }
}

fn stop_sc_stream_async(stream: OwnedObjcId) {
    let slot = AsyncSlot::<()>::new();
    let block = ObjCBlock {
        // SAFETY: External libclosure stack block isa symbol.
        isa: unsafe { &_NSConcreteStackBlock as *const *const c_void as *const c_void },
        flags: BLOCK_HAS_COPY_DISPOSE,
        reserved: 0,
        invoke: invoke_error_only as *const c_void,
        descriptor: &ERR_BLOCK_DESC,
        ctx: Arc::as_ptr(&slot),
    };
    // SAFETY: Valid retained SCStream instance; wait briefly for clean teardown.
    unsafe {
        msg_void_id(
            stream.0,
            get_sel("stopCaptureWithCompletionHandler:"),
            &block as *const _ as ObjcId,
        );
    }
    let _ = slot.wait_timeout(Duration::from_millis(500));
    drop(stream);
}

/// Immediately stops and clears any warm `SCStream` frame cache.
/// Called on blocked-window detection, screen lock, abort, overlay hide, or helper shutdown.
pub fn invalidate_warm_stream() {
    let old = {
        let mut mgr = WARM_STREAM_MGR.lock();
        mgr.last_single_display = None;
        *ACTIVE_STREAM_SLOT.lock() = None;
        mgr.active.take()
    };
    if let Some(active) = old {
        debug!(
            display_id = active.display_id,
            "stopping warm ScreenCaptureKit stream"
        );
        stop_sc_stream_async(active.stream);
    }
}

fn ensure_warm_stream_reaper() {
    let mut mgr = WARM_STREAM_MGR.lock();
    if mgr.reaper_started {
        return;
    }
    mgr.reaper_started = true;
    drop(mgr);
    let _ = std::thread::Builder::new()
        .name("bifrost-sck-stream-reaper".to_string())
        .spawn(|| loop {
            std::thread::sleep(Duration::from_secs(3));
            let stale = {
                let mut mgr = WARM_STREAM_MGR.lock();
                let should_stop = mgr.active.as_ref().is_some_and(|a| {
                    a.last_used_at.elapsed() >= WARM_STREAM_IDLE_TTL
                        || macos_objc::is_screen_locked()
                });
                if should_stop {
                    *ACTIVE_STREAM_SLOT.lock() = None;
                    mgr.active.take()
                } else {
                    None
                }
            };
            if let Some(active) = stale {
                debug!(
                    display_id = active.display_id,
                    "reaped idle/locked warm ScreenCaptureKit stream"
                );
                stop_sc_stream_async(active.stream);
            }
        });
}

fn start_sc_stream_for_filter(
    filter: ObjcId,
    config: ObjcId,
) -> std::result::Result<(OwnedObjcId, OwnedObjcId, Arc<StreamSlot>), String> {
    let stream_cls = get_class("SCStream");
    if stream_cls.is_null() {
        return Err("SCStream class unavailable".to_string());
    }
    // SAFETY: Creates SCStream, attaches BifrostSckStreamOutput delegate, and starts capture.
    unsafe {
        let out_cls = register_stream_output_class();
        if out_cls.is_null() {
            return Err("failed to register BifrostSckStreamOutput".to_string());
        }
        let delegate = msg_id0(msg_id0(out_cls, get_sel("alloc")), get_sel("init"));
        if delegate.is_null() {
            return Err("failed to allocate BifrostSckStreamOutput".to_string());
        }
        let delegate_guard = OwnedObjcId(delegate);

        let stream = msg_id_id_id_id(
            msg_id0(stream_cls, get_sel("alloc")),
            get_sel("initWithFilter:configuration:delegate:"),
            filter,
            config,
            std::ptr::null_mut(),
        );
        if stream.is_null() {
            return Err("SCStream initWithFilter returned nil".to_string());
        }
        let stream_guard = OwnedObjcId(stream);

        let slot = StreamSlot::new();
        *ACTIVE_STREAM_SLOT.lock() = Some(slot.clone());

        let mut ns_err: ObjcId = std::ptr::null_mut();
        let added = msg_bool_add_stream_output(
            stream_guard.0,
            get_sel("addStreamOutput:type:sampleHandlerQueue:error:"),
            delegate_guard.0,
            SC_STREAM_OUTPUT_TYPE_SCREEN,
            stream_sample_queue(),
            &mut ns_err,
        );
        if !added {
            *ACTIVE_STREAM_SLOT.lock() = None;
            return Err(nserror_to_string(ns_err));
        }

        let start_slot = AsyncSlot::<()>::new();
        let block = ObjCBlock {
            isa: &_NSConcreteStackBlock as *const *const c_void as *const c_void,
            flags: BLOCK_HAS_COPY_DISPOSE,
            reserved: 0,
            invoke: invoke_error_only as *const c_void,
            descriptor: &ERR_BLOCK_DESC,
            ctx: Arc::as_ptr(&start_slot),
        };
        msg_void_id(
            stream_guard.0,
            get_sel("startCaptureWithCompletionHandler:"),
            &block as *const _ as ObjcId,
        );
        if let Err(err) = start_slot.wait_timeout(SCK_CALLBACK_TIMEOUT) {
            *ACTIVE_STREAM_SLOT.lock() = None;
            return Err(err);
        }
        Ok((stream_guard, delegate_guard, slot))
    }
}

fn try_capture_from_warm_stream(
    display_id: u32,
    pixel_w: u32,
    pixel_h: u32,
    excluded_window_ids: &[u64],
    format: ScreenshotFormat,
) -> Option<SckCaptureBytes> {
    if macos_objc::is_screen_locked() {
        invalidate_warm_stream();
        return None;
    }

    let slot = {
        let mut mgr = WARM_STREAM_MGR.lock();
        let active = mgr.active.as_mut()?;
        if !warm_stream_key_matches(
            (
                active.display_id,
                active.pixel_w,
                active.pixel_h,
                active.excluded_window_ids.as_slice(),
            ),
            (display_id, pixel_w, pixel_h, excluded_window_ids),
        ) {
            return None;
        }
        active.last_used_at = Instant::now();
        active.slot.clone()
    };

    let frame = {
        let mut guard = slot.latest.lock();
        if guard.is_none() {
            let _ = slot.cvar.wait_for(&mut guard, Duration::from_millis(120));
        }
        guard
            .as_ref()
            .filter(|f| f.captured_at.elapsed() <= WARM_STREAM_MAX_FRAME_AGE)
            .cloned()
    }?;

    let cg_img = bgra_frame_to_cgimage(&frame)?;
    let bytes = encode_cgimage(cg_img.0, 0, format)?;
    Some(SckCaptureBytes {
        bytes,
        from_stream: true,
    })
}

fn maybe_warm_stream_after_repeat(
    display_id: u32,
    pixel_w: u32,
    pixel_h: u32,
    excluded_window_ids: Vec<u64>,
    blocked_apps: Vec<String>,
) {
    if cfg!(test) || !load_dynamic_symbols().caps.stream_available || macos_objc::is_screen_locked()
    {
        return;
    }
    let should_start = {
        let mut mgr = WARM_STREAM_MGR.lock();
        if let Some(ref active) = mgr.active {
            if warm_stream_key_matches(
                (
                    active.display_id,
                    active.pixel_w,
                    active.pixel_h,
                    active.excluded_window_ids.as_slice(),
                ),
                (display_id, pixel_w, pixel_h, excluded_window_ids.as_slice()),
            ) {
                return;
            }
        }
        record_and_check_warm_repeat(
            &mut mgr.last_single_display,
            display_id,
            pixel_w,
            pixel_h,
            &excluded_window_ids,
            Instant::now(),
        )
    };
    if !should_start {
        return;
    }
    ensure_warm_stream_reaper();
    let _ = std::thread::Builder::new()
        .name("bifrost-sck-stream-warmup".to_string())
        .spawn(move || {
            let _pool = AutoreleasePool::new();
            if macos_objc::is_screen_locked() {
                return;
            }
            let Ok(content) = fetch_shareable_content(false, true) else {
                return;
            };
            // SAFETY: Valid retained SCShareableContent.
            let started = unsafe {
                let Some(sc_disp) = find_sc_display(content.0, display_id) else {
                    return;
                };
                let Some((excluded_arr, found_excluded)) =
                    build_excluded_sc_windows(content.0, &excluded_window_ids, &blocked_apps)
                else {
                    return;
                };
                // Fail-closed: only warm an SCStream if every blocked window on this display
                // was confirmed excluded by SCContentFilter.
                if !find_unexcluded_blocked_window_ids(&excluded_window_ids, &found_excluded)
                    .is_empty()
                {
                    return;
                }
                let Some(filter) = build_display_filter(sc_disp, excluded_arr.0) else {
                    return;
                };
                let Some(cfg) = build_stream_config(pixel_w, pixel_h, false, true) else {
                    return;
                };
                start_sc_stream_for_filter(filter.0, cfg.0)
            };
            match started {
                Ok((stream, delegate, slot)) => {
                    let prev = {
                        let mut mgr = WARM_STREAM_MGR.lock();
                        if macos_objc::is_screen_locked() {
                            Some(ActiveWarmStream {
                                display_id,
                                pixel_w,
                                pixel_h,
                                excluded_window_ids,
                                stream,
                                _delegate: delegate,
                                slot,
                                last_used_at: Instant::now(),
                            })
                        } else {
                            mgr.active.replace(ActiveWarmStream {
                                display_id,
                                pixel_w,
                                pixel_h,
                                excluded_window_ids,
                                stream,
                                _delegate: delegate,
                                slot,
                                last_used_at: Instant::now(),
                            })
                        }
                    };
                    if let Some(old) = prev {
                        stop_sc_stream_async(old.stream);
                    }
                    debug!(
                        display_id,
                        pixel_w, pixel_h, "warmed ScreenCaptureKit stream cache"
                    );
                }
                Err(err) => {
                    debug!(display_id, error = %err, "warm ScreenCaptureKit stream setup skipped");
                }
            }
        });
}

fn capture_oneshot_via_stream(
    filter: ObjcId,
    config: ObjcId,
) -> std::result::Result<OwnedCgImage, String> {
    invalidate_warm_stream();
    let (stream, _delegate, slot) = start_sc_stream_for_filter(filter, config)?;
    let frame = {
        let mut guard = slot.latest.lock();
        if guard.is_none() {
            let _ = slot.cvar.wait_for(&mut guard, SCK_CALLBACK_TIMEOUT);
        }
        guard.take()
    };
    *ACTIVE_STREAM_SLOT.lock() = None;
    stop_sc_stream_async(stream);
    let frame =
        frame.ok_or_else(|| "SCStream did not produce a frame before timeout".to_string())?;
    bgra_frame_to_cgimage(&frame)
        .ok_or_else(|| "failed to build CGImage from SCStream frame".to_string())
}

// ============================================================================
// High-level capture entry points
// ============================================================================

fn capture_cgimage_for_display(
    display: &DisplayBounds,
    target_w: u32,
    target_h: u32,
    blocked_window_ids: &[u64],
    blocked_apps: &[String],
    windows: &[WindowSummary],
) -> Option<(OwnedCgImage, Vec<RedactionRect>)> {
    let disp_id = display.id;
    let caps = probe_sck_capabilities();
    if !caps.available {
        return None;
    }
    let _pool = AutoreleasePool::new();
    let content = match fetch_shareable_content(false, true) {
        Ok(c) => c,
        Err(err) => {
            debug!(error = %err, display_id = disp_id, "SCShareableContent failed");
            return None;
        }
    };

    // SAFETY: Valid retained SCShareableContent.
    let (filter, excluded_ids, config) = unsafe {
        let sc_disp = find_sc_display(content.0, display.id)?;
        let (excluded_arr, excluded_ids) =
            build_excluded_sc_windows(content.0, blocked_window_ids, blocked_apps)?;
        let filter = build_display_filter(sc_disp, excluded_arr.0)?;
        let cfg = build_stream_config(
            target_w,
            target_h,
            false,
            !caps.screenshot_manager_available,
        )?;
        (filter, excluded_ids, cfg)
    };

    // Fail-closed check: if any blocked_window_id was NOT found in SCShareableContent, verify we
    // have complete WindowSummary bounds to redact it in memory; otherwise abort SCK capture.
    let unexcluded = find_unexcluded_blocked_window_ids(blocked_window_ids, &excluded_ids);
    let fallback_redact_wins = if unexcluded.is_empty() {
        Vec::new()
    } else {
        collect_blocked_windows(&unexcluded, windows, display.width, display.height)?
    };

    let cg_img = if caps.screenshot_manager_available {
        match capture_image_with_screenshot_manager(filter.0, config.0) {
            Ok(img) => img,
            Err(err) => {
                debug!(error = %err, display_id = disp_id, "SCScreenshotManager display capture failed");
                return None;
            }
        }
    } else {
        match capture_oneshot_via_stream(filter.0, config.0) {
            Ok(img) => img,
            Err(err) => {
                debug!(error = %err, display_id = disp_id, "SCStream oneshot display capture failed");
                return None;
            }
        }
    };

    let rects = if fallback_redact_wins.is_empty() {
        Vec::new()
    } else {
        // SAFETY: Valid owned CGImageRef.
        let (img_w, img_h) = unsafe {
            (
                CGImageGetWidth(cg_img.0) as u32,
                CGImageGetHeight(cg_img.0) as u32,
            )
        };
        compute_redaction_rects(
            display.x,
            display.y,
            img_w as f64 / display.width.max(1.0),
            img_h as f64 / display.height.max(1.0),
            img_w,
            img_h,
            &fallback_redact_wins,
        )
    };
    Some((cg_img, rects))
}

/// Captures a single display via native ScreenCaptureKit (warm `SCStream` cache for repeat
/// unfiltered captures, or `SCScreenshotManager` with native `excludingWindows:` filtering).
pub(crate) fn try_sck_display_capture(
    display: &DisplayBounds,
    max_width: u32,
    blocked_window_ids: &[u64],
    blocked_apps: &[String],
    windows: &[WindowSummary],
    format: ScreenshotFormat,
) -> Option<SckCaptureBytes> {
    if macos_objc::is_screen_locked() {
        invalidate_warm_stream();
        return None;
    }
    let caps = probe_sck_capabilities();
    if !caps.available {
        return None;
    }

    let (sx, sy) = display_native_scale(display);
    let (target_w, target_h) =
        compute_sck_target_pixel_size(display.width, display.height, sx, sy, max_width);

    let display_blocked_ids =
        filter_blocked_window_ids_for_display(display, blocked_window_ids, windows);

    if let Some(hit) =
        try_capture_from_warm_stream(display.id, target_w, target_h, &display_blocked_ids, format)
    {
        return Some(hit);
    }

    let (cg_img, rects) = capture_cgimage_for_display(
        display,
        target_w,
        target_h,
        &display_blocked_ids,
        blocked_apps,
        windows,
    )?;

    let bytes = if rects.is_empty() {
        encode_cgimage(cg_img.0, max_width, format)?
    } else {
        redact_and_encode_cgimage(cg_img.0, &rects, max_width, format)?
    };

    if rects.is_empty() {
        maybe_warm_stream_after_repeat(
            display.id,
            target_w,
            target_h,
            display_blocked_ids,
            blocked_apps.to_vec(),
        );
    } else {
        invalidate_warm_stream();
    }

    Some(SckCaptureBytes {
        bytes,
        from_stream: false,
    })
}

/// Captures a single independent window via native ScreenCaptureKit
/// (`SCContentFilter(desktopIndependentWindow:)` + `ignoreShadowsSingleWindow: YES`).
pub(crate) fn try_sck_window_capture(
    window_id: u64,
    displays: &[DisplayBounds],
    windows: &[WindowSummary],
    max_width: u32,
    blocked_window_ids: &[u64],
    format: ScreenshotFormat,
) -> Option<SckCaptureBytes> {
    if blocked_window_ids.contains(&window_id) {
        return None;
    }
    if macos_objc::is_screen_locked() {
        invalidate_warm_stream();
        return None;
    }
    let caps = probe_sck_capabilities();
    if !caps.available {
        return None;
    }
    let _pool = AutoreleasePool::new();
    let content = match fetch_shareable_content(true, false) {
        Ok(c) => c,
        Err(err) => {
            debug!(error = %err, window_id, "SCShareableContent failed for window capture");
            return None;
        }
    };

    let win_meta = windows.iter().find(|w| w.id == window_id);
    let (logical_w, logical_h, sx, sy) = if let Some(w) = win_meta {
        let (sx, sy) = display_scale_for_window(displays, w);
        (w.width.max(1.0), w.height.max(1.0), sx, sy)
    } else {
        let main = displays
            .iter()
            .find(|d| d.is_main)
            .or_else(|| displays.first());
        let (sx, sy) = main.map(display_native_scale).unwrap_or((1.0, 1.0));
        (
            main.map(|d| d.width).unwrap_or(1440.0),
            main.map(|d| d.height).unwrap_or(900.0),
            sx,
            sy,
        )
    };
    let (target_w, target_h) =
        compute_sck_target_pixel_size(logical_w, logical_h, sx, sy, max_width);

    // SAFETY: Valid retained SCShareableContent.
    let (filter, config) = unsafe {
        let sc_win = find_sc_window(content.0, window_id)?;
        let filter_cls = get_class("SCContentFilter");
        if filter_cls.is_null() {
            return None;
        }
        let filter = msg_id_id(
            msg_id0(filter_cls, get_sel("alloc")),
            get_sel("initWithDesktopIndependentWindow:"),
            sc_win,
        );
        if filter.is_null() {
            return None;
        }
        let cfg =
            build_stream_config(target_w, target_h, true, !caps.screenshot_manager_available)?;
        (OwnedObjcId(filter), cfg)
    };

    let cg_img = if caps.screenshot_manager_available {
        match capture_image_with_screenshot_manager(filter.0, config.0) {
            Ok(img) => img,
            Err(err) => {
                debug!(error = %err, window_id, "SCScreenshotManager window capture failed");
                return None;
            }
        }
    } else {
        match capture_oneshot_via_stream(filter.0, config.0) {
            Ok(img) => img,
            Err(err) => {
                debug!(error = %err, window_id, "SCStream oneshot window capture failed");
                return None;
            }
        }
    };

    let bytes = encode_cgimage(cg_img.0, max_width, format)?;
    Some(SckCaptureBytes {
        bytes,
        from_stream: false,
    })
}

/// Captures all active displays via native ScreenCaptureKit and composites them onto a single
/// virtual desktop canvas preserving exact `union_display_bounds` coordinates and blocked-window
/// exclusion on every display.
pub(crate) fn try_sck_all_displays_capture(
    displays: &[DisplayBounds],
    union_rect: (f64, f64, f64, f64),
    max_width: u32,
    blocked_window_ids: &[u64],
    blocked_apps: &[String],
    windows: &[WindowSummary],
    format: ScreenshotFormat,
) -> Option<SckCaptureBytes> {
    if displays.len() <= 1 || !probe_sck_capabilities().available {
        return None;
    }
    if macos_objc::is_screen_locked() {
        invalidate_warm_stream();
        return None;
    }
    if !blocked_window_ids.is_empty() {
        invalidate_warm_stream();
    }
    let (ux, uy, uw, uh) = union_rect;
    let max_scale = displays
        .iter()
        .map(|d| {
            let (sx, sy) = display_native_scale(d);
            sx.max(sy)
        })
        .fold(1.0_f64, f64::max);
    let (canvas_w, canvas_h) =
        compute_sck_target_pixel_size(uw, uh, max_scale, max_scale, max_width);
    let eff_sx = canvas_w as f64 / uw.max(1.0);
    let eff_sy = canvas_h as f64 / uh.max(1.0);

    let ctx = create_rgba_bitmap_ctx(canvas_w as usize, canvas_h as usize)?;
    let mut composite_redaction_rects: Vec<RedactionRect> = Vec::new();

    for d in displays {
        let dw = (d.width * eff_sx).round().max(1.0) as u32;
        let dh = (d.height * eff_sy).round().max(1.0) as u32;
        let Some((img, rects)) =
            capture_cgimage_for_display(d, dw, dh, blocked_window_ids, blocked_apps, windows)
        else {
            // SAFETY: Release canvas context before failing closed / falling back.
            unsafe { CGContextRelease(ctx) };
            return None;
        };
        let draw_x = (d.x - ux) * eff_sx;
        let draw_y = canvas_h as f64 - ((d.y - uy) + d.height) * eff_sy;
        let draw_w = d.width * eff_sx;
        let draw_h = d.height * eff_sy;
        // SAFETY: Valid RGBA bitmap context and owned CGImageRef.
        unsafe {
            CGContextDrawImage(ctx, CGRect::new(draw_x, draw_y, draw_w, draw_h), img.0);
            if !rects.is_empty() {
                let (iw, ih) = (
                    CGImageGetWidth(img.0) as f64,
                    CGImageGetHeight(img.0) as f64,
                );
                if iw > 0.0 && ih > 0.0 {
                    let rx_scale = draw_w / iw;
                    let ry_scale = draw_h / ih;
                    for &(rx, ry, rw, rh) in &rects {
                        composite_redaction_rects.push((
                            draw_x + rx * rx_scale,
                            draw_y + ry * ry_scale,
                            rw * rx_scale,
                            rh * ry_scale,
                        ));
                    }
                }
            }
        }
    }

    // SAFETY: Extract final composited CGImage, apply any pending redactions, and release context.
    let encoded = unsafe {
        let composite = CGBitmapContextCreateImage(ctx);
        CGContextRelease(ctx);
        if composite.is_null() {
            return None;
        }
        let out = if composite_redaction_rects.is_empty() {
            encode_cgimage(composite, max_width, format)
        } else {
            redact_and_encode_cgimage(composite, &composite_redaction_rects, max_width, format)
        };
        CGImageRelease(composite);
        out
    }?;

    Some(SckCaptureBytes {
        bytes: encoded,
        from_stream: false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::computer::image_meta::read_image_dimensions;
    use crate::computer::macos_capture::{active_displays, list_on_screen_windows_checked};
    use crate::permissions::macos_has_screen_recording_permission;

    #[test]
    fn bgra_frame_to_cgimage_encodes_jpeg_and_png_and_rejects_invalid_buffers() {
        // Invalid empty / undersized frame returns None.
        let bad = CachedBgraFrame {
            width: 0,
            height: 0,
            bytes_per_row: 0,
            pixels: Arc::new(Vec::new()),
            captured_at: Instant::now(),
        };
        assert!(bgra_frame_to_cgimage(&bad).is_none());

        let short = CachedBgraFrame {
            width: 8,
            height: 8,
            bytes_per_row: 32,
            pixels: Arc::new(vec![0u8; 16]),
            captured_at: Instant::now(),
        };
        assert!(bgra_frame_to_cgimage(&short).is_none());

        // Valid 16x12 BGRA frame converts to CGImage and encodes cleanly to both JPEG and PNG.
        let (w, h) = (16usize, 12usize);
        let bpr = w * 4;
        let mut pixels = vec![0u8; bpr * h];
        for px in pixels.as_chunks_mut::<4>().0 {
            px[0] = 240; // B
            px[1] = 160; // G
            px[2] = 40; // R
            px[3] = 255; // A
        }
        let frame = CachedBgraFrame {
            width: w,
            height: h,
            bytes_per_row: bpr,
            pixels: Arc::new(pixels),
            captured_at: Instant::now(),
        };
        let cg_img = bgra_frame_to_cgimage(&frame).expect("valid CGImage from BGRA frame");
        let jpeg = encode_cgimage(cg_img.0, 0, ScreenshotFormat::Jpeg).expect("encode jpeg");
        let png = encode_cgimage(cg_img.0, 0, ScreenshotFormat::Png).expect("encode png");
        assert_eq!(read_image_dimensions(&jpeg), Some((16, 12)));
        assert_eq!(read_image_dimensions(&png), Some((16, 12)));
        assert!(png.starts_with(b"\x89PNG\r\n\x1a\n"));
    }

    #[test]
    fn sck_runtime_probe_stream_config_and_objc_block_shareable_content_work() {
        let caps = probe_sck_capabilities();
        assert_eq!(
            caps.available,
            caps.screenshot_manager_available || caps.stream_available
        );
        if !caps.available {
            return;
        }

        // Display native scale & stream config construction work cleanly without TCC.
        let displays = active_displays();
        if let Some(d) = displays.first() {
            let (sx, sy) = display_native_scale(d);
            assert!((1.0..=4.0).contains(&sx));
            assert!((1.0..=4.0).contains(&sy));
        }

        // SAFETY: SCStreamConfiguration & BifrostSckStreamOutput registration are pure ObjC setup.
        unsafe {
            assert!(build_stream_config(1280, 720, false, false).is_some());
            assert!(build_stream_config(800, 600, true, false).is_some());
            assert!(build_stream_config(1280, 720, false, true).is_some());
            let out_cls = register_stream_output_class();
            assert!(!out_cls.is_null());
        }

        // AsyncSlot timeout & completion semantics.
        // Display-scoped blocked-window filtering keeps intersecting & unknown IDs,
        // while excluding sensitive windows that live exclusively on another display.
        let disp1 = DisplayBounds {
            id: 1,
            index: 1,
            x: 0.0,
            y: 0.0,
            width: 1920.0,
            height: 1080.0,
            is_main: true,
        };
        let disp2 = DisplayBounds {
            id: 2,
            index: 2,
            x: 1920.0,
            y: 0.0,
            width: 1920.0,
            height: 1080.0,
            is_main: false,
        };
        let wins = vec![
            WindowSummary {
                id: 101,
                app: "Passwords".into(),
                bundle_id: Some("com.apple.Passwords".into()),
                pid: 10,
                title: "".into(),
                x: 100.0,
                y: 100.0,
                width: 400.0,
                height: 300.0,
                minimized: None,
                is_private_browser: None,
            },
            WindowSummary {
                id: 202,
                app: "1Password".into(),
                bundle_id: Some("com.1password.1password".into()),
                pid: 11,
                title: "".into(),
                x: 1850.0,
                y: 100.0,
                width: 200.0,
                height: 200.0,
                minimized: None,
                is_private_browser: None,
            },
        ];
        assert_eq!(
            filter_blocked_window_ids_for_display(&disp1, &[101, 202], &wins),
            vec![101, 202]
        );
        assert_eq!(
            filter_blocked_window_ids_for_display(&disp2, &[101], &wins),
            Vec::<u64>::new()
        );
        assert_eq!(
            filter_blocked_window_ids_for_display(&disp2, &[101, 202, 999], &wins),
            vec![202, 999]
        );

        assert!(warm_stream_key_matches(
            (1, 1920, 1080, &[101]),
            (1, 1920, 1080, &[101])
        ));
        assert!(!warm_stream_key_matches(
            (1, 1920, 1080, &[101]),
            (1, 1920, 1080, &[101, 202])
        ));
        let mut last_repeat = None;
        let t0 = Instant::now();
        assert!(!record_and_check_warm_repeat(
            &mut last_repeat,
            1,
            1920,
            1080,
            &[101],
            t0
        ));
        assert!(record_and_check_warm_repeat(
            &mut last_repeat,
            1,
            1920,
            1080,
            &[101],
            t0 + Duration::from_secs(1)
        ));
        assert!(!record_and_check_warm_repeat(
            &mut last_repeat,
            1,
            1920,
            1080,
            &[],
            t0 + Duration::from_secs(2)
        ));

        // Exercise display-scoped warm-stream lookup/miss on an unmatched display id safely.
        let fake_disp = DisplayBounds {
            id: u32::MAX,
            index: 99,
            x: 90_000.0,
            y: 90_000.0,
            width: 800.0,
            height: 600.0,
            is_main: false,
        };
        assert!(
            try_capture_from_warm_stream(u32::MAX, 800, 600, &[], ScreenshotFormat::Jpeg).is_none()
        );
        let _ =
            try_sck_display_capture(&fake_disp, 800, &[101], &[], &wins, ScreenshotFormat::Jpeg);

        let slot = AsyncSlot::<u32>::new();
        assert!(slot.wait_timeout(Duration::from_millis(5)).is_err());
        slot.complete(Ok(42));
        slot.complete(Ok(99)); // second completion is a no-op
        assert_eq!(slot.wait_timeout(Duration::from_millis(50)).unwrap(), 42);

        // When Screen Recording permission is granted, exercise the real ObjC Block ABI against
        // SCShareableContent and verify blocked-window exclusion matching.
        if macos_has_screen_recording_permission() {
            let content =
                fetch_shareable_content(false, false).expect("SCShareableContent via ObjC block");
            let windows = list_on_screen_windows_checked().unwrap_or_default();
            let sample_ids: Vec<u64> = windows.iter().take(2).map(|w| w.id).collect();
            let blocked_apps = vec![
                "1Password".to_string(),
                "Keychain Access".to_string(),
                "Passwords".to_string(),
                "com.apple.Passwords".to_string(),
            ];
            // SAFETY: Valid retained SCShareableContent from fetch_shareable_content.
            unsafe {
                let (excluded_arr, excluded_ids) =
                    build_excluded_sc_windows(content.0, &sample_ids, &blocked_apps)
                        .expect("build_excluded_sc_windows");
                let count = msg_usize0(excluded_arr.0, get_sel("count"));
                assert_eq!(count, excluded_ids.len());
                for id in &sample_ids {
                    if find_sc_window(content.0, *id).is_some() {
                        assert!(excluded_ids.contains(id));
                    }
                }
            }
        }
    }
}
