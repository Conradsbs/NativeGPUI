//! The Convert Media window: an Info-style panel of sliders that re-encodes the chosen items.

use std::path::PathBuf;
use std::rc::Rc;

use finder_fs::ops::{
    FRAME_RATES, MediaFacts, MediaFormat, MediaSettings, Op, Quick, RESOLUTIONS, auto_settings,
    estimate, picture_size, probe, size_label,
};
use gpui::{
    AnyElement, App, Bounds, Context, FocusHandle, FontWeight, KeyDownEvent, Render, WeakEntity,
    Window, WindowBounds, WindowKind, WindowOptions, div, prelude::*, px, size,
};
use native_gpui::tokens::SystemColor;
use native_gpui::{
    LabelAlign, MenuEntry, NativeSlider, native_button, native_popup, native_segmented,
    native_slider, native_symbol, window_options,
};
use objc2::rc::Retained;
use objc2_app_kit::{NSWindowStyleMask, NSWindowTitleVisibility};
use objc2_foundation::{NSString, NSUserDefaults};

use crate::app::FinderDemo;
use crate::data::Face;
use crate::form::{COMPACT, Flip, Row, Sheet};
use crate::frame::ns_window;
use crate::ops::After;

const WIDTH: f32 = 300.;
const SLIDER_ROW: f32 = 46.;
const SLIDER_END: f32 = 20.;
const HEAD_ROW: f32 = 48.;
const BUTTON: f32 = 20.;
const SIZE_STEPS: f64 = 1000.;
const QUALITY: f64 = 0.7;
const LEVEL: f64 = 0.6;
/// Slider ends: the small sign, then the large; Finder's View Options draws them this size.
const END_SMALL: f32 = 10.;
const END_LARGE: f32 = 13.;
const MODES: [&str; 2] = ["Simple", "Custom"];

/// What the chosen items are; each kind keeps its own last choices.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum MediaKind {
    Movie,
    Sound,
    Picture,
}

impl MediaKind {
    pub(crate) fn of(faces: &[Face]) -> Option<MediaKind> {
        let kind = match faces.first()? {
            Face::Movie => MediaKind::Movie,
            Face::Audio => MediaKind::Sound,
            Face::Image => MediaKind::Picture,
            _ => return None,
        };
        faces.iter().all(|face| *face == faces[0]).then_some(kind)
    }

    fn formats(self) -> &'static [MediaFormat] {
        match self {
            MediaKind::Movie => &MediaFormat::MOVIE,
            MediaKind::Sound => &MediaFormat::SOUND,
            MediaKind::Picture => &MediaFormat::PICTURE,
        }
    }

    fn slot(self) -> Retained<NSString> {
        let name = match self {
            MediaKind::Movie => "Movie",
            MediaKind::Sound => "Sound",
            MediaKind::Picture => "Picture",
        };
        NSString::from_str(&format!("ConvertMedia{name}Choice"))
    }
}

/// The panel's choices, kept per kind for the next time.
#[derive(Clone, Copy, PartialEq, Debug)]
struct Choice {
    /// One quality slider decides everything; otherwise each setting is chosen.
    simple: bool,
    /// The one slider's place, 0 smallest to 1 best.
    level: f64,
    format: usize,
    resolution: Option<u32>,
    frame_rate: Option<u32>,
    quality: f64,
    limit: bool,
    target: Option<u64>,
    audio: bool,
}

impl Choice {
    fn recall(kind: MediaKind) -> Choice {
        let text = NSUserDefaults::standardUserDefaults()
            .stringForKey(&kind.slot())
            .map(|text| text.to_string())
            .unwrap_or_default();
        Choice::parse(&text)
    }

    fn parse(text: &str) -> Choice {
        let fields: Vec<f64> = text
            .split(';')
            .map(|field| field.parse().unwrap_or(0.))
            .collect();
        let field = |at: usize| fields.get(at).copied().unwrap_or(0.);
        let whole = |at: usize| (field(at) > 0.).then(|| field(at) as u32);
        // Choices kept before the one-slider mode came have 7 fields, and stay simple.
        let (simple, level) = match fields.len() {
            9 => (field(7) == 1., field(8).clamp(0., 1.)),
            _ => (true, LEVEL),
        };
        if fields.len() != 7 && fields.len() != 9 {
            return Choice {
                simple,
                level,
                format: 0,
                resolution: None,
                frame_rate: None,
                quality: QUALITY,
                limit: false,
                target: None,
                audio: true,
            };
        }
        Choice {
            simple,
            level,
            format: field(0) as usize,
            resolution: whole(1),
            frame_rate: whole(2),
            quality: field(3).clamp(0., 1.),
            limit: field(4) == 1.,
            target: (field(5) > 0.).then(|| field(5) as u64),
            audio: field(6) != 0.,
        }
    }

    fn remember(&self, kind: MediaKind) {
        let text = self.text();
        unsafe {
            NSUserDefaults::standardUserDefaults()
                .setObject_forKey(Some(&NSString::from_str(&text)), &kind.slot());
        }
    }

    fn text(&self) -> String {
        format!(
            "{};{};{};{:.3};{};{};{};{};{:.3}",
            self.format,
            self.resolution.unwrap_or(0),
            self.frame_rate.unwrap_or(0),
            self.quality,
            self.limit as u8,
            self.target.unwrap_or(0),
            self.audio as u8,
            self.simple as u8,
            self.level,
        )
    }
}

/// `12_345_678` → `12_000_000`: sizes read, and land, on round numbers.
fn round_size(bytes: f64) -> u64 {
    if bytes <= 0. {
        return 0;
    }
    let step = 10f64.powf((bytes.log10() - 1.).floor());
    ((bytes / step).round() * step) as u64
}

/// Where `wanted` sits among `stops`: the largest stop at most it, or the source's own (last).
fn stop_of(stops: &[Option<u32>], wanted: Option<u32>) -> usize {
    let last = stops.len() - 1;
    let Some(wanted) = wanted else {
        return last;
    };
    let smaller = &stops[..last];
    // Past every smaller stop, the next one up is the source itself.
    if smaller.iter().flatten().all(|stop| *stop < wanted) {
        return last;
    }
    smaller
        .iter()
        .rposition(|stop| stop.is_some_and(|stop| stop <= wanted))
        .unwrap_or(0)
}

pub(crate) struct ConvertMedia {
    demo: WeakEntity<FinderDemo>,
    items: Vec<PathBuf>,
    kind: MediaKind,
    title: String,
    facts: Option<MediaFacts>,
    choice: Choice,
    focus: FocusHandle,
}

type Set = Rc<dyn Fn(&ConvertMedia, &mut Choice, f64)>;

impl ConvertMedia {
    fn format(&self) -> MediaFormat {
        let formats = self.kind.formats();
        formats[self.choice.format.min(formats.len() - 1)]
    }

    fn unlimited(&self) -> MediaSettings {
        MediaSettings {
            format: self.format(),
            resolution: self.choice.resolution,
            frame_rate: self.choice.frame_rate,
            quality: self.choice.quality,
            target_bytes: None,
            audio: self.choice.audio,
        }
    }

    fn settings(&self) -> MediaSettings {
        if self.choice.simple {
            if let Some(facts) = &self.facts {
                return auto_settings(facts, self.format(), self.choice.level);
            }
        }
        MediaSettings {
            target_bytes: self.choice.limit.then(|| self.target()),
            ..self.unlimited()
        }
    }

    /// Sides offered, smallest first; `None`, the source's own, last.
    fn resolutions(&self) -> Vec<Option<u32>> {
        let shorter = self.facts.map_or(f64::MAX, |facts| facts.shorter());
        RESOLUTIONS
            .iter()
            .rev()
            .map(|(side, _)| *side)
            .filter(|side| (*side as f64) < shorter - 1.)
            .map(Some)
            .chain([None])
            .collect()
    }

    fn frame_rates(&self) -> Vec<Option<u32>> {
        let rate = self.facts.map_or(f64::MAX, |facts| facts.frame_rate);
        FRAME_RATES
            .iter()
            .rev()
            .copied()
            .filter(|fps| (*fps as f64) < rate - 0.5)
            .map(Some)
            .chain([None])
            .collect()
    }

    /// The smallest and largest sizes the size slider reaches.
    fn size_range(&self) -> (f64, f64) {
        let most = self.facts.map_or(100_000_000., |facts| {
            let best = MediaSettings {
                quality: 1.,
                ..self.unlimited()
            };
            (facts.bytes as f64).max(estimate(&facts, &best).unwrap_or(0) as f64)
        });
        let most = most.max(100_000.);
        ((most / 100.).max(10_000.), most)
    }

    fn target(&self) -> u64 {
        let (least, most) = self.size_range();
        let half_of_estimate = self
            .facts
            .and_then(|facts| estimate(&facts, &self.unlimited()))
            .map_or(most / 4., |bytes| bytes as f64 / 2.);
        let wanted = self
            .choice
            .target
            .map_or(half_of_estimate, |bytes| bytes as f64);
        round_size(wanted.clamp(least, most))
    }

    fn size_position(&self, bytes: u64) -> f64 {
        let (least, most) = self.size_range();
        ((bytes as f64 / least).ln() / (most / least).ln() * SIZE_STEPS).clamp(0., SIZE_STEPS)
    }

    fn size_at(&self, position: f64) -> u64 {
        let (least, most) = self.size_range();
        round_size(least * (most / least).powf(position / SIZE_STEPS))
    }

    /// Width × height the picture comes out at.
    fn output_size(&self) -> Option<String> {
        let (w, h) = picture_size(self.facts.as_ref()?, &self.settings())?;
        Some(format!("{w} \u{d7} {h}"))
    }

    /// What the one slider makes: the picture's size and, when frames are dropped, their rate.
    fn output(&self) -> Option<String> {
        let mut parts = vec![self.output_size()?];
        let settings = self.settings();
        if let (Some(fps), Some(facts)) = (settings.frame_rate, self.facts) {
            if (fps as f64) < facts.frame_rate - 0.5 {
                parts.push(format!("{fps} fps"));
            }
        }
        Some(parts.join(" \u{b7} "))
    }

    fn summary(&self) -> String {
        let Some(facts) = self.facts else {
            return String::new();
        };
        let mut parts = Vec::new();
        if facts.has_video {
            parts.push(format!(
                "{} \u{d7} {}",
                facts.upright.0 as u64, facts.upright.1 as u64
            ));
        }
        if facts.frame_rate > 0. {
            parts.push(format!("{} fps", facts.frame_rate.round() as u64));
        }
        if !facts.is_still() {
            let secs = facts.seconds.round() as u64;
            parts.push(format!("{}:{:02}", secs / 60, secs % 60));
        }
        parts.push(size_label(facts.bytes));
        parts.join(" \u{b7} ")
    }

    fn change(&mut self, cx: &mut Context<Self>, choice: Choice) {
        if choice != self.choice {
            self.choice = choice;
            self.choice.remember(self.kind);
            cx.notify();
        }
    }

    fn convert(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let settings = self.settings();
        let mut choice = self.choice;
        if !choice.simple {
            choice.target = settings.target_bytes.or(choice.target);
        }
        choice.remember(self.kind);
        let op = Op::Quick(Quick::ConvertMedia {
            items: self.items.clone(),
            settings,
        });
        self.demo
            .update(cx, |demo, cx| demo.run_op(op, After::Rename, cx))
            .ok();
        window.remove_window();
    }

    fn sheet(&self, width: f32, hair: f32, this: &WeakEntity<Self>) -> Sheet {
        let mut sheet = Sheet::new(width, hair);
        sheet.card(
            "ng.finder.convert.head",
            None,
            vec![
                Row::new(self.head()).tall(HEAD_ROW),
                self.format_row(this),
                self.mode_row(this),
            ],
        );
        if self.choice.simple {
            self.simple_card(&mut sheet, this);
        } else {
            self.custom_cards(&mut sheet, this);
        }
        let title = match self.items.len() {
            1 => "Convert".to_string(),
            many => format!("Convert {many} Items"),
        };
        let this = this.clone();
        let button = native_button("ng.finder.convert.go", title)
            .control_size(COMPACT.controls())
            .default_button(true)
            .on_click(move |_, window, cx| {
                this.update(cx, |view, cx| view.convert(window, cx)).ok();
            });
        sheet.button(button, BUTTON);
        sheet
    }

    /// One slider; the size plan picks resolution, frame rate and sound for it.
    fn simple_card(&self, sheet: &mut Sheet, this: &WeakEntity<Self>) {
        let level = self.choice.level;
        let slider = native_slider("ng.finder.convert.level", level * 100.).range(0., 100.);
        let mut rows = vec![self.slider(
            this,
            "Quality",
            Some(level_name(level).to_string()),
            ("star", "star.fill"),
            slider,
            Rc::new(|_, choice, value| choice.level = (value / 100.).clamp(0., 1.)),
        )];
        if let Some(output) = self.output() {
            rows.push(self.fact_row("ng.finder.convert.output", "Comes out at", &output));
        }
        if let Some(bytes) = self.facts.and_then(|facts| estimate(&facts, &self.settings())) {
            let about = format!("About {}", size_label(bytes));
            rows.push(self.fact_row("ng.finder.convert.estimate", "Estimated size", &about));
        }
        sheet.card("ng.finder.convert.simple", None, rows);
    }

    fn fact_row(&self, id: &'static str, title: &str, value: &str) -> Row {
        Row::new(COMPACT.labelled(
            title,
            SystemColor::Label,
            COMPACT
                .label(id, value)
                .color(SystemColor::SecondaryLabel)
                .align(LabelAlign::Right),
        ))
    }

    fn mode_row(&self, this: &WeakEntity<Self>) -> Row {
        let this = this.clone();
        let control = native_segmented("ng.finder.convert.mode", !self.choice.simple as usize)
            .segments(MODES)
            .control_size(COMPACT.controls())
            .on_change(move |at: &usize, _, cx| {
                let simple = *at == 0;
                this.update(cx, |view, cx| {
                    let choice = Choice {
                        simple,
                        ..view.choice
                    };
                    view.change(cx, choice)
                })
                .ok();
            });
        Row::new(
            div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .child(control),
        )
    }

    fn custom_cards(&self, sheet: &mut Sheet, this: &WeakEntity<Self>) {
        let format = self.format();
        if format.has_picture() && self.kind != MediaKind::Sound {
            let mut rows = vec![self.resolution_row(this)];
            if self.kind == MediaKind::Movie {
                rows.push(self.frame_rate_row(this));
            }
            sheet.card("ng.finder.convert.picture", Some("Picture"), rows);
        }
        let mut rows = Vec::new();
        if format.is_lossy() || !format.is_still() {
            rows.push(self.quality_row(this));
        }
        rows.push(self.switch(this, "Limit file size", self.choice.limit, |choice, on| {
            choice.limit = on
        }));
        if self.choice.limit {
            rows.push(self.target_row(this).nested());
        }
        if let Some(bytes) = self.facts.and_then(|facts| estimate(&facts, &self.settings())) {
            let about = format!("About {}", size_label(bytes));
            rows.push(self.fact_row("ng.finder.convert.estimate", "Estimated size", &about));
        }
        sheet.card("ng.finder.convert.size", Some("Size"), rows);
        if self.kind == MediaKind::Movie && format.has_picture() {
            let audio = self.switch(this, "Include audio", self.choice.audio, |choice, on| {
                choice.audio = on
            });
            sheet.card("ng.finder.convert.sound", None, vec![audio]);
        }
    }

    fn head(&self) -> AnyElement {
        div()
            .size_full()
            .px(px(COMPACT.inset))
            .flex()
            .flex_col()
            .justify_center()
            .gap(px(2.))
            .child(
                COMPACT
                    .label("ng.finder.convert.name", &self.title)
                    .weight(FontWeight::SEMIBOLD)
                    .truncates(true),
            )
            .child(
                COMPACT
                    .label("ng.finder.convert.facts", &self.summary())
                    .color(SystemColor::SecondaryLabel)
                    .truncates(true),
            )
            .into_any_element()
    }

    fn format_row(&self, this: &WeakEntity<Self>) -> Row {
        let formats = self.kind.formats();
        let chosen = self.choice.format.min(formats.len() - 1);
        let this = this.clone();
        let popup = native_popup("ng.finder.convert.format", chosen)
            .entries(formats.iter().map(|format| MenuEntry::item(format.title())))
            .bordered(false)
            .control_size(COMPACT.controls())
            .font_size(px(COMPACT.font))
            .width(px(COMPACT.hugging(formats[chosen].title())))
            .on_change(move |at: &usize, _, cx| {
                let at = *at;
                this.update(cx, |view, cx| {
                    let choice = Choice {
                        format: at,
                        ..view.choice
                    };
                    view.change(cx, choice)
                })
                .ok();
            });
        Row::new(COMPACT.labelled("Format", SystemColor::Label, popup))
    }

    fn stops_row(
        &self,
        this: &WeakEntity<Self>,
        id: &'static str,
        title: &str,
        value: Option<String>,
        ends: (&str, &str),
        (stops, at): (Vec<Option<u32>>, usize),
        set: fn(&mut Choice, Option<u32>),
    ) -> Row {
        let last = stops.len() - 1;
        let slider = native_slider(id, at as f64)
            .range(0., last.max(1) as f64)
            .ticks(stops.len())
            .snap_to_ticks(true)
            .enabled(last > 0);
        self.slider(
            this,
            title,
            value,
            ends,
            slider,
            Rc::new(move |_, choice, value| {
                set(choice, stops[(value.round().max(0.) as usize).min(last)])
            }),
        )
    }

    fn resolution_row(&self, this: &WeakEntity<Self>) -> Row {
        let stops = self.resolutions();
        let at = stop_of(&stops, self.choice.resolution);
        self.stops_row(
            this,
            "ng.finder.convert.resolution",
            "Resolution",
            self.output_size(),
            ("photo", "photo"),
            (stops, at),
            |choice, side| choice.resolution = side,
        )
    }

    fn frame_rate_row(&self, this: &WeakEntity<Self>) -> Row {
        let stops = self.frame_rates();
        let at = stop_of(&stops, self.choice.frame_rate);
        let shown = stops[at]
            .map(f64::from)
            .or(self.facts.map(|facts| facts.frame_rate))
            .filter(|fps| *fps > 0.);
        self.stops_row(
            this,
            "ng.finder.convert.fps",
            "Frame rate",
            shown.map(|fps| format!("{} fps", fps.round() as u64)),
            ("film", "film.stack"),
            (stops, at),
            |choice, fps| choice.frame_rate = fps,
        )
    }

    fn quality_row(&self, this: &WeakEntity<Self>) -> Row {
        let slider =
            native_slider("ng.finder.convert.quality", self.choice.quality * 100.).range(0., 100.);
        self.slider(
            this,
            "Quality",
            Some(format!("{}%", (self.choice.quality * 100.).round() as u64)),
            ("star", "star.fill"),
            slider,
            Rc::new(|_, choice, value| choice.quality = (value / 100.).clamp(0., 1.)),
        )
    }

    fn target_row(&self, this: &WeakEntity<Self>) -> Row {
        let target = self.target();
        let slider =
            native_slider("ng.finder.convert.target", self.size_position(target)).range(0., SIZE_STEPS);
        self.slider(
            this,
            "At most",
            Some(size_label(target)),
            ("doc", "doc"),
            slider,
            Rc::new(|view, choice, value| choice.target = Some(view.size_at(value))),
        )
    }

    fn switch(
        &self,
        this: &WeakEntity<Self>,
        title: &str,
        on: bool,
        set: fn(&mut Choice, bool),
    ) -> Row {
        let this = this.clone();
        let flip: Flip = Rc::new(move |on: bool, cx: &mut App| {
            this.update(cx, |view, cx| {
                let mut choice = view.choice;
                set(&mut choice, on);
                view.change(cx, choice)
            })
            .ok();
        });
        Row::new(COMPACT.switch_row(title, on, Some(flip)))
    }

    fn slider(
        &self,
        this: &WeakEntity<Self>,
        title: &str,
        value: Option<String>,
        ends: (&str, &str),
        slider: NativeSlider,
        set: Set,
    ) -> Row {
        let this = this.clone();
        let slider = slider
            .control_size(COMPACT.controls())
            .on_change(move |value: &f64, _, cx| {
                let value = *value;
                this.update(cx, |view, cx| {
                    let mut choice = view.choice;
                    set(view, &mut choice, value);
                    view.change(cx, choice)
                })
                .ok();
            });
        slider_row(title, value, ends, slider)
    }
}

fn slider_row(
    title: &str,
    value: Option<String>,
    (least, most): (&str, &str),
    slider: impl IntoElement,
) -> Row {
    let end = |id: &'static str, name: &str, side: f32| {
        div()
            .flex_none()
            .size(px(SLIDER_END))
            .flex()
            .items_center()
            .justify_center()
            .child(native_symbol(id, name, side, FontWeight::NORMAL).tint(SystemColor::SecondaryLabel))
    };
    let label = div()
        .h(px(COMPACT.line))
        .relative()
        .child(COMPACT.label("label", title))
        .children(value.map(|value| {
            div().absolute().inset_0().child(
                COMPACT
                    .label("value", &value)
                    .color(SystemColor::SecondaryLabel)
                    .align(LabelAlign::Right),
            )
        }));
    let track = div()
        .h(px(SLIDER_END))
        .flex()
        .items_center()
        .gap(px(6.))
        .child(end("least", least, END_SMALL))
        .child(div().flex_1().child(slider))
        .child(end("most", most, END_LARGE));
    Row::new(
        div()
            .size_full()
            .px(px(COMPACT.inset))
            .pt(px(6.))
            .flex()
            .flex_col()
            .gap(px(2.))
            .child(label)
            .child(track),
    )
    .tall(SLIDER_ROW)
}

/// The one slider's place in words.
fn level_name(level: f64) -> &'static str {
    match level {
        l if l < 0.2 => "Smallest",
        l if l < 0.45 => "Small",
        l if l < 0.7 => "Good",
        l if l < 0.9 => "High",
        _ => "Best",
    }
}

impl Render for ConvertMedia {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let width = f32::from(window.viewport_size().width);
        let this = cx.weak_entity();
        div()
            .size_full()
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|view, event: &KeyDownEvent, window, cx| {
                match event.keystroke.key.as_str() {
                    "escape" => window.remove_window(),
                    "enter" => view.convert(window, cx),
                    _ => {}
                }
            }))
            .child(
                self.sheet(width, 1. / window.scale_factor(), &this)
                    .into_page(window),
            )
    }
}

impl FinderDemo {
    pub(crate) fn ask_convert_media(&self, items: Vec<PathBuf>, cx: &mut Context<Self>) {
        let Some(kind) = MediaKind::of(&self.chosen_faces()) else {
            return;
        };
        let demo = cx.weak_entity();
        cx.defer(move |cx| open(demo, items, kind, cx));
    }
}

fn open(demo: WeakEntity<FinderDemo>, items: Vec<PathBuf>, kind: MediaKind, cx: &mut App) {
    let Some(first) = items.first().cloned() else {
        return;
    };
    let title = match items.len() {
        1 => first
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default(),
        many => format!("{many} Items"),
    };
    // The page fits the window to its cards once drawn.
    let tall = 380.;
    let _ = cx.open_window(
        WindowOptions {
            kind: WindowKind::Normal,
            window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                None,
                size(px(WIDTH), px(tall)),
                cx,
            ))),
            is_resizable: false,
            is_minimizable: false,
            focus: true,
            ..window_options()
        },
        |window, cx| {
            window.set_window_title("Convert Media");
            if let Some(panel) = ns_window(window) {
                panel.setStyleMask(panel.styleMask() | NSWindowStyleMask::UtilityWindow);
                panel.setTitleVisibility(NSWindowTitleVisibility::Visible);
                crate::chrome::toolbar::system_corners_of(&panel);
            }
            let view = cx.new(|cx| ConvertMedia {
                demo,
                items,
                kind,
                title,
                facts: None,
                choice: Choice::recall(kind),
                focus: cx.focus_handle(),
            });
            let focus = view.read(cx).focus.clone();
            window.focus(&focus, cx);
            let weak = view.downgrade();
            cx.spawn(async move |cx| {
                let facts = cx
                    .background_executor()
                    .spawn(async move { probe(&first) })
                    .await;
                weak.update(cx, |view, cx| {
                    view.facts = facts;
                    cx.notify();
                })
                .ok();
            })
            .detach();
            view
        },
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_land_on_round_numbers() {
        assert_eq!(round_size(12_345_678.), 12_000_000);
        assert_eq!(round_size(1_234_567.), 1_200_000);
        assert_eq!(round_size(456_789.), 460_000);
        assert_eq!(round_size(9_960.), 10_000);
    }

    #[test]
    fn choices_round_trip_and_older_ones_open_simple() {
        let old = Choice::parse("1;720;24;0.300;1;5000000;0");
        assert!(old.simple);
        assert_eq!((old.format, old.resolution, old.target), (1, Some(720), Some(5_000_000)));
        let custom = Choice {
            simple: false,
            level: 0.25,
            ..old
        };
        assert_eq!(Choice::parse(&custom.text()), custom);
        assert!(Choice::parse("").simple);
    }

    #[test]
    fn a_wanted_stop_falls_back_to_the_nearest_below_or_the_source() {
        let stops = [Some(360), Some(480), Some(720), None];
        assert_eq!(stop_of(&stops, Some(720)), 2);
        assert_eq!(stop_of(&stops, Some(540)), 1);
        assert_eq!(stop_of(&stops, Some(240)), 0);
        assert_eq!(stop_of(&stops, None), 3);
        assert_eq!(stop_of(&stops, Some(1080)), 3);
        assert_eq!(stop_of(&[None], Some(1080)), 0);
    }
}
