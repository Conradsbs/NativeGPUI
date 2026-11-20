//! A new tab is a whole window: building its sidebar, first frame and listing
//! takes far longer than a tab may. Two spare tabs wait, built and hidden, at
//! the folder new tabs open to; a new tab only attaches one (pointed at another
//! folder first when it must be), and the used one is rebuilt once the app has
//! been quiet for a moment.

use std::cell::{Cell, RefCell};
use std::time::Duration;

use gpui::{AnyWindowHandle, App, WindowBounds, WindowHandle};

use crate::app::FinderDemo;
use crate::data::Folders;
use crate::frame::ns_window;

/// Spares kept ready: five, so a quick run of ⌘T stays instant tab after tab
/// (each costs about as much memory as an open tab).
const KEPT: usize = 5;
/// Building a spare holds the main thread for a moment: start once new tabs
/// pause, so it doesn't land under the next ⌘T of a run...
const REWARM_AFTER: Duration = Duration::from_millis(700);
/// ...then the rest one at a time, with the main thread free in between.
const NEXT_AFTER: Duration = Duration::from_millis(120);

thread_local! {
    static SPARES: RefCell<Vec<(WindowHandle<FinderDemo>, &'static str)>> =
        const { RefCell::new(Vec::new()) };
    /// Bumped by every request to rebuild: only the latest one builds.
    static WANTED: Cell<u64> = const { Cell::new(0) };
}

/// A hidden spare is no window the user has: lists of open windows skip it.
pub(crate) fn is_spare(window: AnyWindowHandle) -> bool {
    SPARES.with_borrow(|spares| {
        spares
            .iter()
            .any(|(handle, _)| AnyWindowHandle::from(*handle) == window)
    })
}

/// A spare showing `target`, or any spare pointed at `target` (seeded from
/// `seed`, the opening window's listing, when it has one). It stops being spare.
pub(crate) fn take(
    target: &'static str,
    seed: impl FnOnce() -> Option<Folders>,
    cx: &mut App,
) -> Option<WindowHandle<FinderDemo>> {
    let alive = cx.windows();
    let (handle, shows) = SPARES.with_borrow_mut(|spares| {
        spares.retain(|(handle, _)| alive.contains(&AnyWindowHandle::from(*handle)));
        let at = spares
            .iter()
            .position(|(_, shows)| *shows == target)
            .or_else(|| (!spares.is_empty()).then_some(0))?;
        Some(spares.remove(at))
    })?;
    if shows != target {
        let seed = seed();
        handle
            .update(cx, |demo, window, cx| {
                if target.starts_with("tag:") || target == crate::search::RECENTS {
                    demo.show_tag(target, window, cx);
                    return;
                }
                if let Some(seed) = &seed {
                    demo.seed_from(target, seed);
                }
                demo.history = vec![target];
                demo.at = 0;
                demo.arrive(window, cx);
            })
            .ok()?;
    }
    Some(handle)
}

/// Builds one spare for `target`, unless enough are waiting.
pub(crate) fn warm(target: &'static str, bounds: WindowBounds, cx: &mut App) {
    let alive = cx.windows();
    let count = SPARES.with_borrow_mut(|spares| {
        spares.retain(|(handle, _)| alive.contains(&AnyWindowHandle::from(*handle)));
        spares.len()
    });
    if count >= KEPT {
        return;
    }
    let listing = target.starts_with("tag:") || target == crate::search::RECENTS;
    let start = if listing { crate::data::intern_path(&crate::home()) } else { target };
    let built = std::time::Instant::now();
    let handle = crate::open_finder_tab(start, bounds, cx);
    crate::latency::note("spare", built.elapsed().as_secs_f64() * 1000.);
    handle
        .update(cx, |demo, window, cx| {
            if listing {
                demo.show_tag(target, window, cx);
            }
            if let Some(ns) = ns_window(window) {
                ns.setExcludedFromWindowsMenu(true);
            }
        })
        .ok();
    SPARES.with_borrow_mut(|spares| spares.push((handle, target)));
    if count + 1 < KEPT {
        schedule(target, bounds, NEXT_AFTER, cx);
    }
}

/// Rebuilds the spares once new tabs pause for a moment.
pub(crate) fn warm_later(target: &'static str, bounds: WindowBounds, cx: &mut App) {
    schedule(target, bounds, REWARM_AFTER, cx);
}

/// Builds a spare after `after`, unless a newer request came in meanwhile.
fn schedule(target: &'static str, bounds: WindowBounds, after: Duration, cx: &mut App) {
    let wanted = WANTED.get() + 1;
    WANTED.set(wanted);
    cx.spawn(async move |cx| {
        cx.background_executor().timer(after).await;
        if WANTED.get() == wanted {
            cx.update(|cx| warm(target, bounds, cx));
        }
    })
    .detach();
}

/// Gives a taken spare back to the user: listed again like any window.
pub(crate) fn adopt(window: &gpui::Window) {
    if let Some(ns) = ns_window(window) {
        ns.setExcludedFromWindowsMenu(false);
    }
}

/// The first shortcut after launch pays for AppKit filling and validating
/// every menu (their symbols, their titles) before it runs: ⌘T or ⌘⌥V took
/// 100–300 ms the first time, 10 ms after. Done once while the app is idle,
/// with a key no menu answers, the first real shortcut is as fast as the rest.
pub(crate) fn warm_menus() {
    use objc2::runtime::AnyObject;
    use objc2::{msg_send, sel};
    use objc2_app_kit::{NSApplication, NSEvent};
    use objc2_foundation::MainThreadMarker;

    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    let Some(bar) = NSApplication::sharedApplication(mtm).mainMenu() else {
        return;
    };
    for item in bar.itemArray().iter() {
        let Some(menu) = item.submenu() else {
            continue;
        };
        if let Some(delegate) = menu.delegate() {
            let delegate: &AnyObject = delegate.as_ref();
            let answers: bool = unsafe { msg_send![delegate, respondsToSelector: sel!(menuNeedsUpdate:)] };
            if answers {
                let _: () = unsafe { msg_send![delegate, menuNeedsUpdate: &*menu] };
            }
        }
        menu.update();
    }
    // ⌃⌥⌘F19, bound to nothing, made from a real system key event: only an
    // event with one walks the path a key press takes, which fills the Window
    // menu's tiling items and their symbols the first time (the slow part).
    unsafe {
        let source = std::ptr::null_mut();
        let key = CGEventCreateKeyboardEvent(source, 80, true);
        if key.is_null() {
            return;
        }
        // Command | Option | Control.
        CGEventSetFlags(key, (1 << 20) | (1 << 19) | (1 << 18));
        let event: Option<objc2::rc::Retained<NSEvent>> =
            msg_send![objc2::class!(NSEvent), eventWithCGEvent: key];
        CFRelease(key);
        if let Some(event) = event {
            bar.performKeyEquivalent(&event);
        }
    }
}

#[link(name = "Carbon", kind = "framework")]
unsafe extern "C" {
    fn TISCopyCurrentKeyboardInputSource() -> *mut std::ffi::c_void;
    fn TISGetInputSourceProperty(
        source: *mut std::ffi::c_void,
        key: *const std::ffi::c_void,
    ) -> *const std::ffi::c_void;
    static kTISPropertyInputSourceLanguages: *const std::ffi::c_void;
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFRelease(object: *const std::ffi::c_void);
}

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGEventCreateKeyboardEvent(
        source: *mut std::ffi::c_void,
        key: u16,
        down: bool,
    ) -> *mut std::ffi::c_void;
    fn CGEventSetFlags(event: *mut std::ffi::c_void, flags: u64);
}

/// The first key a window takes makes AppKit ask the input source for its
/// languages, which loads the locale data (0.1–0.6 s, once per launch) before
/// the key is handled. Asked here first, off the main thread, at launch.
pub(crate) fn warm_input_source() {
    std::thread::spawn(|| unsafe {
        let source = TISCopyCurrentKeyboardInputSource();
        if source.is_null() {
            return;
        }
        TISGetInputSourceProperty(source, kTISPropertyInputSourceLanguages);
        CFRelease(source);
    });
}
