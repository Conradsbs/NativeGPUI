//! Real AppKit controls, window chrome, sidebars, menus and macOS 26 liquid glass hosted inside a GPUI window.
//! GPUI owns layout; macOS owns the pixels Apple redraws between releases.

#![cfg(target_os = "macos")]
#![deny(unsafe_op_in_unsafe_fn)]

mod bridge;
mod chrome;
mod services;
mod system;

pub mod controls;
pub mod materials;
pub mod quicklook;
pub mod surfaces;

pub use bridge::appkit::{fitting_size, fitting_size_keyed, focus_gpui};
pub use bridge::host::{
    ControlSize, Layer, NativeDispatch, NativeHandler, NativeHost, NativeRead, NativeValue, Slot,
    Target, ValueKind, element_key, wire,
};
pub use bridge::menus::{
    MenuCommand, MenuSection, TextCommand, add_menu, extend_menu, install_menus, on_menu_enabled,
    on_menu_state, on_menu_title, prepend_menu, replace_about_row, replace_edit_rows, set_menu,
};
pub use bridge::root::{
    NativeCached, NativeOpacity, NativeRoot, native_cached, native_opacity, native_root,
    window_options,
};
pub use chrome::sidebar::*;
pub use chrome::tabs::{add_tab, no_window_tabs, set_trailing_inset, tab_bar_height, window_tabs};
pub use chrome::window_chrome::*;
pub use chrome::{sidebar, window_chrome};
pub use controls::*;
pub use gpui_macos::drop_allows_move;
pub use materials::*;
pub use quicklook::*;
pub use services::services_selection;
pub use surfaces::*;
pub use system::glyphs;
pub use system::thumbnails;
pub use system::tokens;
pub use system::wording::set_wording;
