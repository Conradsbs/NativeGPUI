use std::path::{Path, PathBuf};
use std::ptr::NonNull;

use block2::RcBlock;
use finder_fs::folder_icon::{self, Decoration};
use finder_fs::tags::Tag;
use finder_fs::words::customize as said;
use gpui::{App, Bounds, Context, Pixels, Point, SharedString, Window, point, px, size};
use native_gpui::sidebar::{emoji_preview, svg_image, system_symbol};
use native_gpui::surfaces::SurfaceEdge;
use native_gpui::{
    NativePopover, PopoverBehavior, PopoverOptions, SurfaceActions, SurfaceAnchor, present_popover,
};
use objc2::rc::{Retained, Weak};
use objc2::runtime::{AnyClass, AnyObject, ProtocolObject};
use objc2::{AnyThread, MainThreadOnly, msg_send};
use objc2_app_kit::{
    NSAccessibility, NSAccessibilityMenuButtonRole, NSApplication,
    NSBezelStyle, NSButton, NSCellImagePosition, NSColor, NSControlTextDidChangeNotification,
    NSEvent, NSFocusRingType, NSFont, NSImage, NSImageScaling, NSImageSymbolConfiguration,
    NSImageView, NSLineBreakMode, NSMenuItem, NSModalResponseOK,
    NSPopUpArrowPosition, NSPopUpButton, NSPopUpButtonCell, NSScrollView, NSSearchField,
    NSTextAlignment,
    NSTextField, NSView, NSWorkspace,
};
use objc2_foundation::{
    MainThreadMarker, NSArray, NSData, NSNotification, NSNotificationCenter, NSObjectProtocol, NSPoint,
    NSRect, NSSize, NSString,
};

use crate::app::FinderDemo;
use crate::art::Anchor;
use crate::lunicons;
use crate::data::Line;
use crate::prefs::{self, SidebarArt};
use crate::tags::{tag_disc, tag_ns_color, tags};

const SVG_MAX_BYTES: usize = 256 * 1024;

const WIDTH: f64 = 320.;
const HEIGHT: f64 = 670.;
const SWATCHES: usize = 7;
const GRID_TOP: f64 = 241.;
const GRID_H: f64 = 388.;
const CELL: f64 = 44.;
const ACROSS: usize = 7;
const GAP: f64 = 10.;

/// Cells built once and refilled per category or search; the largest category has 170 icons.
const POOL: usize = 182;

pub(crate) struct Customizer {
    key: SharedString,
    name: SharedString,
    sidebar_fallback: bool,
    is_local_dir: bool,
    art_is_override: bool,
    color_override: Option<u8>,
    decoration: Option<Decoration>,
    svg: Option<String>,
    held: Vec<String>,
    anchor: Option<Point<Pixels>>,
    library: Library,
    shown: Option<(NativePopover, Parts)>,
}

/// What the Lunicons grid shows: a category, or search results across all of them.
struct Library {
    style: usize,
    category: usize,
    search: String,
    shown: Vec<(usize, String)>,
    markup: Vec<String>,
}

impl Default for Library {
    fn default() -> Self {
        let folders = lunicons::categories().iter().position(|it| it.dir == "files-and-folders");
        Library {
            style: 0,
            category: folders.unwrap_or(0),
            search: String::new(),
            shown: Vec::new(),
            markup: Vec::new(),
        }
    }
}

fn art_from(decoration: &Decoration) -> SidebarArt {
    match decoration {
        Decoration::Symbol(name) => SidebarArt::Symbol(name.clone()),
        Decoration::Emoji(text) => SidebarArt::Emoji(text.clone()),
    }
}

fn tag_name_for_color(color: u8) -> Option<String> {
    if color == 0 {
        return None;
    }
    tags()
        .iter()
        .chain(crate::tags::all().iter())
        .find(|tag| tag.color == color)
        .map(|tag| tag.name.clone())
}

fn fallback_display_name(id: &str) -> SharedString {
    if id == crate::search::RECENTS {
        return crate::tags::tag_title(id).into();
    }
    if let Some((title, _)) = crate::locations::place(id) {
        return title.into();
    }
    if crate::remote::is_remote(id) {
        return crate::remote::host(id).to_owned().into();
    }
    finder_fs::name::of_path(Path::new(id)).into()
}

struct Parts {
    icon: Retained<NSImageView>,
    cells: Vec<Retained<NSButton>>,
    grid: Retained<NSView>,
    scroll: Retained<NSScrollView>,
    swatches: Vec<(Tag, Retained<NSButton>)>,
    more: Retained<NSPopUpButton>,
    more_tags: Vec<Tag>,
    search: Retained<NSTextField>,
    search_typing: Retained<ProtocolObject<dyn NSObjectProtocol>>,
    category: Retained<NSPopUpButton>,
    style: Retained<NSPopUpButton>,
    field: Retained<NSTextField>,
    typing: Retained<ProtocolObject<dyn NSObjectProtocol>>,
}

impl Drop for Parts {
    fn drop(&mut self) {
        let center = NSNotificationCenter::defaultCenter();
        unsafe {
            center.removeObserver(self.typing.as_ref());
            center.removeObserver(self.search_typing.as_ref());
        }
    }
}

enum Change {
    Decorate(Option<Decoration>),
    PickSvg,
    Pick(usize),
    Category,
    Style,
    Search,
    Toggle(Tag),
    Untag,
    More,
    Emoji,
    Typed,
}

fn frame(x: f64, top: f64, width: f64, height: f64, within: f64) -> NSRect {
    NSRect::new(
        NSPoint::new(x, within - top - height),
        NSSize::new(width, height),
    )
}

fn ns(text: &str) -> Retained<NSString> {
    NSString::from_str(text)
}

fn symbol(name: &str, points: f64, color: Option<&NSColor>) -> Option<Retained<NSImage>> {
    if let Some(glyph) = native_gpui::glyphs::glyph(name, points, 0., color) {
        return Some(glyph);
    }
    let image = system_symbol(name)?;
    let mut look = NSImageSymbolConfiguration::configurationWithPointSize_weight(points, 0.);
    if let Some(color) = color {
        look = look.configurationByApplyingConfiguration(
            &NSImageSymbolConfiguration::configurationWithHierarchicalColor(color),
        );
    }
    image.imageWithSymbolConfiguration(&look)
}

fn identify(view: &NSView, id: &str) {
    view.setAccessibilityIdentifier(Some(&ns(id)));
}

fn image_button(mtm: MainThreadMarker, at: NSRect) -> Retained<NSButton> {
    let button = NSButton::initWithFrame(NSButton::alloc(mtm), at);
    button.setBezelStyle(NSBezelStyle::AccessoryBarAction);
    button.setShowsBorderOnlyWhileMouseInside(true);
    button.setTitle(&ns(""));
    button.setImagePosition(NSCellImagePosition::ImageOnly);
    button.setImageScaling(NSImageScaling::ScaleNone);
    button
}

fn push_button(mtm: MainThreadMarker, title: &str, at: NSRect) -> Retained<NSButton> {
    let button = unsafe { NSButton::buttonWithTitle_target_action(&ns(title), None, None, mtm) };
    button.setFrame(at);
    button
}

fn bold_label(mtm: MainThreadMarker, text: &str, at: NSRect) -> Retained<NSTextField> {
    let label = NSTextField::labelWithString(&ns(text), mtm);
    label.setFont(Some(&NSFont::boldSystemFontOfSize(13.)));
    label.setFrame(at);
    label
}

impl FinderDemo {
    pub(crate) fn tags_or_customize(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.chosen_lines().as_slice() {
            [line] if line.row.opens.is_some() => self.customize_folder(line, window, cx),
            _ => self.edit_tags(window, cx),
        }
    }

    fn customize_folder(&mut self, line: &Line, window: &mut Window, cx: &mut Context<Self>) {
        self.open_customizer(
            line.key.clone(),
            line.row.display.clone(),
            None,
            false,
            window,
            cx,
        );
    }

    pub(crate) fn customize_folder_at(
        &mut self,
        id: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let name = self
            .sidebar_row_title(id)
            .unwrap_or_else(|| fallback_display_name(id));
        let viewport = window.viewport_size();
        let host = native_gpui::chrome_host(window);
        let pointer_y = host
            .window()
            .map(|ns_win| {
                let in_win = ns_win.convertPointFromScreen(NSEvent::mouseLocation());
                px(host.convertPoint_fromView(in_win, None).y as f32)
            })
            .unwrap_or_else(|| window.mouse_position().y);
        let at = point(
            self.metrics().left.max(px(16.)),
            pointer_y.clamp(px(40.), (viewport.height - px(40.)).max(px(40.))),
        );
        self.open_customizer(
            SharedString::new_static(id),
            name,
            Some(at),
            true,
            window,
            cx,
        );
    }

    fn open_customizer(
        &mut self,
        key: SharedString,
        name: SharedString,
        anchor: Option<Point<Pixels>>,
        sidebar_fallback: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.close_customizer();
        let is_local_dir =
            key.starts_with('/') && !crate::remote::is_remote(&key) && Path::new(key.as_ref()).is_dir();
        // The app's own copy of the icon wins: a folder's xattrs vanish whenever something
        // rewrites the folder (sync, copies, other apps), the stored copy doesn't.
        let stored = prefs::sidebar_icon(key.as_ref());
        let pref = sidebar_fallback.then(|| stored.clone()).flatten();
        let (decoration, svg, art_is_override) = match stored.as_ref().and_then(|p| p.art.as_ref()) {
            Some(SidebarArt::Symbol(name)) => (Some(Decoration::Symbol(name.clone())), None, true),
            Some(SidebarArt::Emoji(text)) => (Some(Decoration::Emoji(text.clone())), None, true),
            Some(SidebarArt::Svg(markup)) => (None, Some(markup.clone()), true),
            None if is_local_dir => {
                let folder = Path::new(key.as_ref());
                (
                    folder_icon::read(folder),
                    folder_icon::read_svg(folder),
                    false,
                )
            }
            None => (None, None, false),
        };
        let (color_override, held) = match pref.as_ref().and_then(|p| p.color) {
            Some(color) => (
                (color > 0).then_some(color),
                tag_name_for_color(color).into_iter().collect(),
            ),
            None if is_local_dir => (
                None,
                finder_fs::tags::of(Path::new(key.as_ref()))
                    .into_iter()
                    .map(|tag| tag.name)
                    .collect(),
            ),
            None => (None, Vec::new()),
        };
        self.customizer = Some(Customizer {
            key,
            name,
            sidebar_fallback,
            is_local_dir,
            art_is_override,
            color_override,
            decoration,
            svg,
            held,
            anchor,
            library: Library::default(),
            shown: None,
        });
        if anchor.is_some() {
            cx.notify();
            self.show_customizer(window, cx);
            return;
        }
        self.ql_icon = Anchor::default();
        cx.notify();
        window.refresh();
        let demo = cx.entity().downgrade();
        window.on_next_frame(move |window, _| {
            window.refresh();
            window.on_next_frame(move |window, cx| {
                demo.update(cx, |this, cx| this.show_customizer(window, cx))
                    .ok();
            })
        });
    }

    fn close_customizer(&mut self) {
        if let Some((popover, _)) = self.customizer.take().and_then(|open| open.shown) {
            popover.close();
        }
    }

    fn show_customizer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(customizer) = &self.customizer else {
            return;
        };
        let middle = window.viewport_size();
        let anchor = match customizer.anchor {
            Some(at) => SurfaceAnchor::at(Bounds::new(at, size(px(1.), px(1.)))),
            None => self.icon_anchor_or(point(middle.width / 2., middle.height / 2.)),
        };
        let spec = PopoverOptions {
            size: size(px(WIDTH as f32), px(HEIGHT as f32)),
            edge: SurfaceEdge::Right,
            behavior: PopoverBehavior::Transient,
            animates: true,
        };
        let demo = cx.entity().downgrade();
        let change = move |change: Change| {
            let demo = demo.clone();
            move |window: &mut Window, app: &mut App| {
                demo.update(app, |this, cx| this.change_folder(&change, window, cx))
                    .ok();
            }
        };
        let mut built = None;
        let popover = present_popover(window, cx, &anchor, spec, |mtm, actions| {
            let (view, parts) = build(mtm, actions, customizer, &change);
            built = Some(parts);
            view
        });
        let (Some(popover), Some(parts)) = (popover, built) else {
            self.customizer = None;
            return;
        };
        let closed = cx.entity().downgrade();
        let popover = popover.on_close(window, cx, move |_, app| {
            closed
                .update(app, |this, cx| {
                    this.customizer = None;
                    cx.notify();
                })
                .ok();
        });
        if let Some(customizer) = &mut self.customizer {
            customizer.shown = Some((popover, parts));
            customizer.relist();
            customizer.refresh();
        }
    }

    /// Gives the folder `svg` as its icon, as a picked SVG file does.
    fn apply_svg(&mut self, svg: String, cx: &mut Context<Self>) {
        let Some(customizer) = &mut self.customizer else {
            return;
        };
        let key = customizer.key.clone();
        let disk_res = if customizer.is_local_dir {
            folder_icon::write_svg(Path::new(key.as_ref()), Some(&svg))
        } else {
            Err(std::io::Error::new(
                std::io::ErrorKind::Unsupported,
                "virtual sidebar item",
            ))
        };
        let art_is_override = match disk_res {
            Ok(()) => false,
            Err(_) if customizer.sidebar_fallback => true,
            Err(error) => return self.complain(&error.to_string()),
        };
        prefs::set_sidebar_icon_art(&key, Some(SidebarArt::Svg(svg.clone())));
        if customizer.is_local_dir && !art_is_override {
            crate::custom::set_custom_icon(&key, false);
        }
        customizer.art_is_override = art_is_override;
        customizer.decoration = None;
        customizer.svg = Some(svg);
        crate::chrome::sidebar::reload_sidebars(cx);
    }

    fn change_folder(&mut self, change: &Change, window: &mut Window, cx: &mut Context<Self>) {
        let Some(customizer) = &mut self.customizer else {
            return;
        };
        let Some((_, parts)) = &customizer.shown else {
            return;
        };
        let folder = PathBuf::from(customizer.key.as_ref());
        let is_local_dir = customizer.is_local_dir;
        let sidebar_fallback = customizer.sidebar_fallback;
        match change {
            Change::Decorate(decoration) => {
                match decoration {
                    Some(dec) => {
                        let disk_res = if is_local_dir {
                            folder_icon::write(&folder, Some(dec))
                        } else {
                            Err(std::io::Error::new(
                                std::io::ErrorKind::Unsupported,
                                "virtual sidebar item",
                            ))
                        };
                        match disk_res {
                            Ok(()) => {
                                customizer.art_is_override = false;
                                crate::custom::set_custom_icon(&customizer.key, true);
                                for image in
                                    crate::icons::redraw(|path| path == customizer.key.as_ref())
                                {
                                    cx.drop_image(image, None);
                                }
                            }
                            Err(_) if sidebar_fallback => customizer.art_is_override = true,
                            Err(error) => {
                                let msg = error.to_string();
                                return self.complain(&msg);
                            }
                        }
                        // Always keep our own copy too, so the icon survives losing the xattr.
                        prefs::set_sidebar_icon_art(&customizer.key, Some(art_from(dec)));
                        customizer.decoration = Some(dec.clone());
                        customizer.svg = None;
                    }
                    None => {
                        prefs::set_sidebar_icon_art(&customizer.key, None);
                        if is_local_dir {
                            match folder_icon::write(&folder, None) {
                                Ok(()) => {
                                    crate::custom::set_custom_icon(&customizer.key, false);
                                    for image in
                                        crate::icons::redraw(|path| path == customizer.key.as_ref())
                                    {
                                        cx.drop_image(image, None);
                                    }
                                }
                                Err(error) if !sidebar_fallback => {
                                    let msg = error.to_string();
                                    return self.complain(&msg);
                                }
                                Err(_) => {}
                            }
                        }
                        customizer.art_is_override = false;
                        customizer.decoration = None;
                        customizer.svg = None;
                    }
                }
                crate::chrome::sidebar::reload_sidebars(cx);
            }
            Change::PickSvg => {
                let target = folder;
                let key = customizer.key.clone();
                cx.spawn(async move |this, cx| {
                    let Some(mtm) = MainThreadMarker::new() else {
                        return;
                    };
                    let Some(panel) = crate::open_panel(mtm) else {
                        this.update(cx, |this, _| {
                            this.complain("Could not open the file picker. Try again in a moment.")
                        })
                        .ok();
                        return;
                    };
                    panel.setCanChooseFiles(true);
                    panel.setCanChooseDirectories(false);
                    panel.setAllowsMultipleSelection(false);
                    if let Some(class) = AnyClass::get(c"UTType") {
                        let svg_type: Option<Retained<AnyObject>> = unsafe {
                            msg_send![class, typeWithFilenameExtension: &*ns("svg")]
                        };
                        if let Some(svg_type) = svg_type {
                            let types = NSArray::from_retained_slice(&[svg_type]);
                            let _: () = unsafe { msg_send![&*panel, setAllowedContentTypes: &*types] };
                        }
                    }
                    if panel.runModal() != NSModalResponseOK {
                        return;
                    }
                    let Some(chosen) = panel.URL().and_then(|url| url.path()) else {
                        return;
                    };
                    let chosen = PathBuf::from(chosen.to_string());
                    let Ok(svg) = std::fs::read_to_string(&chosen) else {
                        this.update(cx, |this, _| this.complain("Could not read that SVG file."))
                            .ok();
                        return;
                    };
                    if svg.len() > SVG_MAX_BYTES {
                        this.update(cx, |this, _| {
                            this.complain("SVG file is larger than 256 KB.")
                        })
                        .ok();
                        return;
                    }
                    if svg_image(&svg, px(18.), false).is_none() {
                        this.update(cx, |this, _| {
                            this.complain("That file is not a valid SVG image.")
                        })
                        .ok();
                        return;
                    }
                    let disk_res = if is_local_dir {
                        folder_icon::write_svg(&target, Some(&svg))
                    } else {
                        Err(std::io::Error::new(
                            std::io::ErrorKind::Unsupported,
                            "virtual sidebar item",
                        ))
                    };
                    let art_is_override = match disk_res {
                        Ok(()) => false,
                        Err(_) if sidebar_fallback => true,
                        Err(error) => {
                            this.update(cx, |this, _| this.complain(&error.to_string()))
                                .ok();
                            return;
                        }
                    };
                    // The markup itself is kept, never the chosen file's path: moving,
                    // renaming or deleting that file changes nothing.
                    prefs::set_sidebar_icon_art(&key, Some(SidebarArt::Svg(svg.clone())));
                    this.update(cx, |this, cx| {
                        if is_local_dir && !art_is_override {
                            crate::custom::set_custom_icon(&key, false);
                        }
                        if let Some(customizer) = &mut this.customizer {
                            if customizer.key == key {
                                customizer.art_is_override = art_is_override;
                                customizer.decoration = None;
                                customizer.svg = Some(svg);
                                customizer.refresh();
                            }
                        }
                        crate::chrome::sidebar::reload_sidebars(cx);
                        cx.notify();
                    })
                    .ok();
                })
                .detach();
                return;
            }
            Change::Pick(at) => {
                if let Some(svg) = customizer.library.markup.get(*at).cloned() {
                    self.apply_svg(svg, cx);
                }
            }
            Change::Category => {
                customizer.library.category = parts.category.indexOfSelectedItem().max(0) as usize;
                customizer.library.search.clear();
                parts.search.setStringValue(&ns(""));
                customizer.relist();
            }
            Change::Style => {
                customizer.library.style = parts.style.indexOfSelectedItem().max(0) as usize;
                customizer.relist();
            }
            Change::Search => {
                let typed = parts.search.stringValue().to_string();
                if typed.trim() == customizer.library.search.trim() {
                    return;
                }
                customizer.library.search = typed;
                customizer.relist();
            }
            Change::Toggle(tag) => {
                if !is_local_dir {
                    let next = if tag.color > 0 && customizer.color_override != Some(tag.color) {
                        Some(tag.color)
                    } else {
                        None
                    };
                    customizer.color_override = next;
                    customizer.held = next
                        .and_then(tag_name_for_color)
                        .into_iter()
                        .collect();
                    prefs::set_sidebar_icon_color(&customizer.key, next);
                    crate::chrome::sidebar::reload_sidebars(cx);
                } else {
                    match customizer.held.iter().position(|name| *name == tag.name) {
                        Some(at) => _ = customizer.held.remove(at),
                        None => customizer.held.push(tag.name.clone()),
                    }
                    let key = customizer.key.clone();
                    let prev_override = customizer.color_override;
                    let tag_color = tag.color;
                    let tag = tag.clone();
                    cx.spawn(async move |this, cx| {
                        let ok = cx
                            .background_executor()
                            .spawn(async move {
                                let res = finder_fs::tags::toggle(
                                    std::slice::from_ref(&folder),
                                    &tag,
                                );
                                if res.is_ok() {
                                    crate::tags::refresh_path(&folder);
                                }
                                res.is_ok()
                            })
                            .await;
                        if ok {
                            if sidebar_fallback {
                                prefs::set_sidebar_icon_color(&key, None);
                            }
                            this.update(cx, |this, cx| {
                                if let Some(customizer) = &mut this.customizer {
                                    if customizer.key == key {
                                        customizer.color_override = None;
                                        customizer.refresh();
                                    }
                                }
                                crate::chrome::sidebar::reload_sidebars(cx);
                                cx.notify();
                            })
                            .ok();
                        } else if sidebar_fallback {
                            let next = if tag_color > 0 && prev_override != Some(tag_color) {
                                Some(tag_color)
                            } else {
                                None
                            };
                            prefs::set_sidebar_icon_color(&key, next);
                            this.update(cx, |this, cx| {
                                if let Some(customizer) = &mut this.customizer {
                                    if customizer.key == key {
                                        customizer.color_override = next;
                                        customizer.held = next
                                            .and_then(tag_name_for_color)
                                            .into_iter()
                                            .collect();
                                        customizer.refresh();
                                    }
                                }
                                crate::chrome::sidebar::reload_sidebars(cx);
                                cx.notify();
                            })
                            .ok();
                        }
                    })
                    .detach();
                }
            }
            Change::Untag => {
                customizer.held.clear();
                customizer.color_override = None;
                if !is_local_dir {
                    prefs::set_sidebar_icon_color(&customizer.key, None);
                    crate::chrome::sidebar::reload_sidebars(cx);
                } else {
                    let key = customizer.key.clone();
                    cx.spawn(async move |this, cx| {
                        let cleared = cx
                            .background_executor()
                            .spawn(async move {
                                let res = finder_fs::tags::set(&folder, &[]);
                                if res.is_ok() {
                                    crate::tags::refresh_path(&folder);
                                    return None;
                                }
                                let has_disk_color = !finder_fs::tags::of(&folder).is_empty()
                                    || ((finder_fs::flags::of(&folder) >> 1) & 0x7) != 0;
                                Some(has_disk_color)
                            })
                            .await;
                        if sidebar_fallback {
                            let pref_color = match cleared {
                                None => None,
                                Some(true) => Some(0),
                                Some(false) => None,
                            };
                            prefs::set_sidebar_icon_color(&key, pref_color);
                        }
                        this.update(cx, |this, cx| {
                            if let Some(customizer) = &mut this.customizer {
                                if customizer.key == key {
                                    customizer.refresh();
                                }
                            }
                            crate::chrome::sidebar::reload_sidebars(cx);
                            cx.notify();
                        })
                        .ok();
                    })
                    .detach();
                }
            }
            Change::More => {
                let at = parts.more.indexOfSelectedItem();
                let listed = parts.more_tags.len() as isize;
                let tag = usize::try_from(at - 1)
                    .ok()
                    .and_then(|at| parts.more_tags.get(at).cloned());
                match tag {
                    Some(tag) => self.change_folder(&Change::Toggle(tag), window, cx),
                    None if at == listed + 2 => {
                        self.close_customizer();
                        self.edit_tags(window, cx);
                    }
                    None if at == listed + 3 => {
                        self.close_customizer();
                        crate::settings::open_pane("Tags", cx);
                    }
                    None => {}
                }
                return;
            }
            Change::Emoji => {
                if let Some(popover) = parts.field.window() {
                    parts.field.setEditable(true);
                    popover.makeFirstResponder(Some(&parts.field));
                    NSApplication::sharedApplication(parts.field.mtm())
                        .orderFrontCharacterPalette(None);
                }
                return;
            }
            Change::Typed => {
                let typed = parts.field.stringValue().to_string();
                parts.field.setStringValue(&ns(""));
                let emoji = typed.chars().any(|c| !c.is_ascii() && !c.is_alphanumeric())
                    && !typed.chars().any(char::is_whitespace);
                if emoji {
                    self.change_folder(
                        &Change::Decorate(Some(Decoration::Emoji(typed))),
                        window,
                        cx,
                    );
                }
                return;
            }
        }
        if let Some(customizer) = &self.customizer {
            customizer.refresh();
        }
        cx.notify();
    }
}

impl Customizer {
    /// Fills the grid with the chosen category, or with what the search finds.
    fn relist(&mut self) {
        let Some((_, parts)) = &self.shown else {
            return;
        };
        let library = &mut self.library;
        library.shown = if library.search.trim().is_empty() {
            lunicons::categories()
                .get(library.category)
                .map(|category| {
                    category.icons.iter().take(POOL).map(|name| (library.category, name.clone()))
                })
                .into_iter()
                .flatten()
                .collect()
        } else {
            lunicons::search(&library.search, POOL)
        };
        library.markup = library
            .shown
            .iter()
            .map(|(category, name)| lunicons::svg(library.style, *category, name).unwrap_or_default())
            .collect();
        let rows = library.shown.len().div_ceil(ACROSS) as f64;
        let inside = (rows * CELL + 2. * GAP).max(GRID_H);
        parts.grid.setFrameSize(NSSize::new(WIDTH, inside));
        for (at, cell) in parts.cells.iter().enumerate() {
            let shown = library.shown.get(at).zip(library.markup.get(at));
            let image = shown.and_then(|(_, markup)| {
                let image = NSImage::initWithData(
                    NSImage::alloc(),
                    &NSData::with_bytes(markup.as_bytes()),
                )?;
                image.setSize(NSSize::new(22., 22.));
                image.setTemplate(true);
                Some(image)
            });
            cell.setHidden(image.is_none());
            cell.setImage(image.as_deref());
            let Some(((_, name), _)) = shown else {
                continue;
            };
            let x = 6. + (at % ACROSS) as f64 * CELL;
            let y = GAP + (at / ACROSS) as f64 * CELL;
            cell.setFrame(frame(x, y, CELL, CELL, inside));
            let spoken = name.replace('-', " ");
            cell.setToolTip(Some(&ns(&spoken)));
            cell.setAccessibilityLabel(Some(&ns(&spoken)));
            identify(cell, name);
        }
        let clip = parts.scroll.contentView();
        clip.scrollToPoint(NSPoint::new(0., inside - GRID_H));
        parts.scroll.reflectScrolledClipView(&clip);
        self.tint_cells();
    }

    /// The folder's own icon, if it is one of the shown Lunicons, in the accent colour.
    fn tint_cells(&self) {
        let Some((_, parts)) = &self.shown else {
            return;
        };
        for (cell, markup) in parts.cells.iter().zip(&self.library.markup) {
            let tint = if self.svg.as_deref() == Some(markup.as_str()) {
                NSColor::controlAccentColor()
            } else {
                NSColor::secondaryLabelColor()
            };
            cell.setContentTintColor(Some(&tint));
        }
    }

    fn refresh(&self) {
        let Some((_, parts)) = &self.shown else {
            return;
        };
        let color = self
            .color_override
            .and_then(tag_ns_color)
            .or_else(|| {
                self.held.iter().rev().find_map(|name| {
                    crate::tags::all()
                        .iter()
                        .find(|tag| &tag.name == name)
                        .and_then(|tag| tag_ns_color(tag.color))
                })
            });
        if let Some(svg) = &self.svg {
            let preview = svg_image(svg, px(72.), color.is_some());
            parts.icon.setImage(preview.as_deref());
            let tint = color.unwrap_or_else(NSColor::controlAccentColor);
            parts.icon.setContentTintColor(Some(&tint));
        } else if self.art_is_override || !self.is_local_dir {
            match &self.decoration {
                Some(Decoration::Symbol(name)) => {
                    let tint = color.unwrap_or_else(NSColor::controlAccentColor);
                    parts.icon.setImage(symbol(name, 56., None).as_deref());
                    parts.icon.setContentTintColor(Some(&tint));
                }
                Some(Decoration::Emoji(emoji)) => {
                    parts.icon.setContentTintColor(None);
                    parts.icon.setImage(emoji_preview(emoji, px(64.)).as_deref());
                }
                None if !self.is_local_dir => {
                    let tint = color.unwrap_or_else(NSColor::controlAccentColor);
                    let default_sym = crate::chrome::sidebar::preview_symbol(&self.key);
                    parts
                        .icon
                        .setImage(symbol(default_sym, 56., None).as_deref());
                    parts.icon.setContentTintColor(Some(&tint));
                }
                None => {
                    parts.icon.setContentTintColor(None);
                    parts.icon.setImage(Some(
                        &NSWorkspace::sharedWorkspace().iconForFile(&ns(&self.key)),
                    ));
                }
            }
        } else {
            parts.icon.setContentTintColor(None);
            parts.icon.setImage(Some(
                &NSWorkspace::sharedWorkspace().iconForFile(&ns(&self.key)),
            ));
        }
        self.tint_cells();
        let held = |tag: &Tag| self.held.contains(&tag.name);
        for (tag, button) in &parts.swatches {
            let on = held(tag);
            button.setImage(Some(&tag_disc(tag.color, 26., 4., on)));
            button.setToolTip(Some(&ns(&if on {
                said("Remove tag from folder", "Remove tag from folder")
            } else {
                said("Add tag to folder", "Add tag to folder")
            })));
        }
        for (at, tag) in parts.more_tags.iter().enumerate() {
            if let Some(item) = parts.more.itemAtIndex(at as isize + 1) {
                item.setState(held(tag).into());
            }
        }
    }
}

fn build<Handler: Fn(&mut Window, &mut App) + 'static>(
    mtm: MainThreadMarker,
    actions: &SurfaceActions,
    customizer: &Customizer,
    change: &impl Fn(Change) -> Handler,
) -> (Retained<NSView>, Parts) {
    let at = |x, top, width, height| frame(x, top, width, height, HEIGHT);
    let view = NSView::initWithFrame(
        NSView::alloc(mtm),
        NSRect::new(NSPoint::ZERO, NSSize::new(WIDTH, HEIGHT)),
    );

    let icon = NSImageView::initWithFrame(NSImageView::alloc(mtm), at(112., 12., 96., 96.));
    icon.setImageScaling(NSImageScaling::ScaleProportionallyUpOrDown);
    view.addSubview(&icon);
    let name = bold_label(mtm, &customizer.name, at(10., 116., WIDTH - 20., 16.));
    name.setAlignment(NSTextAlignment::Center);
    name.setLineBreakMode(NSLineBreakMode::ByTruncatingMiddle);
    identify(&name, "folderName");
    view.addSubview(&name);

    let untag = image_button(mtm, at(11., 147., 20., 20.));
    untag.setImage(symbol("circle.slash", 15., None).as_deref());
    untag.setContentTintColor(Some(&NSColor::secondaryLabelColor()));
    untag.setAccessibilityLabel(Some(&ns(&said(
        "Remove all tags [text]",
        "Remove all tags",
    ))));
    identify(&untag, "RemoveAllTagsButton");
    actions.on_action(&untag, change(Change::Untag));
    view.addSubview(&untag);

    let swatches: Vec<_> = tags()
        .iter()
        .take(SWATCHES)
        .enumerate()
        .map(|(index, tag)| {
            let swatch = image_button(mtm, at(41. + 34. * index as f64, 144., 26., 26.));
            swatch.setAccessibilityLabel(Some(&ns(&tag.name)));
            identify(&swatch, &format!("tag-{}", tag.name));
            actions.on_action(&swatch, change(Change::Toggle(tag.clone())));
            view.addSubview(&swatch);
            (tag.clone(), swatch)
        })
        .collect();

    let more_tags: Vec<_> = crate::tags::all()
        .iter()
        .filter(|tag| !swatches.iter().any(|(shown, _)| shown.name == tag.name))
        .cloned()
        .collect();
    let more = NSPopUpButton::initWithFrame_pullsDown(
        NSPopUpButton::alloc(mtm),
        at(279., 143., 28., 28.),
        true,
    );
    more.setBordered(false);
    if let Some(cell) = more
        .cell()
        .and_then(|cell| cell.downcast::<NSPopUpButtonCell>().ok())
    {
        cell.setArrowPosition(NSPopUpArrowPosition::NoArrow);
    }
    let add = |title: &str| {
        more.addItemWithTitle(&ns(title));
        more.lastItem()
    };
    if let Some(face) = add("") {
        face.setImage(symbol("plus", 13., None).as_deref());
    }
    for tag in &more_tags {
        let (glyph, tint) = match tag_ns_color(tag.color) {
            Some(color) => ("circle.fill", color),
            None => ("circle", NSColor::secondaryLabelColor()),
        };
        if let Some(item) = add(&tag.name) {
            item.setImage(symbol(glyph, 13., Some(&tint)).as_deref());
        }
    }
    if let Some(menu) = more.menu() {
        menu.addItem(&NSMenuItem::separatorItem(mtm));
    }
    add(&said("Edit Tags…", "Edit Tags…"));
    add(&said("Edit All Tags…", "Edit All Tags…"));
    more.setAccessibilityRole(Some(unsafe { NSAccessibilityMenuButtonRole }));
    more.setAccessibilityTitle(Some(&ns("Add")));
    identify(&more, "tagOverflowMenuButton");
    more.setHidden(!customizer.is_local_dir);
    actions.on_action(&more, change(Change::More));
    view.addSubview(&more);

    let search = NSSearchField::initWithFrame(NSSearchField::alloc(mtm), at(10., 178., 300., 24.));
    search.setFont(Some(&NSFont::systemFontOfSize(12.)));
    search.setPlaceholderString(Some(&ns("Search Lunicons")));
    identify(&search, "lunicons.search");
    actions.on_action(&search, change(Change::Search));
    view.addSubview(&search);
    // A field sends its action only when editing ends; search as each key lands.
    let weak_search = Weak::from_retained(&search);
    let searched = RcBlock::new(move |_: NonNull<NSNotification>| {
        if let Some(field) = weak_search.load() {
            unsafe { field.sendAction_to(field.action(), field.target().as_deref()) };
        }
    });
    let search_typing = unsafe {
        NSNotificationCenter::defaultCenter().addObserverForName_object_queue_usingBlock(
            Some(NSControlTextDidChangeNotification),
            Some(&search),
            None,
            &searched,
        )
    };
    let search: Retained<NSTextField> = Retained::into_super(search);

    let popup = |x, width, titles: &mut dyn Iterator<Item = &str>, chosen: usize, id: &str| {
        let popup = NSPopUpButton::initWithFrame_pullsDown(
            NSPopUpButton::alloc(mtm),
            at(x, 209., width, 25.),
            false,
        );
        for title in titles {
            popup.addItemWithTitle(&ns(title));
        }
        popup.selectItemAtIndex(chosen as isize);
        identify(&popup, id);
        view.addSubview(&popup);
        popup
    };
    let category = popup(
        7.,
        200.,
        &mut lunicons::categories().iter().map(|category| category.title.as_str()),
        customizer.library.category,
        "lunicons.category",
    );
    actions.on_action(&category, change(Change::Category));
    let style = popup(
        210.,
        103.,
        &mut lunicons::STYLES.iter().map(|(_, title)| *title),
        customizer.library.style,
        "lunicons.style",
    );
    actions.on_action(&style, change(Change::Style));

    let grid = NSView::initWithFrame(
        NSView::alloc(mtm),
        NSRect::new(NSPoint::ZERO, NSSize::new(WIDTH, GRID_H)),
    );
    grid.setAccessibilityLabel(Some(&ns("Lunicons")));
    let cells: Vec<_> = (0..POOL)
        .map(|at| {
            let cell = image_button(mtm, NSRect::new(NSPoint::ZERO, NSSize::new(CELL, CELL)));
            cell.setHidden(true);
            actions.on_action(&cell, change(Change::Pick(at)));
            grid.addSubview(&cell);
            cell
        })
        .collect();
    let scroll =
        NSScrollView::initWithFrame(NSScrollView::alloc(mtm), at(0., GRID_TOP, WIDTH, GRID_H));
    scroll.setHasVerticalScroller(true);
    scroll.setDrawsBackground(false);
    scroll.setDocumentView(Some(&grid));
    identify(&scroll, "lunicons.grid");
    view.addSubview(&scroll);

    let clear_title = said("Clear folder symbol or emoji [button text]", "Clear");
    let clear = push_button(mtm, &clear_title, at(8., 638., 96., 24.));
    identify(&clear, "clearButton");
    actions.on_action(&clear, change(Change::Decorate(None)));
    view.addSubview(&clear);
    let emoji_title = said("Open Emoji picker [button text]", "Emoji");
    let emoji = push_button(mtm, &emoji_title, at(112., 638., 96., 24.));
    let hint = said(
        "Select emoji for folder [ax hint]",
        "Select emoji for folder",
    );
    identify(&emoji, "emojiButton");
    emoji.setToolTip(Some(&ns(&hint)));
    actions.on_action(&emoji, change(Change::Emoji));
    view.addSubview(&emoji);
    let svg_btn = push_button(mtm, "SVG\u{2026}", at(216., 638., 96., 24.));
    identify(&svg_btn, "svgButton");
    svg_btn.setToolTip(Some(&ns("Choose an SVG icon for this folder")));
    actions.on_action(&svg_btn, change(Change::PickSvg));
    view.addSubview(&svg_btn);

    // The character palette types into the first responder, which Emoji makes this field.
    let field = NSTextField::initWithFrame(NSTextField::alloc(mtm), at(112., 638., 1., 1.));
    field.setEditable(false);
    field.setAlphaValue(0.);
    field.setFocusRingType(NSFocusRingType::None);
    field.setAccessibilityElement(false);
    actions.on_action(&field, change(Change::Typed));
    view.addSubview(&field);
    // A field sends its action only when editing ends; each insertion posts this instead.
    let weak = Weak::from_retained(&field);
    let changed = RcBlock::new(move |_: NonNull<NSNotification>| {
        if let Some(field) = weak.load() {
            unsafe { field.sendAction_to(field.action(), field.target().as_deref()) };
        }
    });
    let typing = unsafe {
        NSNotificationCenter::defaultCenter().addObserverForName_object_queue_usingBlock(
            Some(NSControlTextDidChangeNotification),
            Some(&field),
            None,
            &changed,
        )
    };

    let parts = Parts {
        icon,
        cells,
        grid,
        scroll,
        swatches,
        more,
        more_tags,
        search,
        search_typing,
        category,
        style,
        field,
        typing,
    };
    (view, parts)
}
