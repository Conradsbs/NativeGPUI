//! Each side of a split window keeps its own tabs: a slim strip above its
//! list, one tab per folder, each with a close button. Closing a side's last
//! tab closes that side.

use gpui::{AnyElement, Context, FontWeight, MouseButton, SharedString, Window, div, prelude::*, px};
use native_gpui::tokens::{SystemColor, system_color};
use native_gpui::materials::{GlassSubvariant, glass};
use native_gpui::{LabelAlign, native_label, native_rule, native_symbol};

use crate::app::FinderDemo;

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

/// One side tab: the folder it shows and its own back/forward history, so
/// switching to it restores it at once instead of navigating there.
#[derive(Clone)]
pub(crate) struct PaneTab {
    pub(crate) shown: &'static str,
    history: Vec<&'static str>,
    at: usize,
}

impl PaneTab {
    fn fresh(shown: &'static str) -> Self {
        Self { shown, history: vec![shown], at: 0 }
    }
}

impl FinderDemo {
    /// A pane shows its strip while split, or alone once it holds several tabs.
    pub(crate) fn tab_strip_shown(&self) -> bool {
        self.in_pane || self.peer.is_some() || self.pane_tabs.len() > 1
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
        tab.shown = here;
        tab.history.clone_from(&self.history);
        tab.at = self.at;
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
        if index >= self.pane_tabs.len() || index == self.pane_tab {
            return;
        }
        crate::latency::begin("side tab");
        self.sync_pane_tabs();
        self.pane_tab = index;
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
    pub(crate) fn add_pane_tab(&mut self, cx: &mut Context<Self>) {
        crate::latency::begin("side +");
        self.sync_pane_tabs();
        let here = self.here();
        self.pane_tab += 1;
        self.pane_tabs.insert(self.pane_tab, PaneTab::fresh(here));
        self.history = vec![here];
        self.at = 0;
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
        self.pane_tabs.insert(self.pane_tab, PaneTab::fresh(self.here()));
        self.sidebar_picked(&Some(shown), window, cx);
        self.sync_pane_tabs();
        cx.notify();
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
    pub(crate) fn tab_strip(&mut self, width: f32, cx: &mut Context<Self>) -> AnyElement {
        self.sync_pane_tabs();
        let count = self.pane_tabs.len();
        let track_w = (width - 2. * SIDE_PAD - TRACK_H - PLUS_GAP).max(60.).floor();
        let tab_w = track_w / count as f32;
        let id = cx.entity_id().as_u64();
        let key = |part: u64, index: usize| id * 4096 + part * 64 + index as u64;
        let pill = system_color(SystemColor::Label);
        let mut tabs = div().absolute().inset_0().flex();
        for index in 0..count {
            let active = index == self.pane_tab;
            let hovered = self.tab_hover == Some(index);
            let title = self.tab_title(index);
            // The active tab: AppKit's "tab" glass on the "track" glass, as the
            // window's tab bar builds it. One pill per pane, so switching tabs
            // moves it instead of building another.
            let raised = active.then(|| {
                div().absolute().inset(px(PILL_INSET)).child(
                    glass(("ng.finder.pane.tab.pill", id))
                        .corner_radius(px((TRACK_H - 2. * PILL_INSET) / 2.))
                        .subvariant(GlassSubvariant::Tab)
                        .content_lensing_state(TAB_LENSING)
                        .tab_bar_selection(),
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
            let label_w = (tab_w - 2. * (CLOSE_BOX + 8.)).max(12.);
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
                        cx.listener(move |this, _, window, cx| this.pick_pane_tab(index, window, cx)),
                    )
                    .child(
                        div().w(px(label_w)).flex_none().child(
                            native_label(("ng.finder.pane.tab.title", key(7, index)), &title)
                                .font_size(px(TITLE_PT))
                                .color(if active { SystemColor::Label } else { SystemColor::SecondaryLabel })
                                .align(LabelAlign::Center),
                        ),
                    )
                    .children(close),
            );
        }
        div()
            .h(px(STRIP_H))
            .w(px(width))
            .flex()
            .items_center()
            .px(px(SIDE_PAD))
            .gap(px(PLUS_GAP))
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
                    ),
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
                        cx.listener(|this, _, _, cx| {
                            cx.stop_propagation();
                            this.add_pane_tab(cx);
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
