use std::sync::{Arc, LazyLock, Weak};
use std::time::Instant;

use gpui::{
    AnyElement, ClickEvent, DispatchPhase, ExternalPaths, FontWeight, Hsla, Modifiers, MouseButton,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels, Point, ScrollStrategy, SharedString,
    UniformListScrollHandle, Window, WindowTextSystem, canvas, div, prelude::*, px,
    transparent_black, uniform_list,
};
use native_gpui::native_scroll_bars;
use native_gpui::tokens::{self, SystemColor, system_color};

use crate::app::FinderDemo;
use crate::art::{art_at, item_art, marked};
use crate::data::{Line, Row, is_volume_root, split_key};
use crate::dragdrop::{Lit, RowDrag, RowGhost, drop_lands, flashed};
use crate::elastic::{shifted, stretching};
use crate::fit;
use crate::locations::{COMPUTER, place};
use crate::menus::rows_menu;
use crate::palette::Palette;
use crate::prefs;
use crate::tags::{column_tag_dots, row_tags};
use crate::ui::{axis_locked, click_kind, menu_ring, rename_field};
use crate::views::list::line_h;
use crate::views::{chevron, folder_drop, run_pill};

const ROW_PAD: f32 = 6.;
const COL_W: f32 = 164.;
const FIT_MAX: f32 = 500.;
const FIT_NOW: usize = 1024;
const PREVIEW_W: f32 = 239.;
const PREVIEW_INSET: f32 = 10.;
const ICON_X: f32 = 13.;
pub(crate) const ICON: f32 = 18.;
const LABEL_X: f32 = 35.5;
const CHEVRON_TRAIL: f32 = 14.5;
const CHEVRON: f32 = 6.5;
const TRAIL: f32 = CHEVRON_TRAIL - (CHEVRON - 3.5) / 2.;
const DOTS_RIGHT: f32 = 19.5;
const DOTS_GAP: f32 = 4.;
const PILL_INSET: f32 = 7.25;
const PILL_RADIUS: f32 = 7.;
const TOP_GAP: f32 = 6.;
const GRIP_W: f32 = 7.;
const REVEAL_SECS: f32 = 0.2;
const COL_MIN: f32 = 100.;
const BROWSER_FIT: f32 = 77.;
const WIDTHS_HELD: usize = 256;

const AREA_ALPHA: f32 = 0.3;
const AREA_EDGE: f32 = 2.;

pub(crate) const OPTIONS: &str = "ColumnViewOptions";
const AUTOSIZE: &str = "_FXEnableColumnAutoSizing";

static STANDARD_W: LazyLock<f32> = LazyLock::new(|| {
    prefs::view_option(OPTIONS, "ColumnWidth").map_or(COL_W, |width| width as f32)
});

#[derive(Clone, Copy, PartialEq)]
pub(crate) struct ColumnLook {
    pub(crate) text: f32,
    pub(crate) icons: bool,
    pub(crate) fit: bool,
}

impl ColumnLook {
    pub(crate) fn load() -> Self {
        Self {
            text: prefs::view_option(OPTIONS, "FontSize")
                .map_or(f32::from(tokens::system_font_size()), |size| size as f32),
            icons: prefs::view_option_on(OPTIONS, "ColumnShowIcons").unwrap_or(true),
            fit: prefs::setting_on(AUTOSIZE, true),
        }
    }

    fn row_h(self) -> f32 {
        let icon = if self.icons { ICON } else { 0. };
        icon.max(line_h(self.text)) + ROW_PAD
    }
}

pub(crate) struct ColumnFit {
    lines: Weak<Vec<Line>>,
    look: ColumnLook,
    width: f32,
}

#[derive(Clone)]
pub(crate) struct Rung {
    pub(crate) folder: &'static str,
    pub(crate) selected: Option<SharedString>,
}

impl FinderDemo {
    pub(crate) fn walk_chain(&self) -> (Vec<Rung>, Option<Line>) {
        let root = || {
            (
                vec![Rung {
                    folder: self.here(),
                    selected: None,
                }],
                None,
            )
        };
        let Some((cursor, holder, row)) = self.cursor.clone().and_then(|cursor| {
            let holder = self.column_holder(&cursor)?;
            let row = self.column_row(holder, &cursor)?;
            Some((cursor, holder, row))
        }) else {
            return root();
        };

        let mut up = vec![holder];
        while let Some(parent) = self.column_parent(up[up.len() - 1]) {
            if up.len() > self.folders.len() {
                return root();
            }
            up.push(parent);
        }
        up.reverse();

        let mut chain: Vec<Rung> = up
            .iter()
            .enumerate()
            .map(|(index, &folder)| Rung {
                folder,
                selected: match up.get(index + 1) {
                    Some(next) => self.folders.get(folder).and_then(|listing| {
                        listing
                            .rows
                            .iter()
                            .find(|row| {
                                row.opens == Some(*next) || row.package && *row.path == **next
                            })
                            .map(|row| row.path.clone())
                    }),
                    None => Some(cursor.clone()),
                },
            })
            .collect();
        match row
            .opens
            .filter(|_| self.selected.len() <= 1 && row.readable)
        {
            Some(into) => {
                chain.push(Rung {
                    folder: into,
                    selected: None,
                });
                (chain, None)
            }
            None => (
                chain,
                Some(Line {
                    key: cursor,
                    row,
                    depth: 0,
                }),
            ),
        }
    }

    pub(crate) fn column_seed(&mut self) {
        let here = self.here();
        let Some(parent) = self.column_parent(here) else {
            return;
        };
        self.column_pick(parent, |line| line.row.opens == Some(here));
    }

    pub(crate) fn column_holder(&self, key: &str) -> Option<&'static str> {
        let above = match place(key) {
            Some((_, above)) => above,
            None if is_volume_root(key) => Some(COMPUTER),
            None => None,
        };
        above
            .filter(|_| self.columns_from_computer)
            .or_else(|| split_key(key).map(|(holder, _)| holder))
    }

    pub(crate) fn column_row(&self, holder: &'static str, key: &str) -> Option<Arc<Row>> {
        let folder = self.folders.get(holder)?;
        folder.rows.iter().find(|row| *row.path == *key).cloned()
    }

    fn column_parent(&self, folder: &'static str) -> Option<&'static str> {
        let parent = self.folders.get(folder)?.parent?;
        (parent != COMPUTER || self.columns_from_computer).then_some(parent)
    }

    fn column_pick(&mut self, folder: &'static str, hit: impl Fn(&Line) -> bool) -> bool {
        let listing = self.column_listing(folder);
        let Some(line) = listing.iter().find(|line| hit(line)).cloned() else {
            return false;
        };
        self.pick_in(&listing, &line, false, false);
        true
    }

    fn browser_column(
        &self,
        index: usize,
        rung: &Rung,
        emphasized: bool,
        palette: &Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let folder = rung.folder;
        crate::drive_sync::watch_path(std::path::Path::new(folder));
        let rows = self.column_listing(folder);
        let previews = self.previews.column;
        let scale = self.scale;
        let look = self.column_look;
        let row_h = look.row_h();
        let handle = self.column_scrolls[index].clone();
        let this = cx.entity().downgrade();
        let hit_scroll = handle.clone();
        let stretch = self.bands.columns[index].shown().y;
        let inset = self.under_bars() + px(TOP_GAP);
        let hit = move |demo: &FinderDemo, at: Point<Pixels>| {
            let top = f32::from(hit_scroll.0.borrow().base_handle.offset().y + stretch + inset);
            let row = (f32::from(at.y) - top) / row_h;
            if row < 0. {
                return None;
            }
            demo.column_listing(folder).get(row as usize).cloned()
        };
        let renaming = self.renaming.clone();
        let typed_ahead = self.typed_ahead.clone();
        let rename_draft = self.rename_draft.clone();
        let resting = self.drop_row().cloned();
        let springing = self.spring_flash().cloned();
        let cursor = self.cursor.clone();
        let menu_row = self.menu_row.clone();
        let ql_icon = self.ql_icon.clone();
        let drive_feedback = self
            .drive_feedback
            .as_ref()
            .map(|(k, kind, _)| (k.clone(), *kind));
        let chosen = self.selected.snapshot();
        let alone = rung.selected.clone();
        let label = palette.label;
        let (dim, selection_dim) = (palette.dim(false), palette.dim(true));
        let (highlight, highlight_text) = (palette.selection, palette.selection_text);
        let (fill, selection_text) = if emphasized {
            (palette.selection, palette.selection_text)
        } else {
            (
                system_color(SystemColor::UnemphasizedSelectedContentBackground),
                palette.label,
            )
        };

        let pane_id = cx.entity_id().as_u64();
        let col_key = (((pane_id & 0xFFFF_FFFF) << 24) | ((index as u64) & 0x00FF_FFFF)) as usize;
        // `uniform_list` measures its items with no width of its own.
        let content_w = self.column_width(folder) - GRIP_W;
        // The count and the rows it indexes come from one read: a second read can be shorter.
        let list = uniform_list(
            ("ng.finder.column.rows", col_key),
            rows.len(),
            move |range, _, _| {
                let picked = |row: usize| match rows.get(row) {
                    Some(line) if emphasized => chosen.contains(&line.key),
                    Some(line) => alone.as_ref() == Some(&line.key),
                    None => false,
                };
                range
                    .map(|row| {
                        let line = &rows[row];
                        let is_selected = picked(row);
                        let dropping = resting.as_ref() == Some(&line.key);
                        let drop_fill = if springing.as_ref() == Some(&line.key) {
                            flashed(highlight)
                        } else {
                            highlight
                        };
                        let joins_above = !dropping && row > 0 && picked(row - 1);
                        let joins_below = !dropping && picked(row + 1);
                        let aimed = menu_row.as_ref().is_some_and(|aim| {
                            *aim == line.key || (is_selected && chosen.contains(aim))
                        });
                        let lit = dropping || (is_selected && emphasized);
                        let this = this.clone();
                        let clicked = line.clone();
                        let dots = column_tag_dots(&row_tags(&line.key));
                        let name = div()
                            .when(look.icons, |name| name.ml(px(LABEL_X - ICON_X - ICON)))
                            .when_some(dots.as_ref(), |name, (dots_w, _)| {
                                name.mr(px(dots_w + DOTS_GAP + DOTS_RIGHT - TRAIL))
                            })
                            .flex_1()
                            .overflow_hidden();
                        let row_key = (((col_key as u64) << 20) ^ (row as u64)) as usize;
                        let cell = div()
                            .id(("ng.finder.column.row", row_key))
                            .font_family(tokens::system_font_family())
                            .text_size(px(look.text))
                            .w(px(content_w))
                            .h(px(row_h))
                            .relative()
                            .flex()
                            .items_center()
                            .pl(px(ICON_X))
                            .pr(px(TRAIL))
                            .text_color(match (dropping, is_selected) {
                                (true, _) => highlight_text,
                                (false, true) => selection_text,
                                (false, false) => label,
                            })
                            .when(is_selected || dropping, |cell| {
                                cell.child(run_pill(
                                    if dropping { drop_fill } else { fill },
                                    PILL_INSET,
                                    PILL_RADIUS,
                                    (joins_above, joins_below),
                                ))
                            })
                            .when(aimed, |cell| {
                                let over = is_selected && emphasized;
                                cell.child(menu_ring(
                                    if over { selection_text } else { highlight },
                                    (PILL_INSET, 0.),
                                    PILL_RADIUS,
                                    (joins_above, joins_below),
                                    over,
                                ))
                            })
                            .when(look.icons, |cell| {
                                cell.child(art_at(
                                    marked(
                                        &line.row,
                                        ICON,
                                        item_art(&line.row, ICON, scale, previews),
                                    ),
                                    ICON,
                                    (cursor.as_ref() == Some(&line.key)).then(|| ql_icon.clone()),
                                ))
                            })
                            .child(if renaming.as_ref() == Some(&line.key) {
                                name.child(rename_field(
                                    line,
                                    row,
                                    typed_ahead.as_deref(),
                                    rename_draft.as_ref(),
                                    this.clone(),
                                ))
                            } else {
                                name.text_ellipsis_middle()
                                    .whitespace_nowrap()
                                    .when(line.row.hidden, |name| {
                                        name.text_color(if lit { selection_dim } else { dim })
                                    })
                                    .child(line.row.display.clone())
                            })
                            .children(dots.map(|(_, dots)| {
                                div()
                                    .absolute()
                                    .right(px(DOTS_RIGHT))
                                    .top_0()
                                    .bottom_0()
                                    .flex()
                                    .items_center()
                                    .child(dots)
                            }))
                            .map(|cell| {
                                if let Some(upload) = crate::drive_sync::file_state_for(&line.key) {
                                    cell.child(
                                        div()
                                            .flex_none()
                                            .ml(px(4.))
                                            .child(crate::chrome::drive_banner::inline_upload_badge(
                                                &upload, lit, false,
                                            )),
                                    )
                                } else if line.row.opens.is_none()
                                    && renaming.as_ref() != Some(&line.key)
                                    && (is_selected
                                        || drive_feedback
                                            .as_ref()
                                            .is_some_and(|(k, _)| k == &line.key))
                                    && crate::drive::has_row_actions(std::path::Path::new(line.key.as_ref()))
                                {
                                    let fb = drive_feedback
                                        .as_ref()
                                        .and_then(|(k, kind)| (k == &line.key).then_some(*kind));
                                    cell.child(
                                        div()
                                            .flex_none()
                                            .ml(px(4.))
                                            .child(
                                                crate::chrome::drive_banner::drive_column_quick_action(
                                                    pane_id,
                                                    row,
                                                    line.key.clone(),
                                                    lit,
                                                    fb,
                                                    this.clone(),
                                                ),
                                            ),
                                    )
                                } else {
                                    cell
                                }
                            })
                            .when(line.row.opens.is_some() && line.row.readable, |cell| {
                                cell.children(
                                    chevron("chevron.right", CHEVRON, FontWeight::SEMIBOLD, lit)
                                        .map(|arrow| div().flex_none().ml(px(4.)).child(arrow)),
                                )
                            })
                            .on_click({
                                let this = this.clone();
                                move |event: &ClickEvent, window, cx| {
                                    let (extend, toggle, twice) = click_kind(event);
                                    this.update(cx, |this: &mut FinderDemo, cx| {
                                        let listing = this.column_listing(folder);
                                        this.pick_in(&listing, &clicked, extend, toggle);
                                        if twice {
                                            this.open(&clicked, window, cx);
                                        }
                                        this.column_arrived(window, cx);
                                    })
                                    .ok();
                                }
                            })
                            .on_drag(
                                RowDrag {
                                    key: line.key.clone(),
                                    from: this.clone(),
                                },
                                {
                                    let line = line.clone();
                                    move |_, _, _, cx| {
                                        cx.new(|_| RowGhost {
                                            line: line.clone(),
                                            art: look.icons.then(|| {
                                                crate::art::item_art_cached(
                                                    &line.row, ICON, scale, previews,
                                                )
                                            }),
                                            left: ICON_X,
                                            icon: if look.icons { ICON } else { 0. },
                                            gap: if look.icons {
                                                LABEL_X - ICON_X - ICON
                                            } else {
                                                0.
                                            },
                                            width: content_w - TRAIL - LABEL_X,
                                            text: look.text,
                                            row_h,
                                            fill: highlight,
                                            ink: highlight_text,
                                        })
                                    }
                                },
                            );
                        match line.row.opens {
                            Some(into) => {
                                folder_drop(cell, &line.key, into, None, this).into_any_element()
                            }
                            None => cell.into_any_element(),
                        }
                    })
                    .map(|row| shifted(row, stretch))
                    .collect()
            },
        )
        .flex_1()
        .pt(inset)
        .track_scroll(&handle)
        .on_scroll_wheel(stretching(
            move |this| {
                let handle = this.column_scrolls[index].0.borrow().base_handle.clone();
                (&mut this.bands.columns[index], handle)
            },
            cx,
        ));

        let bars = native_scroll_bars(("ng.finder.column.scroll_bars", col_key))
            .vertical(&handle.0.borrow().base_handle);
        // Under the rows, so a folder row's own drop lands first.
        let edge = if self.spring.is_some() {
            transparent_black()
        } else {
            Hsla {
                a: AREA_ALPHA,
                ..system_color(SystemColor::ControlAccent)
            }
        };
        let area = div()
            .id(("ng.finder.column.area", col_key))
            .absolute()
            .inset_0()
            .border(px(AREA_EDGE))
            .border_color(transparent_black());
        let key = SharedString::from(folder);
        let this = cx.entity().downgrade();
        let area =
            drop_lands::<RowDrag>(area, key.clone(), folder, Lit::Outline(edge), this.clone());
        let area = drop_lands::<crate::views::icon::TileDrag>(
            area,
            key.clone(),
            folder,
            Lit::Outline(edge),
            this.clone(),
        );
        let area = drop_lands::<ExternalPaths>(area, key, folder, Lit::Outline(edge), this.clone());
        let column = div()
            .id(("ng.finder.column", col_key))
            .w(px(content_w))
            .flex_none()
            .relative()
            .flex()
            .flex_col()
            .child(area)
            .child(list)
            .child(
                div()
                    .absolute()
                    .top(inset)
                    .bottom_0()
                    .left_0()
                    .right_0()
                    .child(bars),
            );
        rows_menu(("ng.finder.column.menu", col_key), this, hit, column).into_any_element()
    }

    pub(crate) fn column_open(
        &mut self,
        key: &SharedString,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(holder) = self.column_holder(key) else {
            return;
        };
        if self.column_pick(holder, |line| &line.key == key) {
            self.column_arrived(window, cx);
        }
    }

    fn on_column_grip(&mut self, x: f32, cx: &mut Context<Self>) {
        let Some((folder, origin)) = self.column_grab else {
            return;
        };
        let width = (self.column_width(folder) + x - origin).max(COL_MIN);
        self.column_widths.insert(folder, Some(width));
        self.column_grab = Some((folder, x));
        cx.notify();
    }

    fn column_width(&self, folder: &'static str) -> f32 {
        match self.column_widths.get(folder) {
            Some(Some(width)) => *width,
            _ if self.column_look.fit => {
                self.column_fits.get(folder).map_or(COL_W, |fit| fit.width)
            }
            _ => *STANDARD_W,
        }
    }

    fn fit_browser_column(&mut self, folder: &'static str, cx: &mut Context<Self>) {
        let names: Vec<SharedString> = self
            .column_listing(folder)
            .iter()
            .map(|line| line.row.display.clone())
            .collect();
        let look = self.column_look;
        fit::in_background(
            cx,
            move |texts| browser_fit_width(texts, &names, look),
            move |this, width, cx| {
                this.column_widths.insert(folder, Some(width));
                prefs::set_column_view_width(folder, width);
                cx.notify();
            },
        );
    }

    fn autosize_column(&mut self, folder: &'static str, window: &Window, cx: &mut Context<Self>) {
        let lines = self.column_listing(folder);
        let look = self.column_look;
        let fresh = |fit: &ColumnFit| fit.look == look && fit.lines.as_ptr() == Arc::as_ptr(&lines);
        if self.column_fits.get(folder).is_some_and(fresh) {
            return;
        }
        if self.column_fits.len() >= WIDTHS_HELD {
            self.column_fits.clear();
        }
        let names: Vec<SharedString> = lines.iter().map(|line| line.row.display.clone()).collect();
        let listing = Arc::downgrade(&lines);
        let width = if names.len() <= FIT_NOW {
            browser_fit_width(window.text_system(), &names, look)
        } else {
            let listed = listing.clone();
            fit::in_background(
                cx,
                move |texts| browser_fit_width(texts, &names, look),
                move |this, width, cx| {
                    let fit = this.column_fits.get_mut(folder);
                    if let Some(fit) = fit.filter(|fit| fit.lines.ptr_eq(&listed)) {
                        fit.width = width;
                        cx.notify();
                    }
                },
            );
            self.column_fits.get(folder).map_or(COL_W, |fit| fit.width)
        };
        let fit = ColumnFit {
            lines: listing,
            look,
            width,
        };
        self.column_fits.insert(folder, fit);
    }

    pub(crate) fn change_column_look(
        &mut self,
        change: impl FnOnce(&mut ColumnLook),
        cx: &mut Context<Self>,
    ) {
        let was = self.column_look;
        change(&mut self.column_look);
        let look = self.column_look;
        if look.text != was.text {
            prefs::set_view_option(OPTIONS, "FontSize", f64::from(look.text));
        }
        if look.icons != was.icons {
            prefs::set_view_option_on(OPTIONS, "ColumnShowIcons", look.icons);
        }
        if look.fit != was.fit {
            prefs::set_setting_on(AUTOSIZE, look.fit);
        }
        cx.notify();
    }

    fn ruled(
        &self,
        column: AnyElement,
        grow: bool,
        grab: Option<(usize, &'static str)>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let rule = div()
            .h_full()
            .flex_none()
            .flex()
            .justify_center()
            .child(div().w(px(1.)).h_full().bg(crate::palette::browser_rule()));
        let rule = match grab {
            None => rule.w(px(1.)).into_any_element(),
            Some((index, folder)) => rule
                .id(("ng.finder.column.grip", index))
                .w(px(GRIP_W))
                .cursor_ew_resize()
                .on_click(cx.listener(move |this, event: &ClickEvent, _, cx| {
                    let (_, _, twice) = click_kind(event);
                    if twice {
                        this.fit_browser_column(folder, cx);
                    }
                }))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                        this.column_grab = Some((folder, f32::from(event.position.x)));
                        cx.notify();
                    }),
                )
                .into_any_element(),
        };
        let shift = self.bands.browser.shown().x;
        div()
            .when(shift != px(0.), |wrap| wrap.relative().left(shift))
            .map(|wrap| {
                if grow {
                    wrap.flex_1()
                } else {
                    wrap.flex_none()
                }
            })
            .flex()
            .child(column)
            .child(rule)
            .into_any_element()
    }

    fn preview_column(&self, line: &Line, palette: &Palette, cx: &mut Context<Self>) -> AnyElement {
        self.shown_hero
            .set(Some(self.hero_side(PREVIEW_W - 2. * PREVIEW_INSET)));
        let pane_id = cx.entity_id().as_u64() as usize;
        div()
            .id(("ng.finder.column.preview", pane_id))
            .min_w(px(PREVIEW_W))
            .flex_1()
            .flex()
            .flex_col()
            .items_center()
            .pt(self.under_bars())
            .child(
                div()
                    .w(px(PREVIEW_W))
                    .flex()
                    .flex_col()
                    .child(self.info_card(
                        Some(line),
                        palette,
                        PREVIEW_W - 2. * PREVIEW_INSET,
                        &cx.entity(),
                    )),
            )
            .into_any_element()
    }

    pub(crate) fn column_body(
        &mut self,
        palette: &Palette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let (chain, leaf) = self.column_chain();
        self.hold_columns(chain.len());
        for rung in &chain {
            if !self.column_widths.contains_key(rung.folder) {
                if self.column_widths.len() >= WIDTHS_HELD && self.column_grab.is_none() {
                    self.column_widths.clear();
                }
                let width = prefs::column_view_width(rung.folder);
                self.column_widths.insert(rung.folder, width);
            }
            if self.column_look.fit && self.column_widths[rung.folder].is_none() {
                self.autosize_column(rung.folder, window, cx);
            }
        }
        let focused = chain.iter().rposition(|rung| rung.selected.is_some());
        let mut columns: Vec<AnyElement> = chain
            .iter()
            .enumerate()
            .map(|(index, rung)| {
                let column = self.browser_column(index, rung, Some(index) == focused, palette, cx);
                self.ruled(column, false, Some((index, rung.folder)), cx)
            })
            .collect();
        if let Some(leaf) = leaf.as_ref().filter(|_| self.preview) {
            columns.push(self.ruled(self.preview_column(leaf, palette, cx), true, None, cx));
        }
        let watched = focused.unwrap_or(chain.len().saturating_sub(1));
        if let Some(rung) = chain.get(watched) {
            let rows = self.column_listing(rung.folder);
            let look = self.column_look;
            let seen = self.seen_items(&self.column_scrolls[watched], look.row_h(), rows.len());
            let previews = self.previews.column && look.icons;
            self.report_scene(cx, rung.folder, &rows, seen, ICON, previews);
        }

        let depth = columns.len();
        let picked = self.column_cursor != self.cursor;
        self.column_cursor = self.cursor.clone();
        if depth != self.column_depth {
            if self.column_depth != 0 && picked {
                let from = f32::from(self.column_scroll.offset().x);
                self.column_reveal = Some((from, Instant::now()));
            } else {
                self.column_reveal = None;
                // The browser's first child is the grip canvas, so the last column is `depth`.
                self.column_scroll.scroll_to_item(depth);
            }
            self.column_depth = depth;
        }
        if let Some((from, started)) = self.column_reveal {
            let t = (started.elapsed().as_secs_f32() / REVEAL_SECS).min(1.);
            let to = -f32::from(self.column_scroll.max_offset().x);
            let x = from + (to - from) * gpui::ease_in_out(t);
            self.column_scroll.set_offset(gpui::point(px(x), px(0.)));
            if t < 1. {
                window.request_animation_frame()
            } else {
                self.column_reveal = None
            }
        }

        let pane_id = cx.entity_id().as_u64() as usize;
        let this = cx.entity();
        let browser = axis_locked(div())
            .id(("ng.finder.columns", pane_id))
            .flex_1()
            .flex()
            .child(canvas(
                |_, _, _| (),
                move |_, _, window, _| {
                    // Window-level: the pointer leaves the divider as the column grows.
                    let moved = this.clone();
                    window.on_mouse_event(move |event: &MouseMoveEvent, phase, _, cx| {
                        if phase == DispatchPhase::Bubble {
                            moved.update(cx, |demo, cx| {
                                demo.on_column_grip(f32::from(event.position.x), cx);
                            });
                        }
                    });
                    window.on_mouse_event(move |_: &MouseUpEvent, phase, _, cx| {
                        if phase == DispatchPhase::Bubble {
                            this.update(cx, |demo, _| {
                                if let Some((folder, _)) = demo.column_grab.take() {
                                    prefs::set_column_view_width(folder, demo.column_width(folder));
                                }
                            });
                        }
                    });
                },
            ))
            .overflow_x_scroll()
            .track_scroll(&self.column_scroll)
            .on_scroll_wheel(stretching(
                |this| (&mut this.bands.browser, this.column_scroll.clone()),
                cx,
            ))
            .children(columns);
        // Beside the browser, not in it: a child of a scrolled element scrolls away with it.
        div()
            .flex_1()
            .relative()
            .flex()
            .child(browser)
            .child(div().absolute().inset_0().child(
                native_scroll_bars(("ng.finder.columns.scroll_bars", pane_id))
                    .horizontal(&self.column_scroll),
            ))
            .into_any_element()
    }

    fn hold_columns(&mut self, count: usize) {
        while self.column_scrolls.len() < count {
            self.column_scrolls.push(UniformListScrollHandle::new());
            self.bands.columns.push(Default::default());
        }
    }

    pub(crate) fn column_reveal_row(&mut self, key: &SharedString) -> bool {
        let (chain, _) = self.column_chain();
        let found = chain.iter().enumerate().rev().find_map(|(index, rung)| {
            let lines = self.column_listing(rung.folder);
            Some((index, self.line_at(&lines, key)?))
        });
        let Some((index, row)) = found else {
            return false;
        };
        self.hold_columns(index + 1);
        self.column_scrolls[index].scroll_to_item(row, ScrollStrategy::Nearest);
        true
    }

    pub(crate) fn column_key(
        &mut self,
        key: &str,
        modifiers: Modifiers,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if modifiers.platform || !matches!(key, "up" | "down" | "left" | "right") {
            return false;
        }
        let (chain, _) = self.column_chain();
        let Some(focused) = chain.iter().rposition(|rung| rung.selected.is_some()) else {
            if matches!(key, "down" | "right") {
                self.column_pick(chain[0].folder, |_| true);
            }
            self.column_arrived(window, cx);
            return true;
        };
        let lines = self.column_listing(chain[focused].folder);
        let at = chain[focused]
            .selected
            .as_ref()
            .and_then(|key| lines.iter().position(|line| &line.key == key));
        match (key, at) {
            ("up" | "down", Some(at)) => {
                let last = lines.len() - 1;
                let next = match (key, modifiers.alt) {
                    ("up", true) => 0,
                    ("up", false) => at.saturating_sub(1),
                    (_, true) => last,
                    (_, false) => (at + 1).min(last),
                };
                self.pick_in(&lines, &lines[next], modifiers.shift, false);
            }
            ("right", Some(at)) if self.selected.len() > 1 => {
                let next = (at + 1).min(lines.len() - 1);
                self.pick_in(&lines, &lines[next], false, false);
            }
            ("right", Some(at)) => {
                if let Some(into) = lines[at].row.opens {
                    self.column_pick(into, |_| true);
                }
            }
            ("left", _) => self.column_up(),
            _ => {}
        }
        if let Some(key) = self.cursor.clone() {
            self.column_reveal_row(&key);
        }
        self.column_arrived(window, cx);
        true
    }

    pub(crate) fn column_up(&mut self) {
        let (chain, _) = self.column_chain();
        let Some(parent) = chain
            .iter()
            .rposition(|rung| rung.selected.is_some())
            .filter(|&at| at > 0)
            .map(|at| &chain[at - 1])
        else {
            return;
        };
        self.column_pick(parent.folder, |line| {
            Some(&line.key) == parent.selected.as_ref()
        });
    }

    pub(crate) fn column_arrived(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.arriving = None;
        let target = self.target();
        if target != self.here() {
            self.history.truncate(self.at + 1);
            self.history.push(target);
            self.at = self.history.len() - 1;
        }
        self.retitle(window);
        self.sidebar_follow();
        cx.notify();
    }
}

fn browser_fit_width(texts: &WindowTextSystem, names: &[SharedString], look: ColumnLook) -> f32 {
    let font = tokens::system_font(FontWeight::NORMAL);
    let widest = fit::widest(
        texts,
        &font,
        px(look.text),
        names,
        |name| name.clone(),
        |_, width| width,
    );
    let iconless = if look.icons { 0. } else { LABEL_X - ICON_X };
    (widest + BROWSER_FIT - iconless)
        .ceil()
        .clamp(COL_W, FIT_MAX)
}
