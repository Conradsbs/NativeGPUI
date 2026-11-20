//! Raycast answers an extension's `getSelectedFinderItems()` by asking
//! Apple's Finder (the AppleScript is in its binary), so with cbx finder in
//! front a store extension such as Media Converter finds nothing selected.
//!
//! Raycast checks a store extension's own files against a hash and points its
//! shared API link back at itself on every launch, so neither can carry a
//! change. But an extension loads `@raycast/api` by Node's ordinary lookup,
//! which tries the extension's own folder first. So every installed extension
//! that asks for the Finder selection gets assets/raycast-bridge.js as
//! `<extension>/node_modules/@raycast/api/index.js`: Raycast's own API, with
//! that one call answered from the selection file (`shared_selection`) while
//! cbx finder is in front.
//!
//! An extension update replaces its folder and the bridge with it; it is put
//! back at launch and whenever cbx finder comes forward.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime};

const BRIDGE: &str = include_str!("../assets/raycast-bridge.js");
/// Marks a bridge of ours, whatever its version: only those are replaced.
const MARK: &[u8] = b"cbx-finder-bridge";
const ASKS: &[u8] = b"getSelectedFinderItems";
/// Coming forward again sooner than this checks nothing.
const REST: Duration = Duration::from_secs(10);

static BUSY: AtomicBool = AtomicBool::new(false);
static CHECKED: Mutex<Option<Instant>> = Mutex::new(None);
/// Extensions found not to ask for the selection, as their folders then were.
static PASSED: Mutex<Option<HashMap<PathBuf, SystemTime>>> = Mutex::new(None);

fn extensions() -> PathBuf {
    crate::home().join(".config/raycast/extensions")
}

/// Puts the bridge wherever it is missing, off the main thread.
pub(crate) fn keep_installed() {
    {
        let mut checked = CHECKED.lock().unwrap_or_else(|held| held.into_inner());
        if checked.is_some_and(|at| at.elapsed() < REST) {
            return;
        }
        *checked = Some(Instant::now());
    }
    if BUSY.swap(true, Ordering::AcqRel) {
        return;
    }
    std::thread::Builder::new()
        .name("raycast-bridge".into())
        .spawn(|| {
            install(&extensions());
            BUSY.store(false, Ordering::Release);
        })
        .ok();
}

fn install(root: &Path) {
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    let mut passed = PASSED.lock().unwrap_or_else(|held| held.into_inner());
    let passed = passed.get_or_insert_with(HashMap::new);
    for entry in entries.flatten() {
        // Raycast's own `node_modules` link is no extension.
        if !entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            continue;
        }
        let dir = entry.path();
        let bridge = dir.join("node_modules/@raycast/api/index.js");
        match std::fs::read(&bridge) {
            Ok(have) if have == BRIDGE.as_bytes() => continue,
            // Something else's module there is not ours to replace.
            Ok(have) if !contains(&have, MARK) => continue,
            _ => {}
        }
        let changed = entry.metadata().and_then(|meta| meta.modified()).ok();
        if changed.is_some() && passed.get(&dir).copied() == changed {
            continue;
        }
        if !asks_for_selection(&dir) {
            if let Some(changed) = changed {
                passed.insert(dir, changed);
            }
            continue;
        }
        if let Some(parent) = bridge.parent() {
            std::fs::create_dir_all(parent).ok();
        }
        std::fs::write(&bridge, BRIDGE).ok();
    }
}

/// Whether any of the extension's commands calls `getSelectedFinderItems`.
fn asks_for_selection(dir: &Path) -> bool {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return false;
    };
    entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "js"))
        .any(|path| std::fs::read(path).is_ok_and(|code| contains(&code, ASKS)))
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|window| window == needle)
}

#[cfg(test)]
mod tests {
    use super::{BRIDGE, install};

    #[test]
    fn the_bridge_goes_only_where_the_selection_is_asked_for() {
        let root = std::env::temp_dir().join(format!("cbx-raycast-bridge-{}", std::process::id()));
        std::fs::remove_dir_all(&root).ok();
        let asks = root.join("asks");
        let other = root.join("other");
        let taken = root.join("taken");
        for dir in [&asks, &other, &taken] {
            std::fs::create_dir_all(dir).unwrap();
        }
        std::fs::write(asks.join("convert.js"), "x=(0,s.getSelectedFinderItems)()").unwrap();
        std::fs::write(asks.join("convert.js.map"), "getSelectedFinderItems").unwrap();
        std::fs::write(other.join("index.js"), "x=(0,s.showToast)()").unwrap();
        std::fs::write(other.join("index.js.map"), "getSelectedFinderItems").unwrap();
        std::fs::write(taken.join("a.js"), "getSelectedFinderItems").unwrap();
        let theirs = taken.join("node_modules/@raycast/api");
        std::fs::create_dir_all(&theirs).unwrap();
        std::fs::write(theirs.join("index.js"), "module.exports = {}").unwrap();

        install(&root);
        let bridge = "node_modules/@raycast/api/index.js";
        assert_eq!(std::fs::read_to_string(asks.join(bridge)).unwrap(), BRIDGE);
        assert!(!other.join(bridge).exists());
        assert_eq!(std::fs::read_to_string(taken.join(bridge)).unwrap(), "module.exports = {}");

        // An older bridge of ours is brought up to date; an update that
        // removed it gets it back.
        std::fs::write(asks.join(bridge), "// cbx-finder-bridge v0").unwrap();
        install(&root);
        assert_eq!(std::fs::read_to_string(asks.join(bridge)).unwrap(), BRIDGE);
        std::fs::remove_dir_all(asks.join("node_modules")).unwrap();
        install(&root);
        assert_eq!(std::fs::read_to_string(asks.join(bridge)).unwrap(), BRIDGE);
        std::fs::remove_dir_all(&root).ok();
    }
}
