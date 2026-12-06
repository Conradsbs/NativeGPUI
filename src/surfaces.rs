use std::cell::{Cell, RefCell};
use std::ptr::NonNull;
use std::rc::Rc;
use std::time::{Duration, Instant};

use block2::RcBlock;
use gpui::{
    AnyElement, App, AsyncWindowContext, Bounds, IntoElement, Pixels, Size, Window, px, size,
};
use objc2::rc::{Retained, Weak};
use objc2::runtime::{AnyObject, ProtocolObject};
use objc2::{AnyThread, DefinedClass, MainThreadOnly, Message, define_class, msg_send, sel};
use objc2_app_kit::{
    NSControl, NSModalResponse, NSPopover, NSPopoverBehavior, NSPopoverDelegate, NSSharingService,
    NSSharingServiceNameSendViaAirDrop, NSSharingServicePicker, NSSharingServicePickerDelegate,
    NSView, NSViewController, NSWindow,
};
use objc2_foundation::{
    MainThreadMarker, NSArray, NSNotification, NSObject, NSObjectProtocol, NSPoint, NSRect,
    NSRectEdge, NSRunLoop, NSRunLoopCommonModes, NSSize, NSString, NSTimer, NSURL,
};

use crate::bridge::appkit::{Container, gpui_view, gpui_window};
use crate::bridge::host::{Layer, NativeHost, Target, defer};
use crate::bridge::root::wrapper_element;
use crate::chrome::window_chrome::{chrome_host, native_rect};

#[derive(Clone, Default)]
pub struct SurfaceAnchor(Rc<AnchorState>);

#[derive(Default)]
struct AnchorState {
    bounds: Cell<Option<Bounds<Pixels>>>,
    mask: Cell<Option<Bounds<Pixels>>>,
    tracker: RefCell<Option<Retained<Container>>>,
    popover: RefCell<Option<Weak<NSPopover>>>,
}

impl SurfaceAnchor {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn at(bounds: Bounds<Pixels>) -> Self {
        let anchor = Self::default();
        anchor.0.bounds.set(Some(bounds));
        anchor.0.mask.set(Some(bounds));
        anchor
    }

    pub fn bounds(&self) -> Option<Bounds<Pixels>> {
        self.0.bounds.get()
    }

    fn tracker_in(&self, target: &NSWindow) -> Option<Retained<Container>> {
        let mut tracker = self.0.tracker.borrow_mut();
        if let Some(view) = tracker.as_ref() {
            if view.window().is_some_and(|w| &*w == target) {
                return Some(view.clone());
            }
            *tracker = None;
        }
        None
    }

    fn key(&self) -> u64 {
        Rc::as_ptr(&self.0) as u64
    }

    fn holds_popover(&self) -> bool {
        let mut popover = self.0.popover.borrow_mut();
        if popover
            .as_ref()
            .and_then(Weak::load)
            .is_some_and(|popover| popover.isShown())
        {
            return true;
        }
        *popover = None;
        false
    }
}

fn new_tracker(mtm: MainThreadMarker, _: &Target) -> Retained<Container> {
    Container::new(mtm, NSRect::ZERO, false)
}

pub fn native_anchor(anchor: &SurfaceAnchor, child: impl IntoElement) -> NativeAnchor {
    NativeAnchor {
        anchor: anchor.clone(),
        child: child.into_any_element(),
    }
}

pub struct NativeAnchor {
    anchor: SurfaceAnchor,
    child: AnyElement,
}

impl NativeAnchor {
    fn paint(&mut self, bounds: Bounds<Pixels>, window: &mut Window, cx: &mut App) {
        self.anchor.0.bounds.set(Some(bounds));
        let mask = window.content_mask().bounds;
        self.anchor.0.mask.set(Some(mask));
        // Moving a hosted view costs AppKit a layout pass: only a shown popover's anchor follows.
        let tracker = self.anchor.holds_popover().then(|| {
            NativeHost::get(window, cx).place(
                self.anchor.key(),
                Layer::Above,
                bounds,
                mask,
                new_tracker,
            )
        });
        self.anchor.0.tracker.replace(tracker);

        self.child.paint(window, cx);
    }
}

wrapper_element!(NativeAnchor);

#[derive(Copy, Clone, PartialEq, Eq, Debug, Default)]
pub enum SurfaceEdge {
    #[default]
    Above,
    Below,
    Left,
    Right,
}

impl SurfaceEdge {
    fn rect_edge(self) -> NSRectEdge {
        // Every positioning view here is flipped: `MinY` is the top edge.
        match self {
            Self::Left => NSRectEdge::MinX,
            Self::Above => NSRectEdge::MinY,
            Self::Right => NSRectEdge::MaxX,
            Self::Below => NSRectEdge::MaxY,
        }
    }
}

type PickerHandler = dyn Fn(SharePickerEvent, &mut Window, &mut App);

type SurfaceHandler = Rc<dyn Fn(&mut Window, &mut App)>;

#[doc(hidden)]
pub struct ActionIvars {
    handlers: RefCell<Vec<SurfaceHandler>>,
    cx: AsyncWindowContext,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "NGSurfaceActions"]
    #[ivars = ActionIvars]
    pub struct SurfaceActions;

    impl SurfaceActions {
        #[unsafe(method(ngSurfaceAction:))]
        fn ng_surface_action(&self, sender: *mut AnyObject) {
            let ivars = self.ivars();
            let tag: isize = unsafe { msg_send![sender, tag] };
            let Some(handler) = usize::try_from(tag)
                .ok()
                .and_then(|tag| ivars.handlers.borrow().get(tag).cloned())
            else {
                return;
            };
            defer(&ivars.cx, move |window, app| handler(window, app));
        }
    }
);

impl SurfaceActions {
    fn new(window: &mut Window, cx: &mut App) -> Retained<Self> {
        let mtm = MainThreadMarker::new().expect("gpui runs its windows on the main thread");
        let this = Self::alloc(mtm).set_ivars(ActionIvars {
            handlers: RefCell::new(Vec::new()),
            cx: window.to_async(cx),
        });
        unsafe { msg_send![super(this), init] }
    }

    /// Takes over `control`'s tag, target and action.
    pub fn on_action(
        &self,
        control: &NSControl,
        handler: impl Fn(&mut Window, &mut App) + 'static,
    ) {
        let tag = {
            let mut handlers = self.ivars().handlers.borrow_mut();
            handlers.push(Rc::new(handler));
            handlers.len() - 1
        };
        control.setTag(tag as isize);
        unsafe {
            control.setTarget(Some(self.as_ref()));
            control.setAction(Some(sel!(ngSurfaceAction:)));
        }
    }
}

#[derive(Copy, Clone, PartialEq, Eq, Debug, Default)]
pub enum PopoverBehavior {
    #[default]
    ApplicationDefined,
    Transient,
    Semitransient,
}

impl From<PopoverBehavior> for NSPopoverBehavior {
    fn from(behavior: PopoverBehavior) -> Self {
        match behavior {
            PopoverBehavior::ApplicationDefined => NSPopoverBehavior::ApplicationDefined,
            PopoverBehavior::Transient => NSPopoverBehavior::Transient,
            PopoverBehavior::Semitransient => NSPopoverBehavior::Semitransient,
        }
    }
}

#[derive(Copy, Clone, Debug)]
pub struct PopoverOptions {
    pub size: Size<Pixels>,
    pub edge: SurfaceEdge,
    pub behavior: PopoverBehavior,
    pub animates: bool,
}

impl Default for PopoverOptions {
    fn default() -> Self {
        Self {
            size: size(px(240.), px(110.)),
            edge: SurfaceEdge::Above,
            behavior: PopoverBehavior::default(),
            animates: true,
        }
    }
}

/// Dropping this does not close the popover; call [`NativePopover::close`].
pub struct NativePopover {
    popover: Retained<NSPopover>,
    // `setTarget:` and `setDelegate:` are both weak.
    _actions: Retained<SurfaceActions>,
    _delegate: Option<Retained<PopoverDelegate>>,
}

struct DelegateIvars {
    on_close: SurfaceHandler,
    cx: AsyncWindowContext,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "NGPopoverDelegate"]
    #[ivars = DelegateIvars]
    struct PopoverDelegate;

    unsafe impl NSObjectProtocol for PopoverDelegate {}

    unsafe impl NSPopoverDelegate for PopoverDelegate {
        #[unsafe(method(popoverDidClose:))]
        fn popover_did_close(&self, _: &NSNotification) {
            let ivars = self.ivars();
            let on_close = ivars.on_close.clone();
            defer(&ivars.cx, move |window, app| on_close(window, app));
        }
    }
);

/// `None` if `anchor` has never painted and was not made with [`SurfaceAnchor::at`].
pub fn present_popover(
    window: &mut Window,
    cx: &mut App,
    anchor: &SurfaceAnchor,
    spec: PopoverOptions,
    build: impl FnOnce(MainThreadMarker, &SurfaceActions) -> Retained<NSView>,
) -> Option<NativePopover> {
    let (Some(bounds), Some(mask)) = (anchor.bounds(), anchor.0.mask.get()) else {
        return None;
    };
    let Some(target_window) = gpui_view(window).window() else {
        return None;
    };
    let host = NativeHost::get(window, cx);
    let positioning = anchor.tracker_in(&target_window).unwrap_or_else(|| {
        host.place_between_frames(anchor.key(), Layer::Above, None, bounds, mask, new_tracker)
    });
    if positioning.window().is_none() {
        return None;
    }
    let mtm = MainThreadMarker::new().expect("gpui runs its windows on the main thread");
    let actions = SurfaceActions::new(window, cx);
    let content_size = NSSize::new(spec.size.width.to_f64(), spec.size.height.to_f64());

    let content = build(mtm, &actions);
    content.setFrame(NSRect::new(NSPoint::ZERO, content_size));
    let controller = NSViewController::new(mtm);
    controller.setView(&content);

    let popover = NSPopover::new(mtm);
    popover.setContentViewController(Some(&controller));
    popover.setContentSize(content_size);
    popover.setBehavior(spec.behavior.into());
    popover.setAnimates(spec.animates);
    popover.showRelativeToRect_ofView_preferredEdge(
        positioning.bounds(),
        &positioning,
        spec.edge.rect_edge(),
    );
    let weak = Weak::from_retained(&popover);
    host.keep_while(anchor.key(), move || {
        weak.load().is_some_and(|popover| popover.isShown())
    });
    anchor.0.tracker.replace(Some(positioning));
    anchor
        .0
        .popover
        .replace(Some(Weak::from_retained(&popover)));

    Some(NativePopover {
        popover,
        _actions: actions,
        _delegate: None,
    })
}

impl NativePopover {
    /// Run `on_close` when *AppKit* closes the popover; a close you asked for does not call back.
    pub fn on_close(
        mut self,
        window: &mut Window,
        cx: &mut App,
        on_close: impl Fn(&mut Window, &mut App) + 'static,
    ) -> Self {
        let mtm = MainThreadMarker::new().expect("gpui runs its windows on the main thread");
        let delegate: Retained<PopoverDelegate> = {
            let this = PopoverDelegate::alloc(mtm).set_ivars(DelegateIvars {
                on_close: Rc::new(on_close),
                cx: window.to_async(cx),
            });
            unsafe { msg_send![super(this), init] }
        };
        self.popover
            .setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
        self._delegate = Some(delegate);
        self
    }

    pub fn close(&self) {
        // `popoverDidClose:` arrives a turn late, after the next popover has taken this one's slot.
        self.popover.setDelegate(None);
        self.popover.close();
    }

    pub fn is_shown(&self) -> bool {
        self.popover.isShown()
    }

    pub fn window(&self) -> Option<Retained<NSWindow>> {
        self.popover
            .contentViewController()
            .and_then(|controller| controller.view().window())
    }
}

impl Drop for NativePopover {
    fn drop(&mut self) {
        if self._delegate.is_some() {
            self.popover.setDelegate(None);
        }
    }
}

#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub struct SheetResponse(pub isize);

impl SheetResponse {
    pub const OK: Self = Self(1);
    pub const CANCEL: Self = Self(0);
}

pub struct NativeSheet {
    sheet: Retained<NSWindow>,
    parent: Retained<NSWindow>,
    _actions: Retained<SurfaceActions>,
}

pub fn present_sheet(
    window: &mut Window,
    cx: &mut App,
    build: impl FnOnce(MainThreadMarker, &SurfaceActions) -> Retained<NSWindow>,
    on_end: impl Fn(SheetResponse, &mut Window, &mut App) + 'static,
) -> NativeSheet {
    let mtm = MainThreadMarker::new().expect("gpui runs its windows on the main thread");
    let parent = gpui_window(window);
    let actions = SurfaceActions::new(window, cx);
    let sheet = build(mtm, &actions);

    let async_cx = window.to_async(cx);
    let on_end = Rc::new(on_end);
    let completion = RcBlock::new(move |response: NSModalResponse| {
        let on_end = on_end.clone();
        defer(&async_cx, move |window, app| {
            on_end(SheetResponse(response), window, app)
        });
    });
    parent.beginSheet_completionHandler(&sheet, Some(&completion));

    NativeSheet {
        sheet,
        parent,
        _actions: actions,
    }
}

impl NativeSheet {
    pub fn dismiss(&self, response: SheetResponse) {
        self.parent.endSheet_returnCode(&self.sheet, response.0);
    }

    pub fn is_attached(&self) -> bool {
        self.parent
            .attachedSheet()
            .is_some_and(|attached| attached == self.sheet)
    }

    pub fn window(&self) -> &NSWindow {
        &self.sheet
    }
}

#[derive(Clone, Debug)]
pub enum ShareItem {
    Url(String),
    Text(String),
}

fn share_array(items: &[ShareItem]) -> Retained<NSArray> {
    let objects: Vec<Retained<AnyObject>> = items
        .iter()
        .filter_map(|item| match item {
            ShareItem::Url(url) => NSURL::URLWithString(&NSString::from_str(url))
                .map(|url| Retained::into_super(Retained::into_super(url))),
            ShareItem::Text(text) => Some(Retained::into_super(Retained::into_super(
                NSString::from_str(text),
            ))),
        })
        .collect();
    NSArray::from_retained_slice(&objects)
}

#[allow(deprecated)]
pub fn share_service_count(items: &[ShareItem]) -> usize {
    unsafe { NSSharingService::sharingServicesForItems(&share_array(items)) }.len()
}

pub fn airdrop(items: &[ShareItem]) -> bool {
    let name = unsafe { NSSharingServiceNameSendViaAirDrop };
    let Some(service) = NSSharingService::sharingServiceNamed(name) else {
        return false;
    };
    let items = share_array(items);
    if !unsafe { service.canPerformWithItems(Some(&items)) } {
        return false;
    }
    unsafe { service.performWithItems(&items) };
    true
}

#[derive(Copy, Clone, Debug)]
pub struct SharePicker {
    pub edge: SurfaceEdge,
    pub watchdog: Option<Duration>,
}

impl Default for SharePicker {
    fn default() -> Self {
        Self {
            edge: SurfaceEdge::Above,
            watchdog: Some(Duration::from_secs(20)),
        }
    }
}

#[derive(Clone, Debug)]
pub enum SharePickerEvent {
    Opening { services: usize },
    Presented { blocked: Duration },
    Closed { chose: Option<String> },
}

struct PickerIvars {
    on_event: Rc<PickerHandler>,
    // AppKit asks again, with an empty proposal, as the picker tears down.
    announced: Cell<bool>,
    cx: AsyncWindowContext,
}

// `setDelegate:` and AppKit's own reference are both weak.
struct LivePicker {
    _picker: Retained<NSSharingServicePicker>,
    delegate: Retained<PickerDelegate>,
    watchdog: Option<Retained<NSTimer>>,
}

thread_local! {
    static OPEN_PICKERS: RefCell<Vec<LivePicker>> = const { RefCell::new(Vec::new()) };
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "NGSharePickerDelegate"]
    #[ivars = PickerIvars]
    struct PickerDelegate;

    unsafe impl NSObjectProtocol for PickerDelegate {}

    unsafe impl NSSharingServicePickerDelegate for PickerDelegate {
        #[unsafe(method(sharingServicePicker:sharingServicesForItems:proposedSharingServices:))]
        fn services_for_items(
            &self,
            _: &NSSharingServicePicker,
            _: &NSArray,
            proposed: &NSArray<NSSharingService>,
        ) -> *mut NSArray<NSSharingService> {
            if !self.ivars().announced.replace(true) {
                self.emit(SharePickerEvent::Opening {
                    services: proposed.len(),
                });
            }
            Retained::autorelease_return(proposed.retain())
        }

        #[unsafe(method(sharingServicePicker:didChooseSharingService:))]
        fn did_choose(&self, _: &NSSharingServicePicker, service: Option<&NSSharingService>) {
            self.emit(SharePickerEvent::Closed {
                chose: service.map(|service| service.title().to_string()),
            });
            let removed: Vec<LivePicker> = OPEN_PICKERS.with_borrow_mut(|open| {
                let mut retired = Vec::new();
                let mut i = 0;
                while i < open.len() {
                    if std::ptr::eq(&*open[i].delegate, self) {
                        let live = open.swap_remove(i);
                        if let Some(timer) = &live.watchdog {
                            timer.invalidate();
                        }
                        live._picker.setDelegate(None);
                        retired.push(live);
                    } else {
                        i += 1;
                    }
                }
                retired
            });
            if !removed.is_empty() {
                // Defer drop past AppKit's delegate call so `self` stays live until return.
                self.ivars().cx.spawn(async move |_| drop(removed)).detach();
            }
        }
    }
);

impl PickerDelegate {
    fn emit(&self, event: SharePickerEvent) {
        let ivars = self.ivars();
        let on_event = ivars.on_event.clone();
        defer(&ivars.cx, move |window, app| on_event(event, window, app));
    }
}

pub fn present_share_picker(
    window: &mut Window,
    cx: &mut App,
    anchor: &SurfaceAnchor,
    spec: SharePicker,
    items: Vec<ShareItem>,
    on_event: impl Fn(SharePickerEvent, &mut Window, &mut App) + 'static,
) {
    let Some(bounds) = anchor.bounds() else {
        return;
    };
    let host = chrome_host(window);

    // Deferred a turn: the picker's nested tracking loop must not run under gpui's `App` borrow.
    window
        .to_async(cx)
        .spawn(async move |cx| {
            if host.window().is_none() {
                return;
            }
            let mtm =
                MainThreadMarker::new().expect("gpui's foreground executor is the main thread");
            let array = share_array(&items);
            let picker = unsafe {
                NSSharingServicePicker::initWithItems(NSSharingServicePicker::alloc(), &array)
            };
            let delegate: Retained<PickerDelegate> = {
                let this = PickerDelegate::alloc(mtm).set_ivars(PickerIvars {
                    on_event: Rc::new(on_event),
                    announced: Cell::new(false),
                    cx: cx.clone(),
                });
                unsafe { msg_send![super(this), init] }
            };
            picker.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));

            let watchdog = spec.watchdog.map(|after| arm_dismissal(&picker, after));
            OPEN_PICKERS.with_borrow_mut(|open| {
                open.push(LivePicker {
                    _picker: picker.clone(),
                    delegate: delegate.clone(),
                    watchdog,
                });
            });

            let started = Instant::now();
            picker.showRelativeToRect_ofView_preferredEdge(
                native_rect(bounds),
                &host,
                spec.edge.rect_edge(),
            );
            delegate.emit(SharePickerEvent::Presented {
                blocked: started.elapsed(),
            });
        })
        .detach();
}

// A timer scheduled the ordinary way runs in the default mode only, never in event tracking.
fn arm_dismissal(picker: &NSSharingServicePicker, after: Duration) -> Retained<NSTimer> {
    let picker = picker.retain();
    let block = RcBlock::new(move |_: NonNull<NSTimer>| picker.close());
    let timer =
        unsafe { NSTimer::timerWithTimeInterval_repeats_block(after.as_secs_f64(), false, &block) };
    unsafe { NSRunLoop::currentRunLoop().addTimer_forMode(&timer, NSRunLoopCommonModes) };
    timer
}
