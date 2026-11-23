//! The macOS 27 window tab bar's track and selected-tab backing, rebuilt from
//! the layers AppKit puts in them (read off a live `NSTabBar`).
//!
//! On 27 the track is no glass: a 6 pt backdrop blur, the content background
//! fill at 85 %, and a vibrant colour matrix lifting it by 0.1. The selected
//! tab's glass sits on a matrix that lowers it by 0.1 (light mode mirrors
//! both). AppKit's own `NSTabBarTrackView` / `NSTabBarTrackInversionView`
//! can't be borrowed for this: outside an `NSTabBar` they stall the main
//! thread for about a second whenever their window comes forward.

use std::cell::OnceCell;
use std::sync::LazyLock;

use objc2::rc::{Allocated, Retained};
use objc2::runtime::{AnyClass, AnyObject};
use objc2::{ClassType, MainThreadOnly, Message, msg_send};
use objc2_app_kit::{NSAppearanceCustomization, NSAppearanceNameAqua, NSAppearanceNameDarkAqua, NSView};
use objc2_foundation::{
    MainThreadMarker, NSArray, NSNumber, NSProcessInfo, NSRect, NSString, NSValue, ns_string,
};
use objc2_quartz_core::{CALayer, CATransaction, kCACornerCurveContinuous};

use crate::bridge::appkit::{Container, rects_equal};

const BLUR: f64 = 6.;
const FILL_OPACITY: f32 = 0.85;
const DARK_FILL: f64 = 0.1176;
const DARK_LIFT: f32 = 0.1;
const LIGHT_LIFT: f32 = -0.09;

/// The 27 recipe applies: macOS 27 or later, with the private layer classes.
pub(crate) fn wanted() -> bool {
    static WANTED: LazyLock<bool> = LazyLock::new(|| {
        NSProcessInfo::processInfo().operatingSystemVersion().majorVersion >= 27
            && AnyClass::get(c"CABackdropLayer").is_some()
            && AnyClass::get(c"CAFilter").is_some()
    });
    *WANTED
}

fn is_dark(view: &NSView) -> bool {
    thread_local! {
        static NAMES: OnceCell<Retained<NSArray<NSString>>> = const { OnceCell::new() };
    }
    NAMES.with(|names| {
        let names = names.get_or_init(|| unsafe {
            NSArray::from_slice(&[NSAppearanceNameAqua, NSAppearanceNameDarkAqua])
        });
        view.effectiveAppearance()
            .bestMatchFromAppearancesWithNames(names)
            .is_some_and(|name| &*name == unsafe { NSAppearanceNameDarkAqua })
    })
}

fn filter(kind: &NSString) -> Option<Retained<AnyObject>> {
    let class = AnyClass::get(c"CAFilter")?;
    unsafe { msg_send![class, filterWithType: kind] }
}

fn set(object: &impl Message, key: &NSString, value: &impl Message) {
    unsafe { msg_send![object, setValue: value, forKey: key] }
}

/// A `vibrantColorMatrix` that adds `offset` to each colour channel.
fn shift(offset: f32) -> Option<Retained<AnyObject>> {
    let filter = filter(ns_string!("vibrantColorMatrix"))?;
    let matrix: [f32; 20] = [
        1., 0., 0., 0., offset, 0., 1., 0., 0., offset, 0., 0., 1., 0., offset, 0., 0., 0., 1., 0.,
    ];
    let value: Retained<NSValue> = unsafe {
        msg_send![
            NSValue::class(),
            valueWithBytes: matrix.as_ptr().cast::<std::ffi::c_void>(),
            objCType: c"{CAColorMatrix=ffffffffffffffffffff}".as_ptr()
        ]
    };
    set(&*filter, ns_string!("inputColorMatrix"), &*value);
    Some(filter)
}

/// Sets `layer`'s background to an opaque grey (through KVC: no CoreGraphics types needed).
fn set_grey(layer: &CALayer, white: f64) {
    let color = objc2_app_kit::NSColor::colorWithWhite_alpha(white, 1.);
    let cg: *mut AnyObject = unsafe { msg_send![&*color, CGColor] };
    unsafe { msg_send![layer, setValue: cg, forKey: ns_string!("backgroundColor")] }
}

fn without_animation(body: impl FnOnce()) {
    CATransaction::begin();
    CATransaction::setDisableActions(true);
    body();
    CATransaction::commit();
}

/// A view of plain layers, sized and refreshed from `paint`.
fn layer_view(mtm: MainThreadMarker) -> Retained<NSView> {
    let view = NSView::initWithFrame(NSView::alloc(mtm), NSRect::ZERO);
    view.setWantsLayer(true);
    view
}

/// Names the backing's look so `refresh` rebuilds filters only on a change
/// (`CAFilter` ignores writes once committed).
fn look_name(dark: bool) -> &'static NSString {
    if dark { ns_string!("dark") } else { ns_string!("light") }
}

/// The track: blur, fill and lift layers in a first subview, then `content`.
pub(crate) fn new_track(mtm: MainThreadMarker, content: &NSView) -> Retained<NSView> {
    let view: Retained<NSView> = Container::new(mtm, NSRect::ZERO, false).into_super();
    let layers = layer_view(mtm);
    if let Some(root) = layers.layer() {
        root.setMasksToBounds(true);
        root.setCornerCurve(unsafe { kCACornerCurveContinuous });
        let blur: Option<Retained<CALayer>> = AnyClass::get(c"CABackdropLayer").and_then(|class| unsafe {
            let allocated: Allocated<AnyObject> = msg_send![class, alloc];
            let object: Option<Retained<AnyObject>> = msg_send![allocated, init];
            object.map(|object| Retained::cast_unchecked(object))
        });
        if let (Some(blur), Some(gaussian)) = (blur, filter(ns_string!("gaussianBlur"))) {
            set(&*gaussian, ns_string!("inputRadius"), &*NSNumber::new_f64(BLUR));
            set(&*gaussian, ns_string!("inputNormalizeEdges"), &*NSNumber::new_bool(true));
            set(&*gaussian, ns_string!("inputDither"), &*NSNumber::new_bool(true));
            unsafe { blur.setFilters(Some(&NSArray::from_retained_slice(&[gaussian]))) };
            root.addSublayer(&blur);
        }
        let material = CALayer::new();
        material.setOpacity(FILL_OPACITY);
        material.addSublayer(&CALayer::new());
        root.addSublayer(&material);
        root.addSublayer(&CALayer::new());
    }
    view.addSubview(&layers);
    view.addSubview(content);
    view
}

/// Sizes the track's layers to `frame` and matches them to the appearance.
pub(crate) fn refresh_track(view: &NSView, frame: NSRect) {
    let Some(layers) = view.subviews().firstObject() else { return };
    let Some(root) = layers.layer() else { return };
    let dark = is_dark(view);
    let frame_changed = !rects_equal(layers.frame(), frame);
    let look_changed = root.name().as_deref() != Some(look_name(dark));
    if !frame_changed && !look_changed {
        return;
    }
    without_animation(|| {
        let sublayers = unsafe { root.sublayers() }.map(|layers| layers.to_vec()).unwrap_or_default();
        if frame_changed {
            layers.setFrame(frame);
            root.setCornerRadius(frame.size.height / 2.);
            for layer in &sublayers {
                layer.setFrame(frame);
                for inner in unsafe { layer.sublayers() }.map(|l| l.to_vec()).unwrap_or_default() {
                    inner.setFrame(frame);
                }
            }
        }
        if !look_changed {
            return;
        }
        root.setName(Some(look_name(dark)));
        let [.., material, lift] = sublayers.as_slice() else { return };
        if let Some(fill) = unsafe { material.sublayers() }.and_then(|l| l.firstObject()) {
            set_grey(&fill, if dark { DARK_FILL } else { 1. });
        }
        set_grey(lift, 0.);
        let filters = shift(if dark { DARK_LIFT } else { LIGHT_LIFT })
            .map(|filter| NSArray::from_retained_slice(&[filter]));
        unsafe { lift.setFilters(filters.as_deref()) };
    });
}

/// The selected tab: a lowering layer in a first subview, then `glass`.
pub(crate) fn new_selection(mtm: MainThreadMarker, glass: &NSView) -> Retained<NSView> {
    let view: Retained<NSView> = Container::new(mtm, NSRect::ZERO, false).into_super();
    let layers = layer_view(mtm);
    if let Some(root) = layers.layer() {
        root.setCornerCurve(unsafe { kCACornerCurveContinuous });
    }
    view.addSubview(&layers);
    view.addSubview(glass);
    view
}

/// Sizes the selection's backing to `frame` with `radius` corners.
pub(crate) fn refresh_selection(view: &NSView, frame: NSRect, radius: f64) {
    let Some(layers) = view.subviews().firstObject() else { return };
    let Some(root) = layers.layer() else { return };
    let dark = is_dark(view);
    let frame_changed = !rects_equal(layers.frame(), frame);
    let radius_changed = (root.cornerRadius() - radius).abs() > 0.01;
    let look_changed = root.name().as_deref() != Some(look_name(dark));
    if !frame_changed && !radius_changed && !look_changed {
        return;
    }
    without_animation(|| {
        if frame_changed {
            layers.setFrame(frame);
        }
        if radius_changed {
            root.setCornerRadius(radius);
        }
        if !look_changed {
            return;
        }
        root.setName(Some(look_name(dark)));
        set_grey(&root, 0.);
        let filters = shift(if dark { -DARK_LIFT } else { -LIGHT_LIFT })
            .map(|filter| NSArray::from_retained_slice(&[filter]));
        unsafe { root.setFilters(filters.as_deref()) };
    });
}
