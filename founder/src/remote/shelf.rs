//! Google Drive folder listings kept on disk, so a folder seen before shows at once: after a
//! relaunch, in a restored tab, from a sidebar pin, or while the network is away. What shows is
//! what the folder held last time; the real listing replaces it as soon as it arrives.
//!
//! One small text file per folder, in a tree shaped like the Drive, so forgetting a folder and
//! everything under it is removing a directory.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use finder_sftp::{Attrs, Entry};

use super::{is_drive, split};

const FILE: &str = ".listing";
const HEAD: &str = "cbx-listing 1";
/// A folder not opened for this long is forgotten.
const KEPT: Duration = Duration::from_secs(45 * 24 * 60 * 60);

fn root() -> PathBuf {
    crate::home().join("Library/Caches/dev.cafekery.founder/listings")
}

/// The directory that holds what is known of `dir`: `None` for anything but a Drive folder.
fn place(root: &Path, dir: &str) -> Option<PathBuf> {
    if !is_drive(dir) {
        return None;
    }
    let (prefix, path) = split(dir);
    let account = prefix.strip_prefix(super::DRIVE_SCHEME)?;
    let mut place = root.join(part(account)?);
    for name in path.split('/').filter(|name| !name.is_empty()) {
        place.push(part(name)?);
    }
    Some(place)
}

/// One path component as a directory name, or `None` when it can't safely be one.
fn part(name: &str) -> Option<&str> {
    let fits = !name.is_empty()
        && name.len() <= 255
        && name != "."
        && name != ".."
        && name != FILE
        && !name.contains(['/', '\0']);
    fits.then_some(name)
}

pub(super) fn keep(dir: &str, entries: &[Entry]) {
    keep_in(&root(), dir, entries);
}

fn keep_in(root: &Path, dir: &str, entries: &[Entry]) {
    let Some(place) = place(root, dir) else {
        return;
    };
    // A name with a line break would read back as two entries: such a folder isn't kept.
    let Some(text) = written(entries) else {
        let _ = fs::remove_file(place.join(FILE));
        return;
    };
    if fs::create_dir_all(&place).is_err() {
        return;
    }
    // Written beside and moved in, so a reader never finds half a listing.
    let staged = place.join(format!("{FILE}.{}", std::process::id()));
    if fs::write(&staged, text).and_then(|()| fs::rename(&staged, place.join(FILE))).is_err() {
        let _ = fs::remove_file(&staged);
    }
}

fn written(entries: &[Entry]) -> Option<String> {
    let mut text = String::with_capacity(16 + entries.len() * 48);
    text.push_str(HEAD);
    text.push('\n');
    for entry in entries {
        if entry.name.contains(['\n', '\r']) {
            return None;
        }
        let number = |value: Option<u64>| value.map_or("-".to_owned(), |value| value.to_string());
        text.push_str(&format!(
            "{:o}\t{}\t{}\t{}\n",
            entry.attrs.permissions.unwrap_or(0),
            number(entry.attrs.size),
            number(entry.attrs.mtime.map(u64::from)),
            entry.name
        ));
    }
    Some(text)
}

/// Whether anything is kept for the folder.
pub(super) fn has(dir: &str) -> bool {
    place(&root(), dir).is_some_and(|place| place.join(FILE).is_file())
}

/// What the folder held when it was last listed, and how long ago that was.
pub(super) fn kept(dir: &str) -> Option<(Vec<Entry>, Duration)> {
    kept_in(&root(), dir)
}

fn kept_in(root: &Path, dir: &str) -> Option<(Vec<Entry>, Duration)> {
    let file = place(root, dir)?.join(FILE);
    let text = fs::read_to_string(&file).ok()?;
    let age = (fs::metadata(&file).ok()?.modified().ok())
        .and_then(|at| SystemTime::now().duration_since(at).ok())
        .unwrap_or_default();
    Some((read(&text)?, age))
}

fn read(text: &str) -> Option<Vec<Entry>> {
    let mut lines = text.lines();
    if lines.next()? != HEAD {
        return None;
    }
    lines
        .map(|line| {
            let mut fields = line.splitn(4, '\t');
            let mode = u32::from_str_radix(fields.next()?, 8).ok()?;
            let number = |field: &str| match field {
                "-" => Some(None),
                field => field.parse::<u64>().ok().map(Some),
            };
            let size = number(fields.next()?)?;
            let mtime = number(fields.next()?)?.and_then(|at| u32::try_from(at).ok());
            let name = fields.next().filter(|name| !name.is_empty())?;
            Some(Entry {
                name: name.to_owned(),
                longname: String::new(),
                attrs: Attrs {
                    size,
                    permissions: Some(mode),
                    mtime,
                    atime: mtime,
                    ..Attrs::default()
                },
            })
        })
        .collect()
}

/// Forgets the folder's listing and, with `beneath`, every listing under it.
pub(super) fn forget(dir: &str, beneath: bool) {
    forget_in(&root(), dir, beneath);
}

fn forget_in(root: &Path, dir: &str, beneath: bool) {
    let Some(place) = place(root, dir) else {
        return;
    };
    if beneath {
        let _ = fs::remove_dir_all(place);
    } else {
        let _ = fs::remove_file(place.join(FILE));
    }
}

/// Everything kept for one account: signing out leaves nothing of its Drive on the Mac.
pub(super) fn forget_account(prefix: &str) {
    forget(&format!("{prefix}/"), true);
}

/// Removes listings of folders that weren't opened in a long while, and the empty directories
/// that leaves. Run once a launch, off the main thread.
pub(super) fn tidy() {
    tidy_in(&root(), SystemTime::now() - KEPT);
}

/// Whether `dir` came out empty.
fn tidy_in(dir: &Path, before: SystemTime) -> bool {
    let Ok(entries) = fs::read_dir(dir) else {
        return false;
    };
    let mut empty = true;
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(meta) = entry.metadata() else {
            empty = false;
            continue;
        };
        let gone = if meta.is_dir() {
            tidy_in(&path, before) && fs::remove_dir(&path).is_ok()
        } else {
            meta.modified().is_ok_and(|at| at < before) && fs::remove_file(&path).is_ok()
        };
        empty &= gone;
    }
    empty
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(name: &str, mode: u32, size: Option<u64>, mtime: Option<u32>) -> Entry {
        Entry {
            name: name.into(),
            longname: String::new(),
            attrs: Attrs {
                size,
                permissions: Some(mode),
                mtime,
                atime: mtime,
                ..Attrs::default()
            },
        }
    }

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("cbx-shelf-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    fn names(root: &Path, dir: &str) -> Option<Vec<String>> {
        kept_in(root, dir).map(|(entries, _)| entries.into_iter().map(|entry| entry.name).collect())
    }

    #[test]
    fn a_listing_reads_back_as_it_was_written() {
        let root = scratch("round");
        let dir = "gdrive://me@example.com/My Drive/Clips";
        let listed = vec![
            entry("Raw footage", 0o040755, None, Some(1_700_000_000)),
            entry("cut v2.mp4", 0o100644, Some(5_368_709_120), Some(1_700_000_123)),
            entry("Plan.gdoc", 0o100444, Some(0), None),
            entry("tab\tin name.txt", 0o100644, Some(3), Some(7)),
        ];
        keep_in(&root, dir, &listed);
        let (back, age) = kept_in(&root, dir).unwrap();
        assert!(age < Duration::from_secs(60));
        assert_eq!(back.len(), listed.len());
        for (back, listed) in back.iter().zip(&listed) {
            assert_eq!(back.name, listed.name);
            assert_eq!(back.attrs.size, listed.attrs.size);
            assert_eq!(back.attrs.mtime, listed.attrs.mtime);
            assert_eq!(back.attrs.kind(), listed.attrs.kind());
        }
        // An empty folder is a listing too, not a missing one.
        keep_in(&root, "gdrive://me@example.com/My Drive/Empty", &[]);
        assert_eq!(names(&root, "gdrive://me@example.com/My Drive/Empty"), Some(vec![]));
        assert_eq!(names(&root, "gdrive://me@example.com/My Drive/Never"), None);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn only_drive_folders_with_plain_names_are_kept() {
        let root = scratch("plain");
        let file = [entry("a", 0o100644, Some(1), None)];
        keep_in(&root, "sftp://host/home", &file);
        keep_in(&root, "gdrive://me@example.com/My Drive/../../escape", &file);
        keep_in(&root, "/Users/me", &file);
        assert!(!root.exists(), "nothing lands outside a Drive's own tree");
        // A name holding a line break can't be told from two names: the folder isn't kept.
        let dir = "gdrive://me@example.com/My Drive/Odd";
        keep_in(&root, dir, &file);
        assert_eq!(names(&root, dir), Some(vec!["a".into()]));
        keep_in(&root, dir, &[entry("two\nlines", 0o100644, Some(1), None)]);
        assert_eq!(names(&root, dir), None);
        // A damaged file reads as nothing rather than as half a folder.
        keep_in(&root, dir, &file);
        fs::write(place(&root, dir).unwrap().join(FILE), format!("{HEAD}\nnot a line\n")).unwrap();
        assert_eq!(names(&root, dir), None);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn forgetting_takes_the_folder_alone_or_all_beneath_it() {
        let root = scratch("forget");
        let file = [entry("a", 0o100644, Some(1), None)];
        let (top, sub, side) = (
            "gdrive://me@example.com/My Drive/Work",
            "gdrive://me@example.com/My Drive/Work/Sub",
            "gdrive://me@example.com/My Drive/Workshop",
        );
        for dir in [top, sub, side] {
            keep_in(&root, dir, &file);
        }
        forget_in(&root, top, false);
        assert_eq!((names(&root, top), names(&root, sub).is_some()), (None, true));
        keep_in(&root, top, &file);
        forget_in(&root, top, true);
        assert_eq!((names(&root, top), names(&root, sub)), (None, None));
        assert!(names(&root, side).is_some(), "a namesake sibling stays");
        forget_in(&root, "gdrive://me@example.com/", true);
        assert_eq!(names(&root, side), None);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn tidying_drops_old_listings_and_the_directories_they_leave_empty() {
        let root = scratch("tidy");
        let file = [entry("a", 0o100644, Some(1), None)];
        let (old, new) = (
            "gdrive://me@example.com/My Drive/Old/Deep",
            "gdrive://me@example.com/My Drive/New",
        );
        keep_in(&root, old, &file);
        keep_in(&root, new, &file);
        let long_ago = SystemTime::now() - Duration::from_secs(90 * 24 * 60 * 60);
        let aged = fs::File::options().write(true).open(place(&root, old).unwrap().join(FILE)).unwrap();
        aged.set_modified(long_ago).unwrap();
        tidy_in(&root, SystemTime::now() - KEPT);
        assert_eq!(names(&root, old), None);
        assert!(!place(&root, "gdrive://me@example.com/My Drive/Old").unwrap().exists());
        assert!(names(&root, new).is_some());
        let _ = fs::remove_dir_all(root);
    }
}
