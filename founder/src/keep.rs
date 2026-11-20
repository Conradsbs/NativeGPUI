use std::cell::Cell;
use std::path::Path;
use std::ptr::NonNull;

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

thread_local! {
    static QUIT_ALTERNATE: Cell<Option<bool>> = const { Cell::new(None) };
}

struct Kept {
    group: usize,
    selected: bool,
    view: usize,
    bounds: WindowBounds,
    folder: &'static str,
}

/// AppKit's own launch restore would order a reopened tab's host window back in beside its group.
pub(crate) fn skip_appkit_restore() {
    let key = NSString::from_str("ApplePersistenceIgnoreState");
    let yes = NSNumber::new_bool(true);
    let ignore = NSDictionary::from_slices(&[&*key], &[&*yes as &AnyObject]);
    unsafe { defaults().registerDefaults(&ignore) };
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
    cx.on_app_quit(|cx| {
        crate::shared_selection::clear();
        let always = defaults().boolForKey(&NSString::from_str("NSQuitAlwaysKeepsWindows"));
        if always != QUIT_ALTERNATE.get().unwrap_or(false) {
            save(cx);
        } else {
            clear();
        }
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
        if crate::remote::is_remote(kept.folder) {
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
    // per AppKit window tab, which come back as tabs the same way).
    let mut fronts: Vec<AnyWindowHandle> = Vec::new();
    for group in groups.iter().rev() {
        let bounds = group[0].bounds;
        let active = group.iter().position(|kept| kept.selected).unwrap_or(0);
        let handle = finder_window(group[active].folder, bounds, false, true, cx);
        let tabs: Vec<PaneTab> = group.iter().map(|kept| PaneTab::fresh(kept.folder)).collect();
        let view = group[active].view;
        handle
            .update(cx, |demo, window, cx| {
                if demo.view != view {
                    demo.browse_as(view, window, cx);
                }
                if tabs.len() > 1 {
                    demo.take_tabs(tabs, active, window, cx);
                }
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
    // Front to back: each window a group, each of its tabs a line.
    let mut lines = Vec::new();
    for (group, handle) in browser_windows(cx).into_iter().enumerate() {
        let read = handle.update(cx, |demo, window, _| {
            let (state, bounds) = match window.window_bounds() {
                WindowBounds::Windowed(bounds) => ("w", bounds),
                WindowBounds::Maximized(bounds) => ("m", bounds),
                WindowBounds::Fullscreen(bounds) => ("f", bounds),
            };
            let (tabs, active) = demo.kept_tabs();
            tabs.into_iter()
                .enumerate()
                .map(|(index, folder)| {
                    format!(
                        "{group}\t{}\t{}\t{state}\t{}\t{}\t{}\t{}\t{folder}",
                        u8::from(index == active),
                        demo.view,
                        f32::from(bounds.origin.x),
                        f32::from(bounds.origin.y),
                        f32::from(bounds.size.width),
                        f32::from(bounds.size.height),
                    )
                })
                .collect::<Vec<_>>()
        });
        lines.extend(read.unwrap_or_default());
    }
    let lines: Vec<_> = lines.iter().map(|line| NSString::from_str(line)).collect();
    let lines = NSArray::from_retained_slice(&lines);
    let defaults = defaults();
    unsafe { defaults.setObject_forKey(Some(&lines), &NSString::from_str(KEPT)) };
    defaults.synchronize();
}

fn parse(line: &str) -> Option<Kept> {
    let mut fields = line.splitn(9, '\t');
    let mut next = || fields.next();
    let group = next()?.parse().ok()?;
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
}
