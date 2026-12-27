//! A process-directed wheel event may arrive in AppKit with no NSWindow.
//! Prefer the scroll area's own scrollbar when its geometry is available.
use super::*;

fn element_attr(el: AXUIElementRef, attr: &str) -> Option<OwnedAxRef> {
    ax_copy_attr(el, attr).map(|raw| OwnedAxRef(raw as AXUIElementRef))
}

fn value(el: AXUIElementRef) -> Option<f64> {
    let raw = ax_copy_attr(el, "AXValue")?;
    // SAFETY: The Copy result transfers one retained reference.
    unsafe { CFType::wrap_under_create_rule(raw) }
        .downcast::<CFNumber>()?
        .to_f64()
}

fn next_position(
    current: f64,
    visible: f64,
    content: f64,
    direction: ScrollDirection,
    amount: i32,
    unit: ScrollUnit,
) -> Option<f64> {
    if !(0.0..=1.0).contains(&current)
        || !visible.is_finite()
        || !content.is_finite()
        || visible <= 0.0
        || content <= visible
    {
        return None;
    }
    let step = match unit {
        ScrollUnit::Line => 16.,
        ScrollUnit::Pixel => 1.,
        ScrollUnit::Page => visible,
    };
    let sign = match direction {
        ScrollDirection::Up | ScrollDirection::Left => -1.,
        _ => 1.,
    };
    Some(
        (current + sign * f64::from(amount.unsigned_abs().max(1)) * step / (content - visible))
            .clamp(0., 1.),
    )
}

fn find_bar(
    pid: i32,
    window: u32,
    (x, y): (f64, f64),
    vertical: bool,
) -> Option<(OwnedAxRef, f64, f64)> {
    // SAFETY: Create and Copy return owned references, released by OwnedAxRef.
    let app = OwnedAxRef(unsafe { AXUIElementCreateApplication(pid) });
    let mut raw = std::ptr::null_mut();
    if app.0.is_null()
        || unsafe { AXUIElementCopyElementAtPosition(app.0, x as f32, y as f32, &mut raw) } != 0
        || raw.is_null()
    {
        return None;
    }
    let mut node = OwnedAxRef(raw);
    let owner = element_attr(node.0, "AXWindow")?;
    let mut id = 0;
    // SAFETY: The AXWindow reference remains owned throughout the lookup.
    if unsafe { _AXUIElementGetWindow(owner.0, &mut id) } != 0 || id != window {
        return None;
    }
    let axis = if vertical {
        "AXVerticalScrollBar"
    } else {
        "AXHorizontalScrollBar"
    };
    let length = |r: AxRect| if vertical { r.height } else { r.width };
    for _ in 0..12 {
        match ax_string_attr(node.0, "AXRole")?.as_str() {
            "AXWindow" | "AXApplication" => break,
            "AXScrollArea" => {
                if let Some(bar) = element_attr(node.0, axis) {
                    let raw = ax_copy_attr(node.0, "AXContents")?;
                    // SAFETY: AXContents is a retained array of accessibility elements.
                    let items: CFArray<CFType> =
                        unsafe { CFArray::wrap_under_create_rule(raw.cast()) };
                    // Multiple virtualized children do not describe a single document.
                    if items.len() != 1 {
                        return None;
                    }
                    let content = items
                        .iter()
                        .next()
                        .and_then(|item| ax_bounds(item.as_CFTypeRef() as AXUIElementRef))
                        .map(length)?;
                    return Some((bar, length(ax_bounds(node.0)?), content));
                }
            }
            _ => {}
        }
        node = element_attr(node.0, "AXParent")?;
    }
    None
}

pub(super) fn try_scroll(
    (pid, window): (i32, u32),
    point: (f64, f64),
    direction: ScrollDirection,
    amount: i32,
    unit: ScrollUnit,
) -> Result<bool> {
    let vertical = matches!(direction, ScrollDirection::Up | ScrollDirection::Down);
    let Some((bar, visible, content)) = find_bar(pid, window, point, vertical) else {
        return Ok(false);
    };
    let Some(current) = value(bar.0) else {
        return Ok(false);
    };
    let Some(next) = next_position(current, visible, content, direction, amount, unit) else {
        return Ok(false);
    };
    if next == current {
        return Ok(true);
    }
    let attr = CFString::new("AXValue");
    let mut writable = 0;
    // SAFETY: The bar is retained and the output is a Darwin Boolean.
    if unsafe { AXUIElementIsAttributeSettable(bar.0, attr.as_CFTypeRef(), &mut writable) } != 0
        || writable == 0
    {
        return Ok(false);
    }
    let number = CFNumber::from(next);
    // SAFETY: The scrollbar, attribute and number live until the setter returns.
    let rc =
        unsafe { AXUIElementSetAttributeValue(bar.0, attr.as_CFTypeRef(), number.as_CFTypeRef()) };
    match rc {
        0 => Ok(true),
        -25206 | -25208 => Ok(false),
        _ => Err(AutomationError::ComputerUse(format!(
            "Scrollbar update failed (AXError={rc}), refusing duplicate input"
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn scrollbar_geometry_and_bounds() {
        for (dir, unit, amount, want) in [
            (ScrollDirection::Down, ScrollUnit::Line, 2, 0.66),
            (ScrollDirection::Up, ScrollUnit::Pixel, 20, 0.4),
            (ScrollDirection::Left, ScrollUnit::Page, 1, 0.),
            (ScrollDirection::Right, ScrollUnit::Pixel, i32::MIN, 1.),
        ] {
            assert_eq!(
                next_position(0.5, 100., 300., dir, amount, unit),
                Some(want)
            );
        }
        for (value, visible, len) in [
            (0., 0., 10.),
            (2., 1., 9.),
            (0., 10., 9.),
            (0., 10., f64::NAN),
        ] {
            assert_eq!(
                next_position(
                    value,
                    visible,
                    len,
                    ScrollDirection::Down,
                    1,
                    ScrollUnit::Line
                ),
                None
            );
        }
    }
    // Requires an unlocked macOS test session with AX and screen recording.
    // The fixture never activates and the only write targets its own scrollbar.
    #[test]
    fn native_scroll_area_moves_only_in_requested_window() {
        if std::env::var("BIFROST_TEST_APPKIT_SCROLL").as_deref() != Ok("1") {
            return;
        }
        struct Fixture(std::process::Child);
        impl Drop for Fixture {
            fn drop(&mut self) {
                let _ = self.0.kill();
                let _ = self.0.wait();
            }
        }
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("scroll.swift");
        std::fs::write(&source,r#"import AppKit
let app=NSApplication.shared
app.setActivationPolicy(.accessory)
let w=NSWindow(contentRect:NSRect(x:60,y:90,width:320,height:140),styleMask:[.titled],backing:.buffered,defer:false)
w.title="Bifrost AX scroll fixture"
let s=NSScrollView(frame:w.contentView!.bounds)
s.hasVerticalScroller=true
let t=NSTextView(frame:NSRect(x:0,y:0,width:300,height:2000))
t.isEditable=false
t.string=String(repeating:"Line\n",count:120)
s.documentView=t
w.contentView=s
w.orderBack(nil)
app.run()
"#).unwrap();
        let fixture = Fixture(
            std::process::Command::new("/usr/bin/swift")
                .arg(source)
                .spawn()
                .unwrap(),
        );
        let pid = fixture.0.id() as i32;
        let w = (0..120)
            .find_map(|_| {
                std::thread::sleep(Duration::from_millis(100));
                macos_capture::list_on_screen_windows_checked()
                    .ok()?
                    .into_iter()
                    .find(|w| w.pid == pid as u32 && w.title == "Bifrost AX scroll fixture")
            })
            .expect("isolated scroll fixture");
        let point = (w.x + w.width / 2., w.y + w.height / 2.);
        let id = w.id as u32;
        let (bar, _, _) = find_bar(pid, id, point, true).unwrap();
        let start = value(bar.0).unwrap();
        assert!(!try_scroll((pid, 0), point, ScrollDirection::Down, 2, ScrollUnit::Line).unwrap());
        assert!(!try_scroll(
            (pid, id),
            point,
            ScrollDirection::Right,
            2,
            ScrollUnit::Line
        )
        .unwrap());
        assert_eq!(value(bar.0), Some(start));
        let destination = crate::computer::window_target::Destination {
            pid,
            window_id: id,
            origin: (w.x, w.y),
            ..Default::default()
        };
        crate::computer::window_target::with_destination(Some(destination), || {
            MacOsComputerBackend::default()
                .scroll_with_unit(
                    Some(point.0),
                    Some(point.1),
                    ScrollDirection::Down,
                    60,
                    ScrollUnit::Pixel,
                )
                .unwrap();
        });
        assert!(value(bar.0).unwrap() > start);
        assert!(try_scroll((pid, id), point, ScrollDirection::Up, 4, ScrollUnit::Page).unwrap());
        assert_eq!(value(bar.0), Some(start));
    }
}
