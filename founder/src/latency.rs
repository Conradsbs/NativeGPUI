//! How long opening a split or a tab really takes on this Mac: from the key
//! press or click (the event's own timestamp) to the action, to the first
//! frame drawn and to the next one (by then the first is on screen). One line
//! per action in ~/Library/Logs/cbx finder/latency.log, kept small. Also any
//! moment the main thread was stuck for 200 ms or more (`stall`), whatever
//! was going on.

use std::cell::Cell;
use std::io::Write;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use objc2_foundation::{MainThreadMarker, NSProcessInfo};

struct Pending {
    what: &'static str,
    /// Input event to the action, in ms (none when no event started it).
    input: Option<f64>,
    at: Instant,
    drawn: Option<(f64, usize)>,
    /// Only this window's frames count (a new tab's, not the old window's).
    only: Option<gpui::WindowId>,
}

thread_local! {
    static PENDING: Cell<Option<Pending>> = const { Cell::new(None) };
}

/// The current input event's age, in ms.
fn input_age() -> Option<f64> {
    let mtm = MainThreadMarker::new()?;
    let event = objc2_app_kit::NSApplication::sharedApplication(mtm).currentEvent()?;
    let now = NSProcessInfo::processInfo().systemUptime();
    let age = (now - event.timestamp()) * 1000.;
    (0. ..5000.).contains(&age).then_some(age)
}

/// A window became key: timed only when no action already is (a new tab's
/// window becomes key as part of opening it).
pub(crate) fn begin_switch() {
    let pending = PENDING.take();
    let busy = pending.as_ref().is_some_and(|pending| pending.at.elapsed().as_millis() < 1000);
    PENDING.set(pending);
    if !busy {
        begin("tab switch");
    }
}

/// An action that should show on the next frame starts now.
pub(crate) fn begin(what: &'static str) {
    PENDING.set(Some(Pending { what, input: input_age(), at: Instant::now(), drawn: None, only: None }));
}


/// A one-off measurement, written as is.
pub(crate) fn note(what: &str, ms: f64) {
    write(&format!("{} {what:<10} {ms:.0} ms\n", stamp()));
}

/// A folder's first rows took `ms` to come, `index` of it spent waiting for
/// the search index's answers.
pub(crate) fn open(ms: f64, index: f64, rows: usize) {
    write(&format!("{} open       {ms:.0} ms (index {index:.0} ms), rows {rows}\n", stamp()));
}

/// A frame of the opened view is being drawn, showing `rows` rows.
pub(crate) fn drawn(window: &gpui::Window, rows: usize) {
    let Some(mut pending) = PENDING.take() else {
        return;
    };
    if pending.only.is_some_and(|only| only != window.window_handle().window_id()) {
        PENDING.set(Some(pending));
        return;
    }
    if pending.drawn.is_none() {
        pending.drawn = Some((pending.at.elapsed().as_secs_f64() * 1000., rows));
        // Queued behind the frame being drawn: runs once it is painted and
        // presented and the main thread is free again.
        let _ = window;
        unsafe { dispatch_async_f(&raw const _dispatch_main_q, std::ptr::null_mut(), after_frame) };
    }
    PENDING.set(Some(pending));
}

/// Main-thread stalls this long or longer are logged.
const STALL_MS: u64 = 200;

static PING_OUT: AtomicBool = AtomicBool::new(false);
static PING_SENT: AtomicU64 = AtomicU64::new(0);

fn since_start() -> u64 {
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_millis() as u64
}

/// Pings the main thread every 100 ms from a watchdog thread; a ping that
/// waits `STALL_MS` or longer is written down when it finally runs.
pub(crate) fn watch_stalls() {
    since_start();
    std::thread::Builder::new()
        .name("stall-watch".into())
        .spawn(|| loop {
            std::thread::sleep(Duration::from_millis(100));
            if !PING_OUT.swap(true, Ordering::AcqRel) {
                PING_SENT.store(since_start(), Ordering::Release);
                unsafe { dispatch_async_f(&raw const _dispatch_main_q, std::ptr::null_mut(), pinged) };
            }
        })
        .ok();
}

extern "C" fn pinged(_: *mut std::ffi::c_void) {
    let waited = since_start().saturating_sub(PING_SENT.load(Ordering::Acquire));
    PING_OUT.store(false, Ordering::Release);
    if waited >= STALL_MS {
        note("stall", waited as f64);
    }
}

#[repr(C)]
struct DispatchQueue {
    _private: [u8; 0],
}

unsafe extern "C" {
    static _dispatch_main_q: DispatchQueue;
    fn dispatch_async_f(
        queue: *const DispatchQueue,
        context: *mut std::ffi::c_void,
        work: extern "C" fn(*mut std::ffi::c_void),
    );
}

extern "C" fn after_frame(_: *mut std::ffi::c_void) {
    shown();
}

fn shown() {
    let Some(pending) = PENDING.take() else {
        return;
    };
    let Some((drawn, rows)) = pending.drawn else {
        return;
    };
    let shown = pending.at.elapsed().as_secs_f64() * 1000.;
    let input = pending.input.map_or("-".to_string(), |ms| format!("{ms:.0}"));
    let line = format!(
        "{} {:<10} input→action {input} ms, →drawn {drawn:.0} ms, →presented {shown:.0} ms, rows {rows}\n",
        stamp(),
        pending.what,
    );
    write(&line);
}

fn stamp() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.as_millis());
    format!("{secs}")
}

fn write(line: &str) {
    let Some(home) = std::env::var_os("HOME") else {
        return;
    };
    let dir = std::path::Path::new(&home).join("Library/Logs/cbx finder");
    if std::fs::create_dir_all(&dir).is_err() {
        return;
    }
    let path = dir.join("latency.log");
    if std::fs::metadata(&path).is_ok_and(|meta| meta.len() > 256 * 1024) {
        std::fs::remove_file(&path).ok();
    }
    if let Ok(mut file) = std::fs::OpenOptions::new().create(true).append(true).open(&path) {
        file.write_all(line.as_bytes()).ok();
    }
}
