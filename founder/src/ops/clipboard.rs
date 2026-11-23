use std::cell::Cell;
use std::path::PathBuf;

use finder_fs::ops::Op;
use gpui::{Context, Window};
use objc2::MainThreadMarker;
use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2_app_kit::{
    NSEvent, NSEventModifierFlags, NSPasteboard, NSPasteboardItem, NSPasteboardTypeFileURL, NSPasteboardTypeString,
    NSPasteboardWriting,
};
use objc2_foundation::{NSArray, NSString, NSURL};

use crate::app::FinderDemo;
use crate::data::split_key;
use crate::menus::CopyNames;
use crate::ops::After;
use crate::remote::{cache, file_provider, prefetch};

#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Pasting {
    Copy,
    Move,
    Exactly,
}

#[derive(Clone, Copy, Default)]
pub(crate) struct Held {
    pub(crate) files: usize,
    pub(crate) movable: bool,
}

const FINDER_NODES: &str = "com.apple.finder.noderef";
const SERVER_ITEMS: &str = "dev.cafekery.founder.sftp";

thread_local! {
    static PASTED: Cell<Option<(isize, Vec<PathBuf>)>> = const { Cell::new(None) };
    static OWN_CHANGE: Cell<isize> = const { Cell::new(-1) };
    static HELD: Cell<(isize, Held)> = const {
        Cell::new((
            -1,
            Held {
                files: 0,
                movable: false,
            },
        ))
    };
}

impl FinderDemo {
    pub(crate) fn copy_names(&mut self, _: &CopyNames, _: &mut Window, _: &mut Context<Self>) {
        self.copy_selection();
    }

    pub(crate) fn copy_selection(&self) {
        let keys = crate::select::outermost(self.chosen_keys());
        if keys.is_empty() {
            return;
        }
        let names: Vec<&str> = keys
            .iter()
            .filter_map(|key| split_key(key).map(|(_, name)| name))
            .collect();
        let text = NSString::from_str(&names.join("\n"));
        if keys.iter().any(|key| crate::remote::is_remote(key)) {
            let Some(mtm) = MainThreadMarker::new() else {
                return;
            };
            let ids: Vec<&str> = keys.iter().map(|key| key.as_ref()).collect();
            let mut caches = Vec::new();
            let items: Vec<Retained<NSPasteboardItem>> = keys
                .iter()
                .enumerate()
                .map(|(at, key)| {
                    let item = NSPasteboardItem::new();
                    if at == 0 {
                        let server = NSString::from_str(SERVER_ITEMS);
                        item.setString_forType(&NSString::from_str(&ids.join("\n")), &server);
                        item.setString_forType(&text, unsafe { NSPasteboardTypeString });
                    }
                    let row = split_key(key).and_then(|(dir, _)| self.remote_row(dir, key));
                    if let Some(cache) = row.and_then(|row| cache(key, row)) {
                        let provider = file_provider(mtm, &cache, true);
                        let types = NSArray::from_slice(&[unsafe { NSPasteboardTypeFileURL }]);
                        item.setDataProvider_forTypes(ProtocolObject::from_ref(&*provider), &types);
                        caches.push(cache);
                    }
                    item
                })
                .collect();
            let board = NSPasteboard::generalPasteboard();
            board.clearContents();
            let items: Vec<Retained<ProtocolObject<dyn NSPasteboardWriting>>> = items
                .into_iter()
                .map(ProtocolObject::from_retained)
                .collect();
            board.writeObjects(&NSArray::from_retained_slice(&items));
            prefetch(caches);
            OWN_CHANGE.set(board.changeCount());
            return;
        }
        let paths: Vec<PathBuf> = keys.iter().map(|key| PathBuf::from(key.as_ref())).collect();
        write_files(&paths, &text);
    }

    pub(crate) fn copy_pathnames(&mut self, cx: &mut Context<Self>) {
        let paths: Vec<String> = self
            .chosen_keys()
            .iter()
            .map(|key| key.to_string())
            .collect();
        let text = if paths.is_empty() {
            self.target().to_owned()
        } else {
            paths.join("\n")
        };
        cx.write_to_clipboard(gpui::ClipboardItem::new_string(text));
    }

    pub(crate) fn paste(&mut self, how: Pasting, cx: &mut Context<Self>) {
        self.paste_into(PathBuf::from(self.target()), how, cx);
    }

    /// ⌘V moves what was copied, ⌥⌘V copies it (a duplicate in its own folder). Files another
    /// app put on the clipboard (a Mail attachment) are copied either way.
    pub(crate) fn paste_into(&mut self, into: PathBuf, how: Pasting, cx: &mut Context<Self>) {
        if !into.is_absolute() && !crate::remote::is_remote(&into.to_string_lossy()) {
            return;
        }
        let items = read_pasteboard();
        if items.is_empty() {
            return;
        }
        let how = match how {
            Pasting::Move if !held().movable => Pasting::Copy,
            how => how,
        };
        let remote = crate::remote::is_remote(&into.to_string_lossy())
            || items
                .iter()
                .any(|item| crate::remote::is_remote(&item.to_string_lossy()));
        match how {
            Pasting::Exactly => {
                self.run_op(Op::CopyExactly { items, into }, After::Select, cx);
            }
            Pasting::Move | Pasting::Copy if remote => {
                let into = crate::data::intern_path(&into);
                self.move_to(items, into, how == Pasting::Copy, cx);
            }
            Pasting::Move => {
                PASTED.set(Some((NSPasteboard::generalPasteboard().changeCount(), items.clone())));
                self.transfer_local(items, into, false, cx);
            }
            Pasting::Copy => self.transfer_local(items, into, true, cx),
        }
    }
}

/// After ⌘V moved the copied files, the clipboard follows them, so another ⌘V moves them on
/// instead of naming files that are gone.
pub(crate) fn moved(items: &[PathBuf], results: &[PathBuf]) {
    let board = NSPasteboard::generalPasteboard();
    let Some((at, mut pasted)) = PASTED.take() else {
        return;
    };
    if at != board.changeCount() || items.len() != results.len() {
        PASTED.set(Some((at, pasted)));
        return;
    }
    let mut hit = false;
    for (item, result) in items.iter().zip(results) {
        if let Some(slot) = pasted.iter_mut().find(|slot| *slot == item) {
            *slot = result.clone();
            hit = true;
        }
    }
    if !hit {
        PASTED.set(Some((at, pasted)));
        return;
    }
    let names: Vec<String> = pasted
        .iter()
        .filter_map(|path| path.file_name())
        .map(|name| name.to_string_lossy().into_owned())
        .collect();
    write_files(&pasted, &NSString::from_str(&names.join("\n")));
    PASTED.set(Some((board.changeCount(), pasted)));
}

/// One pasteboard item per file, as Finder writes them. The names ride on the first file's item
/// for text fields; a separate text item is what made Finder paste a text clipping.
fn write_files(paths: &[PathBuf], names: &NSString) {
    let file_url = unsafe { NSPasteboardTypeFileURL };
    let items: Vec<Retained<ProtocolObject<dyn NSPasteboardWriting>>> = paths
        .iter()
        .enumerate()
        .filter_map(|(at, path)| {
            let url = NSURL::fileURLWithPath(&NSString::from_str(&path.to_string_lossy()));
            let item = NSPasteboardItem::new();
            item.setString_forType(&*url.absoluteString()?, file_url);
            if at == 0 {
                item.setString_forType(names, unsafe { NSPasteboardTypeString });
            }
            Some(ProtocolObject::from_retained(item))
        })
        .collect();
    let board = NSPasteboard::generalPasteboard();
    board.clearContents();
    board.writeObjects(&NSArray::from_retained_slice(&items));
    if let Some(first) = paths.first() {
        crate::icon_well::promise_icon(&board, first);
    }
    OWN_CHANGE.set(board.changeCount());
}

pub(crate) fn option_held() -> bool {
    NSEvent::modifierFlags_class().contains(NSEventModifierFlags::Option)
}

pub(crate) fn read_pasteboard() -> Vec<PathBuf> {
    let board = NSPasteboard::generalPasteboard();
    if let Some(ids) = board.stringForType(&NSString::from_str(SERVER_ITEMS)) {
        return ids.to_string().lines().map(PathBuf::from).collect();
    }
    let Some(items) = board.pasteboardItems() else {
        return Vec::new();
    };
    let file_url = unsafe { NSPasteboardTypeFileURL };
    items
        .iter()
        .filter_map(|item| item.stringForType(file_url))
        .filter_map(|url| NSURL::URLWithString(&url))
        .filter_map(|url| url.path())
        .map(|path| PathBuf::from(path.to_string()))
        .collect()
}

pub(crate) fn held() -> Held {
    let board = NSPasteboard::generalPasteboard();
    let changed = board.changeCount();
    let (at, known) = HELD.get();
    if at == changed {
        return known;
    }
    // Types only: fetching the data waits on whichever app promised it, for as long as it takes.
    let file_url = unsafe { NSPasteboardTypeFileURL };
    let finder = NSString::from_str(FINDER_NODES);
    let server = NSString::from_str(SERVER_ITEMS);
    let (mut files, mut from_finder) = (0, false);
    for item in board
        .pasteboardItems()
        .iter()
        .flat_map(|items| items.iter())
    {
        let types = item.types();
        if types.containsObject(file_url) {
            files += 1;
            from_finder |= types.containsObject(&finder);
        } else if types.containsObject(&server) {
            files += item
                .stringForType(&server)
                .map_or(0, |ids| ids.to_string().lines().count());
        }
    }
    let held = Held {
        files,
        movable: files > 0 && (from_finder || OWN_CHANGE.get() == changed),
    };
    HELD.set((changed, held));
    held
}

pub(crate) fn can_paste() -> bool {
    held().files > 0
}
