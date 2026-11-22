use gpui::{Context, KeyDownEvent, ScrollStrategy, Window, point, px};
use native_gpui::quick_look_visible;

use crate::app::FinderDemo;
use crate::view::{COLUMN_VIEW, GALLERY_VIEW, ICON_VIEW, LIST_VIEW};

impl FinderDemo {
    pub(crate) fn on_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let modifiers = event.keystroke.modifiers;
        let key = event.keystroke.key.as_str();
        let plain = !modifiers.platform && !modifiers.control && !modifiers.alt;
        let typed = (event.keystroke.key_char.as_deref())
            .filter(|typed| plain && !typed.chars().any(char::is_control));
        if let Some(ahead) = self
            .typed_ahead
            .as_mut()
            .filter(|_| self.renaming.is_none())
        {
            if let Some(typed) = typed {
                ahead.push_str(typed);
                return;
            }
            if key == "enter" {
                return;
            }
        }
        match key {
            "escape" if self.cancel_drag(window, cx) => return,
            "escape" if quick_look_visible() => return self.close_quick_look(),
            "escape" if self.type_filter.is_some() => {
                self.clear_type_filter();
                return cx.notify();
            }
            "space" if self.spring.is_some() => return self.spring_now(cx),
            "space" if !self.typing() && !event.is_held => return self.toggle_quick_look(window, cx),
            _ => {}
        }
        let lines = self.focused_lines();
        if lines.is_empty()
            || (self.view == COLUMN_VIEW && self.column_key(key, modifiers, window, cx))
        {
            return;
        }
        let current = self
            .cursor
            .as_ref()
            .and_then(|key| self.line_at(&lines, key));
        let last = lines.len() - 1;
        let tree = self.view == LIST_VIEW;
        match key {
            "up" | "down" if modifiers.alt && !modifiers.platform && tree => {
                let line = &lines[if key == "up" { 0 } else { last }];
                self.pick(line, modifiers.shift, false);
                self.reveal(&line.key);
            }
            // The menu bar acts on a chord it carries once this handler lets the key pass.
            "up" | "o" if modifiers.platform => {}
            "down" if modifiers.platform => self.open_selected(window, cx),
            "up" | "down" | "left" | "right" if self.view == ICON_VIEW => {
                let Some(line) = self
                    .icon_step(key, self.cursor.as_ref())
                    .and_then(|next| self.line_at(&lines, &next))
                    .map(|at| &lines[at])
                else {
                    return;
                };
                if modifiers.shift {
                    self.selected.insert(line.key.clone());
                    self.cursor = Some(line.key.clone());
                } else {
                    self.pick(line, false, false);
                }
                let visible = gpui::size(
                    self.list_room,
                    f32::from(self.icons.scroll.bounds().size.height - self.under_bars()),
                );
                self.icons.reveal(&line.key, visible);
            }
            "home" | "end" if self.view == ICON_VIEW => self.icons.scroll_to_end(key == "end"),
            "left" | "right" | "up" | "down" if self.view == GALLERY_VIEW => {
                let first = matches!(key, "left" | "up");
                let next = match current {
                    _ if modifiers.alt => {
                        if first {
                            0
                        } else {
                            last
                        }
                    }
                    _ if matches!(key, "up" | "down") => return,
                    Some(at) if first => at.saturating_sub(1),
                    Some(at) => (at + 1).min(last),
                    None => 0,
                };
                self.pick(&lines[next], modifiers.shift, false);
                self.strip_reveal(next);
            }
            "home" | "end" if self.view == GALLERY_VIEW => {
                let x = if key == "end" {
                    -self.strip.max_offset().x
                } else {
                    px(0.)
                };
                self.strip.set_offset(point(x, px(0.)));
            }
            "up" | "down" => {
                let next = match current {
                    Some(at) if key == "up" => at.saturating_sub(1),
                    Some(at) => (at + 1).min(last),
                    None if key == "down" => 0,
                    None => last,
                };
                self.pick(&lines[next], modifiers.shift, false);
                self.reveal(&lines[next].key);
            }
            "right" | "left" if tree => self.disclose_selected(key == "right", modifiers.alt),
            "enter" => {
                let key = current.map(|at| lines[at].key.clone());
                self.renaming = key.filter(|key| !crate::remote::is_root(key));
            }
            "tab" if self.view != COLUMN_VIEW => self.tab(modifiers.shift),
            "home" | "end" | "pageup" | "pagedown" if tree => {
                let (pads, _) = self.list_inset();
                let page = (f32::from(window.viewport_size().height) / self.row_h()) as usize;
                let top = self.scroll.0.borrow().base_handle.logical_scroll_top().0;
                let index = match key {
                    "home" => 0,
                    "end" => pads + last,
                    "pageup" => top.saturating_sub(page),
                    _ => (top + page).min(pads + last),
                };
                self.scroll.scroll_to_item(index, ScrollStrategy::Top);
            }
            _ if !modifiers.platform && !modifiers.control && !modifiers.alt => {
                let Some(typed) = event
                    .keystroke
                    .key_char
                    .as_deref()
                    .filter(|typed| !typed.chars().any(char::is_control))
                else {
                    return;
                };
                self.type_select(typed, cx);
            }
            _ => return,
        }
        if self.view == COLUMN_VIEW {
            self.column_arrived(window, cx);
        } else {
            cx.notify();
        }
    }
}
