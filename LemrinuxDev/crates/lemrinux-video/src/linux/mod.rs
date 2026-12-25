//! Video path on Linux: FFmpeg decode (libavcodec), VAAPI on the GPU when the
//! driver offers it (H.264 and H.265), software decode otherwise; frames as
//! RGBA for the UI.
//!
//! The decoder publishes the newest picture in system memory; a Slint `Image`
//! shows it. The decoder input is the portable `VideoSource` stream:
//! avcC/hvcC config records and length-prefixed access units.

use std::ffi::CString;
use std::os::raw::{c_char, c_int, c_void};
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use ffmpeg_next as ffmpeg;
use ffmpeg::ffi;
use ffmpeg::codec::{self, threading};
use ffmpeg::software::scaling;
use ffmpeg::util::format::Pixel;

use lemrinux_core::api::{Codec, CodecInfo};
use lemrinux_core::source::{RecordStream, VideoSource};
use lemrinux_core::stream::Record;

use crate::stats::{RateMeter, Stats, StatsSnapshot};

/// One decoded picture, 8-bit RGBA (unpremultiplied), top row first.
#[derive(Clone)]
pub struct Frame {
    /// Full decoded picture size (source, before any crop or rotation).
    pub src_width: u32,
    pub src_height: u32,
    /// Output picture size after the decoder's crop and scale, before UI
    /// rotation; `rgba` is `width` x `height` x 4 bytes.
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
    /// Increases with every published picture (0 for the first).
    pub seq: u64,
    /// The encoder timestamp, microseconds.
    pub pts_us: i64,
}

/// What the decode thread should output for the UI: crop in source pixels
/// and the RGBA size before rotation, in physical screen pixels. A zero
/// `width` or `height` means the cropped source size at native resolution.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Target {
    pub crop: [u32; 4],
    pub width: u32,
    pub height: u32,
}

struct Slot {
    frame: Mutex<Option<Frame>>,
    arrived: Condvar,
    /// Called on the decode thread after every published picture (UI wake-up).
    on_frame: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
}

impl Slot {
    fn new() -> Self {
        Self {
            frame: Mutex::new(None),
            arrived: Condvar::new(),
            on_frame: Mutex::new(None),
        }
    }

    /// Publish a picture, replacing (and counting) one the UI has not taken.
    fn put(&self, f: Frame, stats: &Stats) {
        {
            let mut g = self.frame.lock().unwrap();
            if g.is_some() {
                stats.replaced.fetch_add(1, Relaxed);
            }
            *g = Some(f);
            self.arrived.notify_all();
        }
        // Tell the UI outside the frame lock, so a slow wake-up never blocks a snapshot.
        let cb = self.on_frame.lock().unwrap().clone();
        if let Some(cb) = cb {
            cb();
        }
    }

    fn take(&self) -> Option<Frame> {
        self.frame.lock().unwrap().take()
    }

    fn wait(&self, timeout: Duration) -> Option<Frame> {
        let deadline = Instant::now() + timeout;
        let mut g = self.frame.lock().unwrap();
        while g.is_none() {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return None;
            }
            g = self.arrived.wait_timeout(g, left).unwrap().0;
        }
        g.take()
    }

    /// Waits at most `timeout` for a picture and copies it without taking
    /// it, so a snapshot does not steal the frame the UI is about to paint.
    fn wait_peek(&self, timeout: Duration) -> Option<Frame> {
        let deadline = Instant::now() + timeout;
        let mut g = self.frame.lock().unwrap();
        while g.is_none() {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return None;
            }
            g = self.arrived.wait_timeout(g, left).unwrap().0;
        }
        g.clone()
    }
}

/// A decoder thread and the newest picture it produced.
pub struct Player {
    slot: Arc<Slot>,
    stats: Arc<Stats>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
    meter: Mutex<RateMeter>,
    seq: Arc<AtomicU64>,
    target: Arc<Mutex<Option<Target>>>,
}

impl Player {
    /// Starts FFmpeg (once per process) and creates an idle player.
    pub fn new() -> Result<Self, String> {
        ffmpeg::init().map_err(|e| format!("FFmpeg init: {e}"))?;
        let stats = Arc::new(Stats::default());
        let meter = Mutex::new(RateMeter::new(&stats));
        Ok(Self {
            slot: Arc::new(Slot::new()),
            stats,
            stop: Arc::new(AtomicBool::new(false)),
            thread: None,
            meter,
            seq: Arc::new(AtomicU64::new(0)),
            target: Arc::new(Mutex::new(None)),
        })
    }

    /// Decode `source` on a background thread until it ends or [`stop`](Self::stop).
    pub fn start_source(&mut self, source: Box<dyn VideoSource>) {
        self.stop();
        self.stop = Arc::new(AtomicBool::new(false));
        let (slot, stats, stop, seq, target) = (
            self.slot.clone(),
            self.stats.clone(),
            self.stop.clone(),
            self.seq.clone(),
            self.target.clone(),
        );
        if let Ok(h) = std::thread::Builder::new()
            .name("lemrinux-decode".into())
            .spawn(move || run(slot, stats, stop, source, seq, target))
        {
            self.thread = Some(h);
        }
    }

    /// What the decode thread should crop and scale each picture to.
    pub fn set_target(&self, target: Option<Target>) {
        *self.target.lock().unwrap() = target;
    }

    /// The newest picture not taken yet; `None` if the UI is keeping up.
    pub fn latest(&self) -> Option<Frame> {
        self.slot.take()
    }

    /// Call `cb` on the decode thread whenever a picture is published.
    pub fn set_frame_callback(&self, cb: impl Fn() + Send + Sync + 'static) {
        *self.slot.on_frame.lock().unwrap() = Some(Arc::new(cb));
    }

    /// The UI showed a picture (feeds the presented rate in [`stats`](Self::stats)).
    pub fn note_presented(&self) {
        self.stats.presented.fetch_add(1, Relaxed);
    }

    /// Whether the decode thread is still going.
    pub fn running(&self) -> bool {
        self.thread.as_ref().is_some_and(|h| !h.is_finished())
    }

    /// Wait at most `timeout` for the next picture.
    pub fn wait_frame(&self, timeout: Duration) -> Option<Frame> {
        self.slot.wait(timeout)
    }

    /// The newest picture without taking it (snapshot/OCR); waits at most
    /// `timeout` for one to arrive.
    pub fn peek_frame(&self, timeout: Duration) -> Option<Frame> {
        self.slot.wait_peek(timeout)
    }

    /// Decoded picture size after FFmpeg's cropping (before any UI rotation).
    pub fn frame_size(&self) -> (u32, u32) {
        (
            self.stats.width.load(Relaxed),
            self.stats.height.load(Relaxed),
        )
    }

    pub fn stats(&self) -> StatsSnapshot {
        self.meter.lock().unwrap().sample(&self.stats)
    }

    /// Stop decoding. The thread exits after its current read returns (the
    /// source closes its socket when casting stops); it is not joined, so a
    /// blocking connect can never freeze the UI.
    pub fn stop(&mut self) {
        self.stop.store(true, Relaxed);
        self.thread.take();
        self.stats.width.store(0, Relaxed);
        self.stats.height.store(0, Relaxed);
        self.stats.hardware.store(false, Relaxed);
        *self.slot.frame.lock().unwrap() = None;
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Whether the PC can decode `codec` at mirroring speed.
///
/// H.264 has FFmpeg's software decoder even without a GPU. H.265 on the CPU
/// is too slow for smooth mirroring, so HEVC counts as available only when
/// the VAAPI driver offers HEVC Main decoding.
pub fn decoder_available(codec: &Codec) -> bool {
    let id = match codec {
        Codec::H264 => codec::Id::H264,
        Codec::Hevc => codec::Id::HEVC,
    };
    if ffmpeg::init().is_err() || ffmpeg::decoder::find(id).is_none() {
        return false;
    }
    match codec {
        Codec::H264 => true,
        Codec::Hevc => vaapi_caps().hevc,
    }
}

/// What the VAAPI driver on this machine offers, probed once per process.
#[derive(Clone, Copy, Debug, Default)]
struct VaapiCaps {
    /// An `AV_HWDEVICE_TYPE_VAAPI` device could be opened.
    device: bool,
    /// libva answered the profile query.
    queried: bool,
    /// H.264 VLD decoding is offered.
    h264: bool,
    /// HEVC Main VLD decoding is offered.
    hevc: bool,
}

impl VaapiCaps {
    /// Whether `codec` should be decoded on the GPU.
    fn decodes(&self, codec: &Codec) -> bool {
        if !self.device {
            return false;
        }
        match codec {
            // Without a profile query H.264 is tried on the GPU anyway:
            // the first failed frame switches that stream to software.
            Codec::H264 => !self.queried || self.h264,
            // HEVC never runs on the CPU (too slow): only with a confirmed
            // HEVC profile.
            Codec::Hevc => self.queried && self.hevc,
        }
    }
}

fn vaapi_caps() -> VaapiCaps {
    static CAPS: OnceLock<VaapiCaps> = OnceLock::new();
    *CAPS.get_or_init(|| {
        if ffmpeg::init().is_err() {
            return VaapiCaps::default();
        }
        let Some(mut device) = create_vaapi_device() else {
            log::info!("VAAPI: no usable GPU decode device; using FFmpeg's CPU decoders");
            return VaapiCaps::default();
        };
        let mut caps = VaapiCaps {
            device: true,
            ..VaapiCaps::default()
        };
        if let Some((h264, hevc)) = vaapi_decode_profiles(device) {
            caps.queried = true;
            caps.h264 = h264;
            caps.hevc = hevc;
        }
        unsafe { ffi::av_buffer_unref(&mut device) };
        if caps.queried {
            log::info!(
                "VAAPI: GPU decode available (H.264={}, HEVC Main={})",
                caps.h264,
                caps.hevc
            );
        } else {
            log::info!("VAAPI: device available; driver profiles unknown (H.264 tries the GPU)");
        }
        caps
    })
}

/// Opens the default VAAPI device (or `LEMRINUX_VAAPI_DEVICE` when set).
/// The caller owns the returned reference (`av_buffer_unref`).
fn create_vaapi_device() -> Option<*mut ffi::AVBufferRef> {
    let name = std::env::var("LEMRINUX_VAAPI_DEVICE")
        .ok()
        .and_then(|s| CString::new(s).ok());
    let mut device: *mut ffi::AVBufferRef = ptr::null_mut();
    let ret = unsafe {
        ffi::av_hwdevice_ctx_create(
            &mut device,
            ffi::AVHWDeviceType::AV_HWDEVICE_TYPE_VAAPI,
            name.as_ref().map_or(ptr::null(), |c| c.as_ptr()),
            ptr::null_mut(),
            0,
        )
    };
    if ret < 0 || device.is_null() {
        if !device.is_null() {
            unsafe { ffi::av_buffer_unref(&mut device) };
        }
        return None;
    }
    Some(device)
}

type VaQueryProfiles =
    unsafe extern "C" fn(display: *mut c_void, profiles: *mut c_int, count: *mut c_int) -> c_int;
type VaQueryEntrypoints = unsafe extern "C" fn(
    display: *mut c_void,
    profile: c_int,
    entrypoints: *mut c_int,
    count: *mut c_int,
) -> c_int;

/// Asks libva (loaded at run time, as FFmpeg itself does) which decode
/// profiles the opened device really has: `(H.264, HEVC Main)`. `None` when
/// libva cannot be queried, so HEVC is never assumed without an answer.
fn vaapi_decode_profiles(device: *mut ffi::AVBufferRef) -> Option<(bool, bool)> {
    // Values from libva's va.h.
    const PROFILE_H264_MAIN: c_int = 6;
    const PROFILE_H264_HIGH: c_int = 7;
    const PROFILE_H264_CONSTRAINED_BASELINE: c_int = 13;
    const PROFILE_HEVC_MAIN: c_int = 17;
    const ENTRYPOINT_VLD: c_int = 1;

    unsafe {
        let hw = (*device).data as *mut ffi::AVHWDeviceContext;
        if hw.is_null() || (*hw).hwctx.is_null() {
            return None;
        }
        let va = (*hw).hwctx as *mut ffi::AVVAAPIDeviceContext;
        let display = (*va).display;
        if display.is_null() {
            return None;
        }
        let lib = libc::dlopen(
            b"libva.so.2\0".as_ptr() as *const c_char,
            libc::RTLD_LAZY | libc::RTLD_LOCAL,
        );
        if lib.is_null() {
            return None;
        }
        let profiles_sym = libc::dlsym(lib, b"vaQueryConfigProfiles\0".as_ptr() as *const c_char);
        let entrypoints_sym =
            libc::dlsym(lib, b"vaQueryConfigEntrypoints\0".as_ptr() as *const c_char);
        if profiles_sym.is_null() || entrypoints_sym.is_null() {
            return None;
        }
        let query_profiles = std::mem::transmute::<*mut c_void, VaQueryProfiles>(profiles_sym);
        let query_entrypoints =
            std::mem::transmute::<*mut c_void, VaQueryEntrypoints>(entrypoints_sym);
        let mut profiles = [0 as c_int; 128];
        let mut count: c_int = 0;
        if query_profiles(display, profiles.as_mut_ptr(), &mut count) != 0 {
            return None;
        }
        let count = (count.max(0) as usize).min(profiles.len());
        let offered = |profile: c_int| {
            if !profiles[..count].contains(&profile) {
                return false;
            }
            let mut eps = [0 as c_int; 16];
            let mut n: c_int = 0;
            if query_entrypoints(display, profile, eps.as_mut_ptr(), &mut n) != 0 {
                return false;
            }
            let n = (n.max(0) as usize).min(eps.len());
            eps[..n].contains(&ENTRYPOINT_VLD)
        };
        let h264 = offered(PROFILE_H264_HIGH)
            || offered(PROFILE_H264_MAIN)
            || offered(PROFILE_H264_CONSTRAINED_BASELINE);
        let hevc = offered(PROFILE_HEVC_MAIN);
        Some((h264, hevc))
    }
}

/// `get_format` callback for a VAAPI-attached decoder: take GPU surfaces
/// when FFmpeg offers them. If VAAPI is not offered (or FFmpeg rejected it
/// for this stream and asked again) pick the last entry: FFmpeg lists
/// software formats last, while earlier entries are other hardware APIs
/// (VDPAU, CUDA, ...) this device cannot drive.
unsafe extern "C" fn get_format_vaapi(
    _ctx: *mut ffi::AVCodecContext,
    formats: *const ffi::AVPixelFormat,
) -> ffi::AVPixelFormat {
    unsafe {
        if formats.is_null() {
            return ffi::AVPixelFormat::AV_PIX_FMT_NONE;
        }
        let mut p = formats;
        let mut last = ffi::AVPixelFormat::AV_PIX_FMT_NONE;
        while *p != ffi::AVPixelFormat::AV_PIX_FMT_NONE {
            if *p == ffi::AVPixelFormat::AV_PIX_FMT_VAAPI {
                return *p;
            }
            last = *p;
            p = p.add(1);
        }
        last
    }
}

/// Attaches a VAAPI device to the codec context and points `get_format` at
/// [`get_format_vaapi`]. The codec context owns the device reference and
/// frees it with `avcodec_free_context` (also when opening fails).
fn attach_vaapi(ctx: &mut codec::context::Context) -> Result<(), String> {
    let device = create_vaapi_device().ok_or_else(|| "no VAAPI device".to_string())?;
    unsafe {
        let raw = ctx.as_mut_ptr();
        (*raw).hw_device_ctx = device;
        (*raw).get_format = Some(get_format_vaapi);
    }
    Ok(())
}

/// Decode until `stop` is set. Reopens the source when a session ends.
fn run(
    slot: Arc<Slot>,
    stats: Arc<Stats>,
    stop: Arc<AtomicBool>,
    mut source: Box<dyn VideoSource>,
    seq: Arc<AtomicU64>,
    target: Arc<Mutex<Option<Target>>>,
) {
    while !stop.load(Relaxed) && !source.finished() {
        let Some((info, mut stream)) = source.open() else {
            std::thread::sleep(Duration::from_millis(400));
            continue;
        };
        if let Err(e) = session(
            &slot,
            &stats,
            &stop,
            &*source,
            info,
            &mut *stream,
            &seq,
            &target,
        ) {
            log::warn!("decoder: {e}");
            stats.errors.fetch_add(1, Relaxed);
        }
        if !stop.load(Relaxed) {
            std::thread::sleep(Duration::from_millis(300));
        }
    }
}

fn session(
    slot: &Slot,
    stats: &Stats,
    stop: &AtomicBool,
    source: &dyn VideoSource,
    mut info: CodecInfo,
    stream: &mut dyn RecordStream,
    seq: &AtomicU64,
    target: &Mutex<Option<Target>>,
) -> Result<(), String> {
    // VAAPI is tried first (when the driver offers the codec); a stream
    // whose hardware decode fails switches to software once and stays there.
    let mut allow_hw = true;
    let mut decoder = Decoder::new(&info, allow_hw)?;
    stats.hardware.store(false, Relaxed);
    let mut got_key = false;
    while !stop.load(Relaxed) {
        let Some(rec) = stream.next_record() else {
            return Ok(());
        };
        match rec {
            Record::Config(c) => {
                info = c;
                decoder = Decoder::new(&info, allow_hw)?;
                stats.hardware.store(false, Relaxed);
                got_key = false;
            }
            Record::Frame {
                key,
                rebuild,
                data,
            } => {
                if rebuild {
                    decoder.flush();
                }
                if key {
                    got_key = true;
                }
                if !got_key {
                    continue;
                }
                stats.bytes.fetch_add(data.len() as u64, Relaxed);
                let started = Instant::now();
                let mut publish = |mut f: Frame| {
                    f.seq = seq.fetch_add(1, Relaxed);
                    // Sizes the UI maps pointers and fits views with stay
                    // source-based; the picture itself may be pre-scaled.
                    stats.width.store(f.src_width, Relaxed);
                    stats.height.store(f.src_height, Relaxed);
                    slot.put(f, stats);
                    stats.decoded.fetch_add(1, Relaxed);
                };
                let t = *target.lock().unwrap();
                if let Err(e) = decoder.decode(&data, t, &mut publish) {
                    stats.errors.fetch_add(1, Relaxed);
                    decoder.flush();
                    got_key = false;
                    if decoder.vaapi {
                        // The VAAPI driver could not decode this stream
                        // (profile, surface or transfer error): decode on
                        // the CPU for the rest of this session instead of
                        // failing every keyframe.
                        log::warn!(
                            "decode: {e}; VAAPI hardware decode failed, falling back to the CPU"
                        );
                        allow_hw = false;
                        stats.hardware.store(false, Relaxed);
                        if let Ok(sw) = Decoder::new(&info, false) {
                            decoder = sw;
                        }
                    } else {
                        log::warn!("decode: {e}");
                    }
                    if info.keyframes_on_request {
                        source.request_keyframe();
                    }
                } else {
                    stats.hardware.store(decoder.hw_seen, Relaxed);
                }
                stats
                    .decode_us
                    .store(started.elapsed().as_micros() as u32, Relaxed);
            }
        }
    }
    Ok(())
}

/// Plane layout of the 8-bit YUV formats read straight from the decoder.
struct Layout {
    /// 3 for planar YUV (Y, U, V), 2 for semi-planar Y, UV.
    planes: usize,
    /// NV12/NV21: plane 1 interleaves U and V, two bytes per chroma sample.
    interleaved: bool,
    /// Chroma subsampling shifts (1 = half width / half height).
    sub_w: u32,
    sub_h: u32,
}

fn layout(fmt: Pixel) -> Option<Layout> {
    Some(match fmt {
        Pixel::YUV420P | Pixel::YUVJ420P => Layout {
            planes: 3,
            interleaved: false,
            sub_w: 1,
            sub_h: 1,
        },
        Pixel::YUV422P | Pixel::YUVJ422P => Layout {
            planes: 3,
            interleaved: false,
            sub_w: 1,
            sub_h: 0,
        },
        Pixel::YUV444P | Pixel::YUVJ444P => Layout {
            planes: 3,
            interleaved: false,
            sub_w: 0,
            sub_h: 0,
        },
        Pixel::NV12 | Pixel::NV21 => Layout {
            planes: 2,
            interleaved: true,
            sub_w: 1,
            sub_h: 1,
        },
        _ => return None,
    })
}

/// Visible picture size after applying the sender's small display-hint crop.
fn visible_display_size(w: u32, h: u32, display: Option<(u32, u32)>) -> (u32, u32) {
    // A display hint from the sender (AirPlay knows the screen size) cuts
    // encoder padding when the decoder did not report its own crop. Only
    // small padding is cut; a wildly different hint is ignored. Either
    // orientation can be offered because the picture may be turned.
    let Some((dw, dh)) = display else {
        return (w, h);
    };
    let fits = |tw: u32, th: u32| {
        tw <= w && th <= h && w - tw < 64 && h - th < 64
    };
    if fits(dw, dh) {
        (dw, dh)
    } else if fits(dh, dw) {
        (dh, dw)
    } else {
        (w, h)
    }
}

/// The crop applied to a `w` x `h` picture: each side is clamped to half,
/// giving (left, top, right, bottom, cropped width, cropped height).
fn crop_layout(crop: [u32; 4], w: u32, h: u32) -> (u32, u32, u32, u32, u32, u32) {
    let l = crop[0].min(w / 2);
    let t = crop[1].min(h / 2);
    let r = crop[2].min(w / 2);
    let b = crop[3].min(h / 2);
    (l, t, r, b, w.saturating_sub(l + r), h.saturating_sub(t + b))
}

/// A raw swscale context for the cropped-to-output conversion, kept while
/// the geometry stays the same (a resize or rotation rebuilds it once).
struct RawScaler {
    fmt: Pixel,
    cw: u32,
    ch: u32,
    ow: u32,
    oh: u32,
    ctx: *mut ffi::SwsContext,
}

impl Drop for RawScaler {
    fn drop(&mut self) {
        unsafe { ffi::sws_freeContext(self.ctx) };
    }
}

/// One libavcodec decoder plus the colour converter for its output format.
struct Decoder {
    video: ffmpeg::decoder::Video,
    scaler: Option<(Pixel, u32, u32, scaling::Context)>,
    raw: Option<RawScaler>,
    rgba: ffmpeg::frame::Video,
    src: ffmpeg::frame::Video,
    /// Destination of the GPU -> CPU copy for VAAPI frames.
    sw: ffmpeg::frame::Video,
    /// VAAPI device attached to `video`.
    vaapi: bool,
    /// The last picture converted came from VAAPI (the UI's "GPU" stat).
    hw_seen: bool,
    /// Sender's display size hint, used to trim encoder padding when the
    /// decoder itself reports no visible crop.
    display: Option<(u32, u32)>,
}

/// Threads for FFmpeg's frame-threaded CPU decoder, read from
/// `LEMRINUX_DECODE_THREADS` when set (1 = single-threaded, 0 = FFmpeg's own
/// auto choice, at most 16).
fn cpu_decode_threads() -> usize {
    let requested = std::env::var("LEMRINUX_DECODE_THREADS")
        .ok()
        .and_then(|v| v.trim().parse::<usize>().ok());
    let cpus = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(2);
    cpu_decode_threads_for(requested, cpus)
}

/// Frame threading keeps `count - 1` frames in flight inside the decoder
/// (that is the latency it adds: three frames = 50 ms at 60 fps with four
/// threads), so the automatic choice stays bounded: two to four threads
/// already decode H.264 faster than real time on a CPU that manages only
/// about 30 fps with one thread.
fn cpu_decode_threads_for(requested: Option<usize>, cpus: usize) -> usize {
    match requested {
        Some(n) => n.min(16),
        None => cpus.clamp(2, 4),
    }
}

/// The threading FFmpeg actually engaged after opening the codec, for the log.
fn threading_label(active: threading::Config) -> String {
    let kind = match active.kind {
        threading::Type::None => "single-threaded",
        threading::Type::Frame => "frame-threaded",
        threading::Type::Slice => "slice-threaded",
    };
    format!("{kind} x{}", active.count)
}

impl Decoder {
    fn new(info: &CodecInfo, allow_hw: bool) -> Result<Self, String> {
        let id = match info.codec {
            Codec::H264 => codec::Id::H264,
            Codec::Hevc => codec::Id::HEVC,
        };
        let codec =
            ffmpeg::decoder::find(id).ok_or_else(|| format!("no FFmpeg decoder for {id:?}"))?;
        let mut ctx = codec::context::Context::new_with_codec(codec);
        // avcC/hvcC, exactly as the phone's encoder wrote it.
        ctx.set_extradata(Some(&info.description));
        ctx.set_time_base((1, 1_000_000));
        let mut vaapi = false;
        if allow_hw && vaapi_caps().decodes(&info.codec) {
            match attach_vaapi(&mut ctx) {
                Ok(()) => vaapi = true,
                Err(e) => log::warn!("VAAPI device not used, decoding on the CPU: {e}"),
            }
        }
        let mut threads = threading::Config::default();
        threads.kind = threading::Type::Frame;
        if vaapi {
            // One frame in flight keeps glass-to-glass latency low; the GPU
            // does the decoding work itself.
            ctx.set_flags(ffmpeg::codec::Flags::LOW_DELAY);
            threads.count = 1;
        } else {
            // Never LOW_DELAY on the CPU: FFmpeg's validate_thread_parameters()
            // treats frame threading as incompatible with it and silently
            // forces thread_count = 1, active_thread_type = 0 (single-threaded
            // decode, ~30 fps on 2302x1600 H.264).
            threads.count = cpu_decode_threads();
        }
        ctx.set_threading(threads);
        let video = match ctx.decoder().video() {
            Ok(v) => v,
            // Should the hardware decoder refuse to open (no free surface,
            // driver quirk), decode this stream on the CPU instead.
            Err(e) if vaapi => {
                log::warn!("VAAPI decoder open failed ({e}); decoding on the CPU");
                return Self::new(info, false);
            }
            Err(e) => return Err(e.to_string()),
        };
        log::info!(
            "decoder {:?} via FFmpeg ({}){}, {}",
            info.codec,
            codec.name(),
            if vaapi { ", VAAPI hardware" } else { ", CPU" },
            threading_label(video.threading())
        );
        Ok(Self {
            video,
            scaler: None,
            raw: None,
            rgba: ffmpeg::frame::Video::empty(),
            src: ffmpeg::frame::Video::empty(),
            sw: ffmpeg::frame::Video::empty(),
            vaapi,
            hw_seen: false,
            display: info.display,
        })
    }

    fn flush(&mut self) {
        self.video.flush();
    }

    fn decode(
        &mut self,
        data: &[u8],
        target: Option<Target>,
        publish: &mut dyn FnMut(Frame),
    ) -> Result<(), ffmpeg::Error> {
        let packet = ffmpeg::packet::Packet::copy(data);
        // A full decoder needs draining before it takes another packet.
        loop {
            match self.video.send_packet(&packet) {
                Ok(()) => break,
                Err(ffmpeg::Error::Other {
                    errno: ffmpeg::util::error::EAGAIN,
                }) => self.drain(target, publish)?,
                Err(e) => return Err(e),
            }
        }
        self.drain(target, publish)
    }

    fn drain(
        &mut self,
        target: Option<Target>,
        publish: &mut dyn FnMut(Frame),
    ) -> Result<(), ffmpeg::Error> {
        loop {
            match self.video.receive_frame(&mut self.src) {
                Ok(()) => {
                    if self.src.format() == Pixel::VAAPI {
                        self.to_software()?;
                        self.hw_seen = true;
                    } else {
                        self.hw_seen = false;
                    }
                    if let Some(f) = self.convert(target)? {
                        publish(f);
                    }
                }
                Err(ffmpeg::Error::Eof) => return Ok(()),
                Err(ffmpeg::Error::Other {
                    errno: ffmpeg::util::error::EAGAIN,
                }) => return Ok(()),
                Err(e) => return Err(e),
            }
        }
    }

    /// Copies a VAAPI surface into system memory (NV12 and friends that
    /// `layout`/swscale read like any software frame) and puts that frame in
    /// `src` for `convert`. The GPU surface is released right away so the
    /// decoder's small pool has it back for the next picture.
    fn to_software(&mut self) -> Result<(), ffmpeg::Error> {
        unsafe {
            ffi::av_frame_unref(self.sw.as_mut_ptr());
            let ret =
                ffi::av_hwframe_transfer_data(self.sw.as_mut_ptr(), self.src.as_ptr(), 0);
            if ret < 0 {
                return Err(ffmpeg::Error::from(ret));
            }
            let pts = self.src.pts();
            std::mem::swap(&mut self.src, &mut self.sw);
            // av_hwframe_transfer_data does not carry the timestamp over.
            self.src.set_pts(pts);
            ffi::av_frame_unref(self.sw.as_mut_ptr());
        }
        Ok(())
    }

    /// Convert the newest decoded frame: crop it and scale it straight to
    /// RGBA at the target size (the UI then only rotates it). Formats
    /// without a fast plane layout take the full-frame safe scaler and a
    /// row copy at native cropped size.
    fn convert(&mut self, target: Option<Target>) -> Result<Option<Frame>, ffmpeg::Error> {
        let (fw, fh) = (self.src.width(), self.src.height());
        let fmt = self.src.format();
        if fw == 0 || fh == 0 {
            return Ok(None);
        }
        // The sender's display hint (AirPlay) trims encoder padding when
        // the decoded frame is slightly larger. Edge crop and stats use
        // this visible size, matching the original Windows decoder.
        let (w, h) = visible_display_size(fw, fh, self.display);
        let t = target.unwrap_or_default();
        let (l, top, _, _, cw, ch) = crop_layout(t.crop, w, h);
        if cw == 0 || ch == 0 {
            return Ok(None);
        }
        let (ow, oh) = if t.width > 0 && t.height > 0 {
            (t.width, t.height)
        } else {
            (cw, ch)
        };
        let pts_us = self.src.pts().unwrap_or(0);
        if let Some(lay) = layout(fmt) {
            if let Some(rgba) = self.raw_scale(fmt, &lay, l, top, cw, ch, ow, oh) {
                return Ok(Some(Frame {
                    src_width: w,
                    src_height: h,
                    width: ow,
                    height: oh,
                    rgba,
                    seq: 0,
                    pts_us,
                }));
            }
        }
        // Safe fallback for other pixel formats (or if swscale refuses):
        // full-frame conversion with the checked scaler, then copy the
        // crop rows at its native size.
        let stale =
            !matches!(&self.scaler, Some((f, sw, sh, _)) if *f == fmt && *sw == w && *sh == h);
        if stale {
            let scaler = scaling::Context::get(
                fmt,
                w,
                h,
                Pixel::RGBA,
                w,
                h,
                scaling::Flags::BILINEAR,
            )?;
            self.scaler = Some((fmt, w, h, scaler));
        }
        let Self {
            scaler, src, rgba, ..
        } = self;
        let scaler = &mut scaler.as_mut().unwrap().3;
        *rgba = ffmpeg::frame::Video::new(Pixel::RGBA, w, h);
        scaler.run(src, rgba)?;
        let stride = rgba.stride(0);
        let cw_row = (cw * 4) as usize;
        let mut out = vec![0u8; cw_row * ch as usize];
        let data = rgba.data(0);
        for y in 0..ch as usize {
            let si = (top as usize + y) * stride + l as usize * 4;
            out[y * cw_row..(y + 1) * cw_row].copy_from_slice(&data[si..si + cw_row]);
        }
        Ok(Some(Frame {
            src_width: w,
            src_height: h,
            width: cw,
            height: ch,
            rgba: out,
            seq: 0,
            pts_us,
        }))
    }

    /// Crop and scale with swscale directly from the decoded YUV planes to
    /// RGBA (`ow` x `oh`), with no full-frame RGBA intermediate. Returns
    /// `None` when swscale cannot make a context, so `convert` can fall back.
    #[allow(clippy::too_many_arguments)]
    fn raw_scale(
        &mut self,
        fmt: Pixel,
        lay: &Layout,
        l: u32,
        top: u32,
        cw: u32,
        ch: u32,
        ow: u32,
        oh: u32,
    ) -> Option<Vec<u8>> {
        if cw == 0 || ch == 0 || ow == 0 || oh == 0 || self.src.planes() < lay.planes {
            return None;
        }
        let need = (ow as usize).checked_mul(oh as usize)?.checked_mul(4)?;
        if (ow as usize).checked_mul(4)? > c_int::MAX as usize || oh > c_int::MAX as u32 {
            return None;
        }
        let stale = !matches!(
            &self.raw,
            Some(r) if r.fmt == fmt && r.cw == cw && r.ch == ch && r.ow == ow && r.oh == oh
        );
        if stale {
            let ctx = unsafe {
                ffi::sws_getContext(
                    cw as c_int,
                    ch as c_int,
                    fmt.into(),
                    ow as c_int,
                    oh as c_int,
                    Pixel::RGBA.into(),
                    ffi::SWS_BILINEAR as c_int,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null(),
                )
            };
            if ctx.is_null() {
                self.raw = None;
                return None;
            }
            self.raw = Some(RawScaler {
                fmt,
                cw,
                ch,
                ow,
                oh,
                ctx,
            });
        }
        let ctx = self.raw.as_ref()?.ctx;
        let src = &self.src;
        // swscale's packed-RGB writers work in whole SIMD blocks and may
        // write past the end of a row even with a tight stride. On every
        // row but the last that lands in the next row and is overwritten;
        // on the last row it needs spare bytes after the picture (FFmpeg's
        // own frame buffers reserve this kind of slack). Keep the extra
        // bytes out of the finished picture, which stays tightly packed.
        const SLACK: usize = 256;
        let padded = need.checked_add(SLACK)?;
        let mut out = vec![0u8; padded];
        // Luma starts at the crop corner; chroma planes at the subsampled
        // corner. An odd crop lands on the enclosing chroma sample (half a
        // chroma sample of colour shift, as in other players).
        let s0 = src.stride(0);
        let s1 = src.stride(1);
        let cx = l >> lay.sub_w;
        let cy = top >> lay.sub_h;
        let d0 = src.data(0).as_ptr();
        let d1 = src.data(1).as_ptr();
        let p0 = unsafe { d0.add(top as usize * s0 + l as usize) };
        let p1 = if lay.interleaved {
            // NV12/NV21: plane 1 holds U and V interleaved, two bytes per
            // chroma sample.
            unsafe { d1.add(cy as usize * s1 + cx as usize * 2) }
        } else {
            unsafe { d1.add(cy as usize * s1 + cx as usize) }
        };
        let mut src_data = [p0 as *const u8, p1 as *const u8, ptr::null::<u8>(), ptr::null::<u8>()];
        let mut src_stride = [s0 as c_int, s1 as c_int, 0 as c_int, 0 as c_int];
        if lay.planes == 3 {
            let s2 = src.stride(2);
            let d2 = src.data(2).as_ptr();
            let p2 = unsafe { d2.add(cy as usize * s2 + cx as usize) };
            src_data[2] = p2 as *const u8;
            src_stride[2] = s2 as c_int;
        }
        let dst_data = [
            out.as_mut_ptr() as *mut u8,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
        ];
        let dst_stride = [(ow as usize * 4) as c_int, 0 as c_int, 0 as c_int, 0 as c_int];
        let rows = unsafe {
            ffi::sws_scale(
                ctx,
                src_data.as_ptr(),
                src_stride.as_ptr(),
                0,
                ch as c_int,
                dst_data.as_ptr(),
                dst_stride.as_ptr(),
            )
        };
        if rows <= 0 {
            return None;
        }
        out.truncate(need);
        Some(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vaapi_caps_only_claim_what_the_driver_offers() {
        let none = VaapiCaps::default();
        assert!(!none.decodes(&Codec::H264));
        assert!(!none.decodes(&Codec::Hevc));

        // Device present but libva could not be queried: H.264 may try the
        // GPU (with software fallback), HEVC never runs on the CPU.
        let unqueried = VaapiCaps {
            device: true,
            ..VaapiCaps::default()
        };
        assert!(unqueried.decodes(&Codec::H264));
        assert!(!unqueried.decodes(&Codec::Hevc));

        let h264_only = VaapiCaps {
            device: true,
            queried: true,
            h264: true,
            hevc: false,
        };
        assert!(h264_only.decodes(&Codec::H264));
        assert!(!h264_only.decodes(&Codec::Hevc));

        let both = VaapiCaps {
            device: true,
            queried: true,
            h264: true,
            hevc: true,
        };
        assert!(both.decodes(&Codec::H264));
        assert!(both.decodes(&Codec::Hevc));

        // A driver that lists HEVC but not H.264 still gets HEVC only.
        let hevc_only = VaapiCaps {
            device: true,
            queried: true,
            h264: false,
            hevc: true,
        };
        assert!(!hevc_only.decodes(&Codec::H264));
        assert!(hevc_only.decodes(&Codec::Hevc));
    }

    #[test]
    fn get_format_takes_vaapi_when_offered_and_falls_back_to_software() {
        use super::ffi::AVPixelFormat as F;
        // FFmpeg lists hardware formats first and software formats last.
        let offered = [F::AV_PIX_FMT_YUV420P, F::AV_PIX_FMT_VAAPI, F::AV_PIX_FMT_NONE];
        assert!(unsafe { get_format_vaapi(ptr::null_mut(), offered.as_ptr()) } == F::AV_PIX_FMT_VAAPI);
        let software = [F::AV_PIX_FMT_YUV420P, F::AV_PIX_FMT_YUV422P, F::AV_PIX_FMT_NONE];
        assert!(unsafe { get_format_vaapi(ptr::null_mut(), software.as_ptr()) } == F::AV_PIX_FMT_YUV422P);
        let empty = [F::AV_PIX_FMT_NONE];
        assert!(unsafe { get_format_vaapi(ptr::null_mut(), empty.as_ptr()) } == F::AV_PIX_FMT_NONE);
        assert!(unsafe { get_format_vaapi(ptr::null_mut(), ptr::null()) } == F::AV_PIX_FMT_NONE);
    }

    #[test]
    fn transferred_vaapi_frames_use_the_nv12_fast_path() {
        let nv12 = layout(Pixel::NV12).expect("NV12 layout");
        assert_eq!(nv12.planes, 2);
        assert!(nv12.interleaved);
        assert_eq!((nv12.sub_w, nv12.sub_h), (1, 1));
        // A hardware surface itself has no CPU plane layout: it must be
        // transferred to system memory first.
        assert!(layout(Pixel::VAAPI).is_none());
    }

    #[test]
    fn cpu_decode_threads_stay_bounded_and_can_be_overridden() {
        // Auto: two to four threads (each extra thread keeps one more frame
        // in flight inside the decoder).
        assert_eq!(cpu_decode_threads_for(None, 1), 2);
        assert_eq!(cpu_decode_threads_for(None, 2), 2);
        assert_eq!(cpu_decode_threads_for(None, 3), 3);
        assert_eq!(cpu_decode_threads_for(None, 4), 4);
        assert_eq!(cpu_decode_threads_for(None, 64), 4);
        // Explicit override: 1 = single-threaded, 0 = FFmpeg's own choice.
        assert_eq!(cpu_decode_threads_for(Some(1), 8), 1);
        assert_eq!(cpu_decode_threads_for(Some(0), 8), 0);
        assert_eq!(cpu_decode_threads_for(Some(6), 8), 6);
        assert_eq!(cpu_decode_threads_for(Some(999), 8), 16);
    }

    #[test]
    fn threading_label_names_the_active_mode() {
        let cfg = |kind, count| threading::Config {
            kind,
            count,
            ..Default::default()
        };
        assert_eq!(
            threading_label(cfg(threading::Type::None, 1)),
            "single-threaded x1"
        );
        assert_eq!(
            threading_label(cfg(threading::Type::Frame, 4)),
            "frame-threaded x4"
        );
        assert_eq!(
            threading_label(cfg(threading::Type::Slice, 2)),
            "slice-threaded x2"
        );
    }

    #[test]
    fn software_decoder_really_uses_frame_threads() {
        // An H.264 decoder opens without extradata (SPS/PPS arrive in-band).
        let info = CodecInfo {
            codec: Codec::H264,
            description: Vec::new(),
            keyframes_on_request: false,
            display: None,
        };
        let decoder = Decoder::new(&info, false).expect("H.264 decoder opens");
        assert!(!decoder.vaapi);
        if std::env::var_os("LEMRINUX_DECODE_THREADS").is_none() {
            // Guards the LOW_DELAY trap: that flag made FFmpeg force
            // thread_count = 1 and active_thread_type = 0 (single thread).
            let active = decoder.video.threading();
            assert_eq!(active.kind, threading::Type::Frame);
            assert!(active.count >= 2);
            assert_eq!(active.count, cpu_decode_threads());
        }
    }

    #[test]
    fn publishing_a_picture_wakes_the_ui() {
        use std::sync::atomic::AtomicU32;

        let slot = Slot::new();
        let stats = Stats::default();
        let frame = Frame {
            src_width: 1,
            src_height: 1,
            width: 1,
            height: 1,
            rgba: vec![1, 2, 3, 255],
            seq: 0,
            pts_us: 0,
        };
        // No callback yet: publishing still works.
        slot.put(frame.clone(), &stats);
        assert_eq!(stats.replaced.load(Relaxed), 0);
        assert!(slot.take().is_some());

        let hits = Arc::new(AtomicU32::new(0));
        let h = hits.clone();
        slot.on_frame.lock().unwrap().replace(Arc::new(move || {
            h.fetch_add(1, Relaxed);
        }));
        slot.put(frame.clone(), &stats);
        assert_eq!(hits.load(Relaxed), 1);
        // Replacing a picture the UI has not taken counts it and still wakes the UI.
        slot.put(frame, &stats);
        assert_eq!(hits.load(Relaxed), 2);
        assert_eq!(stats.replaced.load(Relaxed), 1);
        assert_eq!(slot.take().map(|f| f.rgba), Some(vec![1, 2, 3, 255]));
    }

    #[test]
    fn crop_layout_clamps_each_side_to_half() {
        assert_eq!(crop_layout([40, 60, 50, 70], 360, 640), (40, 60, 50, 70, 270, 510));
        assert_eq!(crop_layout([500, 500, 500, 500], 360, 640), (180, 320, 180, 320, 0, 0));
    }

    #[test]
    fn display_hint_crops_encoder_padding_when_small() {
        // No hint: use the decoded frame size.
        assert_eq!(visible_display_size(1088, 1920, None), (1088, 1920));
        // 8 px of encoder padding on each axis: trim to the sender's screen.
        assert_eq!(
            visible_display_size(1088, 1920, Some((1080, 1920))),
            (1080, 1920)
        );
        // A turned hint still fits the encoded frame: take its orientation.
        assert_eq!(
            visible_display_size(1920, 1088, Some((1080, 1920))),
            (1920, 1080)
        );
        // A hint much smaller than the frame is not a padding crop: ignore it.
        assert_eq!(
            visible_display_size(1088, 1920, Some((720, 1280))),
            (1088, 1920)
        );
        // A hint larger than the frame is ignored too.
        assert_eq!(
            visible_display_size(1080, 1920, Some((1170, 2532))),
            (1080, 1920)
        );
        // Exact size is a no-op.
        assert_eq!(
            visible_display_size(1170, 2532, Some((1170, 2532))),
            (1170, 2532)
        );
    }
}
