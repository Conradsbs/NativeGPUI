use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use finder_fs::ops::Op;
use gpui::{
    App, Div, DragMoveEvent, ExternalPaths, Hsla, Pixels, Point, SharedString, Stateful, Task,
    WeakEntity, Window, div, prelude::*, px,
};
use native_gpui::tokens::{self, Symbol};
use objc2_foundation::{NSNumber, NSString, NSUserDefaults};

use crate::app::FinderDemo;
use crate::art::Art;
use crate::chrome::path_bar::{CRUMB_ICON, ICON_LEAD, LABEL_INSET, LABEL_LEAD, PATH_H};
use crate::data::{Line, split_key};
use crate::ops::After;
use crate::view::{COLUMN_VIEW, ICON_VIEW};
use crate::views::list::TWIST_W;

const SPRING_FLOOR: f32 = 0.2;
const SPRING_NONE: f32 = 0.15;
const SPRING_DELAY: f32 = 0.5;

const FLASH: Duration = Duration::from_millis(100);
const FLASHES: u32 = 3;
const FLASH_DIM: f32 = 0.83;

/// Finder ignores a drop until the press has travelled this far; gpui starts a drag at 2.
const DRAG_START: f64 = 7.;

pub(crate) const GHOST_ALPHA: f32 = 0.7;
const GHOST_PAD: f32 = 4.;
const GHOST_RADIUS: f32 = 4.;

#[derive(Clone)]
pub(crate) struct RowDrag {
    pub(crate) key: SharedString,
    pub(crate) from: WeakEntity<FinderDemo>,
}

/// Marker for the split view's divider drag; carries no files.
pub(crate) struct SplitDrag;

pub(crate) trait Grabbed: 'static {
    fn source(&self) -> Option<&WeakEntity<FinderDemo>> {
        None
    }
    fn carries(&self, selected: &HashSet<SharedString>, key: &SharedString) -> bool;
    fn can_drop_into(&self, selected: &HashSet<SharedString>, into: &str) -> bool;
    fn keys(&self, selected: &HashSet<SharedString>) -> Vec<SharedString>;
    fn wandered(&self, window: &Window, pressed_at: Point<Pixels>) -> bool;
}

fn key_can_drop_into(key: &str, into: &str) -> bool {
    split_key(key).is_some_and(|(dir, _)| dir != into)
        || (into == crate::locations::AIRDROP && Path::new(key).is_absolute())
}

pub(crate) trait KeyDrag: 'static {
    fn key(&self) -> &SharedString;
    fn from(&self) -> &WeakEntity<FinderDemo>;
}

impl KeyDrag for RowDrag {
    fn key(&self) -> &SharedString {
        &self.key
    }

    fn from(&self) -> &WeakEntity<FinderDemo> {
        &self.from
    }
}

impl<D: KeyDrag> Grabbed for D {
    fn source(&self) -> Option<&WeakEntity<FinderDemo>> {
        Some(self.from())
    }

    fn carries(&self, selected: &HashSet<SharedString>, key: &SharedString) -> bool {
        if selected.contains(self.key()) {
            selected.iter().any(|held| under(key, held))
        } else {
            under(key, self.key())
        }
    }

    fn can_drop_into(&self, selected: &HashSet<SharedString>, into: &str) -> bool {
        if selected.contains(self.key()) {
            selected.iter().any(|key| key_can_drop_into(key, into))
        } else {
            key_can_drop_into(self.key(), into)
        }
    }

    fn keys(&self, selected: &HashSet<SharedString>) -> Vec<SharedString> {
        if selected.contains(self.key()) {
            crate::select::outermost(selected.iter().cloned().collect())
        } else {
            vec![self.key().clone()]
        }
    }

    fn wandered(&self, window: &Window, pressed_at: Point<Pixels>) -> bool {
        (window.mouse_position() - pressed_at).magnitude() >= DRAG_START
    }
}

impl Grabbed for ExternalPaths {
    fn carries(&self, _: &HashSet<SharedString>, key: &SharedString) -> bool {
        let key = Path::new(key.as_ref());
        self.paths().iter().any(|held| key.starts_with(held))
    }

    fn can_drop_into(&self, _: &HashSet<SharedString>, into: &str) -> bool {
        self.paths().iter().any(|path| {
            let key = path.to_string_lossy();
            key_can_drop_into(&key, into)
        })
    }

    fn keys(&self, _: &HashSet<SharedString>) -> Vec<SharedString> {
        crate::select::outermost(
            self.paths()
                .iter()
                .map(|path| SharedString::from(path.to_string_lossy().into_owned()))
                .collect(),
        )
    }

    fn wandered(&self, _: &Window, _: Point<Pixels>) -> bool {
        true
    }
}

fn under(key: &str, held: &str) -> bool {
    Path::new(key).starts_with(held)
}

#[derive(Clone, Copy)]
pub(crate) enum Lit {
    Drawn,
    Outline(Hsla),
}

pub(crate) fn flashed(fill: Hsla) -> Hsla {
    Hsla {
        l: fill.l * FLASH_DIM,
        ..fill
    }
}

pub(crate) fn carried_for<D: Grabbed>(
    grab: &D,
    fallback: &WeakEntity<FinderDemo>,
    cx: &App,
) -> Arc<HashSet<SharedString>> {
    grab.source()
        .unwrap_or(fallback)
        .upgrade()
        .map(|demo| demo.read(cx).selected.snapshot())
        .unwrap_or_default()
}

pub(crate) fn pressed_at_for<D: Grabbed>(
    grab: &D,
    fallback: &WeakEntity<FinderDemo>,
    cx: &App,
) -> Point<Pixels> {
    grab.source()
        .unwrap_or(fallback)
        .upgrade()
        .map(|demo| demo.read(cx).pressed_at)
        .unwrap_or_default()
}

pub(crate) fn drop_hover<D: Grabbed>(
    target: Stateful<Div>,
    key: SharedString,
    into: &'static str,
    band: Option<(f32, f32)>,
    this: WeakEntity<FinderDemo>,
) -> Stateful<Div> {
    target.on_drag_move(move |event: &DragMoveEvent<D>, _, cx| {
        let at = event.event.position;
        let inside = event.bounds.contains(&at);
        if !inside {
            let active = this
                .upgrade()
                .is_some_and(|demo| demo.read(cx).drop_row() == Some(&key));
            if !active {
                return;
            }
            this.update(cx, |demo: &mut FinderDemo, cx| {
                demo.hover_folder(&key, into, None, cx);
            })
            .ok();
            return;
        }
        let selected = carried_for(event.drag(cx), &this, cx);
        let over = (!event.drag(cx).carries(&selected, &key))
            .then(|| match band {
                Some((twist, name)) => {
                    let twist = event.bounds.left() + px(twist);
                    (at.x > twist - px(TWIST_W) && at.x <= event.bounds.left() + px(name))
                        .then(|| at.x <= twist)
                }
                None => Some(false),
            })
            .flatten();
        if over.is_none()
            && !this
                .upgrade()
                .is_some_and(|demo| demo.read(cx).drop_row() == Some(&key))
        {
            return;
        }
        this.update(cx, |demo: &mut FinderDemo, cx| {
            let over = over.filter(|_| !demo.beneath_pane(at));
            demo.hover_folder(&key, into, over, cx);
        })
        .ok();
    })
}

pub(crate) fn drop_lands<D: Grabbed>(
    target: Stateful<Div>,
    key: SharedString,
    into: &'static str,
    lit: Lit,
    this: WeakEntity<FinderDemo>,
) -> Stateful<Div> {
    let target = match lit {
        Lit::Outline(edge) => target.drag_over::<D>({
            let key = key.clone();
            let this = this.clone();
            move |style, grab: &D, _, cx| {
                if !grab.carries(&carried_for(grab, &this, cx), &key) {
                    style.border_color(edge)
                } else {
                    style
                }
            }
        }),
        Lit::Drawn => target,
    };
    target
        .can_drop({
            let key = key.clone();
            let this = this.clone();
            move |value, window, cx| {
                let Some(grab) = value.downcast_ref::<D>() else {
                    return true;
                };
                let selected = carried_for(grab, &this, cx);
                if grab.carries(&selected, &key) {
                    return false;
                }
                if matches!(lit, Lit::Drawn) {
                    let hovered = this
                        .upgrade()
                        .is_some_and(|demo| demo.read(cx).drop_row() == Some(&key));
                    if !hovered {
                        return false;
                    }
                }
                let pressed_at = pressed_at_for(grab, &this, cx);
                grab.wandered(window, pressed_at)
            }
        })
        .on_drop(move |grab: &D, window: &mut Window, cx| {
            let carried = carried_for(grab, &this, cx);
            if grab.carries(&carried, &key) {
                return;
            }
            let pressed_at = pressed_at_for(grab, &this, cx);
            if !grab.wandered(window, pressed_at) {
                return;
            }
            let keys = grab.keys(&carried);
            this.update(cx, |demo: &mut FinderDemo, cx| {
                let elsewhere = matches!(lit, Lit::Drawn) && demo.drop_row() != Some(&key);
                if elsewhere {
                    return;
                }
                demo.spring = None;
                demo.pane_drop_hover = false;
                demo.drop_into(into, &keys, cx);
                cx.notify();
            })
            .ok();
        })
}

pub(crate) fn drop_target<D: Grabbed>(
    target: Stateful<Div>,
    key: SharedString,
    into: &'static str,
    band: Option<(f32, f32)>,
    lit: Lit,
    this: WeakEntity<FinderDemo>,
) -> Stateful<Div> {
    let target = drop_lands::<D>(target, key.clone(), into, lit, this.clone());
    drop_hover::<D>(target, key, into, band, this)
}

pub(crate) struct Spring {
    key: SharedString,
    into: &'static str,
    twist: bool,
    since: Instant,
    forced: bool,
    spent: bool,
    timer: Option<Task<()>>,
}

impl Spring {
    fn delay(&self) -> Option<Duration> {
        match (self.spent, self.forced) {
            (true, _) => None,
            (_, true) => Some(Duration::ZERO),
            _ => springing_delay(),
        }
    }

    fn flash(&self) -> Option<u32> {
        let held = self.since.elapsed().checked_sub(self.delay()?)?;
        Some((held.as_millis() / FLASH.as_millis()) as u32)
    }

    fn next_wake(&self) -> Option<Duration> {
        let delay = self.delay()?;
        let elapsed = self.since.elapsed();
        if let Some(wait) = delay.checked_sub(elapsed) {
            return Some(wait);
        }
        let flash = ((elapsed - delay).as_millis() / FLASH.as_millis()) as u32;
        if flash >= FLASHES {
            return None;
        }
        let next = delay + FLASH * (flash + 1);
        Some(next.saturating_sub(elapsed).max(Duration::from_millis(1)))
    }
}

fn springing_delay() -> Option<Duration> {
    static DELAY: OnceLock<Option<Duration>> = OnceLock::new();
    *DELAY.get_or_init(|| {
        if global_default("com.apple.springing.enabled").as_deref() == Some("0") {
            return None;
        }
        let delay: f32 = global_default("com.apple.springing.delay")
            .and_then(|delay| delay.parse().ok())
            .unwrap_or(SPRING_DELAY);
        let held = if delay < SPRING_NONE {
            SPRING_FLOOR + delay + FLASH.as_secs_f32() * FLASHES as f32
        } else {
            SPRING_FLOOR + delay
        };
        // A user default: it can be negative or infinite.
        Duration::try_from_secs_f32(held)
            .ok()
            .or(Some(Duration::from_secs_f32(SPRING_FLOOR + SPRING_DELAY)))
    })
}

fn global_default(key: &str) -> Option<String> {
    let value = NSUserDefaults::standardUserDefaults().objectForKey(&NSString::from_str(key))?;
    match value.downcast::<NSNumber>() {
        Ok(number) => Some(number.stringValue().to_string()),
        Err(value) => Some(value.downcast::<NSString>().ok()?.to_string()),
    }
}

pub(crate) struct DragGhost;

impl Render for DragGhost {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}

pub(crate) struct RowGhost {
    pub(crate) line: Line,
    pub(crate) art: Option<Art>,
    pub(crate) left: f32,
    pub(crate) icon: f32,
    pub(crate) gap: f32,
    pub(crate) width: f32,
    pub(crate) text: f32,
    pub(crate) row_h: f32,
    pub(crate) fill: Hsla,
    pub(crate) ink: Hsla,
}

impl Render for RowGhost {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let row = &self.line.row;
        div()
            .h(px(self.row_h))
            .pl(px(self.left))
            .flex()
            .items_center()
            .font_family(tokens::system_font_family())
            .text_size(px(self.text))
            .opacity(GHOST_ALPHA)
            .when_some(self.art.as_ref().filter(|_| self.icon > 0.), |ghost, art| {
                ghost.child(art.element(self.icon))
            })
            .child(
                div()
                    .ml(px(self.gap - GHOST_PAD))
                    .px(px(GHOST_PAD))
                    .max_w(px(self.width + 2. * GHOST_PAD))
                    .rounded(px(GHOST_RADIUS))
                    .bg(self.fill)
                    .text_color(self.ink)
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis_middle()
                    .child(row.display.clone()),
            )
    }
}

pub(crate) struct CrumbGhost {
    pub(crate) icon: Option<Symbol>,
    pub(crate) name: SharedString,
    pub(crate) fill: Hsla,
    pub(crate) ink: Hsla,
}

impl Render for CrumbGhost {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .h(px(PATH_H))
            .pl(px(ICON_LEAD))
            .flex()
            .items_center()
            .font_family(tokens::system_font_family())
            .text_size(tokens::small_system_font_size())
            .opacity(GHOST_ALPHA)
            .child(
                div()
                    .size(px(CRUMB_ICON))
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .children(self.icon.as_ref().map(Symbol::img)),
            )
            .child(
                div()
                    .ml(px(LABEL_LEAD + LABEL_INSET - GHOST_PAD))
                    .px(px(GHOST_PAD))
                    .rounded(px(GHOST_RADIUS))
                    .bg(self.fill)
                    .text_color(self.ink)
                    .whitespace_nowrap()
                    .child(self.name.clone()),
            )
    }
}

impl FinderDemo {
    fn beneath_pane(&self, at: Point<Pixels>) -> bool {
        at.x >= self.viewport.width - self.metrics().right
    }

    fn hover_folder(
        &mut self,
        key: &SharedString,
        into: &'static str,
        over: Option<bool>,
        cx: &mut Context<Self>,
    ) {
        let held = self.spring.as_mut().filter(|spring| spring.key == *key);
        match (over, held) {
            // A sprung row keeps its hold through the relayout its own disclosure causes.
            (_, Some(spring)) if spring.spent => return,
            (Some(twist), Some(spring)) => {
                spring.twist = twist;
                return;
            }
            (Some(twist), None) => {
                self.spring = Some(Spring {
                    key: key.clone(),
                    into,
                    twist,
                    since: Instant::now(),
                    forced: false,
                    spent: false,
                    timer: None,
                })
            }
            (None, Some(_)) => self.spring = None,
            (None, None) => return,
        }
        cx.notify();
    }

    pub(crate) fn spring_tick(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !cx.has_active_drag() {
            if self.spring.is_some() {
                self.spring = None;
            }
            if self.pane_drop_hover {
                self.pane_drop_hover = false;
            }
        }
        let Some(spring) = &mut self.spring else {
            return;
        };
        if spring.delay().is_none() {
            return;
        }
        if let Some(wait) = spring.next_wake() {
            if spring.timer.is_none() {
                spring.timer = Some(cx.spawn(async move |this, cx| {
                    cx.background_executor().timer(wait).await;
                    this.update(cx, |this, cx| {
                        if let Some(spring) = &mut this.spring {
                            spring.timer = None;
                        }
                        cx.notify();
                    })
                    .ok();
                }));
            }
            return;
        }
        spring.spent = true;
        spring.timer = None;
        let (key, into, twist) = (spring.key.clone(), spring.into, spring.twist);
        if twist {
            self.disclose(&key, true);
            cx.notify();
        } else if self.view == COLUMN_VIEW {
            self.column_open(&key, window, cx);
        } else {
            self.go(into, window, cx);
        }
    }

    pub(crate) fn drop_fill(&self, key: &SharedString, fill: Hsla) -> Option<Hsla> {
        let hold = self.spring.as_ref()?;
        (hold.key == *key).then(|| {
            if self.spring_flash() == Some(key) {
                flashed(fill)
            } else {
                fill
            }
        })
    }

    pub(crate) fn drop_row(&self) -> Option<&SharedString> {
        Some(&self.spring.as_ref()?.key)
    }

    pub(crate) fn spring_flash(&self) -> Option<&SharedString> {
        let spring = self.spring.as_ref()?;
        (spring.flash()? % 2 == 0).then_some(&spring.key)
    }

    pub(crate) fn spring_now(&mut self, cx: &mut Context<Self>) {
        if let Some(spring) = &mut self.spring {
            spring.since = Instant::now();
            spring.forced = true;
            spring.timer = None;
            cx.notify();
        }
    }

    pub(crate) fn cancel_drag(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if !cx.stop_active_drag(window) {
            return false;
        }
        self.spring = None;
        cx.notify();
        true
    }

    fn drag_files(&self, paths: Vec<PathBuf>, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let trash = finder_fs::volumes::standard(finder_fs::volumes::Standard::Trash);
        if !trashable(&paths, trash.as_deref()) {
            return native_gpui::sidebar::drag_files(window, &paths);
        }
        let (this, app, doomed) = (cx.weak_entity(), cx.to_async(), paths.clone());
        native_gpui::sidebar::drag_files_deletable(window, &paths, move || {
            app.spawn(async move |cx| {
                this.update(cx, |this, cx| {
                    this.deselect();
                    this.run_op(Op::Trash(doomed), After::Nothing, cx)
                })
                .ok();
            })
            .detach();
        })
    }

    pub(crate) fn hand_off_drag<D: Grabbed>(
        &mut self,
        event: &DragMoveEvent<D>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let ours = event
            .drag(cx)
            .source()
            .is_none_or(|source| *source == cx.entity().downgrade());
        let at = event.event.position;
        self.update_pane_drop_hover(event, cx);
        if !ours {
            return;
        }
        let size = window.viewport_size();
        let outside = at.x < px(0.) || at.y < px(0.) || at.x >= size.width || at.y >= size.height;
        let sidebar_left = if self.in_pane {
            self.above
                .as_ref()
                .and_then(WeakEntity::upgrade)
                .map_or(px(0.), |host| host.read(cx).sidebar_metrics().left)
        } else {
            self.metrics().left
        };
        if at.x >= sidebar_left && !outside {
            return;
        }
        let keys = event.drag(cx).keys(&self.selected.snapshot());
        let handed = if keys.iter().any(|key| crate::remote::is_remote(key)) {
            self.drag_out(&keys, window, cx)
        } else {
            let paths = keys.iter().map(|key| PathBuf::from(key.as_ref())).collect();
            self.drag_files(paths, window, cx)
        };
        if handed {
            cx.stop_active_drag(window);
        }
    }

    pub(crate) fn drag_source_state<D: Grabbed>(
        &self,
        grab: &D,
        cx: &Context<Self>,
    ) -> (Arc<HashSet<SharedString>>, Point<Pixels>, bool) {
        let mine = cx.entity().downgrade();
        match grab.source() {
            Some(source) if *source != mine => {
                let Some(src) = source.upgrade() else {
                    return (Arc::default(), Point::default(), false);
                };
                let src = src.read(cx);
                (src.selected.snapshot(), src.pressed_at, false)
            }
            _ => (self.selected.snapshot(), self.pressed_at, true),
        }
    }

    fn can_accept_pane_drop<D: Grabbed>(&self, grab: &D, cx: &Context<Self>) -> bool {
        let into = self.here();
        if into != crate::locations::AIRDROP && crate::locations::is_location(into) {
            return false;
        }
        let (selected, _, same_pane) = self.drag_source_state(grab, cx);
        if same_pane && self.view == ICON_VIEW {
            return false;
        }
        if grab.carries(&selected, &SharedString::new_static(into)) {
            return false;
        }
        grab.can_drop_into(&selected, into)
    }

    fn update_pane_drop_hover<D: Grabbed>(
        &mut self,
        event: &DragMoveEvent<D>,
        cx: &mut Context<Self>,
    ) {
        let at = event.event.position;
        let over = event.bounds.contains(&at)
            && at.x >= self.metrics().left
            && !self.beneath_pane(at)
            && self.spring.is_none()
            && self.can_accept_pane_drop(event.drag(cx), cx);
        if self.pane_drop_hover != over {
            self.pane_drop_hover = over;
            cx.notify();
        }
    }

    pub(crate) fn drag_dropped<D: Grabbed>(
        &mut self,
        grab: &D,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.pane_drop_hover = false;
        if window.mouse_position().x < self.metrics().left {
            return;
        }
        let (selected, pressed_at, same_pane) = self.drag_source_state(grab, cx);
        if !grab.wandered(window, pressed_at) {
            return;
        }
        let into = self
            .spring
            .take()
            .map_or_else(|| self.here(), |spring| spring.into);
        let duplicate = crate::ops::clipboard::option_held();
        if same_pane && self.view == ICON_VIEW && into == self.here() && !duplicate {
            return;
        }
        if grab.carries(&selected, &SharedString::new_static(into)) {
            return;
        }
        let keys = grab.keys(&selected);
        if into == crate::locations::AIRDROP {
            let paths: Vec<PathBuf> = keys
                .iter()
                .map(|key| PathBuf::from(key.as_ref()))
                .filter(|path| path.is_absolute())
                .collect();
            self.airdrop_paths(&paths);
            return;
        }
        if crate::locations::is_location(into) {
            return;
        }
        if self.view == ICON_VIEW && into == self.here() && !duplicate {
            self.land_icons(&keys, window.mouse_position());
        }
        self.drop_into(into, &keys, cx);
        cx.notify();
    }

    pub(crate) fn files_dropped(
        &mut self,
        dropped: &ExternalPaths,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if window.mouse_position().x < self.metrics().left {
            return;
        }
        let into = self
            .spring
            .as_ref()
            .map_or_else(|| self.here(), |spring| spring.into);
        if into == crate::locations::AIRDROP {
            self.airdrop_paths(dropped.paths());
            return;
        }
        if crate::locations::is_location(into) {
            return;
        }
        let keys = dropped.keys(&self.selected.snapshot());
        if self.view == ICON_VIEW && into == self.here() {
            self.land_icons(&keys, window.mouse_position());
        }
        self.drop_into(into, &keys, cx);
        cx.notify();
    }

    pub(crate) fn move_to(
        &mut self,
        items: Vec<PathBuf>,
        into: &'static str,
        copy: bool,
        cx: &mut Context<Self>,
    ) {
        let items: Vec<PathBuf> = items
            .into_iter()
            .filter(|item| split_key(&item.to_string_lossy()).is_some_and(|(dir, _)| dir != into))
            .collect();
        if items.is_empty() {
            return;
        }
        let remote = crate::remote::is_remote(into)
            || items
                .iter()
                .any(|item| crate::remote::is_remote(&item.to_string_lossy()));
        let into = PathBuf::from(into);
        let same = items
            .iter()
            .all(|item| crate::remote::same_server(item, &into));
        let op = if !copy && (!remote || same) {
            Op::Move { items, into }
        } else {
            Op::Copy { items, into }
        };
        self.run_op(op, After::Select, cx);
    }

    /// A drop moves what it carries, wherever it lands; Option held as it lands copies instead
    /// (a duplicate when it lands in its own folder), as does a source that only offers a copy.
    pub(crate) fn drop_into(
        &mut self,
        into: &'static str,
        keys: &[SharedString],
        cx: &mut Context<Self>,
    ) {
        let copy = crate::ops::clipboard::option_held() || !native_gpui::drop_allows_move();
        if crate::remote::is_remote(into) || keys.iter().any(|key| crate::remote::is_remote(key)) {
            let items = keys
                .iter()
                .filter(|key| {
                    crate::remote::is_remote(key) || Path::new(key.as_ref()).is_absolute()
                })
                .map(|key| PathBuf::from(key.as_ref()))
                .collect();
            return self.move_to(items, into, copy, cx);
        }
        // A web link dragged from a browser arrives as its URL, not as a file.
        let items = keys
            .iter()
            .map(|key| PathBuf::from(key.as_ref()))
            .filter(|path| path.is_absolute())
            .collect();
        self.transfer_local(items, PathBuf::from(into), copy, cx);
    }

    /// Moves `items` into `into`, or copies them when `copy` is set or the item can't leave
    /// where it is (a read-only volume); a copy into the item's own folder duplicates it.
    pub(crate) fn transfer_local(
        &mut self,
        items: Vec<PathBuf>,
        into: PathBuf,
        copy: bool,
        cx: &mut Context<Self>,
    ) {
        let sorted = cx.background_executor().spawn({
            let into = into.clone();
            async move { sort_transfer(items, &into, copy, removable) }
        });
        cx.spawn(async move |this, cx| {
            let sorted = sorted.await;
            this.update(cx, |this, cx| {
                if !sorted.moves.is_empty() {
                    let items = sorted.moves;
                    this.run_op(Op::Move { items, into: into.clone() }, After::Select, cx);
                }
                if !sorted.copies.is_empty() {
                    let items = sorted.copies;
                    this.run_op(Op::Copy { items, into }, After::Select, cx);
                }
                if !sorted.twins.is_empty() {
                    this.run_op(Op::Duplicate(sorted.twins), After::Select, cx);
                }
            })
            .ok();
        })
        .detach();
    }
}

#[derive(Debug, Default, PartialEq)]
pub(crate) struct Sorted {
    moves: Vec<PathBuf>,
    copies: Vec<PathBuf>,
    twins: Vec<PathBuf>,
}

/// Moving an item into its own folder does nothing; copying it there makes a duplicate.
fn sort_transfer(
    items: Vec<PathBuf>,
    into: &Path,
    copy: bool,
    removable: impl Fn(&Path) -> bool,
) -> Sorted {
    let mut sorted = Sorted::default();
    for item in items {
        let home = item.parent() == Some(into);
        match (copy || !removable(&item), home) {
            (true, true) if copy => sorted.twins.push(item),
            (_, true) => {}
            (true, false) => sorted.copies.push(item),
            (false, false) => sorted.moves.push(item),
        }
    }
    sorted
}

fn removable(item: &Path) -> bool {
    let path = objc2_foundation::NSString::from_str(&item.to_string_lossy());
    objc2_foundation::NSFileManager::defaultManager().isDeletableFileAtPath(&path)
}

fn trashable(paths: &[PathBuf], trash: Option<&Path>) -> bool {
    !paths.iter().any(|path| {
        trash.is_some_and(|trash| path.starts_with(trash))
            || path.components().any(|part| part.as_os_str() == ".Trashes")
    })
}

#[cfg(test)]
mod tests {
    use super::{Sorted, key_can_drop_into, sort_transfer, trashable};
    use std::path::{Path, PathBuf};

    fn paths(list: &[&str]) -> Vec<PathBuf> {
        list.iter().map(PathBuf::from).collect()
    }

    #[test]
    fn items_already_in_a_trash_are_not_offered_to_it() {
        let trash = Some(Path::new("/Users/me/.Trash"));
        assert!(trashable(&paths(&["/Users/me/a", "/Volumes/D/b"]), trash));
        assert!(!trashable(
            &paths(&["/Users/me/a", "/Users/me/.Trash/b"]),
            trash
        ));
        assert!(!trashable(&paths(&["/Volumes/D/.Trashes/501/b"]), trash));
        assert!(trashable(&paths(&["/Users/me/.Trashed/b"]), trash));
        assert!(trashable(&paths(&["/Users/me/a"]), None));
    }

    #[test]
    fn pane_drop_check_rejects_same_dir_and_allows_other_dir() {
        assert!(!key_can_drop_into("/Users/me/a.txt", "/Users/me"));
        assert!(key_can_drop_into("/Users/me/a.txt", "/Users/me/Desktop"));
        assert!(key_can_drop_into(
            "/Users/me/a.txt",
            crate::locations::AIRDROP
        ));
    }

    #[test]
    fn a_drop_moves_unless_option_copies() {
        let into = Path::new("/Users/me/B");
        let items = || paths(&["/Users/me/A/x", "/Volumes/D/y", "/Users/me/B/z"]);
        let moved = sort_transfer(items(), into, false, |_| true);
        assert_eq!(
            moved,
            Sorted {
                moves: paths(&["/Users/me/A/x", "/Volumes/D/y"]),
                ..Sorted::default()
            },
            "another volume still moves; its own folder is left alone"
        );
        let copied = sort_transfer(items(), into, true, |_| true);
        assert_eq!(
            copied,
            Sorted {
                copies: paths(&["/Users/me/A/x", "/Volumes/D/y"]),
                twins: paths(&["/Users/me/B/z"]),
                ..Sorted::default()
            },
            "Option copies, and duplicates what is already there"
        );
        let stuck = sort_transfer(items(), into, false, |path| !path.starts_with("/Volumes"));
        assert_eq!(stuck.moves, paths(&["/Users/me/A/x"]));
        assert_eq!(stuck.copies, paths(&["/Volumes/D/y"]), "a read-only source is copied");
        assert!(stuck.twins.is_empty());
    }
}
