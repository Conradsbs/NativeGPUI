use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::channel;

use block2::RcBlock;
use finder_fs::folder_icon::Decoration;
use finder_fs::ops::Op;
use finder_fs::servers::same_host;
use finder_fs::sidebar::{Listed, Special, VolumeSettings};
use finder_fs::volumes::Standard;
use gpui::{App, SharedString, Window, prelude::*, px};
use native_gpui::sidebar::{
    NativeSidebar, SidebarDrop, SidebarExpand, SidebarIcon, SidebarItem, SidebarMove,
    SidebarOptions, sidebar_group, sidebar_item,
};
use native_gpui::tokens::SystemColor;
use native_gpui::{CheckState, Material};
use objc2::MainThreadMarker;
use objc2_app_kit::{NSAlert, NSAlertSecondButtonReturn, NSRunningApplication};
use objc2_foundation::{
    NSError, NSFileManager, NSFileManagerUnmountDissentingProcessIdentifierErrorKey,
    NSFileManagerUnmountOptions, NSNumber, NSString, NSURL,
};

use super::strs;
use crate::app::FinderDemo;
use crate::data::{intern, intern_path, is_trash, is_volume_root, server_symbol, split_key};
use crate::locations::{COMPUTER, networked_name};
use crate::ops::After;
use crate::prefs::{self, SidebarArt};
use crate::tags::tag_system_color;

const SIDEBAR_W: f32 = 216.;
const FAVOURITES: &str = "g-favourites";
const LOCATIONS: &str = "g-locations";
const TAGS: &str = "g-tags";

// Finder's own keys, typo included.
const SECTIONS: [(&str, &str); 3] = [
    (FAVOURITES, "SidebarPlacesSectionDisclosedState"),
    (LOCATIONS, "SidebarDevicesSectionDisclosedState"),
    (TAGS, "SidebarTagsSctionDisclosedState"),
];

pub(crate) fn closed_sections() -> Vec<&'static str> {
    SECTIONS
        .iter()
        .filter(|(_, key)| !prefs::setting_on(key, true))
        .map(|(group, _)| *group)
        .collect()
}

thread_local! {
    static LAST: RefCell<Vec<Group>> = const { RefCell::new(Vec::new()) };
}

static SIDEBAR_GEN: AtomicU64 = AtomicU64::new(0);

pub(crate) fn bump_sidebar_gen() -> u64 {
    SIDEBAR_GEN.fetch_add(1, Ordering::AcqRel) + 1
}

pub(crate) fn sidebar_gen() -> u64 {
    SIDEBAR_GEN.load(Ordering::Acquire)
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Glyph {
    Symbol(&'static str),
    TintedSymbol(&'static str, SystemColor),
    SymbolFallback(&'static str, &'static str),
    TintedSymbolFallback(&'static str, &'static str, SystemColor),
    SymbolOr(&'static str, &'static str),
    TintedSymbolOr(&'static str, &'static str, SystemColor),
    Svg(&'static str),
    TintedSvg(&'static str, SystemColor),
    Emoji(&'static str),
    FileIcon(&'static str),
    Tag(u8),
    AllTags,
}

impl Glyph {
    fn icon(self) -> SidebarIcon {
        match self {
            Glyph::Symbol(name) => SidebarIcon::Symbol(name.into()),
            Glyph::TintedSymbol(name, color) => SidebarIcon::TintedSymbol(name.into(), color),
            Glyph::SymbolFallback(name, fallback) => {
                SidebarIcon::SymbolOrFallback(name.into(), fallback.into())
            }
            Glyph::TintedSymbolFallback(name, fallback, color) => {
                SidebarIcon::TintedSymbolOrFallback(name.into(), fallback.into(), color)
            }
            Glyph::SymbolOr(name, art) => SidebarIcon::SymbolOrResource(name.into(), art.into()),
            Glyph::TintedSymbolOr(name, art, color) => {
                SidebarIcon::TintedSymbolOrResource(name.into(), art.into(), color)
            }
            Glyph::Svg(svg) => SidebarIcon::Svg(svg.into()),
            Glyph::TintedSvg(svg, color) => SidebarIcon::TintedSvg(svg.into(), color),
            Glyph::Emoji(text) => SidebarIcon::Emoji(text.into()),
            Glyph::FileIcon(path) => SidebarIcon::FileIcon(path.into()),
            Glyph::Tag(color) => match tag_system_color(color) {
                Some(color) => SidebarIcon::TintedSymbol("circlebadge.fill".into(), color),
                None => SidebarIcon::Symbol("circlebadge".into()),
            },
            Glyph::AllTags => SidebarIcon::Symbol("circlebadge.2".into()),
        }
    }
}

const APPLICATIONS: Glyph = Glyph::SymbolOr("appstore", "SidebarApplicationsFolder");

#[derive(Clone)]
struct Row {
    id: &'static str,
    title: SharedString,
    glyph: Glyph,
    eject: bool,
    drops: bool,
    muted: bool,
    server: bool,
}

#[derive(Clone)]
pub(crate) struct Group {
    id: &'static str,
    title: &'static str,
    rows: Vec<Row>,
}

fn row(id: &'static str, title: impl Into<SharedString>, glyph: Glyph) -> Row {
    Row {
        id,
        title: title.into(),
        glyph,
        eject: false,
        drops: false,
        muted: false,
        server: false,
    }
}

fn folder_color(path: &Path) -> Option<SystemColor> {
    let tags = crate::tags::held_tags(path);
    tags.iter()
        .rev()
        .find_map(|tag| tag_system_color(tag.color))
        .or_else(|| {
            let label = ((finder_fs::flags::of(path) >> 1) & 0x7) as u8;
            tag_system_color(label)
        })
}

fn customized_glyph(id: &str, path: Option<&Path>, base: Glyph) -> Glyph {
    let pref = prefs::sidebar_icon(id);
    let color = match pref.as_ref().and_then(|p| p.color) {
        Some(c) => tag_system_color(c),
        None => path.and_then(folder_color),
    };
    if let Some(art) = pref.as_ref().and_then(|p| p.art.as_ref()) {
        match art {
            SidebarArt::Svg(svg) => {
                let svg = intern(svg);
                return match color {
                    Some(color) => Glyph::TintedSvg(svg, color),
                    None => Glyph::Svg(svg),
                };
            }
            SidebarArt::Symbol(name) if !name.is_empty() => {
                let name = intern(name);
                return match color {
                    Some(color) => Glyph::TintedSymbol(name, color),
                    None => Glyph::Symbol(name),
                };
            }
            SidebarArt::Emoji(emoji) if !emoji.is_empty() => {
                return Glyph::Emoji(intern(emoji));
            }
            _ => {}
        }
    }
    if let Some(path) = path {
        if let Some(svg) = finder_fs::folder_icon::read_svg(path) {
            prefs::adopt_sidebar_icon_art(id, SidebarArt::Svg(svg.clone()));
            let svg = intern(&svg);
            return match color {
                Some(color) => Glyph::TintedSvg(svg, color),
                None => Glyph::Svg(svg),
            };
        }
        match finder_fs::folder_icon::read(path) {
            Some(Decoration::Symbol(name)) if !name.is_empty() => {
                prefs::adopt_sidebar_icon_art(id, SidebarArt::Symbol(name.clone()));
                let name = intern(&name);
                return match color {
                    Some(color) => Glyph::TintedSymbol(name, color),
                    None => Glyph::Symbol(name),
                };
            }
            Some(Decoration::Emoji(emoji)) if !emoji.is_empty() => {
                prefs::adopt_sidebar_icon_art(id, SidebarArt::Emoji(emoji.clone()));
                return Glyph::Emoji(intern(&emoji));
            }
            _ if path.join("Icon\r").exists() => return Glyph::FileIcon(intern_path(path)),
            _ => {}
        }
    }
    match (base, color) {
        (Glyph::Symbol(name), Some(color)) => Glyph::TintedSymbol(name, color),
        (Glyph::SymbolFallback(name, fallback), Some(color)) => {
            Glyph::TintedSymbolFallback(name, fallback, color)
        }
        (Glyph::SymbolOr(name, art), Some(color)) => Glyph::TintedSymbolOr(name, art, color),
        (Glyph::Svg(svg), Some(color)) => Glyph::TintedSvg(svg, color),
        _ => base,
    }
}

fn glyph_of(path: &Path) -> Glyph {
    use Standard::*;
    let id = intern_path(path);
    if crate::remote::is_remote(id) {
        // A pinned folder on a server or the built-in Drive: nothing on disk to read.
        return customized_glyph(id, None, Glyph::Symbol("folder"));
    }
    let standard = [
        (Applications, APPLICATIONS),
        (Desktop, Glyph::Symbol("menubar.dock.rectangle")),
        (Documents, Glyph::Symbol("doc")),
        (Downloads, Glyph::Symbol("arrow.down.circle")),
        (Home, Glyph::Symbol("house")),
        (Movies, Glyph::Symbol("film")),
        (Music, Glyph::SymbolOr("music", "SidebarMusicFolder")),
        (Pictures, Glyph::Symbol("photo")),
    ];
    for (which, glyph) in standard {
        if finder_fs::volumes::standard(which).is_some_and(|it| it == path) {
            return customized_glyph(id, Some(path), glyph);
        }
    }
    if is_trash(id) {
        return customized_glyph(id, Some(path), Glyph::Symbol("trash"));
    }
    if let Some(volume) = crate::data::volume_at(id) {
        let (base, disk) = match (volume.network, volume.ejectable) {
            (true, _) => (server_glyph(volume.server.unwrap_or(volume.name)), None),
            (_, true) => (Glyph::Symbol("externaldrive"), Some(path)),
            _ => (Glyph::Symbol("internaldrive"), Some(path)),
        };
        return customized_glyph(id, disk, base);
    }
    let home = finder_fs::volumes::standard(Home).unwrap_or_default();
    let in_home = |leaf: &str| path == home.join(leaf);
    let base = match path.to_string_lossy().as_ref() {
        "/Applications" => APPLICATIONS,
        "/Applications/Utilities" => Glyph::Symbol("wrench.and.screwdriver.fill"),
        "/Library" | "/System/Library" => Glyph::Symbol("building.classical.columns"),
        "/Users" => Glyph::Symbol("person.crop.circle"),
        _ if in_home("Developer") => Glyph::Symbol("hammer"),
        _ if in_home("Public") => Glyph::Symbol("figure.walk.diamond"),
        _ if in_home("Library") => Glyph::Symbol("building.classical.columns"),
        _ if in_home("Applications") => APPLICATIONS,
        _ => pinned_glyph(path),
    };
    customized_glyph(id, Some(path), base)
}

/// Default SF Symbol name for previewing a sidebar row that has no local file icon.
pub(crate) fn preview_symbol(id: &str) -> &'static str {
    if id == crate::search::RECENTS {
        return "clock";
    }
    if id == crate::locations::AIRDROP {
        return "airdrop";
    }
    if id == crate::locations::NETWORK {
        return "network";
    }
    if id == crate::locations::COMPUTER {
        return intern(&crate::locations::computer_symbol());
    }
    if crate::remote::is_remote(id) {
        return match server_glyph(&crate::remote::host(id)) {
            Glyph::Symbol(name) | Glyph::SymbolFallback(name, _) => name,
            _ => "display",
        };
    }
    if is_trash(id) {
        return "trash";
    }
    if finder_fs::icloud::drive().is_some_and(|drive| drive == Path::new(id)) {
        return "icloud";
    }
    "folder"
}

fn pinned_title(path: &Path) -> String {
    let name = path
        .file_name()
        .unwrap_or(path.as_os_str())
        .to_string_lossy();
    match name.rsplit_once('.') {
        Some((stem, ext)) if ext.eq_ignore_ascii_case("app") || ext == "savedSearch" => {
            stem.to_owned()
        }
        _ => name.into_owned(),
    }
}

fn pinned_glyph(path: &Path) -> Glyph {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    match name.rsplit_once('.') {
        Some((_, ext)) if ext.eq_ignore_ascii_case("app") => APPLICATIONS,
        Some((_, "savedSearch")) => Glyph::Symbol("folder.badge.gearshape"),
        Some(_) if finder_fs::kind::is_package_name(&name) => Glyph::Symbol("questionmark.square"),
        _ => Glyph::Symbol("folder"),
    }
}

fn provider_glyph(root: Option<&Path>) -> Glyph {
    // A provider may name a symbol from its own bundle; resolve safely on the main thread.
    let named = root
        .and_then(finder_fs::sidebar::provider_symbol)
        .filter(|name| !name.is_empty());
    match named {
        Some(name) => Glyph::SymbolFallback(intern(&name), "externaldrive.badge.icloud"),
        None => Glyph::Symbol("externaldrive.badge.icloud"),
    }
}

// A symbol cached by another macOS release may not exist on this one; resolve safely on the main thread.
fn server_glyph(host: &str) -> Glyph {
    let symbol = server_symbol(host);
    Glyph::SymbolFallback(symbol, "display")
}

pub(crate) const GOOGLE_DRIVE_SYMBOL: &str = "triangle";

/// Crisp monochrome Google Drive triangle rendered as a macOS sidebar template icon.
const GOOGLE_DRIVE_SVG: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><path fill="black" d="M8.55 3.6L2.15 14.7L5.25 20.05L11.65 8.95Z"/><path fill="black" d="M9.45 3.6L15.45 3.6L21.85 14.7L15.85 14.7Z"/><path fill="black" d="M6.15 20.4L18.75 20.4L21.85 15.1L9.25 15.1Z"/></svg>"#;

/// Always there: clicking it connects (signing in the first time); connected, it ejects.
fn google_drive_row() -> Row {
    let connected = crate::remote::drive_root(crate::remote::DRIVE_ROW);
    Row {
        eject: connected.is_some(),
        drops: connected.is_some(),
        muted: true,
        ..row(
            connected.unwrap_or(crate::remote::DRIVE_ROW),
            "Google Drive",
            // Keyed to the row, not the session, so a custom icon outlives Eject.
            customized_glyph(crate::remote::DRIVE_ROW, None, Glyph::Svg(GOOGLE_DRIVE_SVG)),
        )
    }
}

fn listed_row(listed: Listed, location: bool) -> Option<Row> {
    use Special::*;
    let id = match (&listed.path, listed.special) {
        (Some(path), _) => intern_path(path),
        (None, Some(AirDrop)) => crate::locations::AIRDROP,
        (None, Some(Network)) => crate::locations::NETWORK,
        (None, Some(Computer)) => COMPUTER,
        _ => return None,
    };
    let glyph = match listed.special {
        Some(ICloudDrive) => {
            customized_glyph(id, listed.path.as_deref(), Glyph::Symbol("icloud"))
        }
        Some(FileProvider) => {
            let base = provider_glyph(listed.path.as_deref());
            customized_glyph(id, listed.path.as_deref(), base)
        }
        Some(AirDrop) => {
            customized_glyph(id, None, Glyph::SymbolOr("airdrop", "SidebarAirDrop"))
        }
        Some(Network) => customized_glyph(id, None, Glyph::Symbol("network")),
        Some(Trash) => customized_glyph(id, listed.path.as_deref(), Glyph::Symbol("trash")),
        Some(Computer) => customized_glyph(
            id,
            None,
            Glyph::Symbol(intern(&crate::locations::computer_symbol())),
        ),
        _ if listed.network => customized_glyph(
            id,
            None,
            server_glyph(listed.server.as_deref().unwrap_or(&listed.title)),
        ),
        _ if listed.ejectable => {
            customized_glyph(id, listed.path.as_deref(), Glyph::Symbol("externaldrive"))
        }
        None if location => {
            customized_glyph(id, listed.path.as_deref(), Glyph::Symbol("internaldrive"))
        }
        _ => glyph_of(Path::new(id)),
    };
    let title = match listed.special {
        Some(ICloudDrive | AirDrop | Network | Trash) => {
            finder_fs::words::say(&listed.title).into_owned()
        }
        Some(Computer) => crate::locations::computer_name().to_owned(),
        _ => listed.title,
    };
    Some(Row {
        eject: listed.ejectable,
        // Never stat: a row can name a share that stopped answering.
        drops: listed.path.is_some(),
        muted: location,
        server: listed.network && listed.special.is_none(),
        ..row(id, title, glyph)
    })
}

/// Finder titles a server with sharingd's name for it and sorts the servers by that title.
fn title_servers(locations: &mut [Listed]) {
    for listed in locations.iter_mut().filter(|listed| listed.network) {
        if let Some(name) = listed.server.as_deref().and_then(networked_name) {
            listed.title = name;
        }
    }
}

fn listed_rows(listed: Vec<Listed>, location: bool) -> Vec<Row> {
    listed
        .into_iter()
        .filter_map(|listed| listed_row(listed, location))
        .collect()
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Shown {
    Recents,
    Shared,
    Applications,
    Desktop,
    Documents,
    Downloads,
    Movies,
    Music,
    Pictures,
    ICloudDrive,
    CloudStorage,
    GoogleDrive,
    Home,
    Computer,
    HardDisks,
    ExternalDisks,
    Removable,
    AirDrop,
    Bonjour,
    Servers,
    Trash,
    RecentTags,
}

const FOLDERS: [(Shown, Standard); 7] = [
    (Shown::Applications, Standard::Applications),
    (Shown::Desktop, Standard::Desktop),
    (Shown::Documents, Standard::Documents),
    (Shown::Downloads, Standard::Downloads),
    (Shown::Movies, Standard::Movies),
    (Shown::Music, Standard::Music),
    (Shown::Pictures, Standard::Pictures),
];

fn key(shown: Shown) -> String {
    format!("ng.finder.sidebar.{shown:?}")
}

/// Finder's own list may name the account's folder rather than the fixture home's.
fn is_standard(listed: &Listed, which: Standard) -> bool {
    let Some(path) = listed.path.as_deref() else {
        return false;
    };
    let Some(standard) = finder_fs::volumes::standard(which) else {
        return false;
    };
    path == standard
        || which != Standard::Applications
            && path.file_name() == standard.file_name()
            && path.parent().and_then(Path::parent) == Some(Path::new("/Users"))
}

fn visibility(
    favourites: &[Listed],
    locations: &[Listed],
    volumes: &VolumeSettings,
) -> impl Fn(Shown) -> (bool, bool) {
    let special = |which| locations.iter().any(|listed| listed.special == Some(which));
    let [recents, shared] = finder_fs::sidebar::top_rows_shown();
    let [disks, external, media, servers] = volumes.shown;
    let folders = FOLDERS.iter().map(|&(shown, which)| {
        (
            shown,
            favourites.iter().any(|listed| is_standard(listed, which)),
        )
    });
    let recent_tags = prefs::setting_on("ShowRecentTags", true);
    let finder = [
        (Shown::Recents, recents),
        (Shown::Shared, shared),
        (Shown::ICloudDrive, special(Special::ICloudDrive)),
        (Shown::CloudStorage, volumes.cloud != Some(false)),
        (Shown::GoogleDrive, true),
        (Shown::Home, special(Special::Home)),
        (Shown::Computer, special(Special::Computer)),
        (Shown::HardDisks, disks),
        (Shown::ExternalDisks, external),
        (Shown::Removable, media),
        (Shown::AirDrop, special(Special::AirDrop)),
        (Shown::Bonjour, true),
        (Shown::Servers, servers),
        (Shown::Trash, special(Special::Trash)),
        (Shown::RecentTags, recent_tags),
    ];
    let all: Vec<(Shown, bool)> = folders.chain(finder).collect();
    move |shown| {
        let finder = all.iter().any(|&(it, on)| it == shown && on);
        (finder, prefs::setting_on(&key(shown), finder))
    }
}

pub(crate) fn shown_sections() -> Vec<(&'static str, Vec<(Shown, String, CheckState)>)> {
    let favourites = finder_fs::sidebar::listed_favorites();
    let locations = finder_fs::sidebar::listed_locations();
    let volumes = finder_fs::sidebar::volume_settings();
    let on = visibility(&favourites, &locations, &volumes);
    let [disks_mixed, external_mixed, media_mixed] = volumes.mixed;
    let row = |shown: Shown, title: String| {
        let mixed = match shown {
            Shown::HardDisks => disks_mixed,
            Shown::ExternalDisks => external_mixed,
            Shown::Removable => {
                media_mixed || on(shown).0 && prefs::has_entries("iOSDevicesExcludedFromSidebar")
            }
            Shown::CloudStorage => volumes.cloud.is_none(),
            _ => false,
        };
        let state = if mixed && !prefs::has_setting(&key(shown)) {
            CheckState::Mixed
        } else {
            on(shown).1.into()
        };
        (shown, title, state)
    };
    let home = finder_fs::volumes::standard(Standard::Home).unwrap_or_default();
    let computer = crate::locations::computer_name().to_owned();
    let said = |text: &str| finder_fs::words::say(text).into_owned();
    vec![
        (
            "",
            vec![
                row(Shown::Recents, said("Recents")),
                row(Shown::Shared, said("Shared")),
            ],
        ),
        (
            "Favorites",
            FOLDERS
                .iter()
                .map(|&(shown, which)| {
                    let path = finder_fs::volumes::standard(which).unwrap_or_default();
                    row(shown, finder_fs::name::of_path(&path))
                })
                .collect(),
        ),
        (
            "Locations",
            vec![
                row(Shown::ICloudDrive, said("iCloud Drive")),
                row(Shown::CloudStorage, said("Cloud Storage")),
                row(Shown::GoogleDrive, "Google Drive".into()),
                row(Shown::Home, finder_fs::name::of_path(&home)),
                row(Shown::Computer, computer),
                row(Shown::HardDisks, said("Hard disks")),
                row(Shown::ExternalDisks, said("External disks")),
                row(Shown::Removable, said("CDs, DVDs, and iOS Devices")),
                row(Shown::AirDrop, said("AirDrop")),
                row(Shown::Bonjour, said("Bonjour computers")),
                row(Shown::Servers, said("Connected servers")),
                row(Shown::Trash, said("Trash")),
            ],
        ),
        ("Tags", vec![row(Shown::RecentTags, said("Recent Tags"))]),
    ]
}

pub(crate) fn set_row_shown(shown: Shown, on: bool) {
    bump_sidebar_gen();
    prefs::set_setting_on(&key(shown), on);
    let Some(id) = on.then(|| row_id(shown)).flatten() else {
        return;
    };
    for group in [FAVOURITES, LOCATIONS] {
        let mut removed = prefs::removed(group);
        removed.retain(|gone| gone != id);
        prefs::set_removed(group, &strs(&removed));
    }
}

/// The row a settings checkbox stands for, so ticking it undoes "Remove from Sidebar".
fn row_id(shown: Shown) -> Option<&'static str> {
    let which = match shown {
        Shown::Recents => return Some(crate::search::RECENTS),
        Shown::AirDrop => return Some(crate::locations::AIRDROP),
        Shown::Bonjour => return Some(crate::locations::NETWORK),
        Shown::Computer => return Some(COMPUTER),
        Shown::GoogleDrive => return Some(crate::remote::DRIVE_ROW),
        Shown::Home => Standard::Home,
        Shown::Trash => Standard::Trash,
        _ => FOLDERS.iter().find(|(row, _)| *row == shown)?.1,
    };
    Some(intern_path(&finder_fs::volumes::standard(which)?))
}

pub(crate) fn tag_shown(id: &str) -> CheckState {
    let name = id.strip_prefix("tag:").unwrap_or(id);
    if prefs::removed(TAGS).iter().any(|gone| gone == id) {
        CheckState::Off
    } else if finder_fs::tags::recent()
        .iter()
        .any(|recent| recent == name)
    {
        CheckState::Mixed
    } else {
        CheckState::On
    }
}

pub(crate) fn show_tag_row(id: &str, on: bool) {
    bump_sidebar_gen();
    let mut removed = prefs::removed(TAGS);
    removed.retain(|gone| gone != id);
    if !on {
        removed.push(id.to_owned());
    }
    prefs::set_removed(TAGS, &strs(&removed));
}

fn trash_path() -> Option<PathBuf> {
    finder_fs::volumes::standard(Standard::Trash)
}

fn listed(title: String, path: Option<PathBuf>, special: Option<Special>) -> Listed {
    Listed {
        title,
        path,
        special,
        network: false,
        ejectable: false,
        server: None,
    }
}

pub(crate) fn groups() -> Vec<Group> {
    let mut favourites = finder_fs::sidebar::listed_favorites();
    let mut locations = finder_fs::sidebar::listed_locations();
    let on = visibility(
        &favourites,
        &locations,
        &finder_fs::sidebar::volume_settings(),
    );
    let shows = |shown| on(shown).1;
    for &(shown, which) in &FOLDERS {
        let here = |listed: &Listed| is_standard(listed, which);
        if !shows(shown) {
            favourites.retain(|listed| !here(listed));
        } else if !favourites.iter().any(here) {
            if let Some(path) = finder_fs::volumes::standard(which) {
                favourites.push(listed(finder_fs::name::of_path(&path), Some(path), None));
            }
        }
    }
    let wanted = |listed: &Listed| match listed.special {
        Some(Special::Home) => shows(Shown::Home),
        Some(Special::ICloudDrive) => shows(Shown::ICloudDrive),
        Some(Special::FileProvider) => shows(Shown::CloudStorage),
        Some(Special::AirDrop) => shows(Shown::AirDrop),
        Some(Special::Network) => shows(Shown::Bonjour),
        Some(Special::Trash) => shows(Shown::Trash),
        Some(Special::Computer) => shows(Shown::Computer),
        Some(_) => true,
        None if listed.network => shows(Shown::Servers),
        None if listed.ejectable => shows(Shown::ExternalDisks),
        None => shows(Shown::HardDisks),
    };
    let (finder_disks, finder_external, finder_servers) = (
        on(Shown::HardDisks).0,
        on(Shown::ExternalDisks).0,
        on(Shown::Servers).0,
    );
    let mounted = finder_fs::volumes::mounted();
    let hidden_volumes: Vec<Listed> = mounted
        .iter()
        .filter(|volume| match (volume.network, volume.ejectable) {
            (true, _) => false,
            (_, true) => !finder_external && shows(Shown::ExternalDisks),
            _ => !finder_disks && shows(Shown::HardDisks),
        })
        .map(|volume| Listed {
            ejectable: volume.ejectable,
            ..listed(volume.name.clone(), Some(volume.path.clone()), None)
        })
        .collect();
    let before_places = locations
        .iter()
        .position(|listed| matches!(listed.special, Some(Special::AirDrop | Special::Network)))
        .unwrap_or(locations.len());
    locations.splice(before_places..before_places, hidden_volumes);
    let before_network = |locations: &[Listed]| {
        locations
            .iter()
            .position(|listed| listed.special == Some(Special::Network))
            .unwrap_or(locations.len())
    };
    if !finder_servers && shows(Shown::Servers) {
        let servers =
            finder_fs::sidebar::server_rows(mounted.iter().filter(|volume| volume.network));
        let at = before_network(&locations);
        locations.splice(at..at, servers);
    }
    title_servers(&mut locations);
    let end = before_network(&locations);
    let start = locations[..end]
        .iter()
        .rposition(|listed| !listed.network)
        .map_or(0, |at| at + 1);
    locations[start..end].sort_by(|a, b| finder_fs::sort::name_cmp(&a.title, &b.title));
    let missing =
        |locations: &[Listed], which| !locations.iter().any(|listed| listed.special == Some(which));
    let home = finder_fs::volumes::standard(Standard::Home);
    if shows(Shown::Computer) && missing(&locations, Special::Computer) {
        locations.insert(0, listed("Computer".into(), None, Some(Special::Computer)));
    }
    if shows(Shown::ICloudDrive) && missing(&locations, Special::ICloudDrive) {
        let drive = finder_fs::icloud::drive();
        locations.insert(
            0,
            listed("iCloud Drive".into(), drive, Some(Special::ICloudDrive)),
        );
    }
    if shows(Shown::Home) && missing(&locations, Special::Home) {
        let at = locations
            .iter()
            .position(|listed| {
                !matches!(
                    listed.special,
                    Some(Special::ICloudDrive | Special::FileProvider)
                )
            })
            .unwrap_or(locations.len());
        let title = home
            .as_deref()
            .map(finder_fs::name::of_path)
            .unwrap_or_default();
        locations.insert(at, listed(title, home, Some(Special::Home)));
    }
    if shows(Shown::AirDrop) && missing(&locations, Special::AirDrop) {
        let at = locations
            .iter()
            .position(|listed| listed.network || listed.special == Some(Special::Network))
            .unwrap_or(locations.len());
        locations.insert(at, listed("AirDrop".into(), None, Some(Special::AirDrop)));
    }
    if shows(Shown::Trash) && missing(&locations, Special::Trash) {
        locations.push(listed("Trash".into(), trash_path(), Some(Special::Trash)));
    }
    locations.retain(wanted);
    let mut favourites = listed_rows(favourites, false);
    if shows(Shown::Recents) {
        favourites.insert(
            0,
            row(
                crate::search::RECENTS,
                finder_fs::words::say("Recents").into_owned(),
                customized_glyph(crate::search::RECENTS, None, Glyph::Symbol("clock")),
            ),
        );
    }
    let mut locations = listed_rows(locations, true);
    let google_drive = shows(Shown::GoogleDrive);
    if google_drive {
        // With the clouds: after iCloud Drive and any File Provider places.
        let cloud = |row: &Row| {
            finder_fs::icloud::drive().is_some_and(|drive| Path::new(row.id) == drive)
                || row.id.contains("/Library/CloudStorage/")
        };
        let at = locations.iter().rposition(cloud).map_or(0, |at| at + 1);
        locations.insert(at, google_drive_row());
    }
    if shows(Shown::Servers) {
        let end = locations
            .iter()
            .position(|row| row.id == crate::locations::NETWORK || is_trash(row.id))
            .unwrap_or(locations.len());
        let servers = crate::remote::servers().into_iter();
        let servers = servers.filter(|server| !(google_drive && crate::remote::is_drive(server.prefix)));
        let servers = servers.map(|server| Row {
            eject: true,
            drops: true,
            muted: true,
            server: true,
            ..row(
                server.path,
                server.title(),
                customized_glyph(server.path, None, server_glyph(server.known())),
            )
        });
        locations.splice(end..end, servers);
        let end = locations
            .iter()
            .position(|row| row.id == crate::locations::NETWORK || is_trash(row.id))
            .unwrap_or(locations.len());
        let start = locations[..end]
            .iter()
            .rposition(|row| !row.server)
            .map_or(0, |at| at + 1);
        locations[start..end].sort_by(|a, b| finder_fs::sort::name_cmp(&a.title, &b.title));
    }

    let recent = if shows(Shown::RecentTags) {
        Vec::new()
    } else {
        finder_fs::tags::recent()
    };
    let mut tags: Vec<Row> = crate::tags::all()
        .iter()
        .filter(|tag| !recent.contains(&tag.name))
        .map(|tag| Row {
            drops: true,
            muted: tag_system_color(tag.color).is_none(),
            ..row(
                intern(&format!("tag:{}", tag.name)),
                tag.name.clone(),
                Glyph::Tag(tag.color),
            )
        })
        .collect();
    tags.push(Row {
        muted: true,
        ..row(
            "tag:",
            finder_fs::words::say("All Tags…").into_owned(),
            Glyph::AllTags,
        )
    });
    let mut groups = vec![
        Group {
            id: FAVOURITES,
            title: "Favorites",
            rows: favourites,
        },
        Group {
            id: LOCATIONS,
            title: "Locations",
            rows: locations,
        },
        Group {
            id: TAGS,
            title: "Tags",
            rows: tags,
        },
    ];
    for group in &mut groups {
        let removed = prefs::removed(group.id);
        group
            .rows
            .retain(|row| !removed.iter().any(|gone| gone == row.id));
        for path in prefs::pinned(group.id).iter().map(PathBuf::from) {
            let id = intern_path(&path);
            // A server folder stays while its server is away (after a restart, say): clicking it
            // connects again.
            let server = crate::remote::is_remote(id);
            let folder = path.is_dir() || server;
            if !(folder || crate::smart::is_saved(id) && path.is_file())
                || group.rows.iter().any(|row| row.id == id)
            {
                continue;
            }
            group.rows.push(Row {
                drops: folder && (!server || crate::remote::is_connected(id)),
                ..row(id, pinned_title(&path), glyph_of(&path))
            });
        }
    }
    groups
}

pub(crate) fn pinned(id: &str) -> bool {
    [FAVOURITES, LOCATIONS]
        .iter()
        .any(|group| prefs::pinned(group).iter().any(|kept| kept == id))
}

fn arranged(kept: &[String], group: &Group) -> Vec<&'static str> {
    let mut rows: Vec<&'static str> = Vec::new();
    for kept in kept {
        let found = group.rows.iter().find(|row| row.id == kept);
        if let Some(row) = found.filter(|row| !rows.contains(&row.id)) {
            rows.push(row.id);
        }
    }
    for (at, row) in group.rows.iter().enumerate() {
        if !rows.contains(&row.id) {
            let after = group.rows[..at]
                .iter()
                .rev()
                .find_map(|before| rows.iter().position(|id| *id == before.id));
            rows.insert(after.map_or(0, |at| at + 1), row.id);
        }
    }
    rows
}

pub(crate) fn stored_rows(groups: &[Group]) -> Vec<Vec<&'static str>> {
    groups
        .iter()
        .map(|group| arranged(&prefs::sidebar_rows(group.id), group))
        .collect()
}

pub(crate) fn last_groups() -> Vec<Group> {
    LAST.with_borrow(Clone::clone)
}

pub(crate) fn remember(groups: &[Group]) {
    LAST.set(groups.to_vec());
}

pub(crate) fn reload_sidebars(cx: &mut App) {
    let gen = bump_sidebar_gen();
    let windows: Vec<_> = cx
        .windows()
        .into_iter()
        .filter_map(|window| window.downcast::<FinderDemo>())
        .collect();
    cx.spawn(async move |cx| {
        let groups = cx
            .background_executor()
            .spawn(async { objc2::rc::autoreleasepool(|_| groups()) })
            .await;
        if sidebar_gen() != gen {
            return;
        }
        for window in windows {
            let groups = groups.clone();
            window
                .update(cx, |this, _, cx| {
                    this.sidebar_took(groups);
                    cx.notify();
                })
                .ok();
        }
    })
    .detach();
}

impl FinderDemo {
    pub(crate) fn sidebar_row_title(&self, id: &str) -> Option<SharedString> {
        self.sidebar_groups
            .iter()
            .flat_map(|group| group.rows.iter())
            .find(|row| row.id == id)
            .map(|row| row.title.clone())
    }

    fn sidebar_items(&self) -> Vec<SidebarItem> {
        let drive_connecting = crate::remote::is_drive_connecting();
        self.sidebar_groups
            .iter()
            .zip(&self.sidebar_rows)
            .map(|(group, order)| {
                sidebar_group(group.id, finder_fs::words::say(group.title).into_owned()).children(
                    order.iter().filter_map(|wanted| {
                        let row = group.rows.iter().find(|row| row.id == *wanted)?;
                        let is_drive_root = row.id == crate::remote::DRIVE_ROW
                            || (crate::remote::is_drive(row.id) && crate::remote::is_root(row.id));
                        let progress = if is_drive_root && drive_connecting {
                            Some(-1.0)
                        } else {
                            crate::drive_sync::sidebar_progress_for(row.id)
                        };
                        Some(
                            sidebar_item(row.id, row.title.clone())
                                .icon(row.glyph.icon())
                                .progress(progress)
                                .ejectable(row.eject)
                                .accepts_drops(row.drops)
                                .muted(row.muted),
                        )
                    }),
                )
            })
            .collect()
    }

    fn refresh_sidebar(&mut self) {
        self.sidebar_took(groups());
    }

    pub(crate) fn sidebar_took(&mut self, groups: Vec<Group>) {
        self.sidebar_rows = stored_rows(&groups);
        remember(&groups);
        self.sidebar_groups = groups;
        self.update_sidebar();
        self.sidebar_follow();
    }

    pub(crate) fn update_sidebar(&self) {
        let Some(sidebar) = &self.sidebar else {
            return;
        };
        sidebar.update(&self.sidebar_items());
        for group in &self.sidebar_groups {
            sidebar.set_expanded(group.id, !self.closed_sections.contains(&group.id));
        }
    }

    /// Asks the next frame to highlight the shown location again.
    pub(crate) fn sidebar_follow(&self) {
        self.sidebar_shown.set(None);
    }

    /// Highlights `target`, the active pane's location, when it changed.
    pub(crate) fn sidebar_follow_to(&self, target: &'static str) {
        if self.sidebar_shown.get() == Some(target) {
            return;
        }
        self.sidebar_shown.set(Some(target));
        let Some(sidebar) = &self.sidebar else {
            return;
        };
        let shown = self
            .sidebar_groups
            .iter()
            .zip(&self.sidebar_rows)
            .any(|(group, rows)| {
                !self.closed_sections.contains(&group.id) && rows.contains(&target)
            });
        sidebar.set_selected(shown.then_some(target));
    }

    /// Shows what a sidebar row names in this pane.
    pub(crate) fn sidebar_picked(
        &mut self,
        id: &Option<SharedString>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match id.as_deref() {
            Some(path)
                if crate::remote::is_remote(path)
                    && path != crate::remote::DRIVE_ROW
                    && !crate::remote::is_connected(path) =>
            {
                self.reconnect_to(intern(path), window, cx)
            }
            Some(path)
                if path.starts_with('/')
                    || crate::locations::is_location(path)
                    || crate::remote::is_remote(path) =>
            {
                self.go(intern(path), window, cx)
            }
            Some(tag) if tag.starts_with("tag:") => self.show_tag(intern(tag), window, cx),
            Some(crate::search::RECENTS) => self.show_tag(crate::search::RECENTS, window, cx),
            _ => {}
        }
    }

    fn section_toggled(&mut self, toggled: &SidebarExpand) {
        let Some(&(group, key)) = SECTIONS.iter().find(|(id, _)| *id == toggled.id.as_ref()) else {
            return;
        };
        self.closed_sections.retain(|closed| *closed != group);
        prefs::set_setting_on(key, toggled.expanded);
        if toggled.expanded {
            self.sidebar_follow();
        } else {
            self.closed_sections.push(group);
        }
    }

    pub(crate) fn sync_sidebar(&mut self) {
        let Some(sidebar) = &self.sidebar else {
            return;
        };
        let hidden = sidebar.is_collapsed();
        if hidden != self.sidebar_hidden {
            self.sidebar_hidden = hidden;
            prefs::set_shows_sidebar(!hidden);
        }
        if let Some(width) = sidebar.take_sidebar_resize() {
            prefs::set_sidebar_width(f32::from(width));
        }
    }

    pub(crate) fn install(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.sidebar_hidden = !prefs::shows_sidebar();
        let sidebar = NativeSidebar::install(
            window,
            cx,
            SidebarOptions {
                thickness: px(prefs::sidebar_width().unwrap_or(SIDEBAR_W)),
                min_thickness: px(158.),
                max_thickness: px(0.),
                content_min_thickness: px(crate::preview::LIST_MIN_W),
                collapsed: self.sidebar_hidden,
                expand_groups: false,
                reorderable: true,
                backdrop: Some(Material::Card),
                edge_rule: true,
                ..SidebarOptions::default()
            },
        );
        sidebar.on_select(cx.listener(|this, id: &Option<SharedString>, window, cx| {
            // On a split window the pane used last takes the sidebar's pick.
            if let Some(peer) = this.peer.clone().filter(|_| this.peer_active) {
                peer.update(cx, |peer, cx| peer.sidebar_picked(id, window, cx));
                if let Some(sidebar) = &this.sidebar {
                    sidebar.focus_content();
                }
                let focus = peer.read(cx).focus.clone();
                window.focus(&focus, cx);
                cx.notify();
                return;
            }
            this.sidebar_picked(id, window, cx);
            if let Some(sidebar) = &this.sidebar {
                sidebar.focus_content();
            }
            window.focus(&this.focus, cx);
        }));
        sidebar.on_reorder(cx.listener(|this, moved: &SidebarMove, _, cx| {
            this.reorder(moved);
            reload_sidebars(cx);
        }));
        sidebar.on_drop_paths(cx.listener(|this, dropped: &SidebarDrop, _, cx| {
            match dropped.onto.as_deref() {
                Some(onto) if onto.starts_with("tag:") => {
                    this.tag_dropped(&onto["tag:".len()..], &dropped.paths, cx)
                }
                Some(onto) if Some(Path::new(onto)) == trash_path().as_deref() => {
                    this.run_op(Op::Trash(dropped.paths.clone()), After::Nothing, cx)
                }
                Some(onto) => {
                    let keys: Vec<SharedString> = dropped
                        .paths
                        .iter()
                        .map(|path| SharedString::from(path.to_string_lossy().into_owned()))
                        .collect();
                    this.drop_into(intern(onto), &keys, cx);
                }
                None => this.pin(dropped, cx),
            }
            cx.notify();
        }));
        sidebar.on_eject(cx.listener(|this, id: &SharedString, window, cx| {
            this.eject(id, window, cx);
        }));
        sidebar.on_expand(cx.listener(|this, toggled: &SidebarExpand, _, _| {
            this.section_toggled(toggled);
        }));
        let demo = cx.entity().downgrade();
        sidebar.on_menu(
            |id| crate::menus::sidebar(id).entries,
            move |id, index, window, cx| {
                let Some(&act) = crate::menus::sidebar(id).acts.get(index) else {
                    return;
                };
                demo.update(cx, |this: &mut FinderDemo, cx| {
                    this.run_menu(act, window, cx)
                })
                .ok();
            },
        );
        self.sidebar = Some(sidebar);
        self.update_sidebar();
        self.sidebar_follow();
        self.retitle(window);
        window.focus(&self.focus, cx);
        self.warm_icons();
    }

    pub(crate) fn remove_from_sidebar(&mut self, id: &str, cx: &mut Context<Self>) {
        bump_sidebar_gen();
        let mut unpinned = false;
        for group in [FAVOURITES, LOCATIONS] {
            let pinned = prefs::pinned(group);
            let keep: Vec<&str> = pinned
                .iter()
                .map(String::as_str)
                .filter(|kept| *kept != id)
                .collect();
            if keep.len() != pinned.len() {
                prefs::set_pinned(group, &keep);
                unpinned = true;
            }
        }
        let is_drive_root = id == crate::remote::DRIVE_ROW
            || (crate::remote::is_drive(id) && crate::remote::is_root(id));
        if is_drive_root && !unpinned {
            set_row_shown(Shown::GoogleDrive, false);
            let mut removed = prefs::removed(LOCATIONS);
            if !removed.iter().any(|gone| gone == crate::remote::DRIVE_ROW) {
                removed.push(crate::remote::DRIVE_ROW.to_owned());
                prefs::set_removed(LOCATIONS, &strs(&removed));
            }
        } else if !unpinned {
            for group in &self.sidebar_groups {
                if group.rows.iter().any(|row| row.id == id) {
                    let mut removed = prefs::removed(group.id);
                    if !removed.iter().any(|gone| gone == id) {
                        removed.push(id.to_owned());
                        prefs::set_removed(group.id, &strs(&removed));
                    }
                }
            }
        }
        for group in &mut self.sidebar_groups {
            group.rows.retain(|row| row.id != id);
        }
        for rows in &mut self.sidebar_rows {
            rows.retain(|row| *row != id);
        }
        self.update_sidebar();
        reload_sidebars(cx);
    }

    fn reorder(&mut self, moved: &SidebarMove) {
        bump_sidebar_gen();
        let Some(group) = moved.parent.as_ref().and_then(|parent| {
            self.sidebar_groups
                .iter()
                .position(|group| group.id == parent.as_ref())
        }) else {
            return;
        };
        let rows = &mut self.sidebar_rows[group];
        let Some(from) = rows.iter().position(|id| *id == moved.id.as_ref()) else {
            return;
        };
        let id = rows.remove(from);
        rows.insert(moved.index.min(rows.len()), id);
        self.store_rows(group);
    }

    fn tag_dropped(&mut self, tag: &str, paths: &[PathBuf], cx: &mut Context<Self>) {
        let Some(tag) = crate::tags::all().iter().find(|it| it.name == tag).cloned() else {
            return;
        };
        let add = [tag];
        crate::tags::retag(
            paths.to_vec(),
            move |paths| {
                for path in paths {
                    finder_fs::tags::apply(std::slice::from_ref(path), &add, &[]).ok();
                }
            },
            cx,
        );
    }

    fn pin(&mut self, dropped: &SidebarDrop, cx: &mut Context<Self>) {
        let Some(at) = self.sidebar_groups.iter().position(|it| {
            matches!(it.id, FAVOURITES | LOCATIONS) && it.id == dropped.group.as_ref()
        }) else {
            return;
        };
        let folders: Vec<&'static str> = dropped
            .paths
            .iter()
            .filter(|path| {
                let id = path.to_string_lossy();
                path.is_dir() || crate::smart::is_saved(&id) || self.is_server_folder(&id)
            })
            .map(|path| intern_path(path))
            .collect();
        if folders.is_empty() {
            return;
        }
        let group = self.sidebar_groups[at].id;
        bump_sidebar_gen();
        let mut pinned = prefs::pinned(group);
        for id in &folders {
            if !pinned.iter().any(|kept| kept == id) {
                pinned.push((*id).to_owned());
            }
        }
        prefs::set_pinned(group, &strs(&pinned));
        let removed = prefs::removed(group);
        let back: Vec<&str> = removed
            .iter()
            .map(String::as_str)
            .filter(|gone| !folders.iter().any(|id| id == gone))
            .collect();
        if back.len() != removed.len() {
            prefs::set_removed(group, &back);
        }
        self.refresh_sidebar();
        let rows = &mut self.sidebar_rows[at];
        let mut index = dropped.index.min(rows.len());
        for id in folders {
            if let Some(from) = rows.iter().position(|row| *row == id) {
                rows.remove(from);
                index -= usize::from(from < index);
            }
            index = index.min(rows.len());
            rows.insert(index, id);
            index += 1;
        }
        self.store_rows(at);
        self.update_sidebar();
        reload_sidebars(cx);
    }

    /// A folder on a connected server or the built-in Google Drive, as listed.
    fn is_server_folder(&self, id: &str) -> bool {
        crate::remote::is_remote(id)
            && (crate::drive::is_folder(Path::new(id))
                || split_key(id)
                    .and_then(|(dir, _)| self.remote_row(dir, id))
                    .is_some_and(|row| row.opens.is_some()))
    }

    pub(crate) fn add_to_sidebar(&mut self, cx: &mut Context<Self>) {
        let paths = self.paths();
        self.pin_favourite(paths, cx);
    }

    pub(crate) fn pin_favourite(&mut self, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        if paths.is_empty() {
            return;
        }
        let index = self
            .sidebar_groups
            .iter()
            .position(|group| group.id == FAVOURITES)
            .map_or(0, |at| self.sidebar_rows[at].len());
        self.pin(
            &SidebarDrop {
                paths,
                group: FAVOURITES.into(),
                index,
                onto: None,
            },
            cx,
        );
    }

    fn store_rows(&self, group: usize) {
        prefs::set_sidebar_rows(self.sidebar_groups[group].id, &self.sidebar_rows[group]);
    }

    pub(crate) fn eject(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        if crate::remote::is_remote(id) {
            self.eject_remote(id, cx);
            return;
        }
        // A server's row stands for every share mounted from it, as in Finder.
        let mounted = finder_fs::volumes::mounted();
        let server = mounted
            .iter()
            .find(|volume| volume.path == Path::new(id))
            .and_then(|volume| volume.server.clone());
        let shares: Vec<String> = match server {
            Some(server) => mounted
                .iter()
                .filter(|volume| {
                    volume
                        .server
                        .as_deref()
                        .is_some_and(|known| same_host(known, &server))
                })
                .map(|volume| volume.path.to_string_lossy().into_owned())
                .collect(),
            None => vec![id.to_owned()],
        };
        let (sent, refusals) = channel();
        for share in &shares {
            let sent = sent.clone();
            let at = share.clone();
            let refused = RcBlock::new(move |error: *mut NSError| {
                let error = unsafe { error.as_ref() };
                sent.send(error.map(|error| {
                    let key = unsafe { NSFileManagerUnmountDissentingProcessIdentifierErrorKey };
                    let holder = (error.userInfo().objectForKey(key))
                        .and_then(|pid| pid.downcast::<NSNumber>().ok())
                        .map(|pid| pid.intValue());
                    Refused {
                        share: at.clone(),
                        text: error.localizedDescription().to_string(),
                        holder,
                    }
                }))
                .ok();
            });
            let url = NSURL::fileURLWithPath(&NSString::from_str(share));
            unsafe {
                NSFileManager::defaultManager().unmountVolumeAtURL_options_completionHandler(
                    &url,
                    NSFileManagerUnmountOptions::empty(),
                    &refused,
                )
            };
        }
        let left = is_volume_root(id);
        let id = id.to_string();
        // Unmounting, then reading every volume's capacity, waits on any share that stopped answering.
        cx.spawn_in(window, async move |this, cx| {
            let (refused, groups) = cx
                .background_executor()
                .spawn(async move {
                    let refused = refusals.iter().take(shares.len()).flatten().next();
                    crate::data::refresh_volumes();
                    (refused, groups())
                })
                .await;
            this.update_in(cx, |this, window, cx| {
                this.sidebar_took(groups);
                let ejected = refused.is_none();
                match refused {
                    Some(refused) if refused.holder.is_some() && this.host.is_some() => {
                        this.ask_force_eject(refused, cx)
                    }
                    Some(refused) => this.complain(&refused.text),
                    None => {}
                }
                if left && ejected && Path::new(this.here()).starts_with(&id) {
                    if let Some(home) = finder_fs::volumes::standard(Standard::Home) {
                        this.go(intern_path(&home), window, cx);
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn ask_force_eject(&mut self, refused: Refused, cx: &mut Context<Self>) {
        let Some(mtm) = MainThreadMarker::new() else {
            return;
        };
        let name = crate::data::volume_at(&refused.share).map_or_else(
            || {
                Path::new(&refused.share)
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned()
            },
            |volume| volume.name.to_owned(),
        );
        let app = (refused.holder)
            .and_then(NSRunningApplication::runningApplicationWithProcessIdentifier)
            .and_then(|app| app.localizedName());
        let text = match app {
            Some(app) => format!(
                "The volume \u{201c}{name}\u{201d} wasn\u{2019}t ejected because \u{201c}{app}\u{201d} is using it."
            ),
            None => format!(
                "The volume \u{201c}{name}\u{201d} wasn\u{2019}t ejected because one or more programs may be using it."
            ),
        };
        let alert = NSAlert::new(mtm);
        alert.setMessageText(&NSString::from_str(&text));
        alert.setInformativeText(&NSString::from_str(
            "Quit the app and try again, or force it to eject. An app still writing to the volume can lose data.",
        ));
        alert.addButtonWithTitle(&NSString::from_str("Cancel"));
        alert.addButtonWithTitle(&NSString::from_str("Force Eject"));
        let share = refused.share;
        self.sheet(&alert, NSAlertSecondButtonReturn, cx, move |this, cx| {
            this.force_eject(share.clone(), cx)
        });
    }

    fn force_eject(&mut self, share: String, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let (forced, groups) = cx
                .background_executor()
                .spawn(async move {
                    let forced = finder_fs::volumes::force_unmount(Path::new(&share));
                    crate::data::refresh_volumes();
                    (forced, groups())
                })
                .await;
            this.update(cx, |this, cx| {
                this.sidebar_took(groups);
                if let Err(error) = forced {
                    this.complain(&error.to_string());
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }
}

struct Refused {
    share: String,
    text: String,
    holder: Option<i32>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn customized_glyph_reads_symbol_color_and_emoji() {
        let dir = std::env::temp_dir().join(format!(
            "founder-sidebar-custom-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let id = intern_path(&dir);
        // Plain folder keeps base glyph.
        assert_eq!(
            customized_glyph(id, Some(&dir), Glyph::Symbol("folder")),
            Glyph::Symbol("folder")
        );

        // Custom SF symbol without color.
        finder_fs::folder_icon::write(&dir, Some(&Decoration::Symbol("water.waves".into())))
            .unwrap();
        assert_eq!(
            customized_glyph(id, Some(&dir), Glyph::Symbol("folder")),
            Glyph::Symbol("water.waves")
        );

        // Custom SF symbol + FinderInfo color label (Green = 2 -> bits 0x0004).
        finder_fs::flags::set(&dir, 2 << 1, true).unwrap();
        assert_eq!(
            customized_glyph(id, Some(&dir), Glyph::Symbol("folder")),
            Glyph::TintedSymbol("water.waves", SystemColor::SystemGreen)
        );

        // Color only (clear custom symbol) tints base folder glyph.
        finder_fs::folder_icon::write(&dir, None).unwrap();
        prefs::set_sidebar_icon_art(id, None);
        assert_eq!(
            customized_glyph(id, Some(&dir), Glyph::Symbol("folder")),
            Glyph::TintedSymbol("folder", SystemColor::SystemGreen)
        );

        // Custom emoji overrides icon.
        finder_fs::folder_icon::write(&dir, Some(&Decoration::Emoji("🚀".into()))).unwrap();
        prefs::set_sidebar_icon_art(id, None);
        assert_eq!(
            customized_glyph(id, Some(&dir), Glyph::Symbol("folder")),
            Glyph::Emoji("🚀")
        );

        // Custom SVG picks up folder color as TintedSvg and clears previous decoration.
        let svg = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><circle cx="12" cy="12" r="8"/></svg>"#;
        finder_fs::folder_icon::write_svg(&dir, Some(svg)).unwrap();
        prefs::set_sidebar_icon_art(id, None);
        assert_eq!(
            customized_glyph(id, Some(&dir), Glyph::Symbol("folder")),
            Glyph::TintedSvg(intern(svg), SystemColor::SystemGreen)
        );
        // Clearing decoration also clears SVG.
        finder_fs::folder_icon::write(&dir, None).unwrap();
        prefs::set_sidebar_icon_art(id, None);
        assert_eq!(
            customized_glyph(id, Some(&dir), Glyph::Symbol("folder")),
            Glyph::TintedSymbol("folder", SystemColor::SystemGreen)
        );

        // SymbolOr fallback resource can also be tinted when a color tag is set.
        assert_eq!(
            customized_glyph(id, Some(&dir), APPLICATIONS),
            Glyph::TintedSymbolOr("appstore", "SidebarApplicationsFolder", SystemColor::SystemGreen)
        );

        // App-side sidebar override works for virtual items (no disk path) and overrides Icon\r.
        let virtual_id = intern(&format!("test-virtual-{}", std::process::id()));
        assert_eq!(
            customized_glyph(virtual_id, None, Glyph::Symbol("clock")),
            Glyph::Symbol("clock")
        );
        prefs::set_sidebar_icon_art(virtual_id, Some(SidebarArt::Symbol("sparkles".into())));
        prefs::set_sidebar_icon_color(virtual_id, Some(4));
        assert_eq!(
            customized_glyph(virtual_id, None, Glyph::Symbol("clock")),
            Glyph::TintedSymbol("sparkles", SystemColor::SystemBlue)
        );
        // Clearing color & art restores default virtual glyph and removes entry cleanly.
        prefs::set_sidebar_icon_art(virtual_id, None);
        prefs::set_sidebar_icon_color(virtual_id, None);
        assert_eq!(
            customized_glyph(virtual_id, None, Glyph::Symbol("clock")),
            Glyph::Symbol("clock")
        );

        prefs::set_sidebar_icon_art(id, None);
        prefs::set_sidebar_icon_color(id, None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn sidebar_menus_expose_customize_and_remove_for_favorites_and_locations() {
        for group in groups() {
            if group.id == TAGS {
                continue;
            }
            for r in &group.rows {
                let menu = crate::menus::sidebar(&SharedString::new_static(r.id));
                let has_customize = menu.acts.iter().any(|act| {
                    matches!(
                        act,
                        crate::menus::Act::CustomizeFolder(target)
                            if *target == r.id
                                || (crate::remote::is_drive(r.id)
                                    && crate::remote::is_root(r.id)
                                    && *target == crate::remote::DRIVE_ROW)
                    )
                });
                let has_remove = menu
                    .acts
                    .iter()
                    .any(|act| matches!(act, crate::menus::Act::RemoveFromSidebar(target) if *target == r.id));
                assert_eq!(menu.entries.len(), menu.acts.len(), "mismatch for {}", r.id);
                assert!(has_customize, "missing Customize act for {} ({})", r.title, r.id);
                assert!(has_remove, "missing RemoveFromSidebar act for {} ({})", r.title, r.id);
            }
        }

        // Pinned remote subfolder (e.g. a Google Drive folder pinned under Favorites) must expose
        // Remove from Sidebar and Customize Icon keyed to the subfolder, not Eject Google Drive.
        let pinned_drive_folder = "gdrive://user@example.com/My Drive/ForgeGUI Drive";
        let menu = crate::menus::sidebar(&SharedString::new_static(pinned_drive_folder));
        assert!(
            menu.acts.iter().any(|act| matches!(act, crate::menus::Act::RemoveFromSidebar(t) if *t == pinned_drive_folder)),
            "pinned remote folder must offer Remove from Sidebar"
        );
        assert!(
            menu.acts.iter().any(|act| matches!(act, crate::menus::Act::CustomizeFolder(t) if *t == pinned_drive_folder)),
            "pinned remote folder must customize its own icon"
        );
        assert!(
            !menu.acts.iter().any(|act| matches!(act, crate::menus::Act::Eject(_) | crate::menus::Act::SignOutDrive(_))),
            "pinned remote subfolder must not show Eject or Sign Out"
        );
    }
}
