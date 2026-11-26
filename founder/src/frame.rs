use std::env;
use std::sync::OnceLock;
use std::time::Instant;

use gpui::{
    AnyElement, App, Context, DispatchPhase, Div, MouseButton, MouseMoveEvent, MouseUpEvent,
    Pixels, Render, Stateful, WeakEntity, Window, canvas, div, prelude::*, px, relative,
};
use native_gpui::sidebar::SidebarMetrics;
use native_gpui::{NativeScrollBars, native_root, native_rule, native_scroll_bars, tokens};
use objc2::rc::Retained;
use objc2_app_kit::{NSView, NSWindow};
use objc2_foundation::NSSize;
use raw_window_handle::{HasWindowHandle, RawWindowHandle};

use crate::app::{FinderDemo, LIST_CONTEXT};
use crate::chrome::path_bar::PATH_H;
use crate::chrome::surface::{band_edge, toolbar_rule};
use crate::dragdrop::RowDrag;
use crate::menus::{self, ZoomIn, ZoomOut};
use crate::palette::Palette;
use crate::preview::{LIST_MIN_W, RESIZE_EDGE};
use crate::ui::axis_locked;
use crate::view::{COLUMN_VIEW, GALLERY_VIEW, ICON_VIEW, LIST_VIEW, LIST_ZOOM_SECS};
use crate::views::header::HEADER_H;
use crate::views::icon::TileDrag;
use crate::views::list::LIST_FOOT_GAP;

pub(crate) fn ns_window(window: &Window) -> Option<Retained<NSWindow>> {
    ns_view(window)?.window()
}

pub(crate) fn ns_view(window: &Window) -> Option<Retained<NSView>> {
    let handle = HasWindowHandle::window_handle(window).ok()?;
    let RawWindowHandle::AppKit(appkit) = handle.as_raw() else {
        return None;
    };
    unsafe { Retained::retain(appkit.ns_view.as_ptr().cast::<NSView>()) }
}

/// Clickable width of the split view's divider.
const SPLIT_HIT: f32 = 7.;
/// How long a split takes to open.
const SPLIT_SECS: f32 = 0.28;
/// The line between a split window's two sides.
const SPLIT_LINE: f32 = 1.;

impl Render for FinderDemo {
    #[allow(refining_impl_trait)]
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        crate::latency::drawn(window, self.folders.get(self.here()).map_or(0, |folder| folder.rows.len()));
        // Folders, tabs, views and sizes change through a new frame.
        if !self.split_dragging {
            crate::keep::touch(cx);
        }
        if self.in_pane {
            return self.render_pane(window, cx);
        }
        if self.sidebar.is_none() {
            self.install(window, cx);
        }
        let active = self.active_pane(window, cx);
        // The focused pane alone reports its files; focus elsewhere keeps the last offer.
        if self.focus.is_focused(window) {
            let rev = self.selected.rev();
            if self.services_for != rev {
                self.services_for = rev;
                let files = self
                    .selected
                    .snapshot()
                    .iter()
                    .map(|key| key.to_string().into())
                    .collect();
                native_gpui::services_selection(window, files);
            }
            if window.is_window_active() {
                menus::remember(self, cx);
            }
        }
        if active.is_none() && window.is_window_active() {
            crate::shared_selection::report(self.here(), self.selected.rev(), || self.paths());
        }
        let state = match &active {
            Some(peer) => peer.read(cx).toolbar_state(),
            None => self.toolbar_state(),
        };
        if self.toolbar_for != Some(state) {
            self.install_toolbar(window, cx);
        }
        let shown = match &active {
            Some(peer) => peer.read(cx).target(),
            None => self.target(),
        };
        self.sidebar_follow_to(shown);
        let title = match &active {
            Some(peer) => peer.read(cx).title().into_owned(),
            None => self.title().into_owned(),
        };
        if self.titled != title {
            window.set_window_title(&title);
            self.titled = title;
        }
        if self.host.is_none() {
            self.host = ns_window(window);
        }
        let began = Instant::now();
        self.scale = window.scale_factor();
        self.viewport = window.viewport_size();
        self.frames += 1;
        if let Some(limit) = self.quit_at {
            window.request_animation_frame();
            if self.frames >= limit {
                std::process::exit(0);
            }
        }
        if !self.split_dragging {
            self.sync_window_min();
            self.sync_stats(cx);
            self.sync_sidebar();
            crate::drive_sync::watch_path(std::path::Path::new(self.here()));
            let drive_bucket = crate::drive_sync::sidebar_progress_bucket();
            if self.drive_sidebar_bucket != drive_bucket {
                self.drive_sidebar_bucket = drive_bucket;
                self.update_sidebar();
            }
            if crate::drive_sync::is_active() {
                window.request_animation_frame();
            }
        }
        self.shown_hero.set(None);
        self.sync_preview_window(window, cx);
        self.spring_tick(window, cx);
        if self.bands.tick() {
            window.request_animation_frame();
        }
        if let Some((_, _, started)) = self.list_zoom {
            if started.elapsed().as_secs_f32() >= LIST_ZOOM_SECS {
                self.list_zoom = None;
            } else {
                window.request_animation_frame();
            }
        }

        let metrics = self.metrics();
        let palette = Palette::new(self.list_focused);
        let family = tokens::text_font_family(cx).unwrap_or_else(tokens::system_font_family);

        let airdrop = self.airdrop_shown();
        crate::icons::draw_wanted(&cx.entity(), cx);
        let split = self.peer.is_some();
        let path_bar = (self.path_bar_shown && !airdrop && !split).then(|| self.path_bar(&palette, cx));
        // Like Finder's, they sit beside the sidebar, never beneath its glass.
        let bar_inset = metrics.left;
        let bar_width = window.viewport_size().width - metrics.right - bar_inset;
        let drive_upload_bar = crate::chrome::drive_banner::drive_upload_banner(bar_width);
        // A split window is one view: one path, pathname and status bar for
        // it, all describing the pane used last — build all three in one peer update.
        let (shared_path_bar, status_bar, pathname_bar) = match &active {
            Some(peer) => peer.update(cx, |peer, cx| {
                let shared_path = (self.path_bar_shown && split).then(|| {
                    let palette = Palette::new(peer.list_focused);
                    (!peer.airdrop_shown()).then(|| peer.path_bar(&palette, cx))
                }).flatten();
                let status = self
                    .status_bar_shown
                    .then(|| peer.status_bar(bar_width, cx));
                let pathname = self.pathname_bar_shown.then(|| peer.pathname_bar(cx));
                (shared_path, status, pathname)
            }),
            None => (
                (self.path_bar_shown && split && !airdrop).then(|| self.path_bar(&palette, cx)),
                self.status_bar_shown
                    .then(|| self.status_bar(bar_width, cx)),
                self.pathname_bar_shown.then(|| self.pathname_bar(cx)),
            ),
        };
        let list_view = self.view == LIST_VIEW && !airdrop;
        let body = match self.view {
            _ if airdrop => self.airdrop_body(cx),
            ICON_VIEW => self.icon_body(&palette, window, cx),
            COLUMN_VIEW => self.column_body(&palette, window, cx),
            GALLERY_VIEW => self.gallery_body(&palette, window, cx),
            _ => self.list_body(&palette, cx),
        };
        // The rows only: a menu whose element also spans the path bar swallows the crumbs' own.
        let body = menus::backdrop("ng.finder.background", cx.entity().downgrade(), body)
            .into_any_element();
        let headers = list_view.then(|| self.header_row(&palette, cx));
        let save_sheet = self
            .save_sheet
            .as_deref()
            .map(|name| self.save_sheet(name, cx));
        if !self.split_dragging {
            self.pump(window, cx);
            self.sync_quick_look(window, cx);
        }
        if let Some((began, from, to)) = self.split_anim {
            let t = (began.elapsed().as_secs_f32() / SPLIT_SECS).min(1.);
            let eased = 1. - (1. - t).powi(3);
            self.peer_frac = from + (to - from) * eased;
            if t >= 1. {
                self.split_anim = None;
            } else {
                window.request_animation_frame();
            }
        }
        let viewport = window.viewport_size();
        let peer = self.peer.clone();
        let tab_drop = self.tab_drop_zone(f32::from(metrics.top), cx);
        let left_active = active.is_none();
        let split_inner = f32::from(viewport.width - metrics.left - metrics.right);
        let peer_w = if peer.is_some() {
            (split_inner * self.peer_frac).round().max(0.)
        } else {
            0.
        };
        let left_w = (split_inner - peer_w).max(0.);
        let strip = self.tab_strip_shown().then(|| {
            (
                list_view,
                self.tab_strip(left_w, left_active, cx),
            )
        });
        let left_drop_ring = self.pane_drop_hover.then(|| {
            div()
                .absolute()
                .top(metrics.top)
                .bottom_0()
                .left(if list_view { metrics.left } else { px(0.) })
                .right_0()
                .border_2()
                .border_color(tokens::system_color(tokens::SystemColor::ControlAccent).opacity(0.65))
                .rounded(px(8.))
        });
        let strip_top = metrics.top - px(crate::chrome::pane_tabs::STRIP_H);
        // One toolbar edge across both panes: AppKit gives its pocket to one
        // scroll view, so two would meet in a hard line at the divider. It
        // comes first so the panes' headers and tabs stay above it.
        // Only when both sides' lists start at the same height: a side
        // without column headers (icons, columns) would sit under the other's
        // header band, so then each side gets its own edge, meeting at the
        // divider line.
        let shared_band = peer.as_ref().map(|peer| {
            let header = if list_view { HEADER_H } else { 0. };
            let peer_list = {
                let peer = peer.read(cx);
                peer.view == LIST_VIEW && !peer.airdrop_shown()
            };
            let peer_header = if peer_list { HEADER_H } else { 0. };
            // AppKit sizes the edge to the toolbar plus this; the tab strip
            // under the toolbar belongs to the band too, or the band ends at it.
            let scope = self.scope_h();
            let strip = self.tab_strip_h();
            let owner = cx.entity_id().as_u64();
            let edge = |owner: u64, header: f32| {
                band_edge(owner, metrics.top + px(scope + header), px(strip + scope + header), px(0.), false)
            };
            let start = if list_view { px(0.) } else { metrics.left };
            let end = viewport.width - metrics.right;
            if header == peer_header {
                return div().absolute().top_0().left(start).w(end - start).h(viewport.height).child(edge(owner, header));
            }
            let divider = metrics.left + px(left_w);
            div()
                .absolute()
                .top_0()
                .left_0()
                .size_full()
                .child(div().absolute().top_0().left(start).w(divider - start).h(viewport.height).child(edge(owner, header)))
                .child(
                    div()
                        .absolute()
                        .top_0()
                        .left(divider)
                        .w(end - divider)
                        .h(viewport.height)
                        .child(edge(owner + (1 << 40), peer_header)),
                )
        });
        // One hairline under both sides' tabs, unbroken at the divider.
        let shared_rule = (peer.is_some()
            && matches!(self.view, LIST_VIEW | COLUMN_VIEW)
            && !self.airdrop_shown())
        .then(|| {
            div()
                .absolute()
                .top(metrics.top)
                .left(metrics.left)
                .w(viewport.width - metrics.left - metrics.right)
                .h(px(0.5))
                .child(native_rule("ng.finder.split.rule"))
        });
        let strip_left = metrics.left;
        let list = self.list_column(body, headers, path_bar, &palette, metrics, cx);
        let root = native_root(
            div()
                .size_full()
                .relative()
                .font_family(family)
                .text_size(tokens::system_font_size())
                .on_modifiers_changed(cx.listener(|_, _, _, cx| cx.notify()))
                .on_mouse_move(cx.listener(|this, event: &gpui::MouseMoveEvent, window, _| {
                    this.peek_sidebar(event.position, window);
                }))
                .flex()
                .flex_col()
                .pr(metrics.right)
                .pb(metrics.bottom)
                .children(shared_band)
                .child(
                    div()
                        .size_full()
                        .flex()
                        .flex_col()
                        .child(
                            div()
                                .flex_1()
                                .flex()
                                .when(self.view != ICON_VIEW, |row| row.overflow_hidden())
                                .when(!list_view, |row| row.pl(metrics.left))
                                .child(
                                    // Keep the left pane's focus and input handlers beside `peer`,
                                    // never wrapping it: events in the right pane must not bubble
                                    // into the left one.
                                    div()
                                        .track_focus(&self.focus)
                                        .key_context(LIST_CONTEXT)
                                        .on_action(cx.listener(Self::select_all))
                                        .on_action(cx.listener(Self::copy_names))
                                        .on_action(cx.listener(Self::back))
                                        .on_action(cx.listener(Self::forward))
                                        .on_action(cx.listener(|this, _: &ZoomIn, _, cx| {
                                            this.zoom(true, cx)
                                        }))
                                        .on_action(cx.listener(|this, _: &ZoomOut, _, cx| {
                                            this.zoom(false, cx)
                                        }))
                                        .map(|element| self.menu_bar_actions(element, cx))
                                        .map(|element| self.wire_undo_redo(element, cx))
                                        .on_key_down(cx.listener(Self::on_key))
                                        .capture_any_mouse_down(cx.listener(
                                            |this, event: &gpui::MouseDownEvent, _, _| {
                                                this.pressed_at = event.position;
                                            },
                                        ))
                                        .on_drag_move(cx.listener(Self::hand_off_drag::<RowDrag>))
                                        .on_drag_move(cx.listener(Self::hand_off_drag::<TileDrag>))
                                        .on_drop(cx.listener(Self::drag_dropped::<RowDrag>))
                                        .on_drop(cx.listener(Self::drag_dropped::<TileDrag>))
                                        .on_drop(cx.listener(Self::files_dropped))
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(|this, _, window, cx| {
                                                // The sidebar is an NSView; bare keys only reach on_key from GPUI's.
                                                native_gpui::focus_gpui(window);
                                                this.activate_pane(window, cx);
                                            }),
                                        )
                                        .flex_1()
                                        .h_full()
                                        .flex()
                                        .flex_col()
                                        // Split, the left pane ends at the divider.
                                        .when(peer.is_some(), |pane| pane.overflow_hidden())
                                        .relative()
                                        .child(div().flex_1().flex().child(list))
                                        .children(left_drop_ring)
                                        .children(strip.map(|(under_sidebar, strip)| {
                                            div()
                                                .absolute()
                                                .top(strip_top)
                                                .left(if under_sidebar { strip_left } else { px(0.) })
                                                .child(strip)
                                        }))
                                        .children(tab_drop)
                                        .children(save_sheet),
                                )
                                .children(peer.map(|peer| {
                                    let host = cx.entity();
                                    div()
                                        .id("ng.finder.pane")
                                        // Exact integer pixel width matching left_w and render_pane.
                                        .w(px(peer_w))
                                        .h_full()
                                        .overflow_hidden()
                                        .flex()
                                        .child(canvas(
                                            |_, _, _| (),
                                            move |_, _, window, _| {
                                                let moved = host.clone();
                                                window.on_mouse_event(
                                                    move |event: &MouseMoveEvent, phase, _, cx| {
                                                        if phase == DispatchPhase::Capture {
                                                            moved.update(cx, |demo, cx| {
                                                                if demo.split_dragging {
                                                                    demo.on_split_drag(
                                                                        f32::from(event.position.x),
                                                                        cx,
                                                                    );
                                                                }
                                                            });
                                                        }
                                                    },
                                                );
                                                window.on_mouse_event(
                                                    move |_: &MouseUpEvent, phase, _, cx| {
                                                        if phase == DispatchPhase::Capture {
                                                            host.update(cx, |demo, cx| {
                                                                if demo.split_dragging {
                                                                    demo.end_split_drag(cx);
                                                                }
                                                            });
                                                        }
                                                    },
                                                );
                                            },
                                        ))
                                        .child(self.split_divider(metrics.top, cx))
                                        .child(div().flex_1().h_full().child(peer))
                                })),
                        ),
                )
                .children(shared_rule)
                .children(
                    drive_upload_bar
                        .into_iter()
                        .chain(shared_path_bar)
                        .chain(pathname_bar)
                        .chain(status_bar)
                        .map(|bar| div().flex_none().pl(bar_inset).child(bar)),
                ),
        )
        .hide_traffic_lights();
        trace_frame(self, began);
        root.into_any_element()
    }
}

fn trace_frame(demo: &FinderDemo, began: Instant) {
    static ON: OnceLock<bool> = OnceLock::new();
    if !ON.get_or_init(|| env::var("NG_FRAME_TRACE").is_ok()) {
        return;
    }
    eprintln!(
        "frame {} build {:.2}ms rows {} selected {} folders {}",
        demo.frames,
        began.elapsed().as_secs_f64() * 1000.,
        demo.folder().map_or(0, |folder| folder.rows.len()),
        demo.selected.len(),
        demo.folders.len(),
    );
}

impl FinderDemo {
    fn sync_window_min(&mut self) {
        let width = f32::from(self.metrics().left)
            + LIST_MIN_W
            + if self.preview_shown() {
                self.preview_w
            } else {
                0.
            };
        if (width - self.window_min_w).abs() < 0.5 {
            return;
        }
        let Some(host) = &self.host else {
            return;
        };
        self.window_min_w = width;
        let height = host.contentMinSize().height;
        host.setContentMinSize(NSSize {
            width: f64::from(width),
            height,
        });
    }

    fn scroll_bars(&self, pane_id: usize) -> Option<NativeScrollBars> {
        let bars = native_scroll_bars(("ng.finder.scroll_bars", pane_id));
        match self.view {
            LIST_VIEW => Some(
                bars.vertical(&self.scroll.0.borrow().base_handle)
                    .horizontal(&self.hscroll),
            ),
            ICON_VIEW => Some(
                bars.vertical(&self.icons.scroll)
                    .horizontal(&self.icons.scroll),
            ),
            _ => None,
        }
    }

    pub(crate) fn soft_edge(&self) -> bool {
        cfg!(feature = "private-api")
            && matches!(self.view, ICON_VIEW | COLUMN_VIEW)
            && !self.airdrop_shown()
    }

    pub(crate) fn scope_h(&self) -> f32 {
        if self.in_search() {
            self.search_bars_h()
        } else {
            0.
        }
    }

    pub(crate) fn under_bars(&self) -> Pixels {
        if !self.soft_edge() {
            return px(0.);
        }
        self.metrics().top + px(self.scope_h())
    }

    fn list_column(
        &self,
        rows: AnyElement,
        headers: Option<AnyElement>,
        path_bar: Option<AnyElement>,
        palette: &Palette,
        metrics: SidebarMetrics,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let scope_h = self.scope_h();
        let search_bars = (scope_h > 0.).then(|| (self.scope_bar(cx), self.criteria_bar(cx)));
        let above = metrics.top;
        let top = above + px(scope_h);
        let bar = if path_bar.is_some() { PATH_H } else { 0. };
        let banded = headers.is_some();
        let header_h = px(if banded { HEADER_H } else { 0. });
        let toolbar_ruled = matches!(self.view, LIST_VIEW | COLUMN_VIEW) && !self.airdrop_shown();
        let header_ruled = banded && scope_h > 0.;
        let ruled = header_ruled || (toolbar_ruled && !banded && scope_h == 0.);
        let width = metrics.left + px(self.list_room.max(self.list_content_w()));
        let sideways = self.bands.sideways.shown().x;
        let scroll_sideways = |scroller: Stateful<Div>, band: Div, lock_axis: bool, cx: &mut Context<Self>| {
            let scroller = scroller
                .overflow_x_scroll()
                .track_scroll(&self.hscroll)
                .on_scroll_wheel(cx.listener(|this, event: &gpui::ScrollWheelEvent, window, cx| {
                    // Support Shift+wheel on mice/drivers that don't swap delta Y into X.
                    let delta = event.delta.pixel_delta(window.line_height());
                    if event.modifiers.shift && delta.x == px(0.) && delta.y != px(0.) {
                        let max = this.hscroll.max_offset().x;
                        if max > px(0.) {
                            let offset = this.hscroll.offset();
                            let next = (offset.x + delta.y).clamp(-max, px(0.));
                            this.hscroll.set_offset(gpui::point(next, offset.y));
                            cx.notify();
                        }
                    }
                    this.bands.sideways.wheel_from(event, &this.hscroll);
                    cx.notify();
                }));
            let scroller = if lock_axis {
                axis_locked(scroller)
            } else {
                scroller
            };
            scroller.child(
                band.h_full()
                    .w(width)
                    .min_w(relative(1.))
                    .relative()
                    .left(sideways)
                    .pl(metrics.left),
            )
        };
        let pane_id = cx.entity_id().as_u64() as usize;
        let icons = self.view == ICON_VIEW;
        let soft = self.soft_edge();
        let surface = div()
            .absolute()
            .left_0()
            .right(if icons { -metrics.right } else { px(0.) })
            .bottom(px(bar))
            .top(if banded || soft { px(0.) } else { top })
            .flex()
            .flex_col()
            .overflow_hidden()
            .when(!banded && !icons && !soft && toolbar_rule(), |column| {
                column.border_t_1().border_color(palette.separator)
            })
            .child(if banded {
                scroll_sideways(
                    div().id(("ng.finder.hscroll", pane_id)).size_full(),
                    div().flex().flex_col().child(rows),
                    true,
                    cx,
                )
                .into_any_element()
            } else {
                rows
            });
        div()
            .flex_1()
            .relative()
            .when(!icons, |column| column.overflow_hidden())
            .child(surface)
            // The pane shows the icons beneath its glass, but a GPUI drag would still hit-test them.
            .when(icons, |column| {
                column.child(
                    div()
                        .absolute()
                        .top_0()
                        .bottom_0()
                        .right(-metrics.right)
                        .w(metrics.right)
                        .occlude(),
                )
            })
            // A Layer::Above view blurs only what is painted before it: the rows and the header.
            // Split, one edge spans both panes from the window's root instead.
            .when((banded || soft || scope_h > 0.) && !self.split_shown(), |column| {
                let scrolled = if soft && icons {
                    -self.icons.scroll.offset().y
                } else {
                    px(0.)
                };
                column.child(band_edge(
                    cx.entity_id().as_u64(),
                    top + header_h,
                    px(scope_h + self.tab_strip_h()) + header_h,
                    scrolled,
                    ruled,
                ))
            })
            // Split, one rule spans both panes from the window's root instead.
            .when(toolbar_ruled && !self.split_shown(), |column| {
                column.child(
                    div()
                        .absolute()
                        .top(above)
                        .left(if banded { metrics.left } else { px(0.) })
                        .right_0()
                        .h(px(0.5))
                        .child(native_rule(("ng.finder.toolbar.rule", pane_id))),
                )
            })
            .when(header_ruled, |column| {
                column.child(
                    div()
                        .absolute()
                        .top(top + header_h)
                        .left(metrics.left)
                        .right_0()
                        .h(px(0.5))
                        .child(native_rule(("ng.finder.header.rule", pane_id))),
                )
            })
            .children(search_bars.map(|(scope, criteria)| {
                div()
                    .absolute()
                    .top(above)
                    .left_0()
                    .right_0()
                    .h(px(scope_h))
                    .when(banded, |bars| bars.pl(metrics.left))
                    .flex()
                    .flex_col()
                    .child(scope)
                    .children(criteria)
            }))
            .children(path_bar.map(|bar| {
                div()
                    .absolute()
                    .bottom_0()
                    .left_0()
                    .right_0()
                    .when(banded, |bar_row| bar_row.pl(metrics.left))
                    .child(bar)
            }))
            .children(headers.map(|headers| {
                scroll_sideways(
                    div()
                        .id(("ng.finder.hscroll.header", pane_id))
                        .absolute()
                        .top(top)
                        .left_0()
                        .right_0()
                        .h(px(HEADER_H)),
                    div().child(headers),
                    false,
                    cx,
                )
            }))
            .children(self.scroll_bars(pane_id).map(|bars| {
                div()
                    .absolute()
                    .top(top + header_h)
                    .bottom(px(bar))
                    .left(if banded { metrics.left } else { px(0.) })
                    .right_0()
                    .child(bars)
            }))
            .children(
                (self.view == LIST_VIEW)
                    .then(|| self.type_filter_pill(palette, bar + LIST_FOOT_GAP))
                    .flatten(),
            )
            .into_any_element()
    }

    /// Draggable edge between the panes: direct mouse capture (zero drag-ghost
    /// or drop-zone hit-testing overhead) so resizing tracks the cursor at 120Hz.
    fn split_divider(&self, top: Pixels, cx: &mut Context<Self>) -> impl IntoElement {
        // One clear line parts the two sides, from their tabs down to the
        // bars at the bottom; the whole strip around it drags the split.
        let strip_top = top - px(crate::chrome::pane_tabs::STRIP_H);
        div()
            .id("ng.finder.split.divider")
            .relative()
            .w(px(SPLIT_HIT))
            .h_full()
            .pt(top)
            .flex_none()
            .cursor_ew_resize()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    cx.stop_propagation();
                    this.split_anim = None;
                    this.split_dragging = true;
                    cx.notify();
                    if let Some(peer) = this.peer.clone() {
                        peer.update(cx, |_, cx| cx.notify());
                    }
                }),
            )
            .child(
                div()
                    .absolute()
                    .top(strip_top)
                    .bottom_0()
                    .left(px((SPLIT_HIT - SPLIT_LINE) / 2.))
                    .w(px(SPLIT_LINE))
                    .child(
                        native_rule("ng.finder.split.line")
                            .tint(tokens::system_color(tokens::SystemColor::Label).opacity(0.2)),
                    ),
            )
    }

    pub(crate) fn is_split_dragging(&self, cx: &App) -> bool {
        if self.in_pane {
            self.above
                .as_ref()
                .and_then(WeakEntity::upgrade)
                .is_some_and(|host| host.read(cx).split_dragging)
        } else {
            self.split_dragging
        }
    }

    fn on_split_drag(&mut self, pos_x: f32, cx: &mut Context<Self>) {
        let metrics = self.sidebar_metrics();
        let right = f32::from(self.viewport.width - metrics.right);
        let inner = right - f32::from(metrics.left);
        if inner <= 1. {
            return;
        }
        let px_right = (right - pos_x).round();
        let frac = (px_right / inner).clamp(0.2, 0.8);
        let prev_w = (inner * self.peer_frac).round();
        let next_w = (inner * frac).round();
        if prev_w != next_w {
            self.peer_frac = frac;
            cx.notify();
            // Notify the right pane on the exact same frame so both sides stay locked to the divider.
            if let Some(peer) = self.peer.clone() {
                peer.update(cx, |_, cx| cx.notify());
            }
        }
    }

    fn end_split_drag(&mut self, cx: &mut Context<Self>) {
        self.split_dragging = false;
        crate::keep::touch(cx);
        cx.notify();
        if let Some(peer) = self.peer.clone() {
            peer.update(cx, |_, cx| cx.notify());
        }
    }

    /// The split window's second list: same rows and chrome pieces, but no
    /// sidebar, no `native_root` wrapper and no window-level bookkeeping.
    fn render_pane(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        crate::latency::drawn(window, self.folders.get(self.here()).map_or(0, |folder| folder.rows.len()));
        self.scale = window.scale_factor();
        self.viewport = window.viewport_size();
        self.list_focused = self.focus.is_focused(window) && window.is_window_active();
        let mut dragging_split = false;
        if let Some(host) = self.above.as_ref().and_then(WeakEntity::upgrade) {
            let host = host.read(cx);
            dragging_split = host.split_dragging;
            let metrics = host.sidebar_metrics();
            let inner = f32::from(self.viewport.width - metrics.left - metrics.right);
            self.list_room = ((inner * host.split_target()).round() - SPLIT_HIT).max(0.);
            self.pane_room.set(self.list_room);
            self.pane_top.set(metrics.top);
        }
        self.pane_h = f32::from(self.viewport.height) - RESIZE_EDGE;
        self.fit_name_column();
        if !dragging_split {
            self.sync_stats(cx);
            crate::drive_sync::watch_path(std::path::Path::new(self.here()));
            if crate::drive_sync::is_active() {
                window.request_animation_frame();
            }
        }
        self.shown_hero.set(None);
        self.spring_tick(window, cx);
        if self.bands.tick() {
            window.request_animation_frame();
        }
        if let Some((_, _, started)) = self.list_zoom {
            if started.elapsed().as_secs_f32() >= LIST_ZOOM_SECS {
                self.list_zoom = None;
            } else {
                window.request_animation_frame();
            }
        }
        if self.focus.is_focused(window) {
            let rev = self.selected.rev();
            if self.services_for != rev {
                self.services_for = rev;
                let files = self
                    .selected
                    .snapshot()
                    .iter()
                    .map(|key| key.to_string().into())
                    .collect();
                native_gpui::services_selection(window, files);
            }
            if window.is_window_active() {
                menus::remember(self, cx);
            }
        }
        // This side is the one in use: focused, or the side used last.
        if self.is_active_pane(window, cx) && window.is_window_active() {
            crate::shared_selection::report(self.here(), self.selected.rev(), || self.paths());
        }
        if !dragging_split {
            self.pump(window, cx);
            self.sync_quick_look(window, cx);
            self.sync_preview_window(window, cx);
        }

        // The pane sits under the window's toolbar like the left one; the
        // sidebar and bottom bars belong to the window, not to it.
        let metrics = self.metrics();
        let palette = Palette::new(self.list_focused);
        let family = tokens::text_font_family(cx).unwrap_or_else(tokens::system_font_family);
        let airdrop = self.airdrop_shown();
        crate::icons::start_wanted(&cx.entity(), cx);
        let list_view = self.view == LIST_VIEW && !airdrop;
        let body = match self.view {
            _ if airdrop => self.airdrop_body(cx),
            ICON_VIEW => self.icon_body(&palette, window, cx),
            COLUMN_VIEW => self.column_body(&palette, window, cx),
            GALLERY_VIEW => self.gallery_body(&palette, window, cx),
            _ => self.list_body(&palette, cx),
        };
        let body = menus::backdrop("ng.finder.pane.background", cx.entity().downgrade(), body)
            .into_any_element();
        let headers = list_view.then(|| self.header_row(&palette, cx));
        let save_sheet = self
            .save_sheet
            .as_deref()
            .map(|name| self.save_sheet(name, cx));
        let strip_top = self.pane_top.get();
        let right_active = self.is_active_pane(window, cx);
        let strip = self.tab_strip(self.pane_room.get(), right_active, cx);
        let tab_drop = self.tab_drop_zone(f32::from(metrics.top), cx);
        let right_drop_ring = self.pane_drop_hover.then(|| {
            div()
                .absolute()
                .top(metrics.top)
                .bottom_0()
                .left_0()
                .right_0()
                .border_2()
                .border_color(tokens::system_color(tokens::SystemColor::ControlAccent).opacity(0.65))
                .rounded(px(8.))
        });
        div()
            .size_full()
            .relative()
            .font_family(family)
            .text_size(tokens::system_font_size())
            .on_modifiers_changed(cx.listener(|_, _, _, cx| cx.notify()))
            .flex()
            .flex_col()
            .child(
                div()
                    .track_focus(&self.focus)
                    .key_context(LIST_CONTEXT)
                    .on_action(cx.listener(Self::select_all))
                    .on_action(cx.listener(Self::copy_names))
                    .on_action(cx.listener(Self::back))
                    .on_action(cx.listener(Self::forward))
                    .on_action(cx.listener(|this, _: &ZoomIn, _, cx| this.zoom(true, cx)))
                    .on_action(cx.listener(|this, _: &ZoomOut, _, cx| this.zoom(false, cx)))
                    .map(|element| self.menu_bar_actions(element, cx))
                    .map(|element| self.wire_undo_redo(element, cx))
                    .on_key_down(cx.listener(Self::on_key))
                    .capture_any_mouse_down(cx.listener(
                        |this, event: &gpui::MouseDownEvent, _, _| {
                            this.pressed_at = event.position;
                        },
                    ))
                    .on_drag_move(cx.listener(Self::hand_off_drag::<RowDrag>))
                    .on_drag_move(cx.listener(Self::hand_off_drag::<TileDrag>))
                    .on_drop(cx.listener(Self::drag_dropped::<RowDrag>))
                    .on_drop(cx.listener(Self::drag_dropped::<TileDrag>))
                    .on_drop(cx.listener(Self::files_dropped))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, window, cx| {
                            native_gpui::focus_gpui(window);
                            // The window's own handler would take the focus back.
                            cx.stop_propagation();
                            this.activate_pane(window, cx);
                        }),
                    )
                    .size_full()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .flex_1()
                            .flex()
                            .flex_col()
                            .child(
                                div()
                                    .flex_1()
                                    .flex()
                                    .when(self.view != ICON_VIEW, |row| row.overflow_hidden())
                                    .child(
                                        self.list_column(
                                            body, headers, None, &palette, metrics, cx,
                                        ),
                                    ),
                            ),
                    )
                    .children(right_drop_ring)
                    .children(save_sheet),
            )
            .child(div().absolute().top(strip_top).left_0().child(strip))
            .children(tab_drop)
            .into_any_element()
    }
}
