use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::mem;
use std::ops::Range;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Instant;

use gpui::{
    AnyElement, AnyView, App, ClickEvent, Context, Div, Entity, Font, FontFeatures, FontStyle,
    FontWeight, Hsla, MouseButton, MouseDownEvent, Pixels, Point, SharedString, Stateful,
    StyleRefinement, UniformListScrollHandle, WeakEntity, Window, div, prelude::*, px, rgb,
    uniform_list,
};
use native_gpui::native_tooltip;
use native_gpui::tokens::{self, Appearance, SystemColor};

use crate::app::FinderDemo;
use crate::art::{Anchor, Art, art_at, list_art, marked, small_glyph};
use crate::data::{
    Column, Line, Row, date_style, intern, kind_text, list_date, minute_tick, today,
};
use crate::dragdrop::{RowDrag, RowGhost, flashed};
use crate::elastic::{shifted, stretching};
use crate::listing::Slot;
use crate::menus::rows_menu;
use crate::palette::Palette;
use crate::prefs;
use crate::tags::{RowTag, row_tags, tag_dots, tag_dots_w};
use crate::ui::{axis_locked, menu_ring, pick_on_click, pick_on_press, rename_field, text_width};
use crate::view::LIST_VIEW;
use crate::views::header::{ColumnSpec, HEADER_H, PANE_INSET};
use crate::views::{chevron, folder_drop, run_pill};

pub(crate) const ICON_SIZE: f32 = 32.;
pub(crate) const ICON_SMALL: f32 = 16.;
pub(crate) const ICON_X: f32 = 26.;
const INDENT: f32 = 15.;
pub(crate) const TWIST_W: f32 = 15.;
const ROW_PILL_RADIUS: f32 = 8.;
const SELECTION_JOIN_ALPHA: f32 = 0.1;
const SELECTION_JOIN_SHADE: f32 = 0.05;
const SELECTION_JOIN_LEAD: f32 = 15.;
const SELECTION_JOIN_TRAIL: f32 = 6.;
const SELECTION_DETAIL_ALPHA: f32 = 0.7;
const LIST_TOP_GAP: f32 = 5.;
pub(crate) const LIST_FOOT_GAP: f32 = 5.;
const LIST_END_GAP: f32 = 10.;
const BAND_INSET: f32 = 8.;
const LABEL_GAP: f32 = 6.;
const TAG_DOTS_GAP: f32 = 6.;
const CELL_PAD: f32 = 4.;
const CELL_TRAIL: f32 = 4.;
const CLOUD_ART: f32 = 13.;
const TAG_PAD_X: f32 = 5.;
const TAG_PAD_Y: f32 = 1.;
const TAG_RADIUS: f32 = 4.5;
const EXT_GAP: f32 = 5.;
const EXT_PAD_X: f32 = 4.5;
const EXT_PAD_Y: f32 = 0.5;
const EXT_RADIUS: f32 = 4.;
const DAY_SECS: f64 = 86_400.;

const PILL_INSET: f32 = 10.;
const PILL_PAD_X: f32 = 8.;
const PILL_PAD_Y: f32 = 3.;
const PILL_FONT: f32 = 11.;
const PILL_RADIUS: f32 = 6.;
const WIDTHS_HELD: usize = 4096;

thread_local! {
    static DATES: Font = tokens::system_font_tabular(FontWeight::NORMAL);
    static TAG_FONTS: RefCell<Option<(Font, Font)>> = const { RefCell::new(None) };
}

fn tag_fonts(cx: &App) -> (Font, Font) {
    TAG_FONTS.with_borrow_mut(|cached| {
        if let Some(pair) = cached {
            return pair.clone();
        }
        let text = cx.text_system();
        let make = |name: &'static str| Font {
            family: name.into(),
            features: FontFeatures::default(),
            fallbacks: None,
            weight: FontWeight::SEMIBOLD,
            style: FontStyle::Normal,
        };
        let fallback = text.resolve_font(&make("NG-No-Such-Tag-Font-9x7"));
        let family = ["SF Compact Rounded", "SF Pro Rounded", "SF Pro Text"]
            .into_iter()
            .find(|&name| text.resolve_font(&make(name)) != fallback)
            .unwrap_or_else(tokens::system_font_family);
        let pair = (make_tag_font(family, true), make_tag_font(family, false));
        *cached = Some(pair.clone());
        pair
    })
}

fn make_tag_font(family: &'static str, tabular: bool) -> Font {
    Font {
        family: family.into(),
        features: if tabular {
            FontFeatures(Arc::new(vec![("tnum".to_string(), 1)]))
        } else {
            FontFeatures::default()
        },
        fallbacks: None,
        weight: FontWeight::SEMIBOLD,
        style: FontStyle::Normal,
    }
}

#[derive(Clone, Copy, PartialEq)]
pub(crate) struct ListLook {
    pub(crate) text: f32,
    pub(crate) icon: f32,
    pub(crate) relative: bool,
    pub(crate) sizes: bool,
}

impl ListLook {
    pub(crate) fn of(folder: &str) -> Self {
        let finder = prefs::finder();
        let number = |key| prefs::look_number(LIST_VIEW, folder, key).map(|value| value as f32);
        let on = |key| prefs::look_on(LIST_VIEW, folder, key);
        Self {
            text: number("textSize").unwrap_or(finder.text_size),
            icon: number("iconSize").unwrap_or(finder.icon_size),
            relative: on("useRelativeDates").unwrap_or(finder.relative_dates),
            sizes: on("calculateAllSizes").unwrap_or(true),
        }
        .clamped()
    }

    fn clamped(self) -> Self {
        Self {
            text: self.text.round().clamp(10., 16.),
            icon: if self.icon > ICON_SMALL {
                ICON_SIZE
            } else {
                ICON_SMALL
            },
            ..self
        }
    }

    fn keep(self, folder: &str, was: Self) {
        for (key, value, before) in [
            ("textSize", self.text, was.text),
            ("iconSize", self.icon, was.icon),
        ] {
            if value != before {
                prefs::set_look_number(LIST_VIEW, folder, key, f64::from(value));
            }
        }
        for (key, on, before) in [
            ("useRelativeDates", self.relative, was.relative),
            ("calculateAllSizes", self.sizes, was.sizes),
        ] {
            if on != before {
                prefs::set_look_on(LIST_VIEW, folder, key, on);
            }
        }
    }
}

#[derive(PartialEq)]
struct Look {
    icon: f32,
    text: f32,
    relative: bool,
    sizes: bool,
    row_h: f32,
    name_w: f32,
    scale: f32,
    previews: bool,
    label: Hsla,
    secondary: Hsla,
    stripe: Hsla,
    selection: Hsla,
    selection_text: Hsla,
    selection_detail: Hsla,
    dim: Hsla,
    selection_dim: Hsla,
    selection_join: Hsla,
    focused: bool,
    dark: bool,
    dates: Font,
    tag_font: Font,
    tag_font_prop: Font,
    searching: bool,
    columns: Vec<ColumnSpec>,
    bleed: bool,
    day: f64,
    minute: u64,
}

struct Marks {
    pane_id: u64,
    live_resize: bool,
    selected: Arc<HashSet<SharedString>>,
    expanded: Arc<HashSet<SharedString>>,
    renaming: Option<SharedString>,
    typed_ahead: Option<String>,
    rename_draft: Option<(SharedString, String)>,
    menu_row: Option<SharedString>,
    cursor: Option<SharedString>,
    ql_icon: Anchor,
    anchor_held: bool,
    dropping: Option<SharedString>,
    springing: Option<SharedString>,
    hovered_drive: Option<SharedString>,
    drive_feedback: Option<(SharedString, crate::chrome::drive_banner::DriveFeedback)>,
    faces: Rc<RefCell<Faces>>,
    this: WeakEntity<FinderDemo>,
}

#[derive(Clone, Copy, Default, PartialEq)]
struct Run {
    above: bool,
    join: Option<Hsla>,
}

fn pane_slot(pane: u64, slot: usize) -> usize {
    (((pane & 0xFFFF_FFFF) << 24) | ((slot as u64) & 0x00FF_FFFF)) as usize
}

struct Drawn {
    pane_id: u64,
    line: Line,
    at: usize,
    run: Run,
    look: Rc<Look>,
    selected: bool,
    ring: bool,
    dropping: Option<Hsla>,
    tags: Vec<RowTag>,
    art: Art,
    anchor: Option<Anchor>,
    open: bool,
    clipped: bool,
    in_drive: bool,
    hovered_drive: bool,
    drive_feedback: Option<crate::chrome::drive_banner::DriveFeedback>,
    this: WeakEntity<FinderDemo>,
}

impl Drawn {
    fn lit(&self) -> bool {
        self.dropping.is_some() || (self.selected && self.look.focused)
    }

    fn dim(&self) -> Option<Hsla> {
        let look = &self.look;
        self.line.row.hidden.then_some(if self.lit() {
            look.selection_dim
        } else {
            look.dim
        })
    }
}

impl PartialEq for Drawn {
    fn eq(&self, other: &Self) -> bool {
        self.line.key == other.line.key
            && Arc::ptr_eq(&self.line.row, &other.line.row)
            && self.line.depth == other.line.depth
            && self.at == other.at
            && (
                self.run,
                self.selected,
                self.ring,
                self.open,
                self.clipped,
                self.in_drive,
                self.hovered_drive,
                self.drive_feedback,
            ) == (
                other.run,
                other.selected,
                other.ring,
                other.open,
                other.clipped,
                other.in_drive,
                other.hovered_drive,
                other.drive_feedback,
            )
            && self.anchor.is_some() == other.anchor.is_some()
            && self.dropping == other.dropping
            && self.tags == other.tags
            && self.art == other.art
            && self.look == other.look
    }
}

struct RowPaint(Drawn);

impl Render for RowPaint {
    fn render(&mut self, window: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        shell(&self.0, painted(&self.0, None), window)
    }
}

#[derive(Default)]
pub(crate) struct Faces {
    look: Option<Rc<Look>>,
    held: HashMap<SharedString, (Entity<RowPaint>, bool)>,
    touched: HashSet<SharedString>,
    dirty: HashSet<SharedString>,
}

impl Faces {
    fn frame(&mut self, look: Look) -> Rc<Look> {
        self.held.retain(|_, (_, used)| mem::take(used));
        self.dirty = mem::take(&mut self.touched);
        match &self.look {
            Some(held) if **held == look => held.clone(),
            _ => self.look.insert(Rc::new(look)).clone(),
        }
    }

    pub(crate) fn touch(&mut self, selected: &HashSet<SharedString>, cx: &mut App) {
        for (key, (paint, _)) in &self.held {
            if paint.read(cx).0.selected != selected.contains(key)
                && self.touched.insert(key.clone())
            {
                paint.update(cx, |_, cx| cx.notify());
            }
        }
    }

    /// A changed row not notified before the frame draws uncached: a notify mid-draw lands late.
    fn view(&mut self, drawn: Drawn, cx: &mut App) -> AnyElement {
        let row_h = drawn.look.row_h;
        let (paint, cached) = match self.held.get_mut(&drawn.line.key) {
            None => {
                let key = drawn.line.key.clone();
                let paint = cx.new(|_| RowPaint(drawn));
                self.held.insert(key, (paint.clone(), true));
                (paint, true)
            }
            Some((paint, used)) => {
                *used = true;
                let paint = paint.clone();
                if paint.read(cx).0 == drawn {
                    (paint, true)
                } else {
                    let notified = self.dirty.contains(&drawn.line.key);
                    paint.update(cx, |paint, _| paint.0 = drawn);
                    (paint, notified)
                }
            }
        };
        let view = AnyView::from(paint);
        if cached {
            view.cached(StyleRefinement::default().w_full().h(px(row_h)))
                .into_any_element()
        } else {
            view.into_any_element()
        }
    }
}

fn indent(line: &Line) -> f32 {
    ICON_X + line.depth as f32 * INDENT
}

pub(crate) fn name_prefix(line: &Line, icon: f32) -> f32 {
    indent(line) + icon + label_gap(icon)
}

fn label_gap(icon: f32) -> f32 {
    LABEL_GAP + (icon - ICON_SMALL) / 8.
}

pub(crate) fn line_h(text: f32) -> f32 {
    thread_local! {
        static LINE: Cell<(u32, f32)> = const { Cell::new((0, 0.)) };
    }
    let (size, mut line) = LINE.get();
    if size != text.to_bits() {
        let font = tokens::system_font_metrics(px(text), FontWeight::NORMAL);
        line = (font.ascent + font.descent.abs()).ceil();
        LINE.set((text.to_bits(), line));
    }
    line
}

pub(crate) fn row_h(icon: f32, text: f32) -> f32 {
    icon.max(line_h(text)) + 4.
}

/// Blank rows, not `uniform_list` padding, whose visible-range arithmetic under-counts it.
fn pad_rows(gap: f32, row_h: f32) -> (usize, f32) {
    let rows = (gap / row_h).ceil() as usize;
    (rows, rows as f32 * row_h - gap)
}

fn slot_line(slots: &Option<Arc<Vec<Slot>>>, at: usize) -> Option<usize> {
    match slots.as_deref().map(|slots| slots.get(at)) {
        Some(Some(Slot::Row(row))) => Some(*row),
        Some(_) => None,
        None => Some(at),
    }
}

impl FinderDemo {
    pub(crate) fn change_list_look(
        &mut self,
        change: impl FnOnce(&mut ListLook),
        cx: &mut Context<Self>,
    ) {
        let was = self.list_look;
        let mut look = was;
        change(&mut look);
        let look = look.clamped();
        if look == was {
            return;
        }
        look.keep(self.here(), was);
        if look.icon != was.icon {
            self.list_zoom = Some((self.list_icon_now(), look.icon, Instant::now()));
        }
        self.list_look = look;
        self.name_w = self.name_w.max(self.name_min_w());
        if look.sizes != was.sizes {
            if self.sort == Column::Size {
                self.sort_held(self.order(), cx);
            }
            let shown: Vec<&'static str> = (self.expanded.iter().map(|key| intern(key)))
                .chain([self.here()])
                .collect();
            for id in shown {
                self.weigh_folders(id, cx);
            }
        }
        cx.notify();
    }

    pub(crate) fn list_inset(&self) -> (usize, f32) {
        let scope_h = if self.in_search() {
            self.search_bars_h()
        } else {
            0.
        };
        let inset = f32::from(self.metrics().top) + scope_h + HEADER_H + LIST_TOP_GAP;
        pad_rows(inset, self.row_h())
    }

    pub(crate) fn list_body(&mut self, palette: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let lines = self.lines(true);
        let icon = self.list_icon_now();
        let faces = self.faces.clone();
        let (tag_font, tag_font_prop) = tag_fonts(cx);
        let look = faces.borrow_mut().frame(Look {
            icon,
            text: self.list_look.text,
            relative: self.list_look.relative,
            sizes: self.list_look.sizes,
            row_h: row_h(icon, self.list_look.text),
            name_w: self.name_w,
            scale: self.scale,
            previews: self.previews.list,
            label: palette.label,
            secondary: palette.secondary,
            stripe: palette.stripe,
            selection: palette.selection,
            selection_text: palette.selection_text,
            selection_detail: palette.selection_text.opacity(SELECTION_DETAIL_ALPHA),
            dim: palette.dim(false),
            selection_dim: palette.dim(true),
            selection_join: if palette.focused {
                tokens::system_color(SystemColor::AlternateSelectedControlText)
                    .opacity(SELECTION_JOIN_ALPHA)
            } else {
                tokens::system_color(SystemColor::Shadow).opacity(SELECTION_JOIN_SHADE)
            },
            focused: palette.focused,
            dark: tokens::current_appearance() == Appearance::Dark,
            dates: DATES.with(Font::clone),
            tag_font,
            tag_font_prop,
            searching: self.flat_results(),
            columns: self.shown_columns(),
            bleed: self.list_bleeds(),
            day: today(),
            minute: minute_tick(),
        });
        let pane_id = cx.entity_id().as_u64();
        let live_resize = self.is_split_dragging(cx) || self.header_drag.is_some();
        let marks = Marks {
            pane_id,
            live_resize,
            selected: self.selected.snapshot(),
            expanded: self.expanded.snapshot(),
            renaming: self.renaming.clone(),
            typed_ahead: self.typed_ahead.clone(),
            rename_draft: self.rename_draft.clone(),
            menu_row: self.menu_row.clone(),
            cursor: self.cursor.clone(),
            ql_icon: self.ql_icon.clone(),
            anchor_held: self.tag_editor.is_some() || self.customizer.is_some(),
            dropping: self.drop_row().cloned(),
            springing: self.spring_flash().cloned(),
            hovered_drive: self.hovered_drive_row.clone(),
            drive_feedback: self
                .drive_feedback
                .as_ref()
                .map(|(k, kind, _)| (k.clone(), *kind)),
            faces,
            this: cx.entity().downgrade(),
        };

        let (pads, lift) = self.list_inset();
        let slots = self.slots(&lines);
        let hit = self.row_at(pads, look.row_h);
        let count = slots.as_ref().map_or(lines.len(), |slots| slots.len());
        let rows_end = px((pads + count) as f32 * look.row_h);
        let stretch = f32::from(self.bands.rows.shown().y);

        // The count and the rows it indexes come from one read: a second read can be shorter.
        let (tails, trim) = pad_rows(LIST_END_GAP, look.row_h);
        let items = pads + count + tails;
        if !live_resize {
            let seen = (self.seen_items(&self.scroll, look.row_h, items))
                .filter_map(|index| index.checked_sub(pads).filter(|at| *at < count))
                .filter_map(|at| slot_line(&slots, at));
            self.report_scene(cx, self.here(), &lines, seen, icon, self.previews.list);
        }
        let list = uniform_list(
            ("ng.finder.list", pane_id as usize),
            items,
            move |range, window, cx| {
                let selected = |index: usize| {
                    index
                        .checked_sub(pads)
                        .and_then(|at| slot_line(&slots, at))
                        .and_then(|at| lines.get(at))
                        .is_some_and(|line| marks.selected.contains(&line.key))
                };
                range
                    .map(|index| {
                        let Some(at) = index.checked_sub(pads).filter(|at| *at < count) else {
                            return div()
                                .id(("ng.finder.pad", pane_slot(pane_id, index)))
                                .h(px(look.row_h))
                                .w_full()
                                .into_any_element();
                        };
                        let at = match slots.as_ref().map(|slots| &slots[at]) {
                            Some(Slot::Header(title)) => {
                                return group_title(title.clone(), &look).into_any_element();
                            }
                            Some(Slot::Row(at)) => *at,
                            None => at,
                        };
                        let run = Run {
                            above: index.checked_sub(1).is_some_and(&selected),
                            join: selected(index + 1).then_some(look.selection_join),
                        };
                        row(&lines[at], at, run, &look, &marks, window, cx)
                    })
                    .map(|row| shifted(row, px(stretch)))
                    .collect::<Vec<_>>()
            },
        )
        .flex_1()
        .track_scroll(&self.scroll)
        .on_scroll_wheel(stretching(
            |this| {
                (
                    &mut this.bands.rows,
                    this.scroll.0.borrow().base_handle.clone(),
                )
            },
            cx,
        ));
        let scroll = self.scroll.clone();

        div()
            .flex_1()
            .flex()
            .flex_col()
            .relative()
            .mt(px(-lift))
            .mb(px(-trim))
            .child(rows_menu(
                ("ng.finder.list.menu", pane_id as usize),
                cx.entity().downgrade(),
                hit,
                axis_locked(list),
            ))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                    let state = scroll.0.borrow();
                    let list = &state.base_handle;
                    let y = event.position.y
                        - list.bounds().origin.y
                        - list.offset().y
                        - this.bands.rows.shown().y;
                    if y >= rows_end && !event.modifiers.shift && !event.modifiers.platform {
                        this.deselect();
                        cx.notify();
                    }
                }),
            )
            .into_any_element()
    }

    /// From the scroll offset, not the list's own range: it also asks for row 0 to measure it.
    pub(crate) fn seen_items(
        &self,
        handle: &UniformListScrollHandle,
        row_h: f32,
        items: usize,
    ) -> Range<usize> {
        let state = handle.0.borrow();
        let top = -f32::from(state.base_handle.offset().y);
        let tall = f32::from(state.base_handle.bounds().size.height);
        let tall = if tall > 0. {
            tall
        } else {
            f32::from(self.viewport.height)
        };
        let first = (top / row_h).floor().max(0.) as usize;
        let end = ((top + tall) / row_h).ceil().max(0.) as usize;
        first.min(items)..end.min(items)
    }

    fn row_at(
        &self,
        pads: usize,
        row_h: f32,
    ) -> impl Fn(&FinderDemo, Point<Pixels>) -> Option<Line> + use<> {
        let scroll = self.scroll.clone();
        move |demo, at| {
            let top =
                f32::from(scroll.0.borrow().base_handle.offset().y + demo.bands.rows.shown().y);
            let index = ((f32::from(at.y) - top) / row_h).floor();
            let at = (index.max(0.) as usize).checked_sub(pads)?;
            let lines = demo.lines(true);
            lines.get(slot_line(&demo.slots(&lines), at)?).cloned()
        }
    }

    pub(crate) fn type_filter_pill(&self, palette: &Palette, bottom: f32) -> Option<AnyElement> {
        let text = self.type_filter.clone()?;
        Some(
            div()
                .absolute()
                .right(px(PILL_INSET))
                .bottom(px(bottom + PILL_INSET))
                .px(px(PILL_PAD_X))
                .py(px(PILL_PAD_Y))
                .rounded(px(PILL_RADIUS))
                .bg(tokens::system_color(SystemColor::QuaternarySystemFill))
                .font_family(tokens::system_font_family())
                .text_size(px(PILL_FONT))
                .text_color(palette.secondary)
                .child(text)
                .into_any_element(),
        )
    }
}

fn edge(bleed: bool) -> (f32, f32) {
    if bleed {
        (0., 0.)
    } else {
        (PANE_INSET, ROW_PILL_RADIUS)
    }
}

fn pill(fill: Hsla, run: Run, bleed: bool) -> Div {
    let (inset, corner) = edge(bleed);
    run_pill(fill, inset, corner, (run.above, run.join.is_some())).when_some(
        run.join,
        |pill, colour| {
            pill.child(
                div()
                    .absolute()
                    .left(px(PANE_INSET - inset + SELECTION_JOIN_LEAD))
                    .right(px(PANE_INSET - inset + SELECTION_JOIN_TRAIL))
                    .bottom_0()
                    .h(px(1.))
                    .bg(colour),
            )
        },
    )
}

fn twist(drawn: &Drawn) -> Stateful<Div> {
    let (line, at, open) = (&drawn.line, drawn.at, drawn.open);
    let arrow = if open {
        "chevron.down"
    } else {
        "chevron.right"
    };
    let into = line.row.opens;
    let key = line.key.clone();
    let this = drawn.this.clone();
    div()
        .id(("ng.finder.twist", pane_slot(drawn.pane_id, at)))
        .absolute()
        .top_0()
        .left(px(indent(line) - TWIST_W))
        .w(px(TWIST_W))
        .h_full()
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .children(chevron(arrow, 9., FontWeight::BOLD, drawn.lit()))
        .on_click(move |event: &ClickEvent, _, cx| {
            this.update(cx, |this: &mut FinderDemo, cx| {
                this.disclose_at(at, &key, into, !open, event.modifiers().alt);
                cx.notify();
            })
            .ok();
        })
}

fn name_cell(drawn: &Drawn, rename: Option<AnyElement>) -> Div {
    let (line, look) = (&drawn.line, &drawn.look);
    let is_renaming = rename.is_some();
    let label = div().ml(px(label_gap(look.icon)));
    let (stem, ext) = if !is_renaming {
        split_name_ext(&line.row)
    } else {
        (line.row.display.clone(), None)
    };
    let ext_pill = ext.map(|ext| {
        let colors = ext_pair(&ext, line.row.face, look.dark);
        ext_badge(
            ext.to_ascii_uppercase().into(),
            colors,
            look,
            drawn.lit(),
            line.row.hidden,
        )
    });
    div()
        .w(px(look.name_w))
        .flex_none()
        .h_full()
        .pr(px(CELL_TRAIL))
        .flex()
        .items_center()
        .overflow_hidden()
        .whitespace_nowrap()
        .child(div().w(px(indent(line))).h_full().flex_none())
        .child(art_at(
            marked(&line.row, look.icon, drawn.art.element(look.icon)),
            look.icon,
            drawn.anchor.clone(),
        ))
        .child(match rename {
            Some(field) => label.flex_1().child(field).into_any_element(),
            None => {
                let label = label
                    .min_w_0()
                    .overflow_hidden()
                    .text_ellipsis_middle()
                    .when_some(drawn.dim(), |label, dim| label.text_color(dim))
                    .child(stem);
                if drawn.clipped {
                    native_tooltip(
                        ("ng.finder.name.tip", pane_slot(drawn.pane_id, drawn.at)),
                        line.row.display.clone(),
                        label,
                    )
                    .into_any_element()
                } else {
                    label.into_any_element()
                }
            }
        })
        .children(ext_pill)
        .children(tag_dots(&drawn.tags).map(|dots| div().ml(px(TAG_DOTS_GAP)).child(dots)))
        .map(|name| {
            let show_drive_qa = drawn.in_drive
                && !is_renaming
                && (drawn.hovered_drive || drawn.selected || drawn.drive_feedback.is_some());
            if let Some(upload) = crate::drive_sync::file_state_for(&line.key) {
                name.child(div().flex_1()).child(
                    div()
                        .pr(px(CELL_TRAIL))
                        .child(crate::chrome::drive_banner::inline_upload_badge(
                            &upload,
                            drawn.lit(),
                            true,
                        )),
                )
            } else if show_drive_qa {
                name.child(div().flex_1()).child(
                    div()
                        .pl(px(6.))
                        .pr(px(CELL_TRAIL))
                        .child(crate::chrome::drive_banner::drive_quick_actions(
                            drawn.pane_id,
                            drawn.at,
                            line.key.clone(),
                            line.row.opens.is_some(),
                            line.row.dataless,
                            drawn.lit(),
                            drawn.drive_feedback,
                            drawn.this.clone(),
                        )),
                )
            } else if line.row.dataless {
                name.child(div().flex_1()).children(
                    small_glyph(
                        "icloud",
                        CLOUD_ART,
                        FontWeight::NORMAL,
                        SystemColor::SecondaryLabel,
                    )
                    .map(|cloud| div().pr(px(CELL_TRAIL)).child(cloud)),
                )
            } else {
                name
            }
        })
}

pub(crate) fn detail_text(row: &Row, column: Column) -> SharedString {
    let Some(extra) = row.extra.as_deref() else {
        return SharedString::default();
    };
    match column {
        Column::Tags => {
            let names: Vec<&str> = extra.tags.iter().map(|(name, _)| &**name).collect();
            names.join(", ").into()
        }
        Column::Version => extra.version.clone().unwrap_or_default(),
        Column::Comments => extra.comment.clone(),
        Column::SharedBy => extra.sharer_cell(),
        _ => SharedString::default(),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SizeTier {
    Huge,
    Large,
    Medium,
    Small,
    Tiny,
    Micro,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DateTier {
    Today,
    Yesterday,
    Week,
    Month,
    Year,
    Older,
}

fn size_tier(bytes: u64) -> SizeTier {
    if bytes >= 1_000_000_000 {
        SizeTier::Huge
    } else if bytes >= 100_000_000 {
        SizeTier::Large
    } else if bytes >= 10_000_000 {
        SizeTier::Medium
    } else if bytes >= 1_000_000 {
        SizeTier::Small
    } else if bytes >= 100_000 {
        SizeTier::Tiny
    } else {
        SizeTier::Micro
    }
}

/// Buckets by calendar day from today's midnight so every "Today" or "Yesterday"
/// row shares one consistent color.
fn date_tier(at: f64, today_start: f64) -> DateTier {
    if at >= today_start {
        DateTier::Today
    } else if at >= today_start - DAY_SECS {
        DateTier::Yesterday
    } else if at >= today_start - 7. * DAY_SECS {
        DateTier::Week
    } else if at >= today_start - 30. * DAY_SECS {
        DateTier::Month
    } else if at >= today_start - 365. * DAY_SECS {
        DateTier::Year
    } else {
        DateTier::Older
    }
}

fn hex_pair(ink: u32, wash: u32, alpha: f32) -> (Hsla, Hsla) {
    (Hsla::from(rgb(ink)), Hsla::from(rgb(wash)).opacity(alpha))
}

fn size_pair(bytes: u64, dark: bool) -> (Hsla, Hsla) {
    match (size_tier(bytes), dark) {
        (SizeTier::Huge, true) => hex_pair(0xFF7B89, 0xFF4D61, 0.16),
        (SizeTier::Huge, false) => hex_pair(0xD62839, 0xEF4444, 0.11),
        (SizeTier::Large, true) => hex_pair(0xFFA654, 0xFF8A2B, 0.15),
        (SizeTier::Large, false) => hex_pair(0xC85609, 0xF97316, 0.11),
        (SizeTier::Medium, true) => hex_pair(0xFCD34D, 0xF5C438, 0.15),
        (SizeTier::Medium, false) => hex_pair(0x9A6B00, 0xEAB308, 0.14),
        (SizeTier::Small, true) => hex_pair(0x6BB8FF, 0x3B9EFF, 0.15),
        (SizeTier::Small, false) => hex_pair(0x1565C0, 0x3B82F6, 0.11),
        (SizeTier::Tiny, true) => hex_pair(0x52E0D8, 0x2CC8C0, 0.14),
        (SizeTier::Tiny, false) => hex_pair(0x0D7A74, 0x14B8A6, 0.11),
        (SizeTier::Micro, true) => hex_pair(0x9CA3AF, 0x9CA3AF, 0.12),
        (SizeTier::Micro, false) => hex_pair(0x525A66, 0x64748B, 0.10),
    }
}

fn date_pair(at: f64, today_start: f64, dark: bool) -> (Hsla, Hsla) {
    match (date_tier(at, today_start), dark) {
        (DateTier::Today, true) => hex_pair(0x4ADE80, 0x22C55E, 0.16),
        (DateTier::Today, false) => hex_pair(0x15803D, 0x22C55E, 0.12),
        (DateTier::Yesterday, true) => hex_pair(0x34D399, 0x10B981, 0.14),
        (DateTier::Yesterday, false) => hex_pair(0x0F766E, 0x14B8A6, 0.11),
        (DateTier::Week, true) => hex_pair(0x63CAFF, 0x38BDF8, 0.14),
        (DateTier::Week, false) => hex_pair(0x0369A1, 0x0EA5E9, 0.11),
        (DateTier::Month, true) => hex_pair(0xB89EFF, 0x9B7BFF, 0.14),
        (DateTier::Month, false) => hex_pair(0x6D28D9, 0x8B5CF6, 0.11),
        (DateTier::Year, true) => hex_pair(0xE89EC9, 0xD872B3, 0.13),
        (DateTier::Year, false) => hex_pair(0x9D3677, 0xEC4899, 0.10),
        (DateTier::Older, true) => hex_pair(0x8E96A4, 0x8E96A4, 0.12),
        (DateTier::Older, false) => hex_pair(0x57606E, 0x64748B, 0.10),
    }
}

fn tag_font_size(text: f32) -> f32 {
    (text - 1.5).max(10.)
}

fn ext_font_size(text: f32) -> f32 {
    (text - 2.5).max(9.5)
}

fn file_extension(name: &str) -> Option<&str> {
    let dot = name.rfind('.')?;
    if dot == 0 {
        return None;
    }
    let ext = &name[dot + 1..];
    if ext.is_empty() || ext.len() > 10 {
        return None;
    }
    if !ext
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'+' || b == b'#')
    {
        return None;
    }
    // Skip purely numeric suffixes like "v1.2" or "build.42".
    if ext.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some(ext)
}

fn split_name_ext(row: &Row) -> (SharedString, Option<String>) {
    if row.opens.is_some()
        || row.is_folder()
        || matches!(row.face, crate::data::Face::Volume | crate::data::Face::Program)
    {
        return (row.display.clone(), None);
    }
    let Some(ext) = file_extension(&row.name) else {
        return (row.display.clone(), None);
    };
    if row.package && ext.eq_ignore_ascii_case("app") {
        return (row.display.clone(), None);
    }
    let display = row.display.as_ref();
    let suffix_len = ext.len() + 1;
    let stem = if display.len() > suffix_len
        && display.as_bytes()[display.len() - suffix_len] == b'.'
        && display[display.len() - ext.len()..].eq_ignore_ascii_case(ext)
    {
        SharedString::from(display[..display.len() - suffix_len].to_owned())
    } else {
        row.display.clone()
    };
    (stem, Some(ext.to_ascii_lowercase()))
}

fn ext_badge_w(ext_len: usize, text: f32) -> f32 {
    let size = ext_font_size(text);
    EXT_GAP + 2. * EXT_PAD_X + ext_len as f32 * size * 0.66
}

fn ext_pair(ext: &str, face: crate::data::Face, dark: bool) -> (Hsla, Hsla) {
    use crate::data::Face;
    match ext {
        // Video — crisp crimson, coral & ruby reds
        "mp4" | "m4v" => {
            if dark {
                hex_pair(0xFF6B7A, 0xFF3B52, 0.18)
            } else {
                hex_pair(0xD61F3C, 0xEF4444, 0.12)
            }
        }
        "mov" | "qt" => {
            if dark {
                hex_pair(0xFF8370, 0xFF5742, 0.17)
            } else {
                hex_pair(0xC8321F, 0xEF4444, 0.12)
            }
        }
        "mkv" | "avi" | "webm" | "wmv" | "flv" | "mpg" | "mpeg" | "3gp" | "ogv" | "m2ts"
        | "prores" | "braw" | "r3d" => {
            if dark {
                hex_pair(0xFB7185, 0xF43F5E, 0.17)
            } else {
                hex_pair(0xBE123C, 0xE11D48, 0.11)
            }
        }
        // Audio — distinct fresh greens (emerald, mint/seafoam, teal-green)
        "mp3" | "m4a" | "aac" | "ogg" | "opus" | "wma" => {
            if dark {
                hex_pair(0x4ADE80, 0x22C55E, 0.17)
            } else {
                hex_pair(0x15803D, 0x22C55E, 0.12)
            }
        }
        "wav" | "aiff" | "aif" | "pcm" => {
            if dark {
                hex_pair(0x34D399, 0x10B981, 0.17)
            } else {
                hex_pair(0x047857, 0x10B981, 0.12)
            }
        }
        "flac" | "alac" | "ape" | "dsf" | "mid" | "midi" => {
            if dark {
                hex_pair(0x6EE7B7, 0x059669, 0.16)
            } else {
                hex_pair(0x0F766E, 0x14B8A6, 0.12)
            }
        }
        // Images & graphics — sky, cyan, aqua & creative violet
        "png" | "webp" | "avif" => {
            if dark {
                hex_pair(0x60A5FA, 0x3B82F6, 0.17)
            } else {
                hex_pair(0x1D4ED8, 0x3B82F6, 0.11)
            }
        }
        "jpg" | "jpeg" | "heic" | "heif" | "bmp" | "tif" | "tiff" => {
            if dark {
                hex_pair(0x38BDF8, 0x0EA5E9, 0.16)
            } else {
                hex_pair(0x0369A1, 0x0EA5E9, 0.11)
            }
        }
        "gif" | "apng" | "ico" | "icns" => {
            if dark {
                hex_pair(0x2DD4BF, 0x14B8A6, 0.16)
            } else {
                hex_pair(0x0F766E, 0x14B8A6, 0.11)
            }
        }
        "svg" | "eps" | "ai" | "fig" | "sketch" | "psd" | "xcf" | "raw" | "dng" | "cr2"
        | "cr3" | "nef" | "arw" => {
            if dark {
                hex_pair(0xC084FC, 0xA855F7, 0.17)
            } else {
                hex_pair(0x7E22CE, 0x9333EA, 0.11)
            }
        }
        // Documents & office
        "pdf" => {
            if dark {
                hex_pair(0xF87171, 0xEF4444, 0.17)
            } else {
                hex_pair(0xB91C1C, 0xEF4444, 0.12)
            }
        }
        "doc" | "docx" | "pages" | "odt" | "rtf" | "rtfd" | "gdoc" => {
            if dark {
                hex_pair(0x7AA7FF, 0x4F83FF, 0.17)
            } else {
                hex_pair(0x1E40AF, 0x3B82F6, 0.11)
            }
        }
        "xls" | "xlsx" | "numbers" | "csv" | "tsv" | "ods" | "gsheet" => {
            if dark {
                hex_pair(0x86EFAC, 0x16A34A, 0.16)
            } else {
                hex_pair(0x166534, 0x22C55E, 0.12)
            }
        }
        "ppt" | "pptx" | "key" | "odp" | "gslides" => {
            if dark {
                hex_pair(0xFB923C, 0xF97316, 0.17)
            } else {
                hex_pair(0xC2410C, 0xF97316, 0.12)
            }
        }
        "txt" | "md" | "markdown" | "rst" | "log" | "tex" | "org" => {
            if dark {
                hex_pair(0xA5B4FC, 0x818CF8, 0.15)
            } else {
                hex_pair(0x4338CA, 0x6366F1, 0.10)
            }
        }
        // Archives & disk images — warm amber & gold
        "zip" | "tar" | "gz" | "tgz" | "bz2" | "xz" | "7z" | "rar" | "zst" | "lz4" => {
            if dark {
                hex_pair(0xFBBF24, 0xF59E0B, 0.16)
            } else {
                hex_pair(0xB45309, 0xF59E0B, 0.13)
            }
        }
        "dmg" | "iso" | "img" | "pkg" | "mpkg" | "ipa" | "apk" => {
            if dark {
                hex_pair(0xF59E0B, 0xD97706, 0.16)
            } else {
                hex_pair(0x92400E, 0xD97706, 0.12)
            }
        }
        // Code & config — language-tuned hues
        "rs" => {
            if dark {
                hex_pair(0xFF9666, 0xEA580C, 0.17)
            } else {
                hex_pair(0xC2410C, 0xEA580C, 0.12)
            }
        }
        "ts" | "tsx" => {
            if dark {
                hex_pair(0x60A5FA, 0x2563EB, 0.17)
            } else {
                hex_pair(0x1D4ED8, 0x2563EB, 0.11)
            }
        }
        "js" | "jsx" | "mjs" | "cjs" => {
            if dark {
                hex_pair(0xFDE047, 0xEAB308, 0.16)
            } else {
                hex_pair(0xA16207, 0xEAB308, 0.14)
            }
        }
        "py" | "pyi" | "ipynb" => {
            if dark {
                hex_pair(0x67E8F9, 0x06B6D4, 0.16)
            } else {
                hex_pair(0x0E7490, 0x06B6D4, 0.11)
            }
        }
        "swift" | "m" | "mm" | "xcodeproj" | "xcworkspace" => {
            if dark {
                hex_pair(0xFF8A65, 0xF97316, 0.17)
            } else {
                hex_pair(0xC2410C, 0xF97316, 0.12)
            }
        }
        "html" | "htm" | "xml" | "plist" | "xhtml" => {
            if dark {
                hex_pair(0xFB923C, 0xEA580C, 0.16)
            } else {
                hex_pair(0xC2410C, 0xEA580C, 0.11)
            }
        }
        "css" | "scss" | "sass" | "less" => {
            if dark {
                hex_pair(0x818CF8, 0x6366F1, 0.17)
            } else {
                hex_pair(0x4338CA, 0x6366F1, 0.11)
            }
        }
        "json" | "jsonc" | "yaml" | "yml" | "toml" | "ini" | "conf" | "cfg" | "lock" => {
            if dark {
                hex_pair(0xC4B5FD, 0x8B5CF6, 0.16)
            } else {
                hex_pair(0x6D28D9, 0x8B5CF6, 0.11)
            }
        }
        "sh" | "zsh" | "bash" | "fish" | "command" | "bat" | "ps1" => {
            if dark {
                hex_pair(0xA3E635, 0x84CC16, 0.16)
            } else {
                hex_pair(0x4D7C0F, 0x84CC16, 0.13)
            }
        }
        "rb" | "php" | "graphql" | "gql" | "ttf" | "otf" | "woff" | "woff2" => {
            if dark {
                hex_pair(0xF472B6, 0xEC4899, 0.16)
            } else {
                hex_pair(0xBE185D, 0xEC4899, 0.11)
            }
        }
        "blend" | "obj" | "fbx" | "glb" | "gltf" | "usdz" | "stl" | "c4d" => {
            if dark {
                hex_pair(0xD8B4FE, 0xA855F7, 0.16)
            } else {
                hex_pair(0x7E22CE, 0xA855F7, 0.11)
            }
        }
        "c" | "h" | "cpp" | "cc" | "cxx" | "hpp" | "go" | "java" | "kt" | "kts" | "cs" | "lua"
        | "zig" | "sql" | "proto" | "wasm" => {
            if dark {
                hex_pair(0x7DD3FC, 0x0284C7, 0.16)
            } else {
                hex_pair(0x0369A1, 0x0284C7, 0.11)
            }
        }
        // Fallback: respect semantic Face first, then deterministic palette per extension
        _ => match face {
            Face::Movie => {
                if dark {
                    hex_pair(0xFF6B7A, 0xFF3B52, 0.17)
                } else {
                    hex_pair(0xD61F3C, 0xEF4444, 0.12)
                }
            }
            Face::Audio => {
                if dark {
                    hex_pair(0x4ADE80, 0x22C55E, 0.16)
                } else {
                    hex_pair(0x15803D, 0x22C55E, 0.12)
                }
            }
            Face::Image => {
                if dark {
                    hex_pair(0x60A5FA, 0x3B82F6, 0.16)
                } else {
                    hex_pair(0x1D4ED8, 0x3B82F6, 0.11)
                }
            }
            Face::Archive | Face::Disk => {
                if dark {
                    hex_pair(0xFBBF24, 0xF59E0B, 0.16)
                } else {
                    hex_pair(0xB45309, 0xF59E0B, 0.13)
                }
            }
            Face::Pdf => {
                if dark {
                    hex_pair(0xF87171, 0xEF4444, 0.17)
                } else {
                    hex_pair(0xB91C1C, 0xEF4444, 0.12)
                }
            }
            Face::Sheet => {
                if dark {
                    hex_pair(0x86EFAC, 0x16A34A, 0.16)
                } else {
                    hex_pair(0x166534, 0x22C55E, 0.12)
                }
            }
            Face::Slides => {
                if dark {
                    hex_pair(0xFB923C, 0xF97316, 0.16)
                } else {
                    hex_pair(0xC2410C, 0xF97316, 0.12)
                }
            }
            Face::Code => {
                if dark {
                    hex_pair(0x93C5FD, 0x3B82F6, 0.16)
                } else {
                    hex_pair(0x1D4ED8, 0x3B82F6, 0.11)
                }
            }
            _ => {
                let mut hash: u32 = 2166136261;
                for b in ext.bytes() {
                    hash ^= u32::from(b);
                    hash = hash.wrapping_mul(16777619);
                }
                const DARK_FALLBACK: [(u32, u32); 8] = [
                    (0x67E8F9, 0x06B6D4),
                    (0xA5B4FC, 0x6366F1),
                    (0xD8B4FE, 0xA855F7),
                    (0xF472B6, 0xEC4899),
                    (0xFDBA74, 0xF97316),
                    (0xFDE047, 0xEAB308),
                    (0x5EEAD4, 0x14B8A6),
                    (0x93C5FD, 0x3B82F6),
                ];
                const LIGHT_FALLBACK: [(u32, u32); 8] = [
                    (0x0E7490, 0x06B6D4),
                    (0x4338CA, 0x6366F1),
                    (0x7E22CE, 0xA855F7),
                    (0xBE185D, 0xEC4899),
                    (0xC2410C, 0xF97316),
                    (0xA16207, 0xEAB308),
                    (0x0F766E, 0x14B8A6),
                    (0x1D4ED8, 0x3B82F6),
                ];
                let slot = (hash as usize) % DARK_FALLBACK.len();
                if dark {
                    let (ink, wash) = DARK_FALLBACK[slot];
                    hex_pair(ink, wash, 0.15)
                } else {
                    let (ink, wash) = LIGHT_FALLBACK[slot];
                    hex_pair(ink, wash, 0.11)
                }
            }
        },
    }
}

fn ext_badge(
    text: SharedString,
    colors: (Hsla, Hsla),
    look: &Look,
    lit: bool,
    hidden: bool,
) -> Div {
    let (ink, fill) = if lit {
        (look.selection_text, look.selection_text.opacity(0.18))
    } else {
        colors
    };
    let size = ext_font_size(look.text);
    div()
        .flex_none()
        .ml(px(EXT_GAP))
        .px(px(EXT_PAD_X))
        .py(px(EXT_PAD_Y))
        .rounded(px(EXT_RADIUS))
        .bg(fill)
        .font(look.tag_font_prop.clone())
        .text_size(px(size))
        .line_height(px((size + 2.).round()))
        .text_color(ink)
        .whitespace_nowrap()
        .when(hidden, |pill| pill.opacity(0.55))
        .child(text)
}

fn tag_badge(
    text: SharedString,
    colors: (Hsla, Hsla),
    look: &Look,
    lit: bool,
    hidden: bool,
    tabular: bool,
) -> Div {
    let (ink, fill) = if lit {
        (look.selection_text, look.selection_text.opacity(0.18))
    } else {
        colors
    };
    let size = tag_font_size(look.text);
    let font = if tabular {
        look.tag_font.clone()
    } else {
        look.tag_font_prop.clone()
    };
    div()
        .max_w_full()
        .px(px(TAG_PAD_X))
        .py(px(TAG_PAD_Y))
        .rounded(px(TAG_RADIUS))
        .bg(fill)
        .font(font)
        .text_size(px(size))
        .line_height(px((size + 2.).round()))
        .text_color(ink)
        .whitespace_nowrap()
        .overflow_hidden()
        .text_ellipsis()
        .when(hidden, |pill| pill.opacity(0.55))
        .child(text)
}

fn detail_cell(spec: &ColumnSpec, drawn: &Drawn, detail: Hsla) -> Div {
    let (line, look) = (&drawn.line, &drawn.look);
    let cell = div()
        .w(px(spec.width))
        .h_full()
        .flex_none()
        .flex()
        .items_center()
        .text_color(detail);
    match spec.column {
        Column::Name => cell,
        Column::Size => {
            let shown = line.row.size_shown(look.sizes);
            let cell = cell
                .pl(px(CELL_PAD))
                .pr(px(CELL_TRAIL))
                .justify_end()
                .whitespace_nowrap()
                .overflow_hidden();
            if shown.as_ref() == "--" {
                cell.font(look.dates.clone()).child(shown)
            } else {
                let colors = size_pair(line.row.bytes, look.dark);
                cell.child(tag_badge(
                    shown,
                    colors,
                    look,
                    drawn.lit(),
                    line.row.hidden,
                    true,
                ))
            }
        }
        column => {
            let cell = cell
                .pl(px(CELL_PAD))
                .pr(px(CELL_TRAIL))
                .whitespace_nowrap()
                .overflow_hidden();
            match column {
                column if column.dated() => match line.row.date(column) {
                    Some(at) => {
                        let tag_text = tag_font_size(look.text);
                        let room = (spec.width - CELL_PAD - CELL_TRAIL - 2. * TAG_PAD_X - 2.).max(24.);
                        let style = date_style(room, tag_text, look.relative);
                        let text = list_date(at, style, look.relative);
                        let colors = date_pair(at, look.day, look.dark);
                        cell.child(tag_badge(
                            text,
                            colors,
                            look,
                            drawn.lit(),
                            line.row.hidden,
                            style >= 2,
                        ))
                    }
                    None => cell.child(SharedString::new_static("--")),
                },
                Column::Kind => cell.text_ellipsis_middle().child(kind_text(
                    &line.row.kind,
                    spec.width - 20.,
                    look.text,
                )),
                column => cell.text_ellipsis().child(detail_text(&line.row, column)),
            }
        }
    }
}

fn name_text_w(line: &Line, look: &Look, window: &Window) -> f32 {
    thread_local! {
        static WIDTHS: RefCell<HashMap<(SharedString, u32), f32>> = RefCell::new(HashMap::new());
    }
    let key = (line.row.display.clone(), look.text.to_bits());
    let known = WIDTHS.with_borrow(|widths| widths.get(&key).copied());
    known.unwrap_or_else(|| {
        let width = text_width(window, key.0.clone(), px(look.text));
        WIDTHS.with_borrow_mut(|widths| {
            if widths.len() >= WIDTHS_HELD {
                widths.clear();
            }
            widths.insert(key, width);
        });
        width
    })
}

fn drop_band(line: &Line, look: &Look, window: &Window) -> (f32, f32) {
    let name = name_prefix(line, look.icon) + name_text_w(line, look, window) + LABEL_GAP;
    (indent(line), name.min(look.name_w))
}

fn painted(drawn: &Drawn, rename: Option<AnyElement>) -> Div {
    let look = &drawn.look;
    let over = drawn.selected && look.focused;
    let detail = drawn.dim().unwrap_or(if drawn.lit() {
        look.selection_detail
    } else {
        look.secondary
    });
    let fill = match (drawn.selected, drawn.at % 2 == 1) {
        (true, _) => Some((look.selection, drawn.run)),
        (false, true) => Some((look.stripe, Run::default())),
        (false, false) => None,
    };
    div()
        .size_full()
        .relative()
        .flex()
        .items_center()
        .children(fill.map(|(fill, run)| pill(fill, run, look.bleed)))
        .children(
            drawn
                .dropping
                .map(|fill| pill(fill, Run::default(), look.bleed)),
        )
        .children(drawn.ring.then(|| {
            let colour = if over {
                look.selection_text
            } else {
                look.selection
            };
            let (inset, radius) = edge(look.bleed);
            let outset = if look.bleed { -1. } else { 0. };
            menu_ring(
                colour,
                (inset + outset, outset),
                radius,
                (drawn.run.above, drawn.run.join.is_some()),
                over,
            )
        }))
        .child(name_cell(drawn, rename))
        .children(
            look.columns
                .iter()
                .map(|spec| detail_cell(spec, drawn, detail)),
        )
        .child(div().w(px(PANE_INSET)).flex_none())
}

fn row(
    line: &Line,
    at: usize,
    run: Run,
    look: &Rc<Look>,
    marks: &Marks,
    window: &Window,
    cx: &mut App,
) -> AnyElement {
    let selected = marks.selected.contains(&line.key);
    let dropping = (marks.dropping.as_ref() == Some(&line.key)).then(|| {
        if marks.springing.as_ref() == Some(&line.key) {
            flashed(look.selection)
        } else {
            look.selection
        }
    });
    let ring = marks
        .menu_row
        .as_ref()
        .is_some_and(|row| *row == line.key || (selected && marks.selected.contains(row)));
    let cursor = marks.cursor.as_ref() == Some(&line.key);
    let tags = row_tags(&line.key);
    let dots = if tags.is_empty() {
        0.
    } else {
        tag_dots_w(&tags) + TAG_DOTS_GAP
    };
    let ext_w = split_name_ext(&line.row)
        .1
        .map_or(0., |ext| ext_badge_w(ext.len(), look.text));
    let in_drive = crate::drive::has_row_actions(std::path::Path::new(line.key.as_ref()));
    let hovered_drive = in_drive && marks.hovered_drive.as_ref() == Some(&line.key);
    let drive_feedback = marks
        .drive_feedback
        .as_ref()
        .and_then(|(key, kind)| (key == &line.key).then_some(*kind));
    let show_drive_qa = in_drive && (hovered_drive || selected || drive_feedback.is_some());
    let drive_qa_w = if show_drive_qa {
        crate::chrome::drive_banner::drive_quick_actions_width(
            line.row.opens.is_some(),
            line.row.dataless,
            &line.key,
        )
    } else {
        0.
    };
    let room = look.name_w - name_prefix(line, look.icon) - dots - ext_w - drive_qa_w;
    let drawn = Drawn {
        pane_id: marks.pane_id,
        line: line.clone(),
        at,
        run: if selected || ring {
            run
        } else {
            Run::default()
        },
        look: look.clone(),
        selected,
        ring,
        dropping,
        tags,
        art: list_art(&line.row, look.icon, look.scale, look.previews),
        anchor: cursor.then(|| marks.ql_icon.clone()),
        open: marks.expanded.contains(&line.key),
        clipped: name_text_w(line, look, window) > room,
        in_drive,
        hovered_drive,
        drive_feedback,
        this: marks.this.clone(),
    };
    let renaming = marks.renaming.as_ref() == Some(&line.key);
    let uploading = crate::drive_sync::file_state_for(&line.key).is_some();
    // During live split/column dragging, render rows directly instead of churning
    // 50+ RowPaint entity updates + uncached AnyView dispatches on every pixel.
    if marks.live_resize
        || renaming
        || uploading
        || show_drive_qa
        || (cursor && marks.anchor_held)
    {
        let rename = renaming.then(|| {
            rename_field(
                line,
                at,
                marks.typed_ahead.as_deref(),
                marks.rename_draft.as_ref(),
                marks.this.clone(),
            )
            .into_any_element()
        });
        return shell(&drawn, painted(&drawn, rename), window);
    }
    marks.faces.borrow_mut().view(drawn, cx)
}

fn shell(drawn: &Drawn, pixels: Div, window: &Window) -> AnyElement {
    let (line, look, this) = (&drawn.line, &drawn.look, &drawn.this);
    let row = div()
        .id(("ng.finder.row", pane_slot(drawn.pane_id, drawn.at)))
        .w_full()
        .h(px(look.row_h))
        .relative()
        .font_family(tokens::system_font_family())
        .text_size(px(look.text))
        .text_color(if drawn.selected || drawn.dropping.is_some() {
            look.selection_text
        } else {
            look.label
        })
        .when(drawn.in_drive, |row| {
            let this = this.clone();
            let key = line.key.clone();
            row.on_hover(move |hovered, _, cx| {
                let hovered = *hovered;
                let key = key.clone();
                this.update(cx, |demo, cx| {
                    let changed = if hovered {
                        if demo.hovered_drive_row.as_ref() != Some(&key) {
                            demo.hovered_drive_row = Some(key);
                            true
                        } else {
                            false
                        }
                    } else if demo.hovered_drive_row.as_ref() == Some(&key) {
                        demo.hovered_drive_row = None;
                        true
                    } else {
                        false
                    };
                    if changed {
                        cx.notify();
                    }
                })
                .ok();
            })
        })
        .child(pixels)
        .children(
            (line.row.discloses && line.row.readable && !look.searching).then(|| twist(drawn)),
        )
        .on_mouse_down(MouseButton::Left, pick_on_press(line, this.clone()))
        .on_click(pick_on_click(line, this.clone()))
        .on_drag(
            RowDrag {
                key: line.key.clone(),
                from: this.clone(),
            },
            {
                let (line, look, art) = (line.clone(), look.clone(), drawn.art.clone());
                move |_, _, _, cx| {
                    cx.new(|_| RowGhost {
                        line: line.clone(),
                        art: Some(art.clone()),
                        left: indent(&line),
                        icon: look.icon,
                        gap: label_gap(look.icon),
                        width: look.name_w - name_prefix(&line, look.icon),
                        text: look.text,
                        row_h: look.row_h,
                        fill: look.selection,
                        ink: look.selection_text,
                    })
                }
            },
        );
    match line.row.opens {
        Some(into) => {
            let band = Some(drop_band(line, look, window));
            folder_drop(row, &line.key, into, band, this.clone()).into_any_element()
        }
        None => row.into_any_element(),
    }
}

fn group_title(title: SharedString, look: &Look) -> Div {
    div()
        .h(px(look.row_h))
        .w(px(look.name_w))
        .flex()
        .items_end()
        .pb(px(2.))
        .pl(px(BAND_INSET))
        .child(
            div()
                .text_color(look.secondary)
                .text_size(tokens::small_system_font_size())
                .font_weight(FontWeight::BOLD)
                .child(title),
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn size_tiers_map_large_files_to_red_and_small_to_muted() {
        assert_eq!(size_tier(2_500_000_000), SizeTier::Huge);
        assert_eq!(size_tier(1_000_000_000), SizeTier::Huge);
        assert_eq!(size_tier(250_000_000), SizeTier::Large);
        assert_eq!(size_tier(25_000_000), SizeTier::Medium);
        assert_eq!(size_tier(2_500_000), SizeTier::Small);
        assert_eq!(size_tier(250_000), SizeTier::Tiny);
        assert_eq!(size_tier(12_000), SizeTier::Micro);
    }

    #[test]
    fn date_tiers_distinguish_recent_from_older_items() {
        let day = 800_000_000.;
        assert_eq!(date_tier(day + 3_600., day), DateTier::Today);
        assert_eq!(date_tier(day, day), DateTier::Today);
        assert_eq!(date_tier(day - 1., day), DateTier::Yesterday);
        assert_eq!(date_tier(day - DAY_SECS, day), DateTier::Yesterday);
        assert_eq!(date_tier(day - 3. * DAY_SECS, day), DateTier::Week);
        assert_eq!(date_tier(day - 14. * DAY_SECS, day), DateTier::Month);
        assert_eq!(date_tier(day - 120. * DAY_SECS, day), DateTier::Year);
        assert_eq!(date_tier(day - 400. * DAY_SECS, day), DateTier::Older);
    }

    #[test]
    fn file_extension_extracts_valid_extensions_and_skips_dotfiles_and_numbers() {
        assert_eq!(file_extension("clip.mp4"), Some("mp4"));
        assert_eq!(file_extension("Track 01.WAV"), Some("WAV"));
        assert_eq!(file_extension(".eslintrc.json"), Some("json"));
        assert_eq!(file_extension("archive.7z"), Some("7z"));
        assert_eq!(file_extension(".gitignore"), None);
        assert_eq!(file_extension("README"), None);
        assert_eq!(file_extension("build.42"), None);
        assert_eq!(file_extension("file.has space"), None);
    }

    #[test]
    fn extension_colors_give_red_for_mp4_and_distinct_greens_for_mp3_and_wav() {
        use crate::data::Face;
        let mp4 = ext_pair("mp4", Face::Movie, true).0;
        let mp3 = ext_pair("mp3", Face::Audio, true).0;
        let wav = ext_pair("wav", Face::Audio, true).0;
        // mp4 should be red (hue near 0/1); mp3 and wav should be distinct greens.
        assert!(mp4.h > 0.9 || mp4.h < 0.06, "mp4 hue {:?}", mp4.h);
        assert!(mp3.h > 0.30 && mp3.h < 0.50, "mp3 hue {:?}", mp3.h);
        assert!(wav.h > 0.30 && wav.h < 0.50, "wav hue {:?}", wav.h);
        assert_ne!(mp3, wav);
    }
}
