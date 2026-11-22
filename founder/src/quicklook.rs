use std::cell::Cell;
use std::path::PathBuf;

use gpui::{
    AnyWindowHandle, Bounds, EntityId, KeyDownEvent, Keystroke, Modifiers, Pixels, SharedString,
    Window, prelude::*,
};
use native_gpui::{
    QuickLookKey, quick_look, quick_look_close, quick_look_full_screen, quick_look_on_key,
    quick_look_update, quick_look_visible,
};

use crate::app::FinderDemo;
use crate::data::Line;
use crate::remote::Then;
use crate::view::LIST_VIEW;

type Shown = (SharedString, Option<Bounds<Pixels>>);

thread_local! {
    /// The pane currently driving the shared Quick Look panel, so an inactive
    /// split pane or background window never steals it on render.
    static QL_OWNER: Cell<Option<EntityId>> = const { Cell::new(None) };
}

pub(crate) struct Look {
    pub(crate) window: AnyWindowHandle,
    items: Vec<PathBuf>,
    current: usize,
    shown: Shown,
    update: bool,
}

fn key_forwarder(window: &Window, cx: &mut Context<FinderDemo>) -> impl Fn(QuickLookKey) + 'static {
    let entity = cx.entity().downgrade();
    let handle = window.window_handle();
    let app = cx.to_async();
    move |key| {
        let mut app = app.clone();
        let _ = app.update_window(handle, |_, window, cx| {
            if let Some(entity) = entity.upgrade() {
                entity.update(cx, |this, cx| this.quick_look_key(key, window, cx));
            }
        });
    }
}

impl FinderDemo {
    pub(crate) fn close_quick_look(&mut self) {
        self.ql_shown = None;
        QL_OWNER.set(None);
        quick_look_close();
    }

    #[cfg(feature = "private-api")]
    pub(crate) fn claim_quick_look(&mut self, cx: &Context<Self>) {
        self.ql_shown = self.cursor.clone().map(|key| (key, self.ql_icon.bounds()));
        QL_OWNER.set(Some(cx.entity_id()));
    }

    pub(crate) fn toggle_quick_look(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if quick_look_visible() {
            self.close_quick_look();
            return;
        }
        let Some((shown, source)) = self.quick_look_subject() else {
            return;
        };
        let Some((items, current)) = self.quick_look_items(&shown) else {
            return;
        };
        self.activate_pane(window, cx);
        if crate::remote::is_remote(&shown) {
            return self.look_remote(items, current, (shown, source), false, window, cx);
        }
        self.ql_shown = Some((shown, source));
        QL_OWNER.set(Some(cx.entity_id()));
        quick_look(window, items, current, source, key_forwarder(window, cx));
    }

    fn look_remote(
        &mut self,
        items: Vec<PathBuf>,
        current: usize,
        shown: Shown,
        update: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let window = window.window_handle();
        let look = |items| Look {
            window,
            items,
            current,
            shown,
            update,
        };
        if let Some(job) = self.ql_fetch.take() {
            self.remote_jobs.cancel(job);
        }
        self.ql_fetch = self.fetch(items, |items| Then::QuickLook(look(items)), cx);
    }

    pub(crate) fn looked(&mut self, look: Look, window: &mut Window, cx: &mut Context<Self>) {
        let Look {
            items,
            current,
            shown,
            update,
            ..
        } = look;
        match (update, quick_look_visible()) {
            (false, false) => {
                self.activate_pane(window, cx);
                self.ql_shown = Some(shown.clone());
                QL_OWNER.set(Some(cx.entity_id()));
                quick_look(window, items, current, shown.1, key_forwarder(window, cx));
            }
            (true, true) if QL_OWNER.get() == Some(cx.entity_id()) => {
                if let Some(now) = self.ql_shown.as_ref().filter(|now| now.0 == shown.0) {
                    quick_look_update(window, items, current, now.1);
                }
            }
            _ => {}
        }
    }

    pub(crate) fn slideshow(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((items, current)) = self
            .quick_look_subject()
            .filter(|(shown, _)| !crate::remote::is_remote(shown))
            .and_then(|(shown, _)| self.quick_look_items(&shown))
        else {
            return;
        };
        self.activate_pane(window, cx);
        self.ql_shown = None;
        QL_OWNER.set(Some(cx.entity_id()));
        quick_look_full_screen(window, items, current, key_forwarder(window, cx));
    }

    fn quick_look_subject(&self) -> Option<(SharedString, Option<Bounds<Pixels>>)> {
        if self.selected.is_empty() {
            return Some((self.here().into(), None));
        }
        Some((self.cursor.clone()?, self.ql_icon.bounds()))
    }

    fn quick_look_items(&self, shown: &SharedString) -> Option<(Vec<PathBuf>, usize)> {
        let remote = crate::remote::is_remote(shown);
        if self.selected.is_empty() {
            return (!remote).then(|| (vec![PathBuf::from(shown.as_ref())], 0));
        }
        let lines = self.lines(self.view == LIST_VIEW);
        let mut items: Vec<&Line> = lines
            .iter()
            .filter(|line| self.selected.contains(&line.key))
            .collect();
        if !items.iter().any(|line| line.key == *shown) {
            items = lines.iter().filter(|line| line.key == *shown).collect();
        }
        items.retain(|line| !remote || !line.row.is_folder());
        let current = items.iter().position(|line| line.key == *shown)?;
        let paths = items
            .iter()
            .map(|line| PathBuf::from(line.row.path.as_ref()))
            .collect();
        Some((paths, current))
    }

    pub(crate) fn sync_quick_look(&mut self, window: &Window, cx: &mut Context<Self>) {
        let visible = quick_look_visible();
        let id = cx.entity_id();
        if !visible {
            self.ql_shown = None;
            if QL_OWNER.get() == Some(id) {
                QL_OWNER.set(None);
            }
            return;
        }
        let action = sync_action(
            visible,
            QL_OWNER.get(),
            id,
            window.is_window_active(),
            self.is_active_pane(window, cx),
            !self.selected.is_empty(),
        );
        if action == SyncAction::Ignore {
            self.ql_shown = None;
            return;
        }
        let taking_over = action == SyncAction::TakeOver;
        let Some(subject) = self.quick_look_subject() else {
            return;
        };
        let remote = crate::remote::is_remote(&subject.0);
        let settled = !taking_over
            && match self.ql_shown.as_mut() {
                Some(shown) if remote && shown.0 == subject.0 => {
                    shown.1 = subject.1;
                    true
                }
                Some(shown) => *shown == subject,
                // A window that did not open the panel never hands it its folder.
                None => self.selected.is_empty(),
            };
        if settled {
            return;
        }
        let Some((items, current)) = self.quick_look_items(&subject.0) else {
            return;
        };
        if taking_over {
            QL_OWNER.set(Some(id));
            quick_look_on_key(key_forwarder(window, cx));
        }
        self.ql_shown = Some(subject.clone());
        if remote {
            cx.defer_in(window, move |this, window, cx| {
                this.look_remote(items, current, subject, true, window, cx)
            });
            return;
        }
        quick_look_update(window, items, current, subject.1);
    }

    fn quick_look_key(&mut self, key: QuickLookKey, window: &mut Window, cx: &mut Context<Self>) {
        let key = match key {
            QuickLookKey::Up => "up",
            QuickLookKey::Down => "down",
            QuickLookKey::Left => "left",
            QuickLookKey::Right => "right",
        };
        let event = KeyDownEvent {
            keystroke: Keystroke {
                key: key.into(),
                modifiers: Modifiers::default(),
                key_char: None,
            },
            is_held: false,
            prefer_character_input: false,
        };
        self.on_key(&event, window, cx);
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum SyncAction {
    Ignore,
    Follow,
    TakeOver,
}

fn sync_action(
    visible: bool,
    owner: Option<EntityId>,
    pane: EntityId,
    window_active: bool,
    pane_active: bool,
    has_selection: bool,
) -> SyncAction {
    if !visible {
        return SyncAction::Ignore;
    }
    if owner == Some(pane) {
        return SyncAction::Follow;
    }
    if window_active && pane_active && has_selection {
        SyncAction::TakeOver
    } else {
        SyncAction::Ignore
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(n: u64) -> EntityId {
        EntityId::from(n)
    }

    #[test]
    fn inactive_split_pane_never_steals_quick_look() {
        let (left, right) = (id(1), id(2));
        // Left owns Quick Look; right pane has a selection but is not active.
        assert_eq!(
            sync_action(true, Some(left), right, true, false, true),
            SyncAction::Ignore
        );
        // Right owns Quick Look; left pane has a selection but is not active.
        assert_eq!(
            sync_action(true, Some(right), left, true, false, true),
            SyncAction::Ignore
        );
    }

    #[test]
    fn owner_keeps_driving_quick_look_while_panel_is_key() {
        let right = id(2);
        // While QLPreviewPanel is key, the Finder window is inactive.
        assert_eq!(
            sync_action(true, Some(right), right, false, true, true),
            SyncAction::Follow
        );
        // A background window's pane never steals Quick Look.
        let other_window_pane = id(3);
        assert_eq!(
            sync_action(true, Some(right), other_window_pane, false, true, true),
            SyncAction::Ignore
        );
    }

    #[test]
    fn focusing_the_other_split_pane_with_a_selection_takes_over() {
        let (left, right) = (id(1), id(2));
        assert_eq!(
            sync_action(true, Some(right), left, true, true, true),
            SyncAction::TakeOver
        );
        // Clicking empty space in the other pane does not hand Quick Look its folder.
        assert_eq!(
            sync_action(true, Some(right), left, true, true, false),
            SyncAction::Ignore
        );
        // Closed panel does nothing.
        assert_eq!(
            sync_action(false, Some(right), right, true, true, true),
            SyncAction::Ignore
        );
    }
}
