use std::cell::OnceCell;
use std::path::PathBuf;

use finder_fs::tags::Tag;
use gpui::{Context, Window, point, px, size};
use native_gpui::surfaces::SurfaceEdge;
use native_gpui::tokens::Appearance;
use native_gpui::{NativePopover, PopoverBehavior, PopoverOptions, present_popover};
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, Bool, NSObjectProtocol, ProtocolObject, Sel};
use objc2::{MainThreadMarker, MainThreadOnly, Message, define_class, msg_send, sel};
use objc2_app_kit::{
    NSAppearance, NSAttachmentAttributeName, NSAttributedStringAttachmentConveniences,
    NSBezierPath, NSButton, NSCell, NSColor, NSControl, NSControlTextEditingDelegate, NSFont,
    NSFontAttributeName, NSForegroundColorAttributeName, NSImageScaling, NSImageView,
    NSMutableParagraphStyle, NSParagraphStyleAttributeName, NSScrollView, NSStringDrawing,
    NSTextAlignment, NSTextAttachment, NSTextAttachmentCell, NSTextField, NSTextFieldDelegate,
    NSTextView, NSView,
};
use objc2_foundation::{
    NSAttributedString, NSAttributedStringKey, NSDictionary, NSMutableAttributedString,
    NSNotification, NSNumber, NSObject, NSPoint, NSRange, NSRect, NSSize, NSString,
};

use crate::app::FinderDemo;
use crate::tags::{all, held_tags, retag, tag_disc, tag_ns_color};

const WIDTH: f64 = 238.;
const HEIGHT: f64 = 165.;
const LIST_Y: f64 = 6.;
const LIST_H: f64 = 105.;
const ROW: f64 = 19.;
const ROW_X: f64 = 11.;
const ROW_W: f64 = WIDTH - ROW_X - 12.;
const SWATCH: f64 = 16.;
const NAME_X: f64 = 15.;
const TOKEN_H: f64 = 15.;
const TOKEN_PAD: f64 = 10.;
const TOKEN_TEXT: f64 = 11.;
const TOKEN_RADIUS: f64 = 2.;

pub(crate) struct TagEditor {
    popover: NativePopover,
    field: Retained<NSTextField>,
    shared: Vec<String>,
    paths: Vec<PathBuf>,
}

fn rect(x: f64, y: f64, width: f64, height: f64) -> NSRect {
    NSRect::new(NSPoint::new(x, y), NSSize::new(width, height))
}

fn token_attributes(color: &NSColor) -> Retained<NSDictionary<NSAttributedStringKey, AnyObject>> {
    let style = NSMutableParagraphStyle::new();
    style.setAlignment(NSTextAlignment::Center);
    let font = NSFont::systemFontOfSize(TOKEN_TEXT);
    NSDictionary::from_slices(
        &[
            unsafe { NSFontAttributeName },
            unsafe { NSForegroundColorAttributeName },
            unsafe { NSParagraphStyleAttributeName },
        ],
        &[font.as_ref(), color.as_ref(), style.as_ref()],
    )
}

define_class!(
    #[unsafe(super(NSTextAttachmentCell, NSCell, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "NGTagToken"]
    struct Token;

    impl Token {
        #[unsafe(method(cellSize))]
        fn cell_size(&self) -> NSSize {
            let attributes = token_attributes(&NSColor::controlTextColor());
            let text = unsafe { self.stringValue().sizeWithAttributes(Some(&attributes)) };
            NSSize::new((text.width + TOKEN_PAD).ceil(), TOKEN_H)
        }

        #[unsafe(method(cellBaselineOffset))]
        fn cell_baseline_offset(&self) -> NSPoint {
            NSPoint::new(0., -3.)
        }

        #[unsafe(method(drawWithFrame:inView:))]
        fn draw_with_frame(&self, frame: NSRect, view: Option<&NSView>) {
            self.draw(frame, view);
        }
    }
);

impl Token {
    fn new(tag: &Tag, mtm: MainThreadMarker) -> Retained<Self> {
        let name = NSString::from_str(&tag.name);
        let token: Retained<Self> = unsafe { msg_send![Self::alloc(mtm), initTextCell: &*name] };
        unsafe { token.setRepresentedObject(Some(&NSNumber::new_u8(tag.color))) };
        token
    }

    fn color(&self) -> u8 {
        self.representedObject()
            .and_then(|color| color.downcast::<NSNumber>().ok())
            .map_or(0, |color| color.as_u8())
    }

    fn tag(&self) -> Tag {
        Tag {
            name: self.stringValue().to_string(),
            color: self.color(),
        }
    }

    /// TextKit 2 draws attachments in its own views, inside the text view holding the selection.
    fn selected(&self, view: Option<&NSView>) -> bool {
        let first = view.map(|view| view.retain());
        let mut views = std::iter::successors(first, |at| unsafe { at.superview() });
        let Some(text) = views.find_map(|at| at.downcast::<NSTextView>().ok()) else {
            return false;
        };
        let Some(storage) = (unsafe { text.textStorage() }) else {
            return false;
        };
        let range = text.selectedRange();
        let len = storage.length();
        if range.location >= len || range.length == 0 {
            return false;
        }
        let end = range.location.saturating_add(range.length).min(len);
        (range.location..end).any(|index| {
            token_at(&storage, index, None).is_some_and(|token| std::ptr::eq(&*token, self))
        })
    }

    fn draw(&self, frame: NSRect, view: Option<&NSView>) {
        let flipped = view.is_some_and(|view| view.isFlipped());
        let pill = NSRect::new(
            NSPoint::new(frame.origin.x + 1., frame.origin.y + f64::from(flipped)),
            NSSize::new(frame.size.width - 2., frame.size.height - 1.),
        );
        let path = NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(
            pill,
            TOKEN_RADIUS,
            TOKEN_RADIUS,
        );
        let dark = Appearance::of(&NSAppearance::currentDrawingAppearance()) == Appearance::Dark;
        let color = tag_ns_color(self.color());
        match &color {
            Some(color) => color.colorWithAlphaComponent(if dark { 0.6 } else { 0.25 }),
            None => NSColor::quaternaryLabelColor(),
        }
        .setFill();
        path.fill();
        if let Some(color) = color {
            color
                .colorWithAlphaComponent(if dark { 0.6 } else { 0.5 })
                .setFill();
            path.fill();
        }
        let text = if self.selected(view) {
            NSColor::alternateSelectedControlTextColor()
        } else {
            NSColor::controlTextColor()
        };
        let lower = if flipped { 1. } else { -1. };
        let rect = NSRect::new(
            NSPoint::new(frame.origin.x, frame.origin.y + lower),
            frame.size,
        );
        unsafe {
            self.stringValue()
                .drawInRect_withAttributes(rect, Some(&token_attributes(&text)))
        };
    }
}

fn token_at(
    text: &NSAttributedString,
    at: usize,
    run: Option<&mut NSRange>,
) -> Option<Retained<Token>> {
    if at >= text.length() {
        return None;
    }
    let run = run.map_or(std::ptr::null_mut(), std::ptr::from_mut);
    let found =
        unsafe { text.attribute_atIndex_effectiveRange(NSAttachmentAttributeName, at, run) }?;
    let cell = found
        .downcast::<NSTextAttachment>()
        .ok()?
        .attachmentCell()?;
    let cell: &AnyObject = cell.as_ref();
    Some(cell.downcast_ref::<Token>()?.retain())
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "NGTagFieldDelegate"]
    struct Tokeniser;

    unsafe impl NSObjectProtocol for Tokeniser {}

    unsafe impl NSControlTextEditingDelegate for Tokeniser {
        #[unsafe(method(controlTextDidChange:))]
        fn control_text_did_change(&self, notification: &NSNotification) {
            let Some(object) = notification.object() else {
                return;
            };
            let Some(field) = object.downcast_ref::<NSTextField>() else {
                return;
            };
            if read(field).1.iter().any(|run| run.contains(',')) {
                show(field, &tags_in(field));
            }
        }

        /// A field that applies as editing ends lets Return end it too; the popover's stays open.
        #[unsafe(method(control:textView:doCommandBySelector:))]
        fn do_command(&self, control: &NSControl, _: &NSTextView, selector: Sel) -> Bool {
            let Some(field) = control.downcast_ref::<NSTextField>() else {
                return Bool::NO;
            };
            if selector != sel!(insertNewline:) || typed(&read(field).1).next().is_none() {
                return Bool::NO;
            }
            show(field, &tags_in(field));
            Bool::new(
                !field
                    .cell()
                    .is_some_and(|cell| cell.sendsActionOnEndEditing()),
            )
        }
    }

    unsafe impl NSTextFieldDelegate for Tokeniser {}
);

fn tokeniser(mtm: MainThreadMarker) -> Retained<Tokeniser> {
    thread_local! {
        static DELEGATE: OnceCell<Retained<Tokeniser>> = const { OnceCell::new() };
    }
    DELEGATE.with(|delegate| {
        delegate
            .get_or_init(|| unsafe { msg_send![Tokeniser::alloc(mtm), init] })
            .clone()
    })
}

fn editor(field: &NSTextField) -> Option<Retained<NSTextView>> {
    field.currentEditor()?.downcast::<NSTextView>().ok()
}

fn read(field: &NSTextField) -> (Vec<Tag>, Vec<String>) {
    let text = match editor(field).and_then(|editor| unsafe { editor.textStorage() }) {
        Some(storage) => Retained::into_super(Retained::into_super(storage)),
        None => field.attributedStringValue(),
    };
    read_attributed(&text)
}

fn read_attributed(text: &NSAttributedString) -> (Vec<Tag>, Vec<String>) {
    let string = text.string();
    let total = string.length().min(text.length());
    let (mut tokens, mut typed) = (Vec::new(), Vec::new());
    let mut at = 0;
    while at < total {
        let mut run = NSRange::new(at, 1);
        match token_at(text, at, Some(&mut run)) {
            Some(token) => tokens.push(token.tag()),
            None => {
                let start = run.location.min(total);
                let end = start.saturating_add(run.length).min(total);
                if end > start {
                    typed.push(
                        string
                            .substringWithRange(NSRange::new(start, end - start))
                            .to_string(),
                    );
                }
            }
        }
        at = run
            .location
            .saturating_add(run.length.max(1))
            .max(at.saturating_add(1));
    }
    (tokens, typed)
}

fn typed(runs: &[String]) -> impl Iterator<Item = &str> {
    runs.iter()
        .flat_map(|run| run.split(','))
        .map(str::trim)
        .filter(|name| !name.is_empty())
}

pub(crate) fn tags_in(field: &NSTextField) -> Vec<Tag> {
    let (tokens, runs) = read(field);
    let listed = all();
    let typed = typed(&runs).map(|name| tag_named(&listed, name));
    let mut tags: Vec<Tag> = Vec::new();
    for tag in tokens.into_iter().chain(typed) {
        if !tags.iter().any(|held| held.name == tag.name) {
            tags.push(tag);
        }
    }
    tags
}

fn show(field: &NSTextField, tags: &[Tag]) {
    let mtm = MainThreadMarker::from(field);
    let text = NSMutableAttributedString::new();
    for tag in tags {
        let token = Token::new(tag, mtm);
        let cell: &NSTextAttachmentCell = &token;
        let attachment = NSTextAttachment::new();
        attachment.setAttachmentCell(Some(ProtocolObject::from_ref(cell)));
        text.appendAttributedString(&NSAttributedString::attributedStringWithAttachment(
            &attachment,
        ));
    }
    let font = NSFont::systemFontOfSize(NSFont::systemFontSize());
    unsafe {
        text.addAttribute_value_range(
            NSFontAttributeName,
            font.as_ref(),
            NSRange::new(0, text.length()),
        )
    };
    let Some(editor) = editor(field) else {
        field.setAttributedStringValue(&text);
        return;
    };
    let whole = NSRange::new(0, editor.string().length());
    if editor.shouldChangeTextInRange_replacementString(whole, Some(&text.string())) {
        if let Some(storage) = unsafe { editor.textStorage() } {
            storage.replaceCharactersInRange_withAttributedString(whole, &text);
        }
        editor.didChangeText();
    }
    editor.setSelectedRange(NSRange::new(text.length(), 0));
}

pub(crate) fn tag_field(
    mtm: MainThreadMarker,
    frame: NSRect,
    tags: &[Tag],
) -> Retained<NSTextField> {
    let field = NSTextField::initWithFrame(NSTextField::alloc(mtm), frame);
    field.setAllowsEditingTextAttributes(true);
    field.setImportsGraphics(true);
    if let Some(cell) = field.cell() {
        cell.setWraps(true);
        cell.setScrollable(false);
    }
    field.setFont(Some(&NSFont::systemFontOfSize(NSFont::systemFontSize())));
    unsafe { field.setDelegate(Some(ProtocolObject::from_ref(&*tokeniser(mtm)))) };
    show(&field, tags);
    field
}

fn tag_named(listed: &[Tag], name: &str) -> Tag {
    let lower = name.to_lowercase();
    listed
        .iter()
        .find(|tag| tag.name.to_lowercase() == lower)
        .cloned()
        .unwrap_or_else(|| Tag {
            name: name.to_string(),
            color: 0,
        })
}

impl FinderDemo {
    pub(crate) fn edit_tags(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(editor) = &self.tag_editor {
            let shown = editor.popover.is_shown();
            self.close_tag_editor(cx);
            if shown {
                return;
            }
        }
        let paths = self.paths();
        let Some(first) = paths.first() else {
            return;
        };
        let mut held = held_tags(first);
        for path in &paths[1..] {
            let also = finder_fs::tags::of(path);
            held.retain(|tag| also.iter().any(|other| other.name == tag.name));
        }
        let shared: Vec<String> = held.iter().map(|tag| tag.name.clone()).collect();
        let title = match paths.len() {
            1 => format!(
                "Assign tags to \u{201c}{}\u{201d}",
                first.file_name().unwrap_or_default().to_string_lossy()
            ),
            count => format!("Assign tags to {count} items"),
        };
        let listed = all();
        let spec = PopoverOptions {
            size: size(px(WIDTH as f32), px(HEIGHT as f32)),
            edge: SurfaceEdge::Below,
            behavior: PopoverBehavior::Transient,
            animates: true,
        };
        let middle = window.viewport_size();
        let anchor = self.icon_anchor_or(point(middle.width / 2., middle.height / 2.));
        let demo = cx.entity().downgrade();
        let mut built = None;
        let popover = present_popover(window, cx, &anchor, spec, |mtm, actions| {
            let view = NSView::initWithFrame(NSView::alloc(mtm), rect(0., 0., WIDTH, HEIGHT));
            let label = NSTextField::labelWithString(&NSString::from_str(&title), mtm);
            label.setFrame(rect(12., 146., WIDTH - 24., 14.));
            label.setFont(Some(&NSFont::systemFontOfSize(
                NSFont::smallSystemFontSize(),
            )));
            label.setAlignment(NSTextAlignment::Center);
            view.addSubview(&label);

            let field = tag_field(mtm, rect(5., 118., WIDTH - 10., 22.), &held);
            view.addSubview(&field);
            built = Some(field.clone());

            let on_return = demo.clone();
            actions.on_action(&field, move |_, app| {
                on_return
                    .update(app, |this, cx| this.close_tag_editor(cx))
                    .ok();
            });

            let tall = (listed.len() as f64 * ROW).max(LIST_H);
            let rows = NSView::initWithFrame(NSView::alloc(mtm), rect(0., 0., WIDTH, tall));
            for (at, tag) in listed.iter().enumerate() {
                let y = tall - (at as f64 + 1.) * ROW;
                let swatch =
                    NSImageView::imageViewWithImage(&tag_disc(tag.color, 12., 1.5, false), mtm);
                swatch.setImageScaling(NSImageScaling::ScaleNone);
                swatch.setFrame(rect(ROW_X, y + 2., SWATCH, SWATCH));
                rows.addSubview(&swatch);
                let name = NSTextField::labelWithString(&NSString::from_str(&tag.name), mtm);
                name.setFrame(rect(ROW_X + NAME_X, y + 3., ROW_W - NAME_X, 16.));
                rows.addSubview(&name);
                let button =
                    NSButton::initWithFrame(NSButton::alloc(mtm), rect(ROW_X, y, ROW_W, ROW));
                button.setTitle(&NSString::from_str(&tag.name));
                button.setTransparent(true);
                let (field, tag, pick) = (field.clone(), tag.clone(), demo.clone());
                actions.on_action(&button, move |_, app| {
                    let mut now = tags_in(&field);
                    if !now.iter().any(|held| held.name == tag.name) {
                        now.push(tag.clone());
                        show(&field, &now);
                    }
                    pick.update(app, |this, cx| this.commit_tags(cx)).ok();
                });
                rows.addSubview(&button);
            }
            let list = NSScrollView::initWithFrame(
                NSScrollView::alloc(mtm),
                rect(0., LIST_Y, WIDTH, LIST_H),
            );
            list.setDrawsBackground(false);
            list.setHasVerticalScroller(true);
            list.setAutohidesScrollers(true);
            list.setDocumentView(Some(&rows));
            let clip = list.contentView();
            clip.scrollToPoint(NSPoint::new(0., tall - LIST_H));
            list.reflectScrolledClipView(&clip);
            view.addSubview(&list);
            view
        });
        let (Some(popover), Some(field)) = (popover, built) else {
            return;
        };
        if let Some(window) = field.window() {
            window.makeFirstResponder(Some(&field));
            if let Some(editor) = field.currentEditor() {
                editor.setSelectedRange(NSRange::new(editor.string().length(), 0));
            }
        }
        let popover = popover.on_close(window, cx, move |_, app| {
            demo.update(app, |this, cx| {
                if this
                    .tag_editor
                    .as_ref()
                    .is_some_and(|editor| !editor.popover.is_shown())
                {
                    this.commit_tags(cx);
                    this.tag_editor = None;
                    cx.notify();
                }
            })
            .ok();
        });
        self.tag_editor = Some(TagEditor {
            popover,
            field,
            shared,
            paths,
        });
    }

    fn close_tag_editor(&mut self, cx: &mut Context<Self>) {
        self.commit_tags(cx);
        if let Some(editor) = self.tag_editor.take() {
            editor.popover.close();
        }
    }

    /// Writes only the change since the last write, so a tag not every item shares stays put.
    fn commit_tags(&mut self, cx: &mut Context<Self>) {
        let Some(editor) = &mut self.tag_editor else {
            return;
        };
        let now = tags_in(&editor.field);
        let names = now.iter().map(|tag| tag.name.clone()).collect();
        let before = std::mem::replace(&mut editor.shared, names);
        let add: Vec<Tag> = now
            .into_iter()
            .filter(|tag| !before.contains(&tag.name))
            .collect();
        let remove: Vec<String> = before
            .into_iter()
            .filter(|name| !editor.shared.contains(name))
            .collect();
        if add.is_empty() && remove.is_empty() {
            return;
        }
        retag(
            editor.paths.clone(),
            move |paths| _ = finder_fs::tags::apply(paths, &add, &remove),
            cx,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn token_at_and_read_attributed_handle_empty_oob_and_surrogate_pairs() {
        let empty = NSAttributedString::from_nsstring(&NSString::from_str(""));
        assert!(token_at(&empty, 0, None).is_none());
        assert!(token_at(&empty, 99, None).is_none());
        let (tokens, typed) = read_attributed(&empty);
        assert!(tokens.is_empty());
        assert!(typed.is_empty());

        let emoji = NSAttributedString::from_nsstring(&NSString::from_str("work, 🎉🚀, home"));
        assert!(token_at(&emoji, emoji.length(), None).is_none());
        let (tokens, typed) = read_attributed(&emoji);
        assert!(tokens.is_empty());
        assert_eq!(typed, vec!["work, 🎉🚀, home"]);
    }
}
