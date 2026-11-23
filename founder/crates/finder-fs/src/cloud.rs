//! Cloud provider markers: Google Drive's item id lives in an xattr.

use std::path::Path;

/// Google Workspace web-document extensions that are cloud-only pointers.
const WORKSPACE_EXTS: &[&str] = &[
    "gdoc",
    "gsheet",
    "gslides",
    "gform",
    "gdraw",
    "gjam",
    "gmap",
    "gsite",
    "gvid",
    "gscript",
    "gtable",
    "gnote",
    "glink",
    "gprj",
    "gmaillayout",
];

/// The `com.google.drivefs.item-id#S` id Drive FS pins on each synced item;
/// `None` for items outside every Google Drive File Provider domain.
pub fn drive_item_id(path: &Path) -> Option<String> {
    let cpath = crate::c_path(path).ok()?;
    let id = crate::xattr::get(&cpath, c"com.google.drivefs.item-id#S")?;
    let text = String::from_utf8(id).ok()?;
    let trimmed = text.trim_matches(|ch: char| ch == '\0' || ch.is_whitespace());
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

/// True when `path` lives inside a Google Drive File Provider root
/// (`~/Library/CloudStorage/GoogleDrive-...`), even on the domain root itself.
pub fn is_google_drive_path(path: &Path) -> bool {
    drive_account(path).is_some() || drive_item_id(path).is_some()
}

/// Extracts the Google account email from a CloudStorage Google Drive path
/// (`.../Library/CloudStorage/GoogleDrive-<account>/...`), if present.
pub fn drive_account(path: &Path) -> Option<String> {
    let mut parts = path.components().peekable();
    while let Some(part) = parts.next() {
        if part.as_os_str() == "CloudStorage" {
            let root = parts.next()?.as_os_str().to_str()?;
            let account = root.strip_prefix("GoogleDrive-")?;
            return (!account.is_empty()).then(|| account.to_owned());
        }
    }
    None
}

/// True for Google Workspace cloud-only files (`.gdoc`, `.gsheet`, etc.).
pub fn is_workspace_doc(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| {
            WORKSPACE_EXTS
                .iter()
                .any(|known| ext.eq_ignore_ascii_case(known))
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_account_from_cloud_storage_path() {
        assert_eq!(
            drive_account(Path::new(
                "/Users/me/Library/CloudStorage/GoogleDrive-user@example.com/My Drive/doc.pdf"
            ))
            .as_deref(),
            Some("user@example.com")
        );
        assert_eq!(drive_account(Path::new("/Users/me/Desktop/doc.pdf")), None);
    }

    #[test]
    fn recognizes_google_workspace_extensions() {
        assert!(is_workspace_doc(Path::new("/a/notes.gdoc")));
        assert!(is_workspace_doc(Path::new("/a/budget.GSHEET")));
        assert!(is_workspace_doc(Path::new("/a/deck.gslides")));
        assert!(!is_workspace_doc(Path::new("/a/report.pdf")));
    }
}
