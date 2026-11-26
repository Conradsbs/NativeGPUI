//! Google Drive items: the Finder menu block and File Provider downloads.

use std::path::{Path, PathBuf};

use objc2::rc::Retained;
use objc2_foundation::{NSFileManager, NSString, NSURL};

const GOOGLE_DRIVE_APP: &str = "/Applications/Google Drive.app";
const WALK_LIMIT: usize = 512;

/// The Drive item id: the xattr a Drive-app-synced item keeps, or the id the built-in Drive
/// listed it under; `None` off Drive.
pub(crate) fn item_id(path: &Path) -> Option<String> {
    match native(path) {
        Some(native) => crate::remote::drive_item(native).map(|(id, _)| id),
        None => finder_fs::cloud::drive_item_id(path),
    }
}

fn native(path: &Path) -> Option<&str> {
    path.to_str().filter(|id| crate::remote::is_drive(id))
}

/// Whether the row gets Drive's quick actions: a Drive-app folder or a real item in the built-in Drive.
pub(crate) fn has_row_actions(path: &Path) -> bool {
    match native(path) {
        Some(native) => crate::remote::drive_item(native).is_some(),
        None => crate::drive_sync::drive_root_of(path).is_some(),
    }
}

/// `Path::is_dir` that also knows the built-in Drive's folders.
pub(crate) fn is_folder(path: &Path) -> bool {
    match native(path) {
        Some(native) => crate::remote::drive_item(native).is_some_and(|(_, folder)| folder),
        None => path.is_dir(),
    }
}

/// True when every one of `paths` lives inside a Google Drive domain.
pub(crate) fn all_in_drive(paths: &[PathBuf]) -> bool {
    !paths.is_empty() && paths.iter().all(|path| item_id(path).is_some())
}

/// True for Google Workspace cloud-only files (`.gdoc`, `.gsheet`, etc.).
pub(crate) fn is_workspace_doc(path: &Path) -> bool {
    finder_fs::cloud::is_workspace_doc(path)
}

/// Path to Google Drive.app when installed, for menu icons; else the sidebar's Drive symbol.
pub(crate) fn app_path() -> Option<&'static str> {
    Path::new(GOOGLE_DRIVE_APP)
        .exists()
        .then_some(GOOGLE_DRIVE_APP)
}

/// The clean shareable https address Drive's web app knows the item by.
pub(crate) fn web_url(path: &Path, is_dir: bool) -> Option<String> {
    let id = item_id(path)?;
    Some(web_url_for(path, &id, is_dir))
}

/// Direct download URL for a synced Google Drive file (or export link for Workspace docs).
/// Returns `None` for folders (no single-URL direct download) or unsynced items.
pub(crate) fn download_url(path: &Path, is_dir: bool) -> Option<String> {
    if is_dir {
        return None;
    }
    let id = item_id(path)?;
    Some(download_url_for(path, &id))
}

fn download_url_for(path: &Path, id: &str) -> String {
    let ext = path
        .extension()
        .and_then(|ext| ext.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    match ext.as_str() {
        "gdoc" => format!("https://docs.google.com/document/d/{id}/export?format=pdf"),
        "gsheet" => format!("https://docs.google.com/spreadsheets/d/{id}/export?format=xlsx"),
        "gslides" => format!("https://docs.google.com/presentation/d/{id}/export?format=pptx"),
        "gdraw" => format!("https://docs.google.com/drawings/d/{id}/export/png"),
        _ => format!("https://drive.google.com/uc?export=download&id={id}"),
    }
}

fn web_url_for(path: &Path, id: &str, is_dir: bool) -> String {
    let ext = path
        .extension()
        .and_then(|ext| ext.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    match ext.as_str() {
        "gdoc" => format!("https://docs.google.com/document/d/{id}/edit"),
        "gsheet" => format!("https://docs.google.com/spreadsheets/d/{id}/edit"),
        "gslides" => format!("https://docs.google.com/presentation/d/{id}/edit"),
        "gform" => format!("https://docs.google.com/forms/d/{id}/edit"),
        "gdraw" => format!("https://docs.google.com/drawings/d/{id}/edit"),
        "gjam" => format!("https://jamboard.google.com/d/{id}/edit"),
        "gmap" => format!("https://www.google.com/mymaps/viewer?mid={id}"),
        "gvid" => format!("https://docs.google.com/videos/d/{id}/edit"),
        "gsite" => format!("https://sites.google.com/d/{id}/edit"),
        "gscript" => format!("https://script.google.com/d/{id}/edit"),
        _ if is_dir => format!("https://drive.google.com/drive/folders/{id}"),
        _ => format!("https://drive.google.com/file/d/{id}/view"),
    }
}

fn append_query(mut url: String, key: &str, value: &str) -> String {
    let sep = if url.contains('?') { '&' } else { '?' };
    url.push(sep);
    url.push_str(key);
    url.push('=');
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            url.push(byte as char);
        } else {
            use std::fmt::Write as _;
            let _ = write!(&mut url, "%{byte:02X}");
        }
    }
    url
}

/// "Open with Google Drive", "Share with Google Drive", "Add shortcut to
/// Google Drive" and "Manage versions with Google Drive" land on the item's
/// Drive web page in the account that owns the CloudStorage folder.
pub(crate) fn open_web(path: &Path, is_dir: bool, mode: &str) -> Option<String> {
    let id = item_id(path)?;
    open_web_for(
        path,
        &id,
        is_dir,
        mode,
        native(path)
            .and_then(crate::remote::drive_account)
            .or_else(|| finder_fs::cloud::drive_account(path))
            .as_deref(),
    )
}

fn open_web_for(
    path: &Path,
    id: &str,
    is_dir: bool,
    mode: &str,
    account: Option<&str>,
) -> Option<String> {
    let mut url = web_url_for(path, id, is_dir);
    if mode == "share" {
        url = append_query(url, "usp", "sharing");
    }
    if let Some(account) = account {
        url = append_query(url, "authuser", account);
    }
    Some(url)
}

/// Downloads `paths` through `NSFileManager`'s public ubiquitous-item API,
/// which triggers materialization for both File Provider (Google Drive) and
/// iCloud Drive items. Call on a background thread.
pub(crate) fn download_now_sync(paths: &[PathBuf]) {
    let mut budget = WALK_LIMIT;
    for path in paths {
        if !is_workspace_doc(path) {
            download_tree(path, &mut budget);
        }
    }
}

/// Evicts the local copy ("Remove download") through `NSFileManager`'s public
/// ubiquitous-item eviction API, which works for both File Provider (Google
/// Drive) and iCloud Drive items. Call on a background thread.
pub(crate) fn remove_downloads_sync(paths: &[PathBuf]) {
    let mut budget = WALK_LIMIT;
    for path in paths {
        if !is_workspace_doc(path) {
            evict_tree(path, &mut budget);
        }
    }
}

fn ns_url(path: &Path) -> Retained<NSURL> {
    NSURL::fileURLWithPath(&NSString::from_str(&path.to_string_lossy()))
}

fn download_one(path: &Path) {
    if is_workspace_doc(path) {
        return;
    }
    let _ = NSFileManager::defaultManager().startDownloadingUbiquitousItemAtURL_error(&ns_url(path));
}

fn evict_one(path: &Path) {
    if is_workspace_doc(path) {
        return;
    }
    let _ = NSFileManager::defaultManager().evictUbiquitousItemAtURL_error(&ns_url(path));
}

fn download_tree(path: &Path, budget: &mut usize) {
    if *budget == 0 {
        return;
    }
    *budget -= 1;
    download_one(path);
    if !path.is_dir() {
        return;
    }
    let Ok(entries) = std::fs::read_dir(path) else {
        return;
    };
    for entry in entries.flatten() {
        if *budget == 0 {
            break;
        }
        let child = entry.path();
        if child
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.starts_with('.'))
        {
            continue;
        }
        download_tree(&child, budget);
    }
}

fn evict_tree(path: &Path, budget: &mut usize) {
    if *budget == 0 {
        return;
    }
    *budget -= 1;
    if path.is_dir() {
        if let Ok(entries) = std::fs::read_dir(path) {
            for entry in entries.flatten() {
                if *budget == 0 {
                    break;
                }
                let child = entry.path();
                if child
                    .file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.starts_with('.'))
                {
                    continue;
                }
                evict_tree(&child, budget);
            }
        }
    }
    evict_one(path);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn open_web_handles_existing_query_and_account() {
        let gmap = Path::new(
            "/Users/me/Library/CloudStorage/GoogleDrive-a@b.com/My Drive/map.gmap",
        );
        assert_eq!(
            open_web_for(gmap, "MID123", false, "share", Some("a@b.com")).as_deref(),
            Some("https://www.google.com/mymaps/viewer?mid=MID123&usp=sharing&authuser=a%40b.com")
        );
        let pdf = Path::new(
            "/Users/me/Library/CloudStorage/GoogleDrive-a@b.com/My Drive/doc.pdf",
        );
        assert_eq!(
            open_web_for(pdf, "ID42", false, "open", Some("a@b.com")).as_deref(),
            Some("https://drive.google.com/file/d/ID42/view?authuser=a%40b.com")
        );
    }

    #[test]
    fn web_url_formats_workspace_types_and_folders() {
        assert_eq!(
            web_url_for(Path::new("/a/x.gdoc"), "ABC", false),
            "https://docs.google.com/document/d/ABC/edit"
        );
        assert_eq!(
            web_url_for(Path::new("/a/x.gvid"), "VID", false),
            "https://docs.google.com/videos/d/VID/edit"
        );
        assert_eq!(
            web_url_for(Path::new("/a/folder"), "DIR", true),
            "https://drive.google.com/drive/folders/DIR"
        );
    }

    #[test]
    fn download_url_formats_direct_and_workspace_export_links() {
        assert_eq!(
            download_url_for(Path::new("/a/video.mp4"), "FILE123"),
            "https://drive.google.com/uc?export=download&id=FILE123"
        );
        assert_eq!(
            download_url_for(Path::new("/a/spec.gdoc"), "DOC1"),
            "https://docs.google.com/document/d/DOC1/export?format=pdf"
        );
        assert_eq!(
            download_url_for(Path::new("/a/budget.gsheet"), "SH1"),
            "https://docs.google.com/spreadsheets/d/SH1/export?format=xlsx"
        );
        assert_eq!(
            download_url_for(Path::new("/a/deck.gslides"), "SL1"),
            "https://docs.google.com/presentation/d/SL1/export?format=pptx"
        );
        assert_eq!(download_url(Path::new("/a/folder"), true), None);
    }
}
