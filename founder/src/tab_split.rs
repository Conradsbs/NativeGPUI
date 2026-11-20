//! Dragging a window tab into a browser window's list splits that window:
//! the tab's folder opens on the half it was dropped on and its window closes.
//!
//! AppKit runs a tab drag in `NSTabBar`'s own tracking loop, so nothing in
//! the window hears it as a drop. Two of the bar's methods are wrapped: the
//! loop itself, to show the half a drop would take while the tab moves, and
//! the drop outside every tab bar, which would otherwise detach the tab into
//! a window of its own.

use std::cell::{OnceCell, RefCell};
use std::ptr::NonNull;

use block2::RcBlock;
use gpui::{App, AsyncApp, SharedString};
use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject, Imp, Sel};
use objc2::{MainThreadMarker, MainThreadOnly, msg_send, sel};
use objc2_app_kit::{
    NSApplication, NSAutoresizingMaskOptions, NSColor, NSEvent, NSFont, NSFontWeightMedium,
    NSSplitViewController, NSTextField, NSView, NSWindow,
};
use objc2_foundation::{
    NSPoint, NSRect, NSRunLoop, NSRunLoopCommonModes, NSSize, NSString, NSTimer,
};

use crate::app::FinderDemo;
use crate::frame::ns_window;
use crate::navigate::browser_windows;

#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub(crate) enum Side {
    Left,
    Right,
}

/// Where a window's list sits, in points from its content's top left: the
/// split opens inside it, so the preview covers exactly that.
#[derive(Copy, Clone, PartialEq, Debug)]
pub(crate) struct ListArea {
    pub(crate) left: f64,
    pub(crate) top: f64,
    pub(crate) right: f64,
    pub(crate) bottom: f64,
    pub(crate) height: f64,
}

/// Records `window`'s list area for the drop preview.
pub(crate) fn publish(window: &gpui::Window, area: ListArea) {
    let Some(ns) = ns_window(window) else {
        return;
    };
    let key = Retained::as_ptr(&ns) as usize;
    AREAS.with_borrow_mut(|areas| {
        areas.retain(|(window, _)| *window != key);
        areas.push((key, area));
    });
}

/// Room kept between the list's edges and the drop highlight.
const INSET: f64 = 8.;
const GAP: f64 = 4.;
const RADIUS: f64 = 12.;

/// How long the preview takes to appear, slide to the other half or go.
const PREVIEW_SECS: f64 = 0.16;

struct Drag {
    timer: Retained<NSTimer>,
    /// The preview and the window it is drawn in.
    overlay: Option<(Retained<NSView>, usize)>,
    over: Option<(usize, Side)>,
    title: String,
}

thread_local! {
    static APP: OnceCell<AsyncApp> = const { OnceCell::new() };
    static DRAG: RefCell<Option<Drag>> = const { RefCell::new(None) };
    static IMAGE: OnceCell<Imp> = const { OnceCell::new() };
    /// The tab showing when the drag began: a drop splits it with the dragged one.
    static PARTNER: RefCell<Option<Retained<NSWindow>>> = const { RefCell::new(None) };
    /// The window of the tab being dragged, from the moment the bar pictures it.
    static SOURCE: RefCell<Option<Retained<NSWindow>>> = const { RefCell::new(None) };
    /// Each browser window's list area as its last frame laid it out.
    static AREAS: RefCell<Vec<(usize, ListArea)>> = const { RefCell::new(Vec::new()) };
    static DROP: OnceCell<Imp> = const { OnceCell::new() };
}

/// Wraps the tab bar's drag methods once; later calls only refresh the app handle.
pub(crate) fn follow(cx: &mut App) {
    APP.with(|slot| slot.set(cx.to_async()).ok());
    let Some(bar) = AnyClass::get(c"NSTabBar") else {
        return;
    };
    type Image = extern "C-unwind" fn(&AnyObject, Sel, *mut AnyObject, *mut AnyObject) -> *mut AnyObject;
    type Drop = extern "C-unwind" fn(&AnyObject, Sel, *mut AnyObject, NSPoint);
    if let Some(stack) = AnyClass::get(c"NSWindowStackController") {
        let picture = sel!(tabBar:detachedWindowImageForDraggedTabBarViewItem:);
        if let Some(method) = stack.instance_method(picture) {
            let ours: Image = pictured;
            let old = unsafe { method.set_implementation(std::mem::transmute::<Image, Imp>(ours)) };
            IMAGE.with(|slot| slot.set(old).ok());
        }
    }
    if let Some(method) = bar.instance_method(sel!(morphingDragImage:wasDroppedAtPointOnScreen:)) {
        let ours: Drop = dropped;
        let old = unsafe { method.set_implementation(std::mem::transmute::<Drop, Imp>(ours)) };
        DROP.with(|slot| slot.set(old).ok());
    }
}

/// A tab drag starts: the stack controller pictures the dragged tab's window.
extern "C-unwind" fn pictured(
    stack: &AnyObject,
    cmd: Sel,
    bar: *mut AnyObject,
    item: *mut AnyObject,
) -> *mut AnyObject {
    let image = IMAGE.with(|old| {
        let old = *old.get().expect("wrapped without an original");
        let old: extern "C-unwind" fn(&AnyObject, Sel, *mut AnyObject, *mut AnyObject) -> *mut AnyObject =
            unsafe { std::mem::transmute(old) };
        old(stack, cmd, bar, item)
    });
    let responds: bool =
        unsafe { msg_send![stack, respondsToSelector: sel!(_indexOfWrapperForTabBarItem:)] };
    if responds && !item.is_null() {
        let index: usize = unsafe { msg_send![stack, _indexOfWrapperForTabBarItem: item] };
        let windows: Option<Retained<objc2_foundation::NSArray<NSWindow>>> =
            unsafe { msg_send![stack, windows] };
        let source = windows.and_then(|windows| windows.iter().nth(index));
        if let Some(source) = source {
            // Read before the bar shows another tab in the dragged one's place.
            let shown: Option<Retained<NSWindow>> = unsafe { msg_send![stack, selectedWindow] };
            let partner = shown.filter(|shown| !std::ptr::eq(&**shown, &*source));
            PARTNER.with_borrow_mut(|slot| *slot = partner);
            SOURCE.with_borrow_mut(|slot| *slot = Some(source.clone()));
            begin_drag(source);
        }
    }
    image
}

extern "C-unwind" fn dropped(bar: &AnyObject, cmd: Sel, image: *mut AnyObject, at: NSPoint) {
    let source = SOURCE.with_borrow_mut(Option::take);
    let hit = source.as_ref().and_then(|source| drop_target(source, at));
    PARTNER.with_borrow_mut(|partner| *partner = None);
    end_drag();
    let (Some(source), Some((target, side))) = (source, hit) else {
        // Anywhere else the bar detaches the tab into a window of its own.
        DROP.with(|old| {
            let old = *old.get().expect("wrapped without an original");
            let old: extern "C-unwind" fn(&AnyObject, Sel, *mut AnyObject, NSPoint) =
                unsafe { std::mem::transmute(old) };
            old(bar, cmd, image, at);
        });
        return;
    };
    // The split takes the tab: no window is detached, so the drag image goes
    // now and the tab's window closes once its folder has moved over.
    if !image.is_null() {
        let drag_window: Option<Retained<NSWindow>> = unsafe { msg_send![image, dragWindow] };
        if let Some(drag_window) = drag_window {
            drag_window.orderOut(None);
        }
    }
    let source = Retained::as_ptr(&source) as usize;
    let target = Retained::as_ptr(&target) as usize;
    APP.with(|app| {
        let Some(app) = app.get() else {
            return;
        };
        app.spawn(async move |cx| {
            cx.update(|cx| merge(source, target, side, cx));
        })
        .detach();
    });
}

fn begin_drag(source: Retained<NSWindow>) {
    let title = source.title().to_string();
    let source = Retained::as_ptr(&source) as usize;
    let block = RcBlock::new(move |_: NonNull<NSTimer>| follow_pointer(source));
    let timer = unsafe { NSTimer::timerWithTimeInterval_repeats_block(1. / 60., true, &block) };
    unsafe { NSRunLoop::mainRunLoop().addTimer_forMode(&timer, NSRunLoopCommonModes) };
    DRAG.with_borrow_mut(|drag| {
        if let Some(old) = drag.replace(Drag {
            timer,
            overlay: None,
            over: None,
            title,
        }) {
            old.timer.invalidate();
            if let Some((overlay, _)) = old.overlay {
                overlay.removeFromSuperview();
            }
        }
    });
}

fn end_drag() {
    if let Some(drag) = DRAG.with_borrow_mut(Option::take) {
        drag.timer.invalidate();
        if let Some((overlay, _)) = drag.overlay {
            fade_out(overlay);
        }
    }
}

/// Runs `changes` as one eased AppKit animation, then `done`.
fn animate(changes: impl Fn() + 'static, done: impl Fn() + 'static) {
    let group = RcBlock::new(move |context: NonNull<AnyObject>| {
        unsafe {
            let _: () = msg_send![context.as_ptr(), setDuration: PREVIEW_SECS];
            let _: () = msg_send![context.as_ptr(), setAllowsImplicitAnimation: true];
            let curve: Retained<AnyObject> = msg_send![
                objc2::class!(CAMediaTimingFunction),
                functionWithName: objc2_foundation::ns_string!("easeOut")
            ];
            let _: () = msg_send![context.as_ptr(), setTimingFunction: &*curve];
        }
        changes();
    });
    let done = RcBlock::new(done);
    unsafe {
        let _: () = msg_send![
            objc2::class!(NSAnimationContext),
            runAnimationGroup: &*group,
            completionHandler: &*done
        ];
    }
}

fn fade_out(view: Retained<NSView>) {
    let fading = view.clone();
    animate(
        move || {
            let animator: Retained<NSView> = unsafe { msg_send![&*fading, animator] };
            animator.setAlphaValue(0.);
        },
        move || view.removeFromSuperview(),
    );
}

/// Moves the highlight to the half under the pointer, if any.
fn follow_pointer(source: usize) {
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    // A tab dropped back on a tab bar ends its drag without a drop here.
    if NSEvent::pressedMouseButtons() & 1 == 0 {
        end_drag();
        return;
    }
    let at = NSEvent::mouseLocation();
    let source_window = windows(mtm)
        .into_iter()
        .find(|window| Retained::as_ptr(window) as usize == source);
    let hit = source_window
        .as_ref()
        .and_then(|source| drop_target(source, at));
    DRAG.with_borrow_mut(|drag| {
        let Some(drag) = drag.as_mut() else {
            return;
        };
        let over = hit
            .as_ref()
            .map(|(window, side)| (Retained::as_ptr(window) as usize, *side));
        if over == drag.over {
            return;
        }
        drag.over = over;
        let Some((_, side)) = hit else {
            if let Some((overlay, _)) = drag.overlay.take() {
                fade_out(overlay);
            }
            return;
        };
        // Draw on whatever window shows at the pointer: during the drag that
        // can be the dragged tab's own, in front of the one it will join.
        let Some(window) = front_at(mtm, at, source_window.as_deref()) else {
            return;
        };
        let Some(halves) = halves(&window) else {
            return;
        };
        // Over the window's frame view: the content view is a split view,
        // which would take another subview as a pane.
        let Some(frame_view) =
            window.contentView().and_then(|content| unsafe { content.superview() })
        else {
            return;
        };
        let half = match side {
            Side::Left => halves.0,
            Side::Right => halves.1,
        };
        let frame = frame_view.convertRect_fromView(half, None);
        let host = Retained::as_ptr(&window) as usize;
        match drag.overlay.take() {
            // Crossing to the other half slides the preview there.
            Some((overlay, shown_in)) if shown_in == host => {
                let moving = overlay.clone();
                animate(
                    move || {
                        let animator: Retained<NSView> = unsafe { msg_send![&*moving, animator] };
                        animator.setFrame(frame);
                    },
                    || {},
                );
                drag.overlay = Some((overlay, host));
            }
            old => {
                if let Some((overlay, _)) = old {
                    fade_out(overlay);
                }
                let overlay = highlight(&frame_view, frame, &drag.title, mtm);
                overlay.setAlphaValue(0.);
                let showing = overlay.clone();
                animate(
                    move || {
                        let animator: Retained<NSView> = unsafe { msg_send![&*showing, animator] };
                        animator.setAlphaValue(1.);
                    },
                    || {},
                );
                drag.overlay = Some((overlay, host));
            }
        }
    });
}

/// The preview: the half the tab will take, tinted with the accent colour and
/// named after the tab.
fn highlight(host: &NSView, frame: NSRect, title: &str, mtm: MainThreadMarker) -> Retained<NSView> {
    let view = NSView::initWithFrame(NSView::alloc(mtm), frame);
    view.setWantsLayer(true);
    if let Some(layer) = view.layer() {
        let accent = NSColor::controlAccentColor();
        let fill = accent.colorWithAlphaComponent(0.16);
        let rim = accent.colorWithAlphaComponent(0.55);
        unsafe {
            let fill = fill.CGColor();
            let rim = rim.CGColor();
            let _: () = msg_send![&*layer, setBackgroundColor: &*fill];
            let _: () = msg_send![&*layer, setBorderColor: &*rim];
            let _: () = msg_send![&*layer, setBorderWidth: 1.5f64];
            let _: () = msg_send![&*layer, setCornerRadius: RADIUS];
            let _: () =
                msg_send![&*layer, setCornerCurve: objc2_foundation::ns_string!("continuous")];
        }
    }
    let label = NSTextField::labelWithString(&NSString::from_str(title), mtm);
    label.setFont(Some(&NSFont::systemFontOfSize_weight(13., unsafe { NSFontWeightMedium })));
    label.setTextColor(Some(&NSColor::secondaryLabelColor()));
    label.sizeToFit();
    let size = label.frame().size;
    label.setFrameOrigin(NSPoint::new(
        ((frame.size.width - size.width) / 2.).round(),
        ((frame.size.height - size.height) / 2.).round(),
    ));
    label.setAutoresizingMask(
        NSAutoresizingMaskOptions::ViewMinXMargin
            | NSAutoresizingMaskOptions::ViewMaxXMargin
            | NSAutoresizingMaskOptions::ViewMinYMargin
            | NSAutoresizingMaskOptions::ViewMaxYMargin,
    );
    view.addSubview(&label);
    host.addSubview(&view);
    view
}

/// The front visible window of the dragged tab's group under `at`.
fn front_at(mtm: MainThreadMarker, at: NSPoint, source: Option<&NSWindow>) -> Option<Retained<NSWindow>> {
    let tabbing = source.map(NSWindow::tabbingIdentifier);
    windows(mtm).into_iter().find(|window| {
        window.isVisible()
            && window.alphaValue() > 0.
            && tabbing
                .as_ref()
                .is_none_or(|tabbing| window.tabbingIdentifier().isEqualToString(tabbing))
            && contains(window.frame(), at)
    })
}

fn windows(mtm: MainThreadMarker) -> Vec<Retained<NSWindow>> {
    NSApplication::sharedApplication(mtm)
        .orderedWindows()
        .iter()
        .collect()
}

/// The front browser window under `at` (screen points) other than the dragged
/// tab's own, and which half of its list `at` is over.
fn drop_target(source: &NSWindow, at: NSPoint) -> Option<(Retained<NSWindow>, Side)> {
    let mtm = MainThreadMarker::new()?;
    let tabbing = source.tabbingIdentifier();
    let partner = PARTNER
        .with_borrow(Clone::clone)
        .filter(|partner| contains(partner.frame(), at));
    let window = partner.or_else(|| windows(mtm).into_iter().find(|window| {
        !std::ptr::eq(&**window, source)
            && window.isVisible()
            && window.tabbingIdentifier().isEqualToString(&tabbing)
            && contains(window.frame(), at)
    }))?;
    let local = window.convertPointFromScreen(at);
    let (left, right) = halves(&window)?;
    if contains(left, local) {
        Some((window, Side::Left))
    } else if contains(right, local) {
        Some((window, Side::Right))
    } else {
        None
    }
}

/// The list's two halves in window coordinates: under the toolbar and the
/// column headers' top, above the bottom bars, between the sidebar and the
/// preview pane.
fn halves(window: &NSWindow) -> Option<(NSRect, NSRect)> {
    let key = window as *const NSWindow as usize;
    let published = AREAS.with_borrow(|areas| {
        areas.iter().find(|(window, _)| *window == key).map(|(_, area)| *area)
    });
    let (x0, x1, y0, y1) = match published {
        Some(area) => (
            area.left,
            area.right,
            area.bottom,
            area.height - area.top,
        ),
        None => {
            let area = window.contentLayoutRect();
            let (from, to) = list_span(window)
                .unwrap_or((area.origin.x, area.origin.x + area.size.width));
            (from, to, area.origin.y, area.origin.y + area.size.height)
        }
    };
    let x = x0 + INSET;
    let w = x1 - x0 - 2. * INSET;
    let y = y0 + INSET;
    let h = y1 - y0 - 2. * INSET;
    if w < 4. * GAP || h <= 0. {
        return None;
    }
    let half = (w - GAP) / 2.;
    Some((
        NSRect::new(NSPoint::new(x, y), NSSize::new(half, h)),
        NSRect::new(NSPoint::new(x + half + GAP, y), NSSize::new(half, h)),
    ))
}

/// Where the list starts and ends across the window: past an open sidebar,
/// short of an open preview pane.
fn list_span(window: &NSWindow) -> Option<(f64, f64)> {
    let mtm = MainThreadMarker::new()?;
    let split = window
        .contentViewController()?
        .downcast::<NSSplitViewController>()
        .ok()?;
    let items: Vec<_> = split.splitViewItems().iter().collect();
    let frame = |index: usize| {
        let view = items[index].viewController(mtm).view();
        view.convertRect_toView(view.bounds(), None)
    };
    let width = window.frame().size.width;
    let from = match items.first() {
        Some(first) if items.len() > 1 && !first.isCollapsed() => {
            let f = frame(0);
            f.origin.x + f.size.width
        }
        _ => 0.,
    };
    let to = match items.last() {
        Some(last) if items.len() > 2 && !last.isCollapsed() => frame(items.len() - 1).origin.x,
        _ => width,
    };
    (to > from).then_some((from, to))
}

fn contains(rect: NSRect, at: NSPoint) -> bool {
    at.x >= rect.origin.x
        && at.x < rect.origin.x + rect.size.width
        && at.y >= rect.origin.y
        && at.y < rect.origin.y + rect.size.height
}

/// Opens `source`'s folder on `side` of `target`'s split, then closes `source`.
fn merge(source: usize, target: usize, side: Side, cx: &mut App) {
    let find = |want: usize, cx: &mut App| {
        browser_windows(cx).into_iter().find(|handle| {
            handle
                .update(cx, |_, window, _| {
                    ns_window(window).is_some_and(|ns| Retained::as_ptr(&ns) as usize == want)
                })
                .unwrap_or(false)
        })
    };
    let (Some(from), Some(into)) = (find(source, cx), find(target, cx)) else {
        return;
    };
    // The dragged tab's listing comes along: the new side shows it at once.
    let Ok((shown, seed)) = from.read(cx).map(|demo| (demo.here(), demo.listing_of(demo.here())))
    else {
        return;
    };
    let attached = into.update(cx, |demo, window, cx| {
        demo.attach_split(SharedString::from(shown), seed, side, window, cx);
    });
    if attached.is_ok() {
        // In a tab group this also selects the split tab.
        into.update(cx, |_, window, _| {
            if let Some(ns) = ns_window(window) {
                ns.makeKeyAndOrderFront(None);
            }
        })
        .ok();
        // Hidden now, closed a moment later: work already queued for the
        // window (a sidebar resize, a frame) must not find it freed.
        from.update(cx, |_, window, _| {
            if let Some(ns) = ns_window(window) {
                ns.orderOut(None);
            }
        })
        .ok();
        cx.spawn(async move |cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(300))
                .await;
            cx.update(|cx| {
                from.update(cx, |_, window, _| window.remove_window()).ok();
            });
        })
        .detach();
    }
}

impl FinderDemo {
    /// Shows `shown` on `side` of this window's split, opening the split when
    /// needed; a left drop moves this window's own folder to the right.
    pub(crate) fn attach_split(
        &mut self,
        shown: SharedString,
        seed: Option<crate::data::Folders>,
        side: Side,
        window: &mut gpui::Window,
        cx: &mut gpui::Context<Self>,
    ) {
        crate::latency::begin("drop split");
        let id = crate::data::intern(&shown);
        let opening = self.peer.is_none();
        if opening {
            self.sync_pane_tabs();
            self.toggle_split(window, cx);
            // The dropped tab's pane grows in from the side it was dropped on.
            self.open_split_from(if side == Side::Left { 1. } else { 0. });
        }
        match side {
            Side::Right => {
                if let Some(peer) = self.peer.clone() {
                    peer.update(cx, |peer, cx| {
                        if let Some(seed) = &seed {
                            peer.seed_from(id, seed);
                        }
                        if opening {
                            peer.pane_tabs.clear();
                            peer.sidebar_picked(&Some(shown), window, cx);
                            peer.sync_pane_tabs();
                        } else {
                            peer.open_pane_tab(shown, window, cx);
                        }
                    });
                    let focus = peer.read(cx).focus.clone();
                    window.focus(&focus, cx);
                    self.peer_active = true;
                }
            }
            Side::Left => {
                if let Some(seed) = &seed {
                    self.seed_from(id, seed);
                }
                if opening {
                    // This side's tabs move right with its folder.
                    let (tabs, tab) = (self.pane_tabs.clone(), self.pane_tab);
                    if let Some(peer) = self.peer.clone() {
                        peer.update(cx, |peer, _| {
                            peer.pane_tabs = tabs;
                            peer.pane_tab = tab;
                        });
                    }
                    self.pane_tabs.clear();
                    self.sidebar_picked(&Some(shown), window, cx);
                    self.sync_pane_tabs();
                } else {
                    self.open_pane_tab(shown, window, cx);
                }
                window.focus(&self.focus, cx);
                self.peer_active = false;
            }
        }
        cx.notify();
    }
}
