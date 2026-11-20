//! Raycast commands and scripts ask Finder for the selected files or the open
//! folder; when cbx finder is the app in front, they read this instead: the
//! folder and selection of the window in use, kept current in
//! ~/Library/Application Support/Founder/selection.json as
//! `{"pid": …, "folder": "/…", "selection": ["/…", …]}`. Written off the main
//! thread, removed when the app quits.

use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

/// Changes closer together than this are written once.
const SETTLE: Duration = Duration::from_millis(30);

thread_local! {
    /// The last folder and selection revision written, so unchanged frames cost nothing.
    static SENT: Cell<Option<(&'static str, u64)>> = const { Cell::new(None) };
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
    let text = |path: &Path| json_string(&path.to_string_lossy());
    let json = format!(
        "{{\"pid\": {}, \"folder\": {}, \"selection\": [{}]}}\n",
        std::process::id(),
        folder.as_deref().map_or("null".into(), text),
        picks.iter().map(|pick| text(pick)).collect::<Vec<_>>().join(", "),
    );
    if let Ok(send) = writer().lock() {
        send.send(json).ok();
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
