//! A collapsed sidebar shown for a moment over the content, the way Arc shows
//! its hidden sidebar when the pointer reaches the window's edge: a floating
//! glass card slides in above everything, with the content left where it is.
//!
//! The card shows the sidebar's own rows: the outline view moves into the
//! card's scroll view for the peek and back after it, so selection, menus,
//! drops and scrolling are the sidebar's. Only the outline moves; the split
//! view's arranged sidebar view stays put (AppKit forgets an arranged view
//! taken out of its split view). AppKit's own overlay (`_startPeeking`,
//! `_uncollapsePreferringOverlay`) pushes the content aside in a window that
//! isn't full screen, so it can't be used.

use std::cell::Cell;
use std::ptr::NonNull;
use std::rc::Rc;

use block2::StackBlock;
use objc2::rc::Retained;
use objc2::runtime::NSObjectProtocol;
use objc2::{Message, msg_send, sel};
use objc2_app_kit::{
    NSAnimationContext, NSAutoresizingMaskOptions, NSGlassEffectView, NSOutlineView, NSScrollView,
    NSView, NSWindowOrderingMode,
};
use objc2_foundation::{MainThreadMarker, NSPoint, NSRect, NSSize};

/// The card's distance from the window's edges, as the floating sidebar's.
const INSET: f64 = 8.;
const SLIDE_SECS: f64 = 0.18;

pub(super) struct Peek {
    card: Retained<NSGlassEffectView>,
    scroll: Retained<NSScrollView>,
    shown: Cell<bool>,
    /// Bumped by every show and hide: a slide that finishes after a newer
    /// one began leaves the rows where the newer one wants them.
    turn: Rc<Cell<u64>>,
    right: Cell<f64>,
    /// How much lower the card's rows would sit than the open sidebar's,
    /// taken out of its insets and given back with the scroll position.
    shift: Rc<Cell<f64>>,
}

impl Peek {
    pub(super) fn new(mtm: MainThreadMarker) -> Self {
        let card = NSGlassEffectView::new(mtm);
        let scroll = NSScrollView::new(mtm);
        scroll.setDrawsBackground(false);
        scroll.setHasVerticalScroller(true);
        scroll.setAutohidesScrollers(true);
        scroll.setAutomaticallyAdjustsContentInsets(false);
        scroll.setAutoresizingMask(
            NSAutoresizingMaskOptions::ViewWidthSizable | NSAutoresizingMaskOptions::ViewHeightSizable,
        );
        if scroll.respondsToSelector(sel!(setAllowedPocketEdges:)) {
            let _: () = unsafe { msg_send![&scroll, setAllowedPocketEdges: 0isize] };
        }
        card.setContentView(Some(&scroll));
        Self { card, scroll, shown: Cell::new(false), turn: Rc::new(Cell::new(0)), right: Cell::new(0.), shift: Rc::new(Cell::new(0.)) }
    }

    pub(super) fn is_shown(&self) -> bool {
        self.shown.get()
    }

    /// The card's trailing edge in the window, in points from its leading edge.
    pub(super) fn right(&self) -> f64 {
        self.right.get()
    }

    /// Slides the card in, `width` wide, holding `home`'s rows.
    pub(super) fn show(&self, home: &NSScrollView, outline: &NSOutlineView, width: f64) {
        if self.shown.get() {
            return;
        }
        let Some(window) = home.window() else {
            return;
        };
        // Above the toolbar too: the window's frame view, not its content view.
        let Some(frame_view) = window.contentView().and_then(|content| unsafe { content.superview() })
        else {
            return;
        };
        self.shown.set(true);
        self.turn.set(self.turn.get() + 1);
        let height = frame_view.bounds().size.height - 2. * INSET;
        let target = NSRect::new(NSPoint::new(INSET, INSET), NSSize::new(width, height));
        self.right.set(INSET + width);
        // Concentric with the window's corners, as the floating sidebar is.
        let corner: f64 = if window.respondsToSelector(sel!(_cornerRadius)) {
            unsafe { msg_send![&window, _cornerRadius] }
        } else {
            16.
        };
        self.card.setCornerRadius((corner - INSET).max(8.));
        let moving_in = self.scroll.documentView().is_none();
        if unsafe { self.card.superview() }.is_none() {
            self.card.setFrame(NSRect::new(NSPoint::new(-width - 2. * INSET, INSET), target.size));
            frame_view.addSubview_positioned_relativeTo(&self.card, NSWindowOrderingMode::Above, None);
        }
        if moving_in {
            let before = row_top(outline);
            let origin = home.contentView().bounds().origin;
            let mut insets = home.contentInsets();
            insets.bottom = 0.;
            self.scroll.setContentInsets(insets);
            home.setDocumentView(None);
            self.scroll.setDocumentView(Some(outline));
            self.card.layoutSubtreeIfNeeded();
            let clip = self.scroll.contentView();
            clip.scrollToPoint(origin);
            self.scroll.reflectScrolledClipView(&clip);
            // The rows stand where the open sidebar's do, so pinning the
            // peek (⌘B) opens the sidebar without them jumping.
            let lower = before - row_top(outline);
            self.shift.set(0.);
            if lower.is_finite() && lower.abs() > 0.5 && lower.abs() < 80. {
                self.shift.set(lower);
                insets.top -= lower;
                self.scroll.setContentInsets(insets);
                clip.scrollToPoint(NSPoint::new(origin.x, origin.y + lower));
                self.scroll.reflectScrolledClipView(&clip);
            }
        }
        slide(&self.card, target, None);
    }

    /// Slides the card out and gives `home` its rows back.
    pub(super) fn hide(&self, home: &Retained<NSScrollView>, outline: &Retained<NSOutlineView>, animated: bool) {
        if !self.shown.get() {
            return;
        }
        self.shown.set(false);
        let turn = self.turn.get() + 1;
        self.turn.set(turn);
        let (turns, card, scroll) = (self.turn.clone(), self.card.clone(), self.scroll.clone());
        let shift = self.shift.clone();
        let (home, outline) = (home.clone(), outline.clone());
        let settle = move || {
            if turns.get() != turn {
                return;
            }
            if scroll.documentView().is_some() {
                let mut origin = scroll.contentView().bounds().origin;
                origin.y -= shift.get();
                scroll.setDocumentView(None);
                home.setDocumentView(Some(&outline));
                let clip = home.contentView();
                clip.scrollToPoint(origin);
                home.reflectScrolledClipView(&clip);
            }
            card.removeFromSuperview();
        };
        if animated {
            let frame = self.card.frame();
            let away = NSRect::new(NSPoint::new(-frame.size.width - 2. * INSET, frame.origin.y), frame.size);
            slide(&self.card, away, Some(Rc::new(settle)));
        } else {
            settle();
        }
    }
}

/// The first row's top edge in window coordinates (y up).
fn row_top(outline: &NSOutlineView) -> f64 {
    if outline.numberOfRows() == 0 {
        return f64::NAN;
    }
    let rect = outline.convertRect_toView(outline.rectOfRow(0), None);
    rect.origin.y + rect.size.height
}

fn slide(card: &NSView, to: NSRect, then: Option<Rc<dyn Fn()>>) {
    let card = card.retain();
    let done = StackBlock::new(move || {
        if let Some(then) = &then {
            then();
        }
    })
    .copy();
    NSAnimationContext::runAnimationGroup_completionHandler(
        &StackBlock::new(move |context: NonNull<NSAnimationContext>| {
            unsafe { context.as_ref() }.setDuration(SLIDE_SECS);
            let animator: Retained<NSView> = unsafe { msg_send![&*card, animator] };
            animator.setFrame(to);
        }),
        Some(&done),
    );
}
