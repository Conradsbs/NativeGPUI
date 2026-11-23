//! LiquidKit-style reactive physics (`LiquidButton` / `LiquidResponsive` / `LiquidMotion`)
//! attached directly to macOS 26/27's native `NSToolbarPlatterView` glass pills.
//!
//! At rest every toolbar button, merged pill (`[AirDrop Eject]`, `[Share Tag …]`),
//! `< | >` nav pill, View switcher, and Search button is 100% native AppKit Finder
//! glass. On hover, press, and hold-and-pull, each platter's `NSGlassEffectView`
//! drifts, swells, stretches, tracks pointer light, melts into neighboring pills
//! through `NSGlassContainerView`, and wobbles home like jelly — with zero extra
//! views, zero SwiftUI, and 0.0% CPU at idle.

use std::cell::{Cell, RefCell};
use std::f64::consts::PI;
use std::ffi::CStr;
use std::ptr::{self, NonNull};
use std::time::{Duration, Instant};

use block2::RcBlock;
use objc2::rc::{Retained, Weak};
use objc2::runtime::{AnyClass, AnyObject, Bool};
use objc2::{AnyThread, ClassType, DefinedClass, MainThreadOnly, Message, define_class, msg_send, sel};
use objc2_app_kit::{
    NSAppearanceCustomization, NSAppearanceNameAqua, NSAppearanceNameDarkAqua,
    NSAutoresizingMaskOptions, NSColor, NSControl, NSEvent, NSEventMask, NSEventModifierFlags,
    NSEventType, NSGlassEffectView, NSPopUpButton, NSResponder, NSScreen, NSSearchField,
    NSSegmentedControl, NSTextView, NSTrackingArea, NSTrackingAreaOptions, NSView, NSWorkspace,
    NSWindow,
};
use objc2_foundation::{
    MainThreadMarker, NSArray, NSNumber, NSObject, NSObjectProtocol, NSPoint, NSRect, NSRunLoop,
    NSRunLoopCommonModes, NSSize, NSString, ns_string,
};
use objc2_quartz_core::{
    CADisplayLink, CAGradientLayer, CALayer, CATransaction, CATransform3D,
    kCACornerCurveContinuous, kCAGradientLayerRadial,
};

// ---------------------------------------------------------------------------
// LiquidKit physics constants (exact match to Liquid.swift / liquid.js)
// ---------------------------------------------------------------------------

const STEP: f64 = 1.0 / 240.0;
const EPS_PX: f64 = 2e-3;
const EPS_FINE: f64 = 2e-5;
const MINIMUM_PRESS: Duration = Duration::from_millis(85);
const WOBBLE_WINDOW: Duration = Duration::from_millis(900);
const LOWER_DELAY: Duration = Duration::from_millis(700);
const ARMED_INSET: f64 = 8.0;
const PULL_RANGE: f64 = 52.0;

const GLOW_ALPHA_DARK: f64 = 0.41;
const GLOW_ALPHA_LIGHT: f64 = 0.46;

#[derive(Copy, Clone, Debug)]
struct Feel {
    k: f64,
    c: f64,
}

impl Feel {
    const fn spring(response: f64, damping: f64) -> Self {
        let w = 2.0 * PI / response;
        Feel {
            k: w * w,
            c: 2.0 * damping * w,
        }
    }
}

const HOVER: Feel = Feel::spring(0.30, 0.72);
const SETTLE: Feel = Feel::spring(0.50, 0.45);
const LIGHT: Feel = Feel::spring(0.12, 1.00);
const PRESS_IN: Feel = Feel::spring(0.22, 0.75);
const PRESS_OUT: Feel = Feel::spring(0.32, 0.62);
const FOLLOW: Feel = Feel::spring(0.16, 0.90);
const SNAP_BACK: Feel = Feel::spring(0.45, 0.60);
const WOBBLE: Feel = Feel::spring(0.36, 0.38);
const PULL: Feel = Feel::spring(0.40, 0.85);

const HOME_RESPONSE: f64 = 0.45;
const HOME_DAMPING: f64 = 0.60;

#[derive(Copy, Clone, Debug)]
struct Spring {
    x: f64,
    v: f64,
    to: f64,
    feel: Feel,
    eps: f64,
}

impl Spring {
    const fn new(x: f64, feel: Feel, eps: f64) -> Self {
        Self {
            x,
            v: 0.0,
            to: x,
            feel,
            eps,
        }
    }

    fn set(&mut self, to: f64, feel: Feel, instant: bool) {
        self.feel = feel;
        self.to = to;
        if instant {
            self.x = to;
            self.v = 0.0;
        }
    }

    fn jump(&mut self, x: f64) {
        self.x = x;
        self.to = x;
        self.v = 0.0;
    }

    fn step(&mut self, dt: f64) -> bool {
        if self.x == self.to && self.v == 0.0 {
            return false;
        }
        let Feel { k, c } = self.feel;
        let mut left = dt;
        while left > 1e-6 {
            let h = left.min(STEP);
            self.v += (-k * (self.x - self.to) - c * self.v) * h;
            self.x += self.v * h;
            left -= STEP;
        }
        if (self.x - self.to).abs() < self.eps && self.v.abs() < self.eps * 10.0 {
            self.x = self.to;
            self.v = 0.0;
            return false;
        }
        true
    }
}

fn step_glow(cur: &mut f64, target: f64, dt: f64) -> bool {
    let diff = target - *cur;
    if diff.abs() < 1e-3 {
        *cur = target;
        return false;
    }
    let duration = if target >= 1.0 {
        0.10
    } else if target > 0.0 {
        0.25
    } else {
        0.35
    };
    let tau = duration / 3.0;
    let alpha = 1.0 - (-dt / tau).exp();
    *cur += diff * alpha;
    if (target - *cur).abs() < 1e-3 {
        *cur = target;
        return false;
    }
    true
}

fn reach(h: f64) -> f64 {
    (h * 0.055).min(2.0)
}

fn hover_lift(w: f64, h: f64) -> f64 {
    1.0 + (3.2 / w.max(h).max(1.0)).min(0.055)
}

fn press_lift(w: f64, h: f64) -> f64 {
    1.0 + (8.0 / w.max(h).max(1.0)).min(0.18)
}

fn travel(h: f64) -> f64 {
    h * 0.85
}

fn neighbor_pull(me: NSRect, other: NSRect, drag: (f64, f64), range: f64) -> (f64, f64) {
    let drag_d = drag.0.hypot(drag.1);
    if drag_d < 0.5 || range <= 0.0 || me.size.width <= 0.0 || me.size.height <= 0.0 {
        return (0.0, 0.0);
    }
    let moved_mid_x = other.origin.x + other.size.width * 0.5 + drag.0;
    let moved_mid_y = other.origin.y + other.size.height * 0.5 + drag.1;
    let me_mid_x = me.origin.x + me.size.width * 0.5;
    let me_mid_y = me.origin.y + me.size.height * 0.5;
    let gap_x = ((moved_mid_x - me_mid_x).abs() - (other.size.width + me.size.width) * 0.5).max(0.0);
    let gap_y =
        ((moved_mid_y - me_mid_y).abs() - (other.size.height + me.size.height) * 0.5).max(0.0);
    let t = (1.0 - gap_x.hypot(gap_y) / range).max(0.0);
    if t <= 0.0 {
        return (0.0, 0.0);
    }
    let vx = moved_mid_x - me_mid_x;
    let vy = moved_mid_y - me_mid_y;
    let len = vx.hypot(vy).max(1.0);
    let travel_k = (drag_d / 16.0).min(1.0);
    let amount = t * t * travel_k * (len / (me.size.width * 0.5)).min(1.0) * 3.0;
    (vx / len * amount, vy / len * amount)
}

fn rubber_band(tx: f64, ty: f64, range: f64) -> (f64, f64) {
    let d = tx.hypot(ty);
    if d < 0.01 || range <= 0.0 {
        return (0.0, 0.0);
    }
    let f = (1.0 - 1.0 / (d * 0.55 / range + 1.0)) * range;
    (tx / d * f, ty / d * f)
}

fn unband(ox: f64, oy: f64, range: f64) -> (f64, f64) {
    let f = ox.hypot(oy);
    if f < 0.01 || range <= 0.0 {
        return (0.0, 0.0);
    }
    let d = (1.0 / (1.0 - (f / range).min(0.95)) - 1.0) * range / 0.55;
    (ox / f * d, oy / f * d)
}

fn remaining(after: f64, response: f64, damping: f64) -> f64 {
    let w = 2.0 * PI / response;
    let wd = w * (1.0 - damping * damping).max(1e-6).sqrt();
    (-damping * w * after).exp() * ((wd * after).cos() + damping * w / wd * (wd * after).sin())
}

fn give(distance: f64, range: f64, w: f64, h: f64) -> f64 {
    if range <= 0.0 || w <= 0.0 || h <= 0.0 {
        return 0.0;
    }
    let x = distance / (2.2 * range);
    0.55 * w.min(h) * (1.0 - (-x * x).exp())
}

fn strain_of(points: f64, vx: f64, vy: f64, w: f64, h: f64) -> (f64, f64) {
    let d = vx.hypot(vy);
    if d < 1e-6 || points <= 0.0 || w <= 0.0 || h <= 0.0 {
        return (0.0, 0.0);
    }
    let ux = vx / d;
    let uy = vy / d;
    (
        (1.0 + points * ux * ux / w).ln(),
        (1.0 + points * uy * uy / h).ln(),
    )
}

fn stretch_of(xx: f64, yy: f64, w: f64, h: f64) -> (f64, f64) {
    if (xx == 0.0 && yy == 0.0) || w <= 0.0 || h <= 0.0 {
        return (1.0, 1.0);
    }
    let x = xx.exp();
    let y = yy.exp();
    (
        x * (1.0 - 0.5 * h / w * (y - 1.0)).max(0.7),
        y * (1.0 - 0.5 * w / h * (x - 1.0)).max(0.7),
    )
}

fn blur_radius(lift: f64, rest: f64, swell: f64, h: f64) -> f64 {
    if swell <= rest + 1e-4 {
        return 0.0;
    }
    let progress = ((lift - rest) / (swell - rest)).clamp(0.0, 1.0);
    (h * 0.024).min(0.85) * (PI * progress).sin()
}

fn direction_in(pt: NSPoint, w: f64, h: f64) -> (f64, f64) {
    if w <= 0.0 || h <= 0.0 {
        return (0.0, 0.0);
    }
    (
        (pt.x / w * 2.0 - 1.0).clamp(-1.0, 1.0),
        (pt.y / h * 2.0 - 1.0).clamp(-1.0, 1.0),
    )
}

fn rect_close(a: NSRect, b: NSRect) -> bool {
    (a.origin.x - b.origin.x).abs() < 0.5
        && (a.origin.y - b.origin.y).abs() < 0.5
        && (a.size.width - b.size.width).abs() < 0.5
        && (a.size.height - b.size.height).abs() < 0.5
}

/// Builds `content.layer.sublayerTransform` so every `NSToolbarItemViewer` inside
/// `glass.contentView()` scales by `(sx, sy)` and stays dead-centered inside `(gw, gh)`
/// in both X and Y.
///
/// On macOS 26/27, `NSToolbarPlatterView` keeps its `NSToolbarItemViewer` subviews pinned
/// vertically to `NSToolbarView`'s bottom (`viewer.y = -platter.origin.y`), so moving the
/// platter by `oy` shifts the raw viewer center inside `content` to `(rw/2, gh/2 - oy)`.
/// Setting `sublayerTransform` on `content.layer` (which AppKit never resets on display)
/// maps `(rw/2, gh/2 - oy)` back to `(gw/2, gh/2)` with 0.0px drift in every direction.
fn content_sublayer_transform(
    rw: f64,
    gw: f64,
    gh: f64,
    sx: f64,
    sy: f64,
    oy: f64,
    ax: f64,
    ay: f64,
) -> CATransform3D {
    let src_cx = rw * 0.5;
    let src_cy = gh * 0.5 - oy;
    CATransform3D {
        m11: sx,
        m12: 0.0,
        m13: 0.0,
        m14: 0.0,
        m21: 0.0,
        m22: sy,
        m23: 0.0,
        m24: 0.0,
        m31: 0.0,
        m32: 0.0,
        m33: 1.0,
        m34: 0.0,
        m41: (gw * 0.5 - ax) - sx * (src_cx - ax),
        m42: (gh * 0.5 - ay) - sy * (src_cy - ay),
        m43: 0.0,
        m44: 1.0,
    }
}

const IDENTITY_TRANSFORM: CATransform3D = CATransform3D {
    m11: 1.0,
    m12: 0.0,
    m13: 0.0,
    m14: 0.0,
    m21: 0.0,
    m22: 1.0,
    m23: 0.0,
    m24: 0.0,
    m31: 0.0,
    m32: 0.0,
    m33: 1.0,
    m34: 0.0,
    m41: 0.0,
    m42: 0.0,
    m43: 0.0,
    m44: 1.0,
};

// ---------------------------------------------------------------------------
// Shared display-link driver: ZERO timers and 0.0% CPU at idle
// ---------------------------------------------------------------------------

struct DriverIvars {
    active: RefCell<Vec<Weak<AnyObject>>>,
    link: RefCell<Option<Retained<CADisplayLink>>>,
    last: Cell<Option<Instant>>,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "NGLiquidDriver"]
    #[ivars = DriverIvars]
    struct LiquidDriver;

    unsafe impl NSObjectProtocol for LiquidDriver {}

    impl LiquidDriver {
        #[unsafe(method(tick:))]
        fn tick(&self, _link: &CADisplayLink) {
            let now = Instant::now();
            let dt = self
                .ivars()
                .last
                .replace(Some(now))
                .map_or(1.0 / 120.0, |prev| {
                    now.saturating_duration_since(prev)
                        .as_secs_f64()
                        .clamp(1.0 / 240.0, 0.05)
                });
            let list: Vec<Retained<AnyObject>> = self
                .ivars()
                .active
                .borrow_mut()
                .drain(..)
                .filter_map(|weak| weak.load())
                .collect();
            let mut keep = Vec::with_capacity(list.len());
            for obj in list {
                let moving: Bool = unsafe { msg_send![&*obj, ngLiquidTick: dt] };
                if moving.as_bool() {
                    keep.push(Weak::new(&*obj));
                }
            }
            let mut active = self.ivars().active.borrow_mut();
            for newly in active.drain(..) {
                let Some(obj) = newly.load() else {
                    continue;
                };
                if !keep
                    .iter()
                    .any(|w| w.load().is_some_and(|k| ptr::eq(&*k, &*obj)))
                {
                    keep.push(newly);
                }
            }
            *active = keep;
            if active.is_empty() {
                self.ivars().last.set(None);
                if let Some(link) = &*self.ivars().link.borrow() {
                    link.setPaused(true);
                }
            }
        }
    }
);

impl LiquidDriver {
    fn shared(mtm: MainThreadMarker) -> Retained<Self> {
        thread_local! {
            static DRIVER: RefCell<Option<Retained<LiquidDriver>>> = const { RefCell::new(None) };
        }
        DRIVER.with(|slot| {
            slot.borrow_mut()
                .get_or_insert_with(|| {
                    let this = Self::alloc(mtm).set_ivars(DriverIvars {
                        active: RefCell::new(Vec::new()),
                        link: RefCell::new(None),
                        last: Cell::new(None),
                    });
                    let driver: Retained<Self> = unsafe { msg_send![super(this), init] };
                    if let Some(screen) = NSScreen::mainScreen(mtm) {
                        let link = unsafe {
                            screen.displayLinkWithTarget_selector(&driver, sel!(tick:))
                        };
                        link.setPaused(true);
                        unsafe {
                            link.addToRunLoop_forMode(
                                &NSRunLoop::mainRunLoop(),
                                NSRunLoopCommonModes,
                            );
                        }
                        *driver.ivars().link.borrow_mut() = Some(link);
                    }
                    driver
                })
                .clone()
        })
    }

    fn wake(mtm: MainThreadMarker, target: &AnyObject) {
        let driver = Self::shared(mtm);
        let mut active = driver.ivars().active.borrow_mut();
        let already = active
            .iter()
            .any(|weak| weak.load().is_some_and(|obj| ptr::eq(&*obj, target)));
        if !already {
            active.push(Weak::new(target));
        }
        if let Some(link) = &*driver.ivars().link.borrow() {
            if link.isPaused() {
                driver.ivars().last.set(None);
                link.setPaused(false);
            }
        };
    }
}

// ---------------------------------------------------------------------------
// AppKit / CoreAnimation helpers
// ---------------------------------------------------------------------------

fn reduce_motion() -> bool {
    NSWorkspace::sharedWorkspace().accessibilityDisplayShouldReduceMotion()
}

fn is_dark(view: &NSView) -> bool {
    thread_local! {
        static NAMES: RefCell<Option<Retained<NSArray<NSString>>>> = const { RefCell::new(None) };
    }
    NAMES.with(|cell| {
        let mut borrow = cell.borrow_mut();
        let names = borrow.get_or_insert_with(|| unsafe {
            NSArray::from_slice(&[NSAppearanceNameAqua, NSAppearanceNameDarkAqua])
        });
        view.effectiveAppearance()
            .bestMatchFromAppearancesWithNames(names)
            .is_some_and(|name| &*name == unsafe { NSAppearanceNameDarkAqua })
    })
}

fn without_animation(f: impl FnOnce()) {
    CATransaction::begin();
    CATransaction::setDisableActions(true);
    f();
    CATransaction::commit();
}

fn set_gradient_colors(layer: &CAGradientLayer, colors: &[Retained<NSColor>]) {
    #[repr(C)]
    struct CGColor {
        _priv: [u8; 0],
    }
    unsafe impl objc2::encode::RefEncode for CGColor {
        const ENCODING_REF: objc2::encode::Encoding =
            objc2::encode::Encoding::Pointer(&objc2::encode::Encoding::Struct("CGColor", &[]));
    }
    let ptrs: Vec<*const AnyObject> = colors
        .iter()
        .map(|c| {
            let cg: *const CGColor = unsafe { msg_send![&**c, CGColor] };
            cg.cast::<AnyObject>()
        })
        .collect();
    let array: Retained<AnyObject> = unsafe {
        msg_send![
            NSArray::<AnyObject>::class(),
            arrayWithObjects: ptrs.as_ptr(),
            count: ptrs.len()
        ]
    };
    unsafe { msg_send![layer, setColors: &*array] }
}

fn gaussian_blur_filter(radius: f64) -> Option<Retained<AnyObject>> {
    let cls = AnyClass::get(c"CAFilter")?;
    let filter: Option<Retained<AnyObject>> =
        unsafe { msg_send![cls, filterWithType: ns_string!("gaussianBlur")] };
    let filter = filter?;
    let val = NSNumber::new_f64(radius);
    unsafe {
        let _: () = msg_send![&*filter, setValue: &*val, forKey: ns_string!("inputRadius")];
    }
    Some(filter)
}

fn make_glow_layers() -> (Retained<CALayer>, Retained<CAGradientLayer>) {
    let clip = CALayer::new();
    clip.setMasksToBounds(true);
    clip.setZPosition(50.0);
    clip.setHidden(true);
    unsafe { clip.setCornerCurve(kCACornerCurveContinuous) };

    let glow = CAGradientLayer::new();
    unsafe { glow.setType(kCAGradientLayerRadial) };
    glow.setStartPoint(NSPoint::new(0.5, 0.5));
    glow.setEndPoint(NSPoint::new(1.0, 1.0));
    set_gradient_colors(
        &glow,
        &[
            NSColor::colorWithWhite_alpha(1.0, 1.0),
            NSColor::colorWithWhite_alpha(1.0, 0.35),
            NSColor::colorWithWhite_alpha(1.0, 0.0),
        ],
    );
    let locs = NSArray::from_retained_slice(&[
        NSNumber::new_f64(0.0),
        NSNumber::new_f64(0.48),
        NSNumber::new_f64(1.0),
    ]);
    glow.setLocations(Some(&locs));
    glow.setOpacity(0.0);
    clip.addSublayer(&glow);
    (clip, glow)
}

// ---------------------------------------------------------------------------
// Per-platter spring state
// ---------------------------------------------------------------------------

struct PlatterTrack {
    key: usize,
    glass: Weak<NSGlassEffectView>,
    platter: Weak<NSView>,
    /// Resting frame of `NSToolbarPlatterView` inside its parent view.
    rest_frame: NSRect,
    rest_radius: f64,
    /// Last frame we wrote to `platter`, used to detect AppKit toolbar relayouts.
    applied_frame: NSRect,
    glow_clip: Retained<CALayer>,
    glow_layer: Retained<CAGradientLayer>,
    nx: Spring,
    ny: Spring,
    hover: Spring,
    lift: Spring,
    dx: Spring,
    dy: Spring,
    px: Spring,
    py: Spring,
    sx: Spring,
    sy: Spring,
    lx: Spring,
    ly: Spring,
    glow: f64,
    glow_target: f64,
    hovering: bool,
    lit: bool,
    pressed: bool,
    allow_pull: bool,
    on_top: bool,
    blurred: bool,
    press_start: Option<Instant>,
    press_release_at: Option<Instant>,
    lower_at: Option<Instant>,
    down_origin: NSPoint,
    carry: (f64, f64),
    released: Option<(Instant, (f64, f64))>,
}

impl PlatterTrack {
    fn new(glass: &NSGlassEffectView, platter: &NSView) -> Self {
        let rest_frame = platter.frame();
        let rest_radius = glass.cornerRadius();
        let (glow_clip, glow_layer) = make_glow_layers();
        if let Some(layer) = glass.layer() {
            layer.addSublayer(&glow_clip);
        }
        Self {
            key: ptr::from_ref(glass) as usize,
            glass: Weak::new(glass),
            platter: Weak::new(platter),
            rest_frame,
            rest_radius,
            applied_frame: rest_frame,
            glow_clip,
            glow_layer,
            nx: Spring::new(0.0, HOVER, EPS_PX),
            ny: Spring::new(0.0, HOVER, EPS_PX),
            hover: Spring::new(1.0, HOVER, EPS_FINE),
            lift: Spring::new(1.0, PRESS_IN, EPS_FINE),
            dx: Spring::new(0.0, FOLLOW, EPS_PX),
            dy: Spring::new(0.0, FOLLOW, EPS_PX),
            px: Spring::new(0.0, PULL, EPS_PX),
            py: Spring::new(0.0, PULL, EPS_PX),
            sx: Spring::new(0.0, FOLLOW, EPS_FINE),
            sy: Spring::new(0.0, FOLLOW, EPS_FINE),
            lx: Spring::new(rest_frame.size.width * 0.5, LIGHT, EPS_PX),
            ly: Spring::new(rest_frame.size.height * 0.5, LIGHT, EPS_PX),
            glow: 0.0,
            glow_target: 0.0,
            hovering: false,
            lit: false,
            pressed: false,
            allow_pull: true,
            on_top: false,
            blurred: false,
            press_start: None,
            press_release_at: None,
            lower_at: None,
            down_origin: NSPoint::ZERO,
            carry: (0.0, 0.0),
            released: None,
        }
    }

    fn sync_rest_frame(&mut self) {
        let Some(platter) = self.platter.load() else {
            return;
        };
        let cur = platter.frame();
        if rect_close(cur, self.applied_frame) || rect_close(cur, self.rest_frame) {
            return;
        }
        self.rest_frame = cur;
        self.applied_frame = cur;
        self.rest_radius = cur.size.width.min(cur.size.height) * 0.5;
    }

    fn wobbling(&self) -> bool {
        self.released
            .is_some_and(|(at, _)| at.elapsed() < WOBBLE_WINDOW)
    }

    fn is_at_rest(&self) -> bool {
        !self.hovering
            && !self.pressed
            && self.press_release_at.is_none()
            && self.lower_at.is_none()
            && !self.on_top
            && self.glow <= 0.002
            && self.nx.x == 0.0
            && self.ny.x == 0.0
            && self.dx.x == 0.0
            && self.dy.x == 0.0
            && self.px.x == 0.0
            && self.py.x == 0.0
            && self.sx.x == 0.0
            && self.sy.x == 0.0
            && self.hover.x == 1.0
            && self.lift.x == 1.0
    }

    /// Pointer coordinates in the platter's fixed resting frame (zero feedback loop).
    fn local_point(&mut self, win_pt: NSPoint) -> Option<(NSPoint, f64, f64)> {
        self.sync_rest_frame();
        let platter = self.platter.load()?;
        let parent = unsafe { platter.superview() }?;
        let parent_pt = parent.convertPoint_fromView(win_pt, None);
        let (w, h) = (self.rest_frame.size.width, self.rest_frame.size.height);
        if w <= 1.0 || h <= 1.0 {
            return None;
        }
        let mut pt = NSPoint::new(
            parent_pt.x - self.rest_frame.origin.x,
            parent_pt.y - self.rest_frame.origin.y,
        );
        if let Some(glass) = self.glass.load() {
            if parent.isFlipped() != glass.isFlipped() {
                pt.y = h - pt.y;
            }
        }
        Some((pt, w, h))
    }

    fn contains_rest_point(&mut self, win_pt: NSPoint) -> bool {
        let Some((pt, w, h)) = self.local_point(win_pt) else {
            return false;
        };
        pt.x >= 0.0 && pt.x <= w && pt.y >= 0.0 && pt.y <= h
    }

    fn hover_move(&mut self, win_pt: NSPoint, instant: bool) {
        let Some((pt, w, h)) = self.local_point(win_pt) else {
            return;
        };
        if self.pressed {
            return;
        }
        self.hovering = true;
        if self.lit {
            self.lx.set(pt.x, LIGHT, instant);
            self.ly.set(pt.y, LIGHT, instant);
        } else {
            self.lx.jump(pt.x);
            self.ly.jump(pt.y);
            self.lit = true;
        }
        self.glow_target = 0.52;
        if !instant {
            let (dx, dy) = direction_in(pt, w, h);
            let r = reach(h);
            self.nx.set(dx * r, HOVER, false);
            self.ny.set(dy * r, HOVER, false);
            self.hover.set(hover_lift(w, h), HOVER, false);
            let sr = r * 1.8;
            let (sxx, syy) = strain_of((dx * sr).hypot(dy * sr), dx * sr, dy * sr, w, h);
            let strain_feel = if self.wobbling() { WOBBLE } else { HOVER };
            self.sx.set(sxx, strain_feel, false);
            self.sy.set(syy, strain_feel, false);
        }
    }

    fn hover_exit(&mut self, instant: bool) {
        if self.pressed || !self.hovering {
            return;
        }
        self.hovering = false;
        self.lit = false;
        self.glow_target = 0.0;
        let strain_feel = if self.wobbling() { WOBBLE } else { SETTLE };
        self.nx.set(0.0, SETTLE, instant);
        self.ny.set(0.0, SETTLE, instant);
        self.hover.set(1.0, SETTLE, instant);
        self.sx.set(0.0, strain_feel, instant);
        self.sy.set(0.0, strain_feel, instant);
    }

    fn begin_press(&mut self, win_pt: NSPoint, allow_pull: bool, instant: bool) {
        let Some((pt, w, h)) = self.local_point(win_pt) else {
            return;
        };
        let range = travel(h);
        self.pressed = true;
        self.allow_pull = allow_pull;
        self.press_start = Some(Instant::now());
        self.press_release_at = None;
        self.lower_at = None;
        self.down_origin = pt;
        self.carry = if allow_pull {
            if let Some((at, (ox, oy))) = self.released {
                let left = remaining(at.elapsed().as_secs_f64(), HOME_RESPONSE, HOME_DAMPING);
                unband(ox * left, oy * left, range)
            } else {
                (0.0, 0.0)
            }
        } else {
            (0.0, 0.0)
        };
        if self.lit {
            self.lx.set(pt.x, LIGHT, instant);
            self.ly.set(pt.y, LIGHT, instant);
        } else {
            self.lx.jump(pt.x);
            self.ly.jump(pt.y);
            self.lit = true;
        }
        self.glow_target = 1.0;
        self.lift.set(press_lift(w, h), PRESS_IN, instant);
    }

    fn drag(&mut self, win_pt: NSPoint, instant: bool) {
        if !self.pressed {
            return;
        }
        let Some((pt, w, h)) = self.local_point(win_pt) else {
            return;
        };
        let armed = pt.x >= -ARMED_INSET
            && pt.x <= w + ARMED_INSET
            && pt.y >= -ARMED_INSET
            && pt.y <= h + ARMED_INSET;
        self.glow_target = if armed { 1.0 } else { 0.45 };
        self.lx.set(pt.x, LIGHT, instant);
        self.ly.set(pt.y, LIGHT, instant);
        if !instant && self.allow_pull {
            let range = travel(h);
            let pull_x = (pt.x - self.down_origin.x) + self.carry.0;
            let pull_y = (pt.y - self.down_origin.y) + self.carry.1;
            let (ox, oy) = rubber_band(pull_x, pull_y, range);
            self.dx.set(ox, FOLLOW, false);
            self.dy.set(oy, FOLLOW, false);
            if ox.hypot(oy) > 2.0 {
                self.on_top = true;
                self.lower_at = None;
            }
            let g = give(pull_x.hypot(pull_y), range, w, h);
            let (sxx, syy) = strain_of(g, pull_x, pull_y, w, h);
            self.sx.set(sxx, FOLLOW, false);
            self.sy.set(syy, FOLLOW, false);
        }
    }

    fn end_press(&mut self, win_pt: Option<NSPoint>, instant: bool) {
        if !self.pressed {
            return;
        }
        self.pressed = false;
        self.released = Some((Instant::now(), (self.dx.x, self.dy.x)));
        self.dx.set(0.0, SNAP_BACK, instant);
        self.dy.set(0.0, SNAP_BACK, instant);

        let inside_pt = if self.allow_pull {
            win_pt.and_then(|wp| {
                let (pt, w, h) = self.local_point(wp)?;
                (pt.x >= 0.0 && pt.x <= w && pt.y >= 0.0 && pt.y <= h).then_some((pt, w, h))
            })
        } else {
            None
        };
        if let Some((pt, w, h)) = inside_pt {
            self.hovering = true;
            self.glow_target = 0.52;
            let (dx, dy) = direction_in(pt, w, h);
            let r = reach(h) * 1.8;
            let (sxx, syy) = if instant {
                (0.0, 0.0)
            } else {
                strain_of((dx * r).hypot(dy * r), dx * r, dy * r, w, h)
            };
            self.sx.set(sxx, WOBBLE, instant);
            self.sy.set(syy, WOBBLE, instant);
        } else {
            self.hovering = false;
            self.lit = false;
            self.glow_target = 0.0;
            self.nx.set(0.0, SETTLE, instant);
            self.ny.set(0.0, SETTLE, instant);
            self.hover.set(1.0, SETTLE, instant);
            self.sx.set(0.0, WOBBLE, instant);
            self.sy.set(0.0, WOBBLE, instant);
        }

        let elapsed = self
            .press_start
            .map_or(MINIMUM_PRESS, |start| start.elapsed());
        if !instant && elapsed < MINIMUM_PRESS {
            self.press_release_at = Some(Instant::now() + (MINIMUM_PRESS - elapsed));
        } else {
            self.press_release_at = None;
            self.lift.set(1.0, PRESS_OUT, instant);
        }
        if self.on_top {
            if instant {
                self.on_top = false;
                self.lower_at = None;
            } else {
                self.lower_at = Some(Instant::now() + LOWER_DELAY);
            }
        }
    }

    fn set_neighbor_pull(&mut self, tx: f64, ty: f64, feel: Feel, instant: bool) {
        self.px.set(tx, feel, instant);
        self.py.set(ty, feel, instant);
    }

    fn step(&mut self, dt: f64, instant: bool) -> bool {
        let now = Instant::now();
        if let Some(release_at) = self.press_release_at {
            if now >= release_at {
                self.press_release_at = None;
                self.lift.set(1.0, PRESS_OUT, instant);
            }
        }
        if let Some(lower_at) = self.lower_at {
            if now >= lower_at {
                self.lower_at = None;
                self.on_top = false;
            }
        }
        // Keep ticking while pressed or waiting on minimum-press / z-index lower timers.
        let mut moving =
            self.pressed || self.press_release_at.is_some() || self.lower_at.is_some();
        for s in [
            &mut self.nx,
            &mut self.ny,
            &mut self.hover,
            &mut self.lift,
            &mut self.dx,
            &mut self.dy,
            &mut self.px,
            &mut self.py,
            &mut self.sx,
            &mut self.sy,
            &mut self.lx,
            &mut self.ly,
        ] {
            if s.step(dt) {
                moving = true;
            }
        }
        if step_glow(&mut self.glow, self.glow_target, dt) {
            moving = true;
        }
        moving
    }

    fn apply(&mut self) -> bool {
        self.sync_rest_frame();
        let (Some(glass), Some(platter)) = (self.glass.load(), self.platter.load()) else {
            return false;
        };
        if platter.window().is_none() {
            return false;
        }
        let (rw, rh) = (self.rest_frame.size.width, self.rest_frame.size.height);
        if rw <= 1.0 || rh <= 1.0 {
            return true;
        }

        let scale = self.hover.x * self.lift.x;
        let (fx, fy) = stretch_of(self.sx.x, self.sy.x, rw, rh);
        let sx = scale * fx;
        let sy = scale * fy;
        let ox = self.nx.x + self.dx.x + self.px.x;
        let oy = self.ny.x + self.dy.x + self.py.x;
        let identity = (sx - 1.0).abs() < 1e-4
            && (sy - 1.0).abs() < 1e-4
            && ox.abs() < 1e-3
            && oy.abs() < 1e-3;

        let gw = if identity { rw } else { (rw * sx).max(1.0) };
        let gh = if identity { rh } else { (rh * sy).max(1.0) };
        let new_platter_frame = if identity {
            self.rest_frame
        } else {
            NSRect::new(
                NSPoint::new(
                    self.rest_frame.origin.x + (rw - gw) * 0.5 + ox,
                    self.rest_frame.origin.y + (rh - gh) * 0.5 + oy,
                ),
                NSSize::new(gw, gh),
            )
        };
        let radius = if identity {
            self.rest_radius
        } else {
            gw.min(gh) * 0.5
        };

        let glow_alpha = if is_dark(&glass) {
            GLOW_ALPHA_DARK
        } else {
            GLOW_ALPHA_LIGHT
        };
        let glow_opacity = (self.glow * glow_alpha) as f32;
        let glow_r = rh * 1.25;
        let lx = self.lx.x - ox + (gw - rw) * 0.5;
        let ly = self.ly.x - oy + (gh - rh) * 0.5;

        let rest_lift = if self.hovering { hover_lift(rw, rh) } else { 1.0 };
        let swell = press_lift(rw, rh);
        let blur = if reduce_motion() {
            0.0
        } else {
            blur_radius(self.lift.x, rest_lift, swell, rh)
        };

        self.applied_frame = new_platter_frame;

        without_animation(|| {
            if let Some(pl) = platter.layer() {
                pl.setZPosition(if self.on_top { 10.0 } else { 0.0 });
            }
            platter.setFrame(new_platter_frame);
            glass.setFrame(NSRect::new(NSPoint::ZERO, NSSize::new(gw, gh)));
            glass.setCornerRadius(radius);
            glass.layoutSubtreeIfNeeded();

            // Keep every NSToolbarItemViewer centered & scaled inside the swollen/pulled glass
            // via `content.layer.sublayerTransform` (persists across AppKit display passes).
            if let Some(layer) = glass.contentView().and_then(|c| c.layer()) {
                if identity {
                    layer.setSublayerTransform(IDENTITY_TRANSFORM);
                } else {
                    let b = layer.bounds();
                    let ap = layer.anchorPoint();
                    layer.setSublayerTransform(content_sublayer_transform(
                        rw,
                        gw,
                        gh,
                        sx,
                        sy,
                        oy,
                        ap.x * b.size.width,
                        ap.y * b.size.height,
                    ));
                }
                if blur > 0.25 {
                    if let Some(filter) = gaussian_blur_filter(blur) {
                        let arr = NSArray::from_retained_slice(&[filter]);
                        unsafe {
                            let _: () = msg_send![&*layer, setFilters: &*arr];
                        }
                        self.blurred = true;
                    }
                } else if self.blurred {
                    unsafe {
                        let _: () = msg_send![&*layer, setFilters: ptr::null::<AnyObject>()];
                    }
                    self.blurred = false;
                }
            }

            if let Some(gl) = glass.layer() {
                if glow_opacity > 0.002 {
                    if self.glow_clip.superlayer().is_none() {
                        gl.addSublayer(&self.glow_clip);
                    }
                    let gl_y = if gl.isGeometryFlipped() { gh - ly } else { ly };
                    self.glow_clip.setHidden(false);
                    self.glow_clip
                        .setFrame(NSRect::new(NSPoint::ZERO, NSSize::new(gw, gh)));
                    self.glow_clip.setCornerRadius(radius);
                    self.glow_layer.setFrame(NSRect::new(
                        NSPoint::new(lx - glow_r, gl_y - glow_r),
                        NSSize::new(glow_r * 2.0, glow_r * 2.0),
                    ));
                    self.glow_layer.setOpacity(glow_opacity);
                } else {
                    self.glow_clip.setHidden(true);
                }
            }
        });
        true
    }

    fn detach(&self) {
        without_animation(|| {
            self.glow_clip.removeFromSuperlayer();
            if let Some(platter) = self.platter.load() {
                if let Some(pl) = platter.layer() {
                    pl.setZPosition(0.0);
                }
                platter.setFrame(self.rest_frame);
            }
            if let Some(glass) = self.glass.load() {
                glass.setFrame(NSRect::new(NSPoint::ZERO, self.rest_frame.size));
                glass.setCornerRadius(self.rest_radius);
                glass.layoutSubtreeIfNeeded();
                if let Some(layer) = glass.contentView().and_then(|c| c.layer()) {
                    layer.setSublayerTransform(IDENTITY_TRANSFORM);
                    if self.blurred {
                        unsafe {
                            let _: () = msg_send![&*layer, setFilters: ptr::null::<AnyObject>()];
                        }
                    }
                }
            }
        });
    }
}

// ---------------------------------------------------------------------------
// Toolbar platter discovery & hit-testing
// ---------------------------------------------------------------------------

/// Uses Objective-C `isKindOfClass:` so KVO dynamic subclasses (`NSKVONotifying_NSToolbarPlatterView`,
/// `NSKVONotifying_NSToolbarView`) match reliably.
fn is_kind_of(obj: &AnyObject, class_name: &CStr) -> bool {
    let Some(cls) = AnyClass::get(class_name) else {
        return false;
    };
    let ok: Bool = unsafe { msg_send![obj, isKindOfClass: cls] };
    ok.as_bool()
}

fn find_toolbar_view(view: &NSView) -> Option<Retained<NSView>> {
    if is_kind_of(view, c"NSToolbarView") {
        return Some(view.retain());
    }
    for sub in view.subviews().iter() {
        if let Some(found) = find_toolbar_view(&sub) {
            return Some(found);
        }
    }
    None
}

fn platter_glass(platter: &NSView) -> Option<Retained<NSGlassEffectView>> {
    for sub in platter.subviews().iter() {
        if let Ok(glass) = sub.downcast::<NSGlassEffectView>() {
            return Some(glass);
        }
    }
    None
}

fn find_platter_glass_at(
    view: &NSView,
    win_pt: NSPoint,
) -> Option<(Retained<NSGlassEffectView>, Retained<NSView>)> {
    if view.isHidden() {
        return None;
    }
    if is_kind_of(view, c"NSToolbarPlatterView") {
        let local = view.convertPoint_fromView(win_pt, None);
        let b = view.bounds();
        if local.x >= b.origin.x
            && local.x <= b.origin.x + b.size.width
            && local.y >= b.origin.y
            && local.y <= b.origin.y + b.size.height
        {
            if let Some(glass) = platter_glass(view) {
                return Some((glass, view.retain()));
            }
        }
        return None;
    }
    for sub in view.subviews().iter() {
        if let Some(found) = find_platter_glass_at(&sub, win_pt) {
            return Some(found);
        }
    }
    None
}

fn sibling_platters(parent: &NSView) -> Vec<(Retained<NSGlassEffectView>, Retained<NSView>)> {
    let mut out = Vec::new();
    for sub in parent.subviews().iter() {
        if !sub.isHidden() && is_kind_of(&sub, c"NSToolbarPlatterView") {
            if let Some(glass) = platter_glass(&sub) {
                out.push((glass, sub));
            }
        }
    }
    out
}

fn has_expanded_search(platter: &NSView) -> bool {
    fn contains_visible_search_field(view: &NSView) -> bool {
        if view.isHidden() {
            return false;
        }
        if view.downcast_ref::<NSSearchField>().is_some() {
            return view.bounds().size.width > 90.0;
        }
        for sub in view.subviews().iter() {
            if contains_visible_search_field(&sub) {
                return true;
            }
        }
        false
    }
    platter.frame().size.width > 90.0 && contains_visible_search_field(platter)
}

fn hit_is_popup(platter: &NSView, win_pt: NSPoint) -> bool {
    fn check(view: &NSView, win_pt: NSPoint) -> bool {
        if view.isHidden() {
            return false;
        }
        let local = view.convertPoint_fromView(win_pt, None);
        let b = view.bounds();
        if local.x < b.origin.x
            || local.x > b.origin.x + b.size.width
            || local.y < b.origin.y
            || local.y > b.origin.y + b.size.height
        {
            return false;
        }
        if view.downcast_ref::<NSPopUpButton>().is_some() {
            return true;
        }
        let subs = view.subviews();
        for idx in (0..subs.count()).rev() {
            if check(&subs.objectAtIndex(idx), win_pt) {
                return true;
            }
        }
        false
    }
    check(platter, win_pt)
}

/// Returns `false` if the specific control under `win_pt` is disabled (e.g. disabled Back/Forward
/// segment or disabled Trash/Share button) so disabled controls stay calm like `LiquidButton`.
/// Walks the subview geometry directly instead of relying on `hitTest:`, because AppKit's
/// `hitTest:` skips disabled `NSControl`s.
fn control_enabled_at(platter: &NSView, win_pt: NSPoint) -> bool {
    fn check(view: &NSView, win_pt: NSPoint) -> Option<bool> {
        if view.isHidden() {
            return None;
        }
        let local = view.convertPoint_fromView(win_pt, None);
        let b = view.bounds();
        if local.x < b.origin.x
            || local.x > b.origin.x + b.size.width
            || local.y < b.origin.y
            || local.y > b.origin.y + b.size.height
        {
            return None;
        }
        if let Some(seg) = view.downcast_ref::<NSSegmentedControl>() {
            if !seg.isEnabled() {
                return Some(false);
            }
            let count = seg.segmentCount();
            if count > 0 {
                let seg_w = b.size.width / count as f64;
                if seg_w > 0.0 {
                    let idx = ((local.x / seg_w).floor() as isize).clamp(0, count - 1);
                    return Some(seg.isEnabledForSegment(idx));
                }
            }
            return Some(true);
        }
        if let Some(ctrl) = view.downcast_ref::<NSControl>() {
            return Some(ctrl.isEnabled());
        }
        let subs = view.subviews();
        for idx in (0..subs.count()).rev() {
            if let Some(en) = check(&subs.objectAtIndex(idx), win_pt) {
                return Some(en);
            }
        }
        if is_kind_of(view, c"NSToolbarItemViewer") {
            let item: Option<Retained<AnyObject>> = unsafe { msg_send![view, toolbarItem] };
            if let Some(item) = item {
                let en: Bool = unsafe { msg_send![&*item, isEnabled] };
                return Some(en.as_bool());
            }
        }
        None
    }
    check(platter, win_pt).unwrap_or(true)
}

// ---------------------------------------------------------------------------
// LiquidToolbarAttachment: per-window zero-idle event & tracking watcher
// ---------------------------------------------------------------------------

struct TrackingViewIvars {
    owner: Weak<LiquidToolbarAttachment>,
    area: RefCell<Option<Retained<NSTrackingArea>>>,
}

define_class!(
    /// Transparent, non-hit-testing overlay view inside `NSToolbarView` that owns the
    /// toolbar's `NSTrackingArea` so AppKit always delivers hover events even though GPUI
    /// sets `acceptsMouseMovedEvents = NO` on normal windows.
    #[unsafe(super(NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "NGLiquidTrackingView"]
    #[ivars = TrackingViewIvars]
    struct LiquidTrackingView;

    impl LiquidTrackingView {
        #[unsafe(method(hitTest:))]
        fn hit_test(&self, _point: NSPoint) -> *mut NSView {
            ptr::null_mut()
        }

        #[unsafe(method(updateTrackingAreas))]
        fn update_tracking_areas(&self) {
            let _: () = unsafe { msg_send![super(self), updateTrackingAreas] };
            if let Some(old) = self.ivars().area.borrow_mut().take() {
                self.removeTrackingArea(&old);
            }
            let opts = NSTrackingAreaOptions::MouseEnteredAndExited
                | NSTrackingAreaOptions::MouseMoved
                | NSTrackingAreaOptions::ActiveAlways
                | NSTrackingAreaOptions::InVisibleRect;
            let area = unsafe {
                NSTrackingArea::initWithRect_options_owner_userInfo(
                    NSTrackingArea::alloc(),
                    NSRect::ZERO,
                    opts,
                    Some(self),
                    None,
                )
            };
            self.addTrackingArea(&area);
            *self.ivars().area.borrow_mut() = Some(area);
        }

        #[unsafe(method(mouseEntered:))]
        fn mouse_entered(&self, event: &NSEvent) {
            if let Some(owner) = self.ivars().owner.load() {
                owner.handle_hover(event.locationInWindow());
            }
        }

        #[unsafe(method(mouseMoved:))]
        fn mouse_moved(&self, event: &NSEvent) {
            if let Some(owner) = self.ivars().owner.load() {
                owner.handle_hover(event.locationInWindow());
            }
        }

        #[unsafe(method(mouseExited:))]
        fn mouse_exited(&self, _event: &NSEvent) {
            if let Some(owner) = self.ivars().owner.load() {
                if owner.ivars().pressed.get().is_none() {
                    owner.clear_hover();
                }
            }
        }
    }
);

impl LiquidTrackingView {
    fn new(mtm: MainThreadMarker, owner: &LiquidToolbarAttachment, frame: NSRect) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(TrackingViewIvars {
            owner: Weak::new(owner),
            area: RefCell::new(None),
        });
        let view: Retained<Self> = unsafe { msg_send![super(this), initWithFrame: frame] };
        view.setAutoresizingMask(
            NSAutoresizingMaskOptions::ViewWidthSizable
                | NSAutoresizingMaskOptions::ViewHeightSizable,
        );
        view
    }
}

pub(crate) struct AttachmentIvars {
    window: Weak<NSWindow>,
    toolbar_view: RefCell<Option<Weak<NSView>>>,
    tracking_view: RefCell<Option<Retained<LiquidTrackingView>>>,
    tracks: RefCell<Vec<PlatterTrack>>,
    hovered: Cell<Option<usize>>,
    pressed: Cell<Option<usize>>,
    monitor: RefCell<Option<Retained<AnyObject>>>,
}

impl Drop for AttachmentIvars {
    fn drop(&mut self) {
        if let Some(tv) = self.tracking_view.get_mut().take() {
            tv.removeFromSuperview();
        }
        if let Some(monitor) = self.monitor.get_mut().take() {
            unsafe { NSEvent::removeMonitor(&monitor) };
        }
        for track in self.tracks.get_mut().drain(..) {
            track.detach();
        }
    }
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "NGLiquidToolbarAttachment"]
    #[ivars = AttachmentIvars]
    pub(crate) struct LiquidToolbarAttachment;

    unsafe impl NSObjectProtocol for LiquidToolbarAttachment {}

    impl LiquidToolbarAttachment {
        #[unsafe(method(ngLiquidTick:))]
        fn tick(&self, dt: f64) -> bool {
            self.step_all(dt)
        }
    }
);

impl LiquidToolbarAttachment {
    pub(crate) fn attach(mtm: MainThreadMarker, window: &NSWindow) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(AttachmentIvars {
            window: Weak::new(window),
            toolbar_view: RefCell::new(None),
            tracking_view: RefCell::new(None),
            tracks: RefCell::new(Vec::new()),
            hovered: Cell::new(None),
            pressed: Cell::new(None),
            monitor: RefCell::new(None),
        });
        let attachment: Retained<Self> = unsafe { msg_send![super(this), init] };
        let weak = Weak::new(&*attachment);
        let block = RcBlock::new(move |event: NonNull<NSEvent>| -> *mut NSEvent {
            if let Some(this) = weak.load() {
                this.handle_mouse_button(unsafe { event.as_ref() });
            }
            event.as_ptr()
        });
        // Local monitor ONLY watches mouse button events (zero overhead on mouse moves in the list).
        let mask =
            NSEventMask::LeftMouseDown | NSEventMask::LeftMouseDragged | NSEventMask::LeftMouseUp;
        let monitor =
            unsafe { NSEvent::addLocalMonitorForEventsMatchingMask_handler(mask, &block) };
        *attachment.ivars().monitor.borrow_mut() = monitor;
        attachment.ensure_tracking();
        attachment
    }

    /// Attaches one transparent `NGLiquidTrackingView` inside `NSToolbarView` once AppKit creates it,
    /// and re-attaches automatically if AppKit replaces `NSToolbarView`.
    pub(crate) fn ensure_tracking(&self) {
        let Some(window) = self.ivars().window.load() else {
            return;
        };
        let Some(tb_view) = self.toolbar_view(&window) else {
            return;
        };
        if let Some(tv) = &*self.ivars().tracking_view.borrow() {
            let same_parent = unsafe { tv.superview() }.is_some_and(|s| ptr::eq(&*s, &*tb_view));
            if same_parent && tv.window().is_some() {
                if !rect_close(tv.frame(), tb_view.bounds()) {
                    tv.setFrame(tb_view.bounds());
                }
                return;
            }
            tv.removeFromSuperview();
        }
        let tv = LiquidTrackingView::new(self.mtm(), self, tb_view.bounds());
        tb_view.addSubview(&tv);
        *self.ivars().tracking_view.borrow_mut() = Some(tv);
    }

    fn update_neighbor_pulls(
        tracks: &mut Vec<PlatterTrack>,
        dragged: Option<(usize, Retained<NSView>, NSRect, (f64, f64))>,
        instant: bool,
    ) {
        match dragged {
            Some((drag_key, drag_platter, drag_rest, drag_offset)) => {
                let mut pulled_keys = Vec::new();
                if let Some(parent) = unsafe { drag_platter.superview() } {
                    for (glass, platter) in sibling_platters(&parent) {
                        let key = ptr::from_ref(&*glass) as usize;
                        if key == drag_key || has_expanded_search(&platter) {
                            continue;
                        }
                        let rest = tracks
                            .iter()
                            .find(|t| t.key == key)
                            .map_or_else(|| platter.frame(), |t| t.rest_frame);
                        let (tx, ty) = neighbor_pull(rest, drag_rest, drag_offset, PULL_RANGE);
                        if tx.hypot(ty) > 0.05 {
                            pulled_keys.push(key);
                            let track = match tracks.iter_mut().find(|t| t.key == key) {
                                Some(t) => t,
                                None => {
                                    tracks.push(PlatterTrack::new(&glass, &platter));
                                    tracks.last_mut().unwrap()
                                }
                            };
                            track.set_neighbor_pull(tx, ty, PULL, instant);
                        }
                    }
                }
                for track in tracks.iter_mut() {
                    if track.key != drag_key && !pulled_keys.contains(&track.key) {
                        track.set_neighbor_pull(0.0, 0.0, PULL, instant);
                    }
                }
            }
            None => {
                for track in tracks.iter_mut() {
                    if track.px.to != 0.0 || track.py.to != 0.0 {
                        track.set_neighbor_pull(0.0, 0.0, SNAP_BACK, instant);
                    }
                }
            }
        }
    }

    fn step_all(&self, dt: f64) -> bool {
        let instant = reduce_motion();

        // While pressed, poll live cursor & mouse button at 120 Hz so rubber-band pull and
        // instant release work seamlessly even inside NSButton / NSMenu modal tracking loops.
        let mut dragged_info: Option<(usize, Retained<NSView>, NSRect, (f64, f64))> = None;
        if let Some(key) = self.ivars().pressed.get() {
            if let Some(window) = self.ivars().window.load() {
                let win_pt = window.convertPointFromScreen(NSEvent::mouseLocation());
                let down = (NSEvent::pressedMouseButtons() & 1) != 0;
                let mut tracks = self.ivars().tracks.borrow_mut();
                if let Some(track) = tracks.iter_mut().find(|t| t.key == key) {
                    if down {
                        track.drag(win_pt, instant);
                        if track.allow_pull && !instant {
                            if let Some(platter) = track.platter.load() {
                                dragged_info =
                                    Some((key, platter, track.rest_frame, (track.dx.to, track.dy.to)));
                            }
                        }
                    } else {
                        self.ivars().pressed.set(None);
                        track.end_press(Some(win_pt), instant);
                        if !track.hovering && self.ivars().hovered.get() == Some(key) {
                            self.ivars().hovered.set(None);
                        }
                    }
                } else if !down {
                    self.ivars().pressed.set(None);
                }
            } else {
                self.ivars().pressed.set(None);
            }
        }

        let mut any_moving = false;
        let mut tracks = self.ivars().tracks.borrow_mut();
        Self::update_neighbor_pulls(&mut tracks, dragged_info, instant);
        let hovered = self.ivars().hovered.get();
        let pressed = self.ivars().pressed.get();
        tracks.retain_mut(|track| {
            if track.step(dt, instant) {
                any_moving = true;
            }
            let alive = track.apply();
            if !alive {
                track.detach();
                return false;
            }
            let referenced = hovered == Some(track.key) || pressed == Some(track.key);
            if !referenced && track.is_at_rest() {
                track.detach();
                return false;
            }
            true
        });
        any_moving
    }

    fn toolbar_view(&self, window: &NSWindow) -> Option<Retained<NSView>> {
        if let Some(cached) = self
            .ivars()
            .toolbar_view
            .borrow()
            .as_ref()
            .and_then(Weak::load)
        {
            if cached
                .window()
                .is_some_and(|w| ptr::eq(&*w, window))
            {
                return Some(cached);
            }
        }
        let content = window.contentView()?;
        let theme = unsafe { content.superview() }?;
        let found = find_toolbar_view(&theme)?;
        *self.ivars().toolbar_view.borrow_mut() = Some(Weak::new(&found));
        Some(found)
    }

    fn wake(&self) {
        if reduce_motion() {
            let _ = self.step_all(1.0);
            return;
        }
        LiquidDriver::wake(self.mtm(), self.as_ref());
    }

    fn hit_platter(
        &self,
        tb_view: &NSView,
        win_pt: NSPoint,
    ) -> Option<(Retained<NSGlassEffectView>, Retained<NSView>)> {
        {
            let mut tracks = self.ivars().tracks.borrow_mut();
            for track in tracks.iter_mut() {
                if track.contains_rest_point(win_pt) {
                    if let (Some(g), Some(p)) = (track.glass.load(), track.platter.load()) {
                        if !p.isHidden() {
                            return Some((g, p));
                        }
                    }
                }
            }
        }
        find_platter_glass_at(tb_view, win_pt)
    }

    fn handle_hover(&self, win_pt: NSPoint) {
        if self.ivars().pressed.get().is_some() {
            return;
        }
        let Some(window) = self.ivars().window.load() else {
            return;
        };
        if window.attachedSheet().is_some() {
            self.clear_hover();
            return;
        }
        let Some(tb_view) = self.toolbar_view(&window) else {
            return;
        };
        let hit = self
            .hit_platter(&tb_view, win_pt)
            .filter(|(_, platter)| !has_expanded_search(platter) && control_enabled_at(platter, win_pt));
        let instant = reduce_motion();
        let prev = self.ivars().hovered.get();
        match hit {
            Some((glass, platter)) => {
                let key = ptr::from_ref(&*glass) as usize;
                let mut tracks = self.ivars().tracks.borrow_mut();
                if prev != Some(key) {
                    if let Some(old) = prev {
                        if let Some(t) = tracks.iter_mut().find(|t| t.key == old) {
                            t.hover_exit(instant);
                        }
                    }
                    self.ivars().hovered.set(Some(key));
                }
                let track = match tracks.iter_mut().find(|t| t.key == key) {
                    Some(t) => t,
                    None => {
                        tracks.push(PlatterTrack::new(&glass, &platter));
                        tracks.last_mut().unwrap()
                    }
                };
                track.hover_move(win_pt, instant);
                drop(tracks);
                self.wake();
            }
            None => {
                if prev.is_some() {
                    self.clear_hover();
                }
            }
        }
    }

    fn handle_mouse_button(&self, event: &NSEvent) {
        let Some(window) = self.ivars().window.load() else {
            return;
        };
        let kind = event.r#type();
        let ours = event.windowNumber() == window.windowNumber();

        if kind == NSEventType::LeftMouseUp {
            if let Some(key) = self.ivars().pressed.take() {
                let win_pt = ours.then(|| event.locationInWindow());
                let instant = reduce_motion();
                let mut tracks = self.ivars().tracks.borrow_mut();
                if let Some(track) = tracks.iter_mut().find(|t| t.key == key) {
                    track.end_press(win_pt, instant);
                    if !track.hovering && self.ivars().hovered.get() == Some(key) {
                        self.ivars().hovered.set(None);
                    }
                }
                drop(tracks);
                self.wake();
            }
            return;
        }

        if !ours {
            return;
        }

        let win_pt = event.locationInWindow();

        if kind == NSEventType::LeftMouseDragged {
            if let Some(key) = self.ivars().pressed.get() {
                let instant = reduce_motion();
                let mut tracks = self.ivars().tracks.borrow_mut();
                if let Some(track) = tracks.iter_mut().find(|t| t.key == key) {
                    track.drag(win_pt, instant);
                }
                drop(tracks);
                self.wake();
            }
            return;
        }

        if kind != NSEventType::LeftMouseDown {
            return;
        }
        if window.attachedSheet().is_some()
            || event.modifierFlags().contains(NSEventModifierFlags::Command)
        {
            return;
        }

        // Fast-path: ignore clicks below the top toolbar band.
        if win_pt.y < window.frame().size.height - 96.0 {
            return;
        }
        self.ensure_tracking();
        let Some(tb_view) = self.toolbar_view(&window) else {
            return;
        };
        let Some((glass, platter)) = self.hit_platter(&tb_view, win_pt).filter(|(_, platter)| {
            !has_expanded_search(platter) && control_enabled_at(platter, win_pt)
        }) else {
            return;
        };
        let editing_text = window
            .firstResponder()
            .and_then(|r| r.downcast::<NSTextView>().ok())
            .is_some_and(|tv| tv.isDescendantOf(&platter));
        let allow_pull = !editing_text && !hit_is_popup(&platter, win_pt);
        let key = ptr::from_ref(&*glass) as usize;
        self.ivars().hovered.set(Some(key));
        self.ivars().pressed.set(Some(key));
        let instant = reduce_motion();
        {
            let mut tracks = self.ivars().tracks.borrow_mut();
            let track = match tracks.iter_mut().find(|t| t.key == key) {
                Some(t) => t,
                None => {
                    tracks.push(PlatterTrack::new(&glass, &platter));
                    tracks.last_mut().unwrap()
                }
            };
            track.begin_press(win_pt, allow_pull, instant);
        }
        self.wake();
    }

    fn clear_hover(&self) {
        let Some(prev) = self.ivars().hovered.take() else {
            return;
        };
        let instant = reduce_motion();
        {
            let mut tracks = self.ivars().tracks.borrow_mut();
            if let Some(track) = tracks.iter_mut().find(|t| t.key == prev) {
                track.hover_exit(instant);
            }
        }
        self.wake();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spring_settles_smoothly_and_stops_within_epsilon() {
        let mut s = Spring::new(0.0, HOVER, EPS_PX);
        s.set(10.0, HOVER, false);
        let mut steps = 0;
        while s.step(1.0 / 120.0) {
            steps += 1;
            assert!(steps < 600, "spring did not settle");
        }
        assert_eq!(s.x, 10.0);
        assert_eq!(s.v, 0.0);
        assert!(steps > 10);
    }

    #[test]
    fn rubber_band_is_monotonic_bounded_and_invertible() {
        let range = 23.4;
        let (ox1, _) = rubber_band(10.0, 0.0, range);
        let (ox2, _) = rubber_band(100.0, 0.0, range);
        assert!(ox1 > 0.0 && ox2 > ox1 && ox2 < range);
        let (ux, uy) = unband(ox1, 0.0, range);
        assert!((ux - 10.0).abs() < 1e-6 && uy.abs() < 1e-6);
    }

    #[test]
    fn strain_and_stretch_preserve_drop_volume_without_slant() {
        let (xx, yy) = strain_of(6.0, 10.0, 0.0, 36.0, 36.0);
        assert!(xx > 0.0 && yy == 0.0);
        let (fx, fy) = stretch_of(xx, yy, 36.0, 36.0);
        assert!(fx > 1.0 && fy < 1.0 && fy >= 0.7);
    }

    #[test]
    fn blur_peaks_halfway_through_swell_and_clears_at_endpoints() {
        let rest = hover_lift(36.0, 36.0);
        let swell = press_lift(36.0, 36.0);
        let mid = (rest + swell) * 0.5;
        assert!(blur_radius(rest, rest, swell, 36.0).abs() < 1e-6);
        assert!(blur_radius(swell, rest, swell, 36.0).abs() < 1e-6);
        assert!(blur_radius(mid, rest, swell, 36.0) > 0.5);
    }

    #[test]
    fn content_sublayer_transform_centers_icons_across_all_pull_directions() {
        for (rw, rh, sx, sy, oy) in [
            (36.0, 36.0, 1.357, 1.0856, 0.0),
            (36.0, 36.0, 1.08, 1.32, 12.0),
            (36.0, 36.0, 1.15, 1.25, -10.0),
            (112.0, 36.0, 1.09, 1.05, 6.0),
        ] {
            let gw = rw * sx;
            let gh = rh * sy;
            let t = content_sublayer_transform(rw, gw, gh, sx, sy, oy, 0.0, 0.0);
            let raw_cx = rw * 0.5;
            let raw_cy = gh * 0.5 - oy;
            let mapped_x = raw_cx * t.m11 + t.m41;
            let mapped_y = raw_cy * t.m22 + t.m42;
            assert!((mapped_x - gw * 0.5).abs() < 1e-9, "x drift: {mapped_x} vs {}", gw * 0.5);
            assert!((mapped_y - gh * 0.5).abs() < 1e-9, "y drift: {mapped_y} vs {}", gh * 0.5);
        }
    }

    #[test]
    fn neighbor_pull_leans_adjacent_pill_toward_dragged_pill() {
        let dragged = NSRect::new(NSPoint::new(100.0, 8.0), NSSize::new(36.0, 36.0));
        let right = NSRect::new(NSPoint::new(144.0, 8.0), NSSize::new(36.0, 36.0));
        let far = NSRect::new(NSPoint::new(400.0, 8.0), NSSize::new(36.0, 36.0));
        let (px, py) = neighbor_pull(right, dragged, (16.0, 0.0), PULL_RANGE);
        assert!(
            px < -0.5,
            "right neighbor should lean left toward dragged pill, got {px}"
        );
        assert!(py.abs() < 1e-6);
        let (fx, fy) = neighbor_pull(far, dragged, (16.0, 0.0), PULL_RANGE);
        assert_eq!((fx, fy), (0.0, 0.0));
    }
}
