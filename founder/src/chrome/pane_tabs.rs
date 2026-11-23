//! A window's tabs: each pane keeps its own, drawn in the window as a strip
//! above its list, one tab per folder, each with a close button. A window
//! alone shows its strip once it holds two tabs; split, each side shows its
//! own. Closing a side's last tab closes that side, the window's last one the
//! window. They are drawn here rather than as AppKit window tabs because a
//! window tab is a whole window that AppKit orders in and out: 40-80 ms per
//! switch on macOS 27 and stalls of a second, against a few ms for these.
//! Dragging a tab onto the list splits the window with it; dragging it to the
//! other side moves it there.

use std::sync::atomic::{AtomicBool, Ordering};

use gpui::{
    AnyElement, Context, DragMoveEvent, FontWeight, MouseButton, Render, SharedString, WeakEntity,
    Window, div, prelude::*, px,
};
use native_gpui::tokens::{SystemColor, system_color};
use native_gpui::materials::{GlassSubvariant, glass};
use native_gpui::{LabelAlign, native_label, native_rule, native_symbol};

use crate::app::FinderDemo;

static TAB_DRAGGING: AtomicBool = AtomicBool::new(false);

/// Height the strip adds above a pane's column headers.
pub(crate) const STRIP_H: f32 = 36.;
/// The window tab bar's own measures and parts, read off AppKit's NSTabBar: a
/// 28 pt track (AppKit's `NSTabBarTrackView`), the active tab its own glass
/// (subvariant "tab") inset 2 pt on the bar's inversion layer, thin
/// separators, and + as a 28 pt glass circle beside it.
const TRACK_H: f32 = 28.;
const PILL_INSET: f32 = 2.;
/// AppKit's tab bar sets `_contentLensing` 1 on its track and tabs.
const TAB_LENSING: isize = 1;
const SEPARATOR_H: f32 = 13.;
const SIDE_PAD: f32 = 8.;
const PLUS_GAP: f32 = 6.;
const CLOSE_BOX: f32 = 18.;
/// The window tab bar's titles: 11 pt regular, the active one in full label colour.
const TITLE_PT: f32 = 11.;
/// The bar marking where a dragged tab would drop.
const CARET_W: f32 = 2.;
const CARET_H: f32 = 18.;

/// One side tab: the folder it shows and its own back/forward history, so
/// switching to it restores it at once instead of navigating there.
#[derive(Clone)]
pub(crate) struct PaneTab {
    pub(crate) shown: &'static str,
    history: Vec<&'static str>,
    at: usize,
}

impl PaneTab {
    pub(crate) fn fresh(shown: &'static str) -> Self {
        Self { shown, history: vec![shown], at: 0 }
    }
}

/// A tab being dragged out of its strip.
#[derive(Clone)]
pub(crate) struct PaneTabDrag {
    from: WeakEntity<FinderDemo>,
    index: usize,
    title: SharedString,
}

/// What follows the pointer while a tab is dragged.
struct TabGhost(SharedString);

impl Render for TabGhost {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .px(px(14.))
            .h(px(TRACK_H - 2. * PILL_INSET))
            .flex()
            .items_center()
            .rounded(px((TRACK_H - 2. * PILL_INSET) / 2.))
            .bg(system_color(SystemColor::WindowBackground).opacity(0.92))
            .border_1()
            .border_color(system_color(SystemColor::Separator))
            .text_size(px(TITLE_PT))
            .text_color(system_color(SystemColor::Label))
            .child(self.0.clone())
    }
}

impl FinderDemo {
    /// A pane shows its strip while split, or alone once it holds several tabs.
    pub(crate) fn tab_strip_shown(&self) -> bool {
        self.in_pane || self.peer.is_some() || self.pane_tabs.len() > 1 || crate::prefs::tab_bar_always()
    }

    /// This pane is one side of a split window.
    pub(crate) fn split_shown(&self) -> bool {
        self.in_pane || self.peer.is_some()
    }

    pub(crate) fn tab_strip_h(&self) -> f32 {
        if self.tab_strip_shown() { STRIP_H } else { 0. }
    }

    /// The active tab follows wherever the pane navigates.
    pub(crate) fn sync_pane_tabs(&mut self) {
        let here = self.here();
        if self.pane_tabs.is_empty() {
            self.pane_tabs.push(PaneTab::fresh(here));
            self.pane_tab = 0;
        }
        self.pane_tab = self.pane_tab.min(self.pane_tabs.len() - 1);
        let tab = &mut self.pane_tabs[self.pane_tab];
        if tab.shown != here {
            tab.shown = here;
        }
        if tab.at != self.at {
            tab.at = self.at;
        }
        if tab.history != self.history {
            tab.history.clone_from(&self.history);
        }
    }

    fn tab_title(&self, index: usize) -> SharedString {
        let shown = self.pane_tabs[index].shown;
        if index == self.pane_tab {
            return self.title().into_owned().into();
        }
        if let Some(tag) = shown.strip_prefix("tag:") {
            return crate::tags::tag_title(tag).into();
        }
        if shown == crate::search::RECENTS {
            return "Recents".into();
        }
        if crate::remote::is_remote(shown) {
            return crate::remote::title(shown).into();
        }
        if let Some((title, _)) = crate::locations::place(shown) {
            return title.into();
        }
        match self.folders.get(shown) {
            Some(folder) => folder.title.into(),
            None => crate::navigate::display_name(shown).into(),
        }
    }

    /// Shows the tab at `index` in this pane.
    pub(crate) fn pick_pane_tab(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        native_gpui::focus_gpui(window);
        self.activate_pane(window, cx);
        if index >= self.pane_tabs.len() || index == self.pane_tab {
            return;
        }
        crate::latency::begin(if self.split_shown() { "side tab" } else { "tab switch" });
        self.sync_pane_tabs();
        self.pane_tab = index;
        self.tab_hover = None;
        self.restore_pane_tab(window, cx);
        cx.notify();
    }

    /// Shows the active tab as it was left: its folder and history, no hold
    /// for the listing (a folder not read yet fills in where it stands).
    fn restore_pane_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let tab = self.pane_tabs[self.pane_tab].clone();
        if self.here() == tab.shown {
            self.history = tab.history;
            self.at = tab.at;
            return;
        }
        let folder = tab.shown.starts_with('/') || crate::remote::is_remote(tab.shown);
        if folder && tab.history.get(tab.at) == Some(&tab.shown) {
            self.history = tab.history;
            self.at = tab.at;
            self.arrive(window, cx);
        } else {
            self.sidebar_picked(&Some(SharedString::new_static(tab.shown)), window, cx);
        }
    }

    /// A new tab beside the active one, on the same folder.
    pub(crate) fn add_pane_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        native_gpui::focus_gpui(window);
        self.activate_pane(window, cx);
        crate::latency::begin("side +");
        self.sync_pane_tabs();
        let here = self.here();
        self.pane_tab += 1;
        self.pane_tabs.insert(self.pane_tab, PaneTab::fresh(here));
        self.history = vec![here];
        self.at = 0;
        self.tab_hover = None;
        cx.notify();
    }

    /// Opens `shown` as a new tab of this pane and shows it.
    pub(crate) fn open_pane_tab(
        &mut self,
        shown: SharedString,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.sync_pane_tabs();
        self.pane_tab += 1;
        let id = crate::data::intern(&shown);
        self.pane_tabs.insert(self.pane_tab, PaneTab::fresh(id));
        // A new tab starts with no history of its own, as Finder's do.
        if id.starts_with('/') || crate::locations::is_location(id) || crate::remote::is_remote(id) {
            self.go_fresh(id, window, cx);
        } else {
            self.sidebar_picked(&Some(shown), window, cx);
        }
        self.tab_hover = None;
        cx.notify();
    }

    /// ⌘W: the tab in use, or the window once it holds the last one.
    pub(crate) fn close_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.pane_tabs.len() > 1 || self.split_shown() {
            self.close_pane_tab(self.pane_tab, window, cx);
        } else {
            window.remove_window();
        }
    }

    /// ⌃Tab and ⌃⇧Tab: the next or previous tab, wrapping around.
    pub(crate) fn step_pane_tab(&mut self, step: isize, window: &mut Window, cx: &mut Context<Self>) {
        let count = self.pane_tabs.len() as isize;
        if count < 2 {
            return;
        }
        let next = (self.pane_tab as isize + step).rem_euclid(count) as usize;
        self.pick_pane_tab(next, window, cx);
    }

    /// The tab at `index` as it stands, the active one with its live history.
    fn tab_now(&self, index: usize) -> Option<PaneTab> {
        if index == self.pane_tab {
            return Some(PaneTab { shown: self.here(), history: self.history.clone(), at: self.at });
        }
        self.pane_tabs.get(index).cloned()
    }

    /// Window ▸ Move Tab to New Window.
    pub(crate) fn move_tab_to_new_window(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.pane_tabs.len() < 2 {
            return;
        }
        let Some(tab) = self.tab_now(self.pane_tab) else {
            return;
        };
        self.close_pane_tab(self.pane_tab, window, cx);
        let opened = crate::open_finder_window(tab.shown, cx);
        opened
            .update(cx, |demo, window, cx| {
                demo.take_tabs(vec![tab], 0, window, cx);
            })
            .ok();
    }

    /// Window ▸ Merge All Windows: every other window's tabs join this pane's.
    pub(crate) fn merge_all_windows(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let here = window.window_handle();
        let mut joined = Vec::new();
        for other in crate::navigate::browser_windows(cx) {
            if gpui::AnyWindowHandle::from(other) == here {
                continue;
            }
            other
                .update(cx, |demo, window, cx| {
                    joined.extend(demo.all_tabs(cx));
                    window.remove_window();
                })
                .ok();
        }
        if joined.is_empty() {
            return;
        }
        self.sync_pane_tabs();
        self.pane_tabs.extend(joined);
        self.tab_hover = None;
        cx.notify();
    }

    /// This window's tabs, the split's right side's after its own.
    fn all_tabs(&mut self, cx: &mut Context<Self>) -> Vec<PaneTab> {
        self.sync_pane_tabs();
        let mut tabs = self.pane_tabs.clone();
        if let Some(peer) = &self.peer {
            tabs.extend(peer.update(cx, |peer, cx| peer.all_tabs(cx)));
        }
        tabs
    }

    /// This pane shows `tabs` instead of its own, `active` in front.
    pub(crate) fn take_tabs(
        &mut self,
        tabs: Vec<PaneTab>,
        active: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if tabs.is_empty() {
            return;
        }
        self.pane_tab = active.min(tabs.len() - 1);
        self.pane_tabs = tabs;
        self.tab_hover = None;
        self.restore_pane_tab(window, cx);
        cx.notify();
    }

    /// The window's tabs for the next launch: the folders they show, the
    /// active one's index.
    pub(crate) fn kept_tabs(&mut self) -> (Vec<&'static str>, usize) {
        self.sync_pane_tabs();
        (self.pane_tabs.iter().map(|tab| tab.shown).collect(), self.pane_tab)
    }

    /// A tab is dragged over this pane's list: it can drop there when it
    /// would split this window (from its own strip, unsplit) or move to this
    /// side (from the other side's strip).
    pub(crate) fn tab_drag_moved(
        &mut self,
        event: &DragMoveEvent<PaneTabDrag>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let over = event.bounds.contains(&event.event.position) && self.accepts(event.drag(cx), cx);
        if self.tab_drop_hover != over {
            self.tab_drop_hover = over;
            cx.notify();
        }
    }

    fn accepts(&self, drag: &PaneTabDrag, cx: &Context<Self>) -> bool {
        let ours = drag.from == cx.entity().downgrade();
        if self.split_shown() { !ours } else { ours && self.pane_tabs.len() > 1 }
    }

    /// A dragged tab let go over this pane's list.
    pub(crate) fn tab_dropped(&mut self, drag: &PaneTabDrag, window: &mut Window, cx: &mut Context<Self>) {
        self.tab_drop_hover = false;
        if !self.accepts(drag, cx) {
            return;
        }
        if !self.split_shown() {
            // Off this window's own strip: the tab opens the split's right side.
            let Some(tab) = self.tab_now(drag.index) else {
                return;
            };
            self.close_pane_tab(drag.index, window, cx);
            self.open_split_with(tab, window, cx);
            return;
        }
        // From the other side: it joins this side's tabs, last.
        self.adopt_tab(drag, self.pane_tabs.len(), window, cx);
    }

    /// The other side's dragged tab becomes this side's tab at `at`, in front.
    fn adopt_tab(&mut self, drag: &PaneTabDrag, at: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(from) = drag.from.upgrade() else {
            return;
        };
        let Some(tab) = from.read(cx).tab_now(drag.index) else {
            return;
        };
        self.sync_pane_tabs();
        let at = at.min(self.pane_tabs.len());
        self.pane_tabs.insert(at, tab);
        self.pane_tab = at;
        self.tab_hover = None;
        self.restore_pane_tab(window, cx);
        window.focus(&self.focus, cx);
        cx.notify();
        // The other side lets it go once this update ends: closing its last
        // tab closes that side, which reaches back into this one.
        let index = drag.index;
        window.defer(cx, move |window, cx| {
            from.update(cx, |from, cx| from.close_pane_tab(index, window, cx));
        });
    }

    /// The gap between this strip's tabs nearest `x` (0 before the first),
    /// for a strip `width` wide whose left edge is at `left`.
    fn tab_gap(&self, x: f32, left: f32, width: f32) -> usize {
        let count = self.pane_tabs.len().max(1);
        let track_w = (width - 2. * SIDE_PAD - TRACK_H - PLUS_GAP).max(60.).floor();
        let tab_w = track_w / count as f32;
        ((x - left - SIDE_PAD) / tab_w).round().clamp(0., count as f32) as usize
    }

    /// A tab is dragged over this strip: marks the gap it would drop into.
    fn strip_drag_moved(&mut self, event: &DragMoveEvent<PaneTabDrag>, _: &mut Window, cx: &mut Context<Self>) {
        let bounds = event.bounds;
        let at = event.event.position;
        let gap = bounds.contains(&at).then(|| {
            self.tab_gap(f32::from(at.x), f32::from(bounds.origin.x), f32::from(bounds.size.width))
        });
        // Dropped back where it is, a tab of this strip goes nowhere.
        let gap = gap.filter(|&gap| {
            event.drag(cx).from != cx.entity().downgrade() || (gap != event.drag(cx).index && gap != event.drag(cx).index + 1)
        });
        if self.tab_insert != gap {
            self.tab_insert = gap;
            cx.notify();
        }
    }

    /// A dragged tab let go over this strip: one of its own moves to the
    /// marked gap; the other side's joins this side there.
    fn strip_dropped(&mut self, drag: &PaneTabDrag, window: &mut Window, cx: &mut Context<Self>) {
        let Some(gap) = self.tab_insert.take() else {
            cx.notify();
            return;
        };
        if drag.from != cx.entity().downgrade() {
            self.adopt_tab(drag, gap, window, cx);
            return;
        }
        let from = drag.index;
        if from >= self.pane_tabs.len() || gap == from || gap == from + 1 {
            return;
        }
        self.sync_pane_tabs();
        let to = if gap > from { gap - 1 } else { gap };
        let mut order: Vec<usize> = (0..self.pane_tabs.len()).collect();
        order.remove(from);
        order.insert(to, from);
        let active = self.pane_tab;
        self.pane_tabs = order.iter().map(|&index| self.pane_tabs[index].clone()).collect();
        self.pane_tab = order.iter().position(|&index| index == active).unwrap_or(0);
        self.tab_hover = None;
        cx.notify();
    }

    /// The drop target over this pane's list while a tab is dragged: the
    /// right half where a split would open, or the whole side it would move
    /// to, lit while the tab is over it.
    pub(crate) fn tab_drop_zone(&mut self, top: f32, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !cx.has_active_drag() {
            TAB_DRAGGING.store(false, Ordering::Relaxed);
            self.tab_drop_hover = false;
            return None;
        }
        if !TAB_DRAGGING.load(Ordering::Relaxed) {
            self.tab_drop_hover = false;
            return None;
        }
        if !self.split_shown() && self.pane_tabs.len() < 2 {
            return None;
        }
        let half = !self.split_shown();
        let lit = self.tab_drop_hover.then(|| {
            div().absolute().inset(px(6.)).child(
                native_rule(("ng.finder.tab.drop", cx.entity_id().as_u64()))
                    .corner_radius(12.)
                    .tint(system_color(SystemColor::ControlAccent).opacity(0.18)),
            )
        });
        Some(
            div()
                .id(("ng.finder.tab.drop.zone", cx.entity_id().as_u64()))
                .absolute()
                .top(px(top))
                .bottom_0()
                .right_0()
                .when(half, |zone| zone.w(gpui::relative(0.5)))
                .when(!half, |zone| zone.left_0())
                .on_drag_move(cx.listener(Self::tab_drag_moved))
                .on_drop(cx.listener(|this, drag: &PaneTabDrag, window, cx| this.tab_dropped(drag, window, cx)))
                .children(lit)
                .into_any_element(),
        )
    }

    /// Closes a tab; the last one closes this side of the split.
    pub(crate) fn close_pane_tab(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if index >= self.pane_tabs.len() {
            return;
        }
        if self.pane_tabs.len() > 1 {
            self.pane_tabs.remove(index);
            let was_active = index == self.pane_tab;
            if index < self.pane_tab || self.pane_tab >= self.pane_tabs.len() {
                self.pane_tab = self.pane_tab.saturating_sub(1);
            }
            if was_active {
                self.restore_pane_tab(window, cx);
            }
            self.tab_hover = None;
            cx.notify();
            return;
        }
        if self.in_pane {
            // The right side goes; the window's own pane takes the room back.
            self.toggle_split(window, cx);
            return;
        }
        let Some(peer) = self.peer.take() else {
            return;
        };
        // The left side goes: this pane takes over the right side's tabs.
        let (tabs, tab) = {
            let peer = peer.read(cx);
            let mut tabs = peer.pane_tabs.clone();
            let tab = peer.pane_tab.min(tabs.len().saturating_sub(1));
            if let Some(active) = tabs.get_mut(tab) {
                active.shown = peer.here();
                active.history.clone_from(&peer.history);
                active.at = peer.at;
            }
            (tabs, tab)
        };
        self.pane_tabs = tabs;
        self.pane_tab = tab;
        self.peer_active = false;
        self.split_anim = None;
        self.icons.refit();
        if self.pane_tabs.is_empty() {
            self.sync_pane_tabs();
        } else {
            self.restore_pane_tab(window, cx);
        }
        window.focus(&self.focus, cx);
        cx.notify();
    }

    /// The strip, `width` wide, for this pane: built like the window's own tab bar.
    /// In split view, only the selected side (`active_pane == true`) gets the
    /// liquid glass pill on its active tab so the selected side is unmistakable.
    pub(crate) fn tab_strip(&mut self, width: f32, active_pane: bool, cx: &mut Context<Self>) -> AnyElement {
        self.sync_pane_tabs();
        if !cx.has_active_drag() {
            TAB_DRAGGING.store(false, Ordering::Relaxed);
            self.tab_insert = None;
        }
        let count = self.pane_tabs.len();
        let track_w = (width - 2. * SIDE_PAD - TRACK_H - PLUS_GAP).max(60.).floor();
        let tab_w = track_w / count as f32;
        let id = cx.entity_id().as_u64();
        let key = |part: u64, index: usize| id * 4096 + part * 64 + index as u64;
        let pill = system_color(SystemColor::Label);
        let glass_tab = !self.split_shown() || active_pane;
        let mut tabs = div().absolute().inset_0().flex();
        for index in 0..count {
            let active = index == self.pane_tab;
            let hovered = self.tab_hover == Some(index);
            let title = self.tab_title(index);
            // The active tab: AppKit's "tab" glass on the "track" glass, shown
            // only on the selected side when in split view. On the unselected
            // side, omit the liquid glass effect (using only a subtle flat tint
            // when multiple tabs exist so the current tab stays readable).
            let raised = (active && glass_tab).then(|| {
                div().absolute().inset(px(PILL_INSET)).child(
                    glass(("ng.finder.pane.tab.pill", id))
                        .corner_radius(px((TRACK_H - 2. * PILL_INSET) / 2.))
                        .subvariant(GlassSubvariant::Tab)
                        .content_lensing_state(TAB_LENSING)
                        .tab_bar_selection(),
                )
            });
            let inactive_active_fill = (active && !glass_tab && count > 1).then(|| {
                div().absolute().inset(px(PILL_INSET)).child(
                    native_rule(("ng.finder.pane.tab.muted", key(1, index)))
                        .corner_radius((TRACK_H - 2. * PILL_INSET) / 2.)
                        .tint(pill.opacity(0.07)),
                )
            });
            let hover_fill = (hovered && !active).then(|| {
                div().absolute().inset(px(PILL_INSET)).child(
                    native_rule(("ng.finder.pane.tab.hover", key(2, index)))
                        .corner_radius((TRACK_H - 2. * PILL_INSET) / 2.)
                        .tint(pill.opacity(0.05)),
                )
            });
            // A separator between two resting tabs, as the window's bar draws.
            let separated = index + 1 < count
                && !active
                && index + 1 != self.pane_tab
                && !hovered
                && self.tab_hover != Some(index + 1);
            let separator = separated.then(|| {
                div()
                    .absolute()
                    .right(px(-0.5))
                    .top(px((TRACK_H - SEPARATOR_H) / 2.))
                    .w(px(1.))
                    .h(px(SEPARATOR_H))
                    .child(native_rule(("ng.finder.pane.tab.sep", key(3, index))))
            });
            let close = hovered.then(|| {
                div()
                    .id(("ng.finder.pane.tab.close", key(4, index)))
                    .absolute()
                    .left(px(6.))
                    .top(px((TRACK_H - CLOSE_BOX) / 2.))
                    .size(px(CLOSE_BOX))
                    .flex()
                    .items_center()
                    .justify_center()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, window, cx| {
                            cx.stop_propagation();
                            this.close_pane_tab(index, window, cx);
                        }),
                    )
                    .child(
                        native_symbol(("ng.finder.pane.tab.x", key(5, index)), "xmark", 9., FontWeight::BOLD)
                            .tint(SystemColor::SecondaryLabel),
                    )
            });
            // Room for the close button on both sides only while it shows and
            // the tab is wide enough; otherwise the title takes the tab.
            let symmetric = tab_w - 2. * (CLOSE_BOX + 8.);
            let label_w = if hovered && symmetric >= 40. { symmetric } else { (tab_w - 16.).max(12.) };
            let title_color = match (glass_tab, active) {
                (true, true) => SystemColor::Label,
                (true, false) | (false, true) => SystemColor::SecondaryLabel,
                (false, false) => SystemColor::TertiaryLabel,
            };
            let drag = PaneTabDrag { from: cx.entity().downgrade(), index, title: title.clone() };
            tabs = tabs.child(
                div()
                    .id(("ng.finder.pane.tab", key(6, index)))
                    .relative()
                    .w(px(tab_w))
                    .h(px(TRACK_H))
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .children(raised)
                    .children(inactive_active_fill)
                    .children(hover_fill)
                    .children(separator)
                    .on_hover(cx.listener(move |this, hovering: &bool, _, cx| {
                        let now = if *hovering {
                            Some(index)
                        } else if this.tab_hover == Some(index) {
                            None
                        } else {
                            this.tab_hover
                        };
                        if now != this.tab_hover {
                            this.tab_hover = now;
                            cx.notify();
                        }
                    }))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, window, cx| {
                            cx.stop_propagation();
                            this.pick_pane_tab(index, window, cx);
                        }),
                    )
                    .on_drag(drag, |drag, _, _, cx| {
                        TAB_DRAGGING.store(true, Ordering::Relaxed);
                        cx.new(|_| TabGhost(drag.title.clone()))
                    })
                    .child(
                        div().w(px(label_w)).flex_none().child(
                            native_label(("ng.finder.pane.tab.title", key(7, index)), &title)
                                .font_size(px(TITLE_PT))
                                .color(title_color)
                                .align(LabelAlign::Center),
                        ),
                    )
                    .children(close),
            );
        }
        // Where a dragged tab would land: a bar in the gap, over the glass.
        let caret = self.tab_insert.map(|gap| {
            let x = (gap as f32 * tab_w).clamp(1., track_w - 1.);
            div()
                .absolute()
                .left(px(x - CARET_W / 2.))
                .top(px((TRACK_H - CARET_H) / 2.))
                .w(px(CARET_W))
                .h(px(CARET_H))
                .child(
                    native_rule(("ng.finder.pane.tab.caret", id))
                        .corner_radius(CARET_W / 2.)
                        .tint(system_color(SystemColor::ControlAccent)),
                )
        });
        div()
            .id(("ng.finder.pane.tab.strip", id))
            .h(px(STRIP_H))
            .w(px(width))
            .flex()
            .items_center()
            .px(px(SIDE_PAD))
            .gap(px(PLUS_GAP))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, window, cx| {
                    cx.stop_propagation();
                    native_gpui::focus_gpui(window);
                    this.activate_pane(window, cx);
                }),
            )
            .on_drag_move(cx.listener(Self::strip_drag_moved))
            .on_drop(cx.listener(|this, drag: &PaneTabDrag, window, cx| this.strip_dropped(drag, window, cx)))
            .child(
                div()
                    .relative()
                    .w(px(track_w))
                    .h(px(TRACK_H))
                    .flex_none()
                    // The tabs live inside the track's glass, as in NSTabBar: the
                    // active tab's glass must nest in it, not just sit on top.
                    .child(
                        div().absolute().inset_0().child(
                            glass(("ng.finder.pane.tab.track", id))
                                .corner_radius(px(TRACK_H / 2.))
                                .subvariant(GlassSubvariant::Track)
                                .subdued(true)
                                .content_lensing_state(TAB_LENSING)
                                .tab_bar_track()
                                .child(tabs),
                        ),
                    )
                    .children(caret),
            )
            .child(
                div()
                    .id(("ng.finder.pane.tab.add", id))
                    .relative()
                    .size(px(TRACK_H))
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, window, cx| {
                            cx.stop_propagation();
                            this.add_pane_tab(window, cx);
                        }),
                    )
                    .child(
                        div().absolute().inset_0().child(
                            glass(("ng.finder.pane.tab.add.glass", id)).corner_radius(px(TRACK_H / 2.)),
                        ),
                    )
                    .child(
                        native_symbol(("ng.finder.pane.tab.plus", id), "plus", 12., FontWeight::MEDIUM)
                            .tint(SystemColor::Label),
                    ),
            )
            .into_any_element()
    }
}
