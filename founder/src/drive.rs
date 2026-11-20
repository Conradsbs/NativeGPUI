//! Google Drive items: the Finder menu block and File Provider downloads.

use std::path::{Path, PathBuf};
use std::rc::Rc;

use block2::RcBlock;
use objc2::msg_send;
use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject};
use objc2_foundation::{NSArray, NSError, NSInteger, NSString, NSUInteger, NSURL};

// `NSFileProviderManager` lives here; `AnyClass::get` misses it until linked.
#[link(name = "FileProvider", kind = "framework")]
unsafe extern "C" {}

/// The Drive item id every synced item keeps in an xattr; `None` off Drive.
pub(crate) fn item_id(path: &Path) -> Option<String> {
    finder_fs::cloud::drive_item_id(path)
}

/// True when every one of `paths` lives inside a Google Drive domain.
pub(crate) fn all_in_drive(paths: &[PathBuf]) -> bool {
    !paths.is_empty() && paths.iter().all(|path| item_id(path).is_some())
}

/// The https address Drive's web app knows the item by, or `None` off Drive.
pub(crate) fn web_url(path: &Path, is_dir: bool) -> Option<String> {
    let id = item_id(path)?;
    let ext = path
        .extension()
        .and_then(|ext| ext.to_str())
        .unwrap_or_default();
    Some(match ext {
        "gdoc" => format!("https://docs.google.com/document/d/{id}/edit"),
        "gsheet" => format!("https://docs.google.com/spreadsheets/d/{id}/edit"),
        "gslides" => format!("https://docs.google.com/presentation/d/{id}/edit"),
        "gform" => format!("https://docs.google.com/forms/d/{id}/edit"),
        "gdraw" => format!("https://docs.google.com/drawings/d/{id}/edit"),
        "gjam" => format!("https://jamboard.google.com/d/{id}/edit"),
        "gmap" => format!("https://www.google.com/mymaps/viewer?mid={id}"),
        _ if is_dir => format!("https://drive.google.com/drive/folders/{id}"),
        _ => format!("https://drive.google.com/file/d/{id}/view"),
    })
}

/// "Open with Google Drive", "Share with Google Drive", "Add shortcut to
/// Google Drive" and "Manage versions with Google Drive" all land on the
/// item's Drive web page; `mode` picks the action Drive offers there first.
pub(crate) fn open_web(path: &Path, is_dir: bool, mode: &str) -> Option<String> {
    let url = web_url(path, is_dir)?;
    Some(match mode {
        "share" => format!("{url}?usp=sharing"),
        _ => url,
    })
}

/// Downloads `paths` the way Finder's "Download Now" / "Make available
/// offline" do: File Provider items through their own provider's download
/// request, iCloud placeholders through the ubiquitous item download.
pub(crate) fn download_now(paths: &[PathBuf]) {
    for path in paths {
        if item_id(path).is_some() {
            request_download(path);
        } else {
            let _ = finder_fs::icloud::download(path);
        }
    }
}

/// Removes the downloaded copy ("Remove download" in Finder's menu).
pub(crate) fn remove_downloads(paths: &[PathBuf]) {
    for path in paths {
        if item_id(path).is_some() {
            evict(path);
        }
    }
}

fn ns_url(path: &Path) -> Retained<NSURL> {
    NSURL::fileURLWithPath(&NSString::from_str(&path.to_string_lossy()))
}

/// Runs `run` with the File Provider manager owning `path` and the item's
/// provider identifier; the chain is asynchronous, so `run` fires later.
fn with_provider_item(path: &Path, run: impl Fn(Retained<AnyObject>, Retained<NSString>) + 'static) {
    let run = Rc::new(run);
    let run = RcBlock::new(
        move |item: *mut NSString, domain: *mut NSString, _error: *mut NSError| unsafe {
            let (item, domain) = (
                std::ptr::NonNull::new(item)
                    .and_then(|ptr| Retained::retain(ptr.as_ptr())),
                std::ptr::NonNull::new(domain)
                    .and_then(|ptr| Retained::retain(ptr.as_ptr())),
            );
            let (Some(item), Some(domain)) = (item, domain) else {
                return;
            };
            // Blocks are Fn: the hand-off clones rather than moves what it calls with.
            let run = run.clone();
            identify_domain(domain, move |manager| run(manager, item.clone()));
        },
    );
    unsafe {
        let Some(class) = AnyClass::get(c"NSFileProviderManager") else {
            return;
        };
        let _: () = msg_send![
            class,
            getIdentifierForUserVisibleFileAtURL: &*ns_url(path),
            completionHandler: &*run
        ];
    }
}

fn identify_domain(
    wanted: Retained<NSString>,
    then: impl Fn(Retained<AnyObject>) + 'static,
) {
    let then = RcBlock::new(
        move |domains: *mut NSArray<AnyObject>, _error: *mut NSError| unsafe {
            let Some(domains) = domains.as_ref() else {
                return;
            };
            for domain in domains.iter() {
                let identifier: *mut NSString = msg_send![&*domain, identifier];
                if identifier.as_ref().is_some_and(|id| *id == *wanted) {
                    let Some(class) = AnyClass::get(c"NSFileProviderManager") else {
                        return;
                    };
                    let manager: Option<Retained<AnyObject>> =
                        msg_send![class, managerForDomain: &*domain];
                    if let Some(manager) = manager {
                        then(manager);
                    }
                    return;
                }
            }
        },
    );
    unsafe {
        let Some(class) = AnyClass::get(c"NSFileProviderDomain") else {
            return;
        };
        let _: () = msg_send![class, getDomainsWithCompletionHandler: &*then];
    }
}

fn request_download(path: &Path) {
    with_provider_item(path, |manager, item| unsafe {
        let done = RcBlock::new(|_error: *mut NSError| {});
        let _: () = msg_send![
            &*manager,
            requestDownloadForItemWithIdentifier: &*item,
            requestedRange: ns_range_all(),
            completionHandler: &*done
        ];
    });
}

fn evict(path: &Path) {
    with_provider_item(path, |manager, item| unsafe {
        let done = RcBlock::new(|_error: *mut NSError| {});
        let _: () = msg_send![
            &*manager,
            evictItemWithIdentifier: &*item,
            completionHandler: &*done
        ];
    });
}

fn ns_range_all() -> objc2_foundation::NSRange {
    objc2_foundation::NSRange::new(NSInteger::MAX as NSUInteger, 0)
}
