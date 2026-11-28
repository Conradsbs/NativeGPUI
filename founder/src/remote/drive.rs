//! Google Drive inside the app: the sidebar row, signing in through the browser, and the bits
//! where Drive differs from an SFTP server (web-only Google Docs, Drive's own trash).
//!
//! A kept sign-in is in the server list from launch, like a disk that is simply there: sidebar
//! pins and restored tabs open without a connect step. Nothing runs for it in between: no
//! daemon, no File Provider, no polling; a folder is read when a window shows it.

use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use block2::RcBlock;
use finder_gdrive::{Client, Drive, SIGNED_OUT, keychain};
use finder_sftp::Error;
use gpui::{AnyWindowHandle, App, AppContext as _, Context, Window};
use objc2::MainThreadMarker;
use objc2::rc::Retained;
use objc2_app_kit::{NSAlert, NSModalResponse, NSWindow};
use objc2_foundation::{NSRunLoop, NSString};
use parking_lot::Mutex;

use super::{Connected, DRIVE_SCHEME, Remote, SERVERS, Then, connected, shelf, split};
use crate::app::FinderDemo;
use crate::data::{Row, intern};

/// The sidebar row's id while no Drive is connected: clicking it connects or signs in.
pub(crate) const DRIVE_ROW: &str = DRIVE_SCHEME;

/// The signed-in account and its My Drive's id: neither is secret, and with them the Drive is
/// there at launch without reading the Keychain or asking Google anything.
const ACCOUNT: &str = "ng.finder.drive.account";
const ROOT: &str = "ng.finder.drive.root";
/// Builds before these keys kept only the Keychain item: it is looked for once.
const LOOKED: &str = "ng.finder.drive.looked";

static CONNECTING: AtomicBool = AtomicBool::new(false);
static PENDING_TARGET: Mutex<Option<&'static str>> = Mutex::new(None);

pub(crate) fn is_drive_connecting() -> bool {
    CONNECTING.load(Ordering::Acquire)
}

/// The OAuth client registered for cbx finder ("Desktop app" type), baked in at build time
/// (bundle.sh reads it from ~/.config/cbx-finder/google-oauth.env) so it stays out of the repo.
/// Google documents that an installed app's secret isn't confidential; PKCE guards each sign-in.
const CLIENT_ID: &str = match option_env!("CBX_GDRIVE_CLIENT_ID") {
    Some(id) => id,
    None => "",
};
const CLIENT_SECRET: &str = match option_env!("CBX_GDRIVE_CLIENT_SECRET") {
    Some(secret) => secret,
    None => "",
};

fn client() -> Client {
    let pick = |env: &str, default: &str| {
        std::env::var(env)
            .ok()
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| default.to_owned())
    };
    Client::new(
        &pick("CBX_GDRIVE_CLIENT_ID", CLIENT_ID),
        &pick("CBX_GDRIVE_CLIENT_SECRET", CLIENT_SECRET),
    )
}

pub(crate) fn is_drive(id: &str) -> bool {
    id.starts_with(DRIVE_SCHEME)
}

/// Where the connected Drive opens: its My Drive.
pub(crate) fn drive_root(id: &str) -> Option<&'static str> {
    let prefix = split(id).0;
    (SERVERS.read().iter())
        .find(|server| is_drive(server.prefix) && (id == DRIVE_ROW || server.prefix == prefix))
        .map(|server| server.path)
}

fn drive_of(id: &str) -> Option<Drive> {
    connected(id)?.server.drive().cloned()
}

/// The Drive id and folder-ness of a native Drive item the app has listed; `None` elsewhere.
pub(crate) fn drive_item(path: &str) -> Option<(String, bool)> {
    is_drive(path).then(|| drive_of(path)?.known(split(path).1))?
}

/// The Google account a native Drive item belongs to.
pub(crate) fn drive_account(path: &str) -> Option<String> {
    is_drive(path).then(|| drive_of(path).map(|drive| drive.account().to_owned()))?
}

/// Google Docs, Sheets and Slides read as what they are, not as unknown `.gdoc` files.
pub(super) fn dressed(row: Arc<Row>) -> Arc<Row> {
    match finder_gdrive::native_kind(&row.name) {
        Some(kind) if row.opens.is_none() => {
            let mut row = (*row).clone();
            row.kind = kind.into();
            row.size = "--".into();
            Arc::new(row)
        }
        _ => row,
    }
}

/// Lands the session in the server list: `gdrive://<account>/My Drive`.
fn register(drive: Drive) -> &'static str {
    let prefix = intern(&format!("{DRIVE_SCHEME}{}", drive.account()));
    let path = intern(&format!("{prefix}{}", drive.home()));
    let mut servers = SERVERS.write();
    if let Some(known) = servers.iter().find(|server| server.prefix == prefix) {
        drive.disconnect();
        return known.path;
    }
    servers.push(Connected {
        prefix,
        path,
        host: intern("Google Drive"),
        name: Some(intern("Google Drive")),
        server: Remote::Drive(drive),
        uid: None,
    });
    path
}

fn open_in_browser(url: &str) -> bool {
    Command::new("/usr/bin/open")
        .arg(url)
        .status()
        .is_ok_and(|status| status.success())
}

/// The session for a kept sign-in: made without a request, the token read when first needed.
fn kept(client: Client, account: &str) -> Drive {
    let root = crate::prefs::setting_text(ROOT).filter(|_| {
        crate::prefs::setting_text(ACCOUNT).as_deref() == Some(account)
    });
    let named = account.to_owned();
    Drive::kept(client, account, root, move || keychain::find(&named))
}

/// Notes who is signed in, for the next launch.
fn remember(drive: &Drive) {
    crate::prefs::set_setting_text(ACCOUNT, drive.account());
    crate::prefs::set_setting_on(LOOKED, true);
    if let Some(root) = drive.known_root() {
        crate::prefs::set_setting_text(ROOT, root);
    }
}

fn forget_sign_in(account: &str) {
    let defaults = crate::prefs::defaults();
    for key in [ACCOUNT, ROOT] {
        defaults.removeObjectForKey(&NSString::from_str(key));
    }
    keychain::forget(account);
}

/// At launch: a kept sign-in becomes a connected Drive at once, so the sidebar row, pinned
/// folders and restored tabs just open. One small request then warms the connection and the
/// token off the main thread; without a network the Drive still shows what it last held.
pub(crate) fn restore_drive(cx: &mut App) {
    let client = client();
    if client.id.is_empty() {
        return;
    }
    let mut account = crate::prefs::setting_text(ACCOUNT).filter(|account| !account.is_empty());
    if account.is_none() && !crate::prefs::setting_on(LOOKED, false) {
        account = keychain::accounts().into_iter().next();
        crate::prefs::set_setting_on(LOOKED, true);
        if let Some(account) = &account {
            crate::prefs::set_setting_text(ACCOUNT, account);
        }
    }
    let Some(account) = account else {
        return;
    };
    let drive = kept(client, &account);
    let root = register(drive.clone());
    cx.spawn(async move |cx| {
        let warmed = cx
            .background_executor()
            .spawn(async move {
                shelf::tidy();
                let warmed = drive.warm();
                if warmed.is_ok() {
                    remember(&drive);
                }
                warmed
            })
            .await;
        if matches!(&warmed, Err(Error::Connect(text)) if text == SIGNED_OUT) {
            cx.update(|cx| signed_out(root, cx));
        }
    })
    .detach();
}

/// Whether a failed call means Google ended the sign-in: said outright by the call that found
/// out, and by every call after it as a closed session.
pub(super) fn ended(error: &Error, drive: Option<&Drive>) -> bool {
    match error {
        Error::Connect(text) => drive.is_some() && text == SIGNED_OUT,
        Error::Disconnected => drive.is_some_and(Drive::is_signed_out),
        _ => false,
    }
}

/// Google no longer honours the kept sign-in: the Drive leaves the list, and the next click on
/// its sidebar row signs in again.
fn signed_out(id: &str, cx: &mut App) {
    if let Some(account) = drive_account(id) {
        forget_sign_in(&account);
    }
    super::eject(id, cx);
    crate::chrome::sidebar::reload_sidebars(cx);
}

/// Connects with a kept sign-in; `None` when there is none that still works.
fn connect_kept(client: Client) -> Result<Option<&'static str>, Error> {
    for account in keychain::accounts() {
        let drive = kept(client.clone(), &account);
        match drive.warm() {
            Err(Error::Connect(text)) if text == SIGNED_OUT => forget_sign_in(&account),
            // Without a network the Drive still opens, on what it last held.
            reached => {
                if reached.is_ok() {
                    remember(&drive);
                }
                return Ok(Some(register(drive)));
            }
        }
    }
    Ok(None)
}

fn sign_in(client: Client, cancelled: &dyn Fn() -> bool) -> Result<&'static str, Error> {
    let (drive, refresh) = Drive::sign_in(client, &open_in_browser, cancelled)?;
    keychain::store(drive.account(), &refresh);
    remember(&drive);
    Ok(register(drive))
}

thread_local! {
    static SHEET: std::cell::RefCell<Option<(Retained<NSAlert>, Retained<NSWindow>)>> =
        const { std::cell::RefCell::new(None) };
}

fn show_waiting(parent: Option<Retained<NSWindow>>, cancelled: Arc<AtomicBool>) {
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    let alert = NSAlert::new(mtm);
    alert.setMessageText(&NSString::from_str("Sign in to Google Drive in your browser"));
    alert.setInformativeText(&NSString::from_str(
        "cbx finder opened Google\u{2019}s sign-in page. When you\u{2019}re done there, \
         your Drive opens here.",
    ));
    alert.addButtonWithTitle(&NSString::from_str("Cancel"));
    let done = RcBlock::new(move |_: NSModalResponse| {
        cancelled.store(true, Ordering::Relaxed);
        SHEET.with_borrow_mut(Option::take);
    });
    if let Some(parent) = parent {
        alert.beginSheetModalForWindow_completionHandler(&parent, Some(&done));
        SHEET.with_borrow_mut(|sheet| *sheet = Some((alert, parent)));
    }
}

fn end_waiting() {
    if let Some((alert, parent)) = SHEET.with_borrow_mut(Option::take) {
        parent.endSheet(&alert.window());
    }
}

fn complain(parent: Option<Retained<NSWindow>>, message: &str, detail: &str) {
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    let alert = NSAlert::new(mtm);
    alert.setMessageText(&NSString::from_str(message));
    alert.setInformativeText(&NSString::from_str(detail));
    if let Some(parent) = parent {
        let done = RcBlock::new(|_: NSModalResponse| {});
        alert.beginSheetModalForWindow_completionHandler(&parent, Some(&done));
    } else {
        // Defer modal loop outside GPUI's borrow of the app to prevent re-entrant RefCell panics.
        let message = message.to_owned();
        let detail = detail.to_owned();
        let run = RcBlock::new(move || {
            let Some(mtm) = MainThreadMarker::new() else {
                return;
            };
            let alert = NSAlert::new(mtm);
            alert.setMessageText(&NSString::from_str(&message));
            alert.setInformativeText(&NSString::from_str(&detail));
            alert.runModal();
        });
        unsafe { NSRunLoop::mainRunLoop().performBlock(&run) };
    }
}

impl FinderDemo {
    /// The sidebar row: open the connected Drive, else connect (signing in if needed).
    pub(crate) fn open_google_drive(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_google_drive_at(None, window, cx);
    }

    /// Opens `into` (a Drive folder pinned in the sidebar, say) or else My Drive, connecting
    /// first when the Drive isn't connected yet (after a restart).
    pub(crate) fn open_google_drive_at(
        &mut self,
        into: Option<&'static str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(into) = into.filter(|into| connected(into).is_some()) {
            self.go(into, window, cx);
            return;
        }
        if let Some(path) = drive_root(DRIVE_ROW).filter(|_| into.is_none()) {
            self.go(path, window, cx);
            return;
        }
        if client().id.is_empty() {
            complain(
                crate::frame::ns_window(window),
                "Google Drive isn\u{2019}t set up in this build.",
                "It has no Google sign-in client.",
            );
            return;
        }
        // Coalesce repeated clicks while already connecting or waiting on browser sign-in.
        *PENDING_TARGET.lock() = into;
        if CONNECTING.swap(true, Ordering::AcqRel) {
            return;
        }
        self.update_sidebar();
        cx.notify();
        let handle = window.window_handle();
        let parent = crate::frame::ns_window(window);
        let complain_parent = parent.clone();
        cx.spawn(async move |this, cx| {
            let background = cx.background_executor().clone();
            let kept = background.spawn(async move { connect_kept(client()) }).await;
            let connected = match kept {
                Ok(Some(path)) => Ok(path),
                Ok(None) => {
                    let cancelled = Arc::new(AtomicBool::new(false));
                    let shown = cancelled.clone();
                    cx.update(|_| show_waiting(parent, shown));
                    let signed = background
                        .spawn(async move { sign_in(client(), &|| cancelled.load(Ordering::Relaxed)) })
                        .await;
                    cx.update(|_| end_waiting());
                    signed
                }
                Err(error) => Err(error),
            };
            CONNECTING.store(false, Ordering::Release);
            let wanted = PENDING_TARGET.lock().take().or(into);
            match connected {
                Ok(root) => {
                    // A pinned folder of another account than the one signed in opens My Drive.
                    let path = wanted
                        .filter(|into| super::connected(into).is_some())
                        .unwrap_or(root);
                    crate::data::mounts_changed();
                    cx.update(crate::chrome::sidebar::reload_sidebars);
                    cx.update_window(handle, |_, window, cx| {
                        this.update(cx, |this, cx| this.go(path, window, cx))
                    })
                    .ok();
                }
                Err(Error::Cancelled) => {
                    cx.update(crate::chrome::sidebar::reload_sidebars);
                }
                Err(error) => {
                    cx.update(crate::chrome::sidebar::reload_sidebars);
                    let detail = error.to_string();
                    cx.update(|_| {
                        complain(
                            complain_parent,
                            "Couldn\u{2019}t connect to Google Drive.",
                            &detail,
                        )
                    });
                }
            }
        })
        .detach();
    }

    /// Ejects the Drive and forgets the sign-in, here and at Google.
    pub(crate) fn sign_out_google_drive(&mut self, id: &str, cx: &mut Context<Self>) {
        let Some(drive) = drive_of(id) else {
            return;
        };
        let prefix = split(id).0.to_owned();
        self.eject_remote(id, cx);
        cx.background_executor()
            .spawn(async move {
                // Read before it is forgotten: Google is told which grant to end.
                let refresh = drive.refresh_token();
                forget_sign_in(drive.account());
                shelf::forget_account(&prefix);
                if let Some(refresh) = refresh {
                    finder_gdrive::revoke(drive.client(), &refresh);
                }
            })
            .detach();
    }

    /// A folder read found the sign-in ended at Google (in testing, Google ends it after a
    /// week). The Drive leaves the list; when the read was the user opening a folder, signing
    /// in starts right away and lands back in that folder.
    pub(crate) fn drive_signed_out(
        &mut self,
        id: &'static str,
        asked: Option<AnyWindowHandle>,
        cx: &mut Context<Self>,
    ) {
        signed_out(id, cx);
        let Some(window) = asked else {
            return;
        };
        cx.spawn(async move |this, cx| {
            cx.update_window(window, |_, window, cx| {
                this.update(cx, |this, cx| this.open_google_drive_at(Some(id), window, cx))
            })
            .ok();
        })
        .detach();
    }

    /// Opening from a Drive: Google Docs, Sheets and Slides open on the web, files come down.
    pub(crate) fn open_remote(&mut self, files: Vec<PathBuf>, cx: &mut Context<Self>) {
        let (web, fetched): (Vec<PathBuf>, Vec<PathBuf>) = files.into_iter().partition(|file| {
            let id = file.to_string_lossy();
            is_drive(&id) && finder_gdrive::native_kind(&id).is_some()
        });
        for file in web {
            if let Some(url) = crate::drive::open_web(&file, false, "open") {
                cx.open_url(&url);
            }
        }
        if !fetched.is_empty() {
            self.fetch(fetched, Then::Open, cx);
        }
    }
}
