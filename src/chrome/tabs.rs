use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::CStr;
use std::mem::transmute;

use gpui::{Action, AnyWindowHandle, App, AppContext, AsyncApp, Window};
use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject, Bool, ClassBuilder, Imp, Sel};
use objc2::{ClassType, msg_send, sel};
use objc2_app_kit::{NSApplication, NSView, NSWindow, NSWindowOrderingMode, NSWindowTabbingMode};
use objc2_foundation::{MainThreadMarker, NSSize};
use objc2_quartz_core::CATransaction;

use crate::bridge::appkit::{draw_now, gpui_view, gpui_window};

thread_local! {
    static NEW_TAB: RefCell<Option<(AsyncApp, Box<dyn Action>)>> = const { RefCell::new(None) };
    static INSET: RefCell<HashMap<usize, f64>> = RefCell::new(HashMap::new());
}

const INSET_CLASS: &CStr = c"NGTabBarInsetView";

pub fn window_tabs(window: &Window, action: impl Action, cx: &mut App) {
    let ns_window = gpui_window(window);
    let mtm = MainThreadMarker::from(&*ns_window);
    NSWindow::setAllowsAutomaticWindowTabbing(true, mtm);
    ns_window.setTabbingMode(NSWindowTabbingMode::Automatic);
    NEW_TAB.with_borrow_mut(|slot| *slot = Some((cx.to_async(), action.boxed_clone())));
    restore_appkit_tabs(&ns_window);
    teach_new_tab(mtm);
}

/// Keeps `window` out of AppKit's window tabs, for an app that draws its own:
/// no tab bar, no Window menu tab rows, and "Prefer tabs" in System Settings
/// never folds a new window into another.
pub fn no_window_tabs(window: &Window) {
    let ns_window = gpui_window(window);
    NSWindow::setAllowsAutomaticWindowTabbing(false, MainThreadMarker::from(&*ns_window));
    ns_window.setTabbingMode(NSWindowTabbingMode::Disallowed);
}

pub fn set_trailing_inset(window: &Window, points: f32) {
    let ns_window = gpui_window(window);
    let Some(accessory) = tab_bar_accessory(&ns_window) else {
        return;
    };
    adopt_inset(&accessory);
    let inset = f64::from(points.max(0.));
    let key = Retained::as_ptr(&accessory) as usize;
    if INSET.with_borrow_mut(|insets| insets.insert(key, inset) != Some(inset)) {
        accessory.setNeedsLayout(true);
    }
}

pub fn tab_bar_height(window: &Window) -> f32 {
    tab_bar_accessory(&gpui_window(window))
        .map_or(0., |accessory| accessory.frame().size.height as f32)
}

/// `tab` should open hidden, at `window`'s frame: it joins the group already drawn.
pub fn add_tab(window: AnyWindowHandle, tab: &Window, cx: &mut App) {
    let tab = tab.window_handle();
    cx.spawn(async move |cx: &mut AsyncApp| {
        let host = cx.update_window(window, |_, window, _| gpui_window(window));
        let (Ok(host), Ok(view)) = (host, cx.update_window(tab, |_, tab, _| gpui_view(tab))) else {
            return;
        };
        let Some(tab) = view.window() else {
            return;
        };
        CATransaction::begin();
        host.addTabbedWindow_ordered(&tab, NSWindowOrderingMode::Above);
        tab.makeKeyAndOrderFront(None);
        // Joining the group adds the tab bar; lay out for it before drawing,
        // or the first frame shows the rows where the bar now sits.
        if let Some(content) = tab.contentView() {
            content.layoutSubtreeIfNeeded();
        }
        draw_now(&view);
        CATransaction::commit();
    })
    .detach();
}

// GPUI's window class hides AppKit's tab bar and swallows its actions; put NSWindow's back.
fn restore_appkit_tabs(window: &NSWindow) {
    let base = NSWindow::class();
    let mut class = window.class();
    while let Some(sup) = class.superclass().filter(|sup| *sup != base) {
        class = sup;
    }
    for selector in [
        sel!(addTitlebarAccessoryViewController:),
        sel!(moveTabToNewWindow:),
        sel!(mergeAllWindows:),
        sel!(selectNextTab:),
        sel!(selectPreviousTab:),
    ] {
        let (Some(method), Some(original)) = (
            class.instance_method(selector),
            base.instance_method(selector),
        ) else {
            continue;
        };
        unsafe { objc2::ffi::method_setImplementation(method, original.implementation()) };
    }
    if let Some(method) = class.instance_method(sel!(toggleTabBar:)) {
        let toggle: extern "C" fn(&AnyObject, Sel, *mut AnyObject) = toggle_tab_bar;
        unsafe {
            objc2::ffi::method_setImplementation(
                method,
                transmute::<extern "C" fn(&AnyObject, Sel, *mut AnyObject), Imp>(toggle),
            )
        };
    }
    answer_new_tab(class);
    let validate: extern "C" fn(&AnyObject, Sel, *mut AnyObject) -> Bool = validate_tab_item;
    unsafe {
        add_method(
            class,
            sel!(validateMenuItem:),
            transmute::<extern "C" fn(&AnyObject, Sel, *mut AnyObject) -> Bool, Imp>(validate),
            c"B@:@",
        )
    };
}

unsafe fn add_method(class: &AnyClass, selector: Sel, imp: Imp, types: &CStr) {
    unsafe {
        objc2::ffi::class_addMethod(
            class as *const AnyClass as *mut AnyClass,
            selector,
            imp,
            types.as_ptr(),
        );
    }
}

// GPUI's window enables its tab rows for a lone window; Finder greys them until there are tabs.
extern "C" fn validate_tab_item(this: &AnyObject, _: Sel, item: *mut AnyObject) -> Bool {
    let window = unsafe { &*(this as *const AnyObject).cast::<NSWindow>() };
    let action: Option<Sel> = unsafe { msg_send![item, action] };
    let group = window.tabbedWindows();
    let tabs = group.as_ref().map_or(1, |tabs| tabs.count());
    let merges = || {
        let ours = window.tabbingIdentifier();
        NSApplication::sharedApplication(MainThreadMarker::from(window))
            .windows()
            .iter()
            .filter(|other| other.isVisible() && *other.tabbingIdentifier() == *ours)
            .filter(|other| !std::ptr::eq(&**other, window))
            .any(|other| {
                group
                    .as_ref()
                    .is_none_or(|group| !group.containsObject(&other))
            })
    };
    match action {
        Some(tab)
            if tab == sel!(selectNextTab:)
                || tab == sel!(selectPreviousTab:)
                || tab == sel!(moveTabToNewWindow:) =>
        {
            Bool::new(tabs > 1)
        }
        Some(merge) if merge == sel!(mergeAllWindows:) => Bool::new(merges()),
        _ => unsafe { msg_send![super(this, NSWindow::class()), validateMenuItem: item] },
    }
}

// GPUI turns automatic tabbing off whenever an untabbed window opens, hiding a lone window's bar.
extern "C" fn toggle_tab_bar(this: &AnyObject, _: Sel, sender: *mut AnyObject) {
    let mtm = MainThreadMarker::new().expect("AppKit sends toggleTabBar: on the main thread");
    NSWindow::setAllowsAutomaticWindowTabbing(true, mtm);
    let _: () = unsafe { msg_send![super(this, NSWindow::class()), toggleTabBar: sender] };
}

// AppKit decides whether a tab bar has a New Tab button once, when gpui builds the window.
pub(crate) fn teach_new_tab(mtm: MainThreadMarker) {
    if let Some(delegate) = NSApplication::sharedApplication(mtm).delegate() {
        let delegate: &AnyObject = delegate.as_ref();
        answer_new_tab(delegate.class());
    }
}

fn answer_new_tab(class: &AnyClass) {
    let imp: extern "C" fn(*mut AnyObject, Sel, *mut AnyObject) = new_window_for_tab;
    unsafe {
        add_method(
            class,
            sel!(newWindowForTab:),
            transmute::<extern "C" fn(*mut AnyObject, Sel, *mut AnyObject), Imp>(imp),
            c"v@:@",
        )
    };
}

extern "C" fn new_window_for_tab(_: *mut AnyObject, _: Sel, _: *mut AnyObject) {
    NEW_TAB.with_borrow(|slot| {
        if let Some((cx, action)) = slot {
            let action = action.boxed_clone();
            // Deferred: this fires inside AppKit's event dispatch.
            cx.spawn(async move |cx: &mut AsyncApp| {
                cx.update(|cx| cx.dispatch_action(&*action));
            })
            .detach();
        }
    });
}

fn tab_bar_accessory(window: &NSWindow) -> Option<Retained<NSView>> {
    window
        .titlebarAccessoryViewControllers()
        .iter()
        .map(|controller| controller.view())
        .find(|view| tab_bar(view).is_some())
}

fn tab_bar(accessory: &NSView) -> Option<Retained<NSView>> {
    accessory
        .subviews()
        .iter()
        .find(|view| view.class().name() == c"NSTabBar")
}

// AppKit resizes the bar to the whole titlebar on every resize and tab change.
fn adopt_inset(accessory: &NSView) {
    if accessory.class().name() == INSET_CLASS {
        return;
    }
    let subclass = match AnyClass::get(INSET_CLASS) {
        Some(existing) => existing,
        None => {
            let mut builder = ClassBuilder::new(INSET_CLASS, accessory.class())
                .expect("no other class in this process is named NGTabBarInsetView");
            unsafe {
                builder.add_method(
                    sel!(layout),
                    inset_layout as extern "C" fn(*mut AnyObject, Sel),
                );
                builder.add_method(
                    sel!(resizeSubviewsWithOldSize:),
                    inset_resize as extern "C" fn(*mut AnyObject, Sel, NSSize),
                );
            }
            builder.register()
        }
    };
    unsafe { AnyObject::set_class(&*(accessory as *const NSView).cast::<AnyObject>(), subclass) };
}

fn accessory_imp(selector: Sel) -> Imp {
    AnyClass::get(INSET_CLASS)
        .and_then(AnyClass::superclass)
        .and_then(|base| base.instance_method(selector))
        .expect("NGTabBarInsetView is only ever registered over the accessory's own class")
        .implementation()
}

extern "C" fn inset_layout(view: *mut AnyObject, selector: Sel) {
    let base: extern "C" fn(*mut AnyObject, Sel) =
        unsafe { std::mem::transmute(accessory_imp(selector)) };
    base(view, selector);
    apply_inset(view);
}

extern "C" fn inset_resize(view: *mut AnyObject, selector: Sel, old: NSSize) {
    let base: extern "C" fn(*mut AnyObject, Sel, NSSize) =
        unsafe { std::mem::transmute(accessory_imp(selector)) };
    base(view, selector, old);
    apply_inset(view);
}

fn apply_inset(view: *mut AnyObject) {
    let Some(inset) = INSET.with_borrow(|insets| insets.get(&(view as usize)).copied()) else {
        return;
    };
    let accessory = unsafe { &*view.cast::<NSView>() };
    let Some(bar) = tab_bar(accessory) else {
        return;
    };
    let mut frame = bar.frame();
    let width = (accessory.bounds().size.width - inset).max(0.);
    if frame.origin.x == 0. && frame.size.width == width {
        return;
    }
    frame.origin.x = 0.;
    frame.size.width = width;
    bar.setFrame(frame);
}
