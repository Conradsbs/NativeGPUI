//! The Windows-style pathname bar: an editable path field along the bottom edge.

use std::path::Path;

use gpui::{AnyElement, Context, MouseButton, SharedString, div, prelude::*, px};
use native_gpui::tokens::{self, SystemColor};
use objc2::msg_send;
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2_app_kit::{NSTextField, NSTextView};

use crate::app::FinderDemo;
use crate::chrome::path_bar::{BarPaint, EDGE_ROW, edge_row};
use crate::data::intern_path;
use crate::frame::ns_window;
use crate::ui::native_text_field;

pub(crate) const BAR_H: f32 = 30.;
const FIELD_LEAD: f32 = 10.;
/// Where a borderless field's text starts inside it, so the shown path and
/// the typed one stand in the same place.
const FIELD_TEXT_LEAD: f32 = 2.;
/// How much lower the app's own line of text must start to share the
/// field's baseline.
const SHOWN_DROP: f32 = 0.;

/// Whether the bar's path is being typed over.
#[derive(Copy, Clone, PartialEq, Eq)]
pub(crate) enum PathEdit {
    Off,
    /// Asked for: the field appears on the next draw and takes the keys.
    Starting,
    On,
}

/// The window's keys are in a borderless field: the pathname bar's is the
/// only one a browser window has.
fn pathname_field_editing(window: &gpui::Window) -> bool {
    let Some(editor) = ns_window(window)
        .and_then(|window| window.firstResponder())
        .and_then(|responder| responder.downcast::<NSTextView>().ok())
    else {
        return false;
    };
    if !editor.isFieldEditor() {
        return false;
    }
    let owner: Option<Retained<AnyObject>> = unsafe { msg_send![&*editor, delegate] };
    owner
        .and_then(|owner| owner.downcast::<NSTextField>().ok())
        .is_some_and(|field| !field.isBezeled() && !field.drawsBackground())
}

/// The height of one line of the system font at `size`, as AppKit lays it out
/// (16 pt for the 13 pt font).
fn text_line(size: f32) -> f32 {
    (size * 1.2).ceil()
}

impl FinderDemo {
    pub(crate) fn toggle_pathname_bar(&mut self, window: &gpui::Window, cx: &mut Context<Self>) {
        if self.in_pane {
            if let Some(host) = self.above.as_ref().and_then(gpui::WeakEntity::upgrade) {
                host.update(cx, |host, cx| host.toggle_pathname_bar(window, cx));
            }
            return;
        }
        self.pathname_bar_shown = !self.pathname_bar_shown;
        crate::prefs::set_shows_pathname_bar(self.pathname_bar_shown);
        cx.notify();
        let Some(ns_window) = ns_window(window) else {
            return;
        };
        let grow = f64::from(if self.pathname_bar_shown { BAR_H } else { -BAR_H });
        let mut frame = ns_window.frame();
        frame.origin.y -= grow;
        frame.size.height += grow;
        // Off this draw: a resize serviced inside it reaches gpui while it cannot take its app.
        cx.spawn(async move |_, _| ns_window.setFrame_display(frame, true))
            .detach();
    }

    pub(crate) fn follow_pathname_bar(&mut self) {
        self.pathname_bar_shown = crate::prefs::shows_pathname_bar();
    }

    /// The path the bar shows: where the window is, or where it is already
    /// headed. A folder's path is known the moment it is asked for, so the
    /// bar names it at once while the rows wait for its listing.
    fn pathname_text(&self) -> &'static str {
        let shown = self.headed_for().unwrap_or_else(|| self.here());
        if shown.starts_with('/') || crate::remote::is_remote(shown) {
            shown
        } else {
            ""
        }
    }

    pub(crate) fn pathname_bar(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let paint = BarPaint::now();
        let this = cx.entity().downgrade();
        let font = f32::from(tokens::system_font_size());
        let line = text_line(font);
        // A line of text mid-bar, whichever of the two draws it.
        let top = (BAR_H - line) / 2.;
        let text = self.pathname_text();
        let path = if self.path_edit == PathEdit::Off {
            // Shown, the path is the app's own text: drawn in the frame that
            // draws the list, it can't trail it the way a native field's
            // repaint can.
            div()
                .absolute()
                .left(px(FIELD_LEAD + FIELD_TEXT_LEAD))
                .right(px(FIELD_LEAD))
                .top(px(top + SHOWN_DROP))
                .h(px(line))
                .line_height(px(line))
                .text_size(px(font))
                .text_color(tokens::system_color(SystemColor::Label))
                .truncate()
                .child(SharedString::new_static(text))
                .into_any_element()
        } else {
            // Typed over, it is a native field: borderless, which draws its
            // line at its top edge in a box sized for the bezel it lacks, so
            // it is placed by that line.
            // The field shows what was typed: handed the folder's path on
            // each draw, it would wipe every key whenever the window redraws.
            let typed = self.path_typed.as_str();
            let field = native_text_field("ng.finder.pathname", typed)
                .stretch()
                .borderless()
                .font_size(font);
            // It takes the keys once, as it appears: asked on every draw, it
            // would take them back from whatever the user clicked next.
            let field = if self.path_edit == PathEdit::Starting {
                self.path_edit = PathEdit::On;
                field.editing(0..typed.chars().count())
            } else {
                field
            };
            let (keep, go, leave) = (this.clone(), this.clone(), this);
            div()
                .absolute()
                .left(px(FIELD_LEAD))
                .right(px(FIELD_LEAD))
                .top(px(top))
                .child(
                    field
                        .on_change(move |text, _, cx| {
                            keep.update(cx, |this, _| this.path_typed.clone_from(text)).ok();
                        })
                        .on_submit(move |text, window, cx| {
                            go.update(cx, |this, cx| {
                                this.end_pathname_edit(window, cx);
                                this.go_pathname(text, window, cx);
                            })
                            .ok();
                        })
                        .on_cancel(move |_, window, cx| {
                            leave.update(cx, |this, cx| this.end_pathname_edit(window, cx)).ok();
                        }),
                )
                .into_any_element()
        };
        div()
            .id("ng.finder.pathname.bar")
            .h(px(BAR_H))
            .flex_none()
            .relative()
            .bg(paint.floor)
            .cursor_text()
            // A click anywhere on the bar types over the path, all of it
            // selected, as an address bar does.
            .when(self.path_edit == PathEdit::Off, |bar| {
                bar.on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        cx.stop_propagation();
                        this.path_edit = PathEdit::Starting;
                        this.path_typed = this.pathname_text().to_owned();
                        cx.notify();
                    }),
                )
            })
            .child(edge_row(0., paint.rule[0]))
            .child(edge_row(EDGE_ROW, paint.rule[1]))
            .child(path)
            .into_any_element()
    }

    /// Return or Escape in the field: the path shows again and the list has
    /// the keys back.
    fn end_pathname_edit(&mut self, window: &mut gpui::Window, cx: &mut Context<Self>) {
        self.path_edit = PathEdit::Off;
        native_gpui::focus_gpui(window);
        window.focus(&self.focus, cx);
        cx.notify();
    }

    /// Some field stopped being edited: if it was this bar's (a click went
    /// elsewhere), the path shows again.
    pub(crate) fn pathname_edit_ended(&mut self, window: &gpui::Window, cx: &mut Context<Self>) {
        if self.path_edit != PathEdit::Off && !pathname_field_editing(window) {
            self.path_edit = PathEdit::Off;
            cx.notify();
        }
        if let Some(peer) = self.peer.clone() {
            peer.update(cx, |peer, cx| peer.pathname_edit_ended(window, cx));
        }
    }

    fn go_pathname(&mut self, text: &str, window: &mut gpui::Window, cx: &mut Context<Self>) {
        let text = text.trim();
        if text.is_empty() || text == self.here() {
            return;
        }
        let path = match text.strip_prefix('~') {
            Some(rest) if rest.is_empty() || rest.starts_with('/') => {
                Path::new(&crate::home()).join(rest.strip_prefix('/').unwrap_or(rest))
            }
            _ => Path::new(text).to_path_buf(),
        };
        if path.is_dir() {
            let id = intern_path(&path);
            self.go(id, window, cx);
        } else if path.exists() {
            self.show_enclosing(intern_path(&path), window, cx);
        } else {
            self.complain(&format!("“{text}” can’t be found."));
        }
    }
}
