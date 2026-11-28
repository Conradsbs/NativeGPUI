//! The windows come back as they were when the app quit: each window's
//! frame, view, tabs and split. The session is kept current while the app
//! runs (so a logout or restart that ends the app without a quit keeps it
//! too), which also forgets a window as soon as it closes. Quit's ⌥
//! alternate, "Quit and Close All Windows", forgets them all.

use std::cell::{Cell, RefCell};
use std::path::Path;
use std::ptr::NonNull;
use std::time::Duration;

use block2::StackBlock;
use gpui::{AnyWindowHandle, App, Bounds, WindowBounds, point, px, size};
use objc2::runtime::AnyObject;
use objc2::sel;
use objc2_app_kit::{
    NSMenuDidSendActionNotification, NSMenuItem, NSMenuWillSendActionNotification,
};
use objc2_foundation::{
    NSArray, NSDictionary, NSNotification, NSNotificationCenter, NSNumber, NSProcessInfo, NSString,
};

use crate::data::intern;
use crate::frame::ns_window;
use crate::prefs::defaults;
use crate::chrome::pane_tabs::PaneTab;
use crate::finder_window;
use crate::navigate::browser_windows;

const KEPT: &str = "ng.finder.kept";
const ALWAYS_KEEPS: &str = "NSQuitAlwaysKeepsWindows";
/// Changes closer together than this are kept once.
const SETTLE: Duration = Duration::from_millis(800);

thread_local! {
    static QUIT_ALTERNATE: Cell<Option<bool>> = const { Cell::new(None) };
    /// A keep is already waiting out `SETTLE`.
    static PENDING: Cell<bool> = const { Cell::new(false) };
    /// The app is quitting: what it kept then is final.
    static QUITTING: Cell<bool> = const { Cell::new(false) };
    /// The lines last kept, so an unchanged session writes nothing.
    static WRITTEN: RefCell<Option<Vec<String>>> = const { RefCell::new(None) };
}

struct Kept {
    group: usize,
    /// A split's right side: its share of the width, and whether it was the side in use.
    right: Option<(f32, bool)>,
    selected: bool,
    view: usize,
    bounds: WindowBounds,
    folder: &'static str,
}

/// AppKit's own launch restore would order a reopened tab's host window back in beside its group.
/// Quitting keeps the windows whatever System Settings says for other apps,
/// so Quit's ⌥ alternate reads "Quit and Close All Windows".
pub(crate) fn skip_appkit_restore() {
    let key = NSString::from_str("ApplePersistenceIgnoreState");
    let yes = NSNumber::new_bool(true);
    let ignore = NSDictionary::from_slices(&[&*key], &[&*yes as &AnyObject]);
    let defaults = defaults();
    unsafe { defaults.registerDefaults(&ignore) };
    // The app's own domain, above the global one System Settings writes.
    let always = NSString::from_str(ALWAYS_KEEPS);
    if !defaults.boolForKey(&always) {
        defaults.setBool_forKey(true, &always);
    }
}

/// Something a session is made of may have changed: keep the windows as they
/// are once changes settle.
pub(crate) fn touch(cx: &mut App) {
    if PENDING.replace(true) || QUITTING.get() {
        return;
    }
    cx.spawn(async move |cx| {
        cx.background_executor().timer(SETTLE).await;
        cx.update(|cx| {
            PENDING.set(false);
            if !QUITTING.get() {
                save(cx);
            }
        });
    })
    .detach();
}

/// Quit's ⌥ alternate, added by AppKit, inverts `NSQuitAlwaysKeepsWindows` and sends `terminate:`.
pub(crate) fn follow_quit(cx: &mut App) {
    let center = NSNotificationCenter::defaultCenter();
    let sending = StackBlock::new(|note: NonNull<NSNotification>| {
        let item = unsafe { note.as_ref() }
            .userInfo()
            .and_then(|info| info.objectForKey(&NSString::from_str("MenuItem")))
            .and_then(|item| item.downcast::<NSMenuItem>().ok());
        if let Some(item) = item.filter(|item| item.action() == Some(sel!(terminate:))) {
            QUIT_ALTERNATE.set(Some(item.isAlternate()));
            // Otherwise `terminate:` may kill the app without ever running `on_app_quit`.
            NSProcessInfo::processInfo().disableSuddenTermination();
        }
    })
    .copy();
    let sent = StackBlock::new(|_: NonNull<NSNotification>| {
        if QUIT_ALTERNATE.take().is_some() {
            NSProcessInfo::processInfo().enableSuddenTermination();
        }
    })
    .copy();
    for (name, block) in [
        (unsafe { NSMenuWillSendActionNotification }, &sending),
        (unsafe { NSMenuDidSendActionNotification }, &sent),
    ] {
        let observer = unsafe {
            center.addObserverForName_object_queue_usingBlock(Some(name), None, None, block)
        };
        std::mem::forget(observer);
    }
    // A closed window is forgotten.
    cx.on_window_closed(|cx, _| touch(cx)).detach();
    cx.on_app_quit(|cx| {
        crate::shared_selection::clear();
        QUITTING.set(true);
        let always = defaults().boolForKey(&NSString::from_str(ALWAYS_KEEPS));
        if always != QUIT_ALTERNATE.get().unwrap_or(false) {
            save(cx);
        } else {
            clear();
        }
        defaults().synchronize();
        async {}
    })
    .detach();
}

pub(crate) fn reopen(cx: &mut App) -> bool {
    let kept: Vec<Kept> = defaults()
        .stringArrayForKey(&NSString::from_str(KEPT))
        .map(|lines| {
            lines
                .iter()
                .filter_map(|line| parse(&line.to_string()))
                .collect()
        })
        .unwrap_or_default();
    clear();
    let mut groups: Vec<Vec<Kept>> = Vec::new();
    for mut kept in kept
        .into_iter()
        .filter(|kept| !kept.folder.starts_with('/') || Path::new(kept.folder).exists())
    {
        // A Google Drive with a kept sign-in is there from launch; other servers need connecting.
        if crate::remote::is_remote(kept.folder) && !crate::remote::is_connected(kept.folder) {
            kept.folder = crate::locations::COMPUTER;
        }
        match groups.last_mut() {
            Some(group) if group[0].group == kept.group => group.push(kept),
            _ => groups.push(vec![kept]),
        }
    }
    if groups.is_empty() {
        return false;
    }
    // One window per group, its lines its tabs (older launches kept one line
    // per AppKit window tab, which come back as tabs the same way); a split's
    // right side's lines follow its left side's.
    let mut fronts: Vec<AnyWindowHandle> = Vec::new();
    for group in groups.into_iter().rev() {
        let bounds = group[0].bounds;
        let (mut left, mut right): (Vec<Kept>, Vec<Kept>) =
            group.into_iter().partition(|kept| kept.right.is_none());
        if left.is_empty() {
            std::mem::swap(&mut left, &mut right);
        }
        let side = |tabs: &[Kept]| {
            let active = tabs.iter().position(|kept| kept.selected).unwrap_or(0);
            let shown: Vec<PaneTab> = tabs.iter().map(|kept| PaneTab::fresh(kept.folder)).collect();
            (shown, active, tabs[active].view, tabs[active].folder)
        };
        let (tabs, active, view, folder) = side(&left);
        let split = (!right.is_empty()).then(|| (side(&right), right[0].right.unwrap_or((0.5, false))));
        let handle = finder_window(folder, bounds, false, true, cx);
        handle
            .update(cx, |demo, window, cx| {
                if demo.view != view {
                    demo.browse_as(view, window, cx);
                }
                if tabs.len() > 1 {
                    demo.take_tabs(tabs, active, window, cx);
                }
                let Some(((tabs, active, view, _), (share, in_use))) = split else {
                    return;
                };
                demo.toggle_split(window, cx);
                let Some(peer) = demo.peer.clone() else {
                    return;
                };
                peer.update(cx, |pane, cx| {
                    if pane.view != view {
                        pane.browse_as(view, window, cx);
                    }
                    pane.take_tabs(tabs, active, window, cx);
                });
                demo.peer_frac = share.clamp(0.1, 0.9);
                // The side in use takes the focus (the new pane would keep it otherwise).
                if in_use {
                    // Not `activate_pane` on the pane: it updates this host, leased here.
                    demo.peer_active = true;
                    let focus = peer.read(cx).focus.clone();
                    window.focus(&focus, cx);
                } else {
                    demo.activate_pane(window, cx);
                }
                // The pane titled the window for its own folder on arrival;
                // the next frame names the side in use.
                demo.titled.clear();
            })
            .ok();
        fronts.push(handle.into());
    }
    cx.spawn(async move |cx| {
        for front in fronts {
            front
                .update(cx, |_, window, _| {
                    if let Some(window) = ns_window(window) {
                        window.makeKeyAndOrderFront(None);
                    }
                })
                .ok();
        }
    })
    .detach();
    true
}

fn save(cx: &mut App) {
    // Front to back: each window a group, each of its tabs a line, a split's
    // right side's tabs after its left side's, their group marked
    // `r<share>` (`R<share>` when that side was in use).
    let mut lines = Vec::new();
    for (group, handle) in browser_windows(cx).into_iter().enumerate() {
        let read = handle.update(cx, |demo, window, cx| {
            let (state, bounds) = match window.window_bounds() {
                WindowBounds::Windowed(bounds) => ("w", bounds),
                WindowBounds::Maximized(bounds) => ("m", bounds),
                WindowBounds::Fullscreen(bounds) => ("f", bounds),
            };
            let line = |group: &str, selected: bool, view: usize, folder: &str| {
                format!(
                    "{group}\t{}\t{view}\t{state}\t{}\t{}\t{}\t{}\t{folder}",
                    u8::from(selected),
                    f32::from(bounds.origin.x),
                    f32::from(bounds.origin.y),
                    f32::from(bounds.size.width),
                    f32::from(bounds.size.height),
                )
            };
            let (tabs, active) = demo.kept_tabs();
            let mut lines: Vec<String> = (tabs.into_iter().enumerate())
                .map(|(index, folder)| line(&group.to_string(), index == active, demo.view, folder))
                .collect();
            if let Some(peer) = demo.peer.clone() {
                let side = format!(
                    "{group}{}{}",
                    if demo.peer_active { 'R' } else { 'r' },
                    demo.split_target()
                );
                let (tabs, active, view) = peer.update(cx, |pane, _| {
                    let (tabs, active) = pane.kept_tabs();
                    (tabs, active, pane.view)
                });
                lines.extend(
                    (tabs.into_iter().enumerate())
                        .map(|(index, folder)| line(&side, index == active, view, folder)),
                );
            }
            lines
        });
        lines.extend(read.unwrap_or_default());
    }
    let unchanged = WRITTEN.with_borrow(|written| written.as_ref() == Some(&lines));
    if unchanged {
        return;
    }
    let defaults = defaults();
    if lines.is_empty() {
        // No window left: the next launch opens a new one.
        defaults.removeObjectForKey(&NSString::from_str(KEPT));
    } else {
        let kept: Vec<_> = lines.iter().map(|line| NSString::from_str(line)).collect();
        let kept = NSArray::from_retained_slice(&kept);
        unsafe { defaults.setObject_forKey(Some(&kept), &NSString::from_str(KEPT)) };
    }
    WRITTEN.set(Some(lines));
}

fn parse(line: &str) -> Option<Kept> {
    let mut fields = line.splitn(9, '\t');
    let mut next = || fields.next();
    let group = next()?;
    let (group, right) = match group.find(['r', 'R']) {
        Some(at) => {
            let share = group[at + 1..].parse::<f32>().ok().filter(|share| share.is_finite())?;
            (&group[..at], Some((share, group[at..].starts_with('R'))))
        }
        None => (group, None),
    };
    let group = group.parse().ok()?;
    let selected = next()? == "1";
    let view = next()?.parse().ok()?;
    let state = next()?;
    let mut number = || next()?.parse::<f32>().ok();
    let bounds = Bounds {
        origin: point(px(number()?), px(number()?)),
        size: size(px(number()?), px(number()?)),
    };
    let bounds = match state {
        "m" => WindowBounds::Maximized(bounds),
        "f" => WindowBounds::Fullscreen(bounds),
        _ => WindowBounds::Windowed(bounds),
    };
    Some(Kept {
        group,
        right,
        selected,
        view,
        bounds,
        folder: intern(next()?),
    })
}

fn clear() {
    let defaults = defaults();
    defaults.removeObjectForKey(&NSString::from_str(KEPT));
    defaults.synchronize();
    WRITTEN.set(None);
}
