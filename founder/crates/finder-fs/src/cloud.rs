//! Cloud provider markers: Google Drive's item id lives in an xattr.

use std::path::Path;

/// The `com.google.drivefs.item-id#S` id Drive FS pins on each synced item;
/// `None` for items outside every Google Drive File Provider domain.
pub fn drive_item_id(path: &Path) -> Option<String> {
    let path = crate::c_path(path).ok()?;
    let id = crate::xattr::get(&path, c"com.google.drivefs.item-id#S")?;
    String::from_utf8(id).ok()
}
