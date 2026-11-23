use std::collections::hash_map::Entry;
use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, LazyLock};

use block2::RcBlock;
use finder_fs::tags::Tag;
use gpui::{AnyElement, App, Hsla, SharedString, div, prelude::*, px};
use native_gpui::tokens::{self, SystemColor, system_color};
use objc2::rc::Retained;
use objc2::runtime::Bool;
use objc2_app_kit::{NSBezierPath, NSColor, NSColorSpace, NSImage};
use objc2_core_foundation::CGFloat;
use objc2_foundation::{NSPoint, NSRect, NSSize};
use parking_lot::{Mutex, RwLock};

use crate::app::FinderDemo;
use crate::prefs;

const TAG_DOT: f32 = 10.;
const TAG_DOT_PITCH: f32 = 5.;
const TAG_DOTS_MAX: usize = 3;
const COLUMN_DOT: f32 = 12.;
const COLUMN_DOTS_MAX: usize = 4;
const COLUMN_DOTS_W: f32 = 26.;
const TAG_LIGHTEN: f32 = 0.2;
const TAG_PILL_ALPHA: f32 = 0.85;
const KNOWN_MAX: usize = 20_000;

#[derive(Clone, PartialEq)]
pub(crate) struct RowTag {
    pub(crate) name: SharedString,
    pub(crate) color: u8,
}

static FAVOURITES: LazyLock<RwLock<Arc<[Tag]>>> =
    LazyLock::new(|| RwLock::new(favourites(&all()).into()));
static LISTED: LazyLock<RwLock<Arc<[Tag]>>> = LazyLock::new(|| RwLock::new(listed().into()));

pub(crate) fn tags() -> Arc<[Tag]> {
    FAVOURITES.read().clone()
}

pub(crate) fn all() -> Arc<[Tag]> {
    LISTED.read().clone()
}

fn listed() -> Vec<Tag> {
    let mut listed = finder_fs::tags::all();
    for name in prefs::tag_list("added").unwrap_or_default() {
        if !listed.iter().any(|tag| tag.name == name) {
            listed.push(Tag { name, color: 0 });
        }
    }
    let deleted = prefs::tag_list("deleted").unwrap_or_default();
    listed.retain(|tag| !deleted.contains(&tag.name));
    let order = prefs::sidebar_rows("g-tags");
    listed.sort_by_key(|tag| {
        order
            .iter()
            .position(|id| id.strip_prefix("tag:") == Some(tag.name.as_str()))
            .unwrap_or(usize::MAX)
    });
    listed
}

fn favourites(listed: &[Tag]) -> Vec<Tag> {
    let Some(names) = prefs::tag_list("favourites") else {
        return finder_fs::tags::favorites();
    };
    names
        .into_iter()
        .map(|name| {
            let color = listed
                .iter()
                .find(|tag| tag.name == name)
                .map_or(0, |tag| tag.color);
            Tag { name, color }
        })
        .collect()
}

fn reread_lists() {
    let listed = listed();
    *FAVOURITES.write() = favourites(&listed).into();
    *LISTED.write() = listed.into();
}

pub(crate) fn set_order(names: &[impl AsRef<str>]) {
    let ids: Vec<String> = names
        .iter()
        .map(|name| format!("tag:{}", name.as_ref()))
        .chain(["tag:".to_owned()])
        .collect();
    prefs::set_sidebar_rows("g-tags", &ids);
    reread_lists();
}

pub(crate) fn set_favourites(names: &[impl AsRef<str>]) {
    prefs::set_tag_list("favourites", names);
    reread_lists();
}

fn edit_list(list: &str, edit: impl FnOnce(&mut Vec<String>)) {
    let mut names = prefs::tag_list(list).unwrap_or_default();
    edit(&mut names);
    prefs::set_tag_list(list, &names);
}

pub(crate) fn add(name: &str) {
    edit_list("added", |added| added.push(name.to_owned()));
    edit_list("deleted", |deleted| deleted.retain(|gone| gone != name));
    reread_lists();
}

pub(crate) fn rename(old: &str, new: &str) {
    edit_list("added", |added| {
        for name in added.iter_mut().filter(|name| *name == old) {
            *name = new.to_owned();
        }
    });
    let listed = all();
    let order: Vec<&str> = listed
        .iter()
        .map(|tag| if tag.name == old { new } else { &tag.name })
        .collect();
    set_order(&order);
}

pub(crate) fn delete(name: &str) {
    edit_list("added", |added| added.retain(|kept| kept != name));
    edit_list("deleted", |deleted| deleted.push(name.to_owned()));
    let favourites = tags();
    if favourites.iter().any(|tag| tag.name == name) {
        let kept: Vec<&str> = favourites
            .iter()
            .map(|tag| tag.name.as_str())
            .filter(|kept| *kept != name)
            .collect();
        prefs::set_tag_list("favourites", &kept);
    }
    reread_lists();
}

pub(crate) fn tag_system_color(color: u8) -> Option<SystemColor> {
    Some(match color {
        1 => SystemColor::SystemGray,
        2 => SystemColor::SystemGreen,
        3 => SystemColor::SystemPurple,
        4 => SystemColor::SystemBlue,
        5 => SystemColor::SystemYellow,
        6 => SystemColor::SystemRed,
        7 => SystemColor::SystemOrange,
        _ => return None,
    })
}

pub(crate) fn tag_ns_color(color: u8) -> Option<Retained<NSColor>> {
    tag_system_color(color).map(SystemColor::ns_color)
}

pub(crate) fn tag_disc(color: u8, side: f64, inset: f64, ringed: bool) -> Retained<NSImage> {
    let color = tag_ns_color(color);
    let draw = RcBlock::new(move |_: NSRect| -> Bool {
        let circle = NSBezierPath::bezierPathWithOvalInRect(NSRect::new(
            NSPoint::new(inset, inset),
            NSSize::new(side - 2. * inset, side - 2. * inset),
        ));
        match &color {
            Some(color) => {
                color.setFill();
                circle.fill();
            }
            None => {
                NSColor::secondaryLabelColor().setStroke();
                circle.stroke();
            }
        }
        if ringed {
            let ring = NSBezierPath::bezierPathWithOvalInRect(NSRect::new(
                NSPoint::new(1.5, 1.5),
                NSSize::new(side - 3., side - 3.),
            ));
            ring.setLineWidth(1.5);
            NSColor::labelColor().setStroke();
            ring.stroke();
        }
        Bool::YES
    });
    NSImage::imageWithSize_flipped_drawingHandler(NSSize::new(side, side), true, &draw)
}

fn finder_edge(color: u8) -> Hsla {
    tag_system_color(color).map_or(gpui::white(), system_color)
}

pub(crate) fn finder_color(color: u8) -> Hsla {
    let Some(system) = tag_system_color(color) else {
        return gpui::white();
    };
    let space = NSColorSpace::displayP3ColorSpace();
    let lightened = system
        .ns_color()
        .colorUsingColorSpace(&space)
        .map(|wide| {
            let lift = |channel: CGFloat| channel + (1. - channel) * TAG_LIGHTEN as CGFloat;
            NSColor::colorWithDisplayP3Red_green_blue_alpha(
                lift(wide.redComponent()),
                lift(wide.greenComponent()),
                lift(wide.blueComponent()),
                1.,
            )
        })
        .and_then(|color| tokens::srgb(&color));
    lightened.unwrap_or_else(|| system_color(system))
}

pub(crate) fn finder_color_rgb(color: u8) -> Option<(u8, u8, u8)> {
    tag_system_color(color)?;
    let rgba = gpui::Rgba::from(finder_color(color));
    let byte = |channel: f32| (channel * 255.).round().clamp(0., 255.) as u8;
    Some((byte(rgba.r), byte(rgba.g), byte(rgba.b)))
}

pub(crate) fn tag_pill(tag: &RowTag, text: Hsla) -> AnyElement {
    let mut wash = finder_edge(tag.color);
    wash.a = TAG_PILL_ALPHA;
    div()
        .px(px(6.))
        .rounded(px(3.))
        .bg(wash)
        .text_color(text)
        .child(tag.name.clone())
        .into_any_element()
}

fn sized_dot(color: u8, size: f32) -> AnyElement {
    let dot = div()
        .size(px(size))
        .rounded_full()
        .flex_none()
        .border(px(1.));
    match tag_system_color(color) {
        Some(_) => dot.border_color(finder_edge(color)).bg(finder_color(color)),
        None => dot.border_color(system_color(SystemColor::SecondaryLabel)),
    }
    .into_any_element()
}

pub(crate) fn tag_dot(color: u8) -> AnyElement {
    sized_dot(color, TAG_DOT)
}

fn dot_colors(tags: &[RowTag]) -> impl Iterator<Item = u8> + '_ {
    tags.iter()
        .map(|tag| tag.color)
        .filter(|&color| tag_system_color(color).is_some())
}

fn dots_w(shown: usize, dot: f32, pitch: f32) -> f32 {
    match shown {
        0 => 0.,
        shown => dot + pitch * (shown - 1) as f32,
    }
}

pub(crate) fn tag_dots_w(tags: &[RowTag]) -> f32 {
    dots_w(
        dot_colors(tags).count().min(TAG_DOTS_MAX),
        TAG_DOT,
        TAG_DOT_PITCH,
    )
}

fn dots(tags: &[RowTag], dot: f32, pitch: f32, max: usize) -> Option<AnyElement> {
    let colored = dot_colors(tags).count();
    let shown = colored.min(max);
    (shown > 0).then(|| {
        div()
            .relative()
            .flex_none()
            .w(px(dots_w(shown, dot, pitch)))
            .h(px(dot))
            .children(
                dot_colors(tags)
                    .skip(colored - shown)
                    .enumerate()
                    .map(|(at, color)| {
                        div()
                            .absolute()
                            .left(px((shown - 1 - at) as f32 * pitch))
                            .child(sized_dot(color, dot))
                    }),
            )
            .into_any_element()
    })
}

pub(crate) fn tag_dots(tags: &[RowTag]) -> Option<AnyElement> {
    dots(tags, TAG_DOT, TAG_DOT_PITCH, TAG_DOTS_MAX)
}

pub(crate) fn column_tag_dots(tags: &[RowTag]) -> Option<(f32, AnyElement)> {
    let shown = dot_colors(tags).count().min(COLUMN_DOTS_MAX);
    let scale = (COLUMN_DOTS_W / dots_w(shown, COLUMN_DOT, TAG_DOT_PITCH)).min(1.);
    let (dot, pitch) = (COLUMN_DOT * scale, TAG_DOT_PITCH * scale);
    Some((
        dots_w(shown, dot, pitch),
        dots(tags, dot, pitch, COLUMN_DOTS_MAX)?,
    ))
}

pub(crate) fn tag_title(id: &str) -> String {
    if id == crate::search::RECENTS {
        return finder_fs::words::say("Recents").into_owned();
    }
    if let Some(file) = crate::smart::file_of(id) {
        let stem = Path::new(file).file_stem().unwrap_or_default();
        return stem.to_string_lossy().replace(':', "/");
    }
    match id.strip_prefix("tag:").unwrap_or_default() {
        "" => "All Tags".to_string(),
        name => name.to_string(),
    }
}

/// A listed tag wears Finder's colour, not the file's.
pub(crate) fn held_tags(path: &Path) -> Vec<Tag> {
    let listed = all();
    let mut tags = finder_fs::tags::of(path);
    for tag in &mut tags {
        if let Some(it) = listed.iter().find(|it| it.name == tag.name) {
            tag.color = it.color;
        }
    }
    tags
}

struct Held {
    tags: Vec<RowTag>,
    stale: bool,
}

#[derive(Default)]
struct Known {
    dirs: HashMap<PathBuf, HashMap<String, Held>>,
    order: VecDeque<PathBuf>,
    held: usize,
}

fn split(path: &str) -> (&Path, &str) {
    let at = Path::new(path);
    match (at.parent(), at.file_name().and_then(|name| name.to_str())) {
        (Some(dir), Some(name)) => (dir, name),
        _ => (Path::new(""), path),
    }
}

impl Known {
    fn get_mut(&mut self, path: &str) -> Option<&mut Held> {
        let (dir, name) = split(path);
        self.dirs.get_mut(dir)?.get_mut(name)
    }

    fn insert(&mut self, path: &str, tags: Vec<RowTag>) {
        let (dir, name) = split(path);
        let names = match self.dirs.entry(dir.to_path_buf()) {
            Entry::Occupied(names) => names.into_mut(),
            Entry::Vacant(room) => {
                self.order.push_back(dir.to_path_buf());
                room.insert(HashMap::new())
            }
        };
        if names
            .insert(name.to_owned(), Held { tags, stale: false })
            .is_none()
        {
            self.held += 1;
        }
        for _ in 0..self.order.len() {
            if self.held <= KNOWN_MAX {
                break;
            }
            let Some(oldest) = self.order.pop_front() else {
                break;
            };
            if oldest == dir {
                self.order.push_back(oldest);
            } else if let Some(names) = self.dirs.remove(&oldest) {
                self.held -= names.len();
            }
        }
    }

    fn stale_all(&mut self) {
        for held in self.dirs.values_mut().flat_map(HashMap::values_mut) {
            held.stale = true;
        }
    }

    fn stale(&mut self, dir: &Path) {
        for held in self
            .dirs
            .get_mut(dir)
            .into_iter()
            .flat_map(HashMap::values_mut)
        {
            held.stale = true;
        }
    }
}

static KNOWN: LazyLock<Mutex<Known>> = LazyLock::new(Mutex::default);
static LANDED: AtomicU64 = AtomicU64::new(0);
static READER: LazyLock<Sender<String>> = LazyLock::new(|| {
    let (send, paths) = channel::<String>();
    std::thread::spawn(move || {
        for path in paths {
            reread(&path);
            land();
        }
    });
    send
});

fn reread(path: &str) {
    let tags = held_tags(Path::new(path))
        .into_iter()
        .map(|tag| RowTag {
            name: tag.name.into(),
            color: tag.color,
        })
        .collect();
    KNOWN.lock().insert(path, tags);
}

fn land() {
    LANDED.fetch_add(1, Ordering::Release);
    crate::read::EVENTS.ring();
}

/// Never reads the disk, which a stalled share would hang.
pub(crate) fn row_tags(path: &str) -> Vec<RowTag> {
    if crate::remote::is_remote(path) {
        return Vec::new();
    }
    let mut known = KNOWN.lock();
    let tags = match known.get_mut(path) {
        Some(held) if !held.stale => return held.tags.clone(),
        Some(held) => {
            held.stale = false;
            held.tags.clone()
        }
        None => {
            known.insert(path, Vec::new());
            Vec::new()
        }
    };
    let _ = READER.send(path.to_owned());
    tags
}

pub(crate) fn tags_landed() -> u64 {
    LANDED.load(Ordering::Acquire)
}

pub(crate) fn tags_changed_in(dir: &Path) {
    KNOWN.lock().stale(dir);
}

pub(crate) fn refresh_path(path: &Path) {
    reread(&path.to_string_lossy());
    land();
}

pub(crate) fn retag(
    paths: Vec<PathBuf>,
    write: impl FnOnce(&[PathBuf]) + Send + 'static,
    cx: &App,
) {
    cx.spawn(async move |cx| {
        cx.background_executor()
            .spawn(async move {
                write(&paths);
                for path in &paths {
                    reread(&path.to_string_lossy());
                }
                land();
            })
            .await;
        cx.update(crate::chrome::sidebar::reload_sidebars);
    })
    .detach();
}

impl FinderDemo {
    pub(crate) fn recolor_tag(&self, name: &'static str, color: u8, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let written = cx
                .background_executor()
                .spawn(async move {
                    finder_fs::sidebar::recolor_tag(name, color).map(|()| {
                        reread_lists();
                        KNOWN.lock().stale_all();
                    })
                })
                .await;
            match written {
                Ok(()) => cx.update(crate::chrome::sidebar::reload_sidebars),
                Err(error) => {
                    this.update(cx, |this, _| this.complain(&error.to_string()))
                        .ok();
                }
            }
        })
        .detach();
    }

    pub(crate) fn tag_selection(&self, tag: usize, cx: &mut Context<Self>) {
        let paths = self
            .selected
            .snapshot()
            .iter()
            .map(|key| PathBuf::from(key.as_ref()))
            .collect();
        let wanted = tags()[tag].clone();
        retag(
            paths,
            move |paths| _ = finder_fs::tags::toggle(paths, &wanted),
            cx,
        );
    }
}
