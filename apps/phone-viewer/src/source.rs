//! Where the viewer gets its pictures: a real Android phone through adb and
//! the scrcpy server, or a recorded `.scrcpy` stream.
//!
//! The phone path is deliberately small: start adb if needed, pick one
//! authorized device, run the bundled scrcpy server, then hand the packets to
//! `lemrinux-video` as the same records the desktop app uses. Stage 3 moves
//! this connection code into the app.

use std::io::{self, Read, Write};
use std::net::TcpStream;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use lemrinux_android::adb::{start_server, AdbClient, Target, DEFAULT_PORT};
use lemrinux_android::control::{keycode, Control, ACTION_DOWN, ACTION_UP};
use lemrinux_android::devices::{self, AdbDevice};
use lemrinux_android::mirror::{
    self, read_device_meta, Mirror, Packet, Session, VideoOptions, VideoReader, CODEC_H264,
    CODEC_H265,
};
use lemrinux_core::api::{Codec, CodecInfo};
use lemrinux_core::nal::{annexb_to_lengths, avcc_from_annexb, hvcc_from_annexb};
use lemrinux_core::source::{RecordStream, VideoSource};
use lemrinux_core::stream::Record;

/// The bundled server, pinned by `lemrinux-android/src/scrcpy.rs`.
pub static SERVER: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../LemrinuxDev/resources/third_party/scrcpy/scrcpy-server-v5.0.1"
));

/// What the window shows about the connection. Shared by the window and the
/// source thread; every field is a copy, never a lock held across a call.
#[derive(Default)]
pub struct Status {
    inner: Mutex<StatusInner>,
}

#[derive(Clone, Default)]
struct StatusInner {
    phase: &'static str,
    device: String,
    error: String,
    size: Option<(u32, u32)>,
}

#[derive(Clone, Debug, Default)]
pub struct StatusView {
    pub phase: &'static str,
    pub device: String,
    pub error: String,
    pub size: Option<(u32, u32)>,
}

impl Status {
    pub fn view(&self) -> StatusView {
        let g = self.inner.lock().unwrap();
        StatusView {
            phase: g.phase,
            device: g.device.clone(),
            error: g.error.clone(),
            size: g.size,
        }
    }

    fn set(&self, f: impl FnOnce(&mut StatusInner)) {
        let mut g = self.inner.lock().unwrap();
        f(&mut g);
    }

    fn connecting(&self, device: &str) {
        self.set(|g| {
            *g = StatusInner {
                phase: "connecting",
                device: device.to_string(),
                ..StatusInner::default()
            };
        });
    }

    fn streaming(&self, device: &str, size: Option<(u32, u32)>) {
        self.set(|g| {
            g.phase = "streaming";
            g.device = device.to_string();
            g.error.clear();
            g.size = size;
        });
    }

    fn size(&self, size: (u32, u32)) {
        self.set(|g| g.size = Some(size));
    }

    fn error(&self, e: impl Into<String>) {
        let e = e.into();
        self.set(|g| {
            g.phase = "error";
            g.error = e;
        });
    }
}

/// The control socket while a session streams. The decoder thread owns the
/// source; the window keeps this small handle to send touches and keys.
#[derive(Clone)]
pub struct Remote {
    control: Arc<Mutex<Option<TcpStream>>>,
}

impl Remote {
    pub fn send(&self, msgs: &[Control]) {
        let mut c = self.control.lock().unwrap();
        let Some(s) = c.as_mut() else { return };
        let mut buf = Vec::with_capacity(32 * msgs.len());
        for m in msgs {
            buf.extend_from_slice(&m.encode());
        }
        if let Err(e) = s.write_all(&buf) {
            log::info!("android: control socket closed: {e}");
            *c = None;
        }
    }

    /// BACK, or wakes the phone when its screen is off.
    pub fn back(&self) {
        self.send(&[
            Control::BackOrScreenOn {
                action: ACTION_DOWN,
            },
            Control::BackOrScreenOn { action: ACTION_UP },
        ]);
    }

    pub fn home(&self) {
        self.send(&Control::key_tap(keycode::HOME, 0));
    }

    /// Asks the phone's encoder for a fresh keyframe (new config follows).
    pub fn reset_video(&self) {
        self.send(&[Control::ResetVideo]);
    }
}

/// A real phone: `open` starts a scrcpy session; the caller retries when it ends.
pub struct AndroidSource {
    pub client: AdbClient,
    pub serial: String,
    pub name: String,
    pub options: VideoOptions,
    pub status: Arc<Status>,
    pub stop: Arc<AtomicBool>,
    remote: Remote,
}

impl AndroidSource {
    pub fn new(
        client: AdbClient,
        serial: String,
        name: String,
        options: VideoOptions,
        status: Arc<Status>,
        stop: Arc<AtomicBool>,
    ) -> Self {
        Self {
            client,
            serial,
            name,
            options,
            status,
            stop,
            remote: Remote {
                control: Arc::new(Mutex::new(None)),
            },
        }
    }

    /// The handle the window keeps to control the phone.
    pub fn remote(&self) -> Remote {
        self.remote.clone()
    }
}

impl VideoSource for AndroidSource {
    fn open(&mut self) -> Option<(CodecInfo, Box<dyn RecordStream>)> {
        if self.stop.load(Relaxed) {
            return None;
        }
        self.status.connecting(&self.name);
        let serial = self.serial.clone();
        let target = Target::Serial(&serial);
        let m = match Mirror::start(&self.client, &target, SERVER, &self.options) {
            Ok(m) => m,
            Err(e) => {
                self.status.error(format!("{e}"));
                log::warn!("android: {e}");
                std::thread::sleep(Duration::from_millis(800));
                return None;
            }
        };
        if self.stop.load(Relaxed) {
            return None;
        }
        let Mirror {
            device_name,
            mut video,
            audio,
            control,
            session,
        } = m;
        drop(audio);
        *self.remote.control.lock().unwrap() = control;
        let (info, size) = match first_config(&mut video) {
            Ok(x) => x,
            Err(e) => {
                self.status.error(format!("{e}"));
                return None;
            }
        };
        let name = if device_name.is_empty() {
            self.name.clone()
        } else {
            device_name.clone()
        };
        self.name = name.clone();
        self.status.streaming(&name, size);
        let (width, height) = size.unwrap_or((0, 0));
        log::info!(
            "android: mirroring {name:?} {:?} {width}x{height}",
            info.codec
        );
        Some((
            info.clone(),
            Box::new(Records {
                video,
                status: self.status.clone(),
                stop: self.stop.clone(),
                _session: Some(session),
                _control: self.remote.control.clone(),
            }),
        ))
    }

    fn request_keyframe(&self) {
        self.remote.send(&[Control::ResetVideo]);
    }

    fn finished(&self) -> bool {
        self.stop.load(Relaxed)
    }
}

struct Records {
    video: VideoReader<TcpStream>,
    status: Arc<Status>,
    stop: Arc<AtomicBool>,
    /// Keeps the scrcpy server (and its sockets) alive while it streams.
    _session: Option<Session>,
    /// Keeps the control connection open for `request_keyframe`.
    _control: Arc<Mutex<Option<TcpStream>>>,
}

impl RecordStream for Records {
    fn next_record(&mut self) -> Option<Record> {
        loop {
            if self.stop.load(Relaxed) {
                return None;
            }
            let p = match self.video.next_packet() {
                Ok(p) => p,
                Err(e) => {
                    if !self.stop.load(Relaxed) {
                        log::info!("android: stream ended: {e}");
                    }
                    return None;
                }
            };
            match p {
                Packet::Session { width, height, .. } => {
                    if width > 0 && height > 0 {
                        self.status.size((width, height));
                    }
                }
                Packet::Config(c) => {
                    if let Some(info) = codec_info(self.video.codec, &c) {
                        return Some(Record::Config(info));
                    }
                    log::warn!("android: config packet without parameter sets");
                    return None;
                }
                Packet::Media { key, data, .. } => {
                    return Some(Record::Frame {
                        key,
                        rebuild: false,
                        data: annexb_to_lengths(&data),
                    });
                }
            }
        }
    }
}

fn codec_info(codec: u32, config: &[u8]) -> Option<CodecInfo> {
    let (codec, description) = match codec {
        CODEC_H264 => (Codec::H264, avcc_from_annexb(config)?),
        CODEC_H265 => (Codec::Hevc, hvcc_from_annexb(config)?),
        _ => return None,
    };
    Some(CodecInfo {
        codec,
        description,
        keyframes_on_request: true,
        display: None,
    })
}

/// Reads up to the first config packet; media before it cannot be decoded.
fn first_config<R: Read>(v: &mut VideoReader<R>) -> io::Result<(CodecInfo, Option<(u32, u32)>)> {
    if v.codec != CODEC_H264 && v.codec != CODEC_H265 {
        return Err(io::Error::other(format!(
            "codec {} is not H.264 or H.265",
            mirror::codec_name(v.codec)
        )));
    }
    let mut size = None;
    for _ in 0..64 {
        match v.next_packet()? {
            Packet::Session { width, height, .. } => size = Some((width, height)),
            Packet::Config(c) => {
                let mut info = codec_info(v.codec, &c)
                    .ok_or_else(|| io::Error::other("config has no parameter sets"))?;
                info.display = size;
                return Ok((info, size));
            }
            Packet::Media { .. } => {}
        }
    }
    Err(io::Error::other("no config packet"))
}

/// A recorded scrcpy stream (64-byte name, codec id, packets), looped.
pub struct FixtureSource {
    pub path: PathBuf,
    pub status: Arc<Status>,
    pub stop: Arc<AtomicBool>,
    data: Option<Arc<Vec<u8>>>,
    /// A bad file will not get better by reopening it.
    failed: bool,
}

impl FixtureSource {
    pub fn new(path: PathBuf, status: Arc<Status>, stop: Arc<AtomicBool>) -> Self {
        Self {
            path,
            status,
            stop,
            data: None,
            failed: false,
        }
    }
}

struct SharedCursor {
    data: Arc<Vec<u8>>,
    pos: usize,
}

impl Read for SharedCursor {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let rest = &self.data[self.pos.min(self.data.len())..];
        let n = rest.len().min(buf.len());
        buf[..n].copy_from_slice(&rest[..n]);
        self.pos += n;
        Ok(n)
    }
}

impl VideoSource for FixtureSource {
    fn open(&mut self) -> Option<(CodecInfo, Box<dyn RecordStream>)> {
        if self.stop.load(Relaxed) {
            return None;
        }
        if self.data.is_none() {
            match std::fs::read(&self.path) {
                Ok(d) => self.data = Some(Arc::new(d)),
                Err(e) => {
                    self.status.error(format!("{}: {e}", self.path.display()));
                    self.failed = true;
                    return None;
                }
            }
        }
        let mut r = SharedCursor {
            data: self.data.clone()?,
            pos: 0,
        };
        let opened = read_device_meta(&mut r).and_then(|name| {
            let mut v = VideoReader::new(r)?;
            let (info, size) = first_config(&mut v)?;
            Ok((name, v, info, size))
        });
        let (name, video, info, size) = match opened {
            Ok(x) => x,
            Err(e) => {
                self.status.error(e.to_string());
                self.failed = true;
                return None;
            }
        };
        self.status.streaming(&name, size);
        let (width, height) = size.unwrap_or((0, 0));
        log::info!(
            "fixture {:?} {:?} {width}x{height}",
            name,
            info.codec
        );
        Some((
            info.clone(),
            Box::new(FixtureRecords {
                video,
                pacer: Pacer::default(),
                stop: self.stop.clone(),
                _session: None,
            }),
        ))
    }

    fn finished(&self) -> bool {
        self.stop.load(Relaxed) || self.failed
    }
}

struct FixtureRecords {
    video: VideoReader<SharedCursor>,
    pacer: Pacer,
    stop: Arc<AtomicBool>,
    _session: Option<()>,
}

impl RecordStream for FixtureRecords {
    fn next_record(&mut self) -> Option<Record> {
        loop {
            if self.stop.load(Relaxed) {
                return None;
            }
            let p = match self.video.next_packet() {
                Ok(p) => p,
                Err(e) => {
                    if !self.stop.load(Relaxed) {
                        log::info!("fixture ended: {e}");
                    }
                    return None;
                }
            };
            match p {
                Packet::Session { .. } => {}
                Packet::Config(c) => {
                    if let Some(info) = codec_info(self.video.codec, &c) {
                        return Some(Record::Config(info));
                    }
                    return None;
                }
                Packet::Media { pts, key, data } => {
                    self.pacer.wait(pts, &self.stop);
                    return Some(Record::Frame {
                        key,
                        rebuild: false,
                        data: annexb_to_lengths(&data),
                    });
                }
            }
        }
    }
}

#[derive(Default)]
struct Pacer {
    start: Option<Instant>,
    pts0: Option<u64>,
}

impl Pacer {
    fn wait(&mut self, pts: u64, stop: &AtomicBool) {
        let start = *self.start.get_or_insert_with(Instant::now);
        let pts0 = *self.pts0.get_or_insert(pts);
        let due = start + Duration::from_micros(pts.saturating_sub(pts0));
        while !stop.load(Relaxed) {
            let now = Instant::now();
            if now >= due {
                return;
            }
            std::thread::sleep((due - now).min(Duration::from_millis(20)));
        }
    }
}

/// The `adb` program: `LEMRINUX_ADB=<path>`, `PATH`, then the usual system places.
pub fn find_adb() -> Option<PathBuf> {
    if let Some(v) = std::env::var_os("LEMRINUX_ADB") {
        if v == "none" {
            return None;
        }
        let p = PathBuf::from(v);
        return p.is_file().then_some(p);
    }
    if let Some(path) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path) {
            let p = dir.join("adb");
            if p.is_file() {
                return Some(p);
            }
        }
    }
    ["/usr/bin/adb", "/usr/local/bin/adb", "/snap/bin/adb"]
        .into_iter()
        .map(PathBuf::from)
        .find(|p| p.is_file())
}

/// Starts the adb server if none answers, then returns the client and the
/// authorized device to mirror.
pub fn connect(serial: Option<&str>) -> Result<(AdbClient, String, String), String> {
    let client = AdbClient::default();
    if client.server_version().is_err() {
        let adb = find_adb().ok_or(
            "adb is not installed. On Linux Mint / Ubuntu run: sudo apt install adb",
        )?;
        log::info!("adb: starting the server with {}", adb.display());
        let status = start_server(&adb, DEFAULT_PORT)
            .map_err(|e| format!("could not start {}: {e}", adb.display()))?;
        if !status.success() {
            return Err(format!("{} start-server failed ({status})", adb.display()));
        }
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut last = String::new();
        while Instant::now() < deadline {
            match client.server_version() {
                Ok(v) => {
                    log::info!("adb: server version {v}");
                    break;
                }
                Err(e) => last = e.to_string(),
            }
            std::thread::sleep(Duration::from_millis(150));
        }
        if client.server_version().is_err() {
            return Err(format!("adb server did not start: {last}"));
        }
    }

    let list = client.devices_l().map_err(|e| format!("adb devices: {e}"))?;
    let devices = devices::parse_list(&list);
    if devices.is_empty() {
        return Err(
            "No phone found. Connect it by USB, enable USB debugging, and accept the prompt on the phone."
                .into(),
        );
    }
    let chosen: Option<AdbDevice> = match serial {
        Some(want) => devices.iter().find(|d| d.serial == want).cloned(),
        None => devices
            .iter()
            .find(|d| d.state.is_authorized())
            .cloned(),
    };
    let Some(device) = chosen else {
        let seen: Vec<String> = devices
            .iter()
            .map(|d| format!("{} ({})", d.serial, state_name(&d.state)))
            .collect();
        return Err(match serial {
            Some(want) => format!("`{want}` is not connected. Seen: {}", seen.join(", ")),
            None => format!(
                "No authorized phone. Seen: {}. Accept the USB debugging prompt on the phone.",
                seen.join(", ")
            ),
        });
    };
    if !device.state.is_authorized() {
        return Err(format!(
            "{} is {}. Accept the USB debugging prompt on the phone.",
            device.serial,
            state_name(&device.state)
        ));
    }
    let name = device
        .model
        .clone()
        .or_else(|| device.device.clone())
        .unwrap_or_else(|| device.serial.clone());
    Ok((client, device.serial, name))
}

fn state_name(s: &lemrinux_android::devices::DeviceState) -> String {
    format!("{s:?}")
}
