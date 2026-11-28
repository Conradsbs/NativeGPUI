use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet, VecDeque};
use std::env;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64};
use std::sync::mpsc::{Receiver, TryRecvError};
use std::time::{Duration, Instant};

use finder_fs::queue::{self, Journal, Queue};
use finder_fs::watch::Watcher;
use gpui::{
    App, AppContext, Bounds, Context, Entity, FocusHandle, Pixels, RenderImage, ScrollHandle,
    SharedString, Size, UniformListScrollHandle, WeakEntity, Window, WindowHandle,
};
use native_gpui::sidebar::NativeSidebar;
use objc2::rc::Retained;
use objc2_app_kit::NSWindow;
use parking_lot::Mutex;

use crate::art::{Anchor, Previews};
use crate::chrome::sheet::GoPanel;
use crate::chrome::sidebar;
use crate::data::{Column, Folders, Order, Row};
use crate::dragdrop::Spring;
use crate::elastic::Bands;
use crate::listing::{Keys, Listings};
use crate::ops::{conflicts, jobs};
use crate::preview::{self, INSET, PREVIEW_W, PreviewWindow};
use crate::terms::Search;
use crate::view::{COLUMN_VIEW, GALLERY_VIEW, ICON_VIEW, LIST_VIEW};
use crate::views::column::{ColumnFit, ColumnLook};
use crate::views::gallery::GalleryLook;
use crate::views::header::{ColumnSpec, HeaderBand, HeaderDrag, columns_for};
use crate::views::icon::{Arrangement, Grid};
use crate::views::list::{Faces, ICON_SIZE, ICON_SMALL, ListLook};
use crate::{prefs, read};

pub(crate) const LIST_CONTEXT: &str = "FinderList";

const SIDEBAR_POLL: Duration = Duration::from_millis(100);

/// The next FinderDemo built starts from `seed`'s listing of its folder.
pub(crate) fn seed_next(seed: Option<Folders>) {
    SEED.set(seed);
}

thread_local! {
    /// A listing the next new FinderDemo starts from (see `new_seeded`).
    static SEED: RefCell<Option<Folders>> = const { RefCell::new(None) };
    pub(crate) static EARLY_SIDEBAR: RefCell<Option<Receiver<Vec<sidebar::Group>>>> =
        const { RefCell::new(None) };
}

/// A share that stopped answering stalls whoever asks the sidebar's rows, so no window waits.
pub(crate) fn ask_sidebar() -> Receiver<Vec<sidebar::Group>> {
    let (sent, answer) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        sent.send(objc2::rc::autoreleasepool(|_| sidebar::groups()))
            .ok();
    });
    answer
}

pub(crate) struct FinderDemo {
    pub(crate) folders: Folders,
    pub(crate) sidebar: Option<NativeSidebar>,
    pub(crate) sidebar_groups: Vec<sidebar::Group>,
    pub(crate) sidebar_rows: Vec<Vec<&'static str>>,
    pub(crate) closed_sections: Vec<&'static str>,
    pub(crate) sidebar_hidden: bool,
    pub(crate) toolbar_for: Option<crate::chrome::toolbar::ToolbarState>,
    pub(crate) services_for: u64,
    pub(crate) history: Vec<&'static str>,
    pub(crate) at: usize,
    pub(crate) view: usize,
    /// The held rows' order: the shown view's, or the pending one's.
    pub(crate) sort: Column,
    pub(crate) ascending: bool,
    pub(crate) banded: Option<Column>,
    pub(crate) sorting: Sorting,
    pub(crate) column_sort: Column,
    pub(crate) pending_view: Option<usize>,
    pub(crate) list_columns: Vec<ColumnSpec>,
    pub(crate) name_w: f32,
    pub(crate) header_drag: Option<HeaderDrag>,
    pub(crate) header: Option<Entity<HeaderBand>>,
    pub(crate) header_press: Option<f32>,
    pub(crate) query: Search,
    /// Spotlight's query for `query`, as Finder's field writes it.
    pub(crate) raw_query: Option<String>,
    pub(crate) search_editing: bool,
    pub(crate) titled: String,
    /// The query the rows on screen are filtered by; `query` is what has been typed since.
    pub(crate) filtered: Search,
    pub(crate) criteria: Vec<crate::chrome::criteria_bar::Criterion>,
    pub(crate) scope: usize,
    pub(crate) expanded: Keys,
    pub(crate) expanding: HashMap<&'static str, usize>,
    pub(crate) selected: Keys,
    pub(crate) cursor: Option<SharedString>,
    pub(crate) anchor: Option<SharedString>,
    pub(crate) renaming: Option<SharedString>,
    pub(crate) typed_ahead: Option<String>,
    pub(crate) rename_draft: Option<(SharedString, String)>,
    pub(crate) menu_row: Option<SharedString>,
    pub(crate) cache: RefCell<Listings>,
    pub(crate) stats: Option<preview::Stats>,
    pub(crate) stats_pending: Option<(u64, usize)>,
    pub(crate) stats_stale: Arc<AtomicBool>,
    pub(crate) followed: Option<(u64, &'static str, &'static str, usize)>,
    pub(crate) stack: RefCell<Option<Arc<RenderImage>>>,
    pub(crate) typed: String,
    pub(crate) typed_at: Option<Instant>,
    pub(crate) type_filter: Option<String>,
    pub(crate) type_filter_seen_match: bool,
    pub(crate) preview: bool,
    pub(crate) preview_w: f32,
    /// Whether `preview_w` is gallery view's width.
    pub(crate) preview_gallery: bool,
    pub(crate) preview_window: Option<PreviewWindow>,
    pub(crate) preview_opening: bool,
    pub(crate) preview_expanded: bool,
    pub(crate) list_focused: bool,
    pub(crate) list_room: f32,
    pub(crate) pane_h: f32,
    pub(crate) list_span: f32,
    pub(crate) path_bar_shown: bool,
    pub(crate) pathname_bar_shown: bool,
    /// The pathname bar's path is being typed over, in its native field.
    pub(crate) path_edit: crate::chrome::pathname::PathEdit,
    /// What the pathname field holds while it is typed over.
    pub(crate) path_typed: String,
    pub(crate) crumb_drop: Option<usize>,
    pub(crate) status_bar_shown: bool,
    pub(crate) browse_view: usize,
    pub(crate) spring: Option<Spring>,
    pub(crate) pressed_at: gpui::Point<Pixels>,
    pub(crate) recents: Vec<(&'static str, String)>,
    pub(crate) go_sheet: Option<WindowHandle<GoPanel>>,
    pub(crate) save_sheet: Option<String>,
    pub(crate) ql_icon: Anchor,
    pub(crate) faces: Rc<RefCell<Faces>>,
    pub(crate) tag_editor: Option<crate::tag_editor::TagEditor>,
    pub(crate) customizer: Option<crate::customize::Customizer>,
    pub(crate) ql_shown: Option<(SharedString, Option<Bounds<Pixels>>)>,
    pub(crate) ql_fetch: Option<u64>,
    pub(crate) list_look: ListLook,
    pub(crate) list_zoom: Option<(f32, f32, Instant)>,
    pub(crate) gallery_look: GalleryLook,
    pub(crate) scroll: UniformListScrollHandle,
    pub(crate) hscroll: ScrollHandle,
    pub(crate) strip: ScrollHandle,
    pub(crate) column_scroll: ScrollHandle,
    pub(crate) column_depth: usize,
    pub(crate) column_reveal: Option<(f32, Instant)>,
    pub(crate) column_cursor: Option<SharedString>,
    pub(crate) columns_from_computer: bool,
    pub(crate) column_widths: HashMap<&'static str, Option<f32>>,
    pub(crate) column_scrolls: Vec<UniformListScrollHandle>,
    pub(crate) column_grab: Option<(&'static str, f32)>,
    pub(crate) column_look: ColumnLook,
    pub(crate) column_fits: HashMap<&'static str, ColumnFit>,
    pub(crate) icons: Grid,
    pub(crate) bands: Bands,
    pub(crate) previews: Previews,
    pub(crate) scale: f32,
    pub(crate) viewport: Size<Pixels>,
    pub(crate) window_min_w: f32,
    pub(crate) watcher: Watcher,
    pub(crate) watching: HashSet<&'static str>,
    pub(crate) hits: Vec<Arc<Row>>,
    pub(crate) hits_rev: u64,
    pub(crate) search_gen: Arc<AtomicU64>,
    pub(crate) tag_listing: Option<&'static str>,
    pub(crate) reveal_next: Option<SharedString>,
    pub(crate) vanished: Option<&'static str>,
    pub(crate) arriving: Option<crate::navigate::Arriving>,
    /// The folder the user last asked to open, and when: a read for it is one they wait on.
    pub(crate) went: Option<(&'static str, std::time::Instant)>,
    pub(crate) host: Option<Retained<NSWindow>>,
    pub(crate) focus: FocusHandle,
    pub(crate) frames: u64,
    pub(crate) quit_at: Option<u64>,
    pub(crate) queue: Queue,
    pub(crate) journal: Journal,
    pub(crate) queue_events: Arc<Mutex<Vec<queue::Event>>>,
    pub(crate) conflict: Option<conflicts::Sheet>,
    pub(crate) conflicts_waiting: VecDeque<conflicts::Sheet>,
    pub(crate) jobs: Vec<jobs::JobRow>,
    pub(crate) remote_jobs: crate::remote::Jobs,
    pub(crate) weighing: HashMap<&'static str, gpui::Task<()>>,
    pub(crate) shown_hero: Cell<Option<f32>>,
    /// The second list a split window hosts; `None` single-pane.
    pub(crate) peer: Option<Entity<FinderDemo>>,
    /// The peer's share of the list row, only set on the primary pane.
    pub(crate) peer_frac: f32,
    /// Renders a split window's right side instead of a whole window.
    pub(crate) in_pane: bool,
    /// The pane's window-owning primary, for closing the split from inside it.
    pub(crate) above: Option<WeakEntity<FinderDemo>>,
    /// The split's right pane was used last: the window's toolbar, title,
    /// sidebar and bottom bars act on it until the left one is clicked.
    pub(crate) peer_active: bool,
    /// The location the sidebar last highlighted; `None` asks for a refresh.
    pub(crate) sidebar_shown: Cell<Option<&'static str>>,
    /// A split pane's copy of the window's toolbar inset.
    pub(crate) pane_top: Cell<Pixels>,
    /// The split opening: when it began and the right pane's share it moves
    /// from and to.
    pub(crate) split_anim: Option<(Instant, f32, f32)>,
    /// True while the user is actively dragging the center split divider.
    pub(crate) split_dragging: bool,
    /// A split pane's width, from the window's last layout.
    pub(crate) pane_room: Cell<f32>,
    /// This side's tabs (the folders they show) and the one showing.
    pub(crate) pane_tabs: Vec<crate::chrome::pane_tabs::PaneTab>,
    pub(crate) pane_tab: usize,
    pub(crate) tab_hover: Option<usize>,
    /// A dragged tab is over this pane's list, where it can drop.
    pub(crate) tab_drop_hover: bool,
    /// A dragged tab is over this pane's strip: the gap it would land in.
    pub(crate) tab_insert: Option<usize>,
    /// Files dragged from another pane (or folder) are hovering over this pane's body.
    pub(crate) pane_drop_hover: bool,
    /// Last quantized Google Drive upload progress pushed to the sidebar pie indicator.
    pub(crate) drive_sidebar_bucket: Option<i16>,
    /// Row currently hovered inside a Google Drive folder (for crisp quick-action highlight).
    pub(crate) hovered_drive_row: Option<SharedString>,
    /// Transient inline feedback after clicking a Google Drive quick action (auto-clears after 1.5s).
    pub(crate) drive_feedback: Option<(SharedString, crate::chrome::drive_banner::DriveFeedback, u64)>,
    pub(crate) drive_feedback_seq: u64,
}

impl FinderDemo {
    pub(crate) fn new(start: &'static str, cx: &mut Context<Self>) -> Self {
        let gen = sidebar::sidebar_gen();
        let answer = EARLY_SIDEBAR.take().unwrap_or_else(ask_sidebar);
        let groups = match answer.try_recv() {
            Ok(groups) => {
                sidebar::remember(&groups);
                groups
            }
            Err(_) => {
                cx.spawn(async move |this, cx| {
                    let groups = loop {
                        cx.background_executor().timer(SIDEBAR_POLL).await;
                        match answer.try_recv() {
                            Ok(groups) => break groups,
                            Err(TryRecvError::Empty) => continue,
                            Err(TryRecvError::Disconnected) => return,
                        }
                    };
                    if sidebar::sidebar_gen() != gen {
                        return;
                    }
                    this.update(cx, |this, cx| {
                        this.sidebar_took(groups);
                        cx.notify();
                    })
                    .ok();
                })
                .detach();
                sidebar::last_groups()
            }
        };
        let changes: Arc<Mutex<(Vec<PathBuf>, Vec<PathBuf>)>> = Arc::default();
        let sink = changes.clone();
        read::follow_events(changes, cx);
        let queue_events: Arc<Mutex<Vec<queue::Event>>> = Arc::default();
        let queue_sink = queue_events.clone();
        let queue = Queue::new(move |event| {
            queue_sink.lock().push(event);
            read::EVENTS.ring();
        });
        let kept = prefs::opens_in(start);
        let browse_view = match kept {
            Some((view, true)) => view,
            _ => prefs::view().unwrap_or(LIST_VIEW),
        };
        let view = kept.map_or(browse_view, |(view, _)| view);
        let finder = prefs::finder();
        let mut this = Self {
            titled: String::new(),
            criteria: Vec::new(),
            folders: Folders::default(),
            sidebar: None,
            sidebar_rows: sidebar::stored_rows(&groups),
            closed_sections: sidebar::closed_sections(),
            sidebar_hidden: false,
            sidebar_groups: groups,
            toolbar_for: None,
            services_for: 0,
            history: vec![start],
            at: 0,
            view,
            sort: finder.sort.0,
            ascending: finder.sort.1,
            banded: None,
            sorting: Sorting::of(start),
            column_sort: prefs::arranged(COLUMN_VIEW).unwrap_or(finder.arranged.0),
            pending_view: None,
            list_columns: Vec::new(),
            name_w: 0.,
            header_drag: None,
            header: None,
            header_press: None,
            query: Search::default(),
            raw_query: None,
            search_editing: false,
            filtered: Search::default(),
            scope: prefs::search_scope(),
            expanded: Keys::default(),
            expanding: HashMap::new(),
            selected: Keys::default(),
            cursor: None,
            anchor: None,
            renaming: None,
            typed_ahead: None,
            rename_draft: None,
            menu_row: None,
            cache: RefCell::default(),
            stats: None,
            stats_pending: None,
            stats_stale: Arc::default(),
            followed: None,
            stack: RefCell::default(),
            typed: String::new(),
            typed_at: None,
            type_filter: None,
            type_filter_seen_match: false,
            preview: prefs::preview(view),
            preview_w: preview::usable(
                prefs::pane_width(view == GALLERY_VIEW).unwrap_or(PREVIEW_W),
            ),
            preview_gallery: view == GALLERY_VIEW,
            preview_window: None,
            preview_opening: false,
            preview_expanded: prefs::preview_info_expanded(),
            list_focused: false,
            list_room: 0.,
            pane_h: 0.,
            list_span: f32::NAN,
            path_bar_shown: prefs::shows_path_bar(),
            pathname_bar_shown: prefs::shows_pathname_bar(),
            path_edit: crate::chrome::pathname::PathEdit::Off,
            path_typed: String::new(),
            crumb_drop: None,
            status_bar_shown: prefs::shows_status_bar(),
            browse_view,
            spring: None,
            pressed_at: gpui::Point::default(),
            recents: Vec::new(),
            go_sheet: None,
            save_sheet: None,
            ql_icon: Anchor::default(),
            faces: Rc::default(),
            tag_editor: None,
            customizer: None,
            ql_shown: None,
            ql_fetch: None,
            list_look: ListLook::of(start),
            list_zoom: None,
            gallery_look: GalleryLook::load(start),
            scroll: UniformListScrollHandle::new(),
            hscroll: ScrollHandle::new(),
            strip: ScrollHandle::new(),
            column_scroll: ScrollHandle::new(),
            column_depth: 0,
            column_reveal: None,
            column_cursor: None,
            columns_from_computer: start == crate::locations::COMPUTER,
            column_widths: HashMap::new(),
            column_scrolls: Vec::new(),
            column_grab: None,
            column_look: ColumnLook::load(),
            column_fits: HashMap::new(),
            icons: Grid::default(),
            bands: Bands::default(),
            previews: Previews::of(start),
            scale: 2.,
            viewport: Size::default(),
            window_min_w: f32::NAN,
            watcher: Watcher::new(move |dirs, items| {
                let mut changes = sink.lock();
                changes.0.extend(dirs);
                changes.1.extend(items);
                drop(changes);
                read::EVENTS.ring();
            }),
            watching: HashSet::new(),
            hits: Vec::new(),
            hits_rev: 0,
            search_gen: Arc::default(),
            tag_listing: None,
            reveal_next: None,
            vanished: None,
            arriving: None,
            went: None,
            host: None,
            focus: cx.focus_handle(),
            frames: 0,
            quit_at: env::var("NG_QUIT").ok().and_then(|v| v.parse().ok()),
            queue,
            journal: Journal::new(),
            queue_events,
            conflict: None,
            conflicts_waiting: VecDeque::new(),
            jobs: Vec::new(),
            remote_jobs: crate::remote::Jobs::default(),
            weighing: HashMap::new(),
            shown_hero: Cell::new(None),
            peer: None,
            peer_frac: 0.5,
            in_pane: false,
            above: None,
            peer_active: false,
            sidebar_shown: Cell::new(None),
            pane_top: Cell::new(Pixels::ZERO),
            split_anim: None,
            split_dragging: false,
            pane_room: Cell::new(0.),
            pane_tabs: Vec::new(),
            pane_tab: 0,
            tab_hover: None,
            tab_drop_hover: false,
            tab_insert: None,
            pane_drop_hover: false,
            drive_sidebar_bucket: None,
            hovered_drive_row: None,
            drive_feedback: None,
            drive_feedback_seq: 0,
        };
        this.set_order(this.view_sort(this.view));
        this.load_columns();
        if let Some(from) = SEED.take() {
            this.folders.seed(start, &from);
        }
        this.read_folder(start, cx);
        this.draw_crumbs(start, cx);
        cx.observe_self(|this, cx| this.faces.borrow_mut().touch(&this.selected, cx))
            .detach();
        this
    }

    /// The second list when it owns the window's keyboard focus.
    pub(crate) fn peer_focused(&self, window: &Window, cx: &App) -> Option<Entity<FinderDemo>> {
        self.peer
            .clone()
            .filter(|peer| peer.read(cx).focus.is_focused(window))
    }

    /// The pane the window chrome should describe: the focused one, else the
    /// last pane whose handlers the toolbar still carries.
    pub(crate) fn active_pane(&self, window: &Window, cx: &App) -> Option<Entity<FinderDemo>> {
        if self.focus.is_focused(window) {
            return None;
        }
        if let Some(peer) = self.peer_focused(window, cx) {
            return Some(peer);
        }
        self.peer.clone().filter(|_| self.peer_active)
    }

    /// Whether this pane is the active side of its window (always true when not split).
    pub(crate) fn is_active_pane(&self, window: &Window, cx: &App) -> bool {
        if self.in_pane {
            self.focus.is_focused(window)
                || self
                    .above
                    .as_ref()
                    .and_then(WeakEntity::upgrade)
                    .is_some_and(|host| {
                        let host = host.read(cx);
                        host.peer_active && !host.focus.is_focused(window)
                    })
        } else {
            self.active_pane(window, cx).is_none()
        }
    }

    /// Focuses this pane and marks it as the active side of a split window.
    pub(crate) fn activate_pane(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.focus, cx);
        if self.in_pane {
            if let Some(host) = self.above.as_ref().and_then(WeakEntity::upgrade) {
                host.update(cx, |host, cx| {
                    if !host.peer_active {
                        host.peer_active = true;
                        cx.notify();
                    }
                });
            }
            cx.notify();
        } else {
            if self.peer_active {
                self.peer_active = false;
                cx.notify();
            }
            if let Some(peer) = self.peer.clone() {
                peer.update(cx, |_, cx| cx.notify());
            }
        }
    }

    /// Re-reads any of `dirs` currently held or displayed by the other side of a split window.
    pub(crate) fn refresh_other_pane(&self, dirs: &[&'static str], cx: &mut Context<Self>) {
        if dirs.is_empty() {
            return;
        }
        let other = if self.in_pane {
            self.above.as_ref().and_then(WeakEntity::upgrade)
        } else {
            self.peer.clone()
        };
        let Some(other) = other else {
            return;
        };
        let dirs: Vec<&'static str> = dirs.to_vec();
        cx.defer(move |cx| {
            other.update(cx, |pane, cx| {
                for dir in dirs {
                    if pane.here() == dir
                        || pane.target() == dir
                        || pane.folders.has(dir)
                        || pane.expanded.contains(dir)
                    {
                        pane.read_folder(dir, cx);
                    }
                }
            });
        });
    }

    /// Opens the split's second list beside this one, or closes whichever side
    /// asked: the pane closes through its `above`, the primary clears `peer`.
    pub(crate) fn toggle_split(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.in_pane {
            if let Some(host) = self.above.as_ref().and_then(WeakEntity::upgrade) {
                host.update(cx, |host, cx| {
                    host.peer = None;
                    host.peer_active = false;
                    host.icons.refit();
                    window.focus(&host.focus, cx);
                    cx.notify();
                });
            }
            return;
        }
        if self.peer.is_some() {
            self.peer = None;
            self.peer_active = false;
            self.icons.refit();
            window.focus(&self.focus, cx);
        } else {
            crate::latency::begin("split");
            let start = self.here();
            let host = cx.entity().downgrade();
            let seed = self.listing_of(start);
            self.peer = Some(cx.new(|cx| {
                let mut pane = FinderDemo::new_seeded(start, seed, cx);
                pane.in_pane = true;
                pane.icons.refit();
                // Its columns fit its own half on its first layout.
                pane.list_span = f32::NAN;
                pane.above = Some(host);
                pane
            }));
            // Opened from the menu or its shortcut the split is there at once;
            // only a dropped tab slides in (`open_split_with` animates it).
            self.peer_frac = 0.5;
            self.split_anim = None;
            self.icons.refit();
        }
        cx.notify();
    }

    /// Whether this window's sidebar is open: collapsed or only peeking is not.
    pub(crate) fn sidebar_open(&self, cx: &App) -> bool {
        let sidebar_of = |demo: &FinderDemo| {
            demo.sidebar.as_ref().map(|sidebar| !sidebar.is_collapsed())
        };
        match self.above.as_ref().and_then(WeakEntity::upgrade).filter(|_| self.in_pane) {
            Some(host) => sidebar_of(host.read(cx)),
            None => sidebar_of(self),
        }
        .unwrap_or(false)
    }

    /// Arc-style: with the sidebar collapsed, the pointer touching the
    /// window's leading edge shows it over the content, until the pointer
    /// moves on past it.
    pub(crate) fn peek_sidebar(&self, at: gpui::Point<Pixels>, window: &Window) {
        /// How close to the edge the pointer must come.
        const EDGE: f32 = 6.;
        /// How far past the card it may wander before the card goes.
        const LEAVE: f32 = 24.;
        let Some(sidebar) = &self.sidebar else {
            return;
        };
        if sidebar.is_peeking() {
            if at.x > sidebar.peek_edge() + gpui::px(LEAVE) {
                sidebar.peek(false);
            }
        } else if at.x <= gpui::px(EDGE) && window.is_window_active() && sidebar.is_collapsed() {
            sidebar.peek(true);
        }
    }

    /// Runs `run` on the pane that owns the window's sidebar and bars: this
    /// one, or for a split's right pane the window's own.
    pub(crate) fn on_window_pane(
        &mut self,
        cx: &mut Context<Self>,
        run: impl FnOnce(&mut Self, &mut Context<Self>),
    ) {
        match self.above.as_ref().and_then(WeakEntity::upgrade).filter(|_| self.in_pane) {
            Some(host) => host.update(cx, run),
            None => run(self, cx),
        }
    }

    /// Opens the split with `tab` as its right side's only tab, sliding in:
    /// a tab dragged off this window's strip onto its list.
    pub(crate) fn open_split_with(
        &mut self,
        tab: crate::chrome::pane_tabs::PaneTab,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.in_pane || self.peer.is_some() {
            return;
        }
        crate::latency::begin("drop split");
        let start = tab.shown;
        let host = cx.entity().downgrade();
        let seed = self.listing_of(start);
        let peer = cx.new(|cx| {
            let mut pane = FinderDemo::new_seeded(start, seed, cx);
            pane.in_pane = true;
            pane.icons.refit();
            pane.list_span = f32::NAN;
            pane.above = Some(host);
            pane
        });
        peer.update(cx, |pane, cx| pane.take_tabs(vec![tab], 0, window, cx));
        self.peer = Some(peer);
        self.open_split_from(0.);
        cx.notify();
    }

    /// A new FinderDemo at `start` that shows `seed`'s listing of it from its
    /// first frame (a split pane or tab opened on a folder already read).
    pub(crate) fn new_seeded(start: &'static str, seed: Option<Folders>, cx: &mut Context<Self>) -> Self {
        seed_next(seed);
        let this = Self::new(start, cx);
        seed_next(None);
        this
    }

    /// This window's listing of `id`, if read, to seed another view with.
    pub(crate) fn listing_of(&self, id: &'static str) -> Option<Folders> {
        let mut seed = Folders::default();
        seed.seed(id, &self.folders);
        seed.has(id).then_some(seed)
    }

    /// Opens the split by sliding the divider from `from` (the right pane's
    /// share: 0 grows it in from the right, 1 grows the left one in) to the
    /// middle.
    pub(crate) fn open_split_from(&mut self, from: f32) {
        self.peer_frac = from;
        self.split_anim = Some((Instant::now(), from, 0.5));
        self.icons.refit();
    }

    /// The right pane's share once any opening animation settles: the panes
    /// lay out for it from the start, so nothing moves when it ends.
    pub(crate) fn split_target(&self) -> f32 {
        self.split_anim.map_or(self.peer_frac, |(_, _, to)| to)
    }

    pub(crate) fn order(&self) -> Order {
        Order {
            group: self.banded,
            sort: self.sort,
            ascending: self.ascending,
        }
    }

    pub(crate) fn set_order(&mut self, order: Order) {
        (self.sort, self.ascending, self.banded) = (order.sort, order.ascending, order.group);
    }

    pub(crate) fn view_sort(&self, view: usize) -> Order {
        self.sorting.order(view, self.column_sort)
    }

    pub(crate) fn order_for(&self, folder: &'static str) -> Order {
        Sorting::of(folder).order(self.pending_view.unwrap_or(self.view), self.column_sort)
    }

    pub(crate) fn load_sorting(&mut self, cx: &mut Context<Self>) {
        self.sorting = Sorting::of(self.here());
        let wanted = self.view_sort(self.view);
        if self.pending_view.is_none() && wanted != self.order() {
            self.set_order(wanted);
            self.sort_held(wanted, cx);
        }
    }

    pub(crate) fn group(&self) -> Option<Column> {
        self.sorting.group.filter(|_| self.view != GALLERY_VIEW)
    }

    pub(crate) fn set_group(&mut self, group: Option<Column>, cx: &mut Context<Self>) {
        let here = self.here();
        prefs::set_sort_text(LIST_VIEW, here, "groupBy", group.map_or("none", Column::id));
        if let Some(group) = group {
            prefs::set_sort_text(LIST_VIEW, here, "lastGroupBy", group.id());
        }
        self.sorting.group = group;
        let wanted = self.view_sort(self.pending_view.unwrap_or(self.view));
        if wanted != self.order() {
            self.sort_held(wanted, cx);
        }
        cx.notify();
    }

    pub(crate) fn toggle_groups(&mut self, cx: &mut Context<Self>) {
        let group = self.sorting.group.is_none().then(|| {
            kept_column(LIST_VIEW, self.here(), "lastGroupBy").unwrap_or(prefs::finder().group)
        });
        self.set_group(group, cx);
    }

    pub(crate) fn wants_extras(&self) -> bool {
        self.extras_with(&self.list_columns)
    }

    pub(crate) fn extras_in(&self, folder: &str) -> bool {
        self.extras_with(&columns_for(folder))
    }

    fn extras_with(&self, columns: &[ColumnSpec]) -> bool {
        self.sort.extra() || columns.iter().any(|spec| spec.column.extra())
    }

    pub(crate) fn sort_by(&mut self, column: Column, cx: &mut Context<Self>) {
        if self.view == ICON_VIEW && self.arrangement().is_some() {
            return self.arrange(Arrangement::By(column), cx);
        }
        let turn = self.sort == column && !matches!(self.view, COLUMN_VIEW | GALLERY_VIEW);
        let ascending = if turn {
            !self.ascending
        } else {
            column.first_ascending()
        };
        self.resort((column, ascending), cx);
    }

    pub(crate) fn resort(&mut self, by: (Column, bool), cx: &mut Context<Self>) {
        let here = self.here();
        match self.view {
            COLUMN_VIEW => {
                self.column_sort = by.0;
                prefs::set_arranged(COLUMN_VIEW, by.0);
            }
            GALLERY_VIEW => {
                self.sorting.gallery = by.0;
                prefs::set_sort_text(GALLERY_VIEW, here, "arrangeBy", by.0.id());
            }
            _ => {
                self.sorting.list = by;
                prefs::set_sort_text(LIST_VIEW, here, "sortColumn", by.0.id());
                prefs::set_sort_on(LIST_VIEW, here, "ascending", by.1);
            }
        }
        self.sort_held(self.view_sort(self.view), cx);
    }

    pub(crate) fn warm_icons(&self) {
        crate::icons::draw_stand_ins(ICON_SMALL);
        for kind in crate::icons::STAND_INS {
            for size in [ICON_SIZE, PREVIEW_W - 1. - 2. * INSET] {
                crate::icons::icon(kind, size);
            }
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Sorting {
    list: (Column, bool),
    group: Option<Column>,
    gallery: Column,
}

impl Sorting {
    fn of(folder: &str) -> Self {
        let finder = prefs::finder();
        let list = kept_column(LIST_VIEW, folder, "sortColumn").map_or(finder.sort, |sort| {
            let ascending = prefs::look_on(LIST_VIEW, folder, "ascending");
            (sort, ascending.unwrap_or(sort.first_ascending()))
        });
        Self {
            list,
            group: kept_column(LIST_VIEW, folder, "groupBy"),
            gallery: kept_column(GALLERY_VIEW, folder, "arrangeBy")
                .or_else(|| prefs::arranged(GALLERY_VIEW))
                .unwrap_or(finder.arranged.1),
        }
    }

    fn order(self, view: usize, column: Column) -> Order {
        let (sort, ascending) = match view {
            COLUMN_VIEW => (column, column.first_ascending()),
            GALLERY_VIEW => (self.gallery, self.gallery.first_ascending()),
            _ => self.list,
        };
        Order {
            group: self.group.filter(|_| view == LIST_VIEW),
            sort,
            ascending,
        }
    }
}

fn kept_column(view: usize, folder: &str, key: &str) -> Option<Column> {
    prefs::look_text(view, folder, key)
        .and_then(|id| Column::from_id(&id))
        .filter(|column| column.offered_at(folder))
}
