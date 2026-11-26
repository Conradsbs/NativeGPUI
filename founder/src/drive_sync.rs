//! Live Google Drive upload tracking: subscribes to macOS File Provider `NSProgress`
//! publishers on every `~/Library/CloudStorage/GoogleDrive-*` root (0% idle CPU) and
//! pairs them with a zero-idle post-write `NSURL` ubiquitous-item watcher so every
//! upload shows smooth progress, throughput, and remaining time from the first millisecond.

use std::collections::{HashMap, HashSet, VecDeque};
use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::ptr::NonNull;
use std::sync::LazyLock;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use block2::{DynBlock, RcBlock};
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObjectProtocol};
use objc2::{AnyThread, DefinedClass, Message, define_class, msg_send};
use objc2_foundation::{
    NSArray, NSDictionary, NSKeyValueChangeKey, NSKeyValueObservingOptions, NSNumber, NSObject,
    NSObjectNSKeyValueObserverRegistration, NSProgress, NSProgressEstimatedTimeRemainingKey,
    NSProgressFileCompletedCountKey, NSProgressFileOperationKindDownloading,
    NSProgressFileOperationKindKey, NSProgressFileOperationKindReceiving,
    NSProgressFileOperationKindUploading, NSProgressFileTotalCountKey, NSProgressFileURLKey,
    NSProgressThroughputKey, NSProgressUnpublishingHandler, NSString, NSURL, NSURLResourceKey,
    NSURLUbiquitousItemIsUploadedKey, NSURLUbiquitousItemIsUploadingKey,
};
use parking_lot::Mutex;

use crate::data::byte_string;

/// How long the green "Uploaded to Google Drive" confirmation banner stays visible after completion.
const COMPLETED_BANNER_TTL: Duration = Duration::from_millis(1800);
/// Poll interval for pending local writes ONLY while pending items exist (exits immediately at idle).
const PENDING_POLL: Duration = Duration::from_millis(350);
/// If a locally written file never reports `isUploading` and already has a Drive item id after this, drop it.
const PENDING_STALE: Duration = Duration::from_secs(12);
/// EWMA smoothing factor for upload speed & ETA.
const EWMA_ALPHA: f64 = 0.30;
/// Maximum number of non-root Google Drive subdirectories watched simultaneously for per-file `NSProgress`.
const MAX_DYNAMIC_SUBS: usize = 32;

const KVO_KEYS: [&str; 11] = [
    "fractionCompleted",
    "completedUnitCount",
    "totalUnitCount",
    "indeterminate",
    "userInfo",
    "userInfo.NSProgressEstimatedTimeRemainingKey",
    "userInfo.NSProgressThroughputKey",
    "userInfo.NSProgressFileCompletedCountKey",
    "userInfo.NSProgressFileTotalCountKey",
    "userInfo.NSProgressFileOperationKindKey",
    "userInfo.NSProgressFileURLKey",
];

static NEXT_ID: AtomicU64 = AtomicU64::new(1);
static REV: AtomicU64 = AtomicU64::new(0);
static ACTIVE: AtomicBool = AtomicBool::new(false);
static PENDING_WORKER: AtomicBool = AtomicBool::new(false);
static DRIVE_SYNC: LazyLock<Mutex<DriveSync>> = LazyLock::new(|| Mutex::new(DriveSync::default()));

struct SendObj(#[allow(dead_code)] Retained<AnyObject>);
unsafe impl Send for SendObj {}
unsafe impl Sync for SendObj {}

struct SendBlock(#[allow(dead_code)] RcBlock<dyn Fn()>);
unsafe impl Send for SendBlock {}
unsafe impl Sync for SendBlock {}

struct SendObserver(Retained<DriveProgressObserver>);
unsafe impl Send for SendObserver {}
unsafe impl Sync for SendObserver {}

struct SendProgress(Retained<NSProgress>);
unsafe impl Send for SendProgress {}
unsafe impl Sync for SendProgress {}

struct ObserverIvars {
    id: u64,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[name = "NGDriveProgressObserver"]
    #[ivars = ObserverIvars]
    struct DriveProgressObserver;

    unsafe impl NSObjectProtocol for DriveProgressObserver {}

    impl DriveProgressObserver {
        #[unsafe(method(observeValueForKeyPath:ofObject:change:context:))]
        fn observe(
            &self,
            _key_path: Option<&NSString>,
            object: Option<&AnyObject>,
            _change: Option<&NSDictionary<NSKeyValueChangeKey, AnyObject>>,
            _context: *mut c_void,
        ) {
            let Some(obj) = object else {
                return;
            };
            let Some(progress) = obj.downcast_ref::<NSProgress>() else {
                return;
            };
            on_progress_updated(self.ivars().id, progress);
        }
    }
);

impl DriveProgressObserver {
    fn new(id: u64) -> Retained<Self> {
        let this = Self::alloc().set_ivars(ObserverIvars { id });
        unsafe { msg_send![super(this), init] }
    }
}

#[derive(Clone, Copy, Debug)]
struct RateTracker {
    started_at: Instant,
    last_sample_at: Instant,
    last_bytes: u64,
    last_fraction: f64,
    ewma_bps: Option<f64>,
    ewma_frac_rate: Option<f64>,
    ewma_apple_eta: Option<f64>,
}

impl RateTracker {
    fn new(now: Instant, bytes: u64, fraction: f64) -> Self {
        Self {
            started_at: now,
            last_sample_at: now,
            last_bytes: bytes,
            last_fraction: fraction,
            ewma_bps: None,
            ewma_frac_rate: None,
            ewma_apple_eta: None,
        }
    }

    fn update(
        &mut self,
        now: Instant,
        bytes: u64,
        fraction: f64,
        apple_eta: Option<f64>,
        apple_bps: Option<f64>,
    ) {
        if let Some(eta) = apple_eta.filter(|e| e.is_finite() && *e >= 0.0 && *e < 86_400.0 * 30.0)
        {
            self.ewma_apple_eta = Some(match self.ewma_apple_eta {
                Some(prev) => prev * (1.0 - EWMA_ALPHA) + eta * EWMA_ALPHA,
                None => eta,
            });
        }
        if let Some(bps) = apple_bps.filter(|b| b.is_finite() && *b >= 64.0) {
            self.ewma_bps = Some(match self.ewma_bps {
                Some(prev) => prev * (1.0 - EWMA_ALPHA) + bps * EWMA_ALPHA,
                None => bps,
            });
        }
        let dt = now.saturating_duration_since(self.last_sample_at).as_secs_f64();
        if dt < 0.15 {
            return;
        }
        if bytes > self.last_bytes {
            let inst_bps = (bytes - self.last_bytes) as f64 / dt;
            self.ewma_bps = Some(match self.ewma_bps {
                Some(prev) => prev * (1.0 - EWMA_ALPHA) + inst_bps * EWMA_ALPHA,
                None => inst_bps,
            });
        } else if bytes < self.last_bytes {
            // Reset if FileProvider rolled over into a new batch.
            self.ewma_bps = None;
        }
        if fraction > self.last_fraction + 1e-4 {
            let inst_rate = (fraction - self.last_fraction) / dt;
            self.ewma_frac_rate = Some(match self.ewma_frac_rate {
                Some(prev) => prev * (1.0 - EWMA_ALPHA) + inst_rate * EWMA_ALPHA,
                None => inst_rate,
            });
        } else if fraction + 0.05 < self.last_fraction {
            self.ewma_frac_rate = None;
        }
        self.last_sample_at = now;
        self.last_bytes = bytes;
        self.last_fraction = fraction;
    }

    fn eta_secs(&self, bytes_done: u64, bytes_total: u64, fraction: Option<f64>) -> Option<f64> {
        if let Some(eta) = self.ewma_apple_eta {
            return Some(eta);
        }
        if bytes_total > bytes_done {
            if let Some(bps) = self.ewma_bps.filter(|b| *b >= 64.0) {
                return Some((bytes_total - bytes_done) as f64 / bps);
            }
        }
        if let Some(frac) = fraction.filter(|f| *f > 0.005 && *f < 0.999) {
            if let Some(rate) = self.ewma_frac_rate.filter(|r| *r > 1e-5) {
                return Some((1.0 - frac) / rate);
            }
            let elapsed = self.last_sample_at.saturating_duration_since(self.started_at).as_secs_f64();
            if elapsed >= 0.4 {
                let avg_rate = frac / elapsed;
                if avg_rate > 1e-5 {
                    return Some((1.0 - frac) / avg_rate);
                }
            }
        }
        None
    }

    fn visual_fraction(&self, now: Instant, raw: Option<f64>) -> Option<f64> {
        let base = raw?;
        if base >= 0.999 {
            return Some(1.0);
        }
        let rate = self.ewma_frac_rate.unwrap_or(0.0);
        if rate <= 0.0 {
            return Some(base);
        }
        let dt = now
            .saturating_duration_since(self.last_sample_at)
            .as_secs_f64()
            .min(1.5);
        let drift = (rate * dt).min(0.04);
        Some((base + drift).min(0.99))
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum OpFilter {
    Upload,
    Ignore,
    PendingKind,
}

struct TrackedProgress {
    id: u64,
    root: PathBuf,
    path: Option<PathBuf>,
    is_domain_global: bool,
    filter: OpFilter,
    bytes_done: u64,
    bytes_total: u64,
    fraction: Option<f64>,
    indeterminate: bool,
    files_done: Option<u64>,
    files_total: Option<u64>,
    rate: RateTracker,
    progress: SendProgress,
    observer: SendObserver,
    _unpub: SendBlock,
}

#[derive(Clone, Debug)]
struct PendingWrite {
    root: PathBuf,
    path: PathBuf,
    total_bytes: u64,
    seen_uploading: bool,
    fraction: Option<f64>,
    rate: RateTracker,
    added_at: Instant,
}

#[derive(Clone, Debug)]
pub(crate) struct CompletedBanner {
    pub(crate) items: u64,
    pub(crate) bytes: u64,
    pub(crate) single_name: Option<String>,
    pub(crate) finished_at: Instant,
}

#[derive(Clone, Debug)]
pub(crate) struct FileUploadState {
    pub(crate) fraction: Option<f64>,
    pub(crate) eta_secs: Option<f64>,
    pub(crate) bytes_done: u64,
    pub(crate) bytes_total: u64,
    pub(crate) items_count: u64,
}

#[derive(Clone, Debug)]
pub(crate) struct UploadSummary {
    pub(crate) root: PathBuf,
    pub(crate) single_name: Option<String>,
    pub(crate) items_done: u64,
    pub(crate) items_total: u64,
    pub(crate) bytes_done: u64,
    pub(crate) bytes_total: u64,
    pub(crate) fraction: Option<f64>,
    pub(crate) bytes_per_sec: Option<f64>,
    pub(crate) eta_secs: Option<f64>,
    pub(crate) preparing: bool,
}

#[derive(Clone, Debug)]
pub(crate) struct DriveUploadRow {
    pub(crate) id: u64,
    pub(crate) path: PathBuf,
    pub(crate) title: String,
    pub(crate) bytes_done: u64,
    pub(crate) bytes_total: u64,
    pub(crate) fraction: Option<f64>,
    pub(crate) bytes_per_sec: Option<f64>,
    pub(crate) eta_secs: Option<f64>,
}

#[cfg(test)]
#[derive(Clone, Debug, Default)]
pub(crate) struct DriveSyncSnapshot {
    pub(crate) summary: Option<UploadSummary>,
    pub(crate) completed: Option<CompletedBanner>,
    pub(crate) per_path: HashMap<PathBuf, FileUploadState>,
    pub(crate) jobs: Vec<DriveUploadRow>,
}

#[derive(Default)]
struct DriveSync {
    subscribed_urls: HashSet<PathBuf>,
    pinned_subs: Vec<SendObj>,
    dynamic_subs: VecDeque<(PathBuf, SendObj)>,
    progresses: HashMap<u64, TrackedProgress>,
    pending: HashMap<PathBuf, PendingWrite>,
    completed: Option<CompletedBanner>,
    peak_items: u64,
    peak_bytes: u64,
    last_single_name: Option<String>,
    was_uploading: bool,
}

impl DriveSync {
    fn has_active_uploads(&self) -> bool {
        self.progresses
            .values()
            .any(|p| p.filter == OpFilter::Upload)
            || !self.pending.is_empty()
    }

    /// Deduplicates `TrackedProgress` entries when overlapping `NSProgress` subscribers
    /// (e.g. `GoogleDrive-<account>` and `My Drive`) both receive proxies for the same URL.
    fn dedup_upload_progresses(&self) -> Vec<&TrackedProgress> {
        let mut by_key: HashMap<(bool, Option<&Path>), &TrackedProgress> = HashMap::new();
        for p in self.progresses.values() {
            if p.filter != OpFilter::Upload {
                continue;
            }
            let key = (p.is_domain_global, p.path.as_deref());
            by_key
                .entry(key)
                .and_modify(|cur| {
                    let cur_score = (cur.bytes_done, cur.bytes_total, cur.id);
                    let new_score = (p.bytes_done, p.bytes_total, p.id);
                    if new_score > cur_score {
                        *cur = p;
                    }
                })
                .or_insert(p);
        }
        let mut out: Vec<&TrackedProgress> = by_key.into_values().collect();
        out.sort_by_key(|p| p.id);
        out
    }

    fn sync_active_flag(&mut self, now: Instant) -> bool {
        if let Some(done) = &self.completed {
            if now.saturating_duration_since(done.finished_at) >= COMPLETED_BANNER_TTL {
                self.completed = None;
            }
        }
        let uploading = self.has_active_uploads();
        if uploading {
            self.was_uploading = true;
            self.completed = None;
            // Track batch peaks so the brief completion banner reports what finished.
            let snap = self.build_summary(now);
            if let Some(s) = snap {
                self.peak_items = self.peak_items.max(s.items_total.max(1));
                self.peak_bytes = self.peak_bytes.max(s.bytes_total.max(s.bytes_done));
                if s.single_name.is_some() {
                    self.last_single_name = s.single_name;
                }
            }
        } else if self.was_uploading {
            self.was_uploading = false;
            if self.peak_items > 0 {
                self.completed = Some(CompletedBanner {
                    items: self.peak_items,
                    bytes: self.peak_bytes,
                    single_name: self.last_single_name.take(),
                    finished_at: now,
                });
                schedule_banner_expiry();
            }
            self.peak_items = 0;
            self.peak_bytes = 0;
        }
        let active = uploading || self.completed.is_some();
        ACTIVE.store(active, Ordering::Release);
        active
    }

    fn build_summary(&self, now: Instant) -> Option<UploadSummary> {
        let active_prog = self.dedup_upload_progresses();

        let globals: Vec<&TrackedProgress> = active_prog
            .iter()
            .copied()
            .filter(|p| p.is_domain_global)
            .collect();
        let per_file: Vec<&TrackedProgress> = active_prog
            .iter()
            .copied()
            .filter(|p| !p.is_domain_global)
            .collect();

        // Filter pending local writes already represented by a live NSProgress.
        let tracked_paths: HashSet<&Path> = per_file
            .iter()
            .filter_map(|p| p.path.as_deref())
            .collect();
        let global_roots: HashSet<&Path> = globals.iter().map(|p| p.root.as_path()).collect();
        let extra_pending: Vec<&PendingWrite> = self
            .pending
            .values()
            .filter(|pw| {
                !tracked_paths.contains(pw.path.as_path())
                    && !global_roots.contains(pw.root.as_path())
            })
            .collect();

        if globals.is_empty() && per_file.is_empty() && extra_pending.is_empty() {
            return None;
        }

        // Prefer domain-level global NSProgress for totals when present, enriching single-file name
        // from per-file NSProgress or pending writes when only one item is uploading.
        if !globals.is_empty() {
            let root = globals[0].root.clone();
            let mut bytes_done = 0u64;
            let mut bytes_total = 0u64;
            let mut items_done = 0u64;
            let mut items_total = 0u64;
            let mut bps_sum = 0.0f64;
            let mut has_bps = false;
            let mut max_eta: Option<f64> = None;
            let mut frac_weighted = 0.0f64;
            let mut frac_weight = 0.0f64;
            let mut any_determinate = false;

            for g in &globals {
                bytes_done = bytes_done.saturating_add(g.bytes_done);
                bytes_total = bytes_total.saturating_add(g.bytes_total);
                let ft = g.files_total.unwrap_or(1).max(1);
                let fd = g.files_done.unwrap_or(0).min(ft);
                items_total = items_total.saturating_add(ft);
                items_done = items_done.saturating_add(fd);
                if let Some(bps) = g.rate.ewma_bps {
                    bps_sum += bps;
                    has_bps = true;
                }
                let vf = g.rate.visual_fraction(now, g.fraction);
                if let Some(f) = vf {
                    let w = (g.bytes_total as f64).max(1.0);
                    frac_weighted += f * w;
                    frac_weight += w;
                    any_determinate = true;
                }
                if let Some(eta) = g.rate.eta_secs(g.bytes_done, g.bytes_total, g.fraction) {
                    max_eta = Some(max_eta.map_or(eta, |prev| prev.max(eta)));
                }
            }

            let single_name = if items_total <= 1 {
                per_file
                    .first()
                    .and_then(|p| p.path.as_deref())
                    .or_else(|| self.pending.values().next().map(|p| p.path.as_path()))
                    .and_then(|p| p.file_name())
                    .map(|n| n.to_string_lossy().into_owned())
            } else {
                None
            };

            let fraction = if any_determinate && frac_weight > 0.0 {
                Some((frac_weighted / frac_weight).clamp(0.0, 1.0))
            } else if bytes_total > 0 {
                Some((bytes_done as f64 / bytes_total as f64).clamp(0.0, 1.0))
            } else {
                None
            };

            return Some(UploadSummary {
                root,
                single_name,
                items_done,
                items_total: items_total.max(1),
                bytes_done,
                bytes_total,
                fraction,
                bytes_per_sec: has_bps.then_some(bps_sum),
                eta_secs: max_eta,
                preparing: fraction.is_none() && bytes_done == 0,
            });
        }

        // Aggregate across per-file NSProgress + pending writes.
        let root = per_file
            .first()
            .map(|p| p.root.clone())
            .or_else(|| extra_pending.first().map(|p| p.root.clone()))
            .unwrap_or_default();
        let mut bytes_done = 0u64;
        let mut bytes_total = 0u64;
        let mut items_total = 0u64;
        let mut bps_sum = 0.0f64;
        let mut has_bps = false;
        let mut max_eta: Option<f64> = None;
        let mut frac_weighted = 0.0f64;
        let mut frac_weight = 0.0f64;
        let mut any_determinate = false;

        for p in &per_file {
            bytes_done = bytes_done.saturating_add(p.bytes_done);
            bytes_total = bytes_total.saturating_add(p.bytes_total);
            items_total = items_total.saturating_add(p.files_total.unwrap_or(1).max(1));
            if let Some(bps) = p.rate.ewma_bps {
                bps_sum += bps;
                has_bps = true;
            }
            if let Some(f) = p.rate.visual_fraction(now, p.fraction) {
                let w = (p.bytes_total as f64).max(1.0);
                frac_weighted += f * w;
                frac_weight += w;
                any_determinate = true;
            }
            if let Some(eta) = p.rate.eta_secs(p.bytes_done, p.bytes_total, p.fraction) {
                max_eta = Some(max_eta.map_or(eta, |prev| prev.max(eta)));
            }
        }
        for pw in &extra_pending {
            bytes_total = bytes_total.saturating_add(pw.total_bytes);
            if let Some(f) = pw.rate.visual_fraction(now, pw.fraction) {
                let done = (pw.total_bytes as f64 * f).round() as u64;
                bytes_done = bytes_done.saturating_add(done);
                let w = (pw.total_bytes as f64).max(1.0);
                frac_weighted += f * w;
                frac_weight += w;
                any_determinate = true;
            }
            items_total = items_total.saturating_add(1);
            if let Some(eta) = pw.rate.eta_secs(
                pw.fraction
                    .map_or(0, |f| (pw.total_bytes as f64 * f) as u64),
                pw.total_bytes,
                pw.fraction,
            ) {
                max_eta = Some(max_eta.map_or(eta, |prev| prev.max(eta)));
            }
        }

        let single_name = if items_total == 1 {
            per_file
                .first()
                .and_then(|p| p.path.as_deref())
                .or_else(|| extra_pending.first().map(|p| p.path.as_path()))
                .and_then(|p| p.file_name())
                .map(|n| n.to_string_lossy().into_owned())
        } else {
            None
        };

        let fraction = if any_determinate && frac_weight > 0.0 {
            Some((frac_weighted / frac_weight).clamp(0.0, 1.0))
        } else {
            None
        };

        let eta_secs = max_eta.or_else(|| {
            if has_bps && bps_sum >= 64.0 && bytes_total > bytes_done {
                Some((bytes_total - bytes_done) as f64 / bps_sum)
            } else {
                None
            }
        });

        Some(UploadSummary {
            root,
            single_name,
            items_done: 0,
            items_total: items_total.max(1),
            bytes_done,
            bytes_total,
            fraction,
            bytes_per_sec: has_bps.then_some(bps_sum),
            eta_secs,
            preparing: fraction.is_none() && bytes_done == 0,
        })
    }

    fn build_jobs(&mut self, now: Instant) -> Vec<DriveUploadRow> {
        self.sync_active_flag(now);
        let summary = self.build_summary(now);
        let mut jobs: Vec<DriveUploadRow> = Vec::new();
        let mut seen_paths = HashSet::new();
        let active_per_file: Vec<&TrackedProgress> = self
            .dedup_upload_progresses()
            .into_iter()
            .filter(|p| !p.is_domain_global)
            .collect();

        for p in &active_per_file {
            let vf = p.rate.visual_fraction(now, p.fraction);
            let eta = p.rate.eta_secs(p.bytes_done, p.bytes_total, p.fraction);
            if let Some(path) = &p.path {
                seen_paths.insert(path.clone());
                let name = path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| "Google Drive".to_owned());
                jobs.push(DriveUploadRow {
                    id: p.id,
                    path: path.clone(),
                    title: format!("Uploading \u{201c}{name}\u{201d} to Google Drive"),
                    bytes_done: p.bytes_done,
                    bytes_total: p.bytes_total,
                    fraction: vf,
                    bytes_per_sec: p.rate.ewma_bps,
                    eta_secs: eta,
                });
            }
        }

        let has_global = self
            .progresses
            .values()
            .any(|p| p.filter == OpFilter::Upload && p.is_domain_global);
        if jobs.is_empty() && !has_global {
            let mut pending_list: Vec<&PendingWrite> = self.pending.values().collect();
            pending_list.sort_by_key(|pw| pw.added_at);
            for pw in pending_list {
                if seen_paths.contains(&pw.path) {
                    continue;
                }
                let vf = pw.rate.visual_fraction(now, pw.fraction);
                let done = vf.map_or(0, |f| (pw.total_bytes as f64 * f).round() as u64);
                let eta = pw.rate.eta_secs(done, pw.total_bytes, pw.fraction);
                let name = pw
                    .path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| "item".to_owned());
                jobs.push(DriveUploadRow {
                    id: 0xD000_0000 ^ hash_path(&pw.path),
                    path: pw.path.clone(),
                    title: format!("Uploading \u{201c}{name}\u{201d} to Google Drive"),
                    bytes_done: done,
                    bytes_total: pw.total_bytes,
                    fraction: vf,
                    bytes_per_sec: pw.rate.ewma_bps,
                    eta_secs: eta,
                });
            }
        }

        // If only domain-level global NSProgress exists, still expose a clean Progress Window row.
        if jobs.is_empty() {
            if let Some(s) = &summary {
                let title = match &s.single_name {
                    Some(name) => format!("Uploading \u{201c}{name}\u{201d} to Google Drive"),
                    None if s.items_total > 1 => {
                        format!(
                            "Uploading {} items to Google Drive",
                            crate::data::count(s.items_total as usize)
                        )
                    }
                    None => "Uploading to Google Drive".to_owned(),
                };
                jobs.push(DriveUploadRow {
                    id: 0xD000_0001,
                    path: s.root.clone(),
                    title,
                    bytes_done: s.bytes_done,
                    bytes_total: s.bytes_total,
                    fraction: s.fraction,
                    bytes_per_sec: s.bytes_per_sec,
                    eta_secs: s.eta_secs,
                });
            }
        }

        jobs
    }

    #[cfg(test)]
    fn build_snapshot(&mut self, now: Instant) -> DriveSyncSnapshot {
        self.sync_active_flag(now);
        let summary = self.build_summary(now);
        let jobs = self.build_jobs(now);
        let mut per_path: HashMap<PathBuf, FileUploadState> = HashMap::new();

        let mut add_path = |path: &Path, root: &Path, state: FileUploadState| {
            let mut cur: Option<&Path> = Some(path);
            while let Some(p) = cur {
                merge_file_state(&mut per_path, p, &state);
                if p == root {
                    break;
                }
                cur = p.parent();
            }
        };

        let mut seen_paths = HashSet::new();
        for p in self
            .dedup_upload_progresses()
            .into_iter()
            .filter(|p| !p.is_domain_global)
        {
            let vf = p.rate.visual_fraction(now, p.fraction);
            let eta = p.rate.eta_secs(p.bytes_done, p.bytes_total, p.fraction);
            let state = FileUploadState {
                fraction: vf,
                eta_secs: eta,
                bytes_done: p.bytes_done,
                bytes_total: p.bytes_total,
                items_count: p.files_total.unwrap_or(1).max(1),
            };
            if let Some(path) = &p.path {
                seen_paths.insert(path.clone());
                add_path(path, &p.root, state);
            }
        }
        for pw in self.pending.values() {
            if seen_paths.contains(&pw.path) {
                continue;
            }
            let vf = pw.rate.visual_fraction(now, pw.fraction);
            let done = vf.map_or(0, |f| (pw.total_bytes as f64 * f).round() as u64);
            let eta = pw.rate.eta_secs(done, pw.total_bytes, pw.fraction);
            add_path(
                &pw.path,
                &pw.root,
                FileUploadState {
                    fraction: vf,
                    eta_secs: eta,
                    bytes_done: done,
                    bytes_total: pw.total_bytes,
                    items_count: 1,
                },
            );
        }

        DriveSyncSnapshot {
            summary,
            completed: self.completed.clone(),
            per_path,
            jobs,
        }
    }
}

#[cfg(test)]
fn merge_file_state(
    map: &mut HashMap<PathBuf, FileUploadState>,
    path: &Path,
    add: &FileUploadState,
) {
    match map.get_mut(path) {
        Some(existing) => {
            existing.bytes_done = existing.bytes_done.saturating_add(add.bytes_done);
            existing.bytes_total = existing.bytes_total.saturating_add(add.bytes_total);
            existing.items_count = existing.items_count.saturating_add(add.items_count);
            existing.eta_secs = match (existing.eta_secs, add.eta_secs) {
                (Some(a), Some(b)) => Some(a.max(b)),
                (a, b) => a.or(b),
            };
            existing.fraction = if existing.bytes_total > 0 {
                Some((existing.bytes_done as f64 / existing.bytes_total as f64).clamp(0.0, 1.0))
            } else {
                match (existing.fraction, add.fraction) {
                    (Some(a), Some(b)) => Some(((a + b) * 0.5).clamp(0.0, 1.0)),
                    (a, b) => a.or(b),
                }
            };
        }
        None => {
            map.insert(path.to_path_buf(), add.clone());
        }
    }
}

fn hash_path(path: &Path) -> u64 {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};
    let mut h = DefaultHasher::new();
    path.hash(&mut h);
    h.finish()
}

fn bump() {
    REV.fetch_add(1, Ordering::Release);
    crate::read::EVENTS.ring();
}

fn schedule_banner_expiry() {
    std::thread::spawn(|| {
        std::thread::sleep(COMPLETED_BANNER_TTL + Duration::from_millis(80));
        let mut sync = DRIVE_SYNC.lock();
        sync.sync_active_flag(Instant::now());
        drop(sync);
        bump();
    });
}

/// Extracts `~/Library/CloudStorage/GoogleDrive-<account>` from any path inside Google Drive.
pub(crate) fn drive_root_of(path: &Path) -> Option<PathBuf> {
    // O(1) fast path: skip allocating/walking path components for non-Drive paths.
    if let Some(text) = path.to_str() {
        let needle = "/Library/CloudStorage/GoogleDrive-";
        let pos = text.find(needle)?;
        let after = pos + "/Library/CloudStorage/".len();
        let end = text[after..]
            .find('/')
            .map_or(text.len(), |slash| after + slash);
        return Some(PathBuf::from(&text[..end]));
    }
    let mut root = PathBuf::new();
    let mut saw_cloud_storage = false;
    for comp in path.components() {
        root.push(comp);
        if saw_cloud_storage {
            if comp
                .as_os_str()
                .to_str()
                .is_some_and(|name| name.starts_with("GoogleDrive-"))
            {
                return Some(root);
            }
            return None;
        }
        if comp.as_os_str() == "CloudStorage" {
            saw_cloud_storage = true;
        }
    }
    None
}

fn classify_progress(progress: &NSProgress, op_kind: Option<&NSString>) -> OpFilter {
    if let Some(op) = op_kind {
        if op == unsafe { NSProgressFileOperationKindUploading } {
            return OpFilter::Upload;
        }
        if op == unsafe { NSProgressFileOperationKindDownloading }
            || op == unsafe { NSProgressFileOperationKindReceiving }
        {
            return OpFilter::Ignore;
        }
    }
    let desc = progress.localizedDescription().to_string().to_ascii_lowercase();
    if desc.contains("upload") {
        return OpFilter::Upload;
    }
    if desc.contains("download") {
        return OpFilter::Ignore;
    }
    OpFilter::PendingKind
}

fn read_progress_fields(
    progress: &NSProgress,
) -> (
    OpFilter,
    Option<PathBuf>,
    u64,
    u64,
    Option<f64>,
    bool,
    Option<u64>,
    Option<u64>,
    Option<f64>,
    Option<f64>,
) {
    // Cross-process `_NSProgressProxy` instances on macOS expose `fileOperationKind`,
    // `fileURL`, `fileTotalCount`, `estimatedTimeRemaining`, and `throughput` inside
    // `userInfo`, while the convenience getters `.fileOperationKind()` / `.fileURL()`
    // return `nil`. Always check `userInfo` first and fall back to the direct getters.
    let user_info = progress.userInfo();
    let op_kind: Option<Retained<NSString>> = user_info
        .objectForKey(unsafe { NSProgressFileOperationKindKey })
        .and_then(|v| v.downcast::<NSString>().ok())
        .or_else(|| progress.fileOperationKind());
    let filter = classify_progress(progress, op_kind.as_deref());

    let file_url: Option<Retained<NSURL>> = user_info
        .objectForKey(unsafe { NSProgressFileURLKey })
        .and_then(|v| v.downcast::<NSURL>().ok())
        .or_else(|| progress.fileURL());
    let path = file_url
        .and_then(|url| url.path())
        .map(|p| PathBuf::from(p.to_string()));

    let completed = progress.completedUnitCount().max(0) as u64;
    let total = progress.totalUnitCount().max(0) as u64;
    let indeterminate = progress.isIndeterminate();
    let raw_frac = progress.fractionCompleted();
    let fraction = if indeterminate || (total == 0 && raw_frac <= 0.0) {
        None
    } else if raw_frac.is_finite() && raw_frac > 0.0 {
        Some(raw_frac.clamp(0.0, 1.0))
    } else if total > 0 {
        Some((completed as f64 / total as f64).clamp(0.0, 1.0))
    } else {
        None
    };

    let files_done = user_info
        .objectForKey(unsafe { NSProgressFileCompletedCountKey })
        .and_then(|v| v.downcast::<NSNumber>().ok())
        .or_else(|| progress.fileCompletedCount())
        .map(|n| n.longLongValue().max(0) as u64);
    let files_total = user_info
        .objectForKey(unsafe { NSProgressFileTotalCountKey })
        .and_then(|v| v.downcast::<NSNumber>().ok())
        .or_else(|| progress.fileTotalCount())
        .map(|n| n.longLongValue().max(0) as u64);
    let eta = user_info
        .objectForKey(unsafe { NSProgressEstimatedTimeRemainingKey })
        .and_then(|v| v.downcast::<NSNumber>().ok())
        .or_else(|| progress.estimatedTimeRemaining())
        .map(|n| n.doubleValue());
    let throughput = user_info
        .objectForKey(unsafe { NSProgressThroughputKey })
        .and_then(|v| v.downcast::<NSNumber>().ok())
        .or_else(|| progress.throughput())
        .map(|n| n.doubleValue());
    (
        filter,
        path,
        completed,
        total,
        fraction,
        indeterminate,
        files_done,
        files_total,
        eta,
        throughput,
    )
}

fn attach_kvo(progress: &NSProgress, observer: &DriveProgressObserver) {
    for key in KVO_KEYS {
        unsafe {
            progress.addObserver_forKeyPath_options_context(
                observer,
                &NSString::from_str(key),
                NSKeyValueObservingOptions::New,
                std::ptr::null_mut(),
            );
        }
    }
}

fn detach_kvo(progress: &NSProgress, observer: &DriveProgressObserver) {
    for key in KVO_KEYS {
        unsafe {
            progress.removeObserver_forKeyPath_context(
                observer,
                &NSString::from_str(key),
                std::ptr::null_mut(),
            );
        }
    }
}

fn on_progress_published(root: PathBuf, progress: &NSProgress) -> NSProgressUnpublishingHandler {
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    let now = Instant::now();
    let (
        filter,
        path,
        bytes_done,
        bytes_total,
        fraction,
        indeterminate,
        files_done,
        files_total,
        apple_eta,
        apple_bps,
    ) = read_progress_fields(progress);
    let is_domain_global = path.as_deref() == Some(root.as_path()) || path.is_none();
    let mut rate = RateTracker::new(now, bytes_done, fraction.unwrap_or(0.0));
    rate.update(now, bytes_done, fraction.unwrap_or(0.0), apple_eta, apple_bps);

    let observer = DriveProgressObserver::new(id);
    let unpub_block: RcBlock<dyn Fn()> = RcBlock::new(move || {
        on_progress_unpublished(id);
    });
    let unpub_ptr = RcBlock::as_ptr(&unpub_block);

    let retained_progress = progress.retain();
    attach_kvo(&retained_progress, &observer);

    {
        let mut sync = DRIVE_SYNC.lock();
        sync.progresses.insert(
            id,
            TrackedProgress {
                id,
                root,
                path,
                is_domain_global,
                filter,
                bytes_done,
                bytes_total,
                fraction,
                indeterminate,
                files_done,
                files_total,
                rate,
                progress: SendProgress(retained_progress),
                observer: SendObserver(observer),
                _unpub: SendBlock(unpub_block),
            },
        );
        sync.sync_active_flag(now);
    }
    if filter == OpFilter::Upload {
        bump();
    }
    unpub_ptr
}

fn on_progress_updated(id: u64, progress: &NSProgress) {
    let now = Instant::now();
    let (
        filter,
        path,
        bytes_done,
        bytes_total,
        fraction,
        indeterminate,
        files_done,
        files_total,
        apple_eta,
        apple_bps,
    ) = read_progress_fields(progress);
    let mut changed = false;
    {
        let mut sync = DRIVE_SYNC.lock();
        if let Some(entry) = sync.progresses.get_mut(&id) {
            if let Some(p) = path {
                entry.is_domain_global = p == entry.root;
                entry.path = Some(p);
            }
            if entry.filter != OpFilter::Upload && filter != OpFilter::PendingKind {
                entry.filter = filter;
            }
            entry.bytes_done = bytes_done;
            entry.bytes_total = bytes_total;
            entry.fraction = fraction;
            entry.indeterminate = indeterminate;
            entry.files_done = files_done;
            entry.files_total = files_total;
            entry
                .rate
                .update(now, bytes_done, fraction.unwrap_or(0.0), apple_eta, apple_bps);
            changed = entry.filter == OpFilter::Upload;
        }
        sync.sync_active_flag(now);
    }
    if changed {
        bump();
    }
}

fn on_progress_unpublished(id: u64) {
    let removed = {
        let mut sync = DRIVE_SYNC.lock();
        let removed = sync.progresses.remove(&id);
        if let Some(ref entry) = removed {
            if let Some(path) = &entry.path {
                sync.pending.remove(path);
            }
        }
        sync.sync_active_flag(Instant::now());
        removed
    };
    if let Some(entry) = removed {
        detach_kvo(&entry.progress.0, &entry.observer.0);
        if entry.filter == OpFilter::Upload {
            bump();
        }
    }
}

fn subscribe_dir(dir: PathBuf, pinned: bool) {
    {
        let sync = DRIVE_SYNC.lock();
        if sync.subscribed_urls.contains(&dir) {
            return;
        }
    }
    let canon = std::fs::canonicalize(&dir).unwrap_or_else(|_| dir.clone());
    {
        let mut sync = DRIVE_SYNC.lock();
        if sync.subscribed_urls.contains(&canon) {
            sync.subscribed_urls.insert(dir);
            return;
        }
        sync.subscribed_urls.insert(canon.clone());
        sync.subscribed_urls.insert(dir);
    }
    let root = drive_root_of(&canon).unwrap_or_else(|| canon.clone());
    let url = NSURL::fileURLWithPath(&NSString::from_str(&canon.to_string_lossy()));
    let root_for_block = root.clone();
    let handler: RcBlock<dyn Fn(NonNull<NSProgress>) -> NSProgressUnpublishingHandler> =
        RcBlock::new(move |progress: NonNull<NSProgress>| -> NSProgressUnpublishingHandler {
            on_progress_published(root_for_block.clone(), unsafe { progress.as_ref() })
        });
    let handler_ptr: *mut DynBlock<dyn Fn(NonNull<NSProgress>) -> NSProgressUnpublishingHandler> =
        RcBlock::as_ptr(&handler);
    let token = unsafe { NSProgress::addSubscriberForFileURL_withPublishingHandler(&url, handler_ptr) };
    drop(handler);

    let evicted = {
        let mut sync = DRIVE_SYNC.lock();
        if pinned {
            sync.pinned_subs.push(SendObj(token));
            None
        } else {
            sync.dynamic_subs.push_back((canon, SendObj(token)));
            if sync.dynamic_subs.len() > MAX_DYNAMIC_SUBS {
                if let Some((old_path, old_tok)) = sync.dynamic_subs.pop_front() {
                    sync.subscribed_urls.remove(&old_path);
                    Some(old_tok)
                } else {
                    None
                }
            } else {
                None
            }
        }
    };
    if let Some(old_tok) = evicted {
        unsafe { NSProgress::removeSubscriber(&old_tok.0) };
    }
}

fn subscribe_google_drive_account(root: PathBuf) {
    subscribe_dir(root.clone(), true);
    for child in ["My Drive", "Shared drives"] {
        let sub = root.join(child);
        if sub.is_dir() {
            subscribe_dir(sub, true);
        }
    }
}

/// Initializes `NSProgress` subscribers for all existing Google Drive CloudStorage roots.
pub(crate) fn init() {
    let Some(home) = std::env::var_os("HOME").map(PathBuf::from) else {
        return;
    };
    let cs = home.join("Library/CloudStorage");
    let Ok(entries) = std::fs::read_dir(cs) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        if name
            .to_str()
            .is_some_and(|s| s.starts_with("GoogleDrive-"))
        {
            subscribe_google_drive_account(entry.path());
        }
    }
}

/// Ensures we are subscribed to the Google Drive root AND the viewed directory `path`
/// (`NSProgress::addSubscriberForFileURL:` matches the directory itself + direct children).
/// Zero syscalls when off Google Drive or when `path` is already subscribed.
pub(crate) fn watch_path(path: &Path) {
    let Some(root) = drive_root_of(path) else {
        return;
    };
    {
        let sync = DRIVE_SYNC.lock();
        if sync.subscribed_urls.contains(path) && sync.subscribed_urls.contains(&root) {
            return;
        }
    }
    subscribe_google_drive_account(root.clone());
    if path != root {
        let dir = if path.is_dir() {
            path.to_path_buf()
        } else if let Some(parent) = path.parent() {
            parent.to_path_buf()
        } else {
            return;
        };
        if dir != root {
            subscribe_dir(dir, false);
        }
    }
}

struct UbiquitousUpload {
    is_uploaded: Option<bool>,
    is_uploading: bool,
    percent: Option<f64>,
}

#[allow(deprecated)]
fn query_ubiquitous_upload(path: &Path) -> Option<UbiquitousUpload> {
    let url = NSURL::fileURLWithPath(&NSString::from_str(&path.to_string_lossy()));
    let keys: Retained<NSArray<NSURLResourceKey>> = unsafe {
        NSArray::from_slice(&[
            NSURLUbiquitousItemIsUploadedKey,
            NSURLUbiquitousItemIsUploadingKey,
            objc2_foundation::NSURLUbiquitousItemPercentUploadedKey,
        ])
    };
    let dict = url.resourceValuesForKeys_error(&keys).ok()?;
    let bool_for = |key: &NSURLResourceKey| {
        dict.objectForKey(key)
            .and_then(|v| v.downcast::<NSNumber>().ok())
            .map(|n| n.boolValue())
    };
    let num_for = |key: &NSURLResourceKey| {
        dict.objectForKey(key)
            .and_then(|v| v.downcast::<NSNumber>().ok())
            .map(|n| n.doubleValue())
    };
    let is_uploaded = bool_for(unsafe { NSURLUbiquitousItemIsUploadedKey });
    let is_uploading = bool_for(unsafe { NSURLUbiquitousItemIsUploadingKey }).unwrap_or(false);
    let percent = num_for(unsafe { objc2_foundation::NSURLUbiquitousItemPercentUploadedKey })
        .filter(|p| p.is_finite() && *p >= 0.0)
        .map(|p| (if p > 1.0 { p / 100.0 } else { p }).clamp(0.0, 1.0));
    Some(UbiquitousUpload {
        is_uploaded,
        is_uploading,
        percent,
    })
}

fn collect_upload_files(path: &Path, out: &mut Vec<(PathBuf, u64)>, budget: &mut usize) {
    if *budget == 0 {
        return;
    }
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return;
    };
    if meta.is_file() {
        *budget -= 1;
        out.push((path.to_path_buf(), meta.len()));
    } else if meta.is_dir() {
        let Ok(rd) = std::fs::read_dir(path) else {
            return;
        };
        for entry in rd.flatten() {
            if *budget == 0 {
                break;
            }
            let child = entry.path();
            if child
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with('.'))
            {
                continue;
            }
            collect_upload_files(&child, out, budget);
        }
    }
}

/// Registers newly copied/moved/created items inside Google Drive so an upload animation
/// starts immediately even during the brief queue window before `fileproviderd` publishes
/// `NSProgress`. Zero overhead for non-Google-Drive paths.
pub(crate) fn note_local_writes(paths: &[PathBuf]) {
    let drive_paths: Vec<PathBuf> = paths
        .iter()
        .filter(|p| drive_root_of(p).is_some())
        .cloned()
        .collect();
    if drive_paths.is_empty() {
        return;
    }
    for p in &drive_paths {
        watch_path(p);
        if let Some(parent) = p.parent() {
            watch_path(parent);
        }
    }
    std::thread::spawn(move || {
        let mut files = Vec::new();
        let mut budget = 256;
        for p in &drive_paths {
            collect_upload_files(p, &mut files, &mut budget);
        }
        if files.is_empty() {
            return;
        }
        for (file, _) in &files {
            if let Some(parent) = file.parent() {
                watch_path(parent);
            }
        }
        let now = Instant::now();
        let mut added = false;
        {
            let mut sync = DRIVE_SYNC.lock();
            for (path, size) in files {
                let Some(root) = drive_root_of(&path) else {
                    continue;
                };
                if let Some(u) = query_ubiquitous_upload(&path) {
                    if u.is_uploaded == Some(true) && !u.is_uploading {
                        continue;
                    }
                }
                sync.pending.entry(path.clone()).or_insert_with(|| PendingWrite {
                    root,
                    path,
                    total_bytes: size,
                    seen_uploading: false,
                    fraction: None,
                    rate: RateTracker::new(now, 0, 0.0),
                    added_at: now,
                });
                added = true;
            }
            sync.sync_active_flag(now);
        }
        if added {
            bump();
            ensure_pending_worker();
        }
    });
}

fn ensure_pending_worker() {
    if PENDING_WORKER
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return;
    }
    std::thread::spawn(|| {
        loop {
            std::thread::sleep(PENDING_POLL);
            let paths: Vec<(PathBuf, u64, Instant, bool)> = {
                let sync = DRIVE_SYNC.lock();
                if sync.pending.is_empty() {
                    PENDING_WORKER.store(false, Ordering::Release);
                    return;
                }
                sync.pending
                    .values()
                    .map(|p| (p.path.clone(), p.total_bytes, p.added_at, p.seen_uploading))
                    .collect()
            };

            let now = Instant::now();
            let mut updates: Vec<(PathBuf, Option<(bool, Option<f64>)>)> = Vec::with_capacity(paths.len());
            for (path, _size, added_at, seen_uploading) in paths {
                if !path.exists() {
                    updates.push((path, None));
                    continue;
                }
                match query_ubiquitous_upload(&path) {
                    Some(u) if u.is_uploaded == Some(true) && !u.is_uploading => {
                        updates.push((path, None));
                    }
                    Some(u) => {
                        let stale = !u.is_uploading
                            && !seen_uploading
                            && now.saturating_duration_since(added_at) >= PENDING_STALE
                            && finder_fs::cloud::drive_item_id(&path).is_some();
                        if stale {
                            updates.push((path, None));
                        } else {
                            updates.push((path, Some((u.is_uploading, u.percent))));
                        }
                    }
                    None => {
                        if now.saturating_duration_since(added_at) >= PENDING_STALE {
                            updates.push((path, None));
                        }
                    }
                }
            }

            let mut changed = false;
            {
                let mut sync = DRIVE_SYNC.lock();
                for (path, next) in updates {
                    match next {
                        None => {
                            if sync.pending.remove(&path).is_some() {
                                changed = true;
                            }
                        }
                        Some((uploading, pct)) => {
                            if let Some(pw) = sync.pending.get_mut(&path) {
                                if uploading && !pw.seen_uploading {
                                    pw.seen_uploading = true;
                                    changed = true;
                                }
                                if let Some(frac) = pct {
                                    let done = (pw.total_bytes as f64 * frac).round() as u64;
                                    pw.rate.update(now, done, frac, None, None);
                                    if pw.fraction.map_or(true, |prev| (prev - frac).abs() > 0.005) {
                                        pw.fraction = Some(frac);
                                        changed = true;
                                    }
                                }
                            }
                        }
                    }
                }
                sync.sync_active_flag(now);
                if sync.pending.is_empty() {
                    PENDING_WORKER.store(false, Ordering::Release);
                    drop(sync);
                    if changed {
                        bump();
                    }
                    return;
                }
            }
            if changed {
                bump();
            }
        }
    });
}

/// Fast lock-free check used on every frame: `false` at idle (zero locks, zero animation frames).
pub(crate) fn is_active() -> bool {
    ACTIVE.load(Ordering::Acquire)
}

/// Monotonic revision bumped whenever Google Drive upload state changes.
pub(crate) fn rev() -> u64 {
    REV.load(Ordering::Acquire)
}

/// True while at least one Google Drive upload is actively in flight (excludes completion banner).
pub(crate) fn has_uploads() -> bool {
    if !is_active() {
        return false;
    }
    DRIVE_SYNC.lock().has_active_uploads()
}

/// Lightweight banner snapshot (zero HashMap/Vec allocations at 60–120fps).
pub(crate) fn banner_snapshot() -> (Option<UploadSummary>, Option<CompletedBanner>) {
    if !is_active() {
        return (None, None);
    }
    let now = Instant::now();
    let mut sync = DRIVE_SYNC.lock();
    sync.sync_active_flag(now);
    (sync.build_summary(now), sync.completed.clone())
}

/// Active Google Drive upload rows for the Progress Window.
pub(crate) fn jobs_snapshot() -> Vec<DriveUploadRow> {
    if !is_active() {
        return Vec::new();
    }
    DRIVE_SYNC.lock().build_jobs(Instant::now())
}

/// Full current snapshot for tests.
#[cfg(test)]
pub(crate) fn snapshot() -> DriveSyncSnapshot {
    if !is_active() {
        return DriveSyncSnapshot::default();
    }
    DRIVE_SYNC.lock().build_snapshot(Instant::now())
}

/// Fast per-row lookup for List & Column views: single atomic load when idle (zero locks).
/// Matches either an uploading file directly or an ancestor folder containing uploading files.
pub(crate) fn file_state_for(path_str: &str) -> Option<FileUploadState> {
    if !is_active() {
        return None;
    }
    let target = Path::new(path_str);
    drive_root_of(target)?;
    let now = Instant::now();
    let sync = DRIVE_SYNC.lock();
    let mut agg: Option<FileUploadState> = None;
    let mut seen_paths = HashSet::new();
    let mut merge = |state: FileUploadState| match &mut agg {
        Some(existing) => {
            existing.bytes_done = existing.bytes_done.saturating_add(state.bytes_done);
            existing.bytes_total = existing.bytes_total.saturating_add(state.bytes_total);
            existing.items_count = existing.items_count.saturating_add(state.items_count);
            existing.eta_secs = match (existing.eta_secs, state.eta_secs) {
                (Some(a), Some(b)) => Some(a.max(b)),
                (a, b) => a.or(b),
            };
            existing.fraction = if existing.bytes_total > 0 {
                Some((existing.bytes_done as f64 / existing.bytes_total as f64).clamp(0.0, 1.0))
            } else {
                match (existing.fraction, state.fraction) {
                    (Some(a), Some(b)) => Some(((a + b) * 0.5).clamp(0.0, 1.0)),
                    (a, b) => a.or(b),
                }
            };
        }
        None => agg = Some(state),
    };

    for p in sync.dedup_upload_progresses() {
        if p.is_domain_global {
            continue;
        }
        let Some(p_path) = &p.path else {
            continue;
        };
        if p_path == target || p_path.starts_with(target) {
            seen_paths.insert(p_path.clone());
            merge(FileUploadState {
                fraction: p.rate.visual_fraction(now, p.fraction),
                eta_secs: p.rate.eta_secs(p.bytes_done, p.bytes_total, p.fraction),
                bytes_done: p.bytes_done,
                bytes_total: p.bytes_total,
                items_count: p.files_total.unwrap_or(1).max(1),
            });
        }
    }
    for pw in sync.pending.values() {
        if seen_paths.contains(&pw.path) {
            continue;
        }
        if pw.path == target || pw.path.starts_with(target) {
            let vf = pw.rate.visual_fraction(now, pw.fraction);
            let done = vf.map_or(0, |f| (pw.total_bytes as f64 * f).round() as u64);
            merge(FileUploadState {
                fraction: vf,
                eta_secs: pw.rate.eta_secs(done, pw.total_bytes, pw.fraction),
                bytes_done: done,
                bytes_total: pw.total_bytes,
                items_count: 1,
            });
        }
    }
    agg
}

/// Returns the trailing sidebar circular progress value for a sidebar row id:
/// `None` when idle, `Some(-1.0)` for indeterminate spinning, or `Some(0.0..=1.0)` for pie fill.
pub(crate) fn sidebar_progress_for(row_id: &str) -> Option<f64> {
    if !is_active() {
        return None;
    }
    let row_root = drive_root_of(Path::new(row_id))?;
    let sync = DRIVE_SYNC.lock();
    let summary = sync.build_summary(Instant::now())?;
    if summary.root != row_root {
        return None;
    }
    Some(summary.fraction.unwrap_or(-1.0))
}

/// Quantized bucket for sidebar updates so `NSOutlineView` only updates when progress moves >= 2%.
pub(crate) fn sidebar_progress_bucket() -> Option<i16> {
    if !is_active() {
        return None;
    }
    let sync = DRIVE_SYNC.lock();
    let summary = sync.build_summary(Instant::now())?;
    Some(match summary.fraction {
        Some(f) => ((f.clamp(0.0, 1.0) * 50.0).round() as i16) * 2,
        None => -1,
    })
}

/// Human-friendly ETA string for the upload banner & Progress window.
pub(crate) fn format_eta(secs: f64) -> String {
    if !secs.is_finite() || secs < 0.0 {
        return "Estimating time\u{2026}".to_owned();
    }
    if secs < 2.5 {
        return "A few seconds left".to_owned();
    }
    if secs <= 15.0 {
        let s = secs.ceil() as u64;
        return format!("{s} seconds left");
    }
    if secs <= 55.0 {
        let s = (secs / 5.0).ceil().max(1.0) as u64 * 5;
        return format!("About {s} seconds left");
    }
    if secs < 90.0 {
        return "About a minute left".to_owned();
    }
    if secs < 600.0 {
        let total = secs.round() as u64;
        let m = total / 60;
        let s = (total % 60 / 5) * 5;
        return if s == 0 {
            format!("About {m} min left")
        } else {
            format!("{m}m {s:02}s left")
        };
    }
    if secs < 3_300.0 {
        let m = (secs / 60.0).round() as u64;
        return format!("About {m} minutes left");
    }
    if secs < 5_400.0 {
        return "About an hour left".to_owned();
    }
    let total_m = (secs / 60.0).round() as u64;
    let h = total_m / 60;
    let m = total_m % 60;
    if h < 24 && m >= 5 {
        format!("About {h} hr {m} min left")
    } else if h < 24 {
        format!("About {h} hours left")
    } else {
        let d = (secs / 86_400.0).round() as u64;
        if d <= 1 {
            "About a day left".to_owned()
        } else {
            format!("About {d} days left")
        }
    }
}

/// Compact ETA for inline per-row pills (`18s`, `2m 15s`, `1h 20m`).
pub(crate) fn format_eta_compact(secs: f64) -> String {
    if !secs.is_finite() || secs < 0.0 {
        return String::new();
    }
    if secs < 60.0 {
        let s = secs.ceil().max(1.0) as u64;
        return format!("{s}s");
    }
    let total_s = secs.round() as u64;
    let m = total_s / 60;
    let s = total_s % 60;
    if m < 10 {
        format!("{m}m {s:02}s")
    } else if m < 60 {
        format!("{m}m")
    } else {
        let h = m / 60;
        let rem_m = m % 60;
        if rem_m == 0 {
            format!("{h}h")
        } else {
            format!("{h}h {rem_m}m")
        }
    }
}

/// Stats caption (`"48.2 MB of 120 MB (40%) · 5.4 MB/s"`) for banner and Progress window.
pub(crate) fn format_stats(
    bytes_done: u64,
    bytes_total: u64,
    fraction: Option<f64>,
    bytes_per_sec: Option<f64>,
    eta_secs: Option<f64>,
    include_eta: bool,
) -> String {
    let mut parts = Vec::new();
    if bytes_total > 0 {
        let pct = fraction.map(|f| (f * 100.0).round() as u64);
        match pct {
            Some(p) => parts.push(format!(
                "{} of {} ({p}%)",
                byte_string(bytes_done),
                byte_string(bytes_total)
            )),
            None => parts.push(format!(
                "{} of {}",
                byte_string(bytes_done),
                byte_string(bytes_total)
            )),
        }
    } else if let Some(f) = fraction {
        parts.push(format!("{}%", (f * 100.0).round() as u64));
    }
    if let Some(bps) = bytes_per_sec.filter(|b| *b >= 1024.0) {
        parts.push(format!("{}/s", byte_string(bps as u64)));
    }
    if include_eta {
        match eta_secs {
            Some(eta) => parts.push(format_eta(eta)),
            None => parts.push("Estimating time\u{2026}".to_owned()),
        }
    }
    if parts.is_empty() {
        "Preparing upload\u{2026}".to_owned()
    } else {
        parts.join(" \u{2013} ")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_google_drive_root_from_nested_paths() {
        let nested = Path::new(
            "/Users/me/Library/CloudStorage/GoogleDrive-user@gmail.com/My Drive/Videos/clip.mp4",
        );
        assert_eq!(
            drive_root_of(nested).as_deref(),
            Some(Path::new(
                "/Users/me/Library/CloudStorage/GoogleDrive-user@gmail.com"
            ))
        );
        let root = Path::new("/Users/me/Library/CloudStorage/GoogleDrive-user@gmail.com");
        assert_eq!(drive_root_of(root).as_deref(), Some(root));
        assert_eq!(drive_root_of(Path::new("/Users/me/Desktop/clip.mp4")), None);
    }

    #[test]
    fn rate_tracker_estimates_throughput_eta_and_smooth_interpolation() {
        let t0 = Instant::now();
        let mut tracker = RateTracker::new(t0, 0, 0.0);
        // 10 MB/s over 1s on a 100 MB file -> 9s remaining.
        tracker.update(t0 + Duration::from_secs(1), 10_000_000, 0.10, None, None);
        tracker.update(t0 + Duration::from_secs(2), 20_000_000, 0.20, None, None);
        let eta = tracker
            .eta_secs(20_000_000, 100_000_000, Some(0.20))
            .expect("eta must be estimated");
        assert!(
            (eta - 8.0).abs() < 0.5,
            "expected ~8s remaining, got {eta:.2}s"
        );
        // 0.25s after last sample, visual_fraction glides smoothly ahead without overshooting +0.04.
        let vf = tracker
            .visual_fraction(t0 + Duration::from_millis(2250), Some(0.20))
            .unwrap();
        assert!(vf > 0.21 && vf <= 0.24, "expected smooth glide, got {vf}");
    }

    #[test]
    fn format_eta_outputs_clear_human_readable_durations() {
        assert_eq!(format_eta(1.5), "A few seconds left");
        assert_eq!(format_eta(11.2), "12 seconds left");
        assert_eq!(format_eta(32.0), "About 35 seconds left");
        assert_eq!(format_eta(70.0), "About a minute left");
        assert_eq!(format_eta(135.0), "2m 15s left");
        assert_eq!(format_eta(4_500.0), "About an hour left");
        assert_eq!(format_eta(6_000.0), "About 1 hr 40 min left");

        assert_eq!(format_eta_compact(14.2), "15s");
        assert_eq!(format_eta_compact(135.0), "2m 15s");
        assert_eq!(format_eta_compact(4_800.0), "1h 20m");
    }

    #[test]
    fn live_kvo_dedup_rollup_sidebar_and_completion_lifecycle() {
        use objc2_foundation::NSProgressKindFile;

        let dir = std::env::temp_dir().join(format!(
            "ng_drive_sync_kvo_{}",
            std::process::id()
        ));
        let fake_root = dir.join("Library/CloudStorage/GoogleDrive-test@example.com");
        let my_drive = fake_root.join("My Drive");
        let file = my_drive.join("movie.mp4");
        std::fs::create_dir_all(&my_drive).unwrap();
        std::fs::write(&file, b"hello").unwrap();
        let canon_file = std::fs::canonicalize(&file).unwrap();
        let canon_root = drive_root_of(&canon_file).unwrap();
        let canon_parent = canon_file.parent().unwrap().to_path_buf();

        let prog = NSProgress::progressWithTotalUnitCount(100_000_000);
        prog.setKind(Some(unsafe { NSProgressKindFile }));
        prog.setFileOperationKind(Some(unsafe { NSProgressFileOperationKindUploading }));
        prog.setFileURL(Some(&NSURL::fileURLWithPath(&NSString::from_str(
            &canon_file.to_string_lossy(),
        ))));
        prog.setFileTotalCount(Some(&NSNumber::new_i64(1)));

        // Simulate two overlapping subscribers (e.g. root + My Drive) both observing the same progress
        // to verify deduplication never double-counts bytes or duplicates Progress Window rows.
        let unpub1 = on_progress_published(canon_root.clone(), &prog);
        let unpub2 = on_progress_published(canon_root.clone(), &prog);
        assert!(has_uploads());
        assert!(is_active());

        // Trigger real Objective-C KVO callbacks on NGDriveProgressObserver.
        prog.setCompletedUnitCount(25_000_000);
        prog.setEstimatedTimeRemaining(Some(&NSNumber::new_f64(15.0)));
        prog.setThroughput(Some(&NSNumber::new_i64(5_000_000)));

        let snap = snapshot();
        let summary = snap.summary.expect("summary must be active during upload");
        assert_eq!(summary.single_name.as_deref(), Some("movie.mp4"));
        assert_eq!(
            summary.bytes_done, 25_000_000,
            "overlapping subscribers must be deduplicated, not double-counted"
        );
        assert_eq!(summary.bytes_total, 100_000_000);
        assert!(summary.fraction.unwrap_or(0.0) >= 0.24);
        let eta = summary.eta_secs.expect("ETA must be computed via KVO");
        assert!((eta - 15.0).abs() < 1.0, "expected ~15s ETA, got {eta}");
        assert_eq!(
            sidebar_progress_for(&canon_root.to_string_lossy()).map(|v| (v * 100.0).round() as i32),
            Some(25)
        );
        assert_eq!(sidebar_progress_bucket(), Some(26)); // quantized to nearest 2%
        assert!(
            snap.per_path.contains_key(&canon_file),
            "per-file upload state must be populated"
        );
        assert!(
            snap.per_path.contains_key(&canon_parent),
            "parent folder must roll up child upload state"
        );
        assert!(
            file_state_for(&canon_file.to_string_lossy()).is_some(),
            "file_state_for must match uploading file"
        );
        assert!(
            file_state_for(&canon_parent.to_string_lossy()).is_some(),
            "file_state_for must match ancestor folder"
        );
        assert_eq!(
            snap.jobs.len(),
            1,
            "overlapping subscribers must produce a single Progress Window job"
        );

        // Invoke both unpublishing handlers (same way Foundation does on NSProgress::unpublish).
        unsafe {
            (*unpub1).call(());
            (*unpub2).call(());
        }
        assert!(
            !has_uploads(),
            "uploads must clear immediately after unpublish"
        );
        let post_snap = snapshot();
        assert!(
            post_snap.completed.is_some(),
            "brief green completion banner must appear after upload completes"
        );
        assert_eq!(
            post_snap.completed.as_ref().and_then(|c| c.single_name.as_deref()),
            Some("movie.mp4")
        );

        // Clean up global singleton state so other tests see idle.
        {
            let mut sync = DRIVE_SYNC.lock();
            sync.completed = None;
            sync.sync_active_flag(Instant::now());
        }
        assert!(!is_active());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
