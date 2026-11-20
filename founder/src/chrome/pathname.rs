//! The Windows-style pathname bar: an editable path field along the bottom edge.

use std::path::Path;

use gpui::{AnyElement, Context, div, prelude::*, px};
use native_gpui::tokens;

use crate::app::FinderDemo;
use crate::chrome::path_bar::{BarPaint, EDGE_ROW, edge_row};
use crate::data::intern_path;
use crate::frame::ns_window;
use crate::ui::native_text_field;

pub(crate) const BAR_H: f32 = 30.;
const FIELD_LEAD: f32 = 10.;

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

    /// The path the bar shows: `here` when it names a real location.
    fn pathname_text(&self) -> &str {
        let here = self.here();
        if here.starts_with('/') || crate::remote::is_remote(here) {
            here
        } else {
            ""
        }
    }

    pub(crate) fn pathname_bar(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let paint = BarPaint::now();
        let this = cx.entity().downgrade();
        div()
            .h(px(BAR_H))
            .flex_none()
            .relative()
            .flex()
            .items_center()
            .bg(paint.floor)
            .px(px(FIELD_LEAD))
            .child(edge_row(0., paint.rule[0]))
            .child(edge_row(EDGE_ROW, paint.rule[1]))
            .child(
                native_text_field("ng.finder.pathname", self.pathname_text())
                    .stretch()
                    .borderless()
                    .font_size(f32::from(tokens::system_font_size()))
                    .on_submit(move |text, window, cx| {
                        this.update(cx, |this, cx| this.go_pathname(text, window, cx))
                            .ok();
                    }),
            )
            .into_any_element()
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
