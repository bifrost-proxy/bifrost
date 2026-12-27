//! A small, noninteractive marker over a verified macOS traffic-light cluster.
//! Keep AX messages off the render loop and never start a sharing session.
use super::*;
use crate::ax::AxRect;
use crate::computer::macos::{
    _AXUIElementGetWindow, ax_bounds, ax_copy_attr, AXUIElementCreateApplication, AXUIElementRef,
};
use core_foundation::{
    array::CFArray,
    base::{CFType, TCFType},
    boolean::CFBoolean,
};
use std::sync::{
    mpsc::{sync_channel, SyncSender},
    OnceLock,
};

fn placement(frame: &DisplayBounds, buttons: [AxRect; 3]) -> Option<NSRect> {
    let [a, b, c] = &buttons;
    let x = a.x - frame.x - 3.;
    let top = a.y - frame.y - 3.;
    let width = c.x + c.width - a.x + 6.;
    let height = a.height + 6.;
    if !(3.0..=38.).contains(&x)
        || !(3.0..=42.).contains(&top)
        || !(52.0..=78.).contains(&width)
        || x + width + 3. > frame.width
        || top + height >= frame.height
        || a.x + a.width >= b.x
        || b.x + b.width >= c.x
        || !buttons.iter().all(|r| {
            (10.0..=16.).contains(&r.width)
                && (10.0..=16.).contains(&r.height)
                && (r.y - a.y).abs() <= 1.
                && (r.height - a.height).abs() <= 1.
        })
    {
        return None;
    }
    Some(NSRect {
        origin: NSPoint {
            x,
            y: frame.height - top - height,
        },
        size: NSSize { width, height },
    })
}

fn near(r: NSRect, p: NSPoint) -> bool {
    (r.origin.x - 14. ..=r.origin.x + r.size.width + 14.).contains(&p.x)
        && (r.origin.y - 14. ..=r.origin.y + r.size.height + 14.).contains(&p.y)
}

fn locate(pid: u32, frame: &DisplayBounds) -> Option<NSRect> {
    if !macos_is_accessibility_trusted() {
        return None;
    }
    // SAFETY: all Create/Copy results are owned by their CF wrappers. No
    // accessibility reference escapes this worker or outlives its array.
    unsafe {
        let raw = AXUIElementCreateApplication(pid as i32);
        if raw.is_null() {
            return None;
        }
        let app = CFType::wrap_under_create_rule(raw.cast());
        let raw_windows = ax_copy_attr(app.as_CFTypeRef() as AXUIElementRef, "AXWindows")?;
        let windows = CFArray::<CFType>::wrap_under_create_rule(raw_windows.cast());
        for item in windows.iter() {
            let win = item.as_CFTypeRef() as AXUIElementRef;
            let mut id = 0;
            if _AXUIElementGetWindow(win, &mut id) != 0 || id != frame.id {
                continue;
            }
            if let Some(value) = ax_copy_attr(win, "AXFullScreen") {
                if bool::from(CFType::wrap_under_create_rule(value).downcast::<CFBoolean>()?) {
                    return None;
                }
            }
            let button = |name| {
                let element = CFType::wrap_under_create_rule(ax_copy_attr(win, name)?);
                ax_bounds(element.as_CFTypeRef() as AXUIElementRef)
            };
            return placement(
                frame,
                [
                    button("AXCloseButton")?,
                    button("AXMinimizeButton")?,
                    button("AXZoomButton").or_else(|| button("AXFullScreenButton"))?,
                ],
            );
        }
    }
    None
}

type Location = Arc<Mutex<Option<(Instant, NSRect)>>>;
struct Probe {
    pid: u32,
    frame: DisplayBounds,
    output: Location,
}

#[derive(Default)]
pub(super) struct Controls {
    location: Location,
    requested: Option<Instant>,
    view: ObjcId,
    applied: Option<Instant>,
}

impl Controls {
    pub(super) fn probe(&mut self, pid: u32, frame: &DisplayBounds) {
        if self
            .requested
            .is_some_and(|t| t.elapsed() < Duration::from_secs(1))
        {
            return;
        }
        // A stalled target can occupy at most one worker. Each overlay has
        // its own result slot, so late replies can't mark another window.
        static WORKER: OnceLock<SyncSender<Probe>> = OnceLock::new();
        let worker = WORKER.get_or_init(|| {
            let (tx, rx) = sync_channel::<Probe>(1);
            let _ = std::thread::Builder::new()
                .name("cua-window-controls".into())
                .spawn(move || {
                    for request in rx {
                        let started = Instant::now();
                        let rect = locate(request.pid, &request.frame);
                        *request.output.lock() = rect.map(|r| (started, r));
                    }
                });
            tx
        });
        if worker
            .try_send(Probe {
                pid,
                frame: frame.clone(),
                output: self.location.clone(),
            })
            .is_ok()
        {
            self.requested = Some(Instant::now());
        }
    }

    // SAFETY: called only by the AppKit timer while this window owns the view.
    pub(super) unsafe fn draw(
        &mut self,
        window: ObjcId,
        frame: &DisplayBounds,
        cursor: Option<(f64, f64)>,
    ) -> bool {
        let placement = *self.location.lock();
        let Some((time, rect)) =
            placement.filter(|(time, _)| time.elapsed() < Duration::from_secs(2))
        else {
            if !self.view.is_null() {
                msg_void_bool(self.view, get_sel("setHidden:"), true);
            }
            return false;
        };
        if self.view.is_null() {
            self.view = create_view(window, rect);
        }
        if self.view.is_null() {
            return false;
        }
        let mouse: extern "C" fn(ObjcId, ObjcSel) -> NSPoint =
            std::mem::transmute(objc_msgSend as *const c_void);
        let physical = mouse(window, get_sel("mouseLocationOutsideOfEventStream"));
        let reveal = near(rect, physical)
            || cursor.is_some_and(|(x, y)| {
                near(
                    rect,
                    NSPoint {
                        x: x - frame.x,
                        y: frame.height - (y - frame.y),
                    },
                )
            });
        if self.applied != Some(time) {
            msg_void_rect(self.view, get_sel("setFrame:"), rect);
            self.applied = Some(time);
        }
        msg_void_bool(self.view, get_sel("setHidden:"), reveal);
        !reveal
    }
}

unsafe fn create_view(window: ObjcId, frame: NSRect) -> ObjcId {
    let symbol: extern "C" fn(ObjcId, ObjcSel, ObjcId, ObjcId) -> ObjcId =
        std::mem::transmute(objc_msgSend as *const c_void);
    let image = symbol(
        get_class("NSImage"),
        get_sel("imageWithSystemSymbolName:accessibilityDescription:"),
        rust_to_nsstring("rectangle.badge.person.crop"),
        std::ptr::null_mut(),
    );
    if image.is_null() {
        return std::ptr::null_mut();
    }
    let view = msg_id_rect(
        msg_id0(get_class("NSImageView"), get_sel("alloc")),
        get_sel("initWithFrame:"),
        frame,
    );
    if view.is_null() {
        return view;
    }
    msg_void_bool(view, get_sel("setWantsLayer:"), true);
    msg_void_id(view, get_sel("setImage:"), image);
    let appearance = msg_id0(window, get_sel("effectiveAppearance"));
    let name = msg_id0(
        msg_id0(appearance, get_sel("name")),
        get_sel("lowercaseString"),
    );
    let contains: extern "C" fn(ObjcId, ObjcSel, ObjcId) -> bool =
        std::mem::transmute(objc_msgSend as *const c_void);
    let dark = contains(name, get_sel("containsString:"), rust_to_nsstring("dark"));
    let color = get_class("NSColor");
    let (bg, ink) = if dark {
        ((0.035, 0.18, 0.21), (0.32, 0.93, 0.88))
    } else {
        ((0.87, 0.98, 0.98), (0., 0.48, 0.5))
    };
    let layer = msg_id0(view, get_sel("layer"));
    msg_void_f64(layer, get_sel("setCornerRadius:"), frame.size.height / 2.);
    msg_void_f64(layer, get_sel("setBorderWidth:"), 0.75);
    msg_void_id(
        layer,
        get_sel("setBackgroundColor:"),
        make_cg_color(color, bg.0, bg.1, bg.2, 1.),
    );
    msg_void_id(
        layer,
        get_sel("setBorderColor:"),
        make_cg_color(color, 0., 0.69, 0.74, 0.65),
    );
    msg_void_id(
        view,
        get_sel("setContentTintColor:"),
        msg_id_rgba(
            color,
            get_sel("colorWithSRGBRed:green:blue:alpha:"),
            ink.0,
            ink.1,
            ink.2,
            1.,
        ),
    );
    msg_void_id(
        msg_id0(window, get_sel("contentView")),
        get_sel("addSubview:"),
        view,
    );
    msg_void0(view, get_sel("release"));
    view
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_marks_a_complete_aligned_cluster_in_the_title_bar() {
        let frame = DisplayBounds {
            id: 4,
            index: 0,
            x: -900.,
            y: 100.,
            width: 400.,
            height: 250.,
            is_main: false,
        };
        let buttons = [9., 32., 55.].map(|x| AxRect {
            x: frame.x + x,
            y: frame.y + 9.,
            width: 14.,
            height: 14.,
        });
        let r = placement(&frame, buttons.clone()).unwrap();
        assert_eq!(
            (r.origin.x, r.origin.y, r.size.width, r.size.height),
            (6., 224., 66., 20.)
        );
        assert!(near(r, NSPoint { x: 16., y: 234. }));
        assert!(near(r, NSPoint { x: 79., y: 216. }));
        assert!(!near(r, NSPoint { x: 99., y: 220. }));
        let mut vertical = buttons.clone();
        vertical[1].y += 16.;
        assert!(placement(&frame, vertical).is_none());
        assert!(placement(
            &DisplayBounds {
                width: 63.,
                ..frame.clone()
            },
            buttons.clone()
        )
        .is_none());
        let mut duplicates = buttons.clone();
        duplicates[1] = buttons[0].clone();
        assert!(placement(&frame, duplicates).is_none());
        assert!(placement(&DisplayBounds { y: 10., ..frame }, buttons).is_none());
    }
}
