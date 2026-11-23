//! The Convert Media dialog: format, resolution, frame rate, quality and a file size to fit.

use std::cell::RefCell;
use std::path::PathBuf;

use finder_fs::ops::{
    FRAME_RATES, MediaFormat, MediaQuality, MediaSettings, Op, Quick, RESOLUTIONS,
};
use gpui::Context;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, ProtocolObject, Sel};
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{
    NSApplication, NSBackingStoreType, NSBeep, NSButton, NSColor, NSComboBox, NSControlStateValueOff,
    NSControlStateValueOn, NSModalResponseCancel, NSModalResponseOK, NSPopUpButton,
    NSTextAlignment, NSTextField, NSView, NSWindow, NSWindowDelegate, NSWindowStyleMask,
};
use objc2_foundation::{
    NSInteger, NSObject, NSObjectProtocol, NSPoint, NSRect, NSSize, NSString, NSUserDefaults,
};

use crate::app::FinderDemo;
use crate::data::Face;
use crate::ops::After;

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
        let face = match kind {
            MediaKind::Movie => Face::Movie,
            MediaKind::Sound => Face::Audio,
            MediaKind::Picture => Face::Image,
        };
        faces.iter().all(|f| *f == face).then_some(kind)
    }

    fn formats(self) -> &'static [MediaFormat] {
        match self {
            MediaKind::Movie => &MediaFormat::MOVIE,
            MediaKind::Sound => &MediaFormat::SOUND,
            MediaKind::Picture => &MediaFormat::PICTURE,
        }
    }

    fn name(self) -> &'static str {
        match self {
            MediaKind::Movie => "Movie",
            MediaKind::Sound => "Sound",
            MediaKind::Picture => "Picture",
        }
    }

    /// A size worth suggesting, in the unit at the same index of `UNITS`.
    fn suggested(self) -> (&'static str, usize) {
        match self {
            MediaKind::Movie => ("25", 1),
            MediaKind::Sound => ("5", 1),
            MediaKind::Picture => ("500", 0),
        }
    }
}

const SAME: &str = "Same as Source";
const UNITS: [(&str, f64); 3] = [("KB", 1e3), ("MB", 1e6), ("GB", 1e9)];
const SIZES: [&str; 7] = ["1", "5", "8", "10", "25", "50", "100"];

impl FinderDemo {
    pub(crate) fn ask_convert_media(&self, items: Vec<PathBuf>, cx: &mut Context<Self>) {
        let Some(kind) = MediaKind::of(&self.chosen_faces()) else {
            return;
        };
        // From a task, outside GPUI's borrow of the app, which the modal loop would re-enter.
        cx.spawn(async move |this, cx| {
            let Some(mtm) = MainThreadMarker::new() else {
                return;
            };
            let Some(settings) = choose(mtm, kind) else {
                return;
            };
            let op = Op::Quick(Quick::ConvertMedia { items, settings });
            this.update(cx, |this, cx| this.run_op(op, After::Rename, cx))
                .ok();
        })
        .detach();
    }
}

struct Controls {
    kind: MediaKind,
    format: Retained<NSPopUpButton>,
    resolution: Option<Retained<NSPopUpButton>>,
    frame_rate: Option<Retained<NSPopUpButton>>,
    quality: Retained<NSPopUpButton>,
    limit: Retained<NSButton>,
    size: Retained<NSComboBox>,
    unit: Retained<NSPopUpButton>,
    audio: Option<Retained<NSButton>>,
    /// Each row's label beside its popup, dimmed with it.
    labels: Vec<(Retained<NSTextField>, Retained<NSPopUpButton>)>,
}

impl Controls {
    fn format(&self) -> MediaFormat {
        let formats = self.kind.formats();
        formats[index(&self.format).min(formats.len() - 1)]
    }

    fn limited(&self) -> bool {
        self.limit.state() == NSControlStateValueOn
    }

    fn target_bytes(&self) -> Option<u64> {
        let text = self.size.stringValue().to_string().replace(',', ".");
        let value: f64 = text.trim().parse().ok()?;
        let unit = UNITS[index(&self.unit).min(UNITS.len() - 1)].1;
        (value.is_finite() && value * unit >= 1_000.).then(|| (value * unit) as u64)
    }

    /// Greys out what the chosen format or a size limit makes moot.
    fn refresh(&self) {
        let format = self.format();
        let picture = format.has_picture();
        if let Some(resolution) = &self.resolution {
            resolution.setEnabled(picture);
        }
        if let Some(frame_rate) = &self.frame_rate {
            frame_rate.setEnabled(picture);
        }
        if let Some(audio) = &self.audio {
            audio.setEnabled(picture);
        }
        self.quality
            .setEnabled(!self.limited() && (format.is_lossy() || !format.is_still()));
        self.size.setEnabled(self.limited());
        self.unit.setEnabled(self.limited());
        for (label, popup) in &self.labels {
            let color = if popup.isEnabled() {
                NSColor::labelColor()
            } else {
                NSColor::disabledControlTextColor()
            };
            label.setTextColor(Some(&color));
        }
    }

    fn settings(&self) -> Option<MediaSettings> {
        let target_bytes = match self.limited() {
            true => Some(self.target_bytes()?),
            false => None,
        };
        let picked = |popup: &Option<Retained<NSPopUpButton>>| {
            popup.as_ref().map_or(0, |popup| index(popup))
        };
        Some(MediaSettings {
            format: self.format(),
            resolution: picked(&self.resolution)
                .checked_sub(1)
                .and_then(|at| RESOLUTIONS.get(at))
                .map(|(shorter, _)| *shorter),
            frame_rate: picked(&self.frame_rate)
                .checked_sub(1)
                .and_then(|at| FRAME_RATES.get(at))
                .copied(),
            quality: MediaQuality::ALL[index(&self.quality).min(MediaQuality::ALL.len() - 1)],
            target_bytes,
            audio: self
                .audio
                .as_ref()
                .is_none_or(|audio| audio.state() == NSControlStateValueOn),
        })
    }

    fn remember(&self) {
        let defaults = NSUserDefaults::standardUserDefaults();
        let put = |name: &str, value: NSInteger| {
            defaults.setInteger_forKey(value, &key(self.kind, name));
        };
        put("Format", index(&self.format) as NSInteger);
        if let Some(resolution) = &self.resolution {
            put("Resolution", index(resolution) as NSInteger);
        }
        if let Some(frame_rate) = &self.frame_rate {
            put("FrameRate", index(frame_rate) as NSInteger);
        }
        put("Quality", index(&self.quality) as NSInteger);
        put("Limit", self.limited() as NSInteger + 1);
        put("Unit", index(&self.unit) as NSInteger + 1);
        if let Some(audio) = &self.audio {
            put("Audio", (audio.state() == NSControlStateValueOn) as NSInteger + 1);
        }
        let size = self.size.stringValue();
        unsafe { defaults.setObject_forKey(Some(&*size), &key(self.kind, "Size")) };
    }
}

fn key(kind: MediaKind, name: &str) -> Retained<NSString> {
    NSString::from_str(&format!("ConvertMedia{}{name}", kind.name()))
}

/// What was remembered under `name`; 0 when nothing was.
fn recalled(kind: MediaKind, name: &str) -> NSInteger {
    NSUserDefaults::standardUserDefaults().integerForKey(&key(kind, name))
}

fn index(popup: &NSPopUpButton) -> usize {
    popup.indexOfSelectedItem().max(0) as usize
}

struct DialogIvars {
    controls: RefCell<Option<Controls>>,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = DialogIvars]
    struct MediaDialog;

    unsafe impl NSObjectProtocol for MediaDialog {}

    unsafe impl NSWindowDelegate for MediaDialog {
        #[unsafe(method(windowShouldClose:))]
        fn window_should_close(&self, _sender: *mut AnyObject) -> bool {
            NSApplication::sharedApplication(self.mtm()).stopModalWithCode(NSModalResponseCancel);
            true
        }
    }

    impl MediaDialog {
        #[unsafe(method(ngRefresh:))]
        fn ng_refresh(&self, _sender: *mut AnyObject) {
            if let Some(controls) = &*self.ivars().controls.borrow() {
                controls.refresh();
            }
        }

        #[unsafe(method(ngConvert:))]
        fn ng_convert(&self, _sender: *mut AnyObject) {
            let controls = self.ivars().controls.borrow();
            let Some(controls) = &*controls else {
                return;
            };
            // A size still being typed counts: end the edit so the field holds it.
            if let Some(window) = controls.size.window() {
                window.makeFirstResponder(None);
            }
            if controls.settings().is_none() {
                NSBeep();
                if let Some(window) = controls.size.window() {
                    window.makeFirstResponder(Some(&controls.size));
                }
                return;
            }
            NSApplication::sharedApplication(self.mtm()).stopModalWithCode(NSModalResponseOK);
        }

        #[unsafe(method(ngCancel:))]
        fn ng_cancel(&self, _sender: *mut AnyObject) {
            NSApplication::sharedApplication(self.mtm()).stopModalWithCode(NSModalResponseCancel);
        }
    }
);

const WIDTH: f64 = 426.;
const ROW: f64 = 32.;
const LABEL_X: f64 = 20.;
const LABEL_W: f64 = 92.;
const FIELD_X: f64 = 116.;
const FIELD_W: f64 = WIDTH - FIELD_X - 24.;
const BOTTOM: f64 = 24.;
const TOP: f64 = 24.;

fn label(mtm: MainThreadMarker, text: &str, y: f64) -> Retained<NSTextField> {
    let field = NSTextField::labelWithString(&NSString::from_str(text), mtm);
    field.setAlignment(NSTextAlignment::Right);
    field.setFrame(rect(LABEL_X, y + 4., LABEL_W, 18.));
    field
}

fn popup(
    mtm: MainThreadMarker,
    titles: &[String],
    chosen: usize,
    frame: NSRect,
    target: &MediaDialog,
) -> Retained<NSPopUpButton> {
    let button = NSPopUpButton::initWithFrame_pullsDown(NSPopUpButton::alloc(mtm), frame, false);
    for title in titles {
        button.addItemWithTitle(&NSString::from_str(title));
    }
    button.selectItemAtIndex(chosen.min(titles.len().saturating_sub(1)) as NSInteger);
    unsafe {
        button.setTarget(Some(target));
        button.setAction(Some(sel!(ngRefresh:)));
    }
    button
}

fn checkbox(
    mtm: MainThreadMarker,
    title: &str,
    on: bool,
    frame: NSRect,
    target: &MediaDialog,
    action: Option<Sel>,
) -> Retained<NSButton> {
    let button = unsafe {
        NSButton::checkboxWithTitle_target_action(
            &NSString::from_str(title),
            action.map(|_| target as &AnyObject),
            action,
            mtm,
        )
    };
    button.setState(if on {
        NSControlStateValueOn
    } else {
        NSControlStateValueOff
    });
    button.setFrame(frame);
    button
}

fn push_button(
    mtm: MainThreadMarker,
    title: &str,
    key: &str,
    target: &MediaDialog,
    action: Sel,
    frame: NSRect,
) -> Retained<NSButton> {
    let button = unsafe {
        NSButton::buttonWithTitle_target_action(
            &NSString::from_str(title),
            Some(target),
            Some(action),
            mtm,
        )
    };
    button.setKeyEquivalent(&NSString::from_str(key));
    button.setFrame(frame);
    button
}

/// Rows from the bottom up: each sits one row above the last.
struct Rows {
    y: f64,
}

impl Rows {
    fn next(&mut self) -> f64 {
        let y = self.y;
        self.y += ROW;
        y
    }
}

fn choose(mtm: MainThreadMarker, kind: MediaKind) -> Option<MediaSettings> {
    let moving = kind == MediaKind::Movie;
    let sized = kind != MediaKind::Sound;
    let dialog = MediaDialog::alloc(mtm).set_ivars(DialogIvars {
        controls: RefCell::new(None),
    });
    let dialog: Retained<MediaDialog> = unsafe { msg_send![super(dialog), init] };
    let titles = |items: &mut dyn Iterator<Item = String>| -> Vec<String> {
        std::iter::once(SAME.to_string()).chain(items).collect()
    };
    let remembered = |name: &str| recalled(kind, name).max(0) as usize;
    let flag = |name: &str, otherwise: bool| match recalled(kind, name) {
        0 => otherwise,
        stored => stored == 2,
    };

    // Bottom up: buttons, then the audio switch, then the rows.
    let mut rows = Rows {
        y: BOTTOM + 26. + if moving { 50. } else { 24. },
    };
    let audio = moving.then(|| {
        checkbox(
            mtm,
            "Include Audio",
            flag("Audio", true),
            rect(FIELD_X, BOTTOM + 26. + 22., 160., 18.),
            &dialog,
            None,
        )
    });
    let size_y = rows.next();
    let (suggested, unit_at) = kind.suggested();
    let limit = checkbox(
        mtm,
        "Limit to",
        flag("Limit", false),
        rect(FIELD_X, size_y + 4., 76., 18.),
        &dialog,
        Some(sel!(ngRefresh:)),
    );
    let size = NSComboBox::initWithFrame(
        NSComboBox::alloc(mtm),
        rect(FIELD_X + 80., size_y + 1., 88., 24.),
    );
    for preset in SIZES {
        unsafe { size.addItemWithObjectValue(&NSString::from_str(preset)) };
    }
    size.setNumberOfVisibleItems(SIZES.len() as NSInteger);
    let stored = NSUserDefaults::standardUserDefaults()
        .stringForKey(&key(kind, "Size"))
        .map(|s| s.to_string())
        .filter(|s| !s.trim().is_empty());
    size.setStringValue(&NSString::from_str(stored.as_deref().unwrap_or(suggested)));
    let unit = popup(
        mtm,
        &UNITS.map(|(name, _)| name.to_string()),
        match recalled(kind, "Unit") {
            0 => unit_at,
            stored => stored as usize - 1,
        },
        rect(FIELD_X + 174., size_y, 72., 26.),
        &dialog,
    );
    let quality_y = rows.next();
    let quality = popup(
        mtm,
        &MediaQuality::ALL.map(|q| q.title().to_string()),
        remembered("Quality"),
        rect(FIELD_X, quality_y, FIELD_W, 26.),
        &dialog,
    );
    let frame_rate = moving.then(|| {
        let y = rows.next();
        (
            y,
            popup(
                mtm,
                &titles(&mut FRAME_RATES.iter().map(|rate| format!("{rate} fps"))),
                remembered("FrameRate"),
                rect(FIELD_X, y, FIELD_W, 26.),
                &dialog,
            ),
        )
    });
    let resolution = sized.then(|| {
        let y = rows.next();
        (
            y,
            popup(
                mtm,
                &titles(&mut RESOLUTIONS.iter().map(|(_, name)| name.to_string())),
                remembered("Resolution"),
                rect(FIELD_X, y, FIELD_W, 26.),
                &dialog,
            ),
        )
    });
    let format_y = rows.next();
    let format = popup(
        mtm,
        &kind
            .formats()
            .iter()
            .map(|format| format.title().to_string())
            .collect::<Vec<_>>(),
        remembered("Format"),
        rect(FIELD_X, format_y, FIELD_W, 26.),
        &dialog,
    );
    let height = rows.y - ROW + 26. + TOP;

    let window = unsafe {
        NSWindow::initWithContentRect_styleMask_backing_defer(
            NSWindow::alloc(mtm),
            rect(0., 0., WIDTH, height),
            NSWindowStyleMask::Titled | NSWindowStyleMask::Closable,
            NSBackingStoreType::Buffered,
            false,
        )
    };
    unsafe { window.setReleasedWhenClosed(false) };
    crate::chrome::toolbar::system_corners_of(&window);
    window.setTitle(&NSString::from_str("Convert Media"));
    let view: Retained<NSView> = window.contentView()?;
    let mut labels = Vec::new();
    let mut row = |name: &str, y: f64, popup: &Retained<NSPopUpButton>| {
        let text = label(mtm, name, y);
        view.addSubview(&text);
        view.addSubview(popup);
        labels.push((text, popup.clone()));
    };
    row("Format:", format_y, &format);
    if let Some((y, resolution)) = &resolution {
        row("Resolution:", *y, resolution);
    }
    if let Some((y, frame_rate)) = &frame_rate {
        row("Frame Rate:", *y, frame_rate);
    }
    row("Quality:", quality_y, &quality);
    view.addSubview(&label(mtm, "File Size:", size_y));
    view.addSubview(&limit);
    view.addSubview(&size);
    view.addSubview(&unit);
    if let Some(audio) = &audio {
        view.addSubview(audio);
    }
    let cancel = push_button(
        mtm,
        "Cancel",
        "\u{1b}",
        &dialog,
        sel!(ngCancel:),
        rect(WIDTH - 24. - 96. - 6. - 76., BOTTOM, 76., 26.),
    );
    let convert = push_button(
        mtm,
        "Convert",
        "\r",
        &dialog,
        sel!(ngConvert:),
        rect(WIDTH - 24. - 96., BOTTOM, 96., 26.),
    );
    view.addSubview(&cancel);
    view.addSubview(&convert);

    *dialog.ivars().controls.borrow_mut() = Some(Controls {
        kind,
        format,
        resolution: resolution.map(|(_, popup)| popup),
        frame_rate: frame_rate.map(|(_, popup)| popup),
        quality,
        limit,
        size,
        unit,
        audio,
        labels,
    });
    if let Some(controls) = &*dialog.ivars().controls.borrow() {
        controls.refresh();
    }
    window.setDelegate(Some(ProtocolObject::from_ref(&*dialog)));
    window.center();
    let answer = NSApplication::sharedApplication(mtm).runModalForWindow(&window);
    window.orderOut(None);
    window.setDelegate(None);
    let controls = dialog.ivars().controls.borrow_mut().take()?;
    if answer != NSModalResponseOK {
        return None;
    }
    controls.remember();
    controls.settings()
}

fn rect(x: f64, y: f64, w: f64, h: f64) -> NSRect {
    NSRect::new(NSPoint::new(x, y), NSSize::new(w, h))
}
