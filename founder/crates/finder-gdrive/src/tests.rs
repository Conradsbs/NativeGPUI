//! A stand-in Drive server on the loopback answers the real client over real NSURLSession HTTP.

use std::collections::HashMap;
use std::io::{BufRead as _, BufReader, Read as _, Write as _};
use std::net::{TcpListener, TcpStream};
use std::sync::Arc;
use std::thread;

use parking_lot::Mutex;
use serde_json::{Value, json};

use super::*;
use crate::text::{base64url, format_time, parse_time, sha256, unescape};

#[derive(Clone)]
struct Node {
    name: String,
    parent: String,
    mime: String,
    data: Vec<u8>,
    mtime: String,
    trashed: bool,
}

#[derive(Default)]
struct State {
    files: HashMap<String, Node>,
    next: u32,
    sessions: HashMap<String, (Option<String>, Value, Vec<u8>, u64)>,
    tokens_issued: u32,
    /// The next API request answers 401 / 503 once.
    expire_once: bool,
    busy_once: bool,
    /// The next token request answers 503, or has its connection cut without an answer.
    token_busy_once: bool,
    token_cut_once: bool,
    /// The next API request has its connection cut without an answer.
    cut_once: bool,
    /// Every token request is cut, as with the network away.
    token_down: bool,
    token_asked: u32,
    requests: Vec<String>,
    port: u16,
}

impl State {
    fn add(&mut self, name: &str, parent: &str, mime: &str, data: &[u8]) -> String {
        self.next += 1;
        let id = format!("id{}", self.next);
        self.files.insert(
            id.clone(),
            Node {
                name: name.into(),
                parent: parent.into(),
                mime: mime.into(),
                data: data.into(),
                mtime: "2024-05-06T07:08:09.000Z".into(),
                trashed: false,
            },
        );
        id
    }

    fn json(&self, id: &str) -> Value {
        let node = &self.files[id];
        let mut file = json!({"id": id, "name": node.name, "mimeType": node.mime, "modifiedTime": node.mtime});
        if !node.mime.starts_with(NATIVE_PREFIX) {
            file["size"] = json!(node.data.len().to_string());
        }
        if node.mime.starts_with("image/") {
            file["thumbnailLink"] = json!(format!("http://127.0.0.1:{}/thumb/{id}=s220", self.port));
        }
        file
    }
}

type Shared = Arc<Mutex<State>>;

struct Req {
    method: String,
    path: String,
    query: HashMap<String, String>,
    headers: HashMap<String, String>,
    body: Vec<u8>,
}

fn serve() -> (Shared, String) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let state: Shared = Arc::default();
    state.lock().port = port;
    let shared = state.clone();
    thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let state = shared.clone();
            thread::spawn(move || connection(stream, state));
        }
    });
    (state, format!("http://127.0.0.1:{port}"))
}

fn connection(stream: TcpStream, state: Shared) {
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let mut out = stream;
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).unwrap_or(0) == 0 {
            return;
        }
        let mut parts = line.split_whitespace();
        let method = parts.next().unwrap_or_default().to_owned();
        let target = parts.next().unwrap_or_default().to_owned();
        let mut headers = HashMap::new();
        loop {
            let mut header = String::new();
            reader.read_line(&mut header).unwrap();
            let header = header.trim_end();
            if header.is_empty() {
                break;
            }
            if let Some((name, value)) = header.split_once(':') {
                headers.insert(name.trim().to_ascii_lowercase(), value.trim().to_owned());
            }
        }
        let len: usize = headers.get("content-length").and_then(|l| l.parse().ok()).unwrap_or(0);
        let mut body = vec![0; len];
        reader.read_exact(&mut body).unwrap();
        let (path, query) = target.split_once('?').unwrap_or((&target, ""));
        let query = query
            .split('&')
            .filter_map(|pair| pair.split_once('='))
            .map(|(k, v)| (k.to_owned(), unescape(v)))
            .collect();
        let req = Req {
            method,
            path: path.to_owned(),
            query,
            headers,
            body,
        };
        let (status, extra, body) = handle(&state, &req);
        if status == CUT {
            return;
        }
        let reason = match status {
            200 => "OK",
            204 => "No Content",
            206 => "Partial Content",
            308 => "Permanent Redirect",
            _ => "X",
        };
        let mut head = format!("HTTP/1.1 {status} {reason}\r\nContent-Length: {}\r\n", body.len());
        for (name, value) in extra {
            head.push_str(&format!("{name}: {value}\r\n"));
        }
        head.push_str("\r\n");
        out.write_all(head.as_bytes()).unwrap();
        out.write_all(&body).unwrap();
    }
}

/// Not a status: the connection closes with nothing sent, as when a network drops.
const CUT: u16 = 0;

fn ok(value: Value) -> (u16, Vec<(String, String)>, Vec<u8>) {
    (200, vec![("Content-Type".into(), "application/json".into())], value.to_string().into_bytes())
}

fn fail(status: u16, message: &str) -> (u16, Vec<(String, String)>, Vec<u8>) {
    (status, vec![], json!({"error": {"message": message}}).to_string().into_bytes())
}

fn handle(state: &Shared, req: &Req) -> (u16, Vec<(String, String)>, Vec<u8>) {
    let mut s = state.lock();
    s.requests.push(format!("{} {}", req.method, req.path));
    if req.path == "/token" {
        s.token_asked += 1;
        if s.token_down {
            return (CUT, vec![], vec![]);
        }
        if std::mem::take(&mut s.token_cut_once) {
            return (CUT, vec![], vec![]);
        }
        if std::mem::take(&mut s.token_busy_once) {
            return fail(503, "busy");
        }
        s.tokens_issued += 1;
        return ok(json!({"access_token": format!("t{}", s.tokens_issued), "expires_in": 3600}));
    }
    let expected = format!("Bearer t{}", s.tokens_issued);
    if req.headers.get("authorization") != Some(&expected) || s.expire_once {
        s.expire_once = false;
        return fail(401, "expired");
    }
    if s.busy_once {
        s.busy_once = false;
        return fail(503, "busy");
    }
    if std::mem::take(&mut s.cut_once) {
        return (CUT, vec![], vec![]);
    }
    let body: Value = serde_json::from_slice(&req.body).unwrap_or(Value::Null);
    let parts: Vec<&str> = req.path.trim_start_matches('/').split('/').collect();
    match (req.method.as_str(), parts.as_slice()) {
        ("GET", ["thumb", rest]) => (200, vec![], format!("thumb:{rest}").into_bytes()),
        ("GET", ["drive", "v3", "drives"]) => ok(json!({"drives": []})),
        ("GET", ["drive", "v3", "about"]) => ok(json!({
            "user": {"emailAddress": "me@example.com"},
            "storageQuota": {"limit": "1000", "usage": "250"}
        })),
        ("GET", ["drive", "v3", "files", "root"]) => ok(json!({"id": "ROOT"})),
        ("GET", ["drive", "v3", "files"]) => {
            let q = &req.query["q"];
            let parent = q.split('\'').nth(1).unwrap_or_default().to_owned();
            // Drive's alias for My Drive, and its answer for a folder that is no more.
            let parent = if parent == "root" { "ROOT".to_owned() } else { parent };
            if !parent.is_empty() && parent != "ROOT" && !s.files.contains_key(&parent) {
                return fail(404, "File not found.");
            }
            let mut ids: Vec<String> = (s.files.iter())
                .filter(|(_, node)| node.parent == parent && !node.trashed)
                .map(|(id, _)| id.clone())
                .collect();
            ids.sort();
            // Two per page, so every listing pages.
            let from: usize = req.query.get("pageToken").map_or(0, |p| p.parse().unwrap());
            let page: Vec<Value> = ids.iter().skip(from).take(2).map(|id| s.json(id)).collect();
            let mut reply = json!({"files": page});
            if from + 2 < ids.len() {
                reply["nextPageToken"] = json!((from + 2).to_string());
            }
            ok(reply)
        }
        ("GET", ["drive", "v3", "files", id]) if req.query.get("alt").map(String::as_str) == Some("media") => {
            let Some(node) = s.files.get(*id) else {
                return fail(404, "File not found");
            };
            match req.headers.get("range") {
                Some(range) => {
                    let (a, b) = range.trim_start_matches("bytes=").split_once('-').unwrap();
                    let (a, b): (usize, usize) = (a.parse().unwrap(), b.parse().unwrap());
                    if a >= node.data.len() {
                        return (416, vec![], vec![]);
                    }
                    (206, vec![], node.data[a..=b.min(node.data.len() - 1)].to_vec())
                }
                None => (200, vec![], node.data.clone()),
            }
        }
        ("POST", ["drive", "v3", "files"]) => {
            let parent = body["parents"][0].as_str().unwrap().to_owned();
            let id = s.add(body["name"].as_str().unwrap(), &parent, body["mimeType"].as_str().unwrap(), b"");
            ok(s.json(&id))
        }
        ("POST", ["drive", "v3", "files", id, "copy"]) => {
            let Some(node) = s.files.get(*id).cloned() else {
                return fail(404, "File not found");
            };
            let parent = body["parents"][0].as_str().unwrap();
            let new = s.add(body["name"].as_str().unwrap(), parent, &node.mime, &node.data);
            ok(s.json(&new))
        }
        ("PATCH", ["drive", "v3", "files", id]) => {
            let id = id.to_string();
            let Some(node) = s.files.get_mut(&id) else {
                return fail(404, "File not found");
            };
            if let Some(name) = body["name"].as_str() {
                node.name = name.into();
            }
            if body["trashed"] == json!(true) {
                node.trashed = true;
            }
            if let Some(mtime) = body["modifiedTime"].as_str() {
                node.mtime = mtime.into();
            }
            if let Some(into) = req.query.get("addParents") {
                assert_eq!(req.query.get("removeParents"), Some(&node.parent));
                node.parent = into.clone();
            }
            ok(s.json(&id))
        }
        ("DELETE", ["drive", "v3", "files", id]) => {
            let id = id.to_string();
            s.files.remove(&id);
            (204, vec![], vec![])
        }
        (method, ["upload", "drive", "v3", "files", rest @ ..]) => {
            let existing = rest.first().map(|id| id.to_string());
            match req.query["uploadType"].as_str() {
                "multipart" => {
                    let boundary = req.headers["content-type"].split("boundary=").nth(1).unwrap().to_owned();
                    let text = req.body.clone();
                    let sep = format!("--{boundary}");
                    let pieces: Vec<&[u8]> = split_bytes(&text, sep.as_bytes());
                    let meta_part = pieces[1];
                    let data_part = pieces[2];
                    let meta_at = find(meta_part, b"\r\n\r\n").unwrap() + 4;
                    let meta: Value = serde_json::from_slice(trim_crlf(&meta_part[meta_at..])).unwrap();
                    let data_at = find(data_part, b"\r\n\r\n").unwrap() + 4;
                    let data = trim_crlf(&data_part[data_at..]).to_vec();
                    let id = store(&mut s, method, existing, &meta, data);
                    ok(s.json(&id))
                }
                "resumable" => {
                    s.next += 1;
                    let session = format!("s{}", s.next);
                    let total: u64 = req.headers["x-upload-content-length"].parse().unwrap();
                    s.sessions.insert(session.clone(), (existing, body, Vec::new(), total));
                    let location = format!("http://127.0.0.1:{}/session/{session}", s.port);
                    (200, vec![("Location".into(), location)], vec![])
                }
                other => panic!("upload type {other}"),
            }
        }
        ("PUT", ["session", session]) => {
            let session = session.to_string();
            let range = req.headers["content-range"].clone();
            let (span, total) = range.trim_start_matches("bytes ").split_once('/').unwrap();
            let start: usize = span.split_once('-').unwrap().0.parse().unwrap();
            let (existing, meta, mut data, total_was) = s.sessions.remove(&session).unwrap();
            assert_eq!(total.parse::<u64>().unwrap(), total_was);
            assert_eq!(start, data.len(), "chunks arrive in order");
            data.extend_from_slice(&req.body);
            if (data.len() as u64) < total_was {
                let last = data.len() - 1;
                s.sessions.insert(session, (existing, meta, data, total_was));
                return (308, vec![("Range".into(), format!("bytes=0-{last}"))], vec![]);
            }
            let method = if existing.is_some() { "PATCH" } else { "POST" };
            let id = store(&mut s, method, existing, &meta, data);
            ok(s.json(&id))
        }
        _ => fail(400, &format!("unhandled {} {}", req.method, req.path)),
    }
}

fn store(s: &mut State, method: &str, existing: Option<String>, meta: &Value, data: Vec<u8>) -> String {
    let id = match (method, existing) {
        ("PATCH", Some(id)) => id,
        _ => {
            let parent = meta["parents"][0].as_str().unwrap().to_owned();
            s.add(meta["name"].as_str().unwrap(), &parent, "application/octet-stream", b"")
        }
    };
    let node = s.files.get_mut(&id).unwrap();
    node.data = data;
    if let Some(mtime) = meta["modifiedTime"].as_str() {
        node.mtime = mtime.into();
    }
    id
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|window| window == needle)
}

fn split_bytes<'a>(mut hay: &'a [u8], sep: &[u8]) -> Vec<&'a [u8]> {
    let mut out = Vec::new();
    while let Some(at) = find(hay, sep) {
        out.push(&hay[..at]);
        hay = &hay[at + sep.len()..];
    }
    out.push(hay);
    out
}

fn trim_crlf(bytes: &[u8]) -> &[u8] {
    bytes.strip_suffix(b"\r\n").unwrap_or(bytes)
}

fn connect(base: &str) -> Drive {
    let mut client = Client::new("client", "secret");
    client.token_base = base.to_owned();
    Drive::connect_at(client, base, "me@example.com", "refresh".into(), None).unwrap()
}

fn names(drive: &Drive, dir: &str) -> Vec<String> {
    let mut names: Vec<String> = drive.list(dir).unwrap().into_iter().map(|e| e.name).collect();
    names.sort();
    names
}

fn scratch(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("finder-gdrive-test-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn browsing_resolves_paths_pages_and_names_duplicates() {
    let (state, base) = serve();
    {
        let mut s = state.lock();
        let photos = s.add("Photos", "ROOT", FOLDER, b"");
        s.add("a.png", &photos, "image/png", b"PNGDATA");
        s.add("notes.txt", "ROOT", "text/plain", b"hello");
        s.add("notes.txt", "ROOT", "text/plain", b"second");
        s.add("Plan", "ROOT", "application/vnd.google-apps.document", b"");
        s.add("a/b", "ROOT", "text/plain", b"slash");
    }
    let drive = connect(&base);
    assert_eq!(names(&drive, "/"), ["My Drive", "Shared with me"]);
    assert_eq!(
        names(&drive, "/My Drive"),
        ["Photos", "Plan.gdoc", "a:b", "notes 2.txt", "notes.txt"]
    );
    let entry = drive.stat("/My Drive/Photos").unwrap();
    assert_eq!(entry.kind(), finder_sftp::Kind::Dir);
    // Never listed: resolving lists the parent on the way.
    let png = drive.stat("/My Drive/Photos/a.png").unwrap();
    assert_eq!((png.kind(), png.size), (finder_sftp::Kind::File, Some(7)));
    assert_eq!(png.mtime, Some(parse_time("2024-05-06T07:08:09Z").unwrap() as u32));
    assert_eq!(drive.read_range("/My Drive/notes 2.txt", 1, 3).unwrap(), b"eco");
    assert_eq!(drive.read_range("/My Drive/notes.txt", 3, 100).unwrap(), b"lo");
    assert!(drive.read_range("/My Drive/notes.txt", 5, 10).unwrap().is_empty());
    assert!(drive.stat("/My Drive/missing").unwrap_err().is_not_found());
    assert!(drive.is_native("/My Drive/Plan.gdoc"));
    assert_eq!(native_kind("Plan.gdoc"), Some("Google Docs document"));
    let thumb = drive.thumbnail("/My Drive/Photos/a.png", 640).unwrap().unwrap();
    assert!(String::from_utf8(thumb).unwrap().ends_with("=s640-rj"));
    assert_eq!(drive.thumbnail("/My Drive/notes.txt", 640).unwrap(), None);
    let space = drive.statvfs("/").unwrap();
    assert_eq!((space.total, space.available), (1000, 750));
}

#[test]
fn a_young_listing_answers_misses_without_asking_again() {
    let (state, base) = serve();
    state.lock().add("x.txt", "ROOT", "text/plain", b"x");
    let drive = connect(&base);
    drive.list("/My Drive").unwrap();
    let before = state.lock().requests.len();
    for n in 0..20 {
        assert!(drive.stat(&format!("/My Drive/free {n}.txt")).unwrap_err().is_not_found());
    }
    assert!(drive.stat("/My Drive/x.txt").is_ok());
    assert_eq!(state.lock().requests.len(), before, "no requests for cached answers");
}

#[test]
fn a_lapsed_token_renews_once_and_a_busy_server_is_retried() {
    let (state, base) = serve();
    state.lock().add("x.txt", "ROOT", "text/plain", b"x");
    let drive = connect(&base);
    state.lock().expire_once = true;
    assert_eq!(names(&drive, "/My Drive"), ["x.txt"]);
    assert_eq!(state.lock().tokens_issued, 2);
    state.lock().busy_once = true;
    assert_eq!(drive.read_range("/My Drive/x.txt", 0, 1).unwrap(), b"x");
}

#[test]
fn files_go_up_and_come_down_intact() {
    let (state, base) = serve();
    let drive = connect(&base);
    let dir = scratch("updown");
    drive.mkdir("/My Drive/Up").unwrap();
    assert!(drive.mkdir("/My Drive/Up").is_err(), "no second folder of one name");
    // Small: one multipart request. Large: resumable, three chunks.
    let small: Vec<u8> = (0..100_000u32).map(|n| (n % 251) as u8).collect();
    let large: Vec<u8> = (0..(CHUNK as usize * 2 + 12345)).map(|n| (n % 241) as u8).collect();
    for (name, data) in [("small.bin", &small), ("large.bin", &large)] {
        let local = dir.join(name);
        fs::write(&local, data).unwrap();
        let mut ticks = 0;
        drive
            .upload(&local, &format!("/My Drive/Up/{name}"), &mut |_, _| {
                ticks += 1;
                true
            })
            .unwrap();
        assert!(ticks >= 2);
        let back = dir.join(format!("back-{name}"));
        let mut last = (0, 0);
        drive
            .download(&format!("/My Drive/Up/{name}"), &back, &mut |done, total| {
                last = (done, total);
                true
            })
            .unwrap();
        assert_eq!(&fs::read(&back).unwrap(), data, "{name}");
        assert_eq!(last, (data.len() as u64, data.len() as u64));
        let mtime = fs::metadata(&local).unwrap().modified().unwrap();
        let back_mtime = fs::metadata(&back).unwrap().modified().unwrap();
        let secs = |t: std::time::SystemTime| t.duration_since(UNIX_EPOCH).unwrap().as_secs();
        assert_eq!(secs(mtime), secs(back_mtime), "modification time travels");
    }
    // Replacing keeps the file's id: no duplicate appears.
    let local = dir.join("small.bin");
    fs::write(&local, b"replaced").unwrap();
    drive.upload(&local, "/My Drive/Up/small.bin", &mut |_, _| true).unwrap();
    assert_eq!(names(&drive, "/My Drive/Up"), ["large.bin", "small.bin"]);
    assert_eq!(drive.read_all("/My Drive/Up/small.bin", 100).unwrap(), b"replaced");
    let uploads = state.lock().files.values().filter(|n| n.name == "small.bin").count();
    assert_eq!(uploads, 1);
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_cancelled_transfer_stops_and_leaves_nothing() {
    let (state, base) = serve();
    let big: Vec<u8> = vec![7; CHUNK as usize * 3];
    state.lock().add("big.bin", "ROOT", "application/octet-stream", &big);
    let drive = connect(&base);
    let dir = scratch("cancel");
    let local = dir.join("big.bin");
    let error = drive.download("/My Drive/big.bin", &local, &mut |_, _| false).unwrap_err();
    assert!(matches!(error, Error::Cancelled));
    assert!(!local.exists());
    fs::write(&local, &big).unwrap();
    let mut calls = 0;
    let error = drive
        .upload(&local, "/My Drive/up.bin", &mut |_, _| {
            calls += 1;
            calls < 3
        })
        .unwrap_err();
    assert!(matches!(error, Error::Cancelled));
    assert!(drive.stat("/My Drive/up.bin").is_err());
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn rename_move_copy_trash_and_delete() {
    let (state, base) = serve();
    let (doc, a) = {
        let mut s = state.lock();
        let a = s.add("A", "ROOT", FOLDER, b"");
        s.add("B", "ROOT", FOLDER, b"");
        let doc = s.add("Plan", &a, "application/vnd.google-apps.document", b"");
        s.add("f.txt", &a, "text/plain", b"data");
        (doc, a)
    };
    let drive = connect(&base);
    drive.rename("/My Drive/A/Plan.gdoc", "/My Drive/A/Budget.gdoc").unwrap();
    assert_eq!(state.lock().files[&doc].name, "Budget", "a native keeps a bare title");
    drive.rename("/My Drive/A/f.txt", "/My Drive/B/g.txt").unwrap();
    assert_eq!(names(&drive, "/My Drive/B"), ["g.txt"]);
    assert_eq!(names(&drive, "/My Drive/A"), ["Budget.gdoc"]);
    assert!(drive.rename("/My Drive/B/g.txt", "/My Drive/B/g.txt").is_ok());
    drive.copy_data("/My Drive/B/g.txt", "/My Drive/A/g copy.txt").unwrap().unwrap();
    assert_eq!(drive.read_all("/My Drive/A/g copy.txt", 10).unwrap(), b"data");
    drive.set_mtime("/My Drive/A/g copy.txt", 1_000_000_000).unwrap();
    assert_eq!(drive.stat("/My Drive/A/g copy.txt").unwrap().mtime, Some(1_000_000_000));
    drive.trash("/My Drive/A/g copy.txt").unwrap();
    assert_eq!(names(&drive, "/My Drive/A"), ["Budget.gdoc"]);
    drive.remove("/My Drive/B/g.txt").unwrap();
    assert!(names(&drive, "/My Drive/B").is_empty());
    assert!(drive.remove("/My Drive").is_err(), "My Drive itself stays");
    assert!(drive.mkdir("/Shared with me/x").is_err());
    let dir = scratch("native");
    let link = dir.join("Budget.gdoc");
    drive.download("/My Drive/A/Budget.gdoc", &link, &mut |_, _| true).unwrap();
    let link: Value = serde_json::from_slice(&fs::read(&link).unwrap()).unwrap();
    assert_eq!(link["url"], format!("https://drive.google.com/open?id={doc}"));
    assert_eq!(
        drive.web_url("/My Drive/A").unwrap(),
        format!("https://drive.google.com/drive/folders/{a}")
    );
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn disconnecting_ends_every_call() {
    let (_state, base) = serve();
    let drive = connect(&base);
    drive.disconnect();
    assert!(matches!(drive.list("/My Drive"), Err(Error::Disconnected)));
}

#[test]
fn the_listing_cache_stays_bounded() {
    let mut tree = Tree::default();
    for n in 0..DIRS * 3 {
        tree.put(&format!("/d{n}"), HashMap::new());
    }
    assert_eq!(tree.dirs.len(), DIRS);
    assert_eq!(tree.order.len(), DIRS);
    assert!(tree.child("/d0", "x").is_none());
    tree.put("/a", HashMap::new());
    tree.put("/a/b", HashMap::new());
    tree.put("/ab", HashMap::new());
    tree.forget("/a");
    assert!(tree.child("/a/b", "x").is_none() && tree.child("/ab", "x").is_some());
    assert_eq!(tree.dirs.len(), tree.order.len());
}

#[test]
fn encodings() {
    assert_eq!(base64url(b""), "");
    assert_eq!(base64url(b"f"), "Zg");
    assert_eq!(base64url(b"fo"), "Zm8");
    assert_eq!(base64url(b"foobar"), "Zm9vYmFy");
    assert_eq!(base64url(&[0xfb, 0xff]), "-_8");
    // RFC 7636 appendix B.
    let verifier = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
    assert_eq!(base64url(&sha256(verifier.as_bytes())), "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM");
    assert_eq!(text::escape("a b/ü"), "a%20b%2F%C3%BC");
    assert_eq!(unescape("a%20b%2F%C3%BC+c%"), "a b/ü c%");
    assert_eq!(text::quoted("it's a\\b"), "'it\\'s a\\\\b'");
    assert_eq!(parse_time("1970-01-01T00:00:00Z"), Some(0));
    assert_eq!(parse_time("2024-02-29T12:00:00.5+01:00"), Some(1709204400));
    assert_eq!(format_time(1709204400), "2024-02-29T11:00:00.000Z");
    for seconds in [0, 951782400, 1709204400, 4102444800] {
        assert_eq!(parse_time(&format_time(seconds)), Some(seconds));
    }
    assert_eq!(numbered("a.txt", 2), "a 2.txt");
    assert_eq!(numbered(".hidden", 3), ".hidden 3");
}

#[test]
fn the_keychain_dump_names_only_our_accounts() {
    let dump = "keychain: \"/k\"\nclass: \"genp\"\nattributes:\n    \"acct\"<blob>=\"me@example.com\"\n    \"svce\"<blob>=\"cbx finder Google Drive\"\n\
                keychain: \"/k\"\nclass: \"genp\"\nattributes:\n    \"acct\"<blob>=\"other\"\n    \"svce\"<blob>=\"Something else\"\n";
    assert_eq!(keychain::parse_accounts(dump), ["me@example.com"]);
}

fn kept(base: &str, root: Option<&str>) -> Drive {
    let mut client = Client::new("client", "secret");
    client.token_base = base.to_owned();
    Drive::kept_at(client, base, "me@example.com", root.map(str::to_owned), || Some("refresh".into()))
}

#[test]
fn a_kept_sign_in_is_ready_without_a_request_and_browses_before_it_knows_my_drives_id() {
    let (state, base) = serve();
    {
        let mut s = state.lock();
        let photos = s.add("Photos", "ROOT", FOLDER, b"");
        s.add("a.png", &photos, "image/png", b"PNGDATA");
    }
    let drive = kept(&base, None);
    assert_eq!(drive.account(), "me@example.com");
    assert!(state.lock().requests.is_empty(), "making the session asks nothing");
    assert_eq!(drive.known("/My Drive"), None);
    assert_eq!(names(&drive, "/My Drive"), ["Photos"]);
    assert_eq!(names(&drive, "/My Drive/Photos"), ["a.png"]);
    let asked = state.lock().requests.clone();
    assert!(!asked.iter().any(|request| request.ends_with("/files/root")), "{asked:?}");
    // Changing what is in My Drive needs its real id, asked for once.
    drive.mkdir("/My Drive/New").unwrap();
    drive.rename("/My Drive/Photos/a.png", "/My Drive/a.png").unwrap();
    drive.rename("/My Drive/a.png", "/My Drive/New/a.png").unwrap();
    assert_eq!(names(&drive, "/My Drive/New"), ["a.png"]);
    assert_eq!(drive.known("/My Drive"), Some(("ROOT".into(), true)));
    let roots = |state: &Shared| {
        let asked = state.lock().requests.clone();
        asked.iter().filter(|request| request.ends_with("/files/root")).count()
    };
    assert_eq!(roots(&state), 1);
    assert!(drive.remove("/My Drive").is_err(), "My Drive itself can't be removed");

    // With the id remembered from last time, nothing asks for it again.
    let (state, base) = serve();
    let drive = kept(&base, Some("ROOT"));
    assert_eq!(drive.known("/My Drive"), Some(("ROOT".into(), true)));
    drive.mkdir("/My Drive/New").unwrap();
    assert_eq!(roots(&state), 0);
}

#[test]
fn a_token_renewal_the_network_dropped_is_tried_again() {
    let (state, base) = serve();
    state.lock().add("x.txt", "ROOT", "text/plain", b"x");
    let drive = kept(&base, None);
    state.lock().token_cut_once = true;
    assert_eq!(names(&drive, "/My Drive"), ["x.txt"]);
    // An hour on the token lapses, and this time Google's side stumbles.
    *drive.inner.token.lock() = None;
    state.lock().token_busy_once = true;
    assert_eq!(names(&drive, "/My Drive"), ["x.txt"]);
    // A request cut mid-way is sent again too.
    state.lock().cut_once = true;
    assert_eq!(names(&drive, "/My Drive"), ["x.txt"]);
    assert!(!drive.inner.closed.load(Ordering::Relaxed));
}

#[test]
fn a_kept_sign_in_whose_token_is_gone_says_signed_out() {
    let (_, base) = serve();
    let mut client = Client::new("client", "secret");
    client.token_base = base.clone();
    let drive = Drive::kept_at(client, &base, "me@example.com", None, || None);
    let Err(Error::Connect(text)) = drive.list("/My Drive") else {
        panic!("listing worked without a token");
    };
    assert_eq!(text, SIGNED_OUT);
    // From then on the session is closed, and says why.
    assert!(matches!(drive.list("/My Drive"), Err(Error::Disconnected)));
    assert!(drive.is_signed_out());
    let live = kept(&base, None);
    live.warm().unwrap();
    assert_eq!(live.known_root(), Some("ROOT"));
    live.disconnect();
    assert!(!live.is_signed_out(), "letting go of a session is not a sign-out");
}

#[test]
fn a_folder_replaced_by_its_namesake_is_found_again() {
    let (state, base) = serve();
    let old = {
        let mut s = state.lock();
        let old = s.add("Work", "ROOT", FOLDER, b"");
        s.add("old.txt", &old, "text/plain", b"old");
        old
    };
    let drive = connect(&base);
    assert_eq!(names(&drive, "/My Drive/Work"), ["old.txt"]);
    {
        // Elsewhere, the folder is deleted and another of its name made.
        let mut s = state.lock();
        s.files.remove(&old);
        let new = s.add("Work", "ROOT", FOLDER, b"");
        s.add("new.txt", &new, "text/plain", b"new");
    }
    assert_eq!(names(&drive, "/My Drive/Work"), ["new.txt"]);
    // A folder that is simply gone still says so.
    let gone = (state.lock().files.iter())
        .find(|(_, node)| node.name == "Work")
        .map(|(id, _)| id.clone())
        .unwrap();
    state.lock().files.remove(&gone);
    assert!(drive.list("/My Drive/Work").unwrap_err().is_not_found());
}

#[test]
fn a_queue_of_calls_does_not_each_wait_out_a_network_that_is_away() {
    let (state, base) = serve();
    state.lock().add("x.txt", "ROOT", "text/plain", b"x");
    let drive = kept(&base, None);
    state.lock().token_down = true;
    let began = Instant::now();
    thread::scope(|scope| {
        for _ in 0..12 {
            scope.spawn(|| assert!(matches!(drive.list("/My Drive"), Err(Error::Io(_)))));
        }
    });
    // One caller tried three times; the rest took its word for it.
    assert_eq!(state.lock().token_asked, 3);
    assert!(began.elapsed() < Duration::from_secs(3), "{:?}", began.elapsed());
    // The network is back: the very next call just works.
    state.lock().token_down = false;
    assert_eq!(names(&drive, "/My Drive"), ["x.txt"]);
}
