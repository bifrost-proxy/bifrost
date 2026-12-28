//! macOS Carbon Text Input Source (TIS) guard for Chinese Pinyin and other CJK IMEs.
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, OnceLock};
use std::time::{Duration, Instant};

use core_foundation::base::{CFRelease, CFType, CFTypeRef, TCFType};
use core_foundation::boolean::CFBoolean;
use core_foundation::string::CFString;
use parking_lot::{Condvar, Mutex};

use crate::computer::macos_capture;
use crate::keymap::KeyChord;

const ASCII_SWITCH_INITIAL_SETTLE: Duration = Duration::from_millis(10);
const ASCII_SWITCH_POLL_STEP: Duration = Duration::from_millis(5);
const ASCII_SWITCH_MAX_POLLS: usize = 8; // 10ms + 8*5ms = 50ms bounded confirmation
const IME_RESTORE_DEBOUNCE_WINDOW: Duration = Duration::from_millis(400);
const IME_IMMEDIATE_RESTORE_SETTLE: Duration = Duration::from_millis(15);

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct InputSourceInfo {
    pub(crate) id: Option<String>,
    pub(crate) source_type: Option<String>,
    pub(crate) ascii_capable: Option<bool>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ImeGuardOutcome {
    NotNeeded,
    SwitchedToAscii,
    ReusedAscii,
    ImeActiveSwitchFailed,
}

/// Returns `true` when the active macOS input source is a composing IME
/// (such as macOS Pinyin SCIM/TCIM, Sogou, Rime, WeType, Baidu, Japanese, or Korean).
pub(crate) fn is_ime_input_source(
    source_id: Option<&str>,
    source_type: Option<&str>,
    ascii_capable: Option<bool>,
) -> bool {
    if let Some(st) = source_type.map(str::trim).filter(|s| !s.is_empty()) {
        let lower = st.to_ascii_lowercase();
        if lower.contains("inputmethod") || lower.contains("inputmode") {
            return true;
        }
    }
    if let Some(id) = source_id.map(str::trim).filter(|s| !s.is_empty()) {
        let lower = id.to_ascii_lowercase();
        if lower.contains(".inputmethod.")
            || lower.contains("scim")
            || lower.contains("tcim")
            || lower.contains("pinyin")
            || lower.contains("shuangpin")
            || lower.contains("wubi")
            || lower.contains("sogou")
            || lower.contains("rime")
            || lower.contains("squirrel")
            || lower.contains("wetype")
            || lower.contains("baiduim")
            || lower.contains("kotoeri")
            || lower.contains("cangjie")
            || lower.contains("zhuyin")
            || lower.contains("korean")
        {
            return true;
        }
    }
    ascii_capable == Some(false)
}

/// Guards IME only when `press_key` sends a bare printable ASCII character key
/// without Cmd/Ctrl/Alt modifiers (the only case a Chinese Pinyin IME intercepts into
/// preedit composition). Navigation keys, function keys, Enter/Tab/Esc/Backspace/Space,
/// and Cmd/Ctrl/Alt shortcuts never switch the user's input source.
pub(crate) fn should_guard_ime_for_key_chord(chord: &KeyChord) -> bool {
    let m = chord.modifiers;
    if m.meta || m.ctrl || m.alt {
        return false;
    }
    let bytes = chord.dom_key.as_bytes();
    bytes.len() == 1 && bytes[0].is_ascii_graphic()
}

/// Bounded read-back confirmation after selecting an ASCII-capable input source so
/// asynchronous IMK servers (e.g. Sogou Pinyin) have actually deactivated before
/// synthetic key events are posted.
fn wait_for_ascii_effective(
    mut read_current_info: impl FnMut() -> Option<InputSourceInfo>,
    mut sleep: impl FnMut(Duration),
) -> bool {
    sleep(ASCII_SWITCH_INITIAL_SETTLE);
    for step in 0..=ASCII_SWITCH_MAX_POLLS {
        if let Some(info) = read_current_info() {
            if !is_ime_input_source(
                info.id.as_deref(),
                info.source_type.as_deref(),
                info.ascii_capable,
            ) {
                return true;
            }
        }
        if step < ASCII_SWITCH_MAX_POLLS {
            sleep(ASCII_SWITCH_POLL_STEP);
        }
    }
    false
}

/// Switches to an ASCII-capable input source and returns the owned original source handle,
/// guaranteeing refcount cleanup on every branch.
fn switch_to_ascii_handle_with_ops<H: Copy>(
    copy_current: impl FnOnce() -> Option<H>,
    copy_ascii: impl FnOnce() -> Option<H>,
    mut select: impl FnMut(H) -> i32,
    mut release: impl FnMut(H),
    read_current_info: impl FnMut() -> Option<InputSourceInfo>,
    sleep: impl FnMut(Duration),
) -> Option<H> {
    let current = copy_current()?;
    let Some(ascii) = copy_ascii() else {
        release(current);
        return None;
    };
    let rc = select(ascii);
    release(ascii);
    if rc != 0 {
        release(current);
        return None;
    }
    let _ = wait_for_ascii_effective(read_current_info, sleep);
    Some(current)
}

/// Re-selects an ASCII-capable input source without disturbing an already-saved original handle.
fn reselect_ascii_with_ops<H: Copy>(
    copy_ascii: impl FnOnce() -> Option<H>,
    mut select: impl FnMut(H) -> i32,
    mut release: impl FnMut(H),
    read_current_info: impl FnMut() -> Option<InputSourceInfo>,
    sleep: impl FnMut(Duration),
) -> bool {
    let Some(ascii) = copy_ascii() else {
        return false;
    };
    let rc = select(ascii);
    release(ascii);
    if rc != 0 {
        return false;
    }
    let _ = wait_for_ascii_effective(read_current_info, sleep);
    true
}

pub(crate) trait ImeOps<H: Copy>: Send + 'static {
    fn read_current_info(&self) -> Option<InputSourceInfo>;
    fn copy_current(&self) -> Option<H>;
    fn copy_ascii(&self) -> Option<H>;
    fn select(&self, handle: H) -> i32;
    fn release(&self, handle: H);
    fn sleep(&self, duration: Duration);
}

struct ImeDebounceState<H: Copy, O: ImeOps<H>> {
    ops: O,
    debounce_window: Duration,
    saved_source: Option<H>,
    active_guards: usize,
    restore_deadline: Option<Instant>,
    restore_immediately_on_release: bool,
    shutdown: bool,
}

impl<H: Copy, O: ImeOps<H>> ImeDebounceState<H, O> {
    fn new(ops: O, debounce_window: Duration) -> Self {
        Self {
            ops,
            debounce_window,
            saved_source: None,
            active_guards: 0,
            restore_deadline: None,
            restore_immediately_on_release: false,
            shutdown: false,
        }
    }

    fn is_current_ime(&self) -> bool {
        self.ops.read_current_info().as_ref().is_some_and(|i| {
            is_ime_input_source(i.id.as_deref(), i.source_type.as_deref(), i.ascii_capable)
        })
    }

    fn acquire(&mut self) -> ImeGuardOutcome {
        if self.saved_source.is_some() {
            if self.is_current_ime() {
                let ok = reselect_ascii_with_ops(
                    || self.ops.copy_ascii(),
                    |h| self.ops.select(h),
                    |h| self.ops.release(h),
                    || self.ops.read_current_info(),
                    |d| self.ops.sleep(d),
                );
                if !ok {
                    return ImeGuardOutcome::ImeActiveSwitchFailed;
                }
            }
            self.active_guards += 1;
            self.restore_deadline = None;
            self.restore_immediately_on_release = false;
            return ImeGuardOutcome::ReusedAscii;
        }

        if !self.is_current_ime() {
            return ImeGuardOutcome::NotNeeded;
        }

        let switched = switch_to_ascii_handle_with_ops(
            || self.ops.copy_current(),
            || self.ops.copy_ascii(),
            |h| self.ops.select(h),
            |h| self.ops.release(h),
            || self.ops.read_current_info(),
            |d| self.ops.sleep(d),
        );
        match switched {
            Some(saved) => {
                self.saved_source = Some(saved);
                self.active_guards = 1;
                self.restore_deadline = None;
                self.restore_immediately_on_release = false;
                ImeGuardOutcome::SwitchedToAscii
            }
            None => ImeGuardOutcome::ImeActiveSwitchFailed,
        }
    }

    fn restore_saved_locked(&mut self) -> bool {
        let Some(saved) = self.saved_source.take() else {
            return false;
        };
        self.restore_deadline = None;
        let _ = self.ops.select(saved);
        self.ops.release(saved);
        true
    }

    /// Releases one active guard and schedules debounced restore when the last guard exits.
    /// Returns `true` when a delayed restore deadline was armed.
    fn release_guard(&mut self, now: Instant) -> bool {
        self.active_guards = self.active_guards.saturating_sub(1);
        if self.active_guards == 0 && self.saved_source.is_some() {
            if self.restore_immediately_on_release {
                self.restore_immediately_on_release = false;
                self.ops.sleep(IME_IMMEDIATE_RESTORE_SETTLE);
                self.restore_saved_locked();
                return false;
            }
            self.restore_deadline = Some(now + self.debounce_window);
            return true;
        }
        false
    }

    fn restore_due(&mut self, now: Instant) -> bool {
        if self.active_guards == 0
            && self.saved_source.is_some()
            && self.restore_deadline.is_some_and(|d| now >= d)
        {
            return self.restore_saved_locked();
        }
        false
    }

    fn restore_now(&mut self) -> bool {
        if self.saved_source.is_none() {
            return false;
        }
        if self.active_guards > 0 {
            self.restore_immediately_on_release = true;
            self.restore_deadline = None;
            return false;
        }
        self.restore_immediately_on_release = false;
        self.restore_saved_locked()
    }
}

impl<H: Copy, O: ImeOps<H>> Drop for ImeDebounceState<H, O> {
    fn drop(&mut self) {
        let _ = self.restore_saved_locked();
    }
}

/// Thread-safe debounced IME controller that keeps the ASCII layout active across a rapid
/// burst of `press_key` events and restores the original IME once input goes idle (or
/// immediately on `restore_now` / abort).
pub(crate) struct DebouncedImeController<H: Copy + Send + 'static, O: ImeOps<H>> {
    inner: Arc<(Mutex<ImeDebounceState<H, O>>, Condvar)>,
    worker_started: AtomicBool,
}

impl<H: Copy + Send + 'static, O: ImeOps<H>> DebouncedImeController<H, O> {
    pub(crate) fn new(ops: O, debounce_window: Duration) -> Arc<Self> {
        Arc::new(Self {
            inner: Arc::new((
                Mutex::new(ImeDebounceState::new(ops, debounce_window)),
                Condvar::new(),
            )),
            worker_started: AtomicBool::new(false),
        })
    }

    fn ensure_worker_thread(&self) -> bool {
        if self
            .worker_started
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return true;
        }
        let inner = Arc::clone(&self.inner);
        let spawn = std::thread::Builder::new()
            .name("bifrost-ime-restore".to_string())
            .spawn(move || {
                let (lock, cv) = &*inner;
                let mut state = lock.lock();
                loop {
                    if state.shutdown {
                        let _ = state.restore_saved_locked();
                        break;
                    }
                    if state.active_guards == 0 && state.saved_source.is_some() {
                        if let Some(deadline) = state.restore_deadline {
                            if state.restore_due(Instant::now()) {
                                continue;
                            }
                            let _ = cv.wait_until(&mut state, deadline);
                            continue;
                        }
                    }
                    cv.wait(&mut state);
                }
            });
        if spawn.is_err() {
            self.worker_started.store(false, Ordering::SeqCst);
            return false;
        }
        true
    }

    pub(crate) fn acquire_guard(self: &Arc<Self>) -> AsciiInputGuard {
        self.acquire_guard_with_worker(|| self.ensure_worker_thread())
    }

    fn acquire_guard_with_worker(
        self: &Arc<Self>,
        start_worker: impl FnOnce() -> bool,
    ) -> AsciiInputGuard {
        let outcome = self.inner.0.lock().acquire();
        if matches!(
            outcome,
            ImeGuardOutcome::SwitchedToAscii | ImeGuardOutcome::ReusedAscii
        ) {
            let has_worker = start_worker();
            let inner = Arc::clone(&self.inner);
            let restore: Box<dyn FnOnce() + Send> = Box::new(move || {
                let (lock, cv) = &*inner;
                let mut state = lock.lock();
                if !has_worker {
                    state.restore_immediately_on_release = true;
                }
                if state.release_guard(Instant::now()) {
                    cv.notify_one();
                }
            });
            return AsciiInputGuard {
                #[cfg(test)]
                outcome,
                restore: Some(restore),
            };
        }
        AsciiInputGuard {
            #[cfg(test)]
            outcome,
            restore: None,
        }
    }

    pub(crate) fn restore_now(&self) -> bool {
        let (lock, cv) = &*self.inner;
        let restored = lock.lock().restore_now();
        cv.notify_one();
        restored
    }

    #[cfg(test)]
    pub(crate) fn shutdown(&self) {
        let (lock, cv) = &*self.inner;
        let mut state = lock.lock();
        state.shutdown = true;
        let _ = state.restore_saved_locked();
        cv.notify_all();
    }
}

#[link(name = "Carbon", kind = "framework")]
extern "C" {
    static kTISPropertyInputSourceID: CFTypeRef;
    static kTISPropertyInputSourceType: CFTypeRef;
    static kTISPropertyInputSourceIsASCIICapable: CFTypeRef;
    fn TISCopyCurrentKeyboardInputSource() -> CFTypeRef;
    fn TISCopyCurrentASCIICapableKeyboardInputSource() -> CFTypeRef;
    fn TISGetInputSourceProperty(input_source: CFTypeRef, property_key: CFTypeRef)
        -> *const c_void;
    fn TISSelectInputSource(input_source: CFTypeRef) -> i32;
}

extern "C" {
    fn pthread_main_np() -> std::ffi::c_int;
    static _dispatch_main_q: c_void;
    fn dispatch_async_f(
        queue: *const c_void,
        context: *mut c_void,
        work: extern "C" fn(*mut c_void),
    );
}

fn dispatch_with_guard<T: Send + 'static>(
    is_main: bool,
    in_helper: bool,
    timeout: Duration,
    enqueue: impl FnOnce(Box<dyn FnOnce() + Send>),
    f: impl FnOnce() -> T + Send + 'static,
) -> Option<T> {
    if is_main {
        return Some(f());
    }
    if !in_helper {
        return None;
    }
    let (tx, rx) = mpsc::sync_channel(1);
    enqueue(Box::new(move || {
        let _ = tx.send(f());
    }));
    rx.recv_timeout(timeout).ok()
}

fn run_on_main_thread_bounded<T: Send + 'static>(
    f: impl FnOnce() -> T + Send + 'static,
) -> Option<T> {
    extern "C" fn trampoline(ctx: *mut c_void) {
        // SAFETY: Pointer came from Box::into_raw below and is consumed once.
        unsafe { Box::from_raw(ctx as *mut Box<dyn FnOnce() + Send>)() };
    }
    dispatch_with_guard(
        // SAFETY: Standard Darwin pthread_main_np query.
        unsafe { pthread_main_np() != 0 },
        macos_capture::is_running_in_cua_helper(),
        Duration::from_millis(250),
        |job| unsafe {
            let boxed: Box<Box<dyn FnOnce() + Send>> = Box::new(job);
            dispatch_async_f(
                std::ptr::addr_of!(_dispatch_main_q),
                Box::into_raw(boxed).cast(),
                trampoline,
            );
        },
        f,
    )
}

fn decode_tis_properties(
    read_prop: impl Fn(CFTypeRef) -> Option<CFType>,
    id_key: CFTypeRef,
    type_key: CFTypeRef,
    ascii_key: CFTypeRef,
) -> InputSourceInfo {
    InputSourceInfo {
        id: read_prop(id_key)
            .and_then(|v| v.downcast::<CFString>())
            .map(|s| s.to_string()),
        source_type: read_prop(type_key)
            .and_then(|v| v.downcast::<CFString>())
            .map(|s| s.to_string()),
        ascii_capable: read_prop(ascii_key)
            .and_then(|v| v.downcast::<CFBoolean>())
            .map(bool::from),
    }
}

/// Safely queries the active macOS keyboard input source on the main thread when available.
pub(crate) fn current_input_source_info() -> Option<InputSourceInfo> {
    run_on_main_thread_bounded(|| unsafe {
        let current = TISCopyCurrentKeyboardInputSource();
        if current.is_null() {
            return None;
        }
        let info = decode_tis_properties(
            |key| {
                let raw = TISGetInputSourceProperty(current, key);
                (!raw.is_null()).then(|| CFType::wrap_under_get_rule(raw as CFTypeRef))
            },
            kTISPropertyInputSourceID,
            kTISPropertyInputSourceType,
            kTISPropertyInputSourceIsASCIICapable,
        );
        CFRelease(current);
        Some(info)
    })
    .flatten()
}

struct CarbonImeOps;

impl CarbonImeOps {
    fn copy_ref(f: unsafe extern "C" fn() -> CFTypeRef) -> Option<usize> {
        run_on_main_thread_bounded(move || unsafe {
            let p = f();
            (!p.is_null()).then_some(p as usize)
        })
        .flatten()
    }
}

impl ImeOps<usize> for CarbonImeOps {
    fn read_current_info(&self) -> Option<InputSourceInfo> {
        current_input_source_info()
    }
    fn copy_current(&self) -> Option<usize> {
        Self::copy_ref(TISCopyCurrentKeyboardInputSource)
    }
    fn copy_ascii(&self) -> Option<usize> {
        Self::copy_ref(TISCopyCurrentASCIICapableKeyboardInputSource)
    }
    fn select(&self, handle: usize) -> i32 {
        run_on_main_thread_bounded(move || unsafe { TISSelectInputSource(handle as CFTypeRef) })
            .unwrap_or(-1)
    }
    fn release(&self, handle: usize) {
        let _ = run_on_main_thread_bounded(move || unsafe { CFRelease(handle as CFTypeRef) });
    }
    fn sleep(&self, duration: Duration) {
        std::thread::sleep(duration);
    }
}

static GLOBAL_IME_CONTROLLER: OnceLock<Arc<DebouncedImeController<usize, CarbonImeOps>>> =
    OnceLock::new();

/// Immediately restores any debounced original macOS IME (for example on abort or takeover end).
pub(crate) fn restore_pending_ime_now() {
    if let Some(ctrl) = GLOBAL_IME_CONTROLLER.get() {
        let _ = ctrl.restore_now();
    }
}

/// RAII guard that temporarily switches an active CJK IME to an ASCII-capable layout
/// for synthetic `CGEvent` key injection and schedules debounced restore on drop.
pub(crate) struct AsciiInputGuard {
    #[cfg(test)]
    outcome: ImeGuardOutcome,
    restore: Option<Box<dyn FnOnce() + Send>>,
}

impl AsciiInputGuard {
    #[cfg(test)]
    pub(crate) fn with_hooks(
        info: Option<InputSourceInfo>,
        switch_to_ascii: impl FnOnce() -> Option<Box<dyn FnOnce() + Send>>,
    ) -> Self {
        let is_ime = info.as_ref().is_some_and(|i| {
            is_ime_input_source(i.id.as_deref(), i.source_type.as_deref(), i.ascii_capable)
        });
        if !is_ime {
            return Self {
                outcome: ImeGuardOutcome::NotNeeded,
                restore: None,
            };
        }
        match switch_to_ascii() {
            Some(restore) => Self {
                outcome: ImeGuardOutcome::SwitchedToAscii,
                restore: Some(restore),
            },
            None => Self {
                outcome: ImeGuardOutcome::ImeActiveSwitchFailed,
                restore: None,
            },
        }
    }

    pub(crate) fn acquire() -> Self {
        if cfg!(test) {
            return Self {
                #[cfg(test)]
                outcome: ImeGuardOutcome::NotNeeded,
                restore: None,
            };
        }
        let ctrl = GLOBAL_IME_CONTROLLER
            .get_or_init(|| DebouncedImeController::new(CarbonImeOps, IME_RESTORE_DEBOUNCE_WINDOW));
        ctrl.acquire_guard()
    }

    #[cfg(test)]
    pub(crate) fn outcome(&self) -> ImeGuardOutcome {
        self.outcome
    }
}

impl Drop for AsciiInputGuard {
    fn drop(&mut self) {
        if let Some(restore) = self.restore.take() {
            restore();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;
    use std::sync::atomic::AtomicUsize;

    fn sogou_info() -> InputSourceInfo {
        InputSourceInfo {
            id: Some("com.sogou.inputmethod.sogou.pinyin".into()),
            source_type: Some("TISTypeKeyboardInputMethod".into()),
            ascii_capable: Some(true),
        }
    }

    fn abc_info() -> InputSourceInfo {
        InputSourceInfo {
            id: Some("com.apple.keylayout.ABC".into()),
            source_type: Some("TISTypeKeyboardLayout".into()),
            ascii_capable: Some(true),
        }
    }

    #[derive(Clone)]
    struct MockImeOps {
        inner: Arc<Mutex<MockImeInner>>,
    }

    struct MockImeInner {
        current_is_ime: bool,
        async_switch_polls: usize,
        pending_switch_polls: usize,
        next_handle: usize,
        live_handles: usize,
        copy_current_none: bool,
        copy_ascii_none: bool,
        select_rc: i32,
        events: Vec<String>,
        queued_infos: VecDeque<Option<InputSourceInfo>>,
    }

    impl MockImeOps {
        fn new(initial_ime: bool) -> Self {
            Self {
                inner: Arc::new(Mutex::new(MockImeInner {
                    current_is_ime: initial_ime,
                    async_switch_polls: 0,
                    pending_switch_polls: 0,
                    next_handle: 100,
                    live_handles: 0,
                    copy_current_none: false,
                    copy_ascii_none: false,
                    select_rc: 0,
                    events: Vec::new(),
                    queued_infos: VecDeque::new(),
                })),
            }
        }

        fn events(&self) -> Vec<String> {
            self.inner.lock().events.clone()
        }

        fn live_handles(&self) -> usize {
            self.inner.lock().live_handles
        }
    }

    impl ImeOps<usize> for MockImeOps {
        fn read_current_info(&self) -> Option<InputSourceInfo> {
            let mut st = self.inner.lock();
            if let Some(next) = st.queued_infos.pop_front() {
                return next;
            }
            if st.pending_switch_polls > 0 {
                st.pending_switch_polls -= 1;
                if st.pending_switch_polls == 0 {
                    st.current_is_ime = false;
                }
            }
            Some(if st.current_is_ime {
                sogou_info()
            } else {
                abc_info()
            })
        }

        fn copy_current(&self) -> Option<usize> {
            let mut st = self.inner.lock();
            if st.copy_current_none {
                return None;
            }
            st.next_handle += 1;
            let h = st.next_handle;
            st.live_handles += 1;
            st.events.push(format!("copy_current:{h}"));
            Some(h)
        }

        fn copy_ascii(&self) -> Option<usize> {
            let mut st = self.inner.lock();
            if st.copy_ascii_none {
                return None;
            }
            st.next_handle += 1;
            let h = st.next_handle;
            st.live_handles += 1;
            st.events.push(format!("copy_ascii:{h}"));
            Some(h)
        }

        fn select(&self, handle: usize) -> i32 {
            let mut st = self.inner.lock();
            st.events.push(format!("select:{handle}"));
            if st.select_rc != 0 {
                return st.select_rc;
            }
            if handle.is_multiple_of(2) {
                if st.async_switch_polls > 0 {
                    st.pending_switch_polls = st.async_switch_polls;
                } else {
                    st.current_is_ime = false;
                }
            } else {
                st.current_is_ime = true;
            }
            0
        }

        fn release(&self, handle: usize) {
            let mut st = self.inner.lock();
            st.live_handles = st.live_handles.saturating_sub(1);
            st.events.push(format!("release:{handle}"));
        }

        fn sleep(&self, duration: Duration) {
            self.inner
                .lock()
                .events
                .push(format!("sleep:{}", duration.as_millis()));
        }
    }

    #[test]
    fn detects_chinese_and_cjk_imes_while_allowing_ascii_layouts() {
        for (id, ty, ascii) in [
            (
                Some("com.apple.inputmethod.SCIM.ITABC"),
                Some("TISTypeKeyboardInputMethodModeEnabled"),
                Some(false),
            ),
            (
                Some("com.apple.inputmethod.TCIM.Pinyin"),
                Some("TISTypeKeyboardInputMethod"),
                Some(false),
            ),
            (
                Some("com.sogou.inputmethod.sogou.pinyin"),
                Some("TISTypeKeyboardInputMethod"),
                Some(true),
            ),
            (
                Some("im.rime.inputmethod.Squirrel.Hans"),
                Some("TISTypeKeyboardInputMethod"),
                Some(true),
            ),
            (
                Some("com.tencent.inputmethod.wetype.pinyin"),
                None,
                Some(true),
            ),
            (Some("custom.nonascii"), None, Some(false)),
        ] {
            assert!(
                is_ime_input_source(id, ty, ascii),
                "expected IME detection for {id:?}/{ty:?}"
            );
        }

        for (id, ty, ascii) in [
            (
                Some("com.apple.keylayout.ABC"),
                Some("TISTypeKeyboardLayout"),
                Some(true),
            ),
            (
                Some("com.apple.keylayout.US"),
                Some("TISTypeKeyboardLayout"),
                Some(true),
            ),
            (None, None, Some(true)),
        ] {
            assert!(
                !is_ime_input_source(id, ty, ascii),
                "expected non-IME layout for {id:?}"
            );
        }
    }

    #[test]
    fn switch_to_ascii_confirms_readback_and_cleans_refcounts_on_all_paths() {
        // 1. Async IMK takes 3 read-back polls before confirming ASCII.
        let events = Arc::new(Mutex::new(Vec::<String>::new()));
        let polls = Arc::new(AtomicUsize::new(0));
        let ev_sel = events.clone();
        let ev_rel = events.clone();
        let ev_slp = events.clone();
        let polls_read = polls.clone();
        let saved = switch_to_ascii_handle_with_ops(
            || Some(1usize),
            || Some(2usize),
            move |h| {
                ev_sel.lock().push(format!("select:{h}"));
                0
            },
            move |h| ev_rel.lock().push(format!("release:{h}")),
            move || {
                let n = polls_read.fetch_add(1, Ordering::SeqCst);
                if n < 2 {
                    Some(sogou_info())
                } else {
                    Some(abc_info())
                }
            },
            move |d| ev_slp.lock().push(format!("sleep:{}", d.as_millis())),
        )
        .expect("switch should succeed");
        assert_eq!(saved, 1usize);
        assert_eq!(
            *events.lock(),
            vec!["select:2", "release:2", "sleep:10", "sleep:5", "sleep:5"]
        );

        // 2. Bounded ceiling when IMK never reports non-IME (10ms + 8*5ms = 50ms).
        let mut total_ms = 0u128;
        assert!(!wait_for_ascii_effective(
            || Some(sogou_info()),
            |d| total_ms += d.as_millis(),
        ));
        assert_eq!(total_ms, 50);

        // 3. Missing current source returns None without touching anything.
        assert!(switch_to_ascii_handle_with_ops(
            || None::<usize>,
            || Some(2),
            |_| 0,
            |_| {},
            || Some(abc_info()),
            |_| {},
        )
        .is_none());

        // 4. Missing ASCII source releases current source cleanly.
        let rel_missing = Arc::new(Mutex::new(Vec::new()));
        let rm = rel_missing.clone();
        assert!(switch_to_ascii_handle_with_ops(
            || Some(10usize),
            || None,
            |_| 0,
            move |h| rm.lock().push(h),
            || Some(abc_info()),
            |_| {},
        )
        .is_none());
        assert_eq!(*rel_missing.lock(), vec![10]);

        // 5. Select failure releases both ASCII and current sources cleanly.
        let rel_fail = Arc::new(Mutex::new(Vec::new()));
        let rf = rel_fail.clone();
        assert!(switch_to_ascii_handle_with_ops(
            || Some(11usize),
            || Some(22usize),
            |_| -50,
            move |h| rf.lock().push(h),
            || Some(abc_info()),
            |_| {},
        )
        .is_none());
        assert_eq!(*rel_fail.lock(), vec![22, 11]);

        // 6. reselect_ascii handles missing handle and select error without leaking.
        assert!(!reselect_ascii_with_ops(
            || None::<usize>,
            |_| 0,
            |_| {},
            || Some(abc_info()),
            |_| {},
        ));
        let rel_resel = Arc::new(Mutex::new(Vec::new()));
        let rr = rel_resel.clone();
        assert!(!reselect_ascii_with_ops(
            || Some(33usize),
            |_| -1,
            move |h| rr.lock().push(h),
            || Some(abc_info()),
            |_| {},
        ));
        assert_eq!(*rel_resel.lock(), vec![33]);
    }

    #[test]
    fn debounce_state_machine_merges_burst_and_restores_on_timeout_abort_and_drop() {
        let ops = MockImeOps::new(true);
        let t0 = Instant::now();
        let mut st = ImeDebounceState::new(ops.clone(), Duration::from_millis(400));

        // Burst of 5 rapid keys at 150ms spacing: switches to ASCII ONCE and reuses 4 times!
        assert_eq!(st.acquire(), ImeGuardOutcome::SwitchedToAscii);
        assert!(st.release_guard(t0));
        for i in 1..=4 {
            let ti = t0 + Duration::from_millis(150 * i);
            assert!(!st.restore_due(ti));
            assert_eq!(st.acquire(), ImeGuardOutcome::ReusedAscii);
            assert!(st.release_guard(ti));
        }
        // Only ONE switch to ASCII happened across all 5 keys; saved handle still held.
        let select_count = ops
            .events()
            .iter()
            .filter(|e| e.starts_with("select:"))
            .count();
        assert_eq!(select_count, 1);
        assert_eq!(ops.live_handles(), 1);

        // Not due at +399ms, due at +400ms after last key.
        let t_last = t0 + Duration::from_millis(600);
        assert!(!st.restore_due(t_last + Duration::from_millis(399)));
        assert_eq!(ops.live_handles(), 1);
        assert!(st.restore_due(t_last + Duration::from_millis(400)));
        assert_eq!(ops.live_handles(), 0);
        assert!(!st.restore_now());

        // External IME reactivation mid-debounce re-selects ASCII without leaking saved handle.
        assert_eq!(st.acquire(), ImeGuardOutcome::SwitchedToAscii);
        assert!(st.release_guard(t_last + Duration::from_millis(500)));
        ops.inner.lock().current_is_ime = true;
        assert_eq!(st.acquire(), ImeGuardOutcome::ReusedAscii);
        assert_eq!(ops.live_handles(), 1);
        // Abort (restore_now) while guard is still held defers until guard releases, then restores immediately.
        assert!(!st.restore_now());
        assert!(!st.release_guard(t_last + Duration::from_millis(510)));
        assert_eq!(ops.live_handles(), 0);

        // External IME reactivation with failing reselect returns ImeActiveSwitchFailed and keeps refcount sound.
        assert_eq!(st.acquire(), ImeGuardOutcome::SwitchedToAscii);
        assert!(st.release_guard(t_last + Duration::from_millis(600)));
        {
            let mut inner = ops.inner.lock();
            inner.current_is_ime = true;
            inner.copy_ascii_none = true;
        }
        assert_eq!(st.acquire(), ImeGuardOutcome::ImeActiveSwitchFailed);
        // Dropping state releases any still-saved handle cleanly (zero CFTypeRef leak).
        drop(st);
        assert_eq!(ops.live_handles(), 0);

        // Non-IME start does nothing; switch failure leaves zero leaked handles.
        let ascii_ops = MockImeOps::new(false);
        let mut st_ascii = ImeDebounceState::new(ascii_ops.clone(), Duration::from_millis(400));
        assert_eq!(st_ascii.acquire(), ImeGuardOutcome::NotNeeded);
        assert_eq!(ascii_ops.live_handles(), 0);

        let fail_ops = MockImeOps::new(true);
        fail_ops.inner.lock().select_rc = -50;
        let mut st_fail = ImeDebounceState::new(fail_ops.clone(), Duration::from_millis(400));
        assert_eq!(st_fail.acquire(), ImeGuardOutcome::ImeActiveSwitchFailed);
        assert_eq!(fail_ops.live_handles(), 0);
    }

    #[test]
    fn debounced_controller_handles_concurrent_threads_timer_restore_and_abort() {
        let ops = MockImeOps::new(true);
        ops.inner.lock().async_switch_polls = 2;
        let ctrl = DebouncedImeController::new(ops.clone(), Duration::from_millis(35));

        // Concurrent acquisition across 4 threads shares a single ASCII switch and never leaks.
        let mut handles = Vec::new();
        for _ in 0..4 {
            let c = Arc::clone(&ctrl);
            handles.push(std::thread::spawn(move || {
                let g = c.acquire_guard();
                assert!(matches!(
                    g.outcome(),
                    ImeGuardOutcome::SwitchedToAscii | ImeGuardOutcome::ReusedAscii
                ));
                std::thread::sleep(Duration::from_millis(5));
            }));
        }
        for h in handles {
            h.join().unwrap();
        }
        let switches_before_timeout = ops
            .events()
            .iter()
            .filter(|e| e.starts_with("select:"))
            .count();
        assert_eq!(switches_before_timeout, 1);

        // Wait for debounce timer thread to automatically restore the saved IME.
        let start = Instant::now();
        while ops.live_handles() > 0 && start.elapsed() < Duration::from_millis(500) {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(ops.live_handles(), 0);
        assert!(ops.inner.lock().current_is_ime);

        // Immediate restore on abort restores before debounce deadline expires.
        {
            let g = ctrl.acquire_guard();
            assert_eq!(g.outcome(), ImeGuardOutcome::SwitchedToAscii);
        }
        assert_eq!(ops.live_handles(), 1);
        assert!(ctrl.restore_now());
        assert_eq!(ops.live_handles(), 0);
        assert!(ops.inner.lock().current_is_ime);

        // Non-IME controller never spawns worker or leaks.
        let no_ime_ops = MockImeOps::new(false);
        let no_ime_ctrl =
            DebouncedImeController::new(no_ime_ops.clone(), Duration::from_millis(35));
        assert_eq!(
            no_ime_ctrl.acquire_guard().outcome(),
            ImeGuardOutcome::NotNeeded
        );
        assert_eq!(no_ime_ops.live_handles(), 0);

        // If worker thread startup fails, guard drop falls back to immediate restore with zero leak.
        let no_worker_ops = MockImeOps::new(true);
        let no_worker_ctrl =
            DebouncedImeController::new(no_worker_ops.clone(), Duration::from_millis(35));
        {
            let g = no_worker_ctrl.acquire_guard_with_worker(|| false);
            assert_eq!(g.outcome(), ImeGuardOutcome::SwitchedToAscii);
            assert_eq!(no_worker_ops.live_handles(), 1);
        }
        assert_eq!(no_worker_ops.live_handles(), 0);
        assert!(no_worker_ops.inner.lock().current_is_ime);

        ctrl.shutdown();
        restore_pending_ime_now();
    }

    #[test]
    fn ime_guard_and_key_chord_filtering_cover_all_cases() {
        let restored = Arc::new(AtomicBool::new(false));
        let restored_flag = restored.clone();
        {
            let guard = AsciiInputGuard::with_hooks(
                Some(InputSourceInfo {
                    id: Some("com.apple.inputmethod.SCIM.ITABC".into()),
                    source_type: Some("TISTypeKeyboardInputMethodModeEnabled".into()),
                    ascii_capable: Some(false),
                }),
                move || {
                    Some(Box::new(move || {
                        restored_flag.store(true, Ordering::SeqCst);
                    }))
                },
            );
            assert_eq!(guard.outcome(), ImeGuardOutcome::SwitchedToAscii);
            assert!(!restored.load(Ordering::SeqCst));
        }
        assert!(restored.load(Ordering::SeqCst));

        let failed = AsciiInputGuard::with_hooks(Some(sogou_info()), || None);
        assert_eq!(failed.outcome(), ImeGuardOutcome::ImeActiveSwitchFailed);

        let none_guard = AsciiInputGuard::with_hooks(None, || unreachable!());
        assert_eq!(none_guard.outcome(), ImeGuardOutcome::NotNeeded);
        let abc_guard = AsciiInputGuard::with_hooks(Some(abc_info()), || unreachable!());
        assert_eq!(abc_guard.outcome(), ImeGuardOutcome::NotNeeded);
        assert_eq!(
            AsciiInputGuard::acquire().outcome(),
            ImeGuardOutcome::NotNeeded
        );

        // Bare single printable ASCII keys (with or without Shift) are guarded.
        for chord in ["a", "z", "0", "/", "Shift+a"] {
            assert!(
                should_guard_ime_for_key_chord(&crate::keymap::parse_key_chord(chord).unwrap()),
                "expected IME guard for printable ASCII key '{chord}'"
            );
        }
        // Navigation, control, function, Space, and Cmd/Ctrl/Alt shortcuts NEVER switch IME.
        for chord in [
            "Return",
            "Tab",
            "Escape",
            "Backspace",
            "Space",
            "ArrowUp",
            "ArrowDown",
            "ArrowLeft",
            "ArrowRight",
            "F1",
            "F12",
            "Super+c",
            "Super+Space",
            "Ctrl+a",
            "Ctrl+Space",
            "Alt+a",
        ] {
            assert!(
                !should_guard_ime_for_key_chord(&crate::keymap::parse_key_chord(chord).unwrap()),
                "expected no IME switch for non-printable or modified key '{chord}'"
            );
        }

        // Safe read-only probe never panics.
        let _ = current_input_source_info();

        // Verify dispatch_with_guard and decode_tis_properties directly.
        assert_eq!(
            dispatch_with_guard(
                true,
                false,
                Duration::from_millis(10),
                |_| unreachable!(),
                || 7
            ),
            Some(7)
        );
        assert_eq!(
            dispatch_with_guard(
                false,
                false,
                Duration::from_millis(10),
                |_| unreachable!(),
                || 7
            ),
            None
        );
        assert_eq!(
            dispatch_with_guard(
                false,
                true,
                Duration::from_millis(100),
                |job| {
                    job();
                },
                || 42
            ),
            Some(42)
        );
        assert_eq!(
            dispatch_with_guard(false, true, Duration::from_millis(5), |_dropped| {}, || 42),
            None
        );
        let k_id = 1usize as CFTypeRef;
        let k_ty = 2usize as CFTypeRef;
        let k_asc = 3usize as CFTypeRef;
        let decoded = decode_tis_properties(
            |k| {
                if k == k_id {
                    Some(CFString::new("com.apple.inputmethod.SCIM.ITABC").as_CFType())
                } else if k == k_ty {
                    Some(CFString::new("TISTypeKeyboardInputMethodModeEnabled").as_CFType())
                } else if k == k_asc {
                    Some(CFBoolean::false_value().as_CFType())
                } else {
                    None
                }
            },
            k_id,
            k_ty,
            k_asc,
        );
        assert_eq!(
            decoded.id.as_deref(),
            Some("com.apple.inputmethod.SCIM.ITABC")
        );
        assert_eq!(decoded.ascii_capable, Some(false));
        assert!(is_ime_input_source(
            decoded.id.as_deref(),
            decoded.source_type.as_deref(),
            decoded.ascii_capable
        ));
    }
}
