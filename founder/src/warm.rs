//! Work the first key press after launch would otherwise wait on, done ahead
//! of it while the app is idle. (This used to also keep hidden spare windows
//! for new tabs; tabs are drawn in the window now and need none.)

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
