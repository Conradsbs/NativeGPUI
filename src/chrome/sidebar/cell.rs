use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::sync::OnceLock;

use gpui::{Pixels, SharedString};
use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject, Bool, NSObjectProtocol};
use objc2::{AnyThread, ClassType, DefinedClass, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{
    NSAttributedStringNSStringDrawing, NSBezierPath, NSBitmapFormat, NSBundleImageExtension,
    NSButton, NSButtonCell, NSCellImagePosition, NSColor, NSEvent, NSFont, NSFontAttributeName,
    NSFontTextStyleBody, NSGraphicsContext, NSImage, NSImageAlignment, NSImageScaling,
    NSImageSymbolConfiguration, NSImageSymbolScale, NSImageView, NSLineBreakMode, NSLineCapStyle,
    NSOutlineView, NSTableCellView, NSTextAlignment, NSTextField, NSTrackingArea,
    NSTrackingAreaOptions, NSUserInterfaceItemIdentification, NSView, NSWindingRule, NSWorkspace,
};
use objc2_foundation::{
    MainThreadMarker, NSAttributedString, NSBundle, NSDictionary, NSNumber, NSPoint,
    NSProcessInfo, NSRect, NSSize, NSString, ns_string,
};
use objc2_quartz_core::{CABasicAnimation, CAMediaTiming};

use super::model::Node;
use super::{BADGE_GAP, CORE_TYPES_BUNDLE, Shared, SidebarIcon, SidebarRowSize};

const PROGRESS_SIZE: f64 = 15.0;

struct ProgressIvars {
    value: Cell<Option<f64>>,
    spinning: Cell<bool>,
}

define_class!(
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[name = "NGSidebarProgressView"]
    #[ivars = ProgressIvars]
    struct SidebarProgressView;

    impl SidebarProgressView {
        #[unsafe(method(fittingSize))]
        fn fitting_size(&self) -> NSSize {
            NSSize::new(PROGRESS_SIZE, PROGRESS_SIZE)
        }

        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _dirty: NSRect) {
            let Some(value) = self.ivars().value.get() else {
                return;
            };
            let b = self.bounds();
            let side = b.size.width.min(b.size.height);
            let center = NSPoint::new(b.origin.x + b.size.width * 0.5, b.origin.y + b.size.height * 0.5);
            let radius = (side * 0.5 - 1.5).max(2.0);
            let accent = NSColor::controlAccentColor();
            if value < 0.0 {
                let track = NSBezierPath::bezierPathWithOvalInRect(NSRect::new(
                    NSPoint::new(center.x - radius, center.y - radius),
                    NSSize::new(radius * 2.0, radius * 2.0),
                ));
                track.setLineWidth(1.5);
                NSColor::tertiaryLabelColor().setStroke();
                track.stroke();

                let arc = NSBezierPath::bezierPath();
                arc.setLineWidth(1.75);
                arc.setLineCapStyle(NSLineCapStyle::Round);
                arc.appendBezierPathWithArcWithCenter_radius_startAngle_endAngle_clockwise(
                    center, radius, 90.0, -25.0, true,
                );
                accent.setStroke();
                arc.stroke();
            } else {
                let frac = value.clamp(0.04, 1.0);
                let ring = NSBezierPath::bezierPathWithOvalInRect(NSRect::new(
                    NSPoint::new(center.x - radius, center.y - radius),
                    NSSize::new(radius * 2.0, radius * 2.0),
                ));
                ring.setLineWidth(1.25);
                accent.colorWithAlphaComponent(0.35).setStroke();
                ring.stroke();

                let inner_r = (radius - 1.5).max(1.5);
                let pie = NSBezierPath::bezierPath();
                pie.moveToPoint(center);
                pie.appendBezierPathWithArcWithCenter_radius_startAngle_endAngle_clockwise(
                    center,
                    inner_r,
                    90.0,
                    90.0 - frac * 360.0,
                    true,
                );
                pie.closePath();
                accent.setFill();
                pie.fill();
            }
        }
    }
);

impl SidebarProgressView {
    fn new(mtm: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(ProgressIvars {
            value: Cell::new(None),
            spinning: Cell::new(false),
        });
        let view: Retained<Self> = unsafe {
            msg_send![
                super(this),
                initWithFrame: NSRect::new(NSPoint::ZERO, NSSize::new(PROGRESS_SIZE, PROGRESS_SIZE))
            ]
        };
        view.setWantsLayer(true);
        view.setHidden(true);
        view
    }

    fn sync_spin(&self, want_spin: bool) {
        let Some(layer) = self.layer() else {
            return;
        };
        let key = ns_string!("ngSidebarUploadSpin");
        if want_spin {
            let b = self.bounds();
            let f = self.frame();
            layer.setAnchorPoint(NSPoint::new(0.5, 0.5));
            layer.setPosition(NSPoint::new(
                f.origin.x + b.size.width * 0.5,
                f.origin.y + b.size.height * 0.5,
            ));
            if !self.ivars().spinning.get() {
                let anim =
                    CABasicAnimation::animationWithKeyPath(Some(ns_string!("transform.rotation.z")));
                let from = NSNumber::new_f64(0.0);
                let to = NSNumber::new_f64(-std::f64::consts::TAU);
                unsafe {
                    anim.setFromValue(Some(&from));
                    anim.setToValue(Some(&to));
                }
                anim.setDuration(1.0);
                anim.setRepeatCount(f32::INFINITY);
                layer.addAnimation_forKey(&anim, Some(key));
                self.ivars().spinning.set(true);
            }
        } else if self.ivars().spinning.replace(false) {
            layer.removeAnimationForKey(key);
        }
    }

    fn set_progress(&self, progress: Option<f64>) {
        let prev = self.ivars().value.replace(progress);
        match progress {
            Some(p) => {
                self.setHidden(false);
                self.sync_spin(p < 0.0);
                if prev != Some(p) {
                    self.setNeedsDisplay(true);
                }
            }
            None => {
                self.sync_spin(false);
                self.setHidden(true);
            }
        }
    }
}

pub(super) struct CellIvars {
    group: bool,
    pub(super) badge: Retained<NSTextField>,
    progress: Retained<SidebarProgressView>,
    eject: Retained<EjectButton>,
    tint: RefCell<Option<Retained<NSColor>>>,
    muted: Cell<bool>,
}

impl CellIvars {
    fn trailing(&self) -> Option<&NSView> {
        let progress: &NSView = &self.progress;
        let eject: &NSView = &self.eject;
        let badge: &NSView = &self.badge;
        [progress, eject, badge]
            .into_iter()
            .find(|view| !view.isHidden())
    }
}

define_class!(
    #[unsafe(super(NSTableCellView))]
    #[thread_kind = MainThreadOnly]
    #[name = "NGSidebarCell"]
    #[ivars = CellIvars]
    pub(super) struct SidebarCell;

    impl SidebarCell {
        #[unsafe(method(layout))]
        fn layout(&self) {
            let _: () = unsafe { msg_send![super(self), layout] };

            // AppKit restyles a group row's label on display, so this reapplies after every layout.
            if self.ivars().group {
                if let Some(title) = unsafe { self.textField() } {
                    let frame = title.frame();
                    title.setFrameOrigin(NSPoint::new(
                        frame.origin.x,
                        frame.origin.y - GROUP_BASELINE_DROP,
                    ));
                    title.setTextColor(Some(&NSColor::tertiaryLabelColor()));
                }
            }

            let Some(trailing) = self.ivars().trailing() else {
                return;
            };
            let bounds = self.bounds();
            let size = trailing.fittingSize();
            let (x, reserved) = if !self.ivars().progress.isHidden() || self.ivars().eject.isHidden() {
                (bounds.size.width - size.width, size.width + BADGE_GAP)
            } else {
                // Finder's title yields the eject's slot and one point more, at 2x only.
                let reserved = match self.window() {
                    Some(window) if window.backingScaleFactor() == 2. => EJECT_SLOT + 1.,
                    _ => EJECT_SLOT,
                };
                let inset = ((EJECT_SLOT - size.width) / 2.).floor();
                (bounds.size.width - reserved + inset, reserved)
            };
            trailing.setFrame(NSRect::new(
                NSPoint::new(x, ((bounds.size.height - size.height) / 2.).round()),
                size,
            ));
            if !self.ivars().progress.isHidden() {
                let want_spin = self.ivars().progress.ivars().value.get().is_some_and(|p| p < 0.0);
                self.ivars().progress.sync_spin(want_spin);
            }

            if let Some(title) = unsafe { self.textField() } {
                let frame = title.frame();
                let width = bounds.size.width - reserved - frame.origin.x;
                title.setFrame(NSRect::new(
                    frame.origin,
                    NSSize::new(width.max(0.), frame.size.height),
                ));
            }
        }
    }
);

#[derive(Default)]
struct EjectIvars {
    rest: RefCell<Option<Retained<NSColor>>>,
    pressed: Cell<bool>,
}

define_class!(
    #[unsafe(super(NSButtonCell))]
    #[thread_kind = MainThreadOnly]
    #[name = "NGSidebarEjectCell"]
    struct EjectCell;

    impl EjectCell {
        #[unsafe(method(highlight:withFrame:inView:))]
        fn highlight(&self, lit: bool, frame: NSRect, view: &NSView) {
            let _: () =
                unsafe { msg_send![super(self), highlight: lit, withFrame: frame, inView: view] };
            // Finder's press ends at the first drag out; dragging back in does not restore it.
            if let (false, Some(eject)) = (lit, view.downcast_ref::<EjectButton>()) {
                eject.press(false);
            }
        }
    }
);

define_class!(
    #[unsafe(super(NSButton))]
    #[thread_kind = MainThreadOnly]
    #[name = "NGSidebarEjectButton"]
    #[ivars = EjectIvars]
    struct EjectButton;

    impl EjectButton {
        #[unsafe(method(cellClass))]
        fn cell_class() -> &'static AnyClass {
            EjectCell::class()
        }

        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, event: &NSEvent) {
            self.press(true);
            let _: () = unsafe { msg_send![super(self), mouseDown: event] };
            self.press(false);
        }

        #[unsafe(method(mouseEntered:))]
        fn mouse_entered(&self, _event: &NSEvent) {
            self.retint();
        }

        #[unsafe(method(mouseExited:))]
        fn mouse_exited(&self, _event: &NSEvent) {
            self.retint();
        }
    }
);

impl EjectButton {
    fn new(mtm: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(EjectIvars::default());
        let eject: Retained<Self> = unsafe { msg_send![super(this), init] };
        eject.setBordered(false);
        eject.setImagePosition(NSCellImagePosition::ImageOnly);
        let symbol = || {
            NSImage::imageWithSystemSymbolName_accessibilityDescription(
                ns_string!("eject.fill"),
                Some(ns_string!("Eject")),
            )?
            .imageWithSymbolConfiguration(
                &NSImageSymbolConfiguration::configurationWithTextStyle_scale(
                    unsafe { NSFontTextStyleBody },
                    NSImageSymbolScale::Small,
                ),
            )
        };
        let glyph = crate::glyphs::glyph("eject.fill", 11., 0., None);
        if let Some(glyph) = &glyph {
            glyph.setAccessibilityDescription(Some(ns_string!("Eject")));
        }
        eject.setImage(glyph.or_else(symbol).as_deref());
        let area = unsafe {
            NSTrackingArea::initWithRect_options_owner_userInfo(
                NSTrackingArea::alloc(),
                NSRect::ZERO,
                NSTrackingAreaOptions::InVisibleRect
                    | NSTrackingAreaOptions::MouseEnteredAndExited
                    | NSTrackingAreaOptions::ActiveInKeyWindow,
                Some(eject.as_ref()),
                None,
            )
        };
        eject.addTrackingArea(&area);
        eject
    }

    fn rest(&self, ink: Retained<NSColor>) {
        *self.ivars().rest.borrow_mut() = Some(ink);
        self.retint();
    }

    fn press(&self, pressed: bool) {
        self.ivars().pressed.set(pressed);
        self.retint();
    }

    fn retint(&self) {
        let hovered = self.window().is_some_and(|window| {
            window.isKeyWindow()
                && self.mouse_inRect(
                    self.convertPoint_fromView(window.mouseLocationOutsideOfEventStream(), None),
                    self.bounds(),
                )
        });
        let ink = if self.ivars().pressed.get() {
            Some(NSColor::labelColor())
        } else if hovered {
            Some(NSColor::secondaryLabelColor())
        } else {
            self.ivars().rest.borrow().clone()
        };
        self.setContentTintColor(ink.as_deref());
    }
}

const EJECT_SLOT: f64 = 18.0;
const TAG_DOT_DIAMETER: f64 = 12.5;
const TAG_DOT_LINE: f64 = 1.0;
const TAG_DOTS_OVERLAP: f64 = 4.5;
const GROUP_BASELINE_DROP: f64 = 2.0;
const INACTIVE_LABEL_ALPHA: f64 = 0.47;

fn label(mtm: MainThreadMarker) -> Retained<NSTextField> {
    let field = NSTextField::labelWithString(ns_string!(""), mtm);
    field.setUsesSingleLineMode(true);
    field.setLineBreakMode(NSLineBreakMode::ByTruncatingTail);
    field
}

fn srgb((r, g, b): (u8, u8, u8)) -> Retained<NSColor> {
    NSColor::colorWithSRGBRed_green_blue_alpha(
        r as f64 / 255.,
        g as f64 / 255.,
        b as f64 / 255.,
        1.,
    )
}

fn make_cell(
    mtm: MainThreadMarker,
    identifier: &NSString,
    group: bool,
    with_icon: bool,
    target: &AnyObject,
) -> Retained<SidebarCell> {
    let badge = label(mtm);
    badge.setAlignment(NSTextAlignment::Right);
    badge.setFont(Some(&NSFont::systemFontOfSize(
        NSFont::smallSystemFontSize(),
    )));
    badge.setTextColor(Some(&NSColor::secondaryLabelColor()));
    badge.setHidden(true);

    let progress = SidebarProgressView::new(mtm);

    let eject = EjectButton::new(mtm);
    eject.setHidden(true);
    unsafe {
        eject.setTarget(Some(target));
        eject.setAction(Some(sel!(ngSidebarEject:)));
    }

    let this = SidebarCell::alloc(mtm).set_ivars(CellIvars {
        group,
        badge,
        progress,
        eject,
        tint: RefCell::new(None),
        muted: Cell::new(false),
    });
    let cell: Retained<SidebarCell> = unsafe { msg_send![super(this), init] };
    cell.setIdentifier(Some(identifier));

    let title = label(mtm);
    cell.addSubview(&title);
    unsafe { cell.setTextField(Some(&title)) };

    if with_icon {
        let icon = NSImageView::new(mtm);
        icon.setImageScaling(NSImageScaling::ScaleProportionallyDown);
        icon.setImageAlignment(NSImageAlignment::AlignCenter);
        cell.addSubview(&icon);
        unsafe { cell.setImageView(Some(&icon)) };
    }

    cell.addSubview(&cell.ivars().badge);
    cell.addSubview(&cell.ivars().progress);
    cell.addSubview(&cell.ivars().eject);
    cell
}

type Dots = HashMap<(Option<(u8, u8, u8)>, bool), Retained<NSImage>>;

type Templates = HashMap<(SharedString, u32), Retained<NSImage>>;

fn core_types_template(name: &SharedString, points: f64) -> Option<Retained<NSImage>> {
    thread_local! {
        static TEMPLATES: RefCell<Templates> = RefCell::new(HashMap::new());
    }
    let key = (name.clone(), points as u32);
    if let Some(hit) = TEMPLATES.with_borrow(|cache| cache.get(&key).cloned()) {
        return Some(hit);
    }
    let built = build_core_types_template(name, points)?;
    TEMPLATES.with_borrow_mut(|cache| cache.insert(key, built.clone()));
    Some(built)
}

fn nearest_rep_points(available: impl IntoIterator<Item = f64>, wanted: f64) -> Option<f64> {
    available.into_iter().min_by(|a, b| {
        (a - wanted)
            .abs()
            .total_cmp(&(b - wanted).abs())
            .then(b.total_cmp(a))
    })
}

const PRIVATE_SYMBOLS: &str =
    "/System/Library/PrivateFrameworks/SFSymbols.framework/Resources/CoreGlyphsPrivate.bundle";

/// A symbol from the public catalog, else from the private one.
/// Caches hits on the main thread and never caches misses, so transient lookup
/// failures can never leave a row permanently iconless.
pub fn system_symbol(name: &str) -> Option<Retained<NSImage>> {
    let on_main = MainThreadMarker::new().is_some();
    thread_local! {
        static SYMBOLS: RefCell<HashMap<String, Retained<NSImage>>> = RefCell::new(HashMap::new());
    }
    if on_main {
        if let Some(hit) = SYMBOLS.with_borrow(|cache| cache.get(name).cloned()) {
            return Some(hit);
        }
    }
    let ns_name = NSString::from_str(name);
    let image = NSImage::imageWithSystemSymbolName_accessibilityDescription(&ns_name, None)
        .or_else(|| {
            let catalog = NSBundle::bundleWithPath(ns_string!(PRIVATE_SYMBOLS))?;
            NSImage::imageWithSymbolName_bundle_variableValue(&ns_name, Some(&catalog), 1.)
        })?;
    if on_main {
        SYMBOLS.with_borrow_mut(|cache| {
            if cache.len() >= 512 {
                cache.clear();
            }
            cache.insert(name.to_owned(), image.clone());
        });
    }
    Some(image)
}

pub fn system_template(resource: &str, points: Pixels) -> Option<Retained<NSImage>> {
    let image = build_core_types_template(resource, points.to_f64())?;
    image.setSize(NSSize::new(points.to_f64(), points.to_f64()));
    Some(image)
}

/// The drawing nearest `points`, at its own size: Finder draws its 18pt art in a 17pt row.
fn build_core_types_template(name: &str, points: f64) -> Option<Retained<NSImage>> {
    let bundle = NSBundle::bundleWithPath(ns_string!(CORE_TYPES_BUNDLE))?;
    let source = bundle.imageForResource(&NSString::from_str(name))?;
    let reps = source.representations();
    let chosen = nearest_rep_points(reps.iter().map(|rep| rep.size().width), points)?;
    let image = NSImage::initWithSize(NSImage::alloc(), NSSize::new(chosen, chosen));
    // The finest rep of one point size only: the bundle's 1x drawing at 18pt is sheared.
    if let Some(finest) = reps
        .iter()
        .filter(|rep| rep.size().width == chosen)
        .max_by_key(|rep| rep.pixelsWide())
    {
        image.addRepresentation(&finest);
    }
    image.setTemplate(true);
    Some(image)
}

fn ring_path(at: NSRect) -> Retained<NSBezierPath> {
    let ring = NSBezierPath::bezierPathWithOvalInRect(NSRect::new(
        NSPoint::new(
            at.origin.x + TAG_DOT_LINE / 2.,
            at.origin.y + TAG_DOT_LINE / 2.,
        ),
        NSSize::new(at.size.width - TAG_DOT_LINE, at.size.height - TAG_DOT_LINE),
    ));
    ring.setLineWidth(TAG_DOT_LINE);
    ring
}

fn tag_dot_image(icon: &SidebarIcon) -> Option<Retained<NSImage>> {
    let color = match icon {
        SidebarIcon::Dot(color) => *color,
        SidebarIcon::Dots => None,
        _ => return None,
    };
    let pair = matches!(icon, SidebarIcon::Dots);
    thread_local! {
        static DOTS: RefCell<Dots> = RefCell::new(HashMap::new());
    }
    if let Some(hit) = DOTS.with_borrow(|cache| cache.get(&(color, pair)).cloned()) {
        return Some(hit);
    }
    let draw = block2::RcBlock::new(move |rect: NSRect| -> Bool {
        let disc = NSRect::new(rect.origin, NSSize::new(TAG_DOT_DIAMETER, TAG_DOT_DIAMETER));
        match color {
            Some(rgb) => {
                srgb(rgb).setFill();
                NSBezierPath::bezierPathWithOvalInRect(disc).fill();
            }
            None => {
                NSColor::blackColor().setStroke();
                if pair {
                    let behind = NSRect::new(
                        NSPoint::new(disc.origin.x + TAG_DOTS_OVERLAP, disc.origin.y),
                        disc.size,
                    );
                    let clip = NSBezierPath::bezierPathWithRect(rect);
                    clip.appendBezierPathWithOvalInRect(disc);
                    clip.setWindingRule(NSWindingRule::EvenOdd);
                    NSGraphicsContext::saveGraphicsState_class();
                    clip.addClip();
                    ring_path(behind).stroke();
                    NSGraphicsContext::restoreGraphicsState_class();
                }
                ring_path(disc).stroke();
            }
        }
        Bool::YES
    });
    let width = TAG_DOT_DIAMETER + if pair { TAG_DOTS_OVERLAP } else { 0. };
    let image = NSImage::imageWithSize_flipped_drawingHandler(
        NSSize::new(width, TAG_DOT_DIAMETER),
        false,
        &draw,
    );
    image.setTemplate(color.is_none());
    DOTS.with_borrow_mut(|cache| cache.insert((color, pair), image.clone()));
    Some(image)
}

fn label_fades_itself() -> bool {
    static SELF_FADE: OnceLock<bool> = OnceLock::new();
    *SELF_FADE.get_or_init(|| {
        NSProcessInfo::processInfo()
            .operatingSystemVersion()
            .majorVersion
            < 27
    })
}

fn tint_cell(cell: &SidebarCell, selected: bool, key: bool) {
    let ivars = cell.ivars();
    // A label colour on a vibrant image view draws far darker than the same colour as text.
    let (icon_ink, eject_ink) = if key {
        (
            Some(NSColor::systemGrayColor()),
            NSColor::tertiaryLabelColor(),
        )
    } else {
        (None, NSColor::quaternaryLabelColor())
    };
    if let Some(icon) = unsafe { cell.imageView() } {
        icon.setContentTintColor(icon_ink.filter(|_| ivars.muted.get()).as_deref());
    }
    ivars.eject.rest(eject_ink);
    let Some(title) = (unsafe { cell.textField() }) else {
        return;
    };
    let fade = label_fades_itself() && !key && !ivars.group;
    let tint = selected.then(|| ivars.tint.borrow().clone()).flatten();
    let colour = match tint {
        Some(tag) => tag,
        // An explicit colour loses the accent AppKit substitutes on a selected row.
        None if fade && selected => NSColor::controlAccentColor(),
        None => NSColor::labelColor(),
    };
    let colour = if fade {
        colour.colorWithAlphaComponent(INACTIVE_LABEL_ALPHA)
    } else {
        colour
    };
    title.setTextColor(Some(&colour));
}

pub(super) fn tint_rows(outline: &NSOutlineView) {
    let key = key_window(outline);
    for row in 0..outline.numberOfRows() {
        let Some(view) = outline.viewAtColumn_row_makeIfNecessary(0, row, false) else {
            continue;
        };
        if view.isKindOfClass(SidebarCell::class()) {
            let cell = unsafe { Retained::cast_unchecked::<SidebarCell>(view) };
            tint_cell(&cell, outline.isRowSelected(row), key);
        }
    }
}

fn key_window(view: &NSOutlineView) -> bool {
    view.window().is_some_and(|window| window.isKeyWindow())
}

fn emoji_image(text: &SharedString, points: f64) -> Option<Retained<NSImage>> {
    thread_local! {
        static EMOJIS: RefCell<HashMap<(SharedString, u32), Retained<NSImage>>> =
            RefCell::new(HashMap::new());
    }
    let key = (text.clone(), points as u32);
    if let Some(hit) = EMOJIS.with_borrow(|cache| cache.get(&key).cloned()) {
        return Some(hit);
    }
    let label = text.clone();
    let draw = block2::RcBlock::new(move |rect: NSRect| -> Bool {
        let font = NSFont::systemFontOfSize((points * 0.82).max(10.));
        let font_obj: &AnyObject = font.as_ref();
        let attrs = NSDictionary::from_slices(&[unsafe { NSFontAttributeName }], &[font_obj]);
        let attr = unsafe {
            NSAttributedString::initWithString_attributes(
                NSAttributedString::alloc(),
                &NSString::from_str(&label),
                Some(&attrs),
            )
        };
        let glyph = attr.size();
        let x = rect.origin.x + (rect.size.width - glyph.width) / 2.;
        let y = rect.origin.y + (rect.size.height - glyph.height) / 2.;
        attr.drawAtPoint(NSPoint::new(x, y));
        Bool::YES
    });
    let image = NSImage::imageWithSize_flipped_drawingHandler(
        NSSize::new(points, points),
        false,
        &draw,
    );
    image.setTemplate(false);
    EMOJIS.with_borrow_mut(|cache| {
        if cache.len() >= 128 {
            cache.clear();
        }
        cache.insert(key, image.clone());
    });
    Some(image)
}

fn is_monochrome_pixmap(rgba: &[u8]) -> bool {
    let mut saw_pixel = false;
    for px in rgba.chunks_exact(4) {
        let a = px[3];
        if a < 16 {
            continue;
        }
        saw_pixel = true;
        // Un-premultiply roughly to check chroma saturation.
        let r = ((px[0] as u32) * 255 / a as u32).min(255);
        let g = ((px[1] as u32) * 255 / a as u32).min(255);
        let b = ((px[2] as u32) * 255 / a as u32).min(255);
        let spread = r.max(g).max(b) - r.min(g).min(b);
        if spread > 20 {
            return false;
        }
    }
    saw_pixel
}

fn rasterize_svg(source: &str, points: f64, force_template: bool) -> Option<Retained<NSImage>> {
    let trimmed = source.trim();
    if trimmed.is_empty() {
        return None;
    }
    let mut hasher = DefaultHasher::new();
    trimmed.hash(&mut hasher);
    let key = (hasher.finish(), (points * 2.).round() as u32, force_template);
    thread_local! {
        static SVGS: RefCell<HashMap<(u64, u32, bool), Retained<NSImage>>> =
            RefCell::new(HashMap::new());
    }
    if let Some(hit) = SVGS.with_borrow(|cache| cache.get(&key).cloned()) {
        return Some(hit);
    }

    let owned;
    let bytes: &[u8] = if trimmed.starts_with('/') && !trimmed.starts_with('<') {
        owned = std::fs::read(trimmed).ok()?;
        &owned
    } else {
        trimmed.as_bytes()
    };

    let built = (|| {
        let opts = resvg::usvg::Options::default();
        let tree = resvg::usvg::Tree::from_data(bytes, &opts).ok()?;
        let tree_size = tree.size();
        let (tw, th) = (tree_size.width(), tree_size.height());
        if tw <= 0. || th <= 0. {
            return None;
        }
        let side = (points * 2.).round().clamp(16., 256.) as u32;
        let mut pixmap = resvg::tiny_skia::Pixmap::new(side, side)?;
        let fit = (side as f32 / tw).min(side as f32 / th);
        let tx = (side as f32 - tw * fit) / 2.;
        let ty = (side as f32 - th * fit) / 2.;
        let transform = resvg::tiny_skia::Transform::from_scale(fit, fit).post_translate(tx, ty);
        resvg::render(&tree, transform, &mut pixmap.as_mut());

        let template = force_template || is_monochrome_pixmap(pixmap.data());
        let side_usize = side as usize;
        let rep = crate::system::tokens::bitmap(side_usize, side_usize, NSBitmapFormat::empty())?;
        let dst = rep.bitmapData();
        if dst.is_null() {
            return None;
        }
        let out = unsafe { std::slice::from_raw_parts_mut(dst, side_usize * side_usize * 4) };
        let src = pixmap.data();
        if template {
            for (to, from) in out.chunks_exact_mut(4).zip(src.chunks_exact(4)) {
                to.copy_from_slice(&[0, 0, 0, from[3]]);
            }
        } else {
            out.copy_from_slice(src);
        }
        let size = NSSize::new(points, points);
        rep.setSize(size);
        let image = NSImage::initWithSize(NSImage::alloc(), size);
        image.addRepresentation(&rep);
        image.setTemplate(template);
        Some(image)
    })();

    if let Some(ref image) = built {
        SVGS.with_borrow_mut(|cache| {
            if cache.len() >= 128 {
                cache.clear();
            }
            cache.insert(key, image.clone());
        });
    }
    built
}

/// Rasterises inline SVG markup or a `.svg` file path into a Retina `NSImage`.
pub fn svg_image(svg: &str, points: Pixels, force_template: bool) -> Option<Retained<NSImage>> {
    rasterize_svg(svg, points.to_f64(), force_template)
}

/// Renders an emoji string into a Retina `NSImage` sized to `points`.
pub fn emoji_preview(text: &str, points: Pixels) -> Option<Retained<NSImage>> {
    emoji_image(&SharedString::from(text.to_owned()), points.to_f64())
}

fn file_icon_image(path: &SharedString, points: f64) -> Option<Retained<NSImage>> {
    thread_local! {
        static FILE_ICONS: RefCell<HashMap<(SharedString, u32), Retained<NSImage>>> =
            RefCell::new(HashMap::new());
    }
    let key = (path.clone(), points as u32);
    if let Some(hit) = FILE_ICONS.with_borrow(|cache| cache.get(&key).cloned()) {
        return Some(hit);
    }
    let icon = NSWorkspace::sharedWorkspace().iconForFile(&NSString::from_str(path));
    let copy: Retained<NSImage> = unsafe { msg_send![&*icon, copy] };
    copy.setSize(NSSize::new(points, points));
    copy.setTemplate(false);
    FILE_ICONS.with_borrow_mut(|cache| {
        if cache.len() >= 128 {
            cache.clear();
        }
        cache.insert(key, copy.clone());
    });
    Some(copy)
}

fn icon_image(icon: &SidebarIcon, points: f64) -> Option<Retained<NSImage>> {
    let named: &[&SharedString] = match icon {
        SidebarIcon::Symbol(name)
        | SidebarIcon::TintedSymbol(name, _)
        | SidebarIcon::SymbolOrResource(name, _)
        | SidebarIcon::TintedSymbolOrResource(name, _, _) => &[name],
        SidebarIcon::SymbolOrFallback(name, fallback)
        | SidebarIcon::TintedSymbolOrFallback(name, fallback, _) => &[name, fallback],
        _ => &[],
    };
    // The glyph fills the row's icon square, as the symbol's drawing does.
    let glyph = named
        .iter()
        .find_map(|name| crate::glyphs::glyph(name, points / 1.3, 0., None));
    if glyph.is_some() {
        return glyph;
    }
    match icon {
        SidebarIcon::Symbol(name) | SidebarIcon::TintedSymbol(name, _) => system_symbol(name),
        SidebarIcon::SymbolOrFallback(name, fallback)
        | SidebarIcon::TintedSymbolOrFallback(name, fallback, _) => {
            system_symbol(name).or_else(|| system_symbol(fallback))
        }
        SidebarIcon::SymbolOrResource(name, resource)
        | SidebarIcon::TintedSymbolOrResource(name, resource, _) => {
            system_symbol(name).or_else(|| core_types_template(resource, points))
        }
        SidebarIcon::SystemResource(name) => core_types_template(name, points),
        SidebarIcon::Dot(_) | SidebarIcon::Dots => tag_dot_image(icon),
        SidebarIcon::Svg(svg) => rasterize_svg(svg, points, false),
        SidebarIcon::TintedSvg(svg, _) => rasterize_svg(svg, points, true),
        SidebarIcon::Emoji(text) => emoji_image(text, points),
        SidebarIcon::FileIcon(path) => file_icon_image(path, points),
    }
}

fn configure_cell(cell: &SidebarCell, node: &Node, icon_points: f64) {
    if let Some(title) = unsafe { cell.textField() } {
        let wanted = NSString::from_str(&node.title);
        if title.stringValue() != wanted {
            title.setStringValue(&wanted);
        }
    }

    *cell.ivars().tint.borrow_mut() = match node.icon {
        Some(SidebarIcon::Dot(Some(rgb))) => Some(srgb(rgb)),
        _ => None,
    };
    let tinted = matches!(
        node.icon,
        Some(
            SidebarIcon::TintedSymbol(..)
                | SidebarIcon::TintedSymbolOrFallback(..)
                | SidebarIcon::TintedSymbolOrResource(..)
                | SidebarIcon::TintedSvg(..)
                | SidebarIcon::Emoji(..)
                | SidebarIcon::FileIcon(..)
        )
    );
    cell.ivars().muted.set(node.muted && !tinted);

    if let Some(view) = unsafe { cell.imageView() } {
        let image = node
            .icon
            .as_ref()
            .and_then(|icon| icon_image(icon, icon_points).or_else(|| system_symbol("folder")));
        view.setImage(image.as_deref());
    }

    let badge = &cell.ivars().badge;
    match node.badge {
        Some(count) => {
            let text = NSString::from_str(&count.to_string());
            if badge.stringValue() != text {
                badge.setStringValue(&text);
            }
            badge.setHidden(false);
        }
        None => badge.setHidden(true),
    }
    cell.ivars().progress.set_progress(node.progress);
    cell.ivars().eject.setHidden(!node.eject || node.progress.is_some());

    cell.setNeedsLayout(true);
}

pub(super) fn row_view(
    shared: &Shared,
    outline: &NSOutlineView,
    item: &AnyObject,
    target: &AnyObject,
) -> Option<Retained<NSView>> {
    let model = shared.model.borrow();
    let node = model.node(Shared::key_of_item(item))?;

    // One identifier per row shape: a recycled cell keeps its subviews and `group`.
    let icon = !node.group && node.icon.is_some();
    let identifier = if node.group {
        ns_string!("NGSidebarGroupRow")
    } else if icon {
        ns_string!("NGSidebarIconRow")
    } else {
        ns_string!("NGSidebarPlainRow")
    };
    let cell = match unsafe { outline.makeViewWithIdentifier_owner(identifier, Some(outline)) } {
        Some(view) => unsafe { Retained::cast_unchecked::<SidebarCell>(view) },
        None => make_cell(outline.mtm(), identifier, node.group, icon, target),
    };
    configure_cell(
        &cell,
        node,
        SidebarRowSize::icon_points(outline.effectiveRowSizeStyle()),
    );
    let row = unsafe { outline.rowForItem(Some(item)) };
    tint_cell(&cell, outline.isRowSelected(row), key_window(outline));
    Some(Retained::into_super(Retained::into_super(cell)))
}

#[cfg(test)]
mod tests {
    use objc2_app_kit::NSTableViewRowSizeStyle;
    use objc2_foundation::NSSize;

    use super::*;
    use crate::chrome::sidebar::SidebarRowSize;

    const AIRDROP_REP_POINTS: [f64; 8] = [16., 16., 18., 18., 24., 24., 32., 32.];

    #[test]
    fn a_medium_icon_box_resolves_to_the_three_arc_airdrop_rep() {
        assert_eq!(
            nearest_rep_points(
                AIRDROP_REP_POINTS,
                SidebarRowSize::icon_points(NSTableViewRowSizeStyle::Medium)
            ),
            Some(18.)
        );
        assert_eq!(
            nearest_rep_points(
                AIRDROP_REP_POINTS,
                SidebarRowSize::icon_points(NSTableViewRowSizeStyle::Small)
            ),
            Some(16.)
        );
        assert_eq!(nearest_rep_points(AIRDROP_REP_POINTS, 30.), Some(32.));
        assert_eq!(nearest_rep_points([], 19.), None);
    }

    #[test]
    fn the_core_types_bundle_yields_a_template_at_its_drawings_size() {
        let image = build_core_types_template("SidebarAirDrop", 17.)
            .expect("CoreTypes.bundle is world-readable and ships SidebarAirDrop");
        assert!(image.isTemplate());
        assert_eq!(image.size(), NSSize::new(18., 18.));
        let reps: Vec<(f64, isize)> = image
            .representations()
            .iter()
            .map(|rep| (rep.size().width, rep.pixelsWide()))
            .collect();
        assert_eq!(reps, vec![(18., 36)], "one point size, at its finest");
        let sized = super::system_template("SidebarAirDrop", gpui::px(17.)).expect("the same art");
        assert_eq!(sized.size(), NSSize::new(17., 17.));
        assert!(build_core_types_template("SidebarNoSuchThing", 17.).is_none());
    }

    #[test]
    fn finders_own_glyphs_load_as_symbols_by_name() {
        for name in ["airdrop", "appstore", "music"] {
            assert!(system_symbol(name).is_some(), "{name}");
        }
        assert!(system_symbol("not.a.real.sf.symbol").is_none());
    }

    #[test]
    fn svg_sidebar_icons_rasterize_monochrome_as_template_and_color_as_full_color() {
        let mono = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><circle cx="12" cy="12" r="8" fill="#000000"/></svg>"##;
        let mono_img = icon_image(&SidebarIcon::Svg(mono.into()), 18.).expect("mono svg");
        assert!(mono_img.isTemplate());

        let color = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><circle cx="12" cy="12" r="8" fill="#ff3b30"/></svg>"##;
        let color_img = icon_image(&SidebarIcon::Svg(color.into()), 18.).expect("color svg");
        assert!(!color_img.isTemplate());

        let tinted_img = icon_image(
            &SidebarIcon::TintedSvg(color.into(), crate::system::tokens::SystemColor::SystemBlue),
            18.,
        )
        .expect("tinted svg");
        assert!(tinted_img.isTemplate());
    }

    #[test]
    fn a_symbol_no_catalog_has_falls_back_to_its_art() {
        let icon = |symbol: &str| {
            SidebarIcon::SymbolOrResource(symbol.to_owned().into(), "SidebarMusicFolder".into())
        };
        let art = icon_image(&icon("not.a.real.sf.symbol"), 17.).expect("the art, not no icon");
        assert_eq!(art.size(), NSSize::new(18., 18.));
        let symbol = icon_image(&icon("music"), 17.).expect("the symbol");
        assert_ne!(symbol.size(), art.size());
    }
}
