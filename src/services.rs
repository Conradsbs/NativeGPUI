use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::time::Instant;

use gpui::Window;
use objc2::rc::{Retained, Weak};
use objc2::runtime::{AnyClass, AnyObject, Bool, Imp, ProtocolObject, Sel};
use objc2::{ClassType, DefinedClass, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{
    NSApplication, NSPasteboard, NSPasteboardTypeFileURL, NSPasteboardWriting, NSWindow,
};
use objc2_foundation::{
    MainThreadMarker, NSAppleEventDescriptor, NSAppleEventManager, NSArray, NSCopying, NSData,
    NSObject, NSString, NSURL,
};

use crate::bridge::appkit::gpui_window;

const CORE_EVENTS: u32 = u32::from_be_bytes(*b"core");
const GET_DATA: u32 = u32::from_be_bytes(*b"getd");
const DIRECT_OBJECT: u32 = u32::from_be_bytes(*b"----");
const OBJECT_SPECIFIER: u32 = u32::from_be_bytes(*b"obj ");
const WANT: u32 = u32::from_be_bytes(*b"want");
const KEY_DATA: u32 = u32::from_be_bytes(*b"seld");
const SELECTION: u32 = u32::from_be_bytes(*b"sele");
const CURRENT_SELECTION: u32 = u32::from_be_bytes(*b"csel");
const AE_RESULT: u32 = u32::from_be_bytes(*b"ans ");
const ERROR_NUMBER: u32 = u32::from_be_bytes(*b"errn");
const NOT_HANDLED: i32 = -1728;
const TYPE_FILE_URL: u32 = u32::from_be_bytes(*b"furl");

struct RequestorIvars {
    files: RefCell<Vec<PathBuf>>,
}

struct Held {
    window: Weak<NSWindow>,
    requestor: Retained<Requestor>,
    last_key: Cell<Instant>,
}

define_class!(
    // AppKit ignores `writeSelectionToPasteboard:types:` added to GPUI's window itself.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "NGServicesRequestor"]
    #[ivars = RequestorIvars]
    struct Requestor;

    impl Requestor {
        #[unsafe(method(writeSelectionToPasteboard:types:))]
        fn write_selection(&self, board: &NSPasteboard, _types: *mut AnyObject) -> Bool {
            let urls: Vec<Retained<ProtocolObject<dyn NSPasteboardWriting>>> = self
                .ivars()
                .files
                .borrow()
                .iter()
                .map(|file| {
                    let path = NSString::from_str(&file.to_string_lossy());
                    ProtocolObject::from_retained(NSURL::fileURLWithPath(&path))
                })
                .collect();
            if urls.is_empty() {
                return Bool::NO;
            }
            board.clearContents();
            let paths: Vec<Retained<NSString>> = (self.ivars().files.borrow().iter())
                .map(|file| NSString::from_str(&file.to_string_lossy()))
                .collect();
            let written = board.writeObjects(&NSArray::from_retained_slice(&urls));
            let paths = NSArray::from_retained_slice(&paths);
            unsafe { board.setPropertyList_forType(&paths, &filenames_type()) };
            Bool::new(written)
        }
    }
);

define_class!(
    // `tell application to get selection`, asked by Raycast and the like.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "NGSelectionReporter"]
    struct Reporter;

    impl Reporter {
        #[unsafe(method(getSelection:withReplyEvent:))]
        fn get_selection(&self, event: &NSAppleEventDescriptor, reply: &NSAppleEventDescriptor) {
            answer_selection(event, reply);
        }
    }
);

thread_local! {
    static REQUESTORS: RefCell<Vec<Held>> = const { RefCell::new(Vec::new()) };
    static REPORTED: Cell<bool> = const { Cell::new(false) };
}

/// The files the Services menu acts on while `window` is key.
pub fn services_selection(window: &Window, files: Vec<PathBuf>) {
    let ns_window = gpui_window(window);
    offer_files(&ns_window);
    report_selection(&ns_window);
    if ns_window.isKeyWindow() {
        REQUESTORS.with_borrow(|all| {
            for held in all {
                if held.window.load().is_some_and(|held| held == ns_window) {
                    held.last_key.set(Instant::now());
                }
            }
        });
    }
    REQUESTORS.with_borrow_mut(|all| {
        all.retain(|held| held.window.load().is_some());
        let mine = all.iter().find(|held| {
            held.window.load().is_some_and(|held| held == ns_window)
        });
        if let Some(held) = mine {
            *held.requestor.ivars().files.borrow_mut() = files;
            return;
        }
        let requestor =
            Requestor::alloc(MainThreadMarker::from(&*ns_window)).set_ivars(RequestorIvars {
                files: RefCell::new(files),
            });
        let requestor: Retained<Requestor> = unsafe { msg_send![super(requestor), init] };
        all.push(Held {
            window: Weak::from_retained(&ns_window),
            requestor,
            last_key: Cell::new(Instant::now()),
        });
    });
}

fn requestor_of(window: &AnyObject) -> Option<*mut AnyObject> {
    REQUESTORS.with_borrow(|all| {
        all.iter()
            .find(|held| {
                held.window
                    .load()
                    .is_some_and(|held| std::ptr::eq(Retained::as_ptr(&held).cast(), window))
            })
            .filter(|held| !held.requestor.ivars().files.borrow().is_empty())
            .map(|held| Retained::as_ptr(&held.requestor) as *mut AnyObject)
    })
}

/// Answers "get selection" for whatever asks: the key window's files, else the
/// files of whichever browser window was key last.
fn current_files() -> Vec<PathBuf> {
    let key = REQUESTORS.with_borrow(|all| {
        let app = NSApplication::sharedApplication(MainThreadMarker::new()?);
        let key = app.keyWindow();
        let mut newest: Option<&Held> = None;
        for held in all {
            if let (Some(held_window), Some(key)) = (held.window.load(), &key) {
                if held_window == *key {
                    return Some(held.requestor.ivars().files.borrow().clone());
                }
            }
            if newest.is_none_or(|newest| newest.last_key.get() < held.last_key.get()) {
                newest = Some(held);
            }
        }
        newest.map(|held| held.requestor.ivars().files.borrow().clone())
    });
    key.unwrap_or_default()
}

fn report_selection(window: &NSWindow) {
    if REPORTED.replace(true) {
        return;
    }
    let mtm = MainThreadMarker::from(window);
    let reporter: Retained<Reporter> = unsafe { msg_send![Reporter::alloc(mtm), init] };
    std::mem::forget(reporter.clone());
    let manager = NSAppleEventManager::sharedAppleEventManager();
    let _: () = unsafe {
        msg_send![
            &*manager,
            setEventHandler: &*reporter,
            andSelector: sel!(getSelection:withReplyEvent:),
            forEventClass: CORE_EVENTS,
            andEventID: GET_DATA
        ]
    };
}

fn answer_selection(event: &NSAppleEventDescriptor, reply: &NSAppleEventDescriptor) {
    if !asks_selection(event) {
        // Not ours: keep AppKit's handlers reachable for `get name` and friends.
        let error: Option<Retained<NSAppleEventDescriptor>> = unsafe {
            msg_send![
                NSAppleEventDescriptor::class(),
                descriptorWithInt32: NOT_HANDLED
            ]
        };
        if let Some(error) = error {
            unsafe {
                let _: () = msg_send![reply, setParamDescriptor: &*error, forKeyword: ERROR_NUMBER];
            }
        }
        return;
    }
    let list: Retained<NSAppleEventDescriptor> =
        unsafe { msg_send![NSAppleEventDescriptor::class(), listDescriptor] };
    for path in current_files() {
        let url = NSURL::fileURLWithPath(&NSString::from_str(&path.to_string_lossy()));
        let Some(url) = url.absoluteString() else {
            continue;
        };
        let data = NSData::with_bytes(url.to_string().as_bytes());
        let item: Option<Retained<NSAppleEventDescriptor>> = unsafe {
            msg_send![
                NSAppleEventDescriptor::class(),
                descriptorWithDescriptorType: TYPE_FILE_URL,
                data: &*data
            ]
        };
        if let Some(item) = item {
            unsafe {
                let _: () = msg_send![
                    &*list,
                    insertDescriptor: &*item,
                    atIndex: list.numberOfItems() + 1
                ];
            }
        }
    }
    unsafe {
        let _: () = msg_send![reply, setParamDescriptor: &*list, forKeyword: AE_RESULT];
    }
}

/// Reads the direct object's specifier for `selection`/`current selection`,
/// whichever of `want` or `seld` carries it.
fn asks_selection(event: &NSAppleEventDescriptor) -> bool {
    let direct: Option<Retained<NSAppleEventDescriptor>> =
        unsafe { msg_send![event, paramDescriptorForKeyword: DIRECT_OBJECT] };
    let Some(direct) = direct else {
        return false;
    };
    let kind: u32 = unsafe { msg_send![&*direct, descriptorType] };
    if kind != OBJECT_SPECIFIER {
        return false;
    }
    [WANT, KEY_DATA].iter().any(|key| {
        let param: Option<Retained<NSAppleEventDescriptor>> =
            unsafe { msg_send![&*direct, paramDescriptorForKeyword: *key] };
        param.is_some_and(|param| {
            let code: u32 = unsafe { msg_send![&*param, descriptorType] };
            matches!(code, SELECTION | CURRENT_SELECTION)
                || param.data().to_vec().starts_with(b"sele")
        })
    })
}

/// Succeeds only the first time: NSWindow's own answer is inherited, not this class's.
fn offer_files(window: &NSWindow) {
    let class: &AnyClass = unsafe { msg_send![window, class] };
    let valid: extern "C" fn(&AnyObject, Sel, *mut NSString, *mut NSString) -> *mut AnyObject =
        valid_requestor;
    let added = unsafe {
        objc2::ffi::class_addMethod(
            class as *const AnyClass as *mut AnyClass,
            sel!(validRequestorForSendType:returnType:),
            std::mem::transmute::<
                extern "C" fn(&AnyObject, Sel, *mut NSString, *mut NSString) -> *mut AnyObject,
                Imp,
            >(valid),
            c"@@:@@".as_ptr(),
        )
    };
    if added.as_bool() {
        let send = NSArray::from_retained_slice(&[
            unsafe { NSPasteboardTypeFileURL }.copy(),
            filenames_type(),
        ]);
        NSApplication::sharedApplication(MainThreadMarker::from(window))
            .registerServicesMenuSendTypes_returnTypes(&send, &NSArray::new());
    }
}

extern "C" fn valid_requestor(
    this: &AnyObject,
    _: Sel,
    send: *mut NSString,
    back: *mut NSString,
) -> *mut AnyObject {
    let files = !send.is_null() && {
        let send = unsafe { &*send };
        send == unsafe { NSPasteboardTypeFileURL } || *send == *filenames_type()
    };
    if files && back.is_null() {
        if let Some(requestor) = requestor_of(this) {
            return requestor;
        }
    }
    unsafe {
        msg_send![super(this, NSWindow::class()), validRequestorForSendType: send, returnType: back]
    }
}

/// The type older services such as terminal "New Tab Here" items still ask for.
fn filenames_type() -> Retained<NSString> {
    NSString::from_str("NSFilenamesPboardType")
}
