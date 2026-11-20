//! Raycast commands and scripts ask Finder for the selected files or the open
//! folder; when cbx finder is the app in front, they read this instead: the
//! folder and selection of the window in use, kept current in
//! ~/Library/Application Support/Founder/selection.json as
//! `{"pid": …, "frontmost": true, "folder": "/…", "selection": ["/…", …]}`
//! (`frontmost`: cbx finder is the app in front). Written off the main
//! thread, removed when the app quits. Raycast's extensions get it through
//! `raycast_bridge`.
//!
//! Any other app or script can ask it directly, as it would ask Finder:
//! `tell application id "com.conradbaulig.cbxfinder" to get selection` (or
//! `insertion location`), from the dictionary in assets/cbxfinder.sdef.

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

/// Changes closer together than this are written once.
const SETTLE: Duration = Duration::from_millis(30);

thread_local! {
    /// The last folder and selection revision written, so unchanged frames cost nothing.
    static SENT: Cell<Option<(&'static str, u64)>> = const { Cell::new(None) };
    /// The same, for AppleScript to read on the main thread.
    static SHOWN: RefCell<(Option<PathBuf>, Vec<PathBuf>)> = const { RefCell::new((None, Vec::new())) };
    /// cbx finder is the app in front.
    static FRONT: Cell<bool> = const { Cell::new(true) };
}

pub(crate) fn file() -> PathBuf {
    crate::home().join("Library/Application Support/Founder/selection.json")
}

fn writer() -> &'static Mutex<Sender<String>> {
    static WRITER: OnceLock<Mutex<Sender<String>>> = OnceLock::new();
    WRITER.get_or_init(|| {
        let (send, receive) = channel();
        std::thread::Builder::new()
            .name("shared-selection".into())
            .spawn(move || run(receive))
            .expect("spawn shared-selection thread");
        Mutex::new(send)
    })
}

/// The window in use shows `here` with the selection at revision `rev`;
/// `picks` lists the selected paths (asked only when something changed).
pub(crate) fn report(here: &'static str, rev: u64, picks: impl FnOnce() -> Vec<PathBuf>) {
    if SENT.get() == Some((here, rev)) {
        return;
    }
    SENT.set(Some((here, rev)));
    let picks = picks();
    // Recents, tags and servers aren't folders: the first selected item's is.
    let folder = if here.starts_with('/') && !crate::remote::is_remote(here) {
        Some(PathBuf::from(here))
    } else {
        picks.first().and_then(|pick| pick.parent()).map(Path::to_path_buf)
    };
    SHOWN.set((folder, picks));
    write();
}

/// Writes what the window in use shows, as last reported.
fn write() {
    let text = |path: &Path| json_string(&path.to_string_lossy());
    let json = SHOWN.with_borrow(|(folder, picks)| {
        format!(
            "{{\"pid\": {}, \"frontmost\": {}, \"folder\": {}, \"selection\": [{}]}}\n",
            std::process::id(),
            FRONT.get(),
            folder.as_deref().map_or("null".into(), text),
            picks.iter().map(|pick| text(pick)).collect::<Vec<_>>().join(", "),
        )
    });
    if let Ok(send) = writer().lock() {
        send.send(json).ok();
    }
}

/// Keeps `frontmost` true exactly while cbx finder is the app in front: a
/// reader then knows whose selection the user means without asking around.
pub(crate) fn follow_front() {
    use block2::StackBlock;
    use objc2_app_kit::{
        NSApplication, NSApplicationDidBecomeActiveNotification,
        NSApplicationDidResignActiveNotification,
    };
    use objc2_foundation::{MainThreadMarker, NSNotification, NSNotificationCenter};
    use std::ptr::NonNull;

    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    FRONT.set(NSApplication::sharedApplication(mtm).isActive());
    for (name, front) in [
        (unsafe { NSApplicationDidBecomeActiveNotification }, true),
        (unsafe { NSApplicationDidResignActiveNotification }, false),
    ] {
        let block = StackBlock::new(move |_: NonNull<NSNotification>| {
            if FRONT.replace(front) != front && SENT.get().is_some() {
                write();
            }
        })
        .copy();
        let observer = unsafe {
            NSNotificationCenter::defaultCenter().addObserverForName_object_queue_usingBlock(
                Some(name),
                None,
                None,
                &block,
            )
        };
        std::mem::forget(observer);
    }
}

/// The app is quitting: nothing is in use any more.
pub(crate) fn clear() {
    std::fs::remove_file(file()).ok();
}

fn run(jobs: Receiver<String>) {
    let path = file();
    let temp = path.with_extension("json.tmp");
    while let Ok(mut json) = jobs.recv() {
        while let Ok(next) = jobs.recv_timeout(SETTLE) {
            json = next;
        }
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).ok();
        }
        // Whole or not at all: a reader never sees half a file.
        if std::fs::write(&temp, &json).is_ok() {
            std::fs::rename(&temp, &path).ok();
        }
    }
}

fn json_string(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Answers AppleScript's `selection` and `insertion location` (the sdef's
/// `cbxSelection` and `cbxInsertionLocation` keys), which AppKit's scripting
/// asks the app delegate for once it says it handles them.
pub(crate) fn answer_scripts() {
    use objc2::runtime::{AnyClass, AnyObject, Imp};
    use objc2_app_kit::NSApplication;
    use objc2_foundation::MainThreadMarker;

    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    let Some(delegate) = NSApplication::sharedApplication(mtm).delegate() else {
        return;
    };
    let delegate: &AnyObject = delegate.as_ref();
    let class: &AnyClass = delegate.class();
    let add = |name: &std::ffi::CStr, imp: Imp, types: &std::ffi::CStr| unsafe {
        objc2::ffi::class_addMethod(
            class as *const AnyClass as *mut AnyClass,
            objc2::runtime::Sel::register(name),
            imp,
            types.as_ptr(),
        );
    };
    unsafe {
        add(
            c"application:delegateHandlesKey:",
            std::mem::transmute::<HandlesKey, Imp>(handles_key),
            c"B@:@@",
        );
        add(c"cbxSelection", std::mem::transmute::<Getter, Imp>(script_selection), c"@@:");
        add(c"cbxInsertionLocation", std::mem::transmute::<Getter, Imp>(script_folder), c"@@:");
    }
}

type HandlesKey = extern "C" fn(
    &objc2::runtime::AnyObject,
    objc2::runtime::Sel,
    *mut objc2::runtime::AnyObject,
    *mut objc2_foundation::NSString,
) -> objc2::runtime::Bool;
type Getter = extern "C" fn(&objc2::runtime::AnyObject, objc2::runtime::Sel) -> *mut objc2::runtime::AnyObject;

extern "C" fn handles_key(
    _: &objc2::runtime::AnyObject,
    _: objc2::runtime::Sel,
    _: *mut objc2::runtime::AnyObject,
    key: *mut objc2_foundation::NSString,
) -> objc2::runtime::Bool {
    let key = unsafe { key.as_ref() }.map(|key| key.to_string());
    objc2::runtime::Bool::new(matches!(key.as_deref(), Some("cbxSelection" | "cbxInsertionLocation")))
}

fn file_url(path: &Path) -> objc2::rc::Retained<objc2_foundation::NSURL> {
    objc2_foundation::NSURL::fileURLWithPath(&objc2_foundation::NSString::from_str(&path.to_string_lossy()))
}

extern "C" fn script_selection(_: &objc2::runtime::AnyObject, _: objc2::runtime::Sel) -> *mut objc2::runtime::AnyObject {
    let urls: Vec<_> = SHOWN.with_borrow(|(_, picks)| picks.iter().map(|pick| file_url(pick)).collect());
    let array = objc2_foundation::NSArray::from_retained_slice(&urls);
    objc2::rc::Retained::autorelease_return(objc2::rc::Retained::into_super(array).into_super())
}

extern "C" fn script_folder(_: &objc2::runtime::AnyObject, _: objc2::runtime::Sel) -> *mut objc2::runtime::AnyObject {
    match SHOWN.with_borrow(|(folder, _)| folder.as_deref().map(file_url)) {
        Some(url) => objc2::rc::Retained::autorelease_return(objc2::rc::Retained::into_super(url).into_super()),
        None => std::ptr::null_mut(),
    }
}
