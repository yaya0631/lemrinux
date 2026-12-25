//! One USB Direct capture session: Apple's QuickTime screen-capture protocol over libusb-1.0.
//!
//! 1. Switch the device to its capture configuration (vendor request 0x40/0x52, wIndex 2) and
//!    wait for it to re-enumerate.
//! 2. Prove trust through usbmuxd (link.rs), which owns the device's mux interface: a TLS
//!    lockdown session with the stored pair record, started and stopped again. Without it the
//!    device stays silent.
//! 3. Claim the capture interface (class 0xFF, subclass 0x2A), clear both halts, answer the
//!    handshake (PING, CWPA/AFMT/CVRP/CLOK/TIME/SKEW/GO!) and receive FEED (video) and EAT! (PCM).
//! 4. On stop: HPA0/HPD0 and the disable request (wIndex 0).

use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::mpsc::{sync_channel, Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use super::usb::{self, Config, Device, Iface, Open, TIMEOUT};
use super::wire::{self, CmTime, Format, Sample};

const VENDOR: u8 = 0xFF;
const QT_SUBCLASS: u8 = 0x2A;
const MUX_SUBCLASS: u8 = 0xFE;
/// One USB request per read, 100 ms timeout.
const READ_SIZE: usize = 0x10000;
const READ_TIMEOUT_MS: u32 = 100;

/// What the session reports; called from its own threads.
pub trait Sink: Send + Sync {
    fn state(&self, phase: &'static str, detail: &str);
    /// A new video format (avcC / hvcC as the device sent it).
    fn format(&self, f: &Format);
    /// One access unit, length-prefixed NAL units.
    fn video(&self, au: Vec<u8>);
    /// 48 kHz stereo s16le.
    fn audio(&self, pcm: &[u8]);
    /// The device's ProductType, learned during the trust check.
    fn product(&self, _product_type: &str) {}
}

/// Rate of the device's audio clock against the host clock, for SKEW (session.py SkewMeter):
/// each 2 s window keeps its least-delayed arrival, the rate is the slope between the first
/// and newest window (6 s minimum), a jump in either clock starts over, and the result stays
/// within 0.2 % of nominal.
#[derive(Default)]
pub struct SkewMeter {
    scale: u32,
    last: Option<(f64, f64)>,
    first: Option<(f64, f64)>,
    win: Option<(f64, f64, f64)>,
    done: Option<(f64, f64)>,
}

impl SkewMeter {
    const WINDOW: f64 = 2.0;
    const MIN_SPAN: f64 = 6.0;
    const LIMIT: f64 = 0.002;
    const JUMP: f64 = 0.5;

    pub fn new() -> Self {
        Self {
            scale: 48000,
            ..Self::default()
        }
    }

    pub fn add(&mut self, pts: CmTime, local: CmTime) {
        if pts.scale != 0 {
            self.scale = pts.scale;
        }
        let (dev, loc) = (pts.seconds(), local.seconds());
        if let Some((ld, ll)) = self.last {
            let (dd, dl) = (dev - ld, loc - ll);
            if dd < 0.0 || dl < 0.0 || (dd - dl).abs() > Self::JUMP {
                *self = Self {
                    scale: self.scale,
                    ..Self::default()
                };
            }
        }
        self.last = Some((dev, loc));
        let off = loc - dev;
        match self.win {
            None => self.win = Some((dev, dev, off)),
            Some(w) if dev - w.0 >= Self::WINDOW => {
                if self.first.is_none() {
                    self.first = Some((w.1, w.2));
                } else {
                    self.done = Some((w.1, w.2));
                }
                self.win = Some((dev, dev, off));
            }
            Some(w) if off < w.2 => self.win = Some((w.0, dev, off)),
            _ => {}
        }
    }

    pub fn rate(&self) -> f64 {
        let nominal = if self.scale == 0 {
            48000.0
        } else {
            self.scale as f64
        };
        let (Some(f), Some(d)) = (self.first, self.done) else {
            return nominal;
        };
        let span = d.0 - f.0;
        if span < Self::MIN_SPAN {
            return nominal;
        }
        let r = nominal * (span + d.1 - f.1) / span;
        r.clamp(nominal * (1.0 - Self::LIMIT), nominal * (1.0 + Self::LIMIT))
    }
}

/// A CMClock running on host time, in nanoseconds.
struct HostClock {
    id: u64,
    start: Instant,
}

impl HostClock {
    fn new(id: u64) -> Self {
        Self {
            id,
            start: Instant::now(),
        }
    }

    fn now(&self) -> CmTime {
        CmTime::ns(self.start.elapsed().as_nanos() as u64)
    }
}

/// (normal-config value, capture-config value). The normal configuration has the mux
/// interface (0xFF/0xFE) and no capture interface; the capture one has the capture
/// interface (0xFF/0x2A).
fn configs_of(configs: &[Config]) -> (Option<u8>, Option<u8>) {
    let has = |c: &Config, sub: u8| {
        c.interfaces
            .iter()
            .any(|i| i.class == VENDOR && i.subclass == sub)
    };
    let qt = configs
        .iter()
        .find(|c| has(c, QT_SUBCLASS))
        .map(|c| c.value);
    let mux = configs
        .iter()
        .find(|c| !has(c, QT_SUBCLASS) && has(c, MUX_SUBCLASS))
        .map(|c| c.value);
    (mux, qt)
}

fn configs(dev: &Device) -> (Option<u8>, Option<u8>) {
    configs_of(&dev.configs)
}

fn interface(configs: &[Config], value: u8, subclass: u8) -> Option<&Iface> {
    configs
        .iter()
        .find(|c| c.value == value)?
        .interfaces
        .iter()
        .find(|i| i.class == VENDOR && i.subclass == subclass)
}

/// Tester switches for the Linux USB Direct flow, read from the environment once per
/// activation. They exist so a single real-device session answers how the device and
/// usbmuxd behave after the capture switch:
/// - `LEMRINUX_USB_NO_CONFIG`: never select a configuration (`SET_CONFIGURATION`).
/// - `LEMRINUX_USB_SKIP_TRUST`: skip the lockdown trust probe through usbmuxd.
/// - `LEMRINUX_USB_TRUST_FIRST`: prove trust while the device is still in its normal
///   configuration, before requesting capture mode.
/// - `LEMRINUX_USB_SETTLE_MS`: wait this long (at most 60 s) after the capture-mode
///   reconnect before opening the capture configuration.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Diag {
    no_config: bool,
    skip_trust: bool,
    trust_first: bool,
    settle_ms: u64,
}

impl Diag {
    fn from_env() -> Self {
        Self::from_lookup(|k| std::env::var(k).ok())
    }

    fn from_lookup(get: impl Fn(&str) -> Option<String>) -> Self {
        let flag = |key: &str| {
            get(key).is_some_and(|v| {
                matches!(
                    v.trim().to_ascii_lowercase().as_str(),
                    "1" | "true" | "yes" | "on"
                )
            })
        };
        let settle_ms = get("LEMRINUX_USB_SETTLE_MS")
            .and_then(|v| v.trim().parse::<u64>().ok())
            .unwrap_or(0)
            .min(60_000);
        Self {
            no_config: flag("LEMRINUX_USB_NO_CONFIG"),
            skip_trust: flag("LEMRINUX_USB_SKIP_TRUST"),
            trust_first: flag("LEMRINUX_USB_TRUST_FIRST"),
            settle_ms,
        }
    }
}

/// One line per configuration with its interfaces (number, class/subclass, endpoints), for
/// the log: tells a tester exactly which configurations an iPhone/iPad offers.
fn describe_configs(configs: &[Config]) -> String {
    if configs.is_empty() {
        return "none".into();
    }
    let mut out = Vec::new();
    for c in configs {
        let mut ifaces = Vec::new();
        for i in &c.interfaces {
            let eps: Vec<String> = i
                .endpoints
                .iter()
                .map(|e| format!("{:02x}", e.address))
                .collect();
            ifaces.push(format!(
                "if {} class 0x{:02x}/0x{:02x} eps {}",
                i.number,
                i.class,
                i.subclass,
                if eps.is_empty() {
                    "none".to_string()
                } else {
                    eps.join(",")
                }
            ));
        }
        out.push(format!(
            "config {}: {}",
            c.value,
            if ifaces.is_empty() {
                "no interfaces".to_string()
            } else {
                ifaces.join("; ")
            }
        ));
    }
    out.join(" | ")
}

/// Does the configuration with value `value` hold an interface of `subclass`?
fn has_interface(configs: &[Config], value: u8, subclass: u8) -> bool {
    interface(configs, value, subclass).is_some()
}

/// Where the session reads and writes once the capture interface is claimed.
struct Capture {
    dev: Arc<Open>,
    iface: u8,
    ep_in: u8,
    ep_out: u8,
}

pub struct Session {
    serial: String,
    sink: Arc<dyn Sink>,
    display: (u32, u32),
    stop: Arc<AtomicBool>,
    audio_to_pc: Arc<AtomicBool>,
    mux_cfg: Option<u8>,
    cap: Option<Capture>,
    write_lock: Mutex<()>,
    // protocol state
    need: Vec<u8>,
    clock: Option<HostClock>,
    audio_clock: Option<HostClock>,
    device_audio_clock: u64,
    skew: SkewMeter,
    pinged: bool,
    streaming: bool,
    audio_on: bool,
    released: bool,
}

/// Handles another thread uses while the session runs.
#[derive(Clone)]
pub struct Control {
    pub stop: Arc<AtomicBool>,
    pub audio_to_pc: Arc<AtomicBool>,
}

impl Session {
    pub fn new(
        serial: &str,
        sink: Arc<dyn Sink>,
        display: (u32, u32),
        audio_to_pc: bool,
    ) -> (Self, Control) {
        let control = Control {
            stop: Arc::new(AtomicBool::new(false)),
            audio_to_pc: Arc::new(AtomicBool::new(audio_to_pc)),
        };
        let s = Self {
            serial: serial.replace('-', "").to_uppercase(),
            sink,
            display,
            stop: control.stop.clone(),
            audio_to_pc: control.audio_to_pc.clone(),
            mux_cfg: None,
            cap: None,
            write_lock: Mutex::new(()),
            need: Vec::new(),
            clock: None,
            audio_clock: None,
            device_audio_clock: 0,
            skew: SkewMeter::new(),
            pinged: false,
            streaming: false,
            audio_on: false,
            released: false,
        };
        (s, control)
    }

    /// Blocks until stopped or the stream fails.
    pub fn run(mut self) -> Result<(), String> {
        let r = self.activate().and_then(|_| self.receive());
        self.close_stream();
        self.deactivate();
        if self.stop.load(Relaxed) {
            Ok(())
        } else {
            r
        }
    }

    fn find(&self) -> Result<Option<Device>, String> {
        usb::find(&self.serial)
    }

    /// Linux: find the device, open it and select `qt`, retrying while udev resets the
    /// configuration and starts usbmuxd after the re-enumeration. Both processes otherwise race
    /// to choose the device's configuration in the same second.
        fn open_ready(&self, qt: u8, diag: &Diag) -> Result<(Device, Arc<Open>), String> {
        let mut last = String::new();
        for attempt in 1..=3 {
            if self.stop.load(Relaxed) {
                return Err("Stopped.".into());
            }
            let Some(dev) = self.find()? else {
                last = "The device disappeared. Plug it in again and retry.".into();
                std::thread::sleep(Duration::from_millis(300));
                continue;
            };
            let h = match dev.open() {
                Ok(h) => Arc::new(h),
                Err(e) => {
                    log::warn!("usb direct: open failed ({e}) on attempt {attempt}");
                    last = e;
                    std::thread::sleep(Duration::from_millis(300));
                    continue;
                }
            };
            // udev sets bConfigurationValue=0 when it starts usbmuxd; give the daemon a
            // moment to configure the device before deciding anything.
            let start = Instant::now();
            while h.active_configuration().is_none()
                && start.elapsed() < Duration::from_millis(1500)
                && !self.stop.load(Relaxed)
            {
                std::thread::sleep(Duration::from_millis(100));
            }
            let active = h.active_configuration();
            log::info!(
                "usb direct: attempt {attempt}: active configuration {active:?}, usbmuxd socket {}",
                crate::link::usbmuxd_socket_present()
            );
            if diag.no_config {
                log::info!(
                    "usb direct: LEMRINUX_USB_NO_CONFIG set; not selecting configuration {qt} (active {active:?})"
                );
                return Ok((dev, h));
            }
            match h.set_configuration(qt) {
                Ok(()) => return Ok((dev, h)),
                Err(e) if h.active_configuration() == Some(qt) => {
                    log::info!("usb direct: configuration {qt} is active despite error {e}");
                    return Ok((dev, h));
                }
                Err(e) => {
                    log::warn!(
                        "usb direct: selecting configuration {qt} failed ({e}) on attempt {attempt}"
                    );
                    last = format!(
                        "Could not select the capture configuration ({e}). Unplug the device and retry."
                    );
                    std::thread::sleep(Duration::from_millis(300));
                }
            }
        }
        Err(last)
    }

    /// Linux: claim the capture interface after [`Self::open_ready`]; retries the whole
    /// sequence when the configuration changed under us or the claim failed because the
    /// device was busy.
        fn claim_capture(&self, qt: u8, diag: &Diag) -> Result<(Arc<Open>, u8, u8, u8), String> {
        let mut last = String::new();
        for attempt in 1..=3 {
            if self.stop.load(Relaxed) {
                return Err("Stopped.".into());
            }
            let (dev, h) = self.open_ready(qt, diag)?;
            if !dev.configs.iter().any(|c| c.value == qt) {
                return Err("capture configuration missing".into());
            }
            let iface = interface(&dev.configs, qt, QT_SUBCLASS)
                .ok_or("The capture interface is missing from the capture configuration.")?;
            let (Some(ep_in), Some(ep_out)) = (iface.ep_in(), iface.ep_out()) else {
                return Err("The capture interface has no bulk endpoints.".into());
            };
            let (ep_in, ep_out) = (ep_in.address, ep_out.address);
            match h.claim(iface.number) {
                Ok(()) => {
                    // usbmuxd can switch the configuration back after the claim; a claim on
                    // the wrong configuration would read nothing.
                    let active = h.active_configuration();
                    log::info!(
                        "usb direct: claimed capture interface {} (active configuration {active:?}, attempt {attempt})",
                        iface.number
                    );
                    if !diag.no_config && active != Some(qt) {
                        log::warn!(
                            "usb direct: configuration changed after the claim (wanted {qt}); retrying"
                        );
                        h.release(iface.number);
                        last = "The device changed configuration while Lemrinux was opening it. Unplug it and retry.".into();
                        std::thread::sleep(Duration::from_millis(300));
                        continue;
                    }
                    return Ok((h, iface.number, ep_in, ep_out));
                }
                Err(e) if attempt < 3 && (e == -16 || e == -19) => {
                    log::warn!(
                        "usb direct: claim failed ({e}) on attempt {attempt}; retrying the whole sequence"
                    );
                    last = format!(
                        "Could not open the capture interface ({e}). Unplug the device and retry."
                    );
                    std::thread::sleep(Duration::from_millis(300));
                }
                Err(e) => {
                    return Err(format!(
                        "Could not open the capture interface ({e}). Unplug the device and retry."
                    ));
                }
            }
        }
        Err(last)
    }

    /// Linux: log the device's configurations and the active diagnostic switches, optionally
    /// settle, prove trust through usbmuxd, then claim the capture interface, clear both
    /// halts and arm the capture.
        fn start_capture(
        &mut self,
        dev: &Device,
        qt: u8,
        diag: &Diag,
        skip_trust: bool,
    ) -> Result<(), String> {
        log::info!("usb direct: configurations: {}", describe_configs(&dev.configs));
        log::info!(
            "usb direct: capture config {qt} has usbmux interface: {}",
            has_interface(&dev.configs, qt, MUX_SUBCLASS)
        );
        log::info!(
            "usb direct: diagnostics: no_config={} skip_trust={} trust_first={} settle_ms={}",
            diag.no_config,
            diag.skip_trust,
            diag.trust_first,
            diag.settle_ms
        );
        if diag.settle_ms > 0 {
            log::info!(
                "usb direct: waiting {} ms before opening the capture configuration",
                diag.settle_ms
            );
            let end = Instant::now() + Duration::from_millis(diag.settle_ms);
            while Instant::now() < end && !self.stop.load(Relaxed) {
                let left = end.saturating_duration_since(Instant::now());
                std::thread::sleep(left.min(Duration::from_millis(100)));
            }
            if self.stop.load(Relaxed) {
                return Err("Stopped.".into());
            }
        }
        if !skip_trust {
            let _ = self.open_ready(qt, diag)?;
            self.prove_trust()?;
        } else {
            log::info!("usb direct: trust probe skipped for this start");
        }
        let (h, iface, ep_in, ep_out) = self.claim_capture(qt, diag)?;
        for ep in [ep_in, ep_out] {
            if let Err(e) = h.clear_halt(ep) {
                log::info!("usb direct: clear halt 0x{ep:02x}: {e}");
            }
        }
        log::info!(
            "usb direct: capture module started: config {qt}, interface {iface}, in=0x{ep_in:02x} out=0x{ep_out:02x}"
        );
        self.cap = Some(Capture {
            dev: h,
            iface,
            ep_in,
            ep_out,
        });
        Ok(())
    }

    fn capture_request(&self, dev: &Device, enable: bool) {
        // The device drops off the bus right after, so an error here is normal.
        if let Ok(h) = dev.open() {
            let _ = h.control(0x40, 0x52, 0, if enable { 2 } else { 0 }, &mut [], 1000);
        }
    }

    fn wait_reconnect(&self, want_capture: bool, patience: Duration) -> Result<Device, String> {
        let t = Instant::now();
        while t.elapsed() < Duration::from_secs(4) && !self.stop.load(Relaxed) {
            if self.find()?.is_none() {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        let t = Instant::now();
        while t.elapsed() < patience && !self.stop.load(Relaxed) {
            if let Some(d) = self.find()? {
                if configs(&d).1.is_some() == want_capture {
                    std::thread::sleep(Duration::from_millis(800)); // let udev/configuration settle
                    return Ok(self.find()?.unwrap_or(d));
                }
            }
            std::thread::sleep(Duration::from_millis(250));
        }
        if self.stop.load(Relaxed) {
            return Err("Stopped.".into());
        }
        Err(if want_capture {
            "The device did not come back in screen-capture mode. Restart the iPhone/iPad (turn it off and on), \
             plug it in again, unlock it and retry."
        } else {
            "The device did not leave screen-capture mode. Unplug it, plug it in again and retry."
        }
        .into())
    }

    /// qcast's order: normal mode -> capture request -> reconnect with the capture configuration
    /// -> trust over usbmux -> capture interface. A device left in capture mode by an earlier
    /// attempt stays silent, so it is switched back to normal first.
    fn activate(&mut self) -> Result<(), String> {
        let not_attached = "The device isn't available over USB. Unplug the cable, plug it in \
             again, unlock the iPhone/iPad and retry.";
        let mut dev = self.find()?.ok_or(not_attached)?;
        let (mux, mut qt) = configs(&dev);
        self.mux_cfg = mux;
        self.sink
            .state("activating", "Switching the device to screen capture");
        let mut adopt = false;
        if qt.is_some() {
            log::info!(
                "usb direct: device is still in capture mode; switching it back to normal first"
            );
            self.capture_request(&dev, false);
            match self.wait_reconnect(false, Duration::from_secs(6)) {
                Ok(d) => dev = d,
                Err(_) if !self.stop.load(Relaxed) => {
                    log::info!("usb direct: device stayed in capture mode; adopting it");
                    adopt = true;
                    dev = self
                        .find()?
                        .ok_or("The device disappeared. Plug it in again and retry.")?;
                }
                Err(e) => return Err(e),
            }
            let (m, q) = configs(&dev);
            self.mux_cfg = self.mux_cfg.or(m);
            qt = q;
        }
        let (diag, mut trusted_first) = (Diag::from_env(), false);
        if !adopt {
            log::info!(
                "usb direct: requesting capture mode ({} configurations)",
                dev.configs.len()
            );
            if diag.trust_first {
                log::info!(
                    "usb direct: LEMRINUX_USB_TRUST_FIRST set; proving trust before the capture switch"
                );
                self.prove_trust()?;
                trusted_first = true;
            }
            self.capture_request(&dev, true);
            dev = self.wait_reconnect(true, Duration::from_secs(15))?;
            let (m, q) = configs(&dev);
            self.mux_cfg = self.mux_cfg.or(m);
            qt = q;
        }
        let qt = qt.ok_or(
            "The device did not offer its screen-capture configuration. Unlock it and try again. \
             If it keeps failing, restart the iPhone/iPad.",
        )?;
        log::info!(
            "usb direct: capture mode on ({} configurations, capture config {qt})",
            dev.configs.len()
        );

        let skip_trust = diag.skip_trust || trusted_first;
        self.start_capture(&dev, qt, &diag, skip_trust)
    }

    /// Through usbmuxd (it owns the mux interface): a lockdown session over its socket, reading
    /// the pair record, starting a session and stopping it again.
    fn prove_trust(&self) -> Result<(), String> {
        self.sink
            .state("activating", "Checking that this PC is trusted");
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|e| e.to_string())?;
        let result = rt.block_on(crate::link::lockdown_probe(&self.serial));
        self.trust_result(result)
    }

    fn trust_result(&self, result: Result<Option<String>, String>) -> Result<(), String> {
        match result {
            Ok(product) => {
                log::info!("usb direct: trust confirmed (lockdown session started and stopped)");
                if let Some(p) = product {
                    self.sink.product(&p);
                }
                Ok(())
            }
            Err(e) => {
                log::warn!("usb direct: lockdown session failed: {e}");
                if e.contains("PasswordProtected") || e.contains("DeviceLocked") {
                    Err("Unlock the device and try again.".into())
                } else if e == super::trust::NOT_TRUSTED {
                    Err(e)
                } else if e.contains("InvalidHostID") || e.contains("Pair") {
                    Err("The device doesn't trust this PC anymore. Run `idevicepair pair`, tap Trust on the device, then try again.".into())
                } else if e.starts_with(crate::link::SERVICE_ERR) {
                    Err(crate::link::service_error(&e))
                } else {
                    Ok(()) // session.py goes on; the device may still stream
                }
            }
        }
    }

    fn deactivate(&mut self) {
        let Some(c) = self.cap.take() else {
            // activate() failed after asking for capture mode (trust check, claim): put a
            // device left in capture mode back, or it stays silent until it is replugged.
            if let Ok(Some(d)) = self.find() {
                if configs(&d).1.is_some() {
                    self.capture_request(&d, false);
                    log::info!("usb direct: capture mode undone after a failed start");
                }
            }
            return;
        };
        c.dev.release(c.iface);
        let _ = c.dev.control(0x40, 0x52, 0, 0, &mut [], 1000);
        if self.mux_cfg.is_some() {
            // usbmuxd shares the device; SET_CONFIGURATION would reset the port and drop it
            // from the daemon. The disable request above brings the device back.
            log::info!("usb direct: capture mode disabled");
        }
    }

    /// Let go of the interface but leave the mode switch to activate().
    fn release_capture(&mut self) {
        if let Some(c) = self.cap.take() {
            c.dev.release(c.iface);
        }
    }

    fn write(&self, data: &[u8]) -> Result<(), String> {
        self.write_timeout(data, 2000)
            .map_err(|e| format!("USB connection lost: {e}"))
    }

    fn write_timeout(&self, data: &[u8], timeout: u32) -> Result<(), i32> {
        let c = self.cap.as_ref().ok_or(-1)?;
        let _g = self.write_lock.lock().unwrap();
        c.dev.write(c.ep_out, data, timeout).map(drop)
    }

    /// One thread only reads USB so a read is always pending (qcast's qt_recv); this one parses
    /// and answers. Parsing on the reading thread made frames arrive in bursts.
    fn start_reader(&self) -> (Receiver<Result<Vec<u8>, i32>>, Arc<AtomicBool>) {
        let c = self.cap.as_ref().unwrap();
        let (dev, ep) = (c.dev.clone(), c.ep_in);
        let (tx, rx) = sync_channel(4096);
        let on = Arc::new(AtomicBool::new(true));
        let (on2, stop) = (on.clone(), self.stop.clone());
        std::thread::Builder::new()
            .name("usbdirect-read".into())
            .spawn(move || {
                let mut buf = vec![0u8; READ_SIZE];
                while on2.load(Relaxed) && !stop.load(Relaxed) {
                    match dev.read(ep, &mut buf, READ_TIMEOUT_MS) {
                        Ok(n) => {
                            if tx.send(Ok(buf[..n].to_vec())).is_err() {
                                return;
                            }
                        }
                        Err(TIMEOUT) => {
                            let _ = tx.try_send(Err(TIMEOUT));
                        }
                        Err(e) => {
                            let _ = tx.send(Err(e));
                            return;
                        }
                    }
                }
            })
            .expect("reader thread");
        (rx, on)
    }

    fn receive(&mut self) -> Result<(), String> {
        self.sink
            .state("waiting", "Unlock the device and keep it unlocked");
        let mut buf: Vec<u8> = Vec::new();
        let mut received = 0usize;
        let mut silent = Instant::now();
        let mut retried = false;
        // Handshake bytes alone are not a picture: an untrusted device answers them and then
        // stays silent (B-57), which used to sit at 0.0 fps forever.
        let (opened, mut seen_frame) = (Instant::now(), false);
        let (mut rx, mut reading) = self.start_reader();
        let (mut stats_at, mut stats_bytes, mut frames) = (Instant::now(), 0usize, 0u32);
        let result = loop {
            if self.stop.load(Relaxed) {
                break Ok(());
            }
            let item = match rx.recv_timeout(Duration::from_millis(500)) {
                Ok(i) => i,
                Err(RecvTimeoutError::Timeout) => Err(TIMEOUT),
                Err(RecvTimeoutError::Disconnected) => Err(-1),
            };
            if received > 0 && stats_at.elapsed() >= Duration::from_secs(5) {
                let secs = stats_at.elapsed().as_secs_f64();
                log::info!(
                    "usb direct: {:.1} fps, {:.1} Mbps, audio skew {:.1} Hz",
                    frames as f64 / secs,
                    (received - stats_bytes) as f64 * 8.0 / secs / 1e6,
                    self.skew.rate()
                );
                (stats_at, stats_bytes, frames) = (Instant::now(), received, 0);
            }
            if !seen_frame && opened.elapsed() > Duration::from_secs(30) {
                break Err(
                    "The device answered but sent no picture. Unlock it and keep it unlocked. If it \
                     still fails, this PC may not be trusted: use Apple mode once, tap Trust on the \
                     device, then switch back to Lemrinux Studio."
                        .into(),
                );
            }
            let chunk = match item {
                Ok(c) => c,
                Err(TIMEOUT) => {
                    if received == 0 && !retried && silent.elapsed() > Duration::from_secs(4) {
                        // A device left in capture mode by an interrupted session stays silent:
                        // switch capture mode off and on once.
                        retried = true;
                        log::info!("usb direct: no data; switching capture mode off and on once");
                        reading.store(false, Relaxed);
                        self.release_capture();
                        if let Err(e) = self.activate() {
                            break Err(e);
                        }
                        self.sink
                            .state("waiting", "Unlock the device and keep it unlocked");
                        self.pinged = false;
                        silent = Instant::now();
                        (rx, reading) = self.start_reader();
                        continue;
                    }
                    if received == 0 && retried && silent.elapsed() > Duration::from_secs(10) {
                        break Err("The device opened screen capture but sent nothing. Restart the iPhone/iPad \
                                   (turn it off and on), unlock it, keep it on the home screen, then press Start \
                                   casting again."
                            .into());
                    }
                    if !self.pinged {
                        // qcast: one active PING on the first read timeout, never repeated.
                        let ok = self.write_timeout(&wire::ping(true), 100).is_ok();
                        self.pinged = true;
                        log::info!(
                            "usb direct: active PING {}",
                            if ok { "sent" } else { "not taken" }
                        );
                    }
                    continue;
                }
                Err(e) => break Err(format!("USB connection lost: {e}")),
            };
            if received == 0 {
                log::info!("usb direct: first {} bytes from the device", chunk.len());
            }
            received += chunk.len();
            buf.extend_from_slice(&chunk);
            let mut start = 0;
            let mut failed = None;
            while buf.len() - start >= 8 {
                let len = wire::u32_at(&buf, start).unwrap() as usize;
                if !(8..=64 << 20).contains(&len) {
                    failed = Some(format!("Corrupt packet length {len} from the device."));
                    break;
                }
                if buf.len() - start < len {
                    break;
                }
                let packet = buf[start + 4..start + len].to_vec();
                start += len;
                match self.handle(&packet) {
                    Ok(true) => {
                        frames += 1;
                        seen_frame = true;
                    }
                    Ok(false) => {}
                    Err(e) => {
                        failed = Some(e);
                        break;
                    }
                }
            }
            buf.drain(..start);
            if let Some(e) = failed {
                break Err(e);
            }
        };
        reading.store(false, Relaxed);
        result
    }

    /// Moves the device's sound to this PC (HPA1) or back to the device (HPA0).
    fn apply_audio_route(&mut self) {
        let on = self.audio_to_pc.load(Relaxed);
        if self.audio_clock.is_none() || on == self.audio_on {
            return;
        }
        let packet = if on {
            wire::hpa1(self.device_audio_clock)
        } else {
            wire::asyn(wire::HPA0, self.device_audio_clock, &[])
        };
        match self.write(&packet) {
            Ok(()) => {
                self.audio_on = on;
                log::info!(
                    "usb direct: sound {}",
                    if on {
                        "to this PC"
                    } else {
                        "back on the device"
                    }
                );
            }
            Err(e) => log::info!("usb direct: could not move the sound: {e}"),
        }
    }

    fn close_stream(&mut self) {
        if self.cap.is_none() {
            return;
        }
        let _ = self.write_timeout(&wire::asyn(wire::HPA0, self.device_audio_clock, &[]), 1000);
        let _ = self.write_timeout(&wire::asyn(wire::HPD0, wire::EMPTY_CF, &[]), 1000);
        if !self.released {
            // Wait up to 1 s for RELS (session.py waits on _released).
            let c = self.cap.as_ref().unwrap();
            let mut b = vec![0u8; READ_SIZE];
            let t = Instant::now();
            while t.elapsed() < Duration::from_secs(1) {
                match c.dev.read(c.ep_in, &mut b, 100) {
                    Ok(n) if b[..n].windows(4).any(|w| w == wire::RELS.to_le_bytes()) => break,
                    Ok(_) | Err(TIMEOUT) => {}
                    Err(_) => break,
                }
            }
        }
        let _ = self.write_timeout(&wire::asyn(wire::HPD0, wire::EMPTY_CF, &[]), 1000);
    }

    /// One packet; `Ok(true)` for a video frame.
    fn handle(&mut self, p: &[u8]) -> Result<bool, String> {
        self.apply_audio_route();
        match wire::u32_at(p, 0) {
            Some(wire::PING) => {
                if !self.pinged {
                    self.write(&wire::ping(false))?;
                    self.pinged = true;
                }
                self.sink
                    .state("handshake", "Device answered, setting up the stream");
                Ok(false)
            }
            Some(wire::SYNC) => self.handle_sync(p).map(|_| false),
            Some(wire::ASYN) => self.handle_asyn(p),
            _ => Ok(false),
        }
    }

    fn handle_sync(&mut self, p: &[u8]) -> Result<(), String> {
        let (Some(sub), Some(corr)) = (wire::u32_at(p, 12), wire::u64_at(p, 16)) else {
            return Ok(());
        };
        let body_u64 = wire::u64_at(p, 24).unwrap_or(0);
        match sub {
            wire::CWPA => {
                self.device_audio_clock = body_u64;
                let clock = HostClock::new(body_u64 + 1000);
                self.skew = SkewMeter::new(); // new host clock: a new timeline
                let (w, h) = self.display;
                self.write(&wire::hpd1(w, h))?;
                self.write(&wire::hpd1(w, h))?;
                self.write(&wire::reply_clock(corr, clock.id))?;
                self.audio_clock = Some(clock);
                // Same handshake either way (known to work); "device only" hands the sound back
                // once the picture runs.
                self.write(&wire::hpa1(body_u64))?;
                self.audio_on = true;
            }
            wire::CVRP => {
                self.need = wire::asyn(wire::NEED, body_u64, &[]);
                self.write(&self.need.clone())?;
                self.write(&wire::reply_clock(corr, body_u64 + 0x1000AF))?;
            }
            wire::CLOK => {
                let clock_ref = wire::u64_at(p, 4).unwrap_or(0) + 0x10000;
                self.clock = Some(HostClock::new(clock_ref));
                self.write(&wire::reply_clock(corr, clock_ref))?;
            }
            wire::TIME => {
                let t = self.clock.as_ref().map(HostClock::now).unwrap_or_default();
                self.write(&wire::reply_time(corr, t))?;
            }
            wire::AFMT => self.write(&wire::reply_dict(corr, &[("Error", wire::Value::U32(0))]))?,
            wire::SKEW => self.write(&wire::reply_skew(corr, self.skew.rate()))?,
            wire::OG | wire::STOP => self.write(&wire::reply_empty(corr))?,
            _ => {}
        }
        Ok(())
    }

    fn handle_asyn(&mut self, p: &[u8]) -> Result<bool, String> {
        match wire::u32_at(p, 12) {
            Some(wire::FEED) => {
                // Ask for the next frame first: the device waits for NEED before sending another.
                if !self.need.is_empty() {
                    self.write(&self.need.clone())?;
                }
                let Some(s) = p.get(16..).and_then(Sample::parse) else {
                    return Ok(false);
                };
                if let Some(f) = s.format.as_ref().filter(|f| !f.config.is_empty()) {
                    self.sink.format(f);
                }
                if s.data.is_empty() {
                    return Ok(false);
                }
                self.sink.video(s.data);
                if !self.streaming {
                    self.streaming = true;
                    self.sink.state("streaming", "");
                }
                Ok(true)
            }
            Some(wire::EAT) => {
                let Some(s) = p.get(16..).and_then(Sample::parse) else {
                    return Ok(false);
                };
                if let Some(c) = &self.audio_clock {
                    self.skew.add(s.pts, c.now());
                }
                let fmt = s.format.as_ref().filter(|f| f.sound);
                if fmt.is_none_or(|f| f.channels == 2 && f.bits == 16) {
                    self.sink.audio(&s.data);
                }
                Ok(false)
            }
            Some(wire::RELS) => {
                self.released = true;
                Ok(false)
            }
            _ => Ok(false),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// session.py SkewMeterTests, with a small deterministic jitter instead of random.
    fn feed(m: &mut SkewMeter, seconds: f64, rate: f64, jitter: f64, start: (f64, f64)) {
        let mut t = 0.0;
        let mut k = 0u32;
        while t < seconds {
            k = k.wrapping_mul(1103515245).wrapping_add(12345);
            let j = jitter * ((k >> 16) & 0x7FFF) as f64 / 32768.0;
            let dev = start.0 + t;
            let loc = start.1 + t * rate + 0.02 + j;
            m.add(
                CmTime {
                    value: (dev * 48000.0) as u64,
                    scale: 48000,
                    flags: 0,
                    epoch: 0,
                },
                CmTime::ns((loc * 1e9) as u64),
            );
            t += 0.02;
        }
    }

    fn cfg(value: u8, ifaces: &[(u8, u8, u8, &[u8])]) -> Config {
        Config {
            value,
            interfaces: ifaces
                .iter()
                .map(|&(number, class, subclass, eps)| Iface {
                    number,
                    class,
                    subclass,
                    endpoints: eps
                        .iter()
                        .map(|&address| usb::Endpoint {
                            address,
                            max_packet: if address & 0x80 != 0 { 1024 } else { 512 },
                        })
                        .collect(),
                })
                .collect(),
        }
    }

    #[test]
    fn normal_and_capture_configurations_are_found() {
        // iPhone-like: config 1 normal (mux 0xFF/0xFE + PTP), config 2 capture (0xFF/0x2A).
        let both_modes = vec![
            cfg(1, &[(0, 6, 1, &[0x01, 0x81]), (5, 0xFF, 0xFE, &[0x02, 0x82])]),
            cfg(2, &[(0, 6, 1, &[0x01, 0x81]), (2, 0xFF, 0x2A, &[0x03, 0x83])]),
        ];
        assert_eq!(configs_of(&both_modes), (Some(1), Some(2)));
        let qt = interface(&both_modes, 2, QT_SUBCLASS).unwrap();
        assert_eq!(qt.number, 2);
        assert_eq!(qt.ep_in().unwrap().address, 0x83);
        assert_eq!(qt.ep_in().unwrap().max_packet, 1024);
        assert_eq!(qt.ep_out().unwrap().address, 0x03);
        assert!(interface(&both_modes, 1, QT_SUBCLASS).is_none());
        assert_eq!(interface(&both_modes, 1, MUX_SUBCLASS).unwrap().number, 5);
        assert_eq!(interface(&both_modes, 2, MUX_SUBCLASS).map(|i| i.number), None);

        // A configuration holding both interfaces counts as capture, never as normal.
        let both = vec![cfg(
            3,
            &[
                (0, 0xFF, 0xFE, &[0x02, 0x82]),
                (1, 0xFF, 0x2A, &[0x03, 0x83]),
            ],
        )];
        assert_eq!(configs_of(&both), (None, Some(3)));

        // Normal only: no capture mode to switch into.
        let normal = vec![cfg(1, &[(5, 0xFF, 0xFE, &[0x02, 0x82])])];
        assert_eq!(configs_of(&normal), (Some(1), None));

        // Capture only: the normal configuration (no capture interface) is missing.
        let capture = vec![cfg(2, &[(2, 0xFF, 0x2A, &[0x03, 0x83])])];
        assert_eq!(configs_of(&capture), (None, Some(2)));
        assert!(interface(&capture, 2, QT_SUBCLASS).is_some());

        // Unrelated vendor-specific interfaces and no configurations at all.
        let other = vec![cfg(1, &[(0, 0xFF, 0x01, &[0x01]), (1, 0xFE, 0x01, &[])])];
        assert_eq!(configs_of(&other), (None, None));
        assert_eq!(configs_of(&[]), (None, None));
        assert!(interface(&[], 1, QT_SUBCLASS).is_none());
    }

    #[test]
    fn skew_meter() {
        let mut m = SkewMeter::new();
        assert_eq!(m.rate(), 48000.0);
        feed(&mut m, 30.0, 1.0, 0.03, (0.0, 0.0));
        assert!((m.rate() - 48000.0).abs() < 24.0, "{}", m.rate());

        let mut m = SkewMeter::new();
        feed(&mut m, 60.0, 1.0005, 0.01, (0.0, 0.0));
        assert!((m.rate() - 48024.0).abs() < 6.0, "{}", m.rate());

        let mut m = SkewMeter::new();
        feed(&mut m, 20.0, 1.0, 0.0, (0.0, 0.0));
        feed(&mut m, 20.0, 1.0, 0.0, (3.0, 25.0)); // device audio timeline restarted
        assert!((m.rate() - 48000.0).abs() < 24.0, "{}", m.rate());
    }

    #[test]
    fn describe_configs_lists_interfaces_classes_and_endpoints() {
        assert_eq!(describe_configs(&[]), "none");
        let configs = vec![
            cfg(
                1,
                &[
                    (0, 0x06, 0x01, &[0x01, 0x81]),
                    (5, 0xFF, 0xFE, &[0x02, 0x82]),
                ],
            ),
            cfg(2, &[(2, 0xFF, 0x2A, &[0x03, 0x83])]),
            cfg(3, &[(4, 0xFF, 0x01, &[])]),
        ];
        let text = describe_configs(&configs);
        assert!(text.contains("config 1: if 0 class 0x06/0x01 eps 01,81; if 5 class 0xff/0xfe eps 02,82"), "{text}");
        assert!(text.contains("config 2: if 2 class 0xff/0x2a eps 03,83"), "{text}");
        assert!(text.contains("config 3: if 4 class 0xff/0x01 eps none"), "{text}");
        assert_eq!(text.matches(" | ").count(), 2, "{text}");

        // A configuration without interfaces is named too.
        let bare = vec![Config {
            value: 4,
            interfaces: Vec::new(),
        }];
        assert_eq!(describe_configs(&bare), "config 4: no interfaces");
    }

    #[test]
    fn has_interface_finds_the_subclass_in_the_named_configuration() {
        let iphone = vec![
            cfg(1, &[(5, 0xFF, 0xFE, &[0x02, 0x82])]),
            cfg(2, &[(2, 0xFF, 0x2A, &[0x03, 0x83])]),
        ];
        assert!(has_interface(&iphone, 1, MUX_SUBCLASS));
        assert!(!has_interface(&iphone, 2, MUX_SUBCLASS));
        assert!(has_interface(&iphone, 2, QT_SUBCLASS));
        assert!(!has_interface(&iphone, 1, QT_SUBCLASS));
        assert!(!has_interface(&iphone, 7, MUX_SUBCLASS));
        assert!(!has_interface(&[], 1, MUX_SUBCLASS));

        // The capture configuration holding the mux interface too: the probe can still reach
        // usbmuxd after the switch.
        let both = vec![cfg(
            2,
            &[
                (0, 0xFF, 0xFE, &[0x02, 0x82]),
                (1, 0xFF, 0x2A, &[0x03, 0x83]),
            ],
        )];
        assert!(has_interface(&both, 2, MUX_SUBCLASS));
    }

    #[test]
    fn diag_switches_parse_from_lookup() {
        let none = Diag::from_lookup(|_| None);
        assert_eq!(none, Diag::default());
        assert!(!none.no_config && !none.skip_trust && !none.trust_first && none.settle_ms == 0);

        let lookup = |pairs: &[(&str, &str)]| {
            let map: std::collections::HashMap<String, String> = pairs
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect();
            Diag::from_lookup(|k| map.get(k).cloned())
        };
        let all = lookup(&[
            ("LEMRINUX_USB_NO_CONFIG", "1"),
            ("LEMRINUX_USB_SKIP_TRUST", "true"),
            ("LEMRINUX_USB_TRUST_FIRST", "on"),
            ("LEMRINUX_USB_SETTLE_MS", "1500"),
        ]);
        assert_eq!(
            all,
            Diag {
                no_config: true,
                skip_trust: true,
                trust_first: true,
                settle_ms: 1500,
            }
        );
        // Case and surrounding whitespace do not matter; "yes" works too.
        let yes = lookup(&[
            ("LEMRINUX_USB_NO_CONFIG", " YES "),
            ("LEMRINUX_USB_SKIP_TRUST", "True"),
            ("LEMRINUX_USB_TRUST_FIRST", "0"),
            ("LEMRINUX_USB_SETTLE_MS", " 250 "),
        ]);
        assert!(yes.no_config && yes.skip_trust && !yes.trust_first);
        assert_eq!(yes.settle_ms, 250);
        // Anything else is off; invalid or negative delays mean no delay.
        let off = lookup(&[
            ("LEMRINUX_USB_NO_CONFIG", ""),
            ("LEMRINUX_USB_SKIP_TRUST", "false"),
            ("LEMRINUX_USB_TRUST_FIRST", "2"),
            ("LEMRINUX_USB_SETTLE_MS", "soon"),
        ]);
        assert_eq!(off, Diag::default());
        assert_eq!(lookup(&[("LEMRINUX_USB_SETTLE_MS", "-5")]).settle_ms, 0);
        // The settle delay is capped at one minute.
        assert_eq!(
            lookup(&[("LEMRINUX_USB_SETTLE_MS", "999999999")]).settle_ms,
            60_000
        );
        assert_eq!(lookup(&[("LEMRINUX_USB_SETTLE_MS", "60000")]).settle_ms, 60_000);
    }

    #[test]
    fn diag_from_env_reads_the_switches() {
        const KEYS: [&str; 4] = [
            "LEMRINUX_USB_NO_CONFIG",
            "LEMRINUX_USB_SKIP_TRUST",
            "LEMRINUX_USB_TRUST_FIRST",
            "LEMRINUX_USB_SETTLE_MS",
        ];
        let _lock = crate::test_env::lock();
        let _env = crate::test_env::EnvGuard::save(&KEYS);
        for k in KEYS {
            std::env::remove_var(k);
        }
        assert_eq!(Diag::from_env(), Diag::default());
        std::env::set_var("LEMRINUX_USB_NO_CONFIG", "yes");
        std::env::set_var("LEMRINUX_USB_SKIP_TRUST", "1");
        std::env::set_var("LEMRINUX_USB_SETTLE_MS", "750");
        let d = Diag::from_env();
        assert!(d.no_config && d.skip_trust && !d.trust_first);
        assert_eq!(d.settle_ms, 750);
        std::env::set_var("LEMRINUX_USB_TRUST_FIRST", "on");
        std::env::set_var("LEMRINUX_USB_NO_CONFIG", "off");
        let d = Diag::from_env();
        assert!(!d.no_config && d.skip_trust && d.trust_first);
        assert_eq!(d.settle_ms, 750);
    }
}
