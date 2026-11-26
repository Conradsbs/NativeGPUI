mod cell;
mod diff;
mod dragdrop;
mod model;
mod peek;
mod source;

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::PathBuf;
use std::ptr::NonNull;
use std::rc::Rc;

use block2::{RcBlock, StackBlock};
use gpui::{AnyWindowHandle, App, AsyncWindowContext, Global, Pixels, SharedString, Window, px};
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObjectProtocol, ProtocolObject};
use objc2::{ClassType, DefinedClass, MainThreadOnly, Message, define_class, msg_send, sel};
use objc2_app_kit::{
    NSAutoresizingMaskOptions, NSBezierPath, NSColor, NSControl, NSControlTextEditingDelegate,
    NSDragOperation, NSDraggingInfo, NSMenu, NSMenuDelegate, NSOutlineView,
    NSOutlineViewDataSource, NSOutlineViewDelegate, NSPasteboardTypeFileURL, NSPasteboardWriting,
    NSResponder, NSScreen, NSScrollView, NSSplitViewController, NSSplitViewItem, NSTableColumn,
    NSTableColumnResizingOptions, NSTableView, NSTableViewColumnAutoresizingStyle,
    NSTableViewRowSizeStyle, NSTableViewStyle, NSTintConfiguration, NSToolbar, NSToolbarDelegate,
    NSToolbarDisplayMode, NSToolbarToggleSidebarItemIdentifier, NSView, NSViewController,
    NSVisualEffectBlendingMode, NSVisualEffectState, NSVisualEffectView, NSWindow,
    NSWindowDidBecomeKeyNotification, NSWindowDidResignKeyNotification, NSWindowOrderingMode,
    NSWindowStyleMask, NSWindowToolbarStyle,
};
use objc2_foundation::{
    MainThreadMarker, NSArray, NSEdgeInsets, NSIndexSet, NSInteger, NSKeyValueObservingOptions,
    NSNotification, NSNotificationCenter, NSNumber, NSObject,
    NSObjectNSKeyValueObserverRegistration, NSPoint, NSRect, NSSize, NSString, ns_string,
};
use objc2_quartz_core::CAAutoresizingMask;

use crate::Material;
use crate::bridge::appkit::{Container, draw_now, gpui_view, rects_equal};
use crate::controls::MenuEntry;
use crate::materials::RawMaterial;
use crate::tokens::{self, SystemColor};

use self::cell::{SidebarCell, row_view, tint_rows};
pub use self::cell::{emoji_preview, svg_image, system_symbol, system_template};
use self::diff::{SavedState, apply_diff, expand_groups, plan_diff, reveal};
use self::dragdrop::{
    ROW_PASTEBOARD_TYPE, accept_row_drop, row_pasteboard_item, validate_row_drop,
};
pub use self::dragdrop::{
    FOLDER_PASTEBOARD_TYPE, ITEM_PASTEBOARD_TYPE, drag_files, drag_files_deletable,
};
use self::model::{Model, Node};

pub const BADGE_GAP: f64 = 6.0;

pub const CORE_TYPES_BUNDLE: &str = "/System/Library/CoreServices/CoreTypes.bundle";

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum SidebarIcon {
    Symbol(SharedString),
    /// A symbol, else this fallback SF symbol (resolved on the main thread).
    SymbolOrFallback(SharedString, SharedString),
    /// A symbol, else this CoreTypes resource.
    SymbolOrResource(SharedString, SharedString),
    SystemResource(SharedString),
    Dot(Option<(u8, u8, u8)>),
    Dots,
    /// A template symbol in this colour wherever AppKit tints the row.
    TintedSymbol(SharedString, SystemColor),
    /// A symbol (or fallback SF symbol) tinted in this colour.
    TintedSymbolOrFallback(SharedString, SharedString, SystemColor),
    /// A symbol (or CoreTypes fallback resource) tinted in this colour.
    TintedSymbolOrResource(SharedString, SharedString, SystemColor),
    /// Inline SVG markup (or an absolute `.svg` file path). Monochrome SVGs act as templates;
    /// multi-colour SVGs render in full colour.
    Svg(SharedString),
    /// An SVG rendered as a template tinted with this colour wherever AppKit tints the row.
    TintedSvg(SharedString, SystemColor),
    /// An emoji drawn at the row's icon size (e.g. a customised folder's emoji).
    Emoji(SharedString),
    /// The file's own icon from `NSWorkspace::iconForFile:` (e.g. a pasted folder `Icon\r`).
    FileIcon(SharedString),
}

#[derive(Clone, Debug)]
pub struct SidebarItem {
    id: SharedString,
    title: SharedString,
    icon: Option<SidebarIcon>,
    badge: Option<i64>,
    progress: Option<f64>,
    eject: bool,
    drops: bool,
    muted: bool,
    group: bool,
    children: Vec<SidebarItem>,
}

pub fn sidebar_item(id: impl Into<SharedString>, title: impl Into<SharedString>) -> SidebarItem {
    SidebarItem {
        id: id.into(),
        title: title.into(),
        icon: None,
        badge: None,
        progress: None,
        eject: false,
        drops: false,
        muted: false,
        group: false,
        children: Vec::new(),
    }
}

pub fn sidebar_group(id: impl Into<SharedString>, title: impl Into<SharedString>) -> SidebarItem {
    SidebarItem {
        group: true,
        ..sidebar_item(id, title)
    }
}

impl SidebarItem {
    pub fn symbol(self, name: impl Into<SharedString>) -> Self {
        self.icon(SidebarIcon::Symbol(name.into()))
    }

    pub fn tinted_symbol(self, name: impl Into<SharedString>, color: SystemColor) -> Self {
        self.icon(SidebarIcon::TintedSymbol(name.into(), color))
    }

    pub fn svg(self, svg: impl Into<SharedString>) -> Self {
        self.icon(SidebarIcon::Svg(svg.into()))
    }

    pub fn tinted_svg(self, svg: impl Into<SharedString>, color: SystemColor) -> Self {
        self.icon(SidebarIcon::TintedSvg(svg.into(), color))
    }

    pub fn system_image(self, resource: impl Into<SharedString>) -> Self {
        self.icon(SidebarIcon::SystemResource(resource.into()))
    }

    pub fn icon(mut self, icon: SidebarIcon) -> Self {
        self.icon = Some(icon);
        self
    }

    pub fn ejectable(mut self, ejectable: bool) -> Self {
        self.eject = ejectable;
        self
    }

    pub fn accepts_drops(mut self, accepts: bool) -> Self {
        self.drops = accepts;
        self
    }

    /// Inks a template icon grey rather than in the accent colour while its window is key.
    pub fn muted(mut self, muted: bool) -> Self {
        self.muted = muted;
        self
    }

    pub fn badge(mut self, count: i64) -> Self {
        self.badge = Some(count);
        self
    }

    /// Shows a circular upload/sync progress indicator on the trailing edge of the row:
    /// `Some(f)` with `f < 0.0` spins an indeterminate arc; `Some(0.0..=1.0)` draws a pie fill.
    pub fn progress(mut self, progress: Option<f64>) -> Self {
        self.progress = progress;
        self
    }

    pub fn child(mut self, item: SidebarItem) -> Self {
        self.children.push(item);
        self
    }

    pub fn children(mut self, items: impl IntoIterator<Item = SidebarItem>) -> Self {
        self.children.extend(items);
        self
    }
}

/// The design margin above the first sidebar row once the safe area's
/// title-bar inset is replaced by a fixed one: the first section title then
/// sits as far below the panel's top edge as the row icons sit from its side.
const SIDEBAR_TOP_MARGIN: f64 = 13.;

#[derive(Copy, Clone, PartialEq, Eq, Debug, Default)]
pub enum PaneAlign {
    #[default]
    WindowAligned,
    FillPane,
}

#[derive(Copy, Clone, PartialEq, Eq, Debug, Default)]
pub enum SidebarRowSize {
    #[default]
    System,
    Small,
    Medium,
    Large,
}

impl SidebarRowSize {
    fn appkit(self) -> NSTableViewRowSizeStyle {
        match self {
            Self::System => NSTableViewRowSizeStyle::Default,
            Self::Small => NSTableViewRowSizeStyle::Small,
            Self::Medium => NSTableViewRowSizeStyle::Medium,
            Self::Large => NSTableViewRowSizeStyle::Large,
        }
    }

    fn icon_points(style: NSTableViewRowSizeStyle) -> f64 {
        match style {
            NSTableViewRowSizeStyle::Small => 15.,
            NSTableViewRowSizeStyle::Large => 21.,
            _ => 17.,
        }
    }
}

#[derive(Clone, Debug)]
pub struct SidebarOptions {
    pub thickness: Pixels,
    pub min_thickness: Pixels,
    /// Ignored unless above `min_thickness`.
    pub max_thickness: Pixels,
    pub toolbar: bool,
    pub collapsed: bool,
    pub expand_groups: bool,
    pub row_size: SidebarRowSize,
    pub align: PaneAlign,
    /// Re-parent [`crate::Layer::Below`] containers into the content pane and mirror GPUI's frame.
    pub adopt_below_layer: bool,
    pub reorderable: bool,
    pub content_min_thickness: Pixels,
    pub backdrop: Option<Material>,
    /// A separator-coloured line down the sidebar's trailing edge.
    pub edge_rule: bool,
}

impl Default for SidebarOptions {
    fn default() -> Self {
        Self {
            thickness: px(240.),
            min_thickness: px(180.),
            max_thickness: px(360.),
            toolbar: true,
            collapsed: false,
            expand_groups: true,
            row_size: SidebarRowSize::default(),
            align: PaneAlign::WindowAligned,
            adopt_below_layer: true,
            reorderable: false,
            content_min_thickness: px(0.),
            backdrop: Some(Material::Card),
            edge_rule: false,
        }
    }
}

#[derive(Copy, Clone, PartialEq, Debug, Default)]
pub struct SidebarMetrics {
    pub left: Pixels,
    pub top: Pixels,
    pub right: Pixels,
    pub bottom: Pixels,
    pub thickness: Pixels,
    pub collapsed: bool,
}

impl Global for SidebarMetrics {}

#[derive(Copy, Clone, PartialEq, Eq, Debug, Default)]
pub struct SidebarDiff {
    pub unchanged: bool,
    pub reloaded_items: usize,
    pub inserted: usize,
    pub removed: usize,
    pub moved: usize,
    pub full_reloads: usize,
}

#[derive(Copy, Clone, PartialEq, Debug)]
pub struct SidebarProbe {
    pub behavior: isize,
    pub allows_full_height_layout: bool,
    pub style: isize,
    pub effective_style: isize,
    pub row_size_style: isize,
    pub effective_row_size_style: isize,
    pub row_height: f64,
    pub indentation_per_level: f64,
    pub divider_thickness: f64,
    pub rows: isize,
    pub backdrop_material: isize,
    pub toolbar_items: usize,
    pub scroll_draws_background: bool,
    pub outline_is_first_responder: bool,
}

#[derive(Copy, Clone, PartialEq, Debug)]
pub struct RowLayout {
    pub row: NSRect,
    pub cell: NSRect,
    pub icon: NSRect,
    pub title: NSRect,
    pub badge: NSRect,
    pub level: isize,
    pub expanded: bool,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct SidebarDrop {
    pub paths: Vec<PathBuf>,
    pub group: SharedString,
    pub index: usize,
    pub onto: Option<SharedString>,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct SidebarMove {
    pub id: SharedString,
    pub parent: Option<SharedString>,
    pub index: usize,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct SidebarExpand {
    pub id: SharedString,
    pub expanded: bool,
}

type SelectHandler = Rc<dyn Fn(&Option<SharedString>, &mut Window, &mut App)>;
type ReorderHandler = Rc<dyn Fn(&SidebarMove, &mut Window, &mut App)>;
type EjectHandler = Rc<dyn Fn(&SharedString, &mut Window, &mut App)>;
type DropHandler = Rc<dyn Fn(&SidebarDrop, &mut Window, &mut App)>;
type ExpandHandler = Rc<dyn Fn(&SidebarExpand, &mut Window, &mut App)>;
type MenuHandler = Rc<dyn Fn(&SharedString) -> Vec<MenuEntry>>;
type MenuPickHandler = Rc<dyn Fn(&SharedString, usize, &mut Window, &mut App)>;

struct Shared {
    model: RefCell<Model>,
    interned: RefCell<HashMap<u64, Retained<NSNumber>>>,
    on_select: RefCell<Option<SelectHandler>>,
    on_reorder: RefCell<Option<ReorderHandler>>,
    on_eject: RefCell<Option<EjectHandler>>,
    on_drop_paths: RefCell<Option<DropHandler>>,
    on_expand: RefCell<Option<ExpandHandler>>,
    on_menu: RefCell<Option<(MenuHandler, MenuPickHandler)>>,
    menu_row: RefCell<Option<SharedString>>,
    suppress: Cell<u32>,
    expanding: Cell<u32>,
    writes: Cell<u64>,
    cx: AsyncWindowContext,
    expand_groups: Cell<bool>,
    outline: Retained<NSOutlineView>,
}

impl Shared {
    // NSOutlineView tracks items by identity, so each key keeps one NSNumber.
    fn item(&self, key: u64) -> Retained<AnyObject> {
        let number = self
            .interned
            .borrow_mut()
            .entry(key)
            .or_insert_with(|| NSNumber::new_i64(key as i64))
            .clone();
        unsafe { Retained::cast_unchecked::<AnyObject>(number) }
    }

    fn key_of_item(item: &AnyObject) -> u64 {
        let raw: i64 = unsafe { msg_send![item, longLongValue] };
        raw as u64
    }

    fn item_for_id(&self, id: &str) -> Option<Retained<AnyObject>> {
        self.model.borrow().key_for_id(id).map(|key| self.item(key))
    }

    fn node_is(&self, key: u64, test: impl FnOnce(&Node) -> bool) -> bool {
        self.model.borrow().node(key).is_some_and(test)
    }

    fn id_at_row(&self, row: NSInteger) -> Option<SharedString> {
        if row < 0 {
            return None;
        }
        let item = self.outline.itemAtRow(row)?;
        self.model.borrow().id_for(Self::key_of_item(&item))
    }

    fn selected_id(&self) -> Option<SharedString> {
        self.id_at_row(self.outline.selectedRow())
    }

    fn wrote(&self, count: u64) {
        self.writes.set(self.writes.get() + count);
    }

    fn quietly(&self, change: impl FnOnce()) {
        raised(&self.suppress, change)
    }

    // The outline view tells its delegate of `expandItem:` exactly as of a click on a disclosure.
    fn expanding<R>(&self, change: impl FnOnce() -> R) -> R {
        raised(&self.expanding, change)
    }

    fn defer(&self, run: impl FnOnce(&mut Window, &mut App) + 'static) {
        self.cx
            .spawn(async move |cx| {
                let _ = cx.update(run);
            })
            .detach();
    }
}

fn raised<R>(depth: &Cell<u32>, change: impl FnOnce() -> R) -> R {
    depth.set(depth.get() + 1);
    let result = change();
    depth.set(depth.get() - 1);
    result
}

struct Views {
    scroll: Retained<SidebarScroll>,
    split: Retained<NSSplitViewController>,
    sidebar_item: Retained<NSSplitViewItem>,
    pane: Retained<ContentPane>,
    _source: Retained<NSObject>,
    toolbar: Retained<NSToolbar>,
    _toolbar_delegate: Retained<SidebarToolbarDelegate>,
    content_item: Retained<NSSplitViewItem>,
    inspector: RefCell<Option<Inspector>>,
    inspector_asked: Cell<bool>,
    backdrop: Option<Retained<NSVisualEffectView>>,
    sidebar_resized: Rc<Cell<Option<f64>>>,
    sidebar_moving: Rc<Cell<bool>>,
    peek: peek::Peek,
}

struct Inspector {
    item: Retained<NSSplitViewItem>,
    controller: Retained<NSViewController>,
    footer: Retained<NSVisualEffectView>,
    resized: Rc<Cell<Option<f64>>>,
    sliding: Rc<Cell<bool>>,
    shut: Rc<Cell<bool>>,
    observer: Retained<ProtocolObject<dyn NSObjectProtocol>>,
}

impl Drop for Inspector {
    fn drop(&mut self) {
        unsafe { NSNotificationCenter::defaultCenter().removeObserver(self.observer.as_ref()) };
    }
}

struct SidebarState {
    views: Views,
    shared: Rc<Shared>,
    pane_shared: Rc<PaneShared>,
    observers: Vec<Retained<ProtocolObject<dyn NSObjectProtocol>>>,
    insets: (Retained<NSWindow>, Retained<InsetObserver>),
}

define_class!(
    /// Hiding the toolbar or the tab bar moves the safe area but never resizes the pane.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "NGSidebarInsetObserver"]
    #[ivars = Retained<ContentPane>]
    struct InsetObserver;

    unsafe impl NSObjectProtocol for InsetObserver {}

    impl InsetObserver {
        #[unsafe(method(observeValueForKeyPath:ofObject:change:context:))]
        fn observe_value(
            &self,
            _key_path: Option<&NSString>,
            _object: *mut AnyObject,
            _change: *mut AnyObject,
            _context: *mut std::ffi::c_void,
        ) {
            self.ivars().setNeedsLayout(true);
        }
    }
);

fn observe_insets(
    window: &NSWindow,
    pane: &Retained<ContentPane>,
) -> (Retained<NSWindow>, Retained<InsetObserver>) {
    let observer = InsetObserver::alloc(MainThreadMarker::from(window)).set_ivars(pane.clone());
    let observer: Retained<InsetObserver> = unsafe { msg_send![super(observer), init] };
    unsafe {
        window.addObserver_forKeyPath_options_context(
            &observer,
            ns_string!("contentLayoutRect"),
            NSKeyValueObservingOptions::empty(),
            std::ptr::null_mut(),
        );
    }
    (window.retain(), observer)
}

impl Drop for SidebarState {
    fn drop(&mut self) {
        let (window, observer) = &self.insets;
        unsafe { window.removeObserver_forKeyPath(observer, ns_string!("contentLayoutRect")) };
        let center = NSNotificationCenter::defaultCenter();
        for observer in &self.observers {
            unsafe { center.removeObserver(observer.as_ref()) };
        }
        // A closing tab draws once more after its state is gone; rows kept past their source throw.
        let outline = &self.shared.outline;
        unsafe {
            outline.setDataSource(None);
            outline.setDelegate(None);
        }
        outline.reloadData();
    }
}

impl SidebarState {
    fn align(&self) {
        self.pane_shared.align(&self.views.pane);
    }

    fn relayout(&self) {
        self.views.split.view().layoutSubtreeIfNeeded();
        self.align();
    }
}

// Only a divider the user drags posts its index, telling a drag shut from an asked collapse.
fn observe_divider(
    split: &NSSplitViewController,
    resized: impl Fn(Option<NSInteger>) + 'static,
) -> Retained<ProtocolObject<dyn NSObjectProtocol>> {
    let block = RcBlock::new(move |note: NonNull<NSNotification>| {
        let dragged = unsafe { note.as_ref() }.userInfo().and_then(|info| {
            let index: Option<Retained<AnyObject>> =
                unsafe { msg_send![&*info, objectForKey: ns_string!("NSSplitViewDividerIndex")] };
            index.map(|index| unsafe { msg_send![&*index, integerValue] })
        });
        resized(dragged);
    });
    unsafe {
        NSNotificationCenter::defaultCenter().addObserverForName_object_queue_usingBlock(
            Some(objc2_app_kit::NSSplitViewDidResizeSubviewsNotification),
            Some(&split.splitView()),
            None,
            &block,
        )
    }
}

fn observe_inspector(
    split: &NSSplitViewController,
    item: &NSSplitViewItem,
    view: &NSView,
    resized: &Rc<Cell<Option<f64>>>,
    sliding: &Rc<Cell<bool>>,
    shut: &Rc<Cell<bool>>,
) -> Retained<ProtocolObject<dyn NSObjectProtocol>> {
    let (item, view) = (item.retain(), view.retain());
    let (resized, sliding, shut) = (resized.clone(), sliding.clone(), shut.clone());
    observe_divider(split, move |_| {
        if sliding.get() {
            return;
        }
        if !item.isCollapsed() {
            resized.set(Some(view.frame().size.width));
        } else if !shut.get() {
            // A collapse nobody asked for is the user's drag.
            resized.set(Some(0.));
        }
    })
}

fn observe_sidebar(
    split: &NSSplitViewController,
    item: &NSSplitViewItem,
    view: &NSView,
    resized: &Rc<Cell<Option<f64>>>,
    moving: &Rc<Cell<bool>>,
) -> Retained<ProtocolObject<dyn NSObjectProtocol>> {
    let (item, view) = (item.retain(), view.retain());
    let (resized, moving) = (resized.clone(), moving.clone());
    observe_divider(split, move |dragged| {
        if moving.get() || item.isCollapsed() || dragged != Some(0) {
            return;
        }
        // The item's wrapper: the view inside it lags a divider move by a turn.
        let host = unsafe { view.superview() }.unwrap_or_else(|| view.clone());
        resized.set(Some(host.frame().size.width));
    })
}

fn observe_key_state(
    window: &NSWindow,
    shared: &Rc<Shared>,
) -> Vec<Retained<ProtocolObject<dyn NSObjectProtocol>>> {
    let center = NSNotificationCenter::defaultCenter();
    unsafe {
        [
            NSWindowDidBecomeKeyNotification,
            NSWindowDidResignKeyNotification,
        ]
    }
    .into_iter()
    .map(|name| {
        let shared = shared.clone();
        let block = RcBlock::new(move |_: NonNull<NSNotification>| tint_rows(&shared.outline));
        unsafe {
            center.addObserverForName_object_queue_usingBlock(
                Some(name),
                Some(window),
                None,
                &block,
            )
        }
    })
    .collect()
}

#[derive(Clone)]
pub struct NativeSidebar(Rc<SidebarState>);

#[derive(Default)]
struct Sidebars(HashMap<AnyWindowHandle, NativeSidebar>);
impl Global for Sidebars {}

impl NativeSidebar {
    pub fn install(window: &mut Window, cx: &mut App, options: SidebarOptions) -> Self {
        if let Some(existing) = Self::get(window, cx) {
            return existing;
        }
        let sidebar = build(window, cx, options);
        if cx.try_global::<Sidebars>().is_none() {
            cx.on_window_closed(|cx, closed| {
                cx.default_global::<Sidebars>()
                    .0
                    .retain(|handle, _| handle.window_id() != closed);
            })
            .detach();
        }
        cx.default_global::<Sidebars>()
            .0
            .insert(window.window_handle(), sidebar.clone());
        sidebar
    }

    pub fn get(window: &Window, cx: &App) -> Option<Self> {
        cx.try_global::<Sidebars>()?
            .0
            .get(&window.window_handle())
            .cloned()
    }

    pub fn update(&self, items: &[SidebarItem]) -> SidebarDiff {
        let state = &*self.0;
        state.align();

        let next = Model::build(items);
        // Model first, AppKit second: every delta call in `apply_diff` re-enters the data source.
        let plan = plan_diff(&state.shared.model.borrow(), &next);
        *state.shared.model.borrow_mut() = next;
        state.shared.expanding(|| apply_diff(state, plan))
    }

    pub fn set_selected(&self, id: Option<&str>) {
        let state = &*self.0;
        let outline = &state.shared.outline;

        let wanted = id.and_then(|id| {
            let model = state.shared.model.borrow();
            let keys = model.keys_for_id(id);
            keys.iter()
                .copied()
                .find(|&key| {
                    model.parent_key(key).is_none_or(|parent| unsafe {
                        outline.isItemExpanded(Some(&state.shared.item(parent)))
                    })
                })
                .or_else(|| keys.first().copied())
        });
        let row = match wanted {
            Some(key) => {
                state.shared.expanding(|| reveal(state, key));
                unsafe { outline.rowForItem(Some(&state.shared.item(key))) }
            }
            None => -1,
        };
        if row == outline.selectedRow() {
            return;
        }

        state.shared.quietly(|| {
            state.shared.wrote(1);
            if row < 0 {
                unsafe { outline.deselectAll(None) };
            } else {
                outline.selectRowIndexes_byExtendingSelection(
                    &NSIndexSet::indexSetWithIndex(row as usize),
                    false,
                );
            }
        });
    }

    pub fn selected(&self) -> Option<SharedString> {
        self.0.shared.selected_id()
    }

    pub fn on_select(
        &self,
        handler: impl Fn(&Option<SharedString>, &mut Window, &mut App) + 'static,
    ) {
        *self.0.shared.on_select.borrow_mut() = Some(Rc::new(handler));
    }

    pub fn on_menu(
        &self,
        entries: impl Fn(&SharedString) -> Vec<MenuEntry> + 'static,
        picked: impl Fn(&SharedString, usize, &mut Window, &mut App) + 'static,
    ) {
        *self.0.shared.on_menu.borrow_mut() = Some((Rc::new(entries), Rc::new(picked)));
    }

    pub fn on_reorder(&self, handler: impl Fn(&SidebarMove, &mut Window, &mut App) + 'static) {
        *self.0.shared.on_reorder.borrow_mut() = Some(Rc::new(handler));
    }

    pub fn on_drop_paths(&self, handler: impl Fn(&SidebarDrop, &mut Window, &mut App) + 'static) {
        *self.0.shared.on_drop_paths.borrow_mut() = Some(Rc::new(handler));
    }

    pub fn on_eject(&self, handler: impl Fn(&SharedString, &mut Window, &mut App) + 'static) {
        *self.0.shared.on_eject.borrow_mut() = Some(Rc::new(handler));
    }

    pub fn on_expand(&self, handler: impl Fn(&SidebarExpand, &mut Window, &mut App) + 'static) {
        *self.0.shared.on_expand.borrow_mut() = Some(Rc::new(handler));
    }

    pub fn toggle(&self) {
        // Toggled while peeking, the sidebar stays: it opens in place.
        self.end_peek(false);
        unsafe { self.0.views.split.toggleSidebar(None) };
    }

    /// Shows the collapsed sidebar for a moment over the content (its
    /// rows in a floating card that slides in from the leading edge), or
    /// slides it away again. Nothing happens while the sidebar is open.
    pub fn peek(&self, show: bool) {
        if !show {
            self.end_peek(true);
            return;
        }
        if !self.is_collapsed() {
            return;
        }
        let views = &self.0.views;
        // A collapsed sidebar keeps the width it had open.
        let width = views.scroll.frame().size.width;
        let width = if width >= 120. { width } else { 240. };
        views.peek.show(&views.scroll, &self.0.shared.outline, width);
    }

    fn end_peek(&self, animated: bool) {
        let views = &self.0.views;
        let home: Retained<NSScrollView> = Retained::into_super(views.scroll.clone());
        views.peek.hide(&home, &self.0.shared.outline, animated);
    }

    pub fn is_peeking(&self) -> bool {
        self.0.views.peek.is_shown()
    }

    /// Where the peeking card ends, in points from the window's leading edge.
    pub fn peek_edge(&self) -> Pixels {
        px(self.0.views.peek.right() as f32)
    }

    pub fn set_collapsed(&self, collapsed: bool) {
        if self.0.views.sidebar_item.isCollapsed() != collapsed {
            self.toggle();
        }
    }

    pub fn is_collapsed(&self) -> bool {
        self.0.views.sidebar_item.isCollapsed()
    }

    /// Height of the window's bottom bars: keeps the last rows and the edge
    /// rule above the strip they draw beneath the sidebar.
    pub fn set_bar_inset(&self, height: Pixels) {
        let scroll = &self.0.views.scroll;
        let _: () = unsafe { msg_send![scroll, setBarInset: height.to_f64()] };
    }

    pub fn set_row_size(&self, size: SidebarRowSize) {
        let state = &*self.0;
        let outline = &state.shared.outline;
        let wanted = size.appkit();
        if outline.rowSizeStyle() == wanted {
            return;
        }
        let saved = SavedState::capture(state);
        outline.setRowSizeStyle(wanted);
        state.shared.expanding(|| {
            outline.reloadData();
            expand_groups(state);
            saved.restore(state);
        });
        state.shared.wrote(1);
        state.align();
    }

    pub fn row_size(&self) -> SidebarRowSize {
        match self.0.shared.outline.rowSizeStyle() {
            NSTableViewRowSizeStyle::Small => SidebarRowSize::Small,
            NSTableViewRowSizeStyle::Medium => SidebarRowSize::Medium,
            NSTableViewRowSizeStyle::Large => SidebarRowSize::Large,
            _ => SidebarRowSize::System,
        }
    }

    pub fn set_thickness(&self, thickness: Pixels) {
        let views = &self.0.views;
        views.sidebar_moving.set(true);
        views
            .split
            .splitView()
            .setPosition_ofDividerAtIndex(thickness.to_f64(), 0);
        views.sidebar_moving.set(false);
        self.0.align();
    }

    /// The width the user last dragged the sidebar to.
    pub fn take_sidebar_resize(&self) -> Option<Pixels> {
        self.0
            .views
            .sidebar_resized
            .take()
            .map(|width| px(width as f32))
    }

    pub fn set_thickness_limits(&self, min: Pixels, max: Pixels) {
        let item = &self.0.views.sidebar_item;
        item.setMinimumThickness(min.to_f64());
        item.setMaximumThickness(max.to_f64());
        self.0.relayout();
    }

    /// Opens the trailing inspector at `thickness` or collapses it; the first call never animates.
    pub fn set_inspector(&self, thickness: Option<Pixels>, min: Pixels, max: Pixels) {
        let mtm = self.0.views.split.mtm();
        let mut slot = self.0.views.inspector.borrow_mut();
        let animate = self.0.views.inspector_asked.replace(true)
            && self
                .window_frame_window()
                .is_some_and(|window| window.isVisible());
        let created = slot.is_none();
        let inspector = match (thickness, slot.as_ref()) {
            (None, None) => return,
            (_, Some(inspector)) => inspector,
            (Some(thickness), None) => {
                let controller = NSViewController::init(NSViewController::alloc(mtm));
                // An item starts at its view's width; AppKit has no thickness to set.
                let view = NSView::initWithFrame(
                    NSView::alloc(mtm),
                    NSRect::new(NSPoint::ZERO, NSSize::new(thickness.to_f64(), 0.)),
                );
                let footer =
                    NSVisualEffectView::initWithFrame(NSVisualEffectView::alloc(mtm), NSRect::ZERO);
                footer.setMaterial(RawMaterial::ContentBackground.appkit());
                footer.setBlendingMode(NSVisualEffectBlendingMode::WithinWindow);
                footer.setAutoresizingMask(
                    NSAutoresizingMaskOptions::ViewWidthSizable
                        | NSAutoresizingMaskOptions::ViewMaxYMargin,
                );
                footer.setHidden(true);
                view.addSubview(&footer);
                controller.setView(&view);
                let item = NSSplitViewItem::inspectorWithViewController(&controller);
                item.setCanCollapse(true);
                item.setCollapsed(animate);
                item.setHoldingPriority(self.0.views.content_item.holdingPriority() + 1.);
                item.setMinimumThickness(min.to_f64());
                item.setMaximumThickness(max.to_f64());
                self.0.views.split.addSplitViewItem(&item);
                let resized = Rc::new(Cell::new(None));
                let sliding = Rc::new(Cell::new(false));
                let shut = Rc::new(Cell::new(false));
                let observer =
                    observe_inspector(&self.0.views.split, &item, &view, &resized, &sliding, &shut);
                slot.insert(Inspector {
                    item,
                    controller,
                    footer,
                    resized,
                    sliding,
                    shut,
                    observer,
                })
            }
        };
        let collapse = thickness.is_none();
        inspector.shut.set(collapse);
        let settled = inspector.item.isCollapsed() == collapse;
        if settled && !created {
            return;
        }
        if !settled {
            if let Some(thickness) = thickness.filter(|_| !created) {
                // A collapsed item opens at its view's width, the width it had when it collapsed.
                let view = inspector.controller.view();
                view.setFrameSize(NSSize::new(thickness.to_f64(), view.frame().size.height));
            }
            if animate {
                inspector.sliding.set(true);
                let item = inspector.item.clone();
                let sliding = inspector.sliding.clone();
                objc2_app_kit::NSAnimationContext::runAnimationGroup_completionHandler(
                    &StackBlock::new(move |_| {
                        let animator: Retained<NSSplitViewItem> =
                            unsafe { msg_send![&*item, animator] };
                        animator.setCollapsed(collapse);
                    }),
                    Some(&StackBlock::new(move || sliding.set(false)).copy()),
                );
            } else {
                inspector.item.setCollapsed(collapse);
            }
        }
        self.0.relayout();
    }

    /// Sets a shown inspector's thickness, as dragging its divider there would.
    pub fn set_inspector_thickness(&self, thickness: Pixels) {
        let slot = self.0.views.inspector.borrow();
        let Some(inspector) = slot
            .as_ref()
            .filter(|inspector| !inspector.item.isCollapsed())
        else {
            return;
        };
        let split = self.0.views.split.splitView();
        let divider = self.0.views.split.splitViewItems().count() as isize - 2;
        let position = split.bounds().size.width - split.dividerThickness() - thickness.to_f64();
        inspector.sliding.set(true);
        split.setPosition_ofDividerAtIndex(position, divider);
        self.0.views.split.view().layoutSubtreeIfNeeded();
        inspector.sliding.set(false);
        self.0.align();
    }

    /// The width AppKit last resized the inspector to, zero once dragged shut; own slides excluded.
    pub fn take_inspector_resize(&self) -> Option<Pixels> {
        let slot = self.0.views.inspector.borrow();
        slot.as_ref()?.resized.take().map(|width| px(width as f32))
    }

    /// The content background along the inspector's foot, `height` tall; zero hides it.
    pub fn set_inspector_footer(&self, height: Pixels) {
        let slot = self.0.views.inspector.borrow();
        let Some(inspector) = slot.as_ref() else {
            return;
        };
        let footer = &inspector.footer;
        let hidden = height <= px(0.);
        if footer.isHidden() != hidden {
            footer.setHidden(hidden);
        }
        let width = inspector.controller.view().bounds().size.width;
        let wanted = NSRect::new(NSPoint::ZERO, NSSize::new(width, height.to_f64()));
        if !hidden && !rects_equal(footer.frame(), wanted) {
            footer.setFrame(wanted);
        }
    }

    pub fn set_toolbar(&self, visible: bool) {
        let Some(window) = self.window_frame_window() else {
            return;
        };
        if window.toolbar().is_some() == visible {
            return;
        }
        window.setToolbar(visible.then(|| self.0.views.toolbar.clone()).as_deref());
        self.0.relayout();
    }

    pub fn has_toolbar(&self) -> bool {
        self.window_frame_window()
            .is_some_and(|w| w.toolbar().is_some())
    }

    pub fn set_expand_groups(&self, expand: bool) {
        self.0.shared.expand_groups.set(expand);
        self.0.shared.expanding(|| expand_groups(&self.0));
    }

    pub fn expands_groups(&self) -> bool {
        self.0.shared.expand_groups.get()
    }

    pub fn set_backdrop(&self, material: Material) {
        if let Some(view) = self.0.views.backdrop.as_ref() {
            view.setMaterial(RawMaterial::from(material).appkit());
        }
    }

    pub fn set_expanded(&self, id: &str, expanded: bool) {
        let state = &*self.0;
        let outline = &state.shared.outline;
        let Some(item) = state.shared.item_for_id(id) else {
            return;
        };
        if unsafe { outline.isItemExpanded(Some(&item)) } == expanded {
            return;
        }
        state.shared.wrote(1);
        state.shared.expanding(|| unsafe {
            if expanded {
                outline.expandItem(Some(&item));
            } else {
                outline.collapseItem(Some(&item));
            }
        });
    }

    pub fn is_expanded(&self, id: &str) -> bool {
        self.0
            .shared
            .item_for_id(id)
            .is_some_and(|item| unsafe { self.0.shared.outline.isItemExpanded(Some(&item)) })
    }

    pub fn scroll_offset(&self) -> f32 {
        self.0.views.scroll.contentView().bounds().origin.y as f32
    }

    pub fn scroll_to(&self, offset: f32) {
        let clip = self.0.views.scroll.contentView();
        clip.scrollToPoint(NSPoint::new(clip.bounds().origin.x, offset as f64));
        self.0.views.scroll.reflectScrolledClipView(&clip);
    }

    pub fn metrics(&self) -> SidebarMetrics {
        self.0.pane_shared.metrics.get()
    }

    pub fn align_count(&self) -> u64 {
        self.0.pane_shared.align_count.get()
    }

    pub fn frame_corrections(&self) -> u64 {
        self.0.pane_shared.corrections.get()
    }

    pub fn appkit_writes(&self) -> u64 {
        self.0.shared.writes.get()
    }

    pub fn gpui_frame(&self) -> NSRect {
        self.0.pane_shared.gpui.frame()
    }

    pub fn content_view_size(&self) -> NSSize {
        self.window_frame_window()
            .and_then(|w| w.contentView())
            .map_or(NSSize::ZERO, |v| v.frame().size)
    }

    pub fn pane_rect(&self) -> NSRect {
        let pane = &self.0.views.pane;
        match pane.window().and_then(|w| w.contentView()) {
            Some(cv) => pane.convertRect_toView(pane.bounds(), Some(&cv)),
            None => pane.frame(),
        }
    }

    pub fn probe(&self) -> SidebarProbe {
        let views = &self.0.views;
        let outline = &self.0.shared.outline;
        let first_responder = outline
            .window()
            .and_then(|w| w.firstResponder())
            .is_some_and(|r| std::ptr::eq(Retained::as_ptr(&r), Retained::as_ptr(outline).cast()));
        SidebarProbe {
            behavior: views.sidebar_item.behavior().0,
            allows_full_height_layout: views.sidebar_item.allowsFullHeightLayout(),
            style: outline.style().0,
            effective_style: outline.effectiveStyle().0,
            row_size_style: outline.rowSizeStyle().0,
            effective_row_size_style: outline.effectiveRowSizeStyle().0,
            row_height: outline.rowHeight(),
            indentation_per_level: outline.indentationPerLevel(),
            divider_thickness: views.split.splitView().dividerThickness(),
            rows: outline.numberOfRows(),
            backdrop_material: views.backdrop.as_ref().map_or(-1, |v| v.material().0),
            // The window's toolbar: `views.toolbar` exists even while detached.
            toolbar_items: outline
                .window()
                .and_then(|w| w.toolbar())
                .map_or(0, |t| t.items().count()),
            scroll_draws_background: views.scroll.drawsBackground(),
            outline_is_first_responder: first_responder,
        }
    }

    pub fn screen_height(&self) -> f64 {
        NSScreen::screens(self.0.views.split.mtm())
            .firstObject()
            .map_or(0., |screen| screen.frame().size.height)
    }

    pub fn window_frame_window(&self) -> Option<Retained<NSWindow>> {
        self.0.pane_shared.gpui.window()
    }

    pub fn window_is_key(&self) -> bool {
        self.window_frame_window().is_some_and(|w| w.isKeyWindow())
    }

    pub fn window_number(&self) -> isize {
        self.window_frame_window().map_or(0, |w| w.windowNumber())
    }

    pub fn window_frame(&self) -> NSRect {
        self.window_frame_window()
            .map_or(NSRect::ZERO, |w| w.frame())
    }

    pub fn split_subview_count(&self) -> usize {
        self.0.views.split.splitView().subviews().count()
    }

    pub fn row_layout(&self, row: isize) -> Option<RowLayout> {
        let outline = &self.0.shared.outline;
        if row < 0 || row >= outline.numberOfRows() {
            return None;
        }
        let item = outline.itemAtRow(row)?;
        let view = outline.viewAtColumn_row_makeIfNecessary(0, row, false)?;
        let cell = unsafe { Retained::cast_unchecked::<SidebarCell>(view) };
        let frame = |view: Option<&NSView>| view.map_or(NSRect::ZERO, NSView::frame);
        let icon = unsafe { cell.imageView() };
        let title = unsafe { cell.textField() };
        Some(RowLayout {
            row: outline.rectOfRow(row),
            cell: outline.frameOfCellAtColumn_row(0, row),
            icon: frame(icon.as_deref().map(|v| v.as_ref())),
            title: frame(title.as_deref().map(|v| v.as_ref())),
            badge: cell.ivars().badge.frame(),
            level: outline.levelForRow(row),
            expanded: unsafe { outline.isItemExpanded(Some(&item)) },
        })
    }

    pub fn row_point(&self, row: isize) -> Option<NSPoint> {
        let outline = &self.0.shared.outline;
        if row < 0 || row >= outline.numberOfRows() {
            return None;
        }
        let rect = outline.rectOfRow(row);
        let window = outline.window()?;
        let content = window.contentView()?;
        let in_content = outline.convertRect_toView(rect, Some(&content));
        Some(NSPoint::new(
            in_content.origin.x + in_content.size.width / 2.,
            content.frame().size.height - (in_content.origin.y + in_content.size.height / 2.),
        ))
    }

    pub fn focus_content(&self) {
        let gpui = &self.0.pane_shared.gpui;
        if let Some(window) = gpui.window() {
            window.makeFirstResponder(Some(gpui));
        }
    }
}

struct PaneShared {
    gpui: Retained<NSView>,
    align: PaneAlign,
    adopt_below: bool,
    unbacked: bool,
    intended_gpui: Cell<NSRect>,
    metrics: Cell<SidebarMetrics>,
    align_count: Cell<u64>,
    corrections: Cell<u64>,
    cx: RefCell<AsyncWindowContext>,
}

impl PaneShared {
    fn align(&self, pane: &NSView) {
        let Some(content_view) = pane.window().and_then(|window| window.contentView()) else {
            return;
        };
        self.align_count.set(self.align_count.get() + 1);

        let cv_size = content_view.frame().size;
        // The split item's wrapper, not the pane: in a divider drag the pane lags it by a turn.
        let host = unsafe { pane.superview() }.unwrap_or_else(|| pane.retain());
        let pane_in_cv = host.convertRect_toView(host.bounds(), Some(&content_view));
        let safe = pane.safeAreaInsets();

        let wanted = match self.align {
            PaneAlign::WindowAligned => {
                // Unclipped, so the floating sidebar's glass has GPUI's view beneath it to blur.
                for view in [pane, &*host] {
                    if view.clipsToBounds() {
                        view.setClipsToBounds(false);
                    }
                }
                NSRect::new(
                    NSPoint::new(-pane_in_cv.origin.x, -pane_in_cv.origin.y),
                    cv_size,
                )
            }
            PaneAlign::FillPane => pane.bounds(),
        };
        let as_intended = rects_equal(self.intended_gpui.get(), wanted);
        let in_place = rects_equal(self.gpui.frame(), wanted);
        if !as_intended || !in_place {
            if as_intended {
                self.corrections.set(self.corrections.get() + 1);
            }
            self.gpui.setFrame(wanted);
            self.intended_gpui.set(wanted);
        }

        if self.adopt_below {
            for view in pane.subviews().iter() {
                if view.isKindOfClass(Container::class()) && !rects_equal(view.frame(), wanted) {
                    view.setFrame(wanted);
                }
            }
        }

        let pane_top = cv_size.height - (pane_in_cv.origin.y + pane_in_cv.size.height);
        let metrics = SidebarMetrics {
            left: px((pane_in_cv.origin.x + safe.left) as f32),
            top: px((pane_top + safe.top) as f32),
            right: px(
                (cv_size.width - (pane_in_cv.origin.x + pane_in_cv.size.width) + safe.right) as f32,
            ),
            bottom: px((pane_in_cv.origin.y + safe.bottom) as f32),
            thickness: px(pane_in_cv.origin.x as f32),
            collapsed: pane_in_cv.origin.x <= 1.0,
        };
        let same = self.metrics.replace(metrics) == metrics;
        if same && in_place {
            return;
        }
        let landed = self.cx.try_borrow_mut().is_ok_and(|mut cx| {
            cx.update(|window, app| {
                app.set_global(metrics);
                window.refresh();
            })
            .is_ok()
        });
        if landed {
            // Drawn inside the move: a divider drag's event loop starves gpui's display link.
            if !same {
                draw_now(&self.gpui);
            }
            return;
        }
        // gpui is mid-draw and would drop the resize, so publish on the next turn.
        let gpui = self.gpui.clone();
        self.cx
            .borrow()
            .spawn(async move |cx| {
                let alive = cx
                    .update(|window, app| {
                        app.set_global(metrics);
                        window.bounds_changed(app);
                    })
                    .is_ok();
                // A window closed meanwhile has freed what its layer would draw.
                if alive {
                    draw_now(&gpui);
                }
            })
            .detach();
    }
}

define_class!(
    // Never first responder, so the selected row wears the source list's unfocused pill.
    #[unsafe(super(NSOutlineView, NSTableView, NSControl, NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "NGSidebarOutline"]
    struct SidebarOutline;

    impl SidebarOutline {
        #[unsafe(method(acceptsFirstResponder))]
        fn accepts_first_responder(&self) -> bool {
            false
        }
    }
);

define_class!(
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[name = "NGSidebarContentPane"]
    #[ivars = Rc<PaneShared>]
    struct ContentPane;

    impl ContentPane {
        #[unsafe(method(layout))]
        fn layout(&self) {
            let _: () = unsafe { msg_send![super(self), layout] };
            self.ivars().align(self);
        }

        #[unsafe(method(setFrameSize:))]
        fn set_frame_size(&self, size: NSSize) {
            let _: () = unsafe { msg_send![super(self), setFrameSize: size] };
            self.ivars().align(self);
        }

        #[unsafe(method(setFrameOrigin:))]
        fn set_frame_origin(&self, origin: NSPoint) {
            let _: () = unsafe { msg_send![super(self), setFrameOrigin: origin] };
            self.ivars().align(self);
        }

        // setFrame: bypasses setFrameSize: and setFrameOrigin:.
        #[unsafe(method(setFrame:))]
        fn set_frame(&self, frame: NSRect) {
            let _: () = unsafe { msg_send![super(self), setFrame: frame] };
            self.ivars().align(self);
        }

        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, dirty: NSRect) {
            if !self.ivars().unbacked {
                return;
            }
            tokens::WINDOW_BACKGROUND.ns_color().setFill();
            NSBezierPath::fillRect(dirty);
        }
    }
);

impl ContentPane {
    fn new(mtm: MainThreadMarker, frame: NSRect, shared: Rc<PaneShared>) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(shared);
        let this: Retained<Self> = unsafe { msg_send![super(this), initWithFrame: frame] };
        this.setWantsLayer(true);
        if let Some(layer) = this.layer() {
            layer.setMasksToBounds(true);
        }
        this
    }
}

macro_rules! outline_source {
    ($class:ident, $name:literal, $($drag:tt)*) => {
define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = $name]
    #[ivars = Rc<Shared>]
    struct $class;

        unsafe impl NSObjectProtocol for $class {}

        impl $class {
            #[unsafe(method(ngSidebarEject:))]
            fn eject_clicked(&self, sender: &NSView) {
                source::eject_clicked(self.ivars(), sender)
            }

            #[unsafe(method(ngSidebarMenuPick:))]
            fn menu_picked(&self, sender: &AnyObject) {
                source::menu_picked(self.ivars(), sender)
            }
        }

        unsafe impl NSMenuDelegate for $class {
            #[unsafe(method(menuNeedsUpdate:))]
            fn menu_needs_update(&self, menu: &NSMenu) {
                source::menu_needs_update(self.ivars(), menu, self.as_ref())
            }
        }

        unsafe impl NSOutlineViewDataSource for $class {
            #[unsafe(method(outlineView:numberOfChildrenOfItem:))]
            fn number_of_children(&self, _: &NSOutlineView, item: Option<&AnyObject>) -> NSInteger {
                source::children(self.ivars(), item)
            }

            #[unsafe(method_id(outlineView:child:ofItem:))]
            fn child(
                &self,
                _: &NSOutlineView,
                index: NSInteger,
                item: Option<&AnyObject>,
            ) -> Retained<AnyObject> {
                source::child(self.ivars(), index, item)
            }

            #[unsafe(method(outlineView:isItemExpandable:))]
            fn is_expandable(&self, _: &NSOutlineView, item: &AnyObject) -> bool {
                source::expandable(self.ivars(), item)
            }

            #[unsafe(method(outlineView:validateDrop:proposedItem:proposedChildIndex:))]
            fn validate_drop(
                &self,
                outline: &NSOutlineView,
                info: &ProtocolObject<dyn NSDraggingInfo>,
                item: Option<&AnyObject>,
                index: NSInteger,
            ) -> NSDragOperation {
                validate_row_drop(self.ivars(), outline, info, item, index)
            }

            #[unsafe(method(outlineView:acceptDrop:item:childIndex:))]
            fn accept_drop(
                &self,
                outline: &NSOutlineView,
                info: &ProtocolObject<dyn NSDraggingInfo>,
                item: Option<&AnyObject>,
                index: NSInteger,
            ) -> bool {
                accept_row_drop(self.ivars(), outline, info, item, index)
            }

            $($drag)*
        }

        unsafe impl NSControlTextEditingDelegate for $class {}

        unsafe impl NSOutlineViewDelegate for $class {
            #[unsafe(method(outlineView:isGroupItem:))]
            fn is_group_item(&self, _: &NSOutlineView, item: &AnyObject) -> bool {
                source::is_group(self.ivars(), item)
            }

            #[unsafe(method(outlineView:shouldSelectItem:))]
            fn should_select(&self, _: &NSOutlineView, item: &AnyObject) -> bool {
                source::selectable(self.ivars(), item)
            }

            #[unsafe(method_id(outlineView:viewForTableColumn:item:))]
            fn view_for_item(
                &self,
                outline: &NSOutlineView,
                _: Option<&NSTableColumn>,
                item: &AnyObject,
            ) -> Option<Retained<NSView>> {
                row_view(self.ivars(), outline, item, self.as_ref())
            }

            #[unsafe(method_id(outlineView:tintConfigurationForItem:))]
            fn tint_configuration(
                &self,
                _: &NSOutlineView,
                item: &AnyObject,
            ) -> Option<Retained<NSTintConfiguration>> {
                source::tint(self.ivars(), item)
            }

            #[unsafe(method(outlineViewSelectionDidChange:))]
            fn selection_did_change(&self, _: &NSNotification) {
                source::selection_changed(self.ivars())
            }

            #[unsafe(method(outlineViewItemDidExpand:))]
            fn item_did_expand(&self, note: &NSNotification) {
                source::expansion_changed(self.ivars(), note, true)
            }

            #[unsafe(method(outlineViewItemDidCollapse:))]
            fn item_did_collapse(&self, note: &NSNotification) {
                source::expansion_changed(self.ivars(), note, false)
            }
        }
);

impl $class {
    fn attach(
        mtm: MainThreadMarker,
        shared: Rc<Shared>,
        outline: &NSOutlineView,
        menu: &NSMenu,
    ) -> Retained<NSObject> {
        let this: Retained<Self> =
            unsafe { msg_send![super(Self::alloc(mtm).set_ivars(shared)), init] };
        unsafe {
            outline.setDataSource(Some(ProtocolObject::from_ref(&*this)));
            outline.setDelegate(Some(ProtocolObject::from_ref(&*this)));
            menu.setDelegate(Some(ProtocolObject::from_ref(&*this)));
        }
        Retained::into_super(this)
    }
}
    };
}

outline_source!(OutlineSource, "NGSidebarSource",);

// Its own class: merely defining `pasteboardWriterForItem:` moves selection commit to mouse-up.
outline_source!(
    ReorderSource,
    "NGSidebarReorderSource",
    #[unsafe(method_id(outlineView:pasteboardWriterForItem:))]
    fn pasteboard_writer(
        &self,
        _: &NSOutlineView,
        item: &AnyObject,
    ) -> Option<Retained<ProtocolObject<dyn NSPasteboardWriting>>> {
        row_pasteboard_item(self.ivars(), item)
    }
);

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "NGSidebarToolbarDelegate"]
    struct SidebarToolbarDelegate;

    unsafe impl NSObjectProtocol for SidebarToolbarDelegate {}

    unsafe impl NSToolbarDelegate for SidebarToolbarDelegate {
        #[unsafe(method_id(toolbarDefaultItemIdentifiers:))]
        fn default_items(&self, _: &NSToolbar) -> Retained<NSArray<NSString>> {
            toggle_sidebar_only()
        }

        #[unsafe(method_id(toolbarAllowedItemIdentifiers:))]
        fn allowed_items(&self, _: &NSToolbar) -> Retained<NSArray<NSString>> {
            toggle_sidebar_only()
        }
    }
);

fn toggle_sidebar_only() -> Retained<NSArray<NSString>> {
    NSArray::from_slice(&[unsafe { NSToolbarToggleSidebarItemIdentifier }])
}

fn build(window: &mut Window, cx: &mut App, options: SidebarOptions) -> NativeSidebar {
    let gpui = gpui_view(window);
    let mtm = gpui.mtm();
    let ns_window = gpui.window().expect("gpui's view is in a window");
    let old_content = unsafe { gpui.superview() }.expect("gpui's view has a superview");
    let content_size = ns_window
        .contentView()
        .map(|v| v.frame().size)
        .unwrap_or_else(|| old_content.frame().size);

    let strip = NSRect::new(
        NSPoint::ZERO,
        NSSize::new(options.thickness.to_f64(), content_size.height),
    );
    let outline: Retained<SidebarOutline> =
        unsafe { msg_send![SidebarOutline::alloc(mtm), initWithFrame: strip] };
    let outline: Retained<NSOutlineView> = Retained::into_super(outline);
    let column =
        NSTableColumn::initWithIdentifier(NSTableColumn::alloc(mtm), ns_string!("NGSidebarColumn"));
    column.setMinWidth(40.);
    column.setWidth(40.);
    column.setMaxWidth(4000.);
    column.setResizingMask(NSTableColumnResizingOptions::AutoresizingMask);
    outline.addTableColumn(&column);
    // Not Uniform: that only redistributes on a frame change, and there is none.
    outline.setColumnAutoresizingStyle(
        NSTableViewColumnAutoresizingStyle::LastColumnOnlyAutoresizingStyle,
    );
    unsafe { outline.setOutlineTableColumn(Some(&column)) };
    outline.setHeaderView(None);
    outline.setStyle(NSTableViewStyle::SourceList);
    // After `.sourceList`, never before: that style overwrites `rowHeight` and the indentation.
    outline.setRowSizeStyle(options.row_size.appkit());
    outline.setFloatsGroupRows(false);
    let shared = Rc::new(Shared {
        model: RefCell::new(Model::default()),
        interned: RefCell::new(HashMap::new()),
        on_select: RefCell::new(None),
        on_reorder: RefCell::new(None),
        on_eject: RefCell::new(None),
        on_drop_paths: RefCell::new(None),
        on_expand: RefCell::new(None),
        on_menu: RefCell::new(None),
        menu_row: RefCell::new(None),
        suppress: Cell::new(0),
        expanding: Cell::new(0),
        writes: Cell::new(0),
        cx: window.to_async(cx),
        expand_groups: Cell::new(options.expand_groups),
        outline: outline.clone(),
    });
    let menu = NSMenu::new(mtm);
    menu.setAutoenablesItems(false);
    let source = if options.reorderable {
        ReorderSource::attach(mtm, shared.clone(), &outline, &menu)
    } else {
        OutlineSource::attach(mtm, shared.clone(), &outline, &menu)
    };
    unsafe { outline.setMenu(Some(&menu)) };
    let mut dragged_types = vec![
        unsafe { NSPasteboardTypeFileURL }.retain(),
        ns_string!(dragdrop::ITEM_PASTEBOARD_TYPE).retain(),
        ns_string!(dragdrop::FOLDER_PASTEBOARD_TYPE).retain(),
    ];
    if options.reorderable {
        dragged_types.push(ns_string!(ROW_PASTEBOARD_TYPE).retain());
        outline.setDraggingSourceOperationMask_forLocal(NSDragOperation::Move, true);
        outline.setDraggingSourceOperationMask_forLocal(NSDragOperation::empty(), false);
    }
    outline.registerForDraggedTypes(&NSArray::from_retained_slice(&dragged_types));

    let scroll: Retained<SidebarScroll> =
        unsafe { msg_send![SidebarScroll::alloc(mtm), initWithFrame: strip] };
    scroll.setDocumentView(Some(&outline));
    scroll.setHasVerticalScroller(true);
    scroll.setDrawsBackground(false);
    scroll.setAutoresizingMask(
        NSAutoresizingMaskOptions::ViewWidthSizable | NSAutoresizingMaskOptions::ViewHeightSizable,
    );
    // The safe area would push the first rows below the title bar; a small
    // fixed inset leaves only a design margin under the window's edge.
    scroll.setAutomaticallyAdjustsContentInsets(false);
    scroll.setContentInsets(NSEdgeInsets {
        top: SIDEBAR_TOP_MARGIN,
        left: 0.,
        bottom: 0.,
        right: 0.,
    });
    // With the rows starting right under the window's edge, macOS 26's scroll
    // pocket would fade the first ones as if they had scrolled under a bar.
    if scroll.respondsToSelector(sel!(setAllowedPocketEdges:)) {
        let _: () = unsafe { msg_send![&scroll, setAllowedPocketEdges: 0isize] };
    }

    if options.edge_rule {
        let rule: Retained<EdgeRule> =
            unsafe { msg_send![EdgeRule::alloc(mtm), initWithFrame: NSRect::ZERO] };
        scroll.addSubview(&rule);
    }
    // Covers the window's bottom bars under the sidebar so rows end above them.
    let foot: Retained<BarFoot> =
        unsafe { msg_send![BarFoot::alloc(mtm), initWithFrame: NSRect::ZERO] };
    foot.setMaterial(RawMaterial::ContentBackground.appkit());
    foot.setBlendingMode(NSVisualEffectBlendingMode::WithinWindow);
    foot.setHidden(true);
    scroll.addSubview(&foot);
    let _: () = unsafe { msg_send![&scroll, tile] };

    let sidebar_vc = NSViewController::init(NSViewController::alloc(mtm));
    sidebar_vc.setView(&scroll);
    let sidebar_item = NSSplitViewItem::sidebarWithViewController(&sidebar_vc);
    sidebar_item.setMinimumThickness(options.min_thickness.to_f64());
    if options.max_thickness > options.min_thickness {
        sidebar_item.setMaximumThickness(options.max_thickness.to_f64());
    }
    sidebar_item.setCanCollapse(true);
    sidebar_item.setAllowsFullHeightLayout(true);

    let pane_shared = Rc::new(PaneShared {
        gpui: gpui.clone(),
        align: options.align,
        adopt_below: options.adopt_below_layer,
        unbacked: options.backdrop.is_none(),
        intended_gpui: Cell::new(NSRect::new(
            NSPoint::new(f64::NAN, f64::NAN),
            NSSize::new(f64::NAN, f64::NAN),
        )),
        metrics: Cell::new(SidebarMetrics::default()),
        align_count: Cell::new(0),
        corrections: Cell::new(0),
        cx: RefCell::new(window.to_async(cx)),
    });

    let pane = ContentPane::new(
        mtm,
        NSRect::new(
            NSPoint::ZERO,
            NSSize::new(
                content_size.width - options.thickness.to_f64(),
                content_size.height,
            ),
        ),
        pane_shared.clone(),
    );
    let content_vc = NSViewController::init(NSViewController::alloc(mtm));
    content_vc.setView(&pane);
    let content_item = NSSplitViewItem::splitViewItemWithViewController(&content_vc);
    if options.content_min_thickness > px(0.) {
        content_item.setMinimumThickness(options.content_min_thickness.to_f64());
    }

    let split = NSSplitViewController::init(NSSplitViewController::alloc(mtm));
    split.addSplitViewItem(&sidebar_item);
    split.addSplitViewItem(&content_item);

    let toolbar_delegate: Retained<SidebarToolbarDelegate> =
        unsafe { msg_send![SidebarToolbarDelegate::alloc(mtm), init] };
    let toolbar =
        NSToolbar::initWithIdentifier(NSToolbar::alloc(mtm), ns_string!("NGSidebarToolbar"));
    toolbar.setDelegate(Some(ProtocolObject::from_ref(&*toolbar_delegate)));
    toolbar.setDisplayMode(NSToolbarDisplayMode::IconOnly);
    unsafe {
        toolbar.insertItemWithItemIdentifier_atIndex(NSToolbarToggleSidebarItemIdentifier, 0)
    };
    ns_window.setToolbarStyle(NSWindowToolbarStyle::Unified);
    if options.toolbar {
        ns_window.setToolbar(Some(&toolbar));
    }

    ns_window.setStyleMask(ns_window.styleMask() | NSWindowStyleMask::FullSizeContentView);
    // Opaque, AppKit shows its toolbar background again on key changes.
    ns_window.setTitlebarAppearsTransparent(true);

    // Collected before `setContentViewController:` orphans them.
    let orphans: Vec<Retained<NSView>> = if options.adopt_below_layer {
        old_content
            .subviews()
            .iter()
            .filter(|view| view.isKindOfClass(Container::class()))
            .map(|view| view.retain())
            .collect()
    } else {
        Vec::new()
    };

    gpui.removeFromSuperview();
    match options.align {
        PaneAlign::WindowAligned => gpui.setAutoresizingMask(NSAutoresizingMaskOptions::empty()),
        PaneAlign::FillPane => gpui.setAutoresizingMask(
            NSAutoresizingMaskOptions::ViewWidthSizable
                | NSAutoresizingMaskOptions::ViewHeightSizable,
        ),
    }
    ns_window.setContentViewController(Some(&split));
    split.view().layoutSubtreeIfNeeded();
    let backdrop = options.backdrop.map(|material| {
        let host = split.view();
        let view = NSVisualEffectView::initWithFrame(NSVisualEffectView::alloc(mtm), host.bounds());
        view.setMaterial(RawMaterial::from(material).appkit());
        view.setBlendingMode(NSVisualEffectBlendingMode::BehindWindow);
        view.setState(NSVisualEffectState::Active);
        view.setAutoresizingMask(
            NSAutoresizingMaskOptions::ViewWidthSizable
                | NSAutoresizingMaskOptions::ViewHeightSizable,
        );
        let first = host.subviews().firstObject();
        host.addSubview_positioned_relativeTo(&view, NSWindowOrderingMode::Below, first.as_deref());
        view
    });
    pane.addSubview(&gpui);
    // The view outgrows the pane, so CA's autoresizing would apply each resize to the layer twice.
    if let Some(layer) = gpui.layer() {
        layer.setAutoresizingMask(CAAutoresizingMask::empty());
    }
    for orphan in &orphans {
        orphan.removeFromSuperview();
        pane.addSubview_positioned_relativeTo(orphan, NSWindowOrderingMode::Below, Some(&gpui));
    }
    split.view().layoutSubtreeIfNeeded();
    pane_shared.align(&pane);
    // `setContentViewController:` reset the first responder.
    ns_window.makeFirstResponder(Some(&*gpui));

    if options.collapsed {
        sidebar_item.setCollapsed(true);
        split.view().layoutSubtreeIfNeeded();
    }

    // The toolbar, FullSizeContentView and content view controller each resized the window.
    ns_window.setContentSize(content_size);
    split.view().layoutSubtreeIfNeeded();
    pane_shared.align(&pane);
    outline.sizeLastColumnToFit();

    let (sidebar_resized, sidebar_moving) = (Rc::default(), Rc::default());
    let mut observers = observe_key_state(&ns_window, &shared);
    observers.push(observe_sidebar(
        &split,
        &sidebar_item,
        &scroll,
        &sidebar_resized,
        &sidebar_moving,
    ));
    let insets = observe_insets(&ns_window, &pane);
    let state = SidebarState {
        views: Views {
            scroll,
            split,
            sidebar_item,
            pane,
            _source: source,
            toolbar,
            _toolbar_delegate: toolbar_delegate,
            content_item,
            inspector: RefCell::new(None),
            inspector_asked: Cell::new(false),
            backdrop,
            sidebar_resized,
            sidebar_moving,
            peek: peek::Peek::new(mtm),
        },
        shared,
        pane_shared,
        observers,
        insets,
    };
    NativeSidebar(Rc::new(state))
}

define_class!(
    #[unsafe(super(NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "NGSidebarEdgeRule"]
    struct EdgeRule;

    impl EdgeRule {
        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _dirty: NSRect) {
            let bounds = self.bounds();
            let pixel = self.convertSizeFromBacking(NSSize::new(1., 1.)).width;
            NSColor::separatorColor().setFill();
            NSBezierPath::fillRect(NSRect::new(
                NSPoint::new(bounds.size.width - pixel, 0.),
                NSSize::new(pixel, bounds.size.height),
            ));
        }

        #[unsafe(method(hitTest:))]
        fn hit_test(&self, _point: NSPoint) -> *mut NSView {
            std::ptr::null_mut()
        }
    }
);

define_class!(
    /// The view that covers the window's bottom bars under the sidebar.
    #[unsafe(super(NSVisualEffectView, NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "NGSidebarBarFoot"]
    struct BarFoot;
);

define_class!(
    #[unsafe(super(NSScrollView, NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "NGSidebarScroll"]
    #[ivars = Cell<f64>]
    struct SidebarScroll;

    impl SidebarScroll {
        /// Height of the window's bottom bars: covers that strip so rows can't
        /// reach it, and the edge rule stops at its top edge.
        #[unsafe(method(setBarInset:))]
        fn set_bar_inset(&self, inset: f64) {
            if inset == self.ivars().get() {
                return;
            }
            self.ivars().set(inset);
            // Lets the last rows scroll clear of the covered strip.
            let mut edges = self.contentInsets();
            edges.bottom = inset;
            self.setContentInsets(edges);
            self.setNeedsLayout(true);
        }

        // NSScrollView lays out only its own parts on a resize, never autoresizing an added subview.
        #[unsafe(method(tile))]
        fn tile(&self) {
            let _: () = unsafe { msg_send![super(self), tile] };
            let bounds = self.bounds();
            let bar = self.ivars().get();
            // The bars draw beneath the sidebar's bottom strip; which way is
            // down depends on the view's flipping.
            let (foot_y, rule_y) = if self.isFlipped() {
                (bounds.size.height - bar, 0.)
            } else {
                (0., bar)
            };
            for view in self.subviews() {
                if view.isKindOfClass(EdgeRule::class()) {
                    view.setFrame(NSRect::new(
                        NSPoint::new(bounds.size.width - 1., rule_y),
                        NSSize::new(1., bounds.size.height - bar),
                    ));
                }
                if view.isKindOfClass(BarFoot::class()) {
                    view.setFrame(NSRect::new(
                        NSPoint::new(0., foot_y),
                        NSSize::new(bounds.size.width, bar),
                    ));
                    view.setHidden(bar <= 0.);
                }
            }
        }
    }
);
