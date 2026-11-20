use std::cell::RefCell;
use std::collections::HashMap;
use std::panic::Location;
use std::ptr;

use gpui::{
    AnyElement, App, Bounds, Display, Element, ElementId, GlobalElementId, Hsla,
    InspectorElementId, IntoElement, LayoutId, Pixels, Rgba, Size, Style, Window, point, px,
};
use objc2::rc::Retained;
use objc2::runtime::NSObject;
use objc2::{MainThreadOnly, define_class, msg_send};
use objc2_app_kit::{
    NSColor, NSGlassEffectContainerView, NSGlassEffectView, NSGlassEffectViewStyle, NSResponder,
    NSView,
};
use objc2_foundation::{MainThreadMarker, NSPoint, NSRect};

#[cfg(feature = "private-api")]
use super::glass_private::{GlassInteractionState, GlassSubvariant, GlassVariant, Private};
use crate::bridge::appkit::{Container, rects_equal, to_rect};
use crate::bridge::host::{Layer, NativeHost, Slot, element_key, full_size, hosted_element};
use crate::system::color::to_nscolor;

fn tint_color(color: Hsla) -> Retained<NSColor> {
    thread_local! {
        static CACHE: RefCell<HashMap<u32, Retained<NSColor>>> = RefCell::new(HashMap::new());
    }
    let rgba = Rgba::from(color);
    let byte = |c: f32| (c.clamp(0., 1.) * 255.).round() as u32;
    let key = byte(rgba.r) << 24 | byte(rgba.g) << 16 | byte(rgba.b) << 8 | byte(rgba.a);
    CACHE.with(|cache| {
        if let Some(color) = cache.borrow().get(&key) {
            return color.clone();
        }
        let color = to_nscolor(color);
        cache.borrow_mut().insert(key, color.clone());
        color
    })
}

struct OpenContainer {
    content: Retained<NSView>,
    layer: Layer,
}

thread_local! {
    static OPEN: RefCell<Vec<OpenContainer>> = const { RefCell::new(Vec::new()) };
}

pub fn glass(id: impl Into<ElementId>) -> Glass {
    Glass {
        id: id.into(),
        layer: Layer::Above,
        corner_radius: None,
        tint: None,
        clear: false,
        tab_bar: None,
        #[cfg(feature = "private-api")]
        private: Private::default(),
    }
}

/// A part of AppKit's own window tab bar. On macOS 27 it is rebuilt from the
/// bar's own layers (see `tab_bar`): the track is no glass there and the
/// selected tab's glass sits on a darkening matrix. Earlier systems keep this
/// glass's own settings, which match their bar.
#[derive(Clone, Copy, PartialEq, Eq)]
enum TabBarPart {
    /// The track; used with [`Glass::child`] for the tabs inside it.
    Track,
    /// The selected tab: this glass on the bar's lowering layer.
    Selection,
}

fn fill_bounds(view: &NSView, size: Size<Pixels>) {
    let frame = to_rect(Bounds {
        origin: point(px(0.), px(0.)),
        size,
    });
    if !rects_equal(view.frame(), frame) {
        view.setFrame(frame);
    }
}

pub struct Glass {
    id: ElementId,
    layer: Layer,
    corner_radius: Option<Pixels>,
    tint: Option<Hsla>,
    clear: bool,
    tab_bar: Option<TabBarPart>,
    #[cfg(feature = "private-api")]
    private: Private,
}

impl Glass {
    /// Draws as the track of AppKit's window tab bar; put the tabs in it with
    /// [`Glass::child`]. Before macOS 27 this glass's own settings are used.
    pub fn tab_bar_track(mut self) -> Self {
        self.tab_bar = Some(TabBarPart::Track);
        self
    }

    /// Draws as the selected tab of AppKit's window tab bar: this glass on
    /// the bar's lowering layer (macOS 27; the plain glass before).
    pub fn tab_bar_selection(mut self) -> Self {
        self.tab_bar = Some(TabBarPart::Selection);
        self
    }

    pub fn frosting_gpui(mut self) -> Self {
        self.layer = Layer::Above;
        self
    }

    pub fn frosting_desktop(mut self) -> Self {
        self.layer = Layer::Below;
        self
    }

    pub fn corner_radius(mut self, radius: Pixels) -> Self {
        self.corner_radius = Some(radius);
        self
    }

    pub fn tint(mut self, color: impl Into<Hsla>) -> Self {
        self.tint = Some(color.into());
        self
    }

    pub fn clear(mut self, clear: bool) -> Self {
        self.clear = clear;
        self
    }

    fn layout(&self) -> Style {
        full_size()
    }

    fn paint(&mut self, slot: Slot, _: &mut Window, _: &mut App) {
        let (layer, parent) = open_parent(self.layer);
        #[cfg(feature = "private-api")]
        if self.tab_bar == Some(TabBarPart::Selection) && super::tab_bar::wanted() {
            let view = slot.host.place_in(slot.key, layer, parent.as_deref(), slot.bounds, slot.mask, |mtm, _| {
                let glass = NSGlassEffectView::new(mtm);
                super::tab_bar::new_selection(mtm, &glass)
            });
            let frame = to_rect(Bounds { origin: point(px(0.), px(0.)), size: slot.bounds.size });
            let radius = self.corner_radius.map_or(0., |radius| radius.to_f64());
            super::tab_bar::refresh_selection(&view, frame, radius);
            if let Some(glass) = view
                .subviews()
                .lastObject()
                .and_then(|glass| glass.downcast::<NSGlassEffectView>().ok())
            {
                fill_bounds(&glass, slot.bounds.size);
                self.configure(&glass);
            }
            return;
        }
        let view = slot
            .host
            .place_in(slot.key, layer, parent.as_deref(), slot.bounds, slot.mask, |mtm, _| {
                NSGlassEffectView::new(mtm)
            });
        self.configure(&view);
    }

    fn configure(&self, view: &NSGlassEffectView) {
        #[cfg(not(feature = "private-api"))]
        {
            let style = glass_style(self.clear);
            if view.style() != style {
                view.setStyle(style);
            }
        }
        #[cfg(feature = "private-api")]
        self.private.apply(view, self.clear);
        if let Some(radius) = self.corner_radius {
            let radius = radius.to_f64();
            if view.cornerRadius() != radius {
                view.setCornerRadius(radius);
            }
        }
        let tint = self.tint.map(tint_color);
        if view.tintColor().as_deref() != tint.as_deref() {
            view.setTintColor(tint.as_deref());
        }
    }

    /// Draws `child` inside this glass's own content, the way AppKit nests
    /// glass in glass (a tab bar's tabs sit in its track's content). A glass
    /// merely stacked over another renders differently: on macOS 27 it
    /// samples the glass below and comes out far brighter.
    pub fn child(self, child: impl IntoElement) -> NestedGlass {
        NestedGlass {
            glass: self,
            children: vec![child.into_any_element()],
        }
    }
}

/// Where a glass goes: inside the innermost open glass container or nested
/// glass, else straight into its layer.
fn open_parent(layer: Layer) -> (Layer, Option<Retained<NSView>>) {
    OPEN.with(|open| {
        open.borrow()
            .last()
            .map_or((layer, None), |open| (open.layer, Some(open.content.clone())))
    })
}

hosted_element!(Glass);

/// A glass with elements drawn inside its content view; see [`Glass::child`].
pub struct NestedGlass {
    glass: Glass,
    children: Vec<AnyElement>,
}

impl NestedGlass {
    pub fn child(mut self, child: impl IntoElement) -> Self {
        self.children.push(child.into_any_element());
        self
    }
}

impl Element for NestedGlass {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        Some(self.glass.id.clone())
    }

    fn source_location(&self) -> Option<&'static Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        let children: Vec<LayoutId> = self
            .children
            .iter_mut()
            .map(|child| child.request_layout(window, cx))
            .collect();
        (window.request_layout(full_size(), children, cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        for child in &mut self.children {
            child.prepaint(window, cx);
        }
    }

    fn paint(
        &mut self,
        id: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        let key = element_key(id);
        let host = NativeHost::get(window, cx);
        let (layer, parent) = open_parent(self.glass.layer);
        let mask = window.content_mask().bounds;
        #[cfg(feature = "private-api")]
        if self.glass.tab_bar == Some(TabBarPart::Track) && super::tab_bar::wanted() {
            let view = host.place_in(key, layer, parent.as_deref(), bounds, mask, |mtm, _| {
                let content = Container::new(mtm, NSRect::ZERO, false);
                content.addSubview(&Container::new(mtm, NSRect::ZERO, false));
                super::tab_bar::new_track(mtm, &content)
            });
            let frame = to_rect(Bounds { origin: point(px(0.), px(0.)), size: bounds.size });
            super::tab_bar::refresh_track(&view, frame);
            if let Some(content) = view.subviews().lastObject() {
                fill_bounds(&content, bounds.size);
                self.paint_stage(&content, bounds, layer, window, cx);
            }
            return;
        }
        let view = host.place_in(key, layer, parent.as_deref(), bounds, mask, |mtm, _| {
            let view = NSGlassEffectView::new(mtm);
            let content = Container::new(mtm, NSRect::ZERO, false);
            content.autoresize();
            // Children are placed in window coordinates: a stage exactly the
            // glass's size whose bounds start at the glass's window position.
            // (Never window-sized: on macOS 27 the glass lenses its content,
            // and a big content layer costs a big offscreen pass every frame.)
            content.addSubview(&Container::new(mtm, NSRect::ZERO, false));
            view.setContentView(Some(content.as_ref()));
            view
        });
        self.glass.configure(&view);
        if let Some(content) = view.contentView() {
            self.paint_stage(&content, bounds, layer, window, cx);
        }
    }
}

impl NestedGlass {
    /// Paints the children into the stage that `content`'s first subview is.
    fn paint_stage(
        &mut self,
        content: &NSView,
        bounds: Bounds<Pixels>,
        layer: Layer,
        window: &mut Window,
        cx: &mut App,
    ) {
        let Some(stage) = content.subviews().firstObject() else {
            return;
        };
        let frame = to_rect(Bounds {
            origin: point(px(0.), px(0.)),
            size: bounds.size,
        });
        if !rects_equal(stage.frame(), frame) {
            stage.setFrame(frame);
        }
        let origin = to_rect(bounds).origin;
        if stage.bounds().origin != origin {
            stage.setBoundsOrigin(origin);
        }
        let depth = OPEN.with(|open| {
            let mut open = open.borrow_mut();
            let depth = open.len();
            open.push(OpenContainer { content: stage, layer });
            depth
        });
        for child in &mut self.children {
            child.paint(window, cx);
        }
        OPEN.with(|open| open.borrow_mut().truncate(depth));
    }
}

impl IntoElement for NestedGlass {
    type Element = Self;

    fn into_element(self) -> Self {
        self
    }
}

#[cfg(feature = "private-api")]
impl Glass {
    /// Overrides [`Glass::clear`].
    pub fn variant(mut self, variant: GlassVariant) -> Self {
        self.private.variant = Some(variant);
        self
    }

    /// Sent only where [`GlassVariant::accepts`] the pairing.
    pub fn subvariant(mut self, subvariant: GlassSubvariant) -> Self {
        self.private.subvariant = subvariant;
        self
    }

    pub fn interaction_state(mut self, state: GlassInteractionState) -> Self {
        self.private.interaction = state;
        self
    }

    pub fn subdued(mut self, subdued: bool) -> Self {
        self.private.subdued = subdued;
        self
    }

    pub fn scrim(mut self, scrim: bool) -> Self {
        self.private.scrim = scrim;
        self
    }

    /// Sets the raw `_contentLensing` state, to match a system control that
    /// uses one `content_lensing` can't express (AppKit's tab bar uses 1).
    pub fn content_lensing_state(mut self, state: isize) -> Self {
        self.private.lensing_state = Some(state);
        self
    }

    pub fn content_lensing(mut self, lensing: bool) -> Self {
        self.private.lensing = lensing;
        self
    }
}

pub(crate) fn glass_style(clear: bool) -> NSGlassEffectViewStyle {
    if clear {
        NSGlassEffectViewStyle::Clear
    } else {
        NSGlassEffectViewStyle::Regular
    }
}

define_class!(
    /// Stock, it answers `hitTest:` with itself across its whole bounds.
    #[unsafe(super(NSGlassEffectContainerView, NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "NGGlassContainer"]
    struct Batch;

    impl Batch {
        #[unsafe(method(hitTest:))]
        fn hit_test(&self, point: NSPoint) -> *mut NSView {
            let Some(content) = self.contentView() else {
                return ptr::null_mut();
            };
            let local = unsafe { self.superview() }
                .map_or(point, |parent| self.convertPoint_fromView(point, Some(&parent)));
            unsafe { msg_send![&*content, hitTest: local] }
        }
    }
);

impl Batch {
    fn new(mtm: MainThreadMarker) -> Retained<Self> {
        unsafe { msg_send![Self::alloc(mtm), init] }
    }
}

pub fn glass_container(id: impl Into<ElementId>) -> GlassContainer {
    GlassContainer {
        id: id.into(),
        layer: Layer::Above,
        spacing: None,
        children: Vec::new(),
    }
}

pub struct GlassContainer {
    id: ElementId,
    layer: Layer,
    spacing: Option<Pixels>,
    children: Vec<AnyElement>,
}

impl GlassContainer {
    pub fn frosting_gpui(mut self) -> Self {
        self.layer = Layer::Above;
        self
    }

    pub fn frosting_desktop(mut self) -> Self {
        self.layer = Layer::Below;
        self
    }

    pub fn spacing(mut self, spacing: Pixels) -> Self {
        self.spacing = Some(spacing);
        self
    }

    pub fn child(mut self, child: impl IntoElement) -> Self {
        self.children.push(child.into_any_element());
        self
    }

    pub fn children(mut self, children: impl IntoIterator<Item = impl IntoElement>) -> Self {
        self.children
            .extend(children.into_iter().map(IntoElement::into_any_element));
        self
    }
}

impl Element for GlassContainer {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        Some(self.id.clone())
    }

    fn source_location(&self) -> Option<&'static Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        let children: Vec<LayoutId> = self
            .children
            .iter_mut()
            .map(|child| child.request_layout(window, cx))
            .collect();
        let style = Style {
            display: Display::Flex,
            size: Size::full(),
            ..Default::default()
        };
        (window.request_layout(style, children, cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        for child in &mut self.children {
            child.prepaint(window, cx);
        }
    }

    fn paint(
        &mut self,
        id: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        let key = element_key(id);
        let host = NativeHost::get(window, cx);
        let viewport = Bounds {
            origin: point(px(0.), px(0.)),
            size: window.viewport_size(),
        };
        let view = host.place(key, self.layer, viewport, viewport, |mtm, _| {
            let view = Batch::new(mtm);
            let content = Container::new(mtm, NSRect::ZERO, false);
            view.setContentView(Some(content.as_ref()));
            view
        });
        let content = view.contentView();
        if let Some(content) = &content {
            let fill = to_rect(viewport);
            if !rects_equal(content.frame(), fill) {
                content.setFrame(fill);
            }
        }
        if let Some(spacing) = self.spacing {
            let spacing = spacing.to_f64();
            if view.spacing() != spacing {
                view.setSpacing(spacing);
            }
        }

        let depth = OPEN.with(|open| {
            let mut open = open.borrow_mut();
            let depth = open.len();
            if let Some(content) = content {
                open.push(OpenContainer {
                    content,
                    layer: self.layer,
                });
            }
            depth
        });
        for child in &mut self.children {
            child.paint(window, cx);
        }
        OPEN.with(|open| open.borrow_mut().truncate(depth));
    }
}

impl IntoElement for GlassContainer {
    type Element = Self;

    fn into_element(self) -> Self {
        self
    }
}
