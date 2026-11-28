//! Animated Google Drive upload visuals:
//! - Live bottom upload strip with orbital ring + rising arrow + gliding shimmer progress bar + ETA
//! - Inline per-row animated progress ring + compact ETA badge for List & Column views
//! - Progress window row matching native Finder job rows

use std::f32::consts::{FRAC_PI_2, PI, TAU};
use std::path::Path;

use gpui::{
    AnyElement, App, Bounds, ClickEvent, FontWeight, Hsla, MouseButton, PathBuilder, Pixels, Point,
    SharedString, WeakEntity, Window, canvas, div, point, prelude::*, px, relative,
};
use native_gpui::tokens::{self, FileType, SystemColor, system_color};
use native_gpui::{native_label, native_progress, native_tooltip};

use crate::app::FinderDemo;
use crate::art::small_glyph;
use crate::chrome::path_bar::{BarPaint, EDGE_ROW, edge_row};
use crate::drive_sync::{
    DriveUploadRow, FileUploadState, format_eta, format_eta_compact, format_stats,
};
use crate::ops::jobs::ROW_H;

pub(crate) const BANNER_H: f32 = 58.;
const RING_SIZE: f32 = 26.;
const INLINE_RING_SIZE: f32 = 14.;
const TRACK_H: f32 = 6.;

/// Transient inline confirmation after clicking a Google Drive row quick action.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DriveFeedback {
    CopiedDownload,
    CopiedLink,
    Downloading,
    Unavailable,
}

/// Continuous monotonic wall-clock seconds for smooth 60–120fps animations.
fn phase_secs() -> f32 {
    static EPOCH: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    EPOCH
        .get_or_init(std::time::Instant::now)
        .elapsed()
        .as_secs_f32()
}

/// Paints a seamless closed circular ring track (no endcaps).
fn paint_full_ring(
    window: &mut Window,
    center: Point<Pixels>,
    radius: f32,
    stroke_w: f32,
    color: Hsla,
) {
    if radius <= 0.5 || stroke_w <= 0.2 {
        return;
    }
    let steps = 48usize;
    let mut builder = PathBuilder::stroke(px(stroke_w));
    for i in 0..=steps {
        let a = TAU * (i as f32 / steps as f32);
        let p = point(
            center.x + px(radius * a.cos()),
            center.y + px(radius * a.sin()),
        );
        if i == 0 {
            builder.move_to(p);
        } else {
            builder.line_to(p);
        }
    }
    builder.close();
    if let Ok(path) = builder.build() {
        window.paint_path(path, color);
    }
}

/// Paints a razor-sharp circular arc as a filled annular sector with optional exact
/// half-stroke semicircular caps (flush with the stroke width — zero bulky dot).
#[allow(clippy::too_many_arguments)]
fn paint_ring_arc(
    window: &mut Window,
    center: Point<Pixels>,
    radius: f32,
    start_rad: f32,
    sweep_rad: f32,
    stroke_w: f32,
    color: Hsla,
    cap_start: bool,
    cap_end: bool,
) {
    if sweep_rad <= 0.005 || radius <= 0.5 || stroke_w <= 0.2 {
        return;
    }
    if sweep_rad >= TAU - 0.01 {
        paint_full_ring(window, center, radius, stroke_w, color);
        return;
    }
    let half_w = stroke_w * 0.5;
    let r_out = radius + half_w;
    let r_in = (radius - half_w).max(0.4);
    let end_rad = start_rad + sweep_rad;
    let steps = ((sweep_rad / TAU) * 44.0).ceil().clamp(6.0, 44.0) as usize;
    let cap_steps = 6usize;

    let pt = |r: f32, a: f32| point(center.x + px(r * a.cos()), center.y + px(r * a.sin()));
    let mut builder = PathBuilder::fill();

    // Outer edge: start -> end
    for i in 0..=steps {
        let a = start_rad + sweep_rad * (i as f32 / steps as f32);
        let p = pt(r_out, a);
        if i == 0 {
            builder.move_to(p);
        } else {
            builder.line_to(p);
        }
    }

    // Flush rounded leading cap (radius == stroke_w / 2)
    if cap_end {
        let cap_cx = center.x + px(radius * end_rad.cos());
        let cap_cy = center.y + px(radius * end_rad.sin());
        for i in 1..cap_steps {
            let ca = end_rad + PI * (i as f32 / cap_steps as f32);
            builder.line_to(point(
                cap_cx + px(half_w * ca.cos()),
                cap_cy + px(half_w * ca.sin()),
            ));
        }
    }

    // Inner edge: end -> start
    for i in (0..=steps).rev() {
        let a = start_rad + sweep_rad * (i as f32 / steps as f32);
        builder.line_to(pt(r_in, a));
    }

    // Flush rounded trailing cap (radius == stroke_w / 2)
    if cap_start {
        let cap_cx = center.x + px(radius * start_rad.cos());
        let cap_cy = center.y + px(radius * start_rad.sin());
        for i in 1..cap_steps {
            let ca = start_rad + PI + PI * (i as f32 / cap_steps as f32);
            builder.line_to(point(
                cap_cx + px(half_w * ca.cos()),
                cap_cy + px(half_w * ca.sin()),
            ));
        }
    }

    builder.close();
    if let Ok(path) = builder.build() {
        window.paint_path(path, color);
    }
}

/// Paints a smooth macOS-style tapered gradient spinner arc (no chunky tip dot).
fn paint_tapered_spinner(
    window: &mut Window,
    center: Point<Pixels>,
    radius: f32,
    head_start: f32,
    stroke_w: f32,
    color: Hsla,
) {
    const SEGMENTS: usize = 16;
    const TOTAL_SWEEP: f32 = TAU * 0.64; // ~230° graceful comet tail
    let seg_sweep = TOTAL_SWEEP / SEGMENTS as f32;
    for i in 0..SEGMENTS {
        let frac = (i + 1) as f32 / SEGMENTS as f32;
        let alpha = frac.powf(1.85);
        let w = stroke_w * (0.68 + 0.32 * frac);
        let a0 = head_start + i as f32 * seg_sweep;
        // Slight overlap between segments prevents hairline seams.
        let overlap = if i + 1 < SEGMENTS { 0.04 } else { 0.0 };
        paint_ring_arc(
            window,
            center,
            radius,
            a0,
            seg_sweep + overlap,
            w,
            color.opacity(alpha),
            i == 0,
            i + 1 == SEGMENTS,
        );
    }
}

/// Paints a soft filled circle (used only for the completed green badge disc).
fn paint_disc(window: &mut Window, center: Point<Pixels>, radius: f32, color: Hsla) {
    let steps = 28usize;
    let mut builder = PathBuilder::fill();
    for i in 0..steps {
        let a = TAU * (i as f32 / steps as f32);
        let p = point(
            center.x + px(radius * a.cos()),
            center.y + px(radius * a.sin()),
        );
        if i == 0 {
            builder.move_to(p);
        } else {
            builder.line_to(p);
        }
    }
    builder.close();
    if let Ok(path) = builder.build() {
        window.paint_path(path, color);
    }
}

/// Paints a sleek circular upload ring (with a subtle rising arrow on banner-sized rings).
fn animated_upload_glyph(
    fraction: Option<f64>,
    done: bool,
    size: f32,
    accent: Hsla,
    track: Hsla,
) -> AnyElement {
    canvas(
        |_, _, _| (),
        move |bounds: Bounds<Pixels>, _, window, _| {
            let t = phase_secs();
            let cx = bounds.origin.x + bounds.size.width * 0.5;
            let cy = bounds.origin.y + bounds.size.height * 0.5;
            let center = point(cx, cy);
            let large = size >= 20.0;
            let stroke_w = if large { 2.2 } else { 1.65 };
            let track_w = if large { 1.8 } else { 1.4 };
            let r = (size * 0.5 - stroke_w * 0.75 - 0.5).max(3.0);

            if done {
                let green = system_color(SystemColor::SystemGreen);
                paint_disc(window, center, r, green.opacity(0.16));
                paint_full_ring(window, center, r, 1.8, green.opacity(0.45));
                let s = r * 0.52;
                let mut check = PathBuilder::stroke(px(1.8));
                check.move_to(point(cx - px(s * 0.72), cy + px(s * 0.06)));
                check.line_to(point(cx - px(s * 0.14), cy + px(s * 0.62)));
                check.line_to(point(cx + px(s * 0.82), cy - px(s * 0.52)));
                if let Ok(path) = check.build() {
                    window.paint_path(path, green);
                }
                return;
            }

            // Subtle clean background ring track.
            paint_full_ring(window, center, r, track_w, track);

            match fraction {
                Some(frac) => {
                    let sweep = (frac as f32).clamp(0.03, 1.0) * TAU;
                    paint_ring_arc(window, center, r, -FRAC_PI_2, sweep, stroke_w, accent, true, true);
                }
                None => {
                    // Graceful rotating tapered gradient arc (zero bulbous dot).
                    let spin = (t / 0.95) * TAU - FRAC_PI_2;
                    paint_tapered_spinner(window, center, r, spin, stroke_w, accent);
                }
            }

            // On the banner-sized ring, show a crisp gently rising upward arrow inside.
            if large {
                let cycle = (t / 1.35).fract();
                let lift = (cycle - 0.5) * (size * 0.19);
                let alpha = (1.0 - (cycle * 2.0 - 1.0).abs()).powf(0.5).clamp(0.32, 0.96);
                let ay = cy - px(lift);
                let half = size * 0.165;
                let mut arrow = PathBuilder::stroke(px(1.55));
                arrow.move_to(point(cx, ay + px(half)));
                arrow.line_to(point(cx, ay - px(half)));
                arrow.move_to(point(cx - px(half * 0.72), ay - px(half * 0.14)));
                arrow.line_to(point(cx, ay - px(half)));
                arrow.line_to(point(cx + px(half * 0.72), ay - px(half * 0.14)));
                if let Ok(path) = arrow.build() {
                    window.paint_path(path, accent.opacity(alpha));
                }
            }
        },
    )
    .w(px(size))
    .h(px(size))
    .flex_none()
    .into_any_element()
}

/// Animated rounded progress track with a gliding specular shimmer wave (or sliding indeterminate wave).
fn animated_shimmer_bar(fraction: Option<f64>, done: bool, accent: Hsla) -> AnyElement {
    let t = phase_secs();
    let track_bg = system_color(SystemColor::Label).opacity(0.11);
    let fill_color = if done {
        system_color(SystemColor::SystemGreen)
    } else {
        accent
    };

    if done {
        return div()
            .flex_1()
            .h(px(TRACK_H))
            .rounded_full()
            .bg(track_bg)
            .overflow_hidden()
            .child(div().h_full().w(relative(1.0)).rounded_full().bg(fill_color))
            .into_any_element();
    }

    match fraction {
        Some(frac) => {
            let pct = (frac as f32).clamp(0.02, 1.0);
            // Shimmer highlight glides continuously across the filled bar every 1.35s.
            let shimmer_pos = ((t / 1.35).fract() * 1.6) - 0.3;
            div()
                .flex_1()
                .h(px(TRACK_H))
                .rounded_full()
                .bg(track_bg)
                .overflow_hidden()
                .child(
                    div()
                        .relative()
                        .h_full()
                        .w(relative(pct))
                        .rounded_full()
                        .bg(fill_color)
                        .overflow_hidden()
                        .child(
                            div()
                                .absolute()
                                .top_0()
                                .bottom_0()
                                .left(relative(shimmer_pos))
                                .w(relative(0.32))
                                .rounded_full()
                                .bg(gpui::white().opacity(0.38)),
                        ),
                )
                .into_any_element()
        }
        None => {
            // Smooth continuous sliding indeterminate wave (1.25s cycle).
            let wave = (t / 1.25).fract();
            let eased = 0.5 - 0.5 * (wave * std::f32::consts::PI * 2.0).cos();
            let left = -0.15 + eased * 0.85;
            div()
                .flex_1()
                .h(px(TRACK_H))
                .rounded_full()
                .bg(track_bg)
                .overflow_hidden()
                .relative()
                .child(
                    div()
                        .absolute()
                        .top_0()
                        .bottom_0()
                        .left(relative(left))
                        .w(relative(0.30))
                        .rounded_full()
                        .bg(fill_color.opacity(0.92)),
                )
                .into_any_element()
        }
    }
}

/// Sleek animated Google Drive upload banner docked cleanly above the path/status bar.
/// Returns `None` at idle (0 layout cost, 0 animation frames).
pub(crate) fn drive_upload_banner(width: Pixels) -> Option<AnyElement> {
    if !crate::drive_sync::is_active() {
        return None;
    }
    let (summary, completed) = crate::drive_sync::banner_snapshot();
    let paint = BarPaint::now();
    let accent = system_color(SystemColor::ControlAccent);
    let track = system_color(SystemColor::Label).opacity(0.14);
    let label_color = system_color(SystemColor::Label);
    let secondary = system_color(SystemColor::SecondaryLabel);

    let (title, eta_text, stats_text, fraction, done) = if let Some(summary) = summary {
        let title = match &summary.single_name {
            Some(name) => format!("Uploading \u{201c}{name}\u{201d} to Google Drive"),
            None if summary.items_total > 1
                && summary.items_done > 0
                && summary.items_done < summary.items_total =>
            {
                format!(
                    "Uploading {} of {} items to Google Drive",
                    crate::data::count(summary.items_done as usize),
                    crate::data::count(summary.items_total as usize)
                )
            }
            None if summary.items_total > 1 => format!(
                "Uploading {} items to Google Drive",
                crate::data::count(summary.items_total as usize)
            ),
            None => "Uploading to Google Drive".to_owned(),
        };
        let eta_text = match summary.eta_secs {
            Some(eta) => format_eta(eta),
            None if summary.preparing => "Preparing upload\u{2026}".to_owned(),
            None => "Estimating time\u{2026}".to_owned(),
        };
        let stats_text = format_stats(
            summary.bytes_done,
            summary.bytes_total,
            summary.fraction,
            summary.bytes_per_sec,
            summary.eta_secs,
            false,
        );
        (title, eta_text, stats_text, summary.fraction, false)
    } else if let Some(completed) = completed {
        let title = match &completed.single_name {
            Some(name) => format!("Uploaded \u{201c}{name}\u{201d} to Google Drive"),
            None if completed.items > 1 => format!(
                "Uploaded {} items to Google Drive",
                crate::data::count(completed.items as usize)
            ),
            None => "Uploaded to Google Drive".to_owned(),
        };
        let stats = if completed.bytes > 0 {
            crate::data::byte_string(completed.bytes)
        } else {
            "All changes saved".to_owned()
        };
        (title, "Done".to_owned(), stats, Some(1.0), true)
    } else {
        return None;
    };

    let pill_bg = if done {
        system_color(SystemColor::SystemGreen).opacity(0.16)
    } else {
        accent.opacity(0.14)
    };
    let pill_fg = if done {
        system_color(SystemColor::SystemGreen)
    } else {
        accent
    };

    let _ = width;

    Some(
        div()
            .id("ng.finder.drive.upload.banner")
            .h(px(BANNER_H))
            .w_full()
            .flex_none()
            .relative()
            .flex()
            .items_center()
            .bg(paint.floor)
            .px(px(16.))
            .pt(px(10.))
            .pb(px(10.))
            .cursor_pointer()
            .on_click(|_, _, cx| crate::progress_window::present(cx))
            .child(edge_row(0., paint.rule[0]))
            .child(edge_row(EDGE_ROW, paint.rule[1]))
            .child(
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .gap(px(12.))
                    .child(animated_upload_glyph(fraction, done, RING_SIZE, accent, track))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(px(7.))
                            .child(
                                div()
                                    .w_full()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .gap(px(10.))
                                    .child(
                                        div()
                                            .min_w_0()
                                            .flex_1()
                                            .overflow_hidden()
                                            .whitespace_nowrap()
                                            .text_ellipsis()
                                            .text_size(px(12.5))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(label_color)
                                            .child(title),
                                    )
                                    .child(
                                        div()
                                            .flex_none()
                                            .px(px(9.))
                                            .py(px(2.5))
                                            .rounded_full()
                                            .bg(pill_bg)
                                            .border_1()
                                            .border_color(pill_fg.opacity(0.22))
                                            .text_size(px(11.))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(pill_fg)
                                            .whitespace_nowrap()
                                            .child(eta_text),
                                    ),
                            )
                            .child(
                                div()
                                    .w_full()
                                    .flex()
                                    .items_center()
                                    .gap(px(10.))
                                    .child(animated_shimmer_bar(fraction, done, accent))
                                    .child(
                                        div()
                                            .flex_none()
                                            .text_size(px(11.))
                                            .text_color(secondary)
                                            .whitespace_nowrap()
                                            .child(stats_text),
                                    ),
                            ),
                    ),
            )
            .into_any_element(),
    )
}

/// Compact inline animated upload ring + live ETA badge for List View and Column View rows.
pub(crate) fn inline_upload_badge(
    state: &FileUploadState,
    selected: bool,
    show_eta: bool,
) -> AnyElement {
    let accent = if selected {
        gpui::white()
    } else {
        system_color(SystemColor::ControlAccent)
    };
    let track = if selected {
        gpui::white().opacity(0.28)
    } else {
        system_color(SystemColor::Label).opacity(0.16)
    };
    let pill_bg = if selected {
        gpui::white().opacity(0.18)
    } else {
        system_color(SystemColor::ControlAccent).opacity(0.12)
    };

    let label = if show_eta {
        match (state.fraction, state.eta_secs) {
            (Some(f), Some(eta)) => format!(
                "{}% \u{00b7} {}",
                (f * 100.0).round() as u64,
                format_eta_compact(eta)
            ),
            (Some(f), None) => format!("{}%", (f * 100.0).round() as u64),
            (None, Some(eta)) => format_eta_compact(eta),
            (None, None) => "Uploading\u{2026}".to_owned(),
        }
    } else {
        String::new()
    };

    div()
        .flex_none()
        .flex()
        .items_center()
        .gap(px(5.))
        .child(animated_upload_glyph(
            state.fraction,
            false,
            INLINE_RING_SIZE,
            accent,
            track,
        ))
        .when(!label.is_empty(), |row| {
            row.child(
                div()
                    .px(px(5.))
                    .py(px(0.5))
                    .rounded_full()
                    .bg(pill_bg)
                    .text_size(px(10.))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(accent)
                    .whitespace_nowrap()
                    .child(label),
            )
        })
        .into_any_element()
}

/// Floating animated upload ring + compact ETA badge anchored to an Icon View tile.
pub(crate) fn icon_upload_overlay(state: &FileUploadState, icon_size: f32) -> AnyElement {
    let accent = system_color(SystemColor::ControlAccent);
    let track = gpui::white().opacity(0.28);
    let bg = system_color(SystemColor::WindowBackground).opacity(0.92);
    let border = system_color(SystemColor::Separator).opacity(0.55);
    let ring = if icon_size >= 52.0 { 15.0 } else { 13.0 };
    let eta = (icon_size >= 48.0).then(|| {
        state
            .eta_secs
            .map(format_eta_compact)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                state
                    .fraction
                    .map(|f| format!("{}%", (f * 100.0).round() as u64))
            })
    }).flatten();

    div()
        .absolute()
        .right(px(-2.))
        .bottom(px(-2.))
        .flex()
        .items_center()
        .gap(px(3.))
        .px(px(if eta.is_some() { 4. } else { 2. }))
        .py(px(2.))
        .rounded_full()
        .bg(bg)
        .border_1()
        .border_color(border)
        .child(animated_upload_glyph(state.fraction, false, ring, accent, track))
        .when_some(eta, |pill, text| {
            pill.child(
                div()
                    .text_size(px(9.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(accent)
                    .whitespace_nowrap()
                    .child(text),
            )
        })
        .into_any_element()
}

/// Width reserved on the right side of the Name cell for Google Drive quick action icons.
pub(crate) fn drive_quick_actions_width(is_dir: bool, dataless: bool, key: &str) -> f32 {
    let mut count = if is_dir { 2usize } else { 3usize };
    if !is_dir && dataless && !crate::drive::is_workspace_doc(Path::new(key)) {
        count += 1;
    }
    count as f32 * 20.0 + 6.0
}

/// Row action icons, drawn in the two-tone style of the sidebar icon set.
const OFFLINE_ICON: &str = include_str!("../../assets/lunicons/two-tone/weather/cloud-download.svg");
const DOWNLOAD_LINK_ICON: &str = include_str!("../../assets/lunicons/two-tone/interface/download.svg");
const LINK_ICON: &str = include_str!("../../assets/lunicons/two-tone/interface/link.svg");
const OPEN_WEB_ICON: &str = include_str!("../../assets/lunicons/two-tone/interface/external-link.svg");

fn qa_slot(pane_id: u64, row_index: usize) -> usize {
    (((pane_id & 0xFFFF_FFFF) << 24) | ((row_index as u64) & 0x00FF_FFFF)) as usize
}

fn quick_action_button(
    id: (&'static str, usize),
    icon: &'static str,
    tooltip: &'static str,
    lit: bool,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    let icon_color = if lit {
        SystemColor::AlternateSelectedControlText
    } else {
        SystemColor::SecondaryLabel
    };
    let hover_bg = if lit {
        gpui::white().opacity(0.22)
    } else {
        system_color(SystemColor::Label).opacity(0.08)
    };
    let btn = div()
        .id(id)
        .w(px(18.))
        .h(px(18.))
        .rounded(px(4.))
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .hover(move |style| style.bg(hover_bg))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(move |event, window, cx| {
            cx.stop_propagation();
            on_click(event, window, cx);
        })
        .children(tokens::svg_glyph(icon, px(14.), icon_color).map(|glyph| glyph.img()));
    native_tooltip(("ng.finder.drive.qa.tip", id.1), tooltip, btn).into_any_element()
}

fn feedback_pill(feedback: DriveFeedback, lit: bool) -> AnyElement {
    let (symbol, text, fg, bg) = match feedback {
        DriveFeedback::CopiedDownload | DriveFeedback::CopiedLink => (
            "checkmark",
            "Copied",
            if lit {
                gpui::white()
            } else {
                system_color(SystemColor::SystemGreen)
            },
            if lit {
                gpui::white().opacity(0.22)
            } else {
                system_color(SystemColor::SystemGreen).opacity(0.14)
            },
        ),
        DriveFeedback::Downloading => (
            "icloud.and.arrow.down",
            "Syncing\u{2026}",
            if lit {
                gpui::white()
            } else {
                system_color(SystemColor::ControlAccent)
            },
            if lit {
                gpui::white().opacity(0.20)
            } else {
                system_color(SystemColor::ControlAccent).opacity(0.14)
            },
        ),
        DriveFeedback::Unavailable => (
            "exclamationmark.circle",
            "Not synced",
            if lit {
                gpui::white().opacity(0.9)
            } else {
                system_color(SystemColor::SecondaryLabel)
            },
            if lit {
                gpui::white().opacity(0.16)
            } else {
                system_color(SystemColor::Label).opacity(0.08)
            },
        ),
    };
    let icon_color = match feedback {
        _ if lit => SystemColor::AlternateSelectedControlText,
        DriveFeedback::CopiedDownload | DriveFeedback::CopiedLink => SystemColor::SystemGreen,
        DriveFeedback::Downloading => SystemColor::ControlAccent,
        DriveFeedback::Unavailable => SystemColor::SecondaryLabel,
    };

    div()
        .flex_none()
        .flex()
        .items_center()
        .gap(px(4.))
        .px(px(7.))
        .py(px(1.5))
        .rounded_full()
        .bg(bg)
        .text_size(px(10.5))
        .font_weight(FontWeight::MEDIUM)
        .text_color(fg)
        .whitespace_nowrap()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .children(small_glyph(symbol, 10., FontWeight::SEMIBOLD, icon_color))
        .child(text)
        .into_any_element()
}

/// Inline quick-action bar rendered on the right edge of the Name cell for Google Drive items:
/// - Copy Download Link (files)
/// - Copy Drive Link (files & folders)
/// - Open in Google Drive (files & folders)
/// - Make Available Offline (cloud-only dataless files)
#[allow(clippy::too_many_arguments)]
pub(crate) fn drive_quick_actions(
    pane_id: u64,
    row_index: usize,
    key: SharedString,
    is_dir: bool,
    dataless: bool,
    lit: bool,
    feedback: Option<DriveFeedback>,
    this: WeakEntity<FinderDemo>,
) -> AnyElement {
    if let Some(fb) = feedback {
        return feedback_pill(fb, lit);
    }

    let slot = qa_slot(pane_id, row_index);
    let show_offline = !is_dir && dataless && !crate::drive::is_workspace_doc(Path::new(key.as_ref()));
    let mut bar = div()
        .flex_none()
        .flex()
        .items_center()
        .gap(px(2.));

    if show_offline {
        let this = this.clone();
        let key = key.clone();
        bar = bar.child(quick_action_button(
            ("ng.finder.drive.qa.dl", slot),
            OFFLINE_ICON,
            "Make Available Offline",
            lit,
            move |_, _, cx| {
                let key = key.clone();
                this.update(cx, |demo, cx| demo.download_drive_offline_for(key, cx))
                    .ok();
            },
        ));
    }

    if !is_dir {
        let this = this.clone();
        let key = key.clone();
        bar = bar.child(quick_action_button(
            ("ng.finder.drive.qa.dlink", slot),
            DOWNLOAD_LINK_ICON,
            "Copy Download Link",
            lit,
            move |_, _, cx| {
                let key = key.clone();
                this.update(cx, |demo, cx| {
                    demo.copy_drive_download_link_for(key, false, cx)
                })
                .ok();
            },
        ));
    }

    {
        let this = this.clone();
        let key = key.clone();
        bar = bar.child(quick_action_button(
            ("ng.finder.drive.qa.link", slot),
            LINK_ICON,
            "Copy Drive Link",
            lit,
            move |_, _, cx| {
                let key = key.clone();
                this.update(cx, |demo, cx| demo.copy_drive_share_link_for(key, is_dir, cx))
                    .ok();
            },
        ));
    }

    {
        let this = this.clone();
        bar = bar.child(quick_action_button(
            ("ng.finder.drive.qa.open", slot),
            OPEN_WEB_ICON,
            "Open in Google Drive",
            lit,
            move |_, _, cx| {
                let key = key.clone();
                this.update(cx, |demo, cx| demo.open_drive_web_for(key, is_dir, cx))
                    .ok();
            },
        ));
    }

    bar.into_any_element()
}

/// Compact single quick-action button for Google Drive files in narrow Column View rows.
pub(crate) fn drive_column_quick_action(
    pane_id: u64,
    row_index: usize,
    key: SharedString,
    lit: bool,
    feedback: Option<DriveFeedback>,
    this: WeakEntity<FinderDemo>,
) -> AnyElement {
    if let Some(fb) = feedback {
        return feedback_pill(fb, lit);
    }
    quick_action_button(
        ("ng.finder.drive.col.dlink", qa_slot(pane_id, row_index)),
        DOWNLOAD_LINK_ICON,
        "Copy Download Link",
        lit,
        move |_, _, cx| {
            let key = key.clone();
            this.update(cx, |demo, cx| {
                demo.copy_drive_download_link_for(key, false, cx)
            })
            .ok();
        },
    )
}

/// Renders an active Google Drive upload inside the native Progress Window alongside Copy/Move rows.
pub(crate) fn drive_progress_row(job: &DriveUploadRow, _cx: &App) -> AnyElement {
    const ICON: f32 = 32.;
    const ICON_X: f32 = 18.;
    const ICON_Y: f32 = 8.;
    const TEXT_X: f32 = 60.;
    const BAR_X: f32 = 62.;
    const TITLE_Y: f32 = 2.;
    const BAR_Y: f32 = 16.;
    const BAR_H: f32 = 16.;
    const CAPTION_Y: f32 = 33.;
    const EDGE: f32 = 13.;

    let small = tokens::small_system_font_size();
    let icon = crate::drive::app_path()
        .and_then(|p| crate::icons::icon(FileType::Path(crate::data::intern(p)), ICON))
        .or_else(|| crate::icons::icon(FileType::Path(crate::data::intern_path(&job.path)), ICON))
        .or_else(|| crate::icons::icon(FileType::Uti("public.data"), ICON));

    let bar = match job.fraction {
        Some(done) => native_progress(("ng.finder.drive.progress.bar", job.id), done),
        None => native_progress(("ng.finder.drive.progress.bar", job.id), 0.).indeterminate(true),
    };
    let caption = format_stats(
        job.bytes_done,
        job.bytes_total,
        job.fraction,
        job.bytes_per_sec,
        job.eta_secs,
        true,
    );

    div()
        .relative()
        .flex_none()
        .h(px(ROW_H))
        .when_some(icon, |row, icon| {
            row.child(
                div()
                    .absolute()
                    .left(px(ICON_X))
                    .top(px(ICON_Y))
                    .child(crate::art::square(ICON).child(icon.img())),
            )
        })
        .child(
            div()
                .absolute()
                .left(px(TEXT_X))
                .right(px(EDGE))
                .top(px(TITLE_Y))
                .child(
                    native_label(("ng.finder.drive.progress.label", job.id), &job.title)
                        .font_size(small)
                        .color(SystemColor::Label),
                ),
        )
        .child(
            div()
                .absolute()
                .left(px(BAR_X))
                .right(px(EDGE))
                .top(px(BAR_Y))
                .h(px(BAR_H))
                .flex()
                .items_center()
                .child(bar),
        )
        .child(
            div()
                .absolute()
                .left(px(TEXT_X))
                .right(px(EDGE))
                .top(px(CAPTION_Y))
                .child(
                    native_label(("ng.finder.drive.progress.caption", job.id), &caption)
                        .font_size(small)
                        .color(SystemColor::SecondaryLabel),
                ),
        )
        .into_any_element()
}
