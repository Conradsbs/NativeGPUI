//! Google Drive spoken directly over the Drive v3 REST API, shaped like `finder_sftp::Server`
//! so the app's remote layer (listings, lookahead, previews, copy jobs) drives it unchanged.
//!
//! Drive addresses files by id; the app addresses them by path. Paths resolve through the
//! listings already fetched (a bounded cache), so browsing costs one request per folder and an
//! idle connection costs nothing: no thread, no timer, no socket the system doesn't reclaim.
//!
//! The namespace: `/` holds `My Drive`, `Shared with me` and (when there are any)
//! `Shared drives`. Google Docs, Sheets and Slides show as `.gdoc`, `.gsheet`, `.gslides`.

pub mod auth;
mod http;
mod text;

#[cfg(test)]
mod tests;

use std::collections::{HashMap, HashSet, VecDeque};
use std::fs::{self, File};
use std::io;
use std::os::unix::fs::FileExt as _;
use std::path::Path;
use std::sync::{Arc, OnceLock};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, Instant, UNIX_EPOCH};

pub use auth::{Client, Granted, SIGNED_OUT, keychain, revoke, sign_in};
use finder_sftp::{Address, Attrs, Entry, Error, Space};
use parking_lot::Mutex;
use serde_json::{Value, json};

use crate::auth::Token;
use crate::http::{Http, Request, Response};
use crate::text::{escape, format_time, parse_time, quoted};

pub const SCHEME: &str = "gdrive://";
pub const MY_DRIVE: &str = "My Drive";
pub const SHARED_WITH_ME: &str = "Shared with me";
pub const SHARED_DRIVES: &str = "Shared drives";
pub const HOME: &str = "/My Drive";

const FOLDER: &str = "application/vnd.google-apps.folder";
const SHORTCUT: &str = "application/vnd.google-apps.shortcut";
const NATIVE_PREFIX: &str = "application/vnd.google-apps.";
const FIELDS: &str = "id,name,mimeType,size,modifiedTime,thumbnailLink,driveId,\
                      shortcutDetails(targetId,targetMimeType)";
/// Ranged reads and resumable upload chunks; uploads need a multiple of 256 KiB.
const CHUNK: u64 = 8 << 20;
/// Files up to this size go up in one multipart request.
const SMALL: u64 = 5 << 20;
const WORKERS: usize = 4;
/// Folder listings kept for resolving paths; older ones are dropped first.
const DIRS: usize = 512;
/// A name missing from a listing this young is missing: no request to double-check.
const TRUST: Duration = Duration::from_secs(60);
const TICK: Duration = Duration::from_millis(50);
/// Drive's own name for the signed-in account's My Drive, good wherever a file id goes.
const ROOT: &str = "root";

// The SFTP status codes the app already understands.
const NO_SUCH_FILE: u32 = 2;
const PERMISSION_DENIED: u32 = 3;
const FAILURE: u32 = 4;
const UNSUPPORTED: u32 = 8;

/// Google's own file types: (MIME suffix, shown extension, kind).
const NATIVE: [(&str, &str, &str); 10] = [
    ("document", "gdoc", "Google Docs document"),
    ("spreadsheet", "gsheet", "Google Sheets spreadsheet"),
    ("presentation", "gslides", "Google Slides presentation"),
    ("form", "gform", "Google Forms form"),
    ("drawing", "gdraw", "Google Drawings drawing"),
    ("map", "gmap", "Google My Maps map"),
    ("site", "gsite", "Google Sites site"),
    ("jam", "gjam", "Jamboard"),
    ("script", "gscript", "Apps Script project"),
    ("vid", "gvid", "Google Vids video"),
];

/// The kind to show for a listed Google Docs/Sheets/Slides… name.
pub fn native_kind(name: &str) -> Option<&'static str> {
    let ext = name.rsplit_once('.')?.1;
    NATIVE
        .iter()
        .find(|(_, shown, _)| *shown == ext)
        .map(|(_, _, kind)| *kind)
}

#[derive(Clone, Debug, PartialEq)]
enum What {
    Root,
    SharedWithMe,
    SharedDrives,
    Folder,
    File,
    /// A Google Docs/Sheets/… file: no bytes, opens on the web.
    Native(&'static str),
}

#[derive(Clone, Debug)]
struct Item {
    id: String,
    /// If this entry is a Drive shortcut, its own Drive file id (while `id` is the target id).
    /// Mutations (rename, move, trash, delete) act on the shortcut itself, never its target.
    shortcut_id: Option<String>,
    what: What,
    size: u64,
    mtime: Option<u32>,
    /// The shared drive it lives on.
    drive: Option<String>,
    thumb: Option<String>,
}

impl Item {
    fn place(what: What) -> Item {
        Item {
            id: String::new(),
            shortcut_id: None,
            what,
            size: 0,
            mtime: None,
            drive: None,
            thumb: None,
        }
    }

    fn own_id(&self) -> &str {
        self.shortcut_id.as_deref().unwrap_or(&self.id)
    }

    fn attrs(&self) -> Attrs {
        let (size, mode) = match self.what {
            What::File => (Some(self.size), 0o100644),
            What::Native(_) => (Some(0), 0o100444),
            _ => (None, 0o040755),
        };
        Attrs {
            size,
            permissions: Some(mode),
            mtime: self.mtime,
            atime: self.mtime,
            ..Attrs::default()
        }
    }

    fn folder(&self) -> Result<&str, Error> {
        match self.what {
            What::Folder => Ok(&self.id),
            What::File | What::Native(_) => Err(status(FAILURE, "Not a folder.")),
            _ => Err(status(PERMISSION_DENIED, "Items can’t be added here.")),
        }
    }
}

fn status(code: u32, message: &str) -> Error {
    Error::Status {
        code,
        message: message.to_owned(),
    }
}

fn not_found(path: &str) -> Error {
    status(NO_SUCH_FILE, &format!("{path} doesn’t exist on Google Drive."))
}

fn is_not_found(error: &Error) -> bool {
    matches!(error, Error::Status { code: NO_SUCH_FILE, .. })
}

struct Listed {
    children: HashMap<String, Item>,
    at: Instant,
}

#[derive(Default)]
struct Tree {
    dirs: HashMap<String, Listed>,
    order: VecDeque<String>,
}

impl Tree {
    fn put(&mut self, dir: &str, children: HashMap<String, Item>) {
        let listed = Listed {
            children,
            at: Instant::now(),
        };
        if self.dirs.insert(dir.to_owned(), listed).is_none() {
            self.order.push_back(dir.to_owned());
        }
        while self.order.len() > DIRS {
            if let Some(old) = self.order.pop_front() {
                self.dirs.remove(&old);
            }
        }
    }

    /// `None`: the folder isn't listed. `Some((None, fresh))`: listed without that name.
    fn child(&self, dir: &str, name: &str) -> Option<(Option<Item>, bool)> {
        let listed = self.dirs.get(dir)?;
        Some((listed.children.get(name).cloned(), listed.at.elapsed() < TRUST))
    }

    fn add(&mut self, dir: &str, name: &str, item: Item) {
        if let Some(listed) = self.dirs.get_mut(dir) {
            listed.children.insert(name.to_owned(), item);
        }
    }

    /// Drops what is known of the folder's contents, keeping the listings beneath it.
    fn unlist(&mut self, dir: &str) -> bool {
        let known = self.dirs.remove(dir).is_some();
        self.order.retain(|held| held != dir);
        known
    }

    /// Drops the item and every listing beneath it.
    fn forget(&mut self, path: &str) {
        let (dir, name) = parent_of(path);
        if let Some(listed) = self.dirs.get_mut(dir) {
            listed.children.remove(name);
        }
        let inside = format!("{path}/");
        self.dirs
            .retain(|dir, _| dir != path && !dir.starts_with(&inside));
        let dirs = &self.dirs;
        self.order.retain(|dir| dirs.contains_key(dir));
    }
}

fn norm(path: &str) -> String {
    let trimmed = path.trim_end_matches('/');
    if trimmed.is_empty() {
        "/".to_owned()
    } else if trimmed.starts_with('/') {
        trimmed.to_owned()
    } else {
        format!("/{trimmed}")
    }
}

fn parent_of(path: &str) -> (&str, &str) {
    match path.rsplit_once('/') {
        Some(("", name)) => ("/", name),
        Some((dir, name)) => (dir, name),
        None => ("/", path),
    }
}

fn join(dir: &str, name: &str) -> String {
    if dir == "/" {
        format!("/{name}")
    } else {
        format!("{dir}/{name}")
    }
}

/// The name a Drive file is listed under: one plain path component, natives with their extension.
fn shown(name: &str, what: &What) -> String {
    let mut name: String = name
        .chars()
        .map(|c| match c {
            '/' => ':',
            '\0' => '_',
            c => c,
        })
        .collect();
    if name.is_empty() || name == "." || name == ".." {
        name = "Untitled".into();
    }
    if let What::Native(ext) = what {
        name.push('.');
        name.push_str(ext);
    }
    name
}

/// What to send Drive as the title for a name the app chose: natives lose their extension.
fn title(name: &str, what: &What) -> String {
    match what {
        What::Native(ext) => name
            .strip_suffix(&format!(".{ext}"))
            .unwrap_or(name)
            .to_owned(),
        _ => name.to_owned(),
    }
}

/// Drive lets one folder hold several items of one name; the later ones (by id, so the
/// numbering holds from one listing to the next) get " 2", " 3"… like a Finder copy.
fn named(mut raw: Vec<(String, Item)>) -> Vec<(String, Item)> {
    raw.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.id.cmp(&b.1.id)));
    let mut taken = HashSet::new();
    raw.into_iter()
        .map(|(name, item)| {
            let base = shown(&name, &item.what);
            let mut name = base.clone();
            let mut n = 2;
            while !taken.insert(name.clone()) {
                name = numbered(&base, n);
                n += 1;
            }
            (name, item)
        })
        .collect()
}

fn numbered(name: &str, n: u32) -> String {
    match name.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() => format!("{stem} {n}.{ext}"),
        _ => format!("{name} {n}"),
    }
}

fn item_of(file: &Value, drive: Option<&str>) -> Option<(String, Item)> {
    let name = file["name"].as_str()?.to_owned();
    let mut id = file["id"].as_str()?.to_owned();
    let mut shortcut_id = None;
    let mut mime = file["mimeType"].as_str().unwrap_or_default();
    if mime == SHORTCUT {
        // A shortcut stands in for its target when browsing/opening, but keeps its own id for
        // trashing/deleting/renaming so we never trash or rename the target.
        let target = &file["shortcutDetails"];
        shortcut_id = Some(id);
        id = target["targetId"].as_str()?.to_owned();
        mime = target["targetMimeType"].as_str().unwrap_or_default();
    }
    let what = if mime == FOLDER {
        What::Folder
    } else if let Some(kind) = mime.strip_prefix(NATIVE_PREFIX) {
        let ext = NATIVE
            .iter()
            .find(|(suffix, ..)| *suffix == kind)
            .map_or("glink", |(_, ext, _)| ext);
        What::Native(ext)
    } else {
        What::File
    };
    let mtime = file["modifiedTime"]
        .as_str()
        .and_then(parse_time)
        .and_then(|seconds| u32::try_from(seconds).ok());
    Some((
        name,
        Item {
            id,
            shortcut_id,
            what,
            size: file["size"].as_str().and_then(|size| size.parse().ok()).unwrap_or(0),
            mtime,
            drive: file["driveId"].as_str().or(drive).map(str::to_owned),
            thumb: file["thumbnailLink"].as_str().map(str::to_owned),
        },
    ))
}

/// Where a kept sign-in's refresh token is read from when a request first needs it.
type Kept = Box<dyn Fn() -> Option<String> + Send + Sync>;

struct Inner {
    http: Http,
    client: Client,
    api: String,
    refresh: Mutex<Option<String>>,
    kept: Option<Kept>,
    token: Mutex<Option<Token>>,
    /// The last renewal the network dropped; only touched with `token` held. Calls that were
    /// already waiting on that renewal fail with it instead of each trying again in turn: with
    /// the network away, a queue of look-ahead requests would otherwise hold up the folder the
    /// user opens the moment it is back.
    dropped: Mutex<Option<(Instant, io::ErrorKind, String)>>,
    address: Address,
    /// My Drive's real id, once a request has asked for it; `ROOT` stands in until then.
    root: OnceLock<String>,
    tree: Mutex<Tree>,
    closed: AtomicBool,
    /// Closed because Google ended the sign-in, not because the app let go of the session.
    signed_out: AtomicBool,
}

/// One signed-in Google account. Cloning is cheap; every clone shares the session and cache.
#[derive(Clone)]
pub struct Drive {
    inner: Arc<Inner>,
}

impl Drive {
    pub fn connect(client: Client, account: &str, refresh: String) -> Result<Drive, Error> {
        Drive::connect_at(client, "https://www.googleapis.com", account, refresh, None)
    }

    /// The same against another API root (a stand-in server under test); `granted` skips the
    /// first token refresh right after a sign-in.
    pub fn connect_at(
        client: Client,
        api: &str,
        account: &str,
        refresh: String,
        granted: Option<Granted>,
    ) -> Result<Drive, Error> {
        let drive = Drive::new(client, api, account, Some(refresh), None, None);
        *drive.inner.token.lock() = granted.map(|granted| granted.token);
        drive.root_id()?;
        Ok(drive)
    }

    /// A kept sign-in, ready at once: no request leaves and no secret is read until the Drive
    /// is used, so the app can have it at launch for free. `root` is My Drive's id when it is
    /// remembered from last time; `token` reads the refresh token from where it is kept.
    pub fn kept(
        client: Client,
        account: &str,
        root: Option<String>,
        token: impl Fn() -> Option<String> + Send + Sync + 'static,
    ) -> Drive {
        Drive::kept_at(client, "https://www.googleapis.com", account, root, token)
    }

    pub fn kept_at(
        client: Client,
        api: &str,
        account: &str,
        root: Option<String>,
        token: impl Fn() -> Option<String> + Send + Sync + 'static,
    ) -> Drive {
        Drive::new(client, api, account, None, Some(Box::new(token)), root)
    }

    fn new(
        client: Client,
        api: &str,
        account: &str,
        refresh: Option<String>,
        kept: Option<Kept>,
        root: Option<String>,
    ) -> Drive {
        Drive {
            inner: Arc::new(Inner {
                http: Http::new(),
                client,
                api: api.trim_end_matches('/').to_owned(),
                refresh: Mutex::new(refresh),
                kept,
                token: Mutex::default(),
                dropped: Mutex::default(),
                address: Address {
                    user: None,
                    host: account.to_owned(),
                    port: None,
                    path: String::new(),
                    identity: None,
                },
                root: root.filter(|root| !root.is_empty()).map(OnceLock::from).unwrap_or_default(),
                tree: Mutex::default(),
                closed: AtomicBool::new(false),
                signed_out: AtomicBool::new(false),
            }),
        }
    }

    /// Whether Google has ended this sign-in (revoked, expired, password changed): every call
    /// fails from then on, and only signing in again helps.
    pub fn is_signed_out(&self) -> bool {
        self.inner.signed_out.load(Ordering::Relaxed)
    }

    /// One small request that readies the connection and the access token, and says early
    /// when the sign-in has ended. Learns My Drive's id on the way.
    pub fn warm(&self) -> Result<(), Error> {
        let found = self.json("GET", &self.files("/root?fields=id&supportsAllDrives=true"), None)?;
        if let Some(id) = found["id"].as_str() {
            self.inner.root.get_or_init(|| id.to_owned());
        }
        Ok(())
    }

    /// My Drive's id, asked for once. Also the cheapest request there is, so asking it warms
    /// the connection and the access token before the first folder is opened.
    pub fn root_id(&self) -> Result<String, Error> {
        if let Some(root) = self.inner.root.get() {
            return Ok(root.clone());
        }
        let found = self.json("GET", &self.files("/root?fields=id&supportsAllDrives=true"), None)?;
        let id = found["id"]
            .as_str()
            .ok_or_else(|| Error::Protocol("Google Drive named no My Drive".into()))?;
        Ok(self.inner.root.get_or_init(|| id.to_owned()).clone())
    }

    /// My Drive's id if it is known, else the name Drive itself accepts in its place.
    fn root(&self) -> &str {
        self.inner.root.get().map_or(ROOT, String::as_str)
    }

    /// A folder id fit for changing parents, where Drive wants the real id.
    fn real(&self, folder: &str) -> Result<String, Error> {
        if folder == ROOT {
            self.root_id()
        } else {
            Ok(folder.to_owned())
        }
    }

    /// Signs in in the browser and connects as whoever signed in; returns the account's address
    /// and the refresh token to keep.
    pub fn sign_in(
        client: Client,
        open: &dyn Fn(&str) -> bool,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<(Drive, String), Error> {
        let granted = sign_in(&client, open, cancelled)?;
        let refresh = granted.refresh.clone();
        let mut drive = Drive::connect_at(client, "https://www.googleapis.com", "", refresh.clone(), Some(granted))?;
        let about = drive.json("GET", &drive.url("/drive/v3/about?fields=user(emailAddress)"), None)?;
        let account = about["user"]["emailAddress"]
            .as_str()
            .ok_or_else(|| Error::Protocol("Google didn’t say who signed in".into()))?
            .to_owned();
        // Still the only handle: nothing has cloned it.
        let inner = Arc::get_mut(&mut drive.inner).expect("not shared yet");
        inner.address.host = account;
        Ok((drive, refresh))
    }

    /// My Drive's id when a request has already learned it: never a request.
    pub fn known_root(&self) -> Option<&str> {
        self.inner.root.get().map(String::as_str)
    }

    pub fn account(&self) -> &str {
        &self.inner.address.host
    }

    /// The refresh token, read from where it is kept if no request has needed it yet.
    pub fn refresh_token(&self) -> Option<String> {
        let mut held = self.inner.refresh.lock();
        if held.is_none() {
            *held = self.inner.kept.as_ref().and_then(|kept| kept());
        }
        held.clone()
    }

    pub fn client(&self) -> &Client {
        &self.inner.client
    }

    /// Lanes exist for SFTP's separate connections; HTTP/2 multiplexes one, so this is a clone.
    pub fn on(&self, _lane: finder_sftp::Lane) -> Drive {
        self.clone()
    }

    pub fn address(&self) -> &Address {
        &self.inner.address
    }

    pub fn home(&self) -> &str {
        HOME
    }

    fn url(&self, rest: &str) -> String {
        format!("{}{rest}", self.inner.api)
    }

    fn files(&self, rest: &str) -> String {
        self.url(&format!("/drive/v3/files{rest}"))
    }

    /// The access token, renewed when it has lapsed. Every thread waits on the one renewal, and
    /// a renewal the network dropped is tried again: an hour into a session that is usually the
    /// first request after the Mac slept or changed networks.
    fn bearer(&self) -> Result<String, Error> {
        let asked = Instant::now();
        let mut token = self.inner.token.lock();
        if let Some(held) = token.as_ref().filter(|held| held.until > Instant::now()) {
            return Ok(held.access.clone());
        }
        let signed_out = |token: parking_lot::MutexGuard<Option<Token>>| {
            drop(token);
            self.inner.signed_out.store(true, Ordering::Relaxed);
            self.disconnect();
            Err(Error::Connect(SIGNED_OUT.into()))
        };
        if let Some((at, kind, text)) = &*self.inner.dropped.lock() {
            if *at > asked {
                return Err(Error::Io(io::Error::new(*kind, text.clone())));
            }
        }
        let Some(refresh) = self.refresh_token() else {
            return signed_out(token);
        };
        let mut tries = 0u32;
        loop {
            if self.inner.closed.load(Ordering::Relaxed) {
                return Err(Error::Disconnected);
            }
            match auth::refresh(&self.inner.http, &self.inner.client, &refresh) {
                Ok(fresh) => {
                    let access = fresh.access.clone();
                    *token = Some(fresh);
                    *self.inner.dropped.lock() = None;
                    return Ok(access);
                }
                Err(Error::Connect(text)) if text == SIGNED_OUT => return signed_out(token),
                Err(Error::Io(error)) if tries < 2 && passing(&error) => {
                    backoff(&error, tries);
                    tries += 1;
                }
                Err(error) => {
                    if let Error::Io(error) = &error {
                        *self.inner.dropped.lock() = Some((Instant::now(), error.kind(), error.to_string()));
                    }
                    return Err(error);
                }
            }
        }
    }

    /// One authorized request: a lapsed token is renewed once, rate limits and server errors
    /// back off and retry, and a request the network dropped is sent twice more.
    fn call(
        &self,
        method: &str,
        url: &str,
        headers: &[(&str, &str)],
        body: Option<&[u8]>,
    ) -> Result<Response, Error> {
        self.call_with_timeout(method, url, headers, body, None)
    }

    fn call_with_timeout(
        &self,
        method: &str,
        url: &str,
        headers: &[(&str, &str)],
        body: Option<&[u8]>,
        timeout: Option<f64>,
    ) -> Result<Response, Error> {
        let mut renewed = false;
        let mut tries = 0u32;
        loop {
            if self.inner.closed.load(Ordering::Relaxed) {
                return Err(Error::Disconnected);
            }
            let access = self.bearer()?;
            let bearer = format!("Bearer {access}");
            let mut all = Vec::with_capacity(headers.len() + 1);
            all.push(("Authorization", bearer.as_str()));
            all.extend_from_slice(headers);
            let sent = self.inner.http.send(&Request {
                method,
                url,
                headers: &all,
                body,
                timeout,
            });
            let wait = |tries: u32| thread::sleep(Duration::from_millis(300 << tries));
            match sent {
                Err(error) if tries < 2 && passing(&error) => {
                    if self.inner.closed.load(Ordering::Relaxed) {
                        return Err(Error::Disconnected);
                    }
                    backoff(&error, tries);
                    tries += 1;
                }
                Err(error) => return Err(Error::Io(error)),
                Ok(response) if response.status == 401 && !renewed => {
                    renewed = true;
                    // Only clear the cached token if another concurrent thread hasn't already refreshed it.
                    let mut guard = self.inner.token.lock();
                    if guard.as_ref().is_some_and(|held| held.access == access) {
                        *guard = None;
                    }
                }
                Ok(response) if tries < 4 && retryable(&response) => {
                    if self.inner.closed.load(Ordering::Relaxed) {
                        return Err(Error::Disconnected);
                    }
                    wait(tries);
                    tries += 1;
                }
                Ok(response) => return Ok(response),
            }
        }
    }

    fn json(&self, method: &str, url: &str, body: Option<&Value>) -> Result<Value, Error> {
        let bytes = body.map(|body| body.to_string().into_bytes());
        let headers: &[(&str, &str)] = if bytes.is_some() {
            &[("Content-Type", "application/json; charset=UTF-8")]
        } else {
            &[]
        };
        let response = self.call(method, url, headers, bytes.as_deref())?;
        answer(response)
    }

    fn query(&self, q: &str, drive: Option<&str>) -> Result<Vec<Value>, Error> {
        let mut files = Vec::new();
        let mut page: Option<String> = None;
        loop {
            if self.inner.closed.load(Ordering::Relaxed) {
                return Err(Error::Disconnected);
            }
            let mut url = self.files(&format!(
                "?q={}&fields={}&pageSize=1000&supportsAllDrives=true&includeItemsFromAllDrives=true",
                escape(q),
                escape(&format!("nextPageToken,files({FIELDS})"))
            ));
            if let Some(drive) = drive {
                url.push_str(&format!("&corpora=drive&driveId={}", escape(drive)));
            }
            if let Some(page) = &page {
                url.push_str(&format!("&pageToken={}", escape(page)));
            }
            let mut reply = self.json("GET", &url, None)?;
            if let Value::Array(found) = reply["files"].take() {
                files.extend(found);
            }
            match reply["nextPageToken"].as_str() {
                Some(next) => page = Some(next.to_owned()),
                None => return Ok(files),
            }
        }
    }

    fn shared_drives(&self, limit: u32) -> Result<Vec<(String, Item)>, Error> {
        let mut drives = Vec::new();
        let mut page: Option<String> = None;
        loop {
            if self.inner.closed.load(Ordering::Relaxed) {
                return Err(Error::Disconnected);
            }
            let mut url = self.url(&format!(
                "/drive/v3/drives?pageSize={limit}&fields=nextPageToken,drives(id,name)"
            ));
            if let Some(page) = &page {
                url.push_str(&format!("&pageToken={}", escape(page)));
            }
            let reply = self.json("GET", &url, None)?;
            for found in reply["drives"].as_array().into_iter().flatten() {
                let (Some(id), Some(name)) = (found["id"].as_str(), found["name"].as_str()) else {
                    continue;
                };
                let mut item = Item::place(What::Folder);
                item.id = id.to_owned();
                item.drive = Some(id.to_owned());
                drives.push((name.to_owned(), item));
            }
            match reply["nextPageToken"].as_str() {
                Some(next) if limit > 1 => page = Some(next.to_owned()),
                _ => return Ok(drives),
            }
        }
    }

    fn children(&self, item: &Item) -> Result<Vec<(String, Item)>, Error> {
        let files = match item.what {
            What::Root => {
                let mut mine = Item::place(What::Folder);
                mine.id = self.root().to_owned();
                let mut top = vec![
                    (MY_DRIVE.to_owned(), mine),
                    (SHARED_WITH_ME.to_owned(), Item::place(What::SharedWithMe)),
                ];
                if !self.shared_drives(1).unwrap_or_default().is_empty() {
                    top.push((SHARED_DRIVES.to_owned(), Item::place(What::SharedDrives)));
                }
                return Ok(top);
            }
            What::SharedDrives => return self.shared_drives(100),
            What::SharedWithMe => self.query("sharedWithMe and trashed = false", None)?,
            What::Folder => self.query(
                &format!("{} in parents and trashed = false", quoted(&item.id)),
                item.drive.as_deref(),
            )?,
            What::File | What::Native(_) => return Err(status(FAILURE, "Not a folder.")),
        };
        Ok(files
            .iter()
            .filter_map(|file| item_of(file, item.drive.as_deref()))
            .collect())
    }

    fn resolve(&self, path: &str) -> Result<Item, Error> {
        let path = norm(path);
        let fixed = match path.as_str() {
            "/" => Some(Item::place(What::Root)),
            HOME => {
                let mut mine = Item::place(What::Folder);
                mine.id = self.root().to_owned();
                Some(mine)
            }
            "/Shared with me" => Some(Item::place(What::SharedWithMe)),
            "/Shared drives" => Some(Item::place(What::SharedDrives)),
            _ => None,
        };
        if let Some(fixed) = fixed {
            return Ok(fixed);
        }
        let (dir, name) = parent_of(&path);
        match self.inner.tree.lock().child(dir, name) {
            Some((Some(item), _)) => return Ok(item),
            Some((None, true)) => return Err(not_found(&path)),
            _ => {}
        }
        self.list(dir)?;
        let found = self.inner.tree.lock().child(dir, name);
        found.and_then(|(item, _)| item).ok_or_else(|| not_found(&path))
    }

    /// The folder's items, named as the app will address them.
    pub fn list(&self, dir: &str) -> Result<Vec<Entry>, Error> {
        let dir = norm(dir);
        let item = self.resolve(&dir)?;
        let children = match self.children(&item) {
            // The id came from an older listing of the folder above, and the folder has since
            // been replaced by another of its name: ask again where it is now.
            Err(error) if is_not_found(&error) && self.inner.tree.lock().unlist(parent_of(&dir).0) => {
                let item = self.resolve(&dir)?;
                self.children(&item)?
            }
            children => children?,
        };
        let children = named(children);
        let entries = children
            .iter()
            .map(|(name, item)| Entry {
                name: name.clone(),
                longname: String::new(),
                attrs: item.attrs(),
            })
            .collect();
        self.inner.tree.lock().put(&dir, children.into_iter().collect());
        Ok(entries)
    }

    pub fn stat(&self, path: &str) -> Result<Attrs, Error> {
        Ok(self.resolve(path)?.attrs())
    }

    pub fn stat_follow(&self, path: &str) -> Result<Attrs, Error> {
        self.stat(path)
    }

    pub fn readlink(&self, _path: &str) -> Result<String, Error> {
        Err(status(UNSUPPORTED, "Google Drive has no symbolic links."))
    }

    pub fn symlink(&self, _target: &str, _link: &str) -> Result<(), Error> {
        Err(status(UNSUPPORTED, "Google Drive has no symbolic links."))
    }

    pub fn realpath(&self, path: &str) -> Result<String, Error> {
        Ok(norm(path))
    }

    /// Fails on an existing name like SFTP does; Drive itself would happily make a second one.
    pub fn mkdir(&self, path: &str) -> Result<(), Error> {
        let path = norm(path);
        let (dir, name) = parent_of(&path);
        let parent = self.real(self.resolve(dir)?.folder()?)?;
        match self.resolve(&path) {
            Ok(_) => return Err(status(FAILURE, "An item with that name already exists.")),
            Err(error) if !is_not_found(&error) => return Err(error),
            Err(_) => {}
        }
        let body = json!({"name": name, "mimeType": FOLDER, "parents": [parent]});
        let made = self.json(
            "POST",
            &self.files(&format!("?supportsAllDrives=true&fields={}", escape(FIELDS))),
            Some(&body),
        )?;
        self.learn(dir, name, &made);
        Ok(())
    }

    fn learn(&self, dir: &str, name: &str, file: &Value) {
        let mut tree = self.inner.tree.lock();
        match item_of(file, None) {
            Some((_, item)) => tree.add(dir, name, item),
            None => tree.forget(&join(dir, name)),
        }
    }

    fn movable(&self, path: &str) -> Result<Item, Error> {
        let item = self.resolve(path)?;
        let own = item.own_id();
        if own.is_empty() || own == ROOT || own == self.root() || item.drive.as_deref() == Some(own) {
            return Err(status(PERMISSION_DENIED, "This item can’t be changed."));
        }
        Ok(item)
    }

    /// Deletes for good, skipping Drive's trash: what SFTP's remove means.
    pub fn remove(&self, path: &str) -> Result<(), Error> {
        let path = norm(path);
        let item = self.movable(&path)?;
        let response = self.call(
            "DELETE",
            &self.files(&format!("/{}?supportsAllDrives=true", escape(item.own_id()))),
            &[],
            None,
        )?;
        answer(response)?;
        self.inner.tree.lock().forget(&path);
        Ok(())
    }

    pub fn rmdir(&self, path: &str) -> Result<(), Error> {
        self.remove(path)
    }

    /// Moves to Drive's own trash, from where drive.google.com can put it back.
    pub fn trash(&self, path: &str) -> Result<(), Error> {
        let path = norm(path);
        let item = self.movable(&path)?;
        self.json(
            "PATCH",
            &self.files(&format!("/{}?supportsAllDrives=true&fields=id", escape(item.own_id()))),
            Some(&json!({"trashed": true})),
        )?;
        self.inner.tree.lock().forget(&path);
        Ok(())
    }

    pub fn rename(&self, from: &str, to: &str) -> Result<(), Error> {
        let (from, to) = (norm(from), norm(to));
        if from == to {
            return Ok(());
        }
        let item = self.movable(&from)?;
        match self.resolve(&to) {
            Ok(_) => return Err(status(FAILURE, "An item with that name already exists.")),
            Err(error) if !is_not_found(&error) => return Err(error),
            Err(_) => {}
        }
        let (old_dir, _) = parent_of(&from);
        let (new_dir, name) = parent_of(&to);
        let mut url = self.files(&format!(
            "/{}?supportsAllDrives=true&fields={}",
            escape(item.own_id()),
            escape(FIELDS)
        ));
        if old_dir != new_dir {
            let into = self.real(self.resolve(new_dir)?.folder()?)?;
            url.push_str(&format!("&addParents={}", escape(&into)));
            if let Ok(old) = self.resolve(old_dir)?.folder() {
                url.push_str(&format!("&removeParents={}", escape(&self.real(old)?)));
            }
        }
        let moved = self.json("PATCH", &url, Some(&json!({"name": title(name, &item.what)})))?;
        self.inner.tree.lock().forget(&from);
        self.learn(new_dir, name, &moved);
        Ok(())
    }

    pub fn set_mtime(&self, path: &str, mtime: u32) -> Result<(), Error> {
        let path = norm(path);
        let item = self.movable(&path)?;
        let changed = self.json(
            "PATCH",
            &self.files(&format!("/{}?supportsAllDrives=true&fields={}", escape(item.own_id()), escape(FIELDS))),
            Some(&json!({"modifiedTime": format_time(mtime.into())})),
        )?;
        let (dir, name) = parent_of(&path);
        self.learn(dir, name, &changed);
        Ok(())
    }

    /// Drive keeps no Unix modes; sharing is set on drive.google.com.
    pub fn set_permissions(&self, _path: &str, _mode: u32) -> Result<(), Error> {
        Ok(())
    }

    pub fn statvfs(&self, _path: &str) -> Option<Space> {
        let about = self
            .json("GET", &self.url("/drive/v3/about?fields=storageQuota(limit,usage)"), None)
            .ok()?;
        let number = |field: &str| about["storageQuota"][field].as_str()?.parse::<u64>().ok();
        let total = number("limit")?;
        Some(Space {
            available: total.saturating_sub(number("usage").unwrap_or(0)),
            total,
        })
    }

    /// A copy made by Drive itself: nothing comes down to the Mac.
    pub fn copy_data(&self, from: &str, to: &str) -> Option<Result<(), Error>> {
        Some((|| {
            let item = self.resolve(from)?;
            if !matches!(item.what, What::File | What::Native(_)) {
                return Err(status(FAILURE, "Only files can be copied on Google Drive."));
            }
            let to = norm(to);
            let (dir, name) = parent_of(&to);
            let parent = self.real(self.resolve(dir)?.folder()?)?;
            let copied = self.json(
                "POST",
                &self.files(&format!(
                    "/{}/copy?supportsAllDrives=true&fields={}",
                    escape(&item.id),
                    escape(FIELDS)
                )),
                Some(&json!({"name": title(name, &item.what), "parents": [parent]})),
            )?;
            self.learn(dir, name, &copied);
            Ok(())
        })())
    }

    /// Forgets the session; later calls return [`Error::Disconnected`]. The sign-in stays.
    pub fn disconnect(&self) {
        self.inner.closed.store(true, Ordering::Relaxed);
        *self.inner.tree.lock() = Tree::default();
        *self.inner.token.lock() = None;
    }

    /// The page that opens the item on drive.google.com.
    pub fn web_url(&self, path: &str) -> Option<String> {
        let item = self.resolve(path).ok()?;
        match item.what {
            What::Root => Some("https://drive.google.com/drive/my-drive".into()),
            What::SharedWithMe => Some("https://drive.google.com/drive/shared-with-me".into()),
            What::SharedDrives => Some("https://drive.google.com/drive/shared-drives".into()),
            What::Folder if item.id == ROOT => Some("https://drive.google.com/drive/my-drive".into()),
            What::Folder => Some(format!("https://drive.google.com/drive/folders/{}", item.id)),
            What::File | What::Native(_) => {
                Some(format!("https://drive.google.com/open?id={}", item.id))
            }
        }
    }

    /// The item's Drive id and whether it is a folder, from listings already fetched: never a
    /// request, so it is cheap enough for drawing rows.
    pub fn known(&self, path: &str) -> Option<(String, bool)> {
        let path = norm(path);
        if path == HOME {
            return Some((self.inner.root.get()?.clone(), true));
        }
        let (dir, name) = parent_of(&path);
        let (item, _) = self.inner.tree.lock().child(dir, name)?;
        let item = item?;
        let folder = item.what == What::Folder;
        (!item.id.is_empty()).then_some((item.id, folder))
    }

    /// Whether the item is a Google Docs/Sheets/… file that only opens on the web.
    pub fn is_native(&self, path: &str) -> bool {
        self.resolve(path)
            .is_ok_and(|item| matches!(item.what, What::Native(_)))
    }

    fn media(&self, item: &Item, range: Option<(u64, u64)>) -> Result<Vec<u8>, Error> {
        let url = self.files(&format!("/{}?alt=media&supportsAllDrives=true", escape(&item.id)));
        let header;
        let headers: &[(&str, &str)] = match range {
            Some((offset, len)) => {
                header = format!("bytes={offset}-{}", offset + len - 1);
                &[("Range", &header)]
            }
            None => &[],
        };
        let response = self.call_with_timeout("GET", &url, headers, None, Some(90.))?;
        match response.status {
            200 | 206 => Ok(response.body),
            416 => Ok(Vec::new()),
            _ => Err(error_of(&response)),
        }
    }

    /// Writes the file to `local`; `progress(done, total)` returning false cancels.
    /// A Google Docs/Sheets/… file comes down as a small link file that opens it on the web.
    pub fn download(
        &self,
        remote: &str,
        local: &Path,
        progress: &mut dyn FnMut(u64, u64) -> bool,
    ) -> Result<(), Error> {
        let item = self.resolve(remote)?;
        if let What::Native(_) = item.what {
            let link = json!({
                "url": format!("https://drive.google.com/open?id={}", item.id),
                "doc_id": item.id,
                "email": self.account(),
            })
            .to_string();
            fs::write(local, &link)?;
            progress(link.len() as u64, link.len() as u64);
            return Ok(());
        }
        if item.what != What::File {
            return Err(status(FAILURE, "Folders can’t be downloaded as one file."));
        }
        let file = File::create(local)?;
        let result = self.fetch_into(&item, &file, progress).and_then(|()| {
            if let Some(mtime) = item.mtime {
                file.set_modified(UNIX_EPOCH + Duration::from_secs(mtime.into()))?;
            }
            Ok(())
        });
        if result.is_err() {
            let _ = fs::remove_file(local);
        }
        result
    }

    fn fetch_into(
        &self,
        item: &Item,
        file: &File,
        progress: &mut dyn FnMut(u64, u64) -> bool,
    ) -> Result<(), Error> {
        let size = item.size;
        if !progress(0, size) {
            return Err(Error::Cancelled);
        }
        if size <= CHUNK {
            let bytes = self.media(item, None)?;
            file.write_all_at(&bytes, 0)?;
            progress(bytes.len() as u64, size);
            return Ok(());
        }
        file.set_len(size)?;
        let next = AtomicU64::new(0);
        let done = AtomicU64::new(0);
        let stop = AtomicBool::new(false);
        let left = AtomicUsize::new(WORKERS);
        let failed: Mutex<Option<Error>> = Mutex::new(None);
        let mut cancelled = false;
        thread::scope(|scope| {
            for _ in 0..WORKERS {
                scope.spawn(|| {
                    while !stop.load(Ordering::Relaxed) {
                        let at = next.fetch_add(CHUNK, Ordering::Relaxed);
                        if at >= size {
                            break;
                        }
                        let len = CHUNK.min(size - at);
                        let fetched = self.media(item, Some((at, len))).and_then(|bytes| {
                            if bytes.len() as u64 != len {
                                return Err(Error::Protocol("Google Drive sent a short read".into()));
                            }
                            file.write_all_at(&bytes, at)?;
                            Ok(())
                        });
                        match fetched {
                            Ok(()) => {
                                done.fetch_add(len, Ordering::Relaxed);
                            }
                            Err(error) => {
                                failed.lock().get_or_insert(error);
                                stop.store(true, Ordering::Relaxed);
                            }
                        }
                    }
                    left.fetch_sub(1, Ordering::Relaxed);
                });
            }
            while left.load(Ordering::Relaxed) > 0 {
                if !cancelled && !progress(done.load(Ordering::Relaxed), size) {
                    cancelled = true;
                    stop.store(true, Ordering::Relaxed);
                }
                thread::sleep(TICK);
            }
        });
        if cancelled {
            return Err(Error::Cancelled);
        }
        if let Some(error) = failed.into_inner() {
            return Err(error);
        }
        progress(size, size);
        Ok(())
    }

    /// The whole file, for previews; [`Error::Protocol`] when it is larger than `limit`.
    pub fn read_all(&self, remote: &str, limit: u64) -> Result<Vec<u8>, Error> {
        let item = self.resolve(remote)?;
        if item.what != What::File {
            return Err(status(UNSUPPORTED, "No bytes to read."));
        }
        if item.size > limit {
            return Err(Error::Protocol(format!("{remote} is larger than {limit} bytes")));
        }
        self.media(&item, None)
    }

    /// `len` bytes from `offset`, fewer where the file ends first.
    pub fn read_range(&self, remote: &str, offset: u64, len: u64) -> Result<Vec<u8>, Error> {
        let item = self.resolve(remote)?;
        if item.what != What::File {
            return Err(status(UNSUPPORTED, "No bytes to read."));
        }
        let len = len.min(item.size.saturating_sub(offset));
        if len == 0 {
            return Ok(Vec::new());
        }
        self.media(&item, Some((offset, len)))
    }

    /// Google's own rendering of the item, `pixels` on its longer side, when it has one: no
    /// part of the file itself is read. Refreshes an expired `thumbnailLink` once automatically.
    pub fn thumbnail(&self, remote: &str, pixels: u32) -> Result<Option<Vec<u8>>, Error> {
        let remote = norm(remote);
        let item = self.resolve(&remote)?;
        let Some(mut link) = item.thumb.clone() else {
            return Ok(None);
        };
        let mut refreshed = false;
        loop {
            let base = match link.rfind("=s") {
                Some(at) if link[at + 2..].bytes().all(|b| b.is_ascii_digit()) => &link[..at],
                _ => link.as_str(),
            };
            // `-rj`: always a JPEG, which is what the app caches thumbnails as.
            let response = self.call("GET", &format!("{base}=s{pixels}-rj"), &[], None)?;
            match response.status {
                200 if !response.body.is_empty() => return Ok(Some(response.body)),
                200 => return Ok(None),
                403 | 404 | 410 if !refreshed && !item.id.is_empty() => {
                    refreshed = true;
                    let url = self.files(&format!(
                        "/{}?fields=thumbnailLink&supportsAllDrives=true",
                        escape(&item.id)
                    ));
                    let fresh = self
                        .json("GET", &url, None)
                        .ok()
                        .and_then(|reply| reply["thumbnailLink"].as_str().map(str::to_owned));
                    let Some(next) = fresh else {
                        return Ok(None);
                    };
                    if next == link {
                        return Ok(None);
                    }
                    let (dir, name) = parent_of(&remote);
                    let mut updated = item.clone();
                    updated.thumb = Some(next.clone());
                    self.inner.tree.lock().add(dir, name, updated);
                    link = next;
                }
                404 | 410 => return Ok(None),
                _ => return Err(error_of(&response)),
            }
        }
    }

    /// Writes `local` to the remote path, replacing the file there (keeping its id, sharing and
    /// history) or making a new one, with the local modification time.
    pub fn upload(
        &self,
        local: &Path,
        remote: &str,
        progress: &mut dyn FnMut(u64, u64) -> bool,
    ) -> Result<(), Error> {
        let remote = norm(remote);
        let file = File::open(local)?;
        let meta = file.metadata()?;
        let size = meta.len();
        let mtime = (meta.modified().ok())
            .and_then(|at| at.duration_since(UNIX_EPOCH).ok())
            .map_or(0, |since| since.as_secs() as i64);
        let (dir, name) = parent_of(&remote);
        let parent = self.real(self.resolve(dir)?.folder()?)?;
        let existing = match self.resolve(&remote) {
            Ok(item) if item.what == What::File => Some(item),
            Ok(_) => return Err(status(FAILURE, "An item with that name already exists.")),
            Err(error) if is_not_found(&error) => None,
            Err(error) => return Err(error),
        };
        let mut metadata = json!({"name": name, "modifiedTime": format_time(mtime)});
        let (method, base) = match &existing {
            Some(item) => ("PATCH", self.url(&format!("/upload/drive/v3/files/{}", escape(&item.id)))),
            None => {
                metadata["parents"] = json!([parent]);
                ("POST", self.url("/upload/drive/v3/files"))
            }
        };
        if !progress(0, size) {
            return Err(Error::Cancelled);
        }
        let made = if size <= SMALL {
            self.upload_whole(&file, size, method, &base, &metadata)?
        } else {
            self.upload_resumable(&file, size, method, &base, &metadata, progress)?
        };
        progress(size, size);
        self.learn(dir, name, &made);
        Ok(())
    }

    fn upload_whole(
        &self,
        file: &File,
        size: u64,
        method: &str,
        base: &str,
        metadata: &Value,
    ) -> Result<Value, Error> {
        let boundary = format!("cbx{}", text::base64url(&text::random(12)).replace(['-', '_'], "x"));
        let mut body = Vec::with_capacity(size as usize + 512);
        body.extend_from_slice(
            format!(
                "--{boundary}\r\nContent-Type: application/json; charset=UTF-8\r\n\r\n{metadata}\r\n\
                 --{boundary}\r\nContent-Type: application/octet-stream\r\n\r\n"
            )
            .as_bytes(),
        );
        let start = body.len();
        body.resize(start + size as usize, 0);
        file.read_exact_at(&mut body[start..], 0)?;
        body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
        let url = format!("{base}?uploadType=multipart&supportsAllDrives=true&fields={}", escape(FIELDS));
        let kind = format!("multipart/related; boundary={boundary}");
        let response =
            self.call_with_timeout(method, &url, &[("Content-Type", &kind)], Some(&body), Some(90.))?;
        answer(response)
    }

    fn upload_resumable(
        &self,
        file: &File,
        size: u64,
        method: &str,
        base: &str,
        metadata: &Value,
        progress: &mut dyn FnMut(u64, u64) -> bool,
    ) -> Result<Value, Error> {
        let url = format!("{base}?uploadType=resumable&supportsAllDrives=true&fields={}", escape(FIELDS));
        let length = size.to_string();
        let opened = self.call(
            method,
            &url,
            &[
                ("Content-Type", "application/json; charset=UTF-8"),
                ("X-Upload-Content-Type", "application/octet-stream"),
                ("X-Upload-Content-Length", &length),
            ],
            Some(metadata.to_string().as_bytes()),
        )?;
        if !(200..300).contains(&opened.status) {
            return Err(error_of(&opened));
        }
        let session = opened
            .location
            .ok_or_else(|| Error::Protocol("Google Drive opened no upload session".into()))?;
        let mut buffer = vec![0; CHUNK as usize];
        let mut sent = 0u64;
        let mut stalls = 0u32;
        let mut recoveries = 0u32;
        loop {
            if !progress(sent, size) {
                let _ = self.call("DELETE", &session, &[], None);
                return Err(Error::Cancelled);
            }
            let len = CHUNK.min(size - sent);
            let chunk = &mut buffer[..len as usize];
            file.read_exact_at(chunk, sent)?;
            let range = format!("bytes {sent}-{}/{size}", sent + len - 1);
            let attempt = self.call_with_timeout(
                "PUT",
                &session,
                &[("Content-Range", &range)],
                Some(chunk),
                Some(90.),
            );
            let response = match attempt {
                Ok(response) => response,
                Err(Error::Io(ref error)) if recoveries < 3 && passing(error) => {
                    // Query how many bytes Google Drive actually committed and resume from there.
                    recoveries += 1;
                    let probe = format!("bytes */{size}");
                    let status = self.call("PUT", &session, &[("Content-Range", &probe)], Some(&[]))?;
                    match status.status {
                        200 | 201 => return answer(status),
                        308 => {
                            sent = status
                                .range
                                .as_deref()
                                .and_then(|r| r.rsplit('-').next()?.parse::<u64>().ok())
                                .map_or(0, |last| last + 1);
                            continue;
                        }
                        _ => return Err(error_of(&status)),
                    }
                }
                Err(error) => return Err(error),
            };
            match response.status {
                200 | 201 => return answer(response),
                // Drive says how much it has; resume from there.
                308 => {
                    let next = response
                        .range
                        .as_deref()
                        .and_then(|range| range.rsplit('-').next()?.parse::<u64>().ok())
                        .map_or(0, |last| last + 1);
                    if next <= sent {
                        stalls += 1;
                        if stalls >= 3 {
                            return Err(Error::Protocol(
                                "Google Drive upload stalled without advancing.".into(),
                            ));
                        }
                    } else {
                        stalls = 0;
                    }
                    sent = next;
                }
                _ => return Err(error_of(&response)),
            }
        }
    }
}

/// A failure of the network under the request, not of the request: worth sending again.
fn passing(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::TimedOut | io::ErrorKind::ConnectionReset | io::ErrorKind::NotConnected
    )
}

/// Waits before the retry. Offline gets a little longer: the Mac that just woke says so for a
/// second or two before its network is back.
fn backoff(error: &io::Error, tries: u32) {
    let first = if error.kind() == io::ErrorKind::NotConnected { 700 } else { 300 };
    thread::sleep(Duration::from_millis(first << tries));
}

fn retryable(response: &Response) -> bool {
    match response.status {
        429 | 500 | 502 | 503 | 504 => true,
        403 => {
            let reply: Value = serde_json::from_slice(&response.body).unwrap_or(Value::Null);
            let reason = reply["error"]["errors"][0]["reason"].as_str().unwrap_or_default();
            reason == "rateLimitExceeded" || reason == "userRateLimitExceeded"
        }
        _ => false,
    }
}

fn answer(response: Response) -> Result<Value, Error> {
    if !(200..300).contains(&response.status) {
        return Err(error_of(&response));
    }
    if response.body.is_empty() {
        return Ok(Value::Null);
    }
    serde_json::from_slice(&response.body)
        .map_err(|error| Error::Protocol(format!("Google Drive sent bad JSON: {error}")))
}

fn error_of(response: &Response) -> Error {
    let reply: Value = serde_json::from_slice(&response.body).unwrap_or(Value::Null);
    let message = reply["error"]["message"]
        .as_str()
        .map(str::to_owned)
        .unwrap_or_else(|| format!("Google Drive answered {}.", response.status));
    let code = match response.status {
        404 => NO_SUCH_FILE,
        401 | 403 => PERMISSION_DENIED,
        _ => FAILURE,
    };
    Error::Status { code, message }
}

#[cfg(test)]
mod shortcut_tests {
    use super::*;

    #[test]
    fn shortcut_preserves_own_id_for_mutations_and_target_id_for_browsing() {
        let json = json!({
            "id": "shortcut-123",
            "name": "Shared Project",
            "mimeType": SHORTCUT,
            "shortcutDetails": {
                "targetId": "target-folder-999",
                "targetMimeType": FOLDER
            }
        });
        let (name, item) = item_of(&json, None).expect("shortcut parsed");
        assert_eq!(name, "Shared Project");
        assert_eq!(item.id, "target-folder-999");
        assert_eq!(item.own_id(), "shortcut-123");
        assert_eq!(item.what, What::Folder);
    }
}
