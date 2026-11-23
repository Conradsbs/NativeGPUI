#![cfg(target_os = "macos")]

use std::ffi::CStr;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use gpui::{
    App, Bounds, Context, Render, Window, WindowBounds, WindowOptions, div, point, prelude::*, px,
    size,
};
use native_gpui::sidebar::{NativeSidebar, SidebarOptions};
use native_gpui::{
    MenuEntry, ToolbarCustomization, ToolbarGroupWidth, ToolbarItem, ToolbarSegment,
    ToolbarSelection, ToolbarStyle, chrome_host, native_root, set_customizable_toolbar,
    window_options,
};
use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject, Bool};
use objc2::{Message, msg_send};
use objc2_app_kit::{
    NSApplication, NSApplicationActivationPolicy, NSButton, NSEvent, NSEventModifierFlags,
    NSEventType, NSGlassEffectView, NSToolbarItem, NSView, NSWindow,
};
use objc2_foundation::{
    MainThreadMarker, NSDate, NSDefaultRunLoopMode, NSPoint, NSRect, NSRunLoop,
};

fn is_kind_of(obj: &AnyObject, class_name: &CStr) -> bool {
    let Some(cls) = AnyClass::get(class_name) else {
        return false;
    };
    let ok: Bool = unsafe { msg_send![obj, isKindOfClass: cls] };
    ok.as_bool()
}

fn find_view(root: &NSView, class_name: &CStr) -> Option<Retained<NSView>> {
    if is_kind_of(root, class_name) {
        return Some(root.retain());
    }
    for sub in root.subviews().iter() {
        if let Some(found) = find_view(&sub, class_name) {
            return Some(found);
        }
    }
    None
}

fn collect_platters(root: &NSView, out: &mut Vec<(Retained<NSGlassEffectView>, Retained<NSView>)>) {
    if is_kind_of(root, c"NSToolbarPlatterView") {
        for sub in root.subviews().iter() {
            if let Ok(glass) = sub.downcast::<NSGlassEffectView>() {
                out.push((glass, root.retain()));
                return;
            }
        }
    }
    for sub in root.subviews().iter() {
        collect_platters(&sub, out);
    }
}

fn find_first_button(root: &NSView) -> Option<Retained<NSButton>> {
    if let Ok(btn) = root.retain().downcast::<NSButton>() {
        return Some(btn);
    }
    for sub in root.subviews().iter() {
        if let Some(found) = find_first_button(&sub) {
            return Some(found);
        }
    }
    None
}

fn run_loop_for(ms: u64) {
    let rl = NSRunLoop::mainRunLoop();
    let until = Instant::now() + Duration::from_millis(ms);
    while Instant::now() < until {
        let slice = NSDate::dateWithTimeIntervalSinceNow(0.008);
        unsafe {
            rl.runMode_beforeDate(NSDefaultRunLoopMode, &slice);
        }
    }
}

fn make_mouse_event(kind: NSEventType, win: &NSWindow, pt: NSPoint) -> Retained<NSEvent> {
    NSEvent::mouseEventWithType_location_modifierFlags_timestamp_windowNumber_context_eventNumber_clickCount_pressure(
        kind,
        pt,
        NSEventModifierFlags::empty(),
        0.0,
        win.windowNumber(),
        None,
        0,
        1,
        0.0,
    )
    .expect("synthetic NSEvent")
}

fn rect_close(a: NSRect, b: NSRect, tol: f64) -> bool {
    (a.origin.x - b.origin.x).abs() < tol
        && (a.origin.y - b.origin.y).abs() < tol
        && (a.size.width - b.size.width).abs() < tol
        && (a.size.height - b.size.height).abs() < tol
}

struct ProbeView {
    sidebar: Option<NativeSidebar>,
    clicks: Arc<AtomicUsize>,
    done: bool,
}

impl Render for ProbeView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.sidebar.is_none() {
            // Reproduces cbx finder's exact sequence: NativeSidebar installs NGSidebarToolbar first,
            // then set_customizable_toolbar replaces it with the liquid toolbar.
            let sidebar = NativeSidebar::install(window, cx, SidebarOptions::default());
            self.sidebar = Some(sidebar);
        }

        let clicks = self.clicks.clone();
        let items = vec![
            ToolbarItem::group(
                "probe.nav",
                "Back/Forward",
                [
                    ToolbarSegment::new("chevron.left", "Back").enabled(true),
                    ToolbarSegment::new("chevron.right", "Forward").enabled(false),
                ],
                0,
            )
            .selection(ToolbarSelection::Momentary)
            .group_width(ToolbarGroupWidth::Expanded),
            ToolbarItem::symbol("probe.trash", "trash", "Trash").on_click(move |_, _| {
                clicks.fetch_add(1, Ordering::SeqCst);
            }),
            ToolbarItem::Space,
            ToolbarItem::symbol("probe.share_dis", "square.and.arrow.up", "Share")
                .enabled(false)
                .on_click(|_, _| {}),
            ToolbarItem::symbol("probe.tag_en", "tag", "Tag")
                .enabled(true)
                .on_click(|_, _| {}),
            ToolbarItem::Space,
            ToolbarItem::menu(
                "probe.sort",
                "line.3.horizontal.decrease",
                "Sort",
                [MenuEntry::item("Name")],
            ),
        ];
        let ids: Vec<String> = vec![
            "probe.nav".into(),
            "probe.trash".into(),
            "NSToolbarSpaceItem".into(),
            "probe.share_dis".into(),
            "probe.tag_en".into(),
            "NSToolbarSpaceItem".into(),
            "probe.sort".into(),
        ];
        fn finish(item: &NSToolbarItem) {
            if item.itemIdentifier().to_string() == "probe.nav" {
                item.setNavigational(true);
            }
        }
        let custom = ToolbarCustomization {
            defaults: ids.clone(),
            initial: ids,
            finish,
            liquid: true,
        };
        set_customizable_toolbar(window, cx, ToolbarStyle::Unified, &items, &custom);

        if !self.done {
            self.done = true;
            let ns_window = chrome_host(window).window().expect("host window");
            let clicks_check = self.clicks.clone();
            cx.spawn(async move |_, cx| {
                verify_live_toolbar(&ns_window, &clicks_check);
                // Yield one tick so GPUI's window update from `performClick` executes cleanly.
                cx.background_executor().timer(Duration::from_millis(50)).await;
                assert_eq!(
                    clicks_check.load(Ordering::SeqCst),
                    1,
                    "native toolbar button action must fire cleanly"
                );
                println!("PASS: liquid_toolbar_appkit end-to-end verification succeeded!");
                cx.update(|cx| cx.quit());
            })
            .detach();
        }

        native_root(div().size_full())
    }
}

fn verify_live_toolbar(window: &NSWindow, clicks: &AtomicUsize) {
    window.layoutIfNeeded();
    window.displayIfNeeded();
    run_loop_for(80);

    let theme = unsafe { window.contentView().unwrap().superview().unwrap() };
    let tb_view = find_view(&theme, c"NSToolbarView").expect("NSToolbarView must exist");
    let tracking = find_view(&tb_view, c"NGLiquidTrackingView")
        .expect("NGLiquidTrackingView must be attached to the active NSToolbarView");
    assert!(
        rect_close(tracking.frame(), tb_view.bounds(), 1.0),
        "NGLiquidTrackingView must span NSToolbarView: tv={:?} tb={:?}",
        tracking.frame(),
        tb_view.bounds()
    );

    let mut platters = Vec::new();
    collect_platters(&tb_view, &mut platters);
    platters.sort_by(|a, b| {
        a.1.frame()
            .origin
            .x
            .partial_cmp(&b.1.frame().origin.x)
            .unwrap()
    });
    assert!(
        platters.len() >= 4,
        "expected at least 4 toolbar platters (nav, trash, [share+tag], sort), got {}",
        platters.len()
    );
    // Find nav (width > 70, leftmost), trash (36x36), merged [share+tag] (width ~73), sort (~50)
    // Skip any sidebar toggle platter on the far left by selecting from the right end:
    let n = platters.len();
    let (sort_glass, sort_platter) = &platters[n - 1];
    let (merged_glass, merged_platter) = &platters[n - 2];
    let (trash_glass, trash_platter) = &platters[n - 3];
    let (nav_glass, nav_platter) = &platters[n - 4];
    let _ = (sort_glass, nav_glass);

    let win_pt = |p: &NSView, fx: f64, fy: f64| {
        let b = p.bounds();
        p.convertPoint_toView(
            NSPoint::new(b.origin.x + b.size.width * fx, b.origin.y + b.size.height * fy),
            None,
        )
    };

    // 1. Disabled Forward segment on nav -> stays completely calm!
    let nav_rest = nav_platter.frame();
    let fwd_ev = make_mouse_event(NSEventType::MouseMoved, window, win_pt(nav_platter, 0.75, 0.5));
    unsafe {
        let _: () = msg_send![&*tracking, mouseMoved: &*fwd_ev];
    }
    run_loop_for(120);
    assert!(
        rect_close(nav_platter.frame(), nav_rest, 0.05),
        "disabled Forward segment must stay calm: rest={:?} now={:?}",
        nav_rest,
        nav_platter.frame()
    );

    // 2. Disabled Share half of [Share Tag] -> stays calm!
    let merged_rest = merged_platter.frame();
    let share_ev =
        make_mouse_event(NSEventType::MouseMoved, window, win_pt(merged_platter, 0.25, 0.5));
    unsafe {
        let _: () = msg_send![&*tracking, mouseMoved: &*share_ev];
    }
    run_loop_for(120);
    assert!(
        rect_close(merged_platter.frame(), merged_rest, 0.05),
        "disabled Share half must stay calm: rest={:?} now={:?}",
        merged_rest,
        merged_platter.frame()
    );

    // 3. Enabled Trash pill hover -> swells, drifts toward pointer, scales content via
    //    sublayerTransform, and illuminates pointer-tracking radial glow!
    let trash_rest = trash_platter.frame();
    let trash_ev =
        make_mouse_event(NSEventType::MouseMoved, window, win_pt(trash_platter, 0.85, 0.8));
    unsafe {
        let _: () = msg_send![&*tracking, mouseMoved: &*trash_ev];
    }
    run_loop_for(220);
    let trash_hovered = trash_platter.frame();
    assert!(
        trash_hovered.size.width > trash_rest.size.width + 1.0
            && trash_hovered.size.height > trash_rest.size.height + 1.0,
        "hovered Trash pill must swell via real CADisplayLink: rest={:?} hovered={:?}",
        trash_rest,
        trash_hovered
    );
    let rest_cx = trash_rest.origin.x + trash_rest.size.width * 0.5;
    let hov_cx = trash_hovered.origin.x + trash_hovered.size.width * 0.5;
    assert!(
        hov_cx > rest_cx + 0.5,
        "hovered Trash pill must drift toward cursor: rest_cx={rest_cx} hov_cx={hov_cx}"
    );
    assert!(
        rect_close(
            trash_glass.frame(),
            NSRect::new(NSPoint::ZERO, trash_hovered.size),
            0.2
        ),
        "NSGlassEffectView must match swollen platter size"
    );
    let content_layer = trash_glass.contentView().unwrap().layer().unwrap();
    assert!(
        content_layer.sublayerTransform().m11 > 1.03,
        "content.layer.sublayerTransform must scale icon cleanly (got m11={})",
        content_layer.sublayerTransform().m11
    );
    let has_visible_glow = trash_glass
        .layer()
        .and_then(|l| unsafe { l.sublayers() })
        .is_some_and(|subs| {
            subs.iter()
                .any(|s| s.zPosition() >= 49.0 && !s.isHidden())
        });
    assert!(has_visible_glow, "radial glow sublayer must be visible on hover");

    // 4. Hover enabled Tag half of [Share Tag] -> merged pill reacts!
    let tag_ev =
        make_mouse_event(NSEventType::MouseMoved, window, win_pt(merged_platter, 0.75, 0.5));
    unsafe {
        let _: () = msg_send![&*tracking, mouseMoved: &*tag_ev];
    }
    run_loop_for(220);
    let merged_hovered = merged_platter.frame();
    assert!(
        merged_hovered.size.width > merged_rest.size.width + 1.0,
        "hovered enabled Tag half of merged pill must swell: rest={:?} hovered={:?}",
        merged_rest,
        merged_hovered
    );

    // 5. Hover Sort menu pill -> reacts!
    let sort_rest = sort_platter.frame();
    let sort_ev =
        make_mouse_event(NSEventType::MouseMoved, window, win_pt(sort_platter, 0.5, 0.5));
    unsafe {
        let _: () = msg_send![&*tracking, mouseMoved: &*sort_ev];
    }
    run_loop_for(200);
    assert!(
        sort_platter.frame().size.width > sort_rest.size.width + 1.0,
        "hovered Sort menu pill must swell"
    );

    // 6. Mouse exits toolbar -> EVERY pill smoothly settles back to exact rest_frame,
    //    sublayerTransform resets to identity, and glow sublayers detach!
    let exit_ev = unsafe {
        NSEvent::enterExitEventWithType_location_modifierFlags_timestamp_windowNumber_context_eventNumber_trackingNumber_userData(
            NSEventType::MouseExited,
            NSPoint::ZERO,
            NSEventModifierFlags::empty(),
            0.0,
            window.windowNumber(),
            None,
            0,
            0,
            std::ptr::null_mut(),
        )
        .expect("synthetic exit NSEvent")
    };
    unsafe {
        let _: () = msg_send![&*tracking, mouseExited: &*exit_ev];
    }
    run_loop_for(1200);
    assert!(
        rect_close(trash_platter.frame(), trash_rest, 0.1),
        "Trash must settle to exact rest frame: rest={:?} now={:?}",
        trash_rest,
        trash_platter.frame()
    );
    assert!(
        rect_close(merged_platter.frame(), merged_rest, 0.1),
        "[Share Tag] must settle to exact rest frame: rest={:?} now={:?}",
        merged_rest,
        merged_platter.frame()
    );
    assert!(
        rect_close(sort_platter.frame(), sort_rest, 0.1),
        "Sort must settle to exact rest frame: rest={:?} now={:?}",
        sort_rest,
        sort_platter.frame()
    );
    assert!(
        (content_layer.sublayerTransform().m11 - 1.0).abs() < 1e-4,
        "content.layer.sublayerTransform must reset to identity at rest"
    );
    let any_glow_left = [trash_glass, merged_glass].iter().any(|g| {
        g.layer()
            .and_then(|l| unsafe { l.sublayers() })
            .is_some_and(|subs| subs.iter().any(|s| s.zPosition() >= 49.0))
    });
    assert!(!any_glow_left, "glow sublayers must detach cleanly at rest");

    // 7. Native button click action still fires cleanly!
    let _ = clicks;
    let trash_btn = find_first_button(trash_platter).expect("Trash NSButton inside platter");
    unsafe { trash_btn.performClick(None) };
    run_loop_for(50);
}

fn main() {
    let mtm = MainThreadMarker::new().expect("harness=false runs on macOS main thread");

    gpui_platform::application().run(move |cx: &mut App| {
        let app = NSApplication::sharedApplication(mtm);
        app.setActivationPolicy(NSApplicationActivationPolicy::Prohibited);
        let clicks = Arc::new(AtomicUsize::new(0));
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds {
                    origin: point(px(-4000.), px(-4000.)),
                    size: size(px(900.), px(300.)),
                })),
                show: false,
                ..window_options()
            },
            |_, cx| {
                cx.new(|_| ProbeView {
                    sidebar: None,
                    clicks,
                    done: false,
                })
            },
        )
        .unwrap();
    });
}
