//! macOS Carbon Text Input Source (TIS) guard for Chinese Pinyin and other CJK IMEs.
use std::ffi::c_void;
use std::sync::mpsc;
use std::time::Duration;

use core_foundation::base::{CFRelease, CFType, CFTypeRef, TCFType};
use core_foundation::boolean::CFBoolean;
use core_foundation::string::CFString;

use crate::computer::macos_capture;
use crate::keymap::KeyChord;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct InputSourceInfo {
    pub(crate) id: Option<String>,
    pub(crate) source_type: Option<String>,
    pub(crate) ascii_capable: Option<bool>,
}

#[cfg(test)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ImeGuardOutcome {
    NotNeeded,
    SwitchedToAscii,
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

/// Generic switch/restore state machine verifying refcount cleanup on every branch.
fn switch_to_ascii_with_ops<H: Copy + Send + 'static>(
    copy_current: impl FnOnce() -> Option<H>,
    copy_ascii: impl FnOnce() -> Option<H>,
    mut select: impl FnMut(H) -> i32 + Send + 'static,
    mut release: impl FnMut(H) + Send + 'static,
    mut sleep: impl FnMut(Duration) + Send + 'static,
) -> Option<Box<dyn FnOnce() + Send>> {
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
    sleep(Duration::from_millis(12));
    Some(Box::new(move || {
        sleep(Duration::from_millis(15));
        let _ = select(current);
        release(current);
    }))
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

fn switch_to_ascii_input_source() -> Option<Box<dyn FnOnce() + Send>> {
    let copy_ref = |f: unsafe extern "C" fn() -> CFTypeRef| -> Option<usize> {
        run_on_main_thread_bounded(move || unsafe {
            let p = f();
            (!p.is_null()).then_some(p as usize)
        })
        .flatten()
    };
    switch_to_ascii_with_ops(
        || copy_ref(TISCopyCurrentKeyboardInputSource),
        || copy_ref(TISCopyCurrentASCIICapableKeyboardInputSource),
        |h| {
            run_on_main_thread_bounded(move || unsafe { TISSelectInputSource(h as CFTypeRef) })
                .unwrap_or(-1)
        },
        |h| {
            let _ = run_on_main_thread_bounded(move || unsafe { CFRelease(h as CFTypeRef) });
        },
        std::thread::sleep,
    )
}

/// RAII guard that temporarily switches an active CJK IME to an ASCII-capable layout
/// for synthetic `CGEvent` key injection and restores the original IME on drop.
pub(crate) struct AsciiInputGuard {
    #[cfg(test)]
    outcome: ImeGuardOutcome,
    restore: Option<Box<dyn FnOnce() + Send>>,
}

impl AsciiInputGuard {
    pub(crate) fn with_hooks(
        info: Option<InputSourceInfo>,
        switch_to_ascii: impl FnOnce() -> Option<Box<dyn FnOnce() + Send>>,
    ) -> Self {
        let is_ime = info.as_ref().is_some_and(|i| {
            is_ime_input_source(i.id.as_deref(), i.source_type.as_deref(), i.ascii_capable)
        });
        if !is_ime {
            return Self {
                #[cfg(test)]
                outcome: ImeGuardOutcome::NotNeeded,
                restore: None,
            };
        }
        match switch_to_ascii() {
            Some(restore) => Self {
                #[cfg(test)]
                outcome: ImeGuardOutcome::SwitchedToAscii,
                restore: Some(restore),
            },
            None => Self {
                #[cfg(test)]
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
        Self::with_hooks(current_input_source_info(), switch_to_ascii_input_source)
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
    use parking_lot::Mutex;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;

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
    fn switch_to_ascii_state_machine_handles_success_restore_and_all_failure_paths() {
        // 1. Success switches to ASCII (2), releases ASCII handle, then Drop restores original (1) and releases it.
        let events = Arc::new(Mutex::new(Vec::<String>::new()));
        let ev_sel = events.clone();
        let ev_rel = events.clone();
        let ev_slp = events.clone();
        let restore = switch_to_ascii_with_ops(
            || Some(1usize),
            || Some(2usize),
            move |h| {
                ev_sel.lock().push(format!("select:{h}"));
                0
            },
            move |h| ev_rel.lock().push(format!("release:{h}")),
            move |d| ev_slp.lock().push(format!("sleep:{}", d.as_millis())),
        )
        .expect("switch should succeed");
        assert_eq!(*events.lock(), vec!["select:2", "release:2", "sleep:12"]);
        restore();
        assert_eq!(
            *events.lock(),
            vec![
                "select:2",
                "release:2",
                "sleep:12",
                "sleep:15",
                "select:1",
                "release:1"
            ]
        );

        // 2. Missing current source returns None without touching anything.
        assert!(
            switch_to_ascii_with_ops(|| None::<usize>, || Some(2), |_| 0, |_| {}, |_| {}).is_none()
        );

        // 3. Missing ASCII source releases current source cleanly.
        let rel_missing = Arc::new(Mutex::new(Vec::new()));
        let rm = rel_missing.clone();
        assert!(switch_to_ascii_with_ops(
            || Some(10usize),
            || None,
            |_| 0,
            move |h| rm.lock().push(h),
            |_| {}
        )
        .is_none());
        assert_eq!(*rel_missing.lock(), vec![10]);

        // 4. Select failure releases both ASCII and current sources cleanly.
        let rel_fail = Arc::new(Mutex::new(Vec::new()));
        let rf = rel_fail.clone();
        assert!(switch_to_ascii_with_ops(
            || Some(11usize),
            || Some(22usize),
            |_| -50,
            move |h| rf.lock().push(h),
            |_| {}
        )
        .is_none());
        assert_eq!(*rel_fail.lock(), vec![22, 11]);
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

        let failed = AsciiInputGuard::with_hooks(
            Some(InputSourceInfo {
                id: Some("com.sogou.inputmethod.sogou.pinyin".into()),
                source_type: None,
                ascii_capable: Some(true),
            }),
            || None,
        );
        assert_eq!(failed.outcome(), ImeGuardOutcome::ImeActiveSwitchFailed);

        let none_guard = AsciiInputGuard::with_hooks(None, || unreachable!());
        assert_eq!(none_guard.outcome(), ImeGuardOutcome::NotNeeded);
        let abc_guard = AsciiInputGuard::with_hooks(
            Some(InputSourceInfo {
                id: Some("com.apple.keylayout.ABC".into()),
                source_type: Some("TISTypeKeyboardLayout".into()),
                ascii_capable: Some(true),
            }),
            || unreachable!(),
        );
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
