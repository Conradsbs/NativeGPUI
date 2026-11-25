use std::cell::RefCell;
use std::path::PathBuf;

use gpui::Window;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObjectProtocol, ProtocolObject};
use objc2::{AnyThread, DefinedClass, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::{
    NSApplication, NSDragOperation, NSDraggingContext, NSDraggingInfo, NSDraggingItem,
    NSDraggingSession, NSDraggingSource, NSOutlineView, NSOutlineViewDropOnItemIndex,
    NSPasteboardItem, NSPasteboardTypeFileURL, NSPasteboardWriting, NSWorkspace,
};
use objc2_foundation::{
    MainThreadMarker, NSArray, NSInteger, NSObject, NSPoint, NSRect, NSSize, NSString, NSURL,
    ns_string,
};

use super::{Shared, SidebarDrop, SidebarMove};
use crate::bridge::appkit::gpui_view;

pub(super) const ROW_PASTEBOARD_TYPE: &str = "com.native-gpui.sidebar-row";

/// An item that is not a local file (a file on a server, say), named by the app's own id for it.
/// It drops like a file: onto a folder row, the app moves or copies it there.
pub const ITEM_PASTEBOARD_TYPE: &str = "com.native-gpui.item";

/// The same for a folder, which can also be dropped between rows to pin it.
pub const FOLDER_PASTEBOARD_TYPE: &str = "com.native-gpui.folder";

const DRAG_ICON: f64 = 32.;

fn dragged_key(info: &ProtocolObject<dyn NSDraggingInfo>) -> Option<u64> {
    let text = info
        .draggingPasteboard()
        .stringForType(ns_string!(ROW_PASTEBOARD_TYPE))?;
    text.to_string().parse().ok()
}

/// The dragged items, each with whether it is a folder. An app's own item id wins over the file
/// URL: asking for the URL may make the source fetch the file, and a folder has none to give.
fn dragged(info: &ProtocolObject<dyn NSDraggingInfo>) -> Vec<(PathBuf, bool)> {
    let Some(items) = info.draggingPasteboard().pasteboardItems() else {
        return Vec::new();
    };
    let folder = ns_string!(FOLDER_PASTEBOARD_TYPE);
    let item_type = ns_string!(ITEM_PASTEBOARD_TYPE);
    items
        .iter()
        .filter_map(|item| {
            let types = item.types();
            let has = |kind: &NSString| types.iter().any(|it| *it == *kind);
            for (kind, is_folder) in [(folder, true), (item_type, false)] {
                if has(kind) {
                    let id = item.stringForType(kind)?;
                    return Some((PathBuf::from(id.to_string()), is_folder));
                }
            }
            let text = item.stringForType(unsafe { NSPasteboardTypeFileURL })?;
            let url = NSURL::URLWithString(&text)?;
            let path = PathBuf::from(url.path()?.to_string());
            let is_folder = path.is_dir();
            Some((path, is_folder))
        })
        .collect()
}

fn file_drop_target(
    shared: &Shared,
    outline: &NSOutlineView,
    info: &ProtocolObject<dyn NSDraggingInfo>,
    item: Option<&AnyObject>,
    index: NSInteger,
) -> Option<(u64, usize)> {
    let (parent, at) = drop_target(shared, outline, info, item, index)?;
    let parent = parent?;
    shared
        .node_is(parent, |node| node.group)
        .then_some((parent, at))
}

fn insertable(dragged: &[(PathBuf, bool)]) -> bool {
    dragged.iter().all(|&(_, folder)| folder)
}

fn file_drop_row(shared: &Shared, item: Option<&AnyObject>) -> Option<u64> {
    let key = Shared::key_of_item(item?);
    shared.node_is(key, |node| node.drops).then_some(key)
}

fn validate_file_drop(
    shared: &Shared,
    outline: &NSOutlineView,
    info: &ProtocolObject<dyn NSDraggingInfo>,
    item: Option<&AnyObject>,
    index: NSInteger,
) -> NSDragOperation {
    if shared.on_drop_paths.borrow().is_none() {
        return NSDragOperation::empty();
    }
    let dragged = dragged(info);
    if dragged.is_empty() {
        return NSDragOperation::empty();
    }
    if let Some(key) = file_drop_row(shared, item) {
        unsafe {
            outline.setDropItem_dropChildIndex(
                Some(&shared.item(key)),
                NSOutlineViewDropOnItemIndex as NSInteger,
            )
        };
        // A drop on a folder moves; the badge says copy only when that is all the drag allows
        // (AppKit narrows the mask to Copy while Option is held).
        let mask = info.draggingSourceOperationMask();
        return if mask.intersects(NSDragOperation::Move | NSDragOperation::Generic) {
            NSDragOperation::Move
        } else {
            NSDragOperation::Copy
        };
    }
    if !insertable(&dragged) {
        return NSDragOperation::empty();
    }
    let Some((group, at)) = file_drop_target(shared, outline, info, item, index) else {
        return NSDragOperation::empty();
    };
    unsafe { outline.setDropItem_dropChildIndex(Some(&shared.item(group)), at as NSInteger) };
    NSDragOperation::Generic
}

fn accept_file_drop(
    shared: &Shared,
    outline: &NSOutlineView,
    info: &ProtocolObject<dyn NSDraggingInfo>,
    item: Option<&AnyObject>,
    index: NSInteger,
) -> bool {
    let dragged = dragged(info);
    if dragged.is_empty() {
        return false;
    }
    let onto = file_drop_row(shared, item);
    if onto.is_none() && !insertable(&dragged) {
        return false;
    }
    let paths = dragged.into_iter().map(|(path, _)| path).collect();
    let Some((group, at)) = onto
        .and_then(|key| {
            let model = shared.model.borrow();
            let parent = model.parent_key(key)?;
            let at = model.child_keys(Some(parent)).position(|k| k == key)?;
            Some((parent, at))
        })
        .or_else(|| file_drop_target(shared, outline, info, item, index))
    else {
        return false;
    };
    let Some(handler) = shared.on_drop_paths.borrow().clone() else {
        return false;
    };
    let (group, onto) = {
        let model = shared.model.borrow();
        (model.id_for(group), onto.and_then(|key| model.id_for(key)))
    };
    let Some(group) = group else {
        return false;
    };
    let dropped = SidebarDrop {
        paths,
        group,
        index: at,
        onto,
    };
    shared.defer(move |window, app| handler(&dropped, window, app));
    true
}

fn drop_target(
    shared: &Shared,
    outline: &NSOutlineView,
    info: &ProtocolObject<dyn NSDraggingInfo>,
    item: Option<&AnyObject>,
    index: NSInteger,
) -> Option<(Option<u64>, usize)> {
    if index != NSOutlineViewDropOnItemIndex as NSInteger {
        return Some((item.map(Shared::key_of_item), index.max(0) as usize));
    }
    let key = Shared::key_of_item(item?);
    let model = shared.model.borrow();
    if model.node(key)?.group {
        return Some((Some(key), 0));
    }
    let parent = model.parent_key(key);
    let at = model.child_keys(parent).position(|k| k == key)?;
    let rect = outline.rectOfRow(unsafe { outline.rowForItem(item) });
    let point = outline.convertPoint_fromView(info.draggingLocation(), None);
    let below = point.y > rect.origin.y + rect.size.height / 2.;
    Some((parent, at + usize::from(below)))
}

pub(super) fn row_pasteboard_item(
    shared: &Shared,
    item: &AnyObject,
) -> Option<Retained<ProtocolObject<dyn NSPasteboardWriting>>> {
    let key = Shared::key_of_item(item);
    if !shared.node_is(key, |node| !node.group) {
        return None;
    }
    let entry = NSPasteboardItem::new();
    entry.setString_forType(
        &NSString::from_str(&key.to_string()),
        ns_string!(ROW_PASTEBOARD_TYPE),
    );
    Some(ProtocolObject::from_retained(entry))
}

pub(super) fn validate_row_drop(
    shared: &Shared,
    outline: &NSOutlineView,
    info: &ProtocolObject<dyn NSDraggingInfo>,
    item: Option<&AnyObject>,
    index: NSInteger,
) -> NSDragOperation {
    let Some(source) = dragged_key(info) else {
        return validate_file_drop(shared, outline, info, item, index);
    };
    let Some((parent, at)) = drop_target(shared, outline, info, item, index) else {
        return NSDragOperation::empty();
    };
    if shared.model.borrow().parent_key(source) != parent {
        return NSDragOperation::empty();
    }
    let parent_item = parent.map(|key| shared.item(key));
    unsafe { outline.setDropItem_dropChildIndex(parent_item.as_deref(), at as NSInteger) };
    NSDragOperation::Move
}

pub(super) fn accept_row_drop(
    shared: &Shared,
    outline: &NSOutlineView,
    info: &ProtocolObject<dyn NSDraggingInfo>,
    item: Option<&AnyObject>,
    index: NSInteger,
) -> bool {
    let Some(source) = dragged_key(info) else {
        return accept_file_drop(shared, outline, info, item, index);
    };
    if index < 0 {
        return false;
    }
    let parent = item.map(Shared::key_of_item);
    let Some(from) = shared
        .model
        .borrow()
        .child_keys(parent)
        .position(|k| k == source)
    else {
        return false;
    };
    // AppKit's index counts the dragged row; the moves count the list without it.
    let to = (index as usize).saturating_sub(usize::from(index as usize > from));
    if to == from {
        return true;
    }
    if !shared.model.borrow_mut().move_child(parent, from, to) {
        return false;
    }
    shared.wrote(1);
    let parent_item = parent.map(|key| shared.item(key));
    unsafe {
        outline.moveItemAtIndex_inParent_toIndex_inParent(
            from as NSInteger,
            parent_item.as_deref(),
            to as NSInteger,
            parent_item.as_deref(),
        );
    }
    let Some(handler) = shared.on_reorder.borrow().clone() else {
        return true;
    };
    let moved = {
        let model = shared.model.borrow();
        SidebarMove {
            id: model.id_for(source).unwrap_or_default(),
            parent: parent.and_then(|key| model.id_for(key)),
            index: to,
        }
    };
    shared.defer(move |window, app| handler(&moved, window, app));
    true
}

pub fn drag_files(window: &mut Window, paths: &[PathBuf]) -> bool {
    begin_drag(window, paths, None)
}

/// Like [`drag_files`], and offers Delete to other apps, which the Dock's Trash needs;
/// `on_delete` runs when the session ends that way, and the caller then trashes the files.
pub fn drag_files_deletable(
    window: &mut Window,
    paths: &[PathBuf],
    on_delete: impl FnOnce() + 'static,
) -> bool {
    begin_drag(window, paths, Some(Box::new(on_delete)))
}

fn begin_drag(window: &mut Window, paths: &[PathBuf], on_delete: Option<Delete>) -> bool {
    let Some(mtm) = MainThreadMarker::new() else {
        return false;
    };
    let view = gpui_view(window);
    let Some(event) = NSApplication::sharedApplication(mtm).currentEvent() else {
        return false;
    };
    let at = event.locationInWindow();
    let workspace = NSWorkspace::sharedWorkspace();
    let items: Vec<Retained<NSDraggingItem>> = paths
        .iter()
        .filter_map(|path| {
            let text = NSString::from_str(path.to_str()?);
            let url = NSURL::fileURLWithPath(&text);
            let item = NSDraggingItem::initWithPasteboardWriter(
                NSDraggingItem::alloc(),
                ProtocolObject::from_ref(&*url),
            );
            let frame = NSRect::new(
                NSPoint::new(at.x - DRAG_ICON / 2., at.y - DRAG_ICON / 2.),
                NSSize::new(DRAG_ICON, DRAG_ICON),
            );
            let icon = workspace.iconForFile(&text);
            unsafe { item.setDraggingFrame_contents(frame, Some(&icon)) };
            Some(item)
        })
        .collect();
    if items.is_empty() {
        return false;
    }
    let source = FileDragSource::new(mtm, on_delete);
    view.beginDraggingSessionWithItems_event_source(
        &NSArray::from_retained_slice(&items),
        &event,
        ProtocolObject::from_ref(&*source),
    );
    // AppKit does not retain the dragging source.
    DRAG_SOURCE.with(|held| *held.borrow_mut() = Some(source));
    true
}

type Delete = Box<dyn FnOnce()>;

thread_local! {
    static DRAG_SOURCE: RefCell<Option<Retained<FileDragSource>>> = const { RefCell::new(None) };
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "NGSidebarFileDragSource"]
    #[ivars = RefCell<Option<Delete>>]
    struct FileDragSource;

    unsafe impl NSObjectProtocol for FileDragSource {}

    unsafe impl NSDraggingSource for FileDragSource {
        #[unsafe(method(draggingSession:sourceOperationMaskForDraggingContext:))]
        fn operation_mask(&self, _: &NSDraggingSession, context: NSDraggingContext) -> NSDragOperation {
            source_mask(context, self.ivars().borrow().is_some())
        }

        // A receiver moves a file itself; only a drop on the Dock's Trash ends with Delete and leaves the removal to us.
        #[unsafe(method(draggingSession:endedAtPoint:operation:))]
        fn ended(&self, _: &NSDraggingSession, _: NSPoint, operation: NSDragOperation) {
            let delete = self.ivars().borrow_mut().take();
            if let Some(delete) = delete.filter(|_| operation == NSDragOperation::Delete) {
                delete();
            }
        }
    }
);

fn source_mask(context: NSDraggingContext, deletable: bool) -> NSDragOperation {
    let mask = NSDragOperation::Generic | NSDragOperation::Move | NSDragOperation::Copy;
    if deletable && context == NSDraggingContext::OutsideApplication {
        mask | NSDragOperation::Delete
    } else {
        mask
    }
}

impl FileDragSource {
    fn new(mtm: MainThreadMarker, on_delete: Option<Delete>) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(RefCell::new(on_delete));
        unsafe { msg_send![super(this), init] }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delete_goes_only_to_other_apps_and_only_when_offered() {
        let kept = NSDragOperation::Generic | NSDragOperation::Move | NSDragOperation::Copy;
        let outside = NSDraggingContext::OutsideApplication;
        let within = NSDraggingContext::WithinApplication;
        assert_eq!(source_mask(outside, false), kept);
        assert_eq!(source_mask(within, false), kept);
        assert_eq!(source_mask(within, true), kept);
        assert_eq!(source_mask(outside, true), kept | NSDragOperation::Delete);
    }
}
