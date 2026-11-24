//! Convert Media: re-encodes a movie, a sound or a picture to a chosen format, resolution, frame
//! rate and quality, or to fit a file size.

use std::cell::Cell;
use std::ffi::{CStr, c_char, c_void};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc;
use std::time::Duration;

use block2::RcBlock;
use objc2::encode::{Encoding, RefEncode};
use objc2::rc::{Retained, autoreleasepool};
use objc2::runtime::{AnyClass, AnyObject, Bool};
use objc2::{Message, msg_send};
use objc2_foundation::{NSArray, NSCopying, NSDictionary, NSError, NSNumber, NSString};

use super::{
    Affine, CFRelease, ImageFormat, Owned, Picture, Ref, Time, beside, cf, dict, key, number,
    object, staging, stem, unreadable, upright_properties,
};
use crate::ops::{io_error, name_of, split_name, url};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MediaFormat {
    Mp4H264,
    Mp4Hevc,
    MovHevc,
    M4a,
    Jpeg,
    Heif,
    Png,
}


/// What Convert Media makes of each item.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MediaSettings {
    pub format: MediaFormat,
    /// The shorter side in pixels, never above the source's; `None` keeps the source's.
    pub resolution: Option<u32>,
    /// Frames per second, never above the source's; `None` keeps the source's.
    pub frame_rate: Option<u32>,
    /// From 0, smallest, to 1, best. With a size limit, the most it may spend.
    pub quality: f64,
    /// The most bytes each converted file may take. Quality gives way to it.
    pub target_bytes: Option<u64>,
    /// A movie's sound goes along.
    pub audio: bool,
}

/// Shorter sides offered, with how they are named.
pub const RESOLUTIONS: [(u32, &str); 7] = [
    (2160, "2160p (4K)"),
    (1440, "1440p"),
    (1080, "1080p"),
    (720, "720p"),
    (540, "540p"),
    (480, "480p"),
    (360, "360p"),
];

pub const FRAME_RATES: [u32; 4] = [60, 30, 24, 15];

impl MediaFormat {
    pub const MOVIE: [MediaFormat; 4] = [
        MediaFormat::Mp4H264,
        MediaFormat::Mp4Hevc,
        MediaFormat::MovHevc,
        MediaFormat::M4a,
    ];
    pub const SOUND: [MediaFormat; 1] = [MediaFormat::M4a];
    pub const PICTURE: [MediaFormat; 3] = [MediaFormat::Jpeg, MediaFormat::Heif, MediaFormat::Png];

    pub fn title(self) -> &'static str {
        match self {
            MediaFormat::Mp4H264 => "MPEG-4 (H.264)",
            MediaFormat::Mp4Hevc => "MPEG-4 (HEVC)",
            MediaFormat::MovHevc => "QuickTime (HEVC)",
            MediaFormat::M4a => "Audio Only (AAC)",
            MediaFormat::Jpeg => "JPEG",
            MediaFormat::Heif => "HEIF",
            MediaFormat::Png => "PNG",
        }
    }

    pub fn ext(self) -> &'static str {
        match self {
            MediaFormat::Mp4H264 | MediaFormat::Mp4Hevc => "mp4",
            MediaFormat::MovHevc => "mov",
            MediaFormat::M4a => "m4a",
            MediaFormat::Jpeg => "jpeg",
            MediaFormat::Heif => "heic",
            MediaFormat::Png => "png",
        }
    }

    pub fn has_picture(self) -> bool {
        self != MediaFormat::M4a
    }

    pub fn is_still(self) -> bool {
        matches!(
            self,
            MediaFormat::Jpeg | MediaFormat::Heif | MediaFormat::Png
        )
    }

    pub fn is_lossy(self) -> bool {
        self != MediaFormat::Png
    }

    fn hevc(self) -> bool {
        matches!(self, MediaFormat::Mp4Hevc | MediaFormat::MovHevc)
    }

    fn still(self) -> Option<ImageFormat> {
        match self {
            MediaFormat::Jpeg => Some(ImageFormat::Jpeg),
            MediaFormat::Heif => Some(ImageFormat::Heif),
            MediaFormat::Png => Some(ImageFormat::Png),
            _ => None,
        }
    }
}

/// Bits per pixel per frame for H.264; HEVC needs about 60 % of it.
fn bits_per_pixel(quality: f64) -> f64 {
    0.03 + 0.11 * quality.clamp(0., 1.)
}

fn audio_bits(quality: f64) -> f64 {
    96_000. + 160_000. * quality.clamp(0., 1.)
}

fn still_quality(quality: f64) -> f64 {
    0.4 + 0.55 * quality.clamp(0., 1.)
}

/// `1500000` → "1.5 MB", as Finder counts.
pub fn size_label(bytes: u64) -> String {
    let (value, unit) = match bytes {
        b if b >= 1_000_000_000 => (b as f64 / 1e9, "GB"),
        b if b >= 1_000_000 => (b as f64 / 1e6, "MB"),
        b => (b as f64 / 1e3, "KB"),
    };
    let rounded = (value * 10.).round() / 10.;
    if rounded.fract() == 0. {
        format!("{} {unit}", rounded as u64)
    } else {
        format!("{rounded} {unit}")
    }
}

fn resolution_label(shorter: u32) -> String {
    format!("{shorter}p")
}

/// Where `item` converted lands: beside it, named for what changed.
fn destination(item: &Path, settings: &MediaSettings) -> PathBuf {
    let mut parts = vec![stem(item)];
    if let Some(shorter) = settings.resolution.filter(|_| settings.format.has_picture()) {
        parts.push(resolution_label(shorter));
    }
    if let Some(bytes) = settings.target_bytes {
        parts.push(size_label(bytes));
    }
    let same_ext = split_name(&name_of(item))
        .1
        .is_some_and(|ext| ext.eq_ignore_ascii_case(settings.format.ext()));
    if parts.len() == 1 && same_ext {
        parts.push("Converted".to_string());
    }
    beside(item, format!("{}.{}", parts.join(" "), settings.format.ext()))
}

fn cancelled() -> io::Error {
    io::Error::new(io::ErrorKind::Interrupted, "The conversion was stopped.")
}

fn too_small(item: &Path, bytes: u64) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidInput,
        format!(
            "\u{201c}{}\u{201d} can\u{2019}t be made as small as {}.",
            name_of(item),
            size_label(bytes)
        ),
    )
}

/// Converts `item`; `progress` hears how far along it is, from 0 to 1, and stops it by answering false.
pub fn convert_media(
    item: &Path,
    settings: &MediaSettings,
    progress: &dyn Fn(f64) -> bool,
) -> io::Result<PathBuf> {
    autoreleasepool(|_| {
        let dest = destination(item, settings);
        let staged = staging(&dest);
        let _ = std::fs::remove_file(&staged);
        let made = match settings.format.still() {
            Some(format) => convert_still(item, settings, format, &staged),
            None => convert_timed(item, settings, &staged, progress),
        };
        if let Err(err) = made {
            let _ = std::fs::remove_file(&staged);
            return Err(err);
        }
        if let Err(err) = std::fs::rename(&staged, &dest) {
            let _ = std::fs::remove_file(&staged);
            return Err(err);
        }
        Ok(dest)
    })
}

// MARK: Pictures

fn convert_still(
    item: &Path,
    settings: &MediaSettings,
    format: ImageFormat,
    staged: &Path,
) -> io::Result<()> {
    let picture = Picture::open(item)?;
    let (w, h) = picture.upright();
    let (longest, shorter) = (w.max(h), w.min(h).max(1));
    let mut side = match settings.resolution {
        Some(limit) if (limit as usize) < shorter => {
            (longest as f64 * limit as f64 / shorter as f64).round() as usize
        }
        _ => longest,
    };
    let metadata = upright_properties(picture.properties.as_deref());
    let write = |side: usize, quality: f64| -> io::Result<u64> {
        let image = picture.render(side).ok_or_else(|| unreadable(item))?;
        write_still(staged, format, image.0, &metadata, quality)?;
        Ok(std::fs::metadata(staged)?.len())
    };
    let Some(target) = settings.target_bytes else {
        write(side, still_quality(settings.quality))?;
        return Ok(());
    };
    let top = still_quality(settings.quality);
    for _ in 0..10 {
        let floor = if format == ImageFormat::Png {
            write(side, 1.)?
        } else {
            let at_top = write(side, top)?;
            if at_top <= target {
                return Ok(());
            }
            let floor = write(side, 0.05)?;
            if floor <= target {
                // The best quality that still fits, to within 1/64.
                let (mut low, mut high) = (0.05, top);
                for _ in 0..6 {
                    let mid = (low + high) / 2.;
                    if write(side, mid)? <= target {
                        low = mid;
                    } else {
                        high = mid;
                    }
                }
                write(side, low)?;
                return Ok(());
            }
            floor
        };
        if floor <= target {
            return Ok(());
        }
        // Bytes go roughly with pixels, so with the square of the side.
        let shrink = ((target as f64 / floor as f64).sqrt() * 0.95).min(0.9);
        let smaller = (side as f64 * shrink).floor() as usize;
        if smaller < 16 {
            break;
        }
        side = smaller;
    }
    Err(too_small(item, target))
}

#[link(name = "ImageIO", kind = "framework")]
unsafe extern "C" {
    fn CGImageDestinationCreateWithURL(url: Ref, kind: Ref, count: usize, options: Ref) -> Ref;
    fn CGImageDestinationAddImage(dest: Ref, image: Ref, properties: Ref);
    fn CGImageDestinationFinalize(dest: Ref) -> bool;
    static kCGImageDestinationLossyCompressionQuality: Ref;
}

fn write_still(
    dest: &Path,
    format: ImageFormat,
    image: Ref,
    metadata: &NSDictionary<NSString, AnyObject>,
    quality: f64,
) -> io::Result<()> {
    let (names, values) = metadata.to_vecs();
    let mut pairs: Vec<(Ref, Retained<AnyObject>)> = names
        .iter()
        .map(|name| cf(&**name))
        .zip(values)
        .collect();
    if format != ImageFormat::Png {
        let quality_key = unsafe { kCGImageDestinationLossyCompressionQuality };
        pairs.retain(|(name, _)| *key(*name) != *key(quality_key));
        pairs.push((quality_key, number(quality.clamp(0., 1.))));
    }
    let properties = dict(&pairs);
    let kind = NSString::from_str(format.uti());
    let out = Owned::new(unsafe {
        CGImageDestinationCreateWithURL(cf(&*url(dest)), cf(&*kind), 1, std::ptr::null())
    })
    .ok_or_else(|| unreadable(dest))?;
    unsafe { CGImageDestinationAddImage(out.0, image, cf(&*properties)) };
    if unsafe { CGImageDestinationFinalize(out.0) } {
        Ok(())
    } else {
        Err(unreadable(dest))
    }
}

// MARK: Movies and sounds

#[repr(C)]
struct SampleBuffer {
    _private: [u8; 0],
}

unsafe impl RefEncode for SampleBuffer {
    const ENCODING_REF: Encoding =
        Encoding::Pointer(&Encoding::Struct("opaqueCMSampleBuffer", &[]));
}

#[link(name = "CoreMedia", kind = "framework")]
unsafe extern "C" {
    fn CMTimeGetSeconds(time: Time) -> f64;
    fn CMSampleBufferGetPresentationTimeStamp(buffer: *mut SampleBuffer) -> Time;
}

#[link(name = "CoreVideo", kind = "framework")]
unsafe extern "C" {
    static kCVPixelBufferPixelFormatTypeKey: Ref;
}

#[link(name = "AVFoundation", kind = "framework")]
unsafe extern "C" {
    static AVMediaTypeVideo: &'static NSString;
    static AVMediaTypeAudio: &'static NSString;
    static AVFileTypeMPEG4: &'static NSString;
    static AVFileTypeQuickTimeMovie: &'static NSString;
    static AVFileTypeAppleM4A: &'static NSString;
    static AVVideoCodecKey: &'static NSString;
    static AVVideoCodecTypeH264: &'static NSString;
    static AVVideoCodecTypeHEVC: &'static NSString;
    static AVVideoWidthKey: &'static NSString;
    static AVVideoHeightKey: &'static NSString;
    static AVVideoCompressionPropertiesKey: &'static NSString;
    static AVVideoAverageBitRateKey: &'static NSString;
    static AVVideoMaxKeyFrameIntervalKey: &'static NSString;
    static AVVideoExpectedSourceFrameRateKey: &'static NSString;
    static AVFormatIDKey: &'static NSString;
    static AVSampleRateKey: &'static NSString;
    static AVNumberOfChannelsKey: &'static NSString;
    static AVEncoderBitRateKey: &'static NSString;
    static AVLinearPCMBitDepthKey: &'static NSString;
    static AVLinearPCMIsFloatKey: &'static NSString;
    static AVLinearPCMIsBigEndianKey: &'static NSString;
    static AVLinearPCMIsNonInterleaved: &'static NSString;
}

unsafe extern "C" {
    fn dispatch_queue_create(label: *const c_char, attributes: *const c_void) -> *mut c_void;
}

const PIXELS_420V: u32 = u32::from_be_bytes(*b"420v");
const LINEAR_PCM: u32 = u32::from_be_bytes(*b"lpcm");
const AAC: u32 = u32::from_be_bytes(*b"aac ");
const WRITER_COMPLETED: isize = 2;
const READER_FAILED: isize = 3;
/// Room left for the container and the encoder's drift from its average.
const HEADROOM: f64 = 0.96;
/// Below this many bits per pixel per frame, a picture that may shrink does.
const MIN_BITS_PER_PIXEL_H264: f64 = 0.05;
const MIN_BITS_PER_PIXEL_HEVC: f64 = 0.03;
const MIN_VIDEO_BITS: f64 = 50_000.;
/// AAC bit rates, best first, each at a channel count and sample rate Apple's encoder takes it at.
const AUDIO_STEPS: [(f64, i64, f64); 18] = [
    (320_000., 2, 48_000.),
    (256_000., 2, 48_000.),
    (192_000., 2, 48_000.),
    (160_000., 2, 48_000.),
    (128_000., 2, 48_000.),
    (112_000., 2, 48_000.),
    (96_000., 2, 48_000.),
    (80_000., 2, 48_000.),
    (64_000., 2, 48_000.),
    (56_000., 1, 44_100.),
    (48_000., 1, 44_100.),
    (40_000., 1, 44_100.),
    (32_000., 1, 44_100.),
    (28_000., 1, 24_000.),
    (24_000., 1, 24_000.),
    (20_000., 1, 24_000.),
    (16_000., 1, 24_000.),
    (12_000., 1, 16_000.),
];

/// The best step at most `wanted`, or the smallest there is.
fn audio_step(wanted: f64) -> (f64, i64, f64) {
    AUDIO_STEPS
        .into_iter()
        .find(|(bits, ..)| *bits <= wanted)
        .unwrap_or(AUDIO_STEPS[AUDIO_STEPS.len() - 1])
}

fn ns(key: &NSString) -> Ref {
    cf(key)
}

fn string_object(value: &NSString) -> Retained<AnyObject> {
    Retained::into_super(Retained::into_super(value.copy()))
}

fn int(value: i64) -> Retained<AnyObject> {
    object(NSNumber::new_i64(value))
}

fn flag(value: bool) -> Retained<AnyObject> {
    object(NSNumber::new_bool(value))
}

fn dict_object(pairs: &[(Ref, Retained<AnyObject>)]) -> Retained<AnyObject> {
    Retained::into_super(Retained::into_super(dict(pairs)))
}

fn first_track(asset: &AnyObject, kind: &NSString) -> Option<Retained<AnyObject>> {
    let tracks: Retained<NSArray<AnyObject>> = unsafe { msg_send![asset, tracksWithMediaType: kind] };
    tracks.firstObject()
}

/// What a file holds, as far as converting it goes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MediaFacts {
    /// 0 for a picture.
    pub seconds: f64,
    /// Stored width and height; a movie's track may turn them.
    pub natural: (f64, f64),
    /// Width and height as shown.
    pub upright: (f64, f64),
    pub frame_rate: f64,
    /// Bits per second the source's picture spends.
    pub data_rate: f64,
    pub has_video: bool,
    pub has_audio: bool,
    pub bytes: u64,
}

impl MediaFacts {
    pub fn is_still(&self) -> bool {
        self.seconds <= 0.
    }

    /// The upright picture's shorter side.
    pub fn shorter(&self) -> f64 {
        self.upright.0.min(self.upright.1)
    }
}

/// Reads `item`'s facts: quick, since nothing is decoded.
pub fn probe(item: &Path) -> Option<MediaFacts> {
    autoreleasepool(|_| {
        let bytes = std::fs::metadata(item).ok()?.len();
        if let Ok(picture) = Picture::open(item) {
            let (w, h) = picture.upright();
            return Some(MediaFacts {
                seconds: 0.,
                natural: (picture.width as f64, picture.height as f64),
                upright: (w as f64, h as f64),
                frame_rate: 0.,
                data_rate: 0.,
                has_video: true,
                has_audio: false,
                bytes,
            });
        }
        let mut facts = Source::open(item).ok()?.facts;
        facts.bytes = bytes;
        Some(facts)
    })
}

/// About how many bytes converting a movie or sound with `settings` makes; `None` for pictures.
pub fn estimate(facts: &MediaFacts, settings: &MediaSettings) -> Option<u64> {
    if facts.is_still() || settings.format.is_still() {
        return None;
    }
    let plan = plan(facts, settings);
    let bits = plan.size.map_or(0., |_| plan.video_bits) + plan.audio_bits.map_or(0., |bits| audio_step(bits).0);
    // The container adds a little.
    let bytes = (bits * facts.seconds / 8. * 1.01) as u64;
    Some(settings.target_bytes.map_or(bytes, |target| bytes.min(target)))
}

/// Shorter sides a picture keeps below each quality level, for the one-slider choice.
const STILL_SIDES: [(f64, u32); 3] = [(0.15, 720), (0.3, 1080), (0.5, 1440)];

/// Everything from one quality level, 0 smallest to 1 best. A movie or sound gets a data rate on
/// a log scale between its smallest sensible copy and its best; a movie spends it on the most
/// pixels that stay sharp (as a size limit would), and low levels also thin the frames. No size
/// is promised, so the copy is made in one pass and never fails for being too big. A picture
/// trades quality first and pixels late.
pub fn auto_settings(facts: &MediaFacts, format: MediaFormat, level: f64) -> MediaSettings {
    let level = level.clamp(0., 1.);
    let mut settings = MediaSettings {
        format,
        resolution: None,
        frame_rate: None,
        quality: level,
        target_bytes: None,
        audio: true,
    };
    if facts.is_still() || format.is_still() {
        settings.resolution = STILL_SIDES
            .iter()
            .find(|(below, _)| level < *below)
            .map(|(_, side)| *side)
            .filter(|side| (*side as f64) < facts.shorter());
        return settings;
    }
    let picture = format.has_picture() && facts.has_video;
    let source_rate = if facts.frame_rate > 0. { facts.frame_rate } else { 30. };
    let thinned = |rate: u32| (source_rate > rate as f64 + 1.5).then_some(rate);
    let sides: Vec<Option<u32>> = std::iter::once(None)
        .chain(
            RESOLUTIONS
                .iter()
                .map(|(side, _)| *side)
                .filter(|side| (*side as f64) < facts.natural.0.min(facts.natural.1) - 1.)
                .map(Some),
        )
        .collect();
    let rate_of = |settings: &MediaSettings| {
        let bytes = estimate(facts, settings).unwrap_or(0) as f64;
        bytes * 8. / facts.seconds.max(0.001)
    };
    let most = rate_of(&MediaSettings { quality: 1., ..settings });
    let least = rate_of(&MediaSettings {
        quality: 0.,
        resolution: sides.last().copied().flatten(),
        frame_rate: thinned(24),
        ..settings
    })
    .min(most);
    let wanted = least * (most / least.max(1.)).powf(level);
    if !picture {
        settings.quality = ((wanted - audio_bits(0.)) / (audio_bits(1.) - audio_bits(0.))).clamp(0., 1.);
        return settings;
    }
    settings.frame_rate = match level {
        l if l < 0.15 => thinned(24),
        l if l < 0.5 => thinned(30),
        _ => None,
    };
    let rate = settings.frame_rate.map_or(source_rate, f64::from);
    let share = if format.hevc() { 0.6 } else { 1. };
    let floor = if format.hevc() {
        MIN_BITS_PER_PIXEL_HEVC
    } else {
        MIN_BITS_PER_PIXEL_H264
    };
    let sound = if facts.has_audio { 1. } else { 0. };
    for side in &sides {
        let shorter = side.map_or(facts.natural.0.min(facts.natural.1), f64::from);
        let (w, h) = scaled(facts.natural, shorter);
        let per_quality = share * (w * h) as f64 * rate;
        // Picture and sound both follow quality: the one quality that spends `wanted` in all.
        let quality = (wanted - bits_per_pixel(0.) * per_quality - sound * audio_bits(0.))
            / (0.11 * per_quality + sound * (audio_bits(1.) - audio_bits(0.)));
        let quality = quality.clamp(0., 1.);
        settings.resolution = *side;
        settings.quality = quality;
        if bits_per_pixel(quality) * share >= floor {
            break;
        }
    }
    settings
}

/// Width and height the converted picture shows at; `None` when it has none.
pub fn picture_size(facts: &MediaFacts, settings: &MediaSettings) -> Option<(u64, u64)> {
    if !facts.has_video || !settings.format.has_picture() {
        return None;
    }
    let upright = |(w, h): (usize, usize)| {
        let turned = (facts.upright.0 > facts.upright.1) != (facts.natural.0 > facts.natural.1);
        if turned { (h as u64, w as u64) } else { (w as u64, h as u64) }
    };
    if facts.is_still() || settings.format.is_still() {
        let shorter = settings.resolution.map_or(facts.shorter(), f64::from);
        return Some(upright(scaled(facts.natural, shorter)));
    }
    plan(facts, settings).size.map(upright)
}

struct Source {
    asset: Retained<AnyObject>,
    video: Option<Retained<AnyObject>>,
    audio: Option<Retained<AnyObject>>,
    transform: Affine,
    facts: MediaFacts,
}

impl Source {
    fn open(item: &Path) -> io::Result<Source> {
        let class = AnyClass::get(c"AVURLAsset").ok_or_else(|| unreadable(item))?;
        let asset: Option<Retained<AnyObject>> = unsafe {
            msg_send![class, URLAssetWithURL: &*url(item), options: std::ptr::null::<AnyObject>()]
        };
        let asset = asset.ok_or_else(|| unreadable(item))?;
        let seconds = unsafe { CMTimeGetSeconds(msg_send![&asset, duration]) };
        if !seconds.is_finite() || seconds <= 0. {
            return Err(unreadable(item));
        }
        let video = first_track(&asset, unsafe { AVMediaTypeVideo });
        let audio = first_track(&asset, unsafe { AVMediaTypeAudio });
        if video.is_none() && audio.is_none() {
            return Err(unreadable(item));
        }
        let (mut natural, mut transform, mut frame_rate, mut data_rate) = (
            (0., 0.),
            Affine {
                a: 1.,
                b: 0.,
                c: 0.,
                d: 1.,
                tx: 0.,
                ty: 0.,
            },
            0.,
            0.,
        );
        if let Some(track) = &video {
            let size: objc2_foundation::NSSize = unsafe { msg_send![track, naturalSize] };
            natural = (size.width, size.height);
            transform = unsafe { msg_send![track, preferredTransform] };
            let rate: f32 = unsafe { msg_send![track, nominalFrameRate] };
            let bits: f32 = unsafe { msg_send![track, estimatedDataRate] };
            (frame_rate, data_rate) = (rate as f64, bits as f64);
        }
        // A quarter or three-quarter turn swaps the sides.
        let upright = if transform.b.abs() > 0.5 {
            (natural.1, natural.0)
        } else {
            natural
        };
        Ok(Source {
            facts: MediaFacts {
                seconds,
                natural,
                upright,
                frame_rate,
                data_rate,
                has_video: video.is_some(),
                has_audio: audio.is_some(),
                bytes: 0,
            },
            asset,
            video,
            audio,
            transform,
        })
    }
}

/// What one encoding pass writes.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Plan {
    /// Encoded width and height, before the track's transform turns them upright.
    size: Option<(usize, usize)>,
    frame_rate: Option<f64>,
    video_bits: f64,
    audio_bits: Option<f64>,
}

fn even(value: f64) -> usize {
    ((value / 2.).round() as usize * 2).max(2)
}

fn scaled(natural: (f64, f64), shorter: f64) -> (usize, usize) {
    let scale = (shorter / natural.0.min(natural.1)).min(1.);
    (even(natural.0 * scale), even(natural.1 * scale))
}

fn plan(facts: &MediaFacts, settings: &MediaSettings) -> Plan {
    let picture = settings.format.has_picture() && facts.has_video;
    let sound = facts.has_audio && (settings.audio || !settings.format.has_picture());
    let facts_rate = if facts.frame_rate > 0. {
        facts.frame_rate
    } else {
        30.
    };
    let frame_rate = settings
        .frame_rate
        .map(f64::from)
        .filter(|rate| *rate < facts_rate - 0.5);
    let rate = frame_rate.unwrap_or(facts_rate);
    let facts_shorter = facts.natural.0.min(facts.natural.1);
    let mut shorter = settings
        .resolution
        .map_or(facts_shorter, |limit| (limit as f64).min(facts_shorter));
    let pixels = |shorter: f64| {
        let (w, h) = scaled(facts.natural, shorter);
        (w * h) as f64
    };
    let hevc_share = if settings.format.hevc() { 0.6 } else { 1. };
    let Some(target) = settings.target_bytes else {
        let mut video_bits = bits_per_pixel(settings.quality) * hevc_share * pixels(shorter) * rate;
        if facts.data_rate > 0. {
            // A copy never needs much more than what the source spent on the same pixels.
            let share = pixels(shorter) / (facts.natural.0 * facts.natural.1).max(1.);
            video_bits = video_bits.min(facts.data_rate * share * 1.5 / hevc_share.max(0.6));
        }
        return Plan {
            size: picture.then(|| scaled(facts.natural, shorter)),
            frame_rate,
            video_bits: video_bits.max(MIN_VIDEO_BITS),
            audio_bits: sound.then(|| audio_bits(settings.quality)),
        };
    };
    let budget = target as f64 * 8. * HEADROOM / facts.seconds;
    // A limit is a ceiling: room to spare never makes a file bigger than its quality would.
    let best = plan(
        facts,
        &MediaSettings {
            target_bytes: None,
            ..*settings
        },
    );
    if !picture {
        return Plan {
            size: None,
            frame_rate: None,
            video_bits: 0.,
            audio_bits: sound.then(|| budget.min(best.audio_bits.unwrap_or(budget))),
        };
    }
    let audio_bits = sound.then(|| match budget {
        b if b < 400_000. => 48_000.,
        b if b < 1_500_000. => 96_000.,
        _ => 128_000.,
    });
    let video_bits = (budget - audio_bits.unwrap_or(0.))
        .max(MIN_VIDEO_BITS)
        .min(best.video_bits);
    if settings.resolution.is_none() {
        // Same as source, unless the budget would smear it: then fewer, sharper pixels.
        let floor = if settings.format.hevc() {
            MIN_BITS_PER_PIXEL_HEVC
        } else {
            MIN_BITS_PER_PIXEL_H264
        };
        for (step, _) in RESOLUTIONS {
            if video_bits / (pixels(shorter) * rate) >= floor {
                break;
            }
            if (step as f64) < shorter {
                shorter = step as f64;
            }
        }
    }
    Plan {
        size: Some(scaled(facts.natural, shorter)),
        frame_rate,
        video_bits,
        audio_bits,
    }
}

/// Thins frames to one per `step` seconds: a frame is kept once it reaches the next slot, and
/// slots advance by `step` alone, so the rate holds on average whatever the source's.
fn keeps_frame(next: &mut f64, at: f64, step: f64) -> bool {
    if next.is_finite() && at + 1e-4 < *next {
        return false;
    }
    *next = if next.is_finite() && at < *next + step {
        *next + step
    } else {
        // The first frame, or one after a gap: slots start again from it.
        at + step
    };
    true
}

fn convert_timed(
    item: &Path,
    settings: &MediaSettings,
    staged: &Path,
    progress: &dyn Fn(f64) -> bool,
) -> io::Result<()> {
    let source = Source::open(item)?;
    if !settings.format.has_picture() && !source.facts.has_audio {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("\u{201c}{}\u{201d} has no sound.", name_of(item)),
        ));
    }
    let mut plan = plan(&source.facts, settings);
    // An encoder only keeps to an average; a pass that overshoots goes again with less.
    const PASSES: usize = 3;
    for _ in 0..PASSES {
        let _ = std::fs::remove_file(staged);
        encode(&source, settings.format, &plan, staged, progress)?;
        let Some(target) = settings.target_bytes else {
            return Ok(());
        };
        let size = std::fs::metadata(staged)?.len();
        if size <= target {
            return Ok(());
        }
        let shrink = target as f64 / size as f64 * 0.97;
        match (plan.size, plan.audio_bits) {
            (Some(_), _) => {
                if plan.video_bits <= MIN_VIDEO_BITS {
                    break;
                }
                plan.video_bits = (plan.video_bits * shrink).max(MIN_VIDEO_BITS);
            }
            (None, Some(audio)) => {
                let used = audio_step(audio).0;
                if used <= AUDIO_STEPS[AUDIO_STEPS.len() - 1].0 {
                    break;
                }
                plan.audio_bits = Some((used * shrink).min(used - 1.));
            }
            (None, None) => break,
        }
    }
    Err(too_small(item, settings.target_bytes.unwrap_or_default()))
}

fn file_type(format: MediaFormat) -> &'static NSString {
    unsafe {
        match format {
            MediaFormat::MovHevc => AVFileTypeQuickTimeMovie,
            MediaFormat::M4a => AVFileTypeAppleM4A,
            _ => AVFileTypeMPEG4,
        }
    }
}

fn nserror(error: *mut NSError) -> Option<io::Error> {
    unsafe { error.as_ref() }.map(|err| io_error(err.retain()))
}

fn failure(object: &AnyObject, item: &Path) -> io::Error {
    let error: Option<Retained<NSError>> = unsafe { msg_send![object, error] };
    error.map_or_else(|| unreadable(item), io_error)
}

fn audio_settings(
    bits: f64,
    channels: i64,
    rate: f64,
) -> Retained<NSDictionary<NSString, AnyObject>> {
    unsafe {
        dict(&[
            (ns(AVFormatIDKey), int(AAC as i64)),
            (ns(AVSampleRateKey), number(rate)),
            (ns(AVNumberOfChannelsKey), int(channels)),
            (ns(AVEncoderBitRateKey), int(bits as i64)),
        ])
    }
}

struct Pump {
    stop: AtomicBool,
    failed: AtomicBool,
    /// Seconds reached, as `f64` bits.
    reached: AtomicU64,
}

struct Lane {
    output: Retained<AnyObject>,
    input: Retained<AnyObject>,
    leads: bool,
}

fn encode(
    source: &Source,
    format: MediaFormat,
    plan: &Plan,
    staged: &Path,
    progress: &dyn Fn(f64) -> bool,
) -> io::Result<()> {
    let item = staged;
    let (Some(readers), Some(writers), Some(outputs), Some(inputs)) = (
        AnyClass::get(c"AVAssetReader"),
        AnyClass::get(c"AVAssetWriter"),
        AnyClass::get(c"AVAssetReaderTrackOutput"),
        AnyClass::get(c"AVAssetWriterInput"),
    ) else {
        return Err(unreadable(item));
    };
    let mut error: *mut NSError = std::ptr::null_mut();
    let reader: Option<Retained<AnyObject>> =
        unsafe { msg_send![readers, assetReaderWithAsset: &*source.asset, error: &mut error] };
    let reader = reader.ok_or_else(|| nserror(error).unwrap_or_else(|| unreadable(item)))?;
    let mut error: *mut NSError = std::ptr::null_mut();
    let writer: Option<Retained<AnyObject>> = unsafe {
        msg_send![writers, assetWriterWithURL: &*url(staged), fileType: file_type(format), error: &mut error]
    };
    let writer = writer.ok_or_else(|| nserror(error).unwrap_or_else(|| unreadable(item)))?;
    if format != MediaFormat::MovHevc {
        let _: () = unsafe { msg_send![&writer, setShouldOptimizeForNetworkUse: true] };
    }

    let mut lanes = Vec::new();
    if let (Some((width, height)), Some(track)) = (plan.size, &source.video) {
        let read = dict(&[(unsafe { kCVPixelBufferPixelFormatTypeKey }, int(PIXELS_420V as i64))]);
        let rate = plan.frame_rate.unwrap_or(if source.facts.frame_rate > 0. {
            source.facts.frame_rate
        } else {
            30.
        });
        let compression = unsafe {
            dict_object(&[
                (ns(AVVideoAverageBitRateKey), int(plan.video_bits as i64)),
                (ns(AVVideoMaxKeyFrameIntervalKey), int((rate * 2.).round() as i64)),
                (ns(AVVideoExpectedSourceFrameRateKey), int(rate.round() as i64)),
            ])
        };
        let codec = unsafe {
            if format.hevc() {
                AVVideoCodecTypeHEVC
            } else {
                AVVideoCodecTypeH264
            }
        };
        let write = unsafe {
            dict(&[
                (ns(AVVideoCodecKey), string_object(codec)),
                (ns(AVVideoWidthKey), int(width as i64)),
                (ns(AVVideoHeightKey), int(height as i64)),
                (ns(AVVideoCompressionPropertiesKey), compression),
            ])
        };
        let output: Retained<AnyObject> = unsafe {
            msg_send![outputs, assetReaderTrackOutputWithTrack: &**track, outputSettings: &*read]
        };
        let _: () = unsafe { msg_send![&output, setAlwaysCopiesSampleData: false] };
        let input: Retained<AnyObject> = unsafe {
            msg_send![inputs, assetWriterInputWithMediaType: AVMediaTypeVideo, outputSettings: &*write]
        };
        // The source's turn, its offsets scaled with the picture.
        let scale = width as f64 / source.facts.natural.0.max(1.);
        let turn = Affine {
            tx: source.transform.tx * scale,
            ty: source.transform.ty * scale,
            ..source.transform
        };
        let _: () = unsafe { msg_send![&input, setTransform: turn] };
        lanes.push(Lane {
            output,
            input,
            leads: true,
        });
    }
    if let (Some(bits), Some(track)) = (plan.audio_bits, &source.audio) {
        let (bits, channels, rate) = audio_step(bits);
        let write = audio_settings(bits, channels, rate);
        let read = unsafe {
            dict(&[
                (ns(AVFormatIDKey), int(LINEAR_PCM as i64)),
                (ns(AVSampleRateKey), number(rate)),
                (ns(AVNumberOfChannelsKey), int(channels)),
                (ns(AVLinearPCMBitDepthKey), int(16)),
                (ns(AVLinearPCMIsFloatKey), flag(false)),
                (ns(AVLinearPCMIsBigEndianKey), flag(false)),
                (ns(AVLinearPCMIsNonInterleaved), flag(false)),
            ])
        };
        let output: Retained<AnyObject> = unsafe {
            msg_send![outputs, assetReaderTrackOutputWithTrack: &**track, outputSettings: &*read]
        };
        let _: () = unsafe { msg_send![&output, setAlwaysCopiesSampleData: false] };
        let input: Retained<AnyObject> = unsafe {
            msg_send![inputs, assetWriterInputWithMediaType: AVMediaTypeAudio, outputSettings: &*write]
        };
        let leads = lanes.is_empty();
        lanes.push(Lane {
            output,
            input,
            leads,
        });
    }
    if lanes.is_empty() {
        return Err(unreadable(item));
    }
    for lane in &lanes {
        let _: () = unsafe { msg_send![&lane.input, setExpectsMediaDataInRealTime: false] };
        let can_read: Bool = unsafe { msg_send![&reader, canAddOutput: &*lane.output] };
        let can_write: Bool = unsafe { msg_send![&writer, canAddInput: &*lane.input] };
        if !can_read.as_bool() || !can_write.as_bool() {
            return Err(unreadable(item));
        }
        let _: () = unsafe { msg_send![&reader, addOutput: &*lane.output] };
        let _: () = unsafe { msg_send![&writer, addInput: &*lane.input] };
    }
    let started: Bool = unsafe { msg_send![&writer, startWriting] };
    if !started.as_bool() {
        return Err(failure(&writer, item));
    }
    let reading: Bool = unsafe { msg_send![&reader, startReading] };
    if !reading.as_bool() {
        let _: () = unsafe { msg_send![&writer, cancelWriting] };
        return Err(failure(&reader, item));
    }
    let zero = Time {
        value: 0,
        scale: 1,
        flags: 1,
        epoch: 0,
    };
    let _: () = unsafe { msg_send![&writer, startSessionAtSourceTime: zero] };

    let pump = Arc::new(Pump {
        stop: AtomicBool::new(false),
        failed: AtomicBool::new(false),
        reached: AtomicU64::new(0f64.to_bits()),
    });
    let (ended, wait) = mpsc::channel::<()>();
    let mut blocks = Vec::new();
    for (at, lane) in lanes.iter().enumerate() {
        let label = format!("finder-fs.convert-media.{at}\0");
        let queue = unsafe {
            Retained::from_raw(dispatch_queue_create(
                CStr::from_bytes_with_nul(label.as_bytes())
                    .map_or(std::ptr::null(), CStr::as_ptr),
                std::ptr::null(),
            ) as *mut AnyObject)
        }
        .ok_or_else(|| unreadable(item))?;
        let (output, input) = (lane.output.clone(), lane.input.clone());
        let (pump, ended) = (pump.clone(), ended.clone());
        let leads = lane.leads;
        let step = plan.frame_rate.map(|rate| 1. / rate);
        let next = Cell::new(f64::NEG_INFINITY);
        let done = Cell::new(false);
        let block = RcBlock::new(move || {
            let finish = || {
                if !done.replace(true) {
                    let _: () = unsafe { msg_send![&input, markAsFinished] };
                    let _ = ended.send(());
                }
            };
            if done.get() {
                return;
            }
            loop {
                let ready: Bool = unsafe { msg_send![&input, isReadyForMoreMediaData] };
                if !ready.as_bool() {
                    return;
                }
                if pump.stop.load(Ordering::Relaxed) || pump.failed.load(Ordering::Relaxed) {
                    return finish();
                }
                let sample: *mut SampleBuffer = unsafe { msg_send![&output, copyNextSampleBuffer] };
                if sample.is_null() {
                    return finish();
                }
                let at = unsafe { CMTimeGetSeconds(CMSampleBufferGetPresentationTimeStamp(sample)) };
                // Fewer frames: each kept one stands until the next slot.
                let keep = match step {
                    Some(step) if at.is_finite() => {
                        let mut slot = next.get();
                        let keep = keeps_frame(&mut slot, at, step);
                        next.set(slot);
                        keep
                    }
                    _ => true,
                };
                let appended = !keep || {
                    let ok: Bool = unsafe { msg_send![&input, appendSampleBuffer: sample] };
                    ok.as_bool()
                };
                unsafe { CFRelease(sample as Ref) };
                if !appended {
                    pump.failed.store(true, Ordering::Relaxed);
                    return finish();
                }
                if leads && at.is_finite() {
                    pump.reached.store(at.to_bits(), Ordering::Relaxed);
                }
            }
        });
        let _: () = unsafe {
            msg_send![&lane.input, requestMediaDataWhenReadyOnQueue: &*queue, usingBlock: &*block]
        };
        blocks.push((queue, block));
    }
    drop(ended);
    let mut left = lanes.len();
    while left > 0 {
        match wait.recv_timeout(Duration::from_millis(100)) {
            Ok(()) => left -= 1,
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
        let reached = f64::from_bits(pump.reached.load(Ordering::Relaxed));
        if !progress((reached / source.facts.seconds).clamp(0., 1.)) {
            pump.stop.store(true, Ordering::Relaxed);
        }
    }
    let reader_status: isize = unsafe { msg_send![&reader, status] };
    if pump.stop.load(Ordering::Relaxed)
        || pump.failed.load(Ordering::Relaxed)
        || reader_status == READER_FAILED
    {
        let _: () = unsafe { msg_send![&reader, cancelReading] };
        let error = if pump.stop.load(Ordering::Relaxed) {
            cancelled()
        } else if reader_status == READER_FAILED {
            failure(&reader, item)
        } else {
            failure(&writer, item)
        };
        let _: () = unsafe { msg_send![&writer, cancelWriting] };
        return Err(error);
    }
    let (finished, wrote) = mpsc::channel();
    let handler = RcBlock::new(move || {
        let _ = finished.send(());
    });
    let _: () = unsafe { msg_send![&writer, finishWritingWithCompletionHandler: &*handler] };
    let _ = wrote.recv();
    drop(blocks);
    let status: isize = unsafe { msg_send![&writer, status] };
    if status != WRITER_COMPLETED {
        return Err(failure(&writer, item));
    }
    progress(1.);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn source(natural: (f64, f64), seconds: f64, rate: f64) -> MediaFacts {
        MediaFacts {
            seconds,
            natural,
            upright: natural,
            frame_rate: rate,
            data_rate: 0.,
            has_video: true,
            has_audio: true,
            bytes: 0,
        }
    }

    fn settings(target: Option<u64>, resolution: Option<u32>) -> MediaSettings {
        MediaSettings {
            format: MediaFormat::Mp4H264,
            resolution,
            frame_rate: None,
            quality: 0.5,
            target_bytes: target,
            audio: true,
        }
    }

    #[test]
    fn a_size_budget_splits_between_picture_and_sound() {
        let source = source((1920., 1080.), 60., 30.);
        let made = plan(&source, &settings(Some(30_000_000), None));
        let total = made.video_bits + made.audio_bits.unwrap();
        assert!((total - 30_000_000. * 8. * HEADROOM / 60.).abs() < 1.);
        assert_eq!(made.size, Some((1920, 1080)));
    }

    #[test]
    fn a_roomy_limit_stops_at_the_quality_chosen() {
        let source = source((1920., 1080.), 10., 30.);
        let roomy = plan(&source, &settings(Some(10_000_000_000), None));
        assert_eq!(roomy.video_bits, plan(&source, &settings(None, None)).video_bits);
        let mut sound = settings(Some(10_000_000_000), None);
        sound.format = MediaFormat::M4a;
        assert_eq!(plan(&source, &sound).audio_bits, Some(audio_bits(0.5)));
    }

    #[test]
    fn an_estimate_grows_with_quality_and_keeps_to_a_limit() {
        let source = source((1920., 1080.), 60., 30.);
        let mut low = settings(None, None);
        low.quality = 0.;
        let mut high = low;
        high.quality = 1.;
        let (low, high) = (estimate(&source, &low).unwrap(), estimate(&source, &high).unwrap());
        assert!(low * 3 < high, "{low} {high}");
        let limited = estimate(&source, &settings(Some(5_000_000), None)).unwrap();
        assert!((4_500_000..=5_000_000).contains(&limited), "{limited}");
    }

    #[test]
    fn one_quality_level_grows_the_file_steadily_and_picks_the_rest() {
        for (natural, rate) in [((1920., 1080.), 30.), ((3840., 2160.), 60.), ((1080., 1920.), 24.)] {
            let facts = source(natural, 60., rate);
            for format in [MediaFormat::Mp4H264, MediaFormat::Mp4Hevc, MediaFormat::M4a] {
                let mut last = 0;
                for step in 0..=100 {
                    let made = auto_settings(&facts, format, step as f64 / 100.);
                    let bytes = estimate(&facts, &made).unwrap();
                    assert!(bytes >= last, "{format:?} {natural:?} at {step}: {bytes} < {last}");
                    last = bytes;
                }
            }
            for step in 0..=10 {
                let made = auto_settings(&facts, MediaFormat::Mp4Hevc, step as f64 / 10.);
                assert_eq!(made.target_bytes, None, "one pass, never too big to make");
            }
            let best = auto_settings(&facts, MediaFormat::Mp4H264, 1.);
            assert_eq!(best.frame_rate, None);
            let size = picture_size(&facts, &best).unwrap();
            assert_eq!(size, (natural.0 as u64, natural.1 as u64));
            let least = auto_settings(&facts, MediaFormat::Mp4H264, 0.);
            let (w, h) = picture_size(&facts, &least).unwrap();
            assert!(w.min(h) <= 480, "{w}x{h}");
            assert_eq!(least.frame_rate, (rate > 25.).then_some(24));
        }
    }

    #[test]
    fn one_quality_level_trades_a_pictures_pixels_late() {
        let mut photo = source((4032., 3024.), 0., 0.);
        photo.has_audio = false;
        let best = auto_settings(&photo, MediaFormat::Jpeg, 1.);
        assert_eq!((best.resolution, best.quality, best.target_bytes), (None, 1., None));
        assert_eq!(auto_settings(&photo, MediaFormat::Jpeg, 0.4).quality, 0.4);
        assert_eq!(auto_settings(&photo, MediaFormat::Jpeg, 0.6).resolution, None);
        assert_eq!(auto_settings(&photo, MediaFormat::Jpeg, 0.1).resolution, Some(720));
        assert_eq!(picture_size(&photo, &auto_settings(&photo, MediaFormat::Heif, 0.2)), Some((1440, 1080)));
    }

    #[test]
    fn a_tight_budget_shrinks_a_picture_left_at_source_size() {
        let source = source((3840., 2160.), 120., 60.);
        let made = plan(&source, &settings(Some(10_000_000), None));
        let (w, h) = made.size.unwrap();
        assert!(h < 2160 && w * 9 == h * 16, "{w}x{h}");
        let chosen = plan(&source, &settings(Some(10_000_000), Some(1080)));
        assert_eq!(chosen.size, Some((1920, 1080)));
    }

    #[test]
    fn a_resolution_never_grows_a_picture_and_keeps_portrait() {
        let source = source((720., 1280.), 10., 30.);
        assert_eq!(plan(&source, &settings(None, Some(1080))).size, Some((720, 1280)));
        assert_eq!(plan(&source, &settings(None, Some(480))).size, Some((480, 854)));
    }

    #[test]
    fn frame_rates_only_drop() {
        let source = source((1280., 720.), 10., 30.);
        let mut wanted = settings(None, None);
        wanted.frame_rate = Some(60);
        assert_eq!(plan(&source, &wanted).frame_rate, None);
        wanted.frame_rate = Some(24);
        assert_eq!(plan(&source, &wanted).frame_rate, Some(24.));
    }

    #[test]
    fn thinned_frames_keep_the_rate_asked_for() {
        let kept = |from: f64, to: f64, seconds: f64| {
            let mut next = f64::NEG_INFINITY;
            (0..(from * seconds).round() as usize)
                .filter(|frame| keeps_frame(&mut next, *frame as f64 / from, 1. / to))
                .count()
        };
        assert_eq!(kept(30., 24., 10.), 240);
        assert_eq!(kept(60., 30., 10.), 300);
        assert_eq!(kept(30., 15., 10.), 150);
        let kept = kept(30_000. / 1001., 24., 10.);
        assert!((239..=241).contains(&kept), "{kept}");
    }

    #[test]
    fn sizes_read_like_finder() {
        assert_eq!(size_label(10_000_000), "10 MB");
        assert_eq!(size_label(1_500_000), "1.5 MB");
        assert_eq!(size_label(800_000), "800 KB");
        assert_eq!(size_label(2_000_000_000), "2 GB");
    }

    /// End to end against real files, made and read back with ffmpeg; skipped where it is missing.
    mod files {
        use std::process::Command;

        use super::*;

        fn tool(name: &str) -> Option<PathBuf> {
            ["/opt/homebrew/bin", "/usr/local/bin", "/usr/bin"]
                .iter()
                .map(|dir| Path::new(dir).join(name))
                .find(|path| path.exists())
        }

        fn folder(name: &str) -> PathBuf {
            let dir = std::env::temp_dir().join(format!(
                "finder-fs-media-{name}-{}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            dir
        }

        fn ffmpeg(args: &[&str]) -> bool {
            let Some(ffmpeg) = tool("ffmpeg") else {
                eprintln!("no ffmpeg: skipped");
                return false;
            };
            let ran = Command::new(ffmpeg)
                .args(["-v", "error", "-y"])
                .args(args)
                .status()
                .unwrap();
            assert!(ran.success(), "ffmpeg {args:?}");
            true
        }

        /// `stream` fields of the first stream of `kind` ("v" or "a").
        fn probe(path: &Path, kind: &str, fields: &str) -> Vec<String> {
            let out = Command::new(tool("ffprobe").unwrap())
                .args(["-v", "error", "-select_streams", &format!("{kind}:0")])
                .args(["-show_entries", &format!("stream={fields}")])
                .args(["-of", "default=nw=1:nk=1"])
                .arg(path)
                .output()
                .unwrap();
            String::from_utf8_lossy(&out.stdout)
                .lines()
                .map(str::to_string)
                .collect()
        }

        fn frames(path: &Path) -> u64 {
            let out = Command::new(tool("ffprobe").unwrap())
                .args(["-v", "error", "-select_streams", "v:0", "-count_packets"])
                .args(["-show_entries", "stream=nb_read_packets", "-of", "csv=p=0"])
                .arg(path)
                .output()
                .unwrap();
            String::from_utf8_lossy(&out.stdout).trim().parse().unwrap()
        }

        fn movie(dir: &Path, name: &str, extra: &[&str]) -> Option<PathBuf> {
            let path = dir.join(name);
            let mut args = vec![
                "-f",
                "lavfi",
                "-i",
                "testsrc2=size=1920x1080:rate=30:duration=8",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=440:duration=8",
                "-c:v",
                "libx264",
                "-b:v",
                "16M",
                "-c:a",
                "aac",
                "-shortest",
            ];
            args.extend_from_slice(extra);
            args.push(path.to_str().unwrap());
            ffmpeg(&args).then_some(path)
        }

        fn wanted(format: MediaFormat) -> MediaSettings {
            MediaSettings {
                format,
                resolution: None,
                frame_rate: None,
                quality: 0.5,
                target_bytes: None,
                audio: true,
            }
        }

        #[test]
        fn a_movie_fits_the_size_asked_for() {
            let dir = folder("size");
            let Some(source) = movie(&dir, "clip.mp4", &[]) else {
                return;
            };
            let before = std::fs::metadata(&source).unwrap().len();
            let target = 2_000_000;
            let settings = MediaSettings {
                target_bytes: Some(target),
                ..wanted(MediaFormat::Mp4H264)
            };
            let heard = Cell::new(0.);
            let made = convert_media(&source, &settings, &|done| {
                heard.set(done);
                true
            })
            .unwrap();
            let after = std::fs::metadata(&made).unwrap().len();
            eprintln!("{before} -> {after} bytes");
            assert_eq!(made.file_name().unwrap(), "clip 2 MB.mp4");
            assert!(after <= target, "{after} > {target}");
            assert!(after >= target * 3 / 4, "{after} wastes the budget");
            assert_eq!(probe(&made, "v", "codec_name"), ["h264"]);
            assert_eq!(probe(&made, "a", "codec_name"), ["aac"]);
            assert_eq!(heard.get(), 1.);
            std::fs::remove_dir_all(&dir).unwrap();
        }

        #[test]
        fn one_quality_level_comes_out_as_shown() {
            let dir = folder("level");
            let Some(source) = movie(&dir, "clip.mp4", &[]) else {
                return;
            };
            let facts = super::super::probe(&source).unwrap();
            for level in [0.1, 0.35, 0.6, 0.9] {
                let settings = auto_settings(&facts, MediaFormat::Mp4H264, level);
                let shown = estimate(&facts, &settings).unwrap() as f64;
                let (w, h) = picture_size(&facts, &settings).unwrap();
                let made = convert_media(&source, &settings, &|_| true).unwrap();
                let after = std::fs::metadata(&made).unwrap().len() as f64;
                eprintln!("level {level}: {w}x{h} shown {shown} made {after}");
                assert!((after / shown - 1.).abs() < 0.25, "level {level}: {after} vs {shown}");
                assert_eq!(probe(&made, "v", "width"), [w.to_string()]);
                assert_eq!(probe(&made, "v", "height"), [h.to_string()]);
                std::fs::remove_file(&made).unwrap();
            }
            std::fs::remove_dir_all(&dir).unwrap();
        }

        #[test]
        fn a_movie_takes_resolution_frame_rate_and_codec() {
            let dir = folder("shape");
            let Some(source) = movie(&dir, "clip.mov", &[]) else {
                return;
            };
            let settings = MediaSettings {
                resolution: Some(720),
                frame_rate: Some(15),
                audio: false,
                ..wanted(MediaFormat::MovHevc)
            };
            let made = convert_media(&source, &settings, &|_| true).unwrap();
            assert_eq!(made.file_name().unwrap(), "clip 720p.mov");
            assert_eq!(
                probe(&made, "v", "codec_name,width,height"),
                ["hevc", "1280", "720"]
            );
            assert!(probe(&made, "a", "codec_name").is_empty());
            let kept = frames(&made);
            assert!((119..=121).contains(&kept), "{kept} frames for 8 s at 15 fps");
            let film = MediaSettings {
                frame_rate: Some(24),
                ..wanted(MediaFormat::Mp4H264)
            };
            let made = convert_media(&source, &film, &|_| true).unwrap();
            let kept = frames(&made);
            assert!((191..=193).contains(&kept), "{kept} frames for 8 s at 24 fps");
            std::fs::remove_dir_all(&dir).unwrap();
        }

        #[test]
        fn a_turned_movie_stays_turned() {
            let dir = folder("turned");
            let Some(flat) = movie(&dir, "flat.mp4", &[]) else {
                return;
            };
            let source = dir.join("phone.mp4");
            ffmpeg(&[
                "-display_rotation:v:0",
                "90",
                "-i",
                flat.to_str().unwrap(),
                "-c",
                "copy",
                source.to_str().unwrap(),
            ]);
            let settings = MediaSettings {
                resolution: Some(480),
                ..wanted(MediaFormat::Mp4H264)
            };
            let made = convert_media(&source, &settings, &|_| true).unwrap();
            assert_eq!(probe(&made, "v", "width,height"), ["854", "480"]);
            let turn = Command::new(tool("ffprobe").unwrap())
                .args(["-v", "error", "-select_streams", "v:0"])
                .args(["-show_entries", "stream_side_data=rotation", "-of", "csv=p=0"])
                .arg(&made)
                .output()
                .unwrap();
            let turn = String::from_utf8_lossy(&turn.stdout);
            assert!(turn.trim().trim_matches(',').parse::<i32>().unwrap().abs() == 90, "{turn}");
            std::fs::remove_dir_all(&dir).unwrap();
        }

        #[test]
        fn a_movie_gives_up_its_sound_at_a_size() {
            let dir = folder("sound");
            let Some(source) = movie(&dir, "clip.mp4", &[]) else {
                return;
            };
            let settings = MediaSettings {
                target_bytes: Some(60_000),
                ..wanted(MediaFormat::M4a)
            };
            let made = convert_media(&source, &settings, &|_| true).unwrap();
            let size = std::fs::metadata(&made).unwrap().len();
            assert_eq!(made.extension().unwrap(), "m4a");
            assert!(size <= 60_000, "{size}");
            assert!(probe(&made, "v", "codec_name").is_empty());
            assert_eq!(probe(&made, "a", "codec_name"), ["aac"]);
            std::fs::remove_dir_all(&dir).unwrap();
        }

        #[test]
        fn a_stop_leaves_nothing_behind() {
            let dir = folder("stop");
            let Some(source) = movie(&dir, "clip.mp4", &[]) else {
                return;
            };
            let made = convert_media(&source, &wanted(MediaFormat::Mp4Hevc), &|done| done < 0.3);
            assert_eq!(made.unwrap_err().kind(), io::ErrorKind::Interrupted);
            let left: Vec<_> = std::fs::read_dir(&dir).unwrap().collect();
            assert_eq!(left.len(), 1, "{left:?}");
            std::fs::remove_dir_all(&dir).unwrap();
        }

        #[test]
        fn a_picture_fits_the_size_asked_for() {
            let dir = folder("picture");
            let source = dir.join("noise.png");
            if !ffmpeg(&[
                "-f",
                "lavfi",
                "-i",
                "nullsrc=s=4000x3000,geq=random(1)*255:128:128",
                "-frames:v",
                "1",
                source.to_str().unwrap(),
            ]) {
                return;
            }
            for format in MediaFormat::PICTURE {
                let settings = MediaSettings {
                    target_bytes: Some(500_000),
                    ..wanted(format)
                };
                let made = convert_media(&source, &settings, &|_| true).unwrap();
                let size = std::fs::metadata(&made).unwrap().len();
                eprintln!("{format:?}: {size} bytes");
                assert!(size <= 500_000, "{format:?} {size}");
                assert!(size >= 250_000, "{format:?} {size} wastes the budget");
                let shrunk = MediaSettings {
                    resolution: Some(720),
                    ..wanted(format)
                };
                let made = convert_media(&source, &shrunk, &|_| true).unwrap();
                let read = Picture::open(&made).unwrap();
                assert_eq!((read.width, read.height), (960, 720), "{format:?}");
            }
            std::fs::remove_dir_all(&dir).unwrap();
        }
    }
}
