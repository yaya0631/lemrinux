//! Lemrinux (v2.5, generation "Next"): Rust shell (ADR-0001 Stage 1).

#[macro_use]
mod i18n;
mod airplay;
mod android;
mod apple;
mod appwin;
mod backdrop;
mod backend;
mod devprofiles;
mod dots;
mod filedrop;
mod filepick;
mod filewin;
mod flow;
mod input;
mod perf;
mod pinch;
mod prefs;
mod shortcuts;
mod usbdirect;
mod video;

mod aac;
mod drivers;
mod ghost;
mod ocr;
mod tray;
mod updater;
mod usbphones;

use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering::Relaxed};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use slint::winit_030::winit::window::WindowLevel;
use slint::winit_030::WinitWindowAccessor;
use slint::{ComponentHandle, LogicalSize, Model};

/// Linux/X11 window id wrapper used by Ghost mode and native move/resize.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Hwnd(pub isize);

use video::VideoView;
use lemrinux_core::api::Api;
use lemrinux_video::{Fit, PointerEvent};

use input::{Cmd, Input};

slint::include_modules!();

static DEMO_T0: OnceLock<Instant> = OnceLock::new();

/// Minimal file logger in `lemrinux_core::log_dir()`. Each start begins a new
/// file; the previous run is kept as `<name>.prev.log` for bug reports.
struct FileLog(Mutex<std::fs::File>, Instant);

impl log::Log for FileLog {
    fn enabled(&self, m: &log::Metadata) -> bool {
        m.level() <= log::Level::Info
    }
    fn log(&self, r: &log::Record) {
        use std::io::Write;
        if self.enabled(r.metadata()) {
            let t = self.1.elapsed().as_secs_f64();
            let _ = writeln!(
                self.0.lock().unwrap(),
                "{t:>9.3}s [{}] {}: {}",
                r.level(),
                r.target(),
                r.args()
            );
        }
    }
    fn flush(&self) {}
}

/// Local wall-clock time "YYYY-MM-DD HH:MM:SS" (no date crate needed).
/// `date` knows the time zone; the UTC fallback needs no crate.
fn local_time() -> String {
    use std::time::{SystemTime, UNIX_EPOCH};
    if let Ok(out) = std::process::Command::new("date")
        .arg("+%Y-%m-%d %H:%M:%S")
        .output()
    {
        if out.status.success() {
            return String::from_utf8_lossy(&out.stdout).trim().to_string();
        }
    }
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    // Civil date from Unix days (Howard Hinnant's algorithm), UTC.
    let days = secs.div_euclid(86_400);
    let sod = secs.rem_euclid(86_400);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!(
        "{y:04}-{m:02}-{d:02} {:02}:{:02}:{:02}",
        sod / 3600,
        (sod % 3600) / 60,
        sod % 60
    )
}

fn init_log() {
    init_log_named(lemrinux_core::LOG_FILE_NAME);
}

/// App view logs to their own file, so they never truncate the main log.
fn init_log_named(name: &str) {
    use std::io::Write;
    let dir = lemrinux_core::log_dir();
    let _ = std::fs::create_dir_all(&dir);
    let path = dir.join(name);
    let _ = std::fs::rename(&path, path.with_extension("prev.log"));
    if let Ok(mut f) = std::fs::File::create(path) {
        let _ = writeln!(
            f,
            "Lemrinux {} | started {} | {} | pid {}",
            env!("CARGO_PKG_VERSION"),
            local_time(),
            platform_version(),
            std::process::id()
        );
        let l: &'static FileLog = Box::leak(Box::new(FileLog(Mutex::new(f), Instant::now())));
        let _ = log::set_logger(l).map(|()| log::set_max_level(log::LevelFilter::Info));
    }
    // panic = "abort" ends the process without a word: put the reason in the log first.
    std::panic::set_hook(Box::new(|p| {
        let t = std::thread::current();
        log::error!("crash: thread '{}' panicked: {p}", t.name().unwrap_or("?"));
    }));
}

/// Distribution and kernel, e.g. "Linux Mint 22.3 (6.8.0-51-generic)".
fn platform_version() -> String {
    let name = std::fs::read_to_string("/etc/os-release")
        .ok()
        .and_then(|s| {
            s.lines().find_map(|l| {
                l.strip_prefix("PRETTY_NAME=")
                    .map(|v| v.trim_matches('"').to_string())
            })
        })
        .unwrap_or_else(|| "Linux".into());
    let kernel = std::fs::read_to_string("/proc/sys/kernel/osrelease")
        .map(|s| s.trim().to_string())
        .unwrap_or_default();
    if kernel.is_empty() {
        name
    } else {
        format!("{name} ({kernel})")
    }
}

#[derive(Default)]
struct App {
    view: Option<VideoView>,
    streaming: bool,
    device_rotation: u32,
    /// (shown w, shown h, settings open) the window was last fitted to.
    fitted: Option<(u32, u32, bool)>,
    /// Logical window size Lemrinux itself last set while fitting; any other
    /// size while streaming means the user resized the window.
    fit_set: Option<(f32, f32)>,
    /// Picture size the user chose by resizing, relative to the default fit
    /// (0 = never resized). Kept when the picture turns or settings change.
    user_scale: f32,
    /// Picture prefs the window was fitted for (fit, rotation, crop, follow):
    /// only these may resize the window, not volume or other settings.
    fit_prefs: Option<String>,
    meter_at: Option<Instant>,
    /// Apple session went live at; cleared once a frame arrived or after the
    /// "no picture" hint (B-56).
    live_since: Option<Instant>,
    dark: bool,
    /// Last applied X11 backdrop state: (blur, dark, thickness step, round).
    backdrop: Option<(bool, bool, i32, bool)>,
    on_top: Option<bool>,
    dots: Option<dots::Dots>,
    // Stage width (logical) to keep while the settings panel slides.
    hold_stage: Option<f32>,
    /// Settings slide: from, to, start, duration (B-22).
    slide: Option<(f32, f32, Instant, Duration)>,
    /// Device menu slide (v2.6): from, to, start, duration. Like Settings,
    /// the window widens on its right edge and the picture moves over.
    menu_slide: Option<(f32, f32, Instant, Duration)>,
    /// Side panel slide (Screen settings / Files), same shape.
    panel_slide: Option<(f32, f32, Instant, Duration)>,
    /// Device menu rows (v2.6): "a:<android key>" or "i:<apple id>", in
    /// row order, the selected one, and Android phones in a window of
    /// their own.
    rail_keys: Vec<String>,
    rail_sel: Option<String>,
    popped: Vec<String>,
    dots_at: Option<Instant>,
    /// A mode choice was just sent: keep the chooser closed until the
    /// backend's state catches up.
    mode_sent: Option<Instant>,
    /// A choice is waiting for the backend (it may still be starting).
    mode_pending: bool,
    /// Pending connection mode the "restart now" sheet was already shown
    /// for, so it asks once per change (from the chooser, Settings, a
    /// driver change or the API).
    restart_asked: Option<String>,
    /// Result of the last "Check drivers", shown under the service line.
    drivers_text: Option<String>,
    /// Device overlay Lemrinux opened last ("control-center" / "notifications")
    /// and when. Forgotten after a click on the picture or [`PANEL_TTL`]:
    /// the user may have closed it on the device, and a stale "open" made
    /// the next press send the close swipe (swipe up from the bottom), which
    /// left the app instead.
    panel: Option<(&'static str, Instant)>,
    /// v2-style connect card: when Start was pressed (the backend may still
    /// say "idle" for a moment).
    flow_started: Option<Instant>,
    /// USB instance id of the device, for driver changes.
    /// What the open notice sheet is for ("restart", "info", ...).
    sheet: Option<String>,
    /// Full screen: where the window was before (position, size, maximised).
    full_restore: Option<(slint::PhysicalPosition, slint::PhysicalSize, bool)>,
    /// Startup navigation: platform screen, Apple or Android (phase A2).
    flow: Option<flow::Flow>,
    /// The backend's last "needsChoice" (None until it first answered).
    apple_needs: Option<bool>,
    /// Android session (phase A3); `None` when none runs.
    android: Option<Arc<android::Shared>>,
    /// Its source, kept across decoder threads so a parked session comes back as it was.
    android_src: Option<Arc<Mutex<Box<dyn lemrinux_core::source::VideoSource>>>>,
    /// The Android picture is live (the window shows video, fits to it).
    android_live: bool,
    /// Android status last shown in the window.
    android_shown: Option<android::Status>,
    /// USB / Wi-Fi of the device being mirrored.
    android_link: String,
    /// Which list entry was started (-1 = first ready), for Restart.
    android_index: i32,
    /// Height the first sizing chose, and when (see clamp_to_work_area).
    start_h: Option<(f32, Instant)>,
    /// Apple phase seen last (auto unlock fires on the step to streaming).
    apple_phase: String,
    /// When to send the auto-unlock (Apple Driver mode, picture running).
    unlock_at: Option<Instant>,
    /// Whether the backend was asked if a passcode is saved.
    passcode_asked: bool,
    /// Link the user picked for a phone on both USB and Wi-Fi
    /// (Some(true) = Wi-Fi); kept for restarts.
    android_via: Option<bool>,
    /// Settings the running Android session started with (sound target,
    /// picture options); a change restarts it.
    android_key: Option<String>,
    /// A source waiting for the video view to exist.
    android_pending: Option<Box<dyn lemrinux_core::source::VideoSource>>,
    /// Devices the Android workspace shows, in row order.
    android_list: Vec<lemrinux_android::discovery::AndroidDevice>,
    /// App views (v2.5.1): the device whose apps the picker shows, its
    /// apps (cached per device key) and the rows shown after the filter.
    apps_device: Option<lemrinux_android::discovery::AndroidDevice>,
    apps_cache: std::collections::HashMap<String, Vec<lemrinux_android::apps::DeviceApp>>,
    apps_shown: Vec<lemrinux_android::apps::DeviceApp>,
    /// LEMRINUX_ANDROID_FIXTURE: started once when the Android workspace opens.
    fixture_started: bool,
    /// Per-device Android settings (phase A5), loaded on first use.
    android_store: Option<lemrinux_android::profiles::Store>,
    /// Stable key of the device last started: Settings edits go to it.
    android_dev: Option<String>,
    /// Encoder lists read this run, per device key (skips the query on
    /// the next start of the same phone).
    android_encoders: std::collections::HashMap<String, Vec<lemrinux_android::encoders::Encoder>>,
    /// This session's working configuration was saved (lastGood).
    android_good_saved: bool,
}

/// Lemrinux's own full screen (the window covers the monitor). The window is
/// resized to the monitor instead of using winit's full-screen mode so the
/// frameless layout stays under our control.
fn is_full() -> bool {
    APP.with_borrow(|a| a.full_restore.is_some())
}

/// Physical bounds of the monitor the window is on.
/// The first time the window is on screen: 85% of the work area's height
/// and up to 55% of its width (the owner found the old start too small and
/// too narrow), kept inside the work area on small or high-DPI screens.
fn clamp_to_work_area(ui: &AppWindow) {
    let Some((wx, wy, ww, wh)) = work_area(ui) else {
        return;
    };
    let cur = ui.window().size().to_logical(ui.window().scale_factor());
    let h = cur.height.max(wh * 0.85).min(wh * 0.95);
    // Other resizes in the next ticks still read the old height (the size
    // arrives with a later event): they keep at least this one for 2 s.
    APP.with_borrow_mut(|a| a.start_h = Some((h, Instant::now())));
    // Room for the device panel and Settings side by side: 55% of the
    // screen width, at most 1.35 x the height.
    let w = cur.width.max((ww * 0.55).min(h * 1.35)).min(ww * 0.95);
    if (w, h) != (cur.width, cur.height) {
        ui.window().set_size(LogicalSize::new(w, h));
    }
    // Open in the middle of the screen.
    let (x, y) = centered((wx, wy, ww, wh), (w, h));
    ui.window().set_position(slint::LogicalPosition::new(x, y));
}

/// Top-left corner that centres a `w` x `h` window in the work area.
fn centered((wx, wy, ww, wh): (f32, f32, f32, f32), (w, h): (f32, f32)) -> (f32, f32) {
    (
        (wx + (ww - w) / 2.0).max(wx).round(),
        (wy + (wh - h) / 2.0).max(wy).round(),
    )
}

/// CSS `cubic-bezier(0.05, 0.7, 0.1, 1)` (the v2.2.31 settings slide curve)
/// at time `x` in 0..=1.
fn slide_ease(x: f32) -> f32 {
    let (x1, y1, x2, y2) = (0.05f32, 0.7f32, 0.1f32, 1.0f32);
    let bez = |t: f32, a: f32, b: f32| {
        let u = 1.0 - t;
        3.0 * u * u * t * a + 3.0 * u * t * t * b + t * t * t
    };
    // x(t) is monotonic: bisection finds t for x.
    let (mut lo, mut hi) = (0.0f32, 1.0f32);
    for _ in 0..24 {
        let mid = (lo + hi) / 2.0;
        if bez(mid, x1, x2) < x {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    bez((lo + hi) / 2.0, y1, y2)
}

/// The monitor winit reports for this window (X11 RandR).
pub(crate) fn monitor_rect(w: &slint::Window) -> Option<(i32, i32, u32, u32)> {
    w.with_winit_window(|ww| {
        let m = ww.current_monitor()?;
        let p = m.position();
        let s = m.size();
        Some((p.x, p.y, s.width, s.height))
    })
    .flatten()
}

thread_local! {
    static APP: RefCell<App> = RefCell::new(App::default());
    static START: Instant = Instant::now();
}

/// The real X11 window id (Ghost mode's XFixes/EWMH calls need it).
/// `None` on Wayland or before Slint has created its window.
fn hwnd_of(w: &slint::Window) -> Option<Hwnd> {
    use slint::winit_030::winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
    w.with_winit_window(|ww| match ww.window_handle().ok()?.as_raw() {
        RawWindowHandle::Xlib(h) => Some(Hwnd(h.window as isize)),
        RawWindowHandle::Xcb(h) => Some(Hwnd(h.window.get() as isize)),
        _ => None,
    })
    .flatten()
}

/// XFCE has no app-mode flag; follow an explicitly dark GTK theme.
fn system_dark() -> bool {
    std::env::var("GTK_THEME")
        .map(|t| t.to_ascii_lowercase().contains("dark"))
        .unwrap_or(false)
}

fn apply_look(ui: &AppWindow) {
    let p = ui.get_prefs();
    let dark = match p.theme.as_str() {
        "dark" => true,
        "system" => system_dark(),
        _ => false,
    };
    ui.global::<Theme>().set_dark(dark);
    // Slider -> thickness (prefs::glass_level); 100% = no glass. Clarity:
    // 1.0 clear .. 0.25 frosted, same Liquid Glass tokens as the Windows app.
    let (level_on, thick) = prefs::glass_level(p.glass);
    let glass_on = p.glass_on && level_on;
    ui.global::<Theme>()
        .set_glass(if glass_on { 1.0 - 0.75 * thick } else { 0.0 });
    set_lang(&ui.global::<I18n>(), p.lang.as_str());
    let glass_k = thick;
    // Square corners in full screen / maximised (rounded ones show the desktop).
    let full = is_full();
    let round = !full && !ui.window().is_maximized();
    APP.with_borrow_mut(|a| {
        a.dark = dark;
        let glass_q = (glass_k * 20.0).round() as i32; // re-apply in 5% steps
        // Full screen paints a solid background, so no blur there. Thickness
        // below 0.03 is clear glass (no Acrylic / compositor blur, like DWM).
        let blur = glass_on && !full && thick >= 0.03;
        if a.backdrop != Some((blur, dark, glass_q, round)) {
            if let Some(h) = hwnd_of(ui.window()) {
                let mode = if blur {
                    backdrop::Backdrop::Blur
                } else {
                    backdrop::Backdrop::None
                };
                match backdrop::apply(h, mode, round) {
                    Ok(()) => log::info!(
                        "backdrop: {} round={round} dark={dark} thick={thick:.2} (window {:#x})",
                        if blur { "blur on" } else { "blur off" },
                        h.0
                    ),
                    Err(e) => log::warn!("backdrop: {e}"),
                }
                a.backdrop = Some((blur, dark, glass_q, round));
            }
        }
        if a.on_top != Some(p.on_top) {
            let lvl = if p.on_top {
                WindowLevel::AlwaysOnTop
            } else {
                WindowLevel::Normal
            };
            ui.window().with_winit_window(|w| w.set_window_level(lvl));
            a.on_top = Some(p.on_top);
        }
    });
}

/// A native move or resize (`_NET_WM_MOVERESIZE`) hands the pointer to the
/// window manager, which takes the button release, so winit never delivers it
/// to the app (winit issue #2999). Slint would keep its mouse grab on the
/// header or resize TouchArea and route every later press there (dead
/// buttons, no hover). Once the window manager owns the drag, tell Slint the
/// pointer left the window so it drops that grab.
pub(crate) fn drop_grab_after_wm_move(ui: &AppWindow) {
    let weak = ui.as_weak();
    slint::Timer::single_shot(Duration::from_millis(30), move || {
        if let Some(ui) = weak.upgrade() {
            ui.window()
                .dispatch_event(slint::platform::WindowEvent::PointerExited);
        }
    });
}

/// Whether the primary mouse button is physically held down (X11
/// QueryPointer). A slow frame can deliver a header or edge press after the
/// user already released; starting a window-manager move/resize then leaves
/// the WM waiting for a release that already happened, so the next click moves
/// the window instead of clicking the button.
pub(crate) fn primary_button_down() -> bool {
    use x11rb::connection::Connection;
    let Ok((conn, screen)) = x11rb::connect(None) else { return true };
    let Some(root) = conn.setup().roots.get(screen).map(|s| s.root) else { return true };
    if root == 0 {
        return true;
    }
    match x11rb::protocol::xproto::query_pointer(&conn, root)
        .ok()
        .and_then(|c| c.reply().ok())
    {
        // Button1 is bit 8 of the core pointer mask (KeyButMask::BUTTON1).
        Some(r) => u16::from(r.mask) & (1 << 8) != 0,
        None => true,
    }
}

/// Whether a passcode is saved, or saves one (`Some`; an empty string removes it). Off the
/// UI thread.
fn passcode_query(ui: &AppWindow, save: Option<String>) {
    let weak = ui.as_weak();
    std::thread::spawn(move || {
        let set = match &save {
            Some(code) => apple::save_passcode(code),
            None => Some(apple::has_passcode()),
        };
        let _ = slint::invoke_from_event_loop(move || {
            let Some(ui) = weak.upgrade() else { return };
            match set {
                Some(s) => {
                    ui.set_passcode_set(s);
                    if save.is_some() {
                        let msg = if s {
                            i18n::tr("Passcode saved (encrypted on this PC)")
                        } else {
                            i18n::tr("Passcode removed")
                        };
                        show_toast(&ui, msg);
                    }
                }
                None if save.is_some() => show_toast(&ui, i18n::tr("Couldn't save the passcode")),
                None => APP.with_borrow_mut(|a| a.passcode_asked = false),
            }
        });
    });
}

fn push_audio(p: &Prefs, muted: bool) {
    let to_pc = p.audio_out.as_str() != "device";
    android::set_audio(to_pc, p.volume / 100.0, muted);
    apple::set_audio(to_pc, p.volume / 100.0, muted);
    apple::set_unlock_on_lock(p.unlock_on_lock, p.unlock_limit);
}

fn str_of<'a>(v: &'a Value, path: &[&str]) -> Option<&'a str> {
    let mut cur = v;
    for k in path {
        cur = cur.get(*k)?;
    }
    cur.as_str()
}

/// Loads language `code` and points a window's texts at it (each window has
/// its own I18n global). An unknown code falls back to English.
pub fn set_lang(g: &I18n, code: &str) {
    let langs = i18n::languages();
    let code = if langs.iter().any(|(c, _)| c == code) {
        code
    } else {
        "en"
    };
    i18n::set(code);
    let list = |f: fn(&(String, String)) -> &String| {
        let v: Vec<slint::SharedString> = langs.iter().map(|l| f(l).into()).collect();
        slint::ModelRc::new(slint::VecModel::from(v))
    };
    g.set_codes(list(|l| &l.0));
    g.set_names(list(|l| &l.1));
    g.on_lookup(|text, _lang, value| {
        let s = i18n::tr(&text);
        match (s.find('{'), s.find('}')) {
            (Some(a), Some(b)) if !value.is_empty() && a < b => {
                format!("{}{value}{}", &s[..a], &s[b + 1..])
            }
            _ => s,
        }
        .into()
    });
    g.set_index(langs.iter().position(|(c, _)| c == code).unwrap_or(0) as i32);
    g.set_lang(code.into());
}

/// Backend messages are English; the language file translates them.
fn tr_backend(en: &str) -> String {
    match en.strip_prefix("Wi-Fi setup failed: ") {
        Some(reason) => trf!("Wi-Fi setup failed: {reason}", reason = reason),
        None => i18n::tr(en),
    }
}

/// The Apple device list: connected devices first, then devices trusted
/// before that are not connected now. `current` is the one Start uses.
fn apple_rows(ui: &AppWindow, st: &Value, current: &str) -> Vec<AppleDev> {
    let mut rows = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for d in st
        .get("devices")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let Some(id) = str_of(d, &["id"]) else {
            continue;
        };
        if id == "airplay" || !seen.insert(id.to_string()) {
            continue;
        }
        let model = str_of(d, &["name"]).unwrap_or("iPhone/iPad");
        let title = str_of(d, &["deviceName"]).unwrap_or(model);
        let wifi = d.get("wifi").and_then(Value::as_bool).unwrap_or(false);
        let ready = d.get("ready").and_then(Value::as_bool).unwrap_or(false);
        let need = str_of(d, &["need"]).unwrap_or("");
        let how = if wifi { "Wi-Fi" } else { "USB" };
        let status = match need {
            "" if ready => i18n::tr("ready"),
            "" | "trust" => i18n::tr("unlock + Trust"),
            "wifi" => i18n::tr("Wi-Fi not set up"),
            "mode" => i18n::tr("choose a mode"),
            "service" => i18n::tr("needs usbmuxd"),
            _ => i18n::tr("needs attention"),
        };
        let os = str_of(d, &["os"])
            .map(|v| format!(" · iOS {v}"))
            .unwrap_or_default();
        let sub = if title == model {
            format!("{how}{os} · {status}")
        } else {
            format!("{model} · {how}{os} · {status}")
        };
        rows.push(AppleDev {
            id: id.into(),
            title: title.into(),
            sub: sub.into(),
            state: if d.get("live").and_then(Value::as_bool) == Some(true) {
                "live" // a session runs, also off screen
            } else if ready && need.is_empty() {
                "ready"
            } else {
                "need"
            }
            .into(),
            wifi,
            selected: id == current,
        });
    }
    for d in st
        .get("known")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let Some(id) = str_of(d, &["id"]) else {
            continue;
        };
        if !seen.insert(id.to_string()) {
            continue;
        }
        let model = str_of(d, &["name"]).unwrap_or("iPhone/iPad");
        let title = str_of(d, &["deviceName"]).unwrap_or(model);
        let where_ = if ui.get_mode_link().as_str() == "wireless" {
            i18n::tr("not seen on Wi-Fi")
        } else {
            i18n::tr("not connected")
        };
        let sub = if title == model {
            trf!("Saved · {where_}", where_ = where_)
        } else {
            trf!("{model} · saved · {where_}", model = model, where_ = where_)
        };
        rows.push(AppleDev {
            id: id.into(),
            title: title.into(),
            sub: sub.into(),
            state: "offline".into(),
            wifi: false,
            selected: id == str_of(st, &["selected"]).unwrap_or("") && current.is_empty(),
        });
    }
    rows
}

/// Apple Driver mode (apple.rs) and Lemrinux Studio (airplay.rs, usbdirect.rs) run in Rust.
fn cast_start(api: &Api) {
    if !airplay::start() && !usbdirect::start() && !apple::start() {
        api.start_cast();
    }
}

fn cast_stop(api: &Api) {
    if airplay::stop() || usbdirect::stop() {
        return;
    }
    if apple::in_use() {
        apple::engine().stop();
    } else {
        api.stop_cast();
    }
}

fn start_apple_video(v: &mut VideoView) {
    if airplay::running() {
        v.start_source(Box::new(airplay::AirSource));
    } else if usbdirect::running() {
        v.start_source(Box::new(usbdirect::UsbSource));
    } else if apple::in_use() {
        v.start_source(apple::engine().source());
    }
}

/// Ends every session (a link change, a mode restart, quitting).
pub fn cast_stop_all() {
    airplay::stop();
    usbdirect::stop();
    if apple::in_use() {
        apple::engine().stop();
    }
}

/// Backend state -> UI. Runs on the UI thread.
fn on_state(ui: &AppWindow, st: &Value) {
    let phase = str_of(st, &["phase"]).unwrap_or("idle").to_string();
    // The backend starts the picked device when it is connected, otherwise
    // the first ready one; show that one.
    let list = st.get("devices").and_then(Value::as_array);
    let selected = str_of(st, &["selected"]).unwrap_or("");
    let first = list
        .and_then(|l| l.iter().find(|d| str_of(d, &["id"]) == Some(selected)))
        .or_else(|| {
            list.and_then(|l| {
                l.iter()
                    .find(|d| d.get("ready").and_then(Value::as_bool).unwrap_or(false))
            })
        })
        .or_else(|| list.and_then(|l| l.first()));
    let first_id = first.and_then(|d| str_of(d, &["id"])).unwrap_or("");
    let rows = apple_rows(ui, st, first_id);
    ui.set_apple_devices(std::rc::Rc::new(slint::VecModel::from(rows)).into());
    rail_refresh(ui);
    let device = str_of(st, &["device", "name"])
        .or_else(|| first.and_then(|d| str_of(d, &["name"])))
        .unwrap_or("");
    let wifi = first
        .and_then(|d| d.get("wifi"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let backend = str_of(st, &["capture", "backend"])
        .or_else(|| str_of(st, &["connection", "active"]))
        .unwrap_or("");
    let link = match backend {
        "usbdirect" => "Lemrinux Studio".to_string(),
        "apple" | "hybrid" => format!("Apple · {}", if wifi { "Wi-Fi" } else { "USB" }),
        _ if wifi => "Wi-Fi".into(),
        _ if !device.is_empty() => "USB".into(),
        _ => String::new(),
    };
    let message = if phase == "error" {
        tr_backend(str_of(st, &["error"]).unwrap_or(""))
    } else {
        String::new()
    };
    // Auto unlock: Apple Driver mode only (the backend refuses Studio),
    // once the picture runs, if a passcode is saved and the option is on.
    let was = APP.with_borrow_mut(|a| std::mem::replace(&mut a.apple_phase, phase.clone()));
    if phase == "streaming"
        && was != "streaming"
        && matches!(backend, "apple" | "hybrid")
        && ui.get_prefs().auto_unlock
        && ui.get_passcode_set()
    {
        APP.with_borrow_mut(|a| a.unlock_at = Some(Instant::now() + Duration::from_millis(1500)));
    }
    if !APP.with_borrow_mut(|a| std::mem::replace(&mut a.passcode_asked, true)) {
        passcode_query(ui, None);
    }
    ui.set_phase(phase.clone().into());
    ui.set_device(device.into());
    ui.set_link(link.into());
    ui.set_message(message.into());
    let conn = match str_of(st, &["connection", "active"]) {
        Some("apple") => i18n::tr("Apple Driver (Standard)"),
        Some("usbdirect") => "Lemrinux Studio".into(),
        _ => i18n::tr("Not chosen yet"),
    };
    ui.set_connection(conn.into());
    // Connection mode chooser: nothing connects until a mode is chosen.
    let c = st.get("connection");
    let needs = c
        .and_then(|c| c.get("needsChoice"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    APP.with_borrow_mut(|a| a.apple_needs = Some(needs));
    ui.set_apple_detected(!device.is_empty());
    // Only the Apple workspace may show the Apple chooser (flow.rs).
    let on_apple = APP.with_borrow_mut(|a| match a.flow.as_mut() {
        Some(f) => {
            if needs {
                f.backend_needs_choice();
            }
            f.apple_active()
        }
        None => false,
    });
    ui.set_mode_active(str_of(st, &["connection", "active"]).unwrap_or("").into());
    ui.set_mode_link(
        str_of(st, &["connection", "link"])
            .unwrap_or("wired")
            .into(),
    );
    ui.set_mode_remember(
        c.and_then(|c| c.get("remember"))
            .and_then(Value::as_bool)
            .unwrap_or(true)
            || needs,
    );
    let just_sent = APP.with_borrow(|a| {
        a.mode_pending
            || a.mode_sent
                .map(|t| t.elapsed() < Duration::from_secs(3))
                .unwrap_or(false)
    });
    if needs && !just_sent && on_apple && !ui.get_chooser_open() {
        ui.set_chooser_cancelable(false);
        open_chooser(ui);
    }
    // Opened at launch before the backend answered, but a remembered mode
    // is already active: nothing to choose.
    if !needs && !just_sent && ui.get_chooser_open() && !ui.get_chooser_cancelable() {
        ui.set_chooser_open(false);
    }
    let pending = str_of(st, &["connection", "pending"]);
    if pending.is_none() {
        APP.with_borrow_mut(|a| a.restart_asked = None);
    }
    if let Some(p) = pending {
        let name = if p == "apple" {
            "Apple Driver"
        } else {
            "Lemrinux Studio"
        };
        // A new mode only applies after the service restarts: offer it once,
        // not just the note in the connection line.
        let ask = !ui.get_sheet_open()
            && !ui.get_chooser_open()
            && APP.with_borrow(|a| a.restart_asked.as_deref() != Some(p));
        if ask {
            APP.with_borrow_mut(|a| a.restart_asked = Some(p.to_string()));
            open_sheet(
                ui,
                "restart",
                i18n::tr("Restart to switch the mode"),
                trf!("{name} is used after the Lemrinux service restarts. Mirroring that is running stops.", name = name),
                i18n::tr("Restart now"),
                i18n::tr("Later"),
            );
        }
        ui.set_connection(
            format!(
                "{} · {}",
                ui.get_connection(),
                trf!("{name} after an app restart", name = name)
            )
            .into(),
        );
    }
    let service = st.get("service").and_then(Value::as_bool).unwrap_or(true);
    let native_audio = st
        .get("nativeAudio")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let checked = APP.with_borrow(|a| {
        a.drivers_text
            .clone()
            .map(|t| format!("\n{t}"))
            .unwrap_or_default()
    });
    // A failed libusb enumeration (e.g. the udev permission rule is missing) carries the
    // remedy; show it instead of an unexplained empty device list.
    let driver_error = st
        .pointer("/drivers/error")
        .and_then(Value::as_str)
        .unwrap_or("");
    let driver_error = if driver_error.is_empty() {
        String::new()
    } else {
        format!("\n{driver_error}")
    };
    let service_line = if service {
        "usbmuxd: running".to_string()
    } else if lemrinux_apple::link::usbmuxd_installed() {
        // udev starts usbmuxd when an iPhone/iPad is plugged in; no socket while idle is normal.
        "usbmuxd: starts when an iPhone/iPad is plugged in".to_string()
    } else {
        "usbmuxd: not installed (sudo apt install usbmuxd)".to_string()
    };
    ui.set_driver_text(
        format!(
            "{service_line}\n{}: {}{checked}{driver_error}",
            i18n::tr("Native audio"),
            if native_audio {
                i18n::tr("available")
            } else {
                i18n::tr("not available")
            },
        )
        .into(),
    );
    // Connect card (1-2-3-4) like v2. AirPlay / Hybrid wait for the device
    // to pick Lemrinux in Screen Mirroring: no card then (the guide shows).
    let airplay = first
        .map(|d| {
            d.get("airplay").and_then(Value::as_bool).unwrap_or(false)
                || d.get("hybrid").and_then(Value::as_bool).unwrap_or(false)
        })
        .unwrap_or(false);
    let kind = if str_of(st, &["connection", "active"]) == Some("usbdirect") {
        "usbdirect"
    } else {
        "apple"
    };
    ui.set_flow_kind(kind.into());
    // Lemrinux Studio over Wi-Fi: the receiver waits for the device to pick it.
    let receiver = first
        .and_then(|d| d.get("airplay"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let listening = receiver && matches!(phase.as_str(), "connecting" | "activating");
    ui.set_apple_listening(listening);
    // Waiting for AirPlay: Linux does not block the receiver ports by default;
    // firewall_blocked() stays false unless a native check finds a blocker.
    ui.set_firewall_blocked(listening && drivers::firewall_blocked());
    ui.set_device_wifi(
        wifi || str_of(st, &["device", "wifi"]).is_some()
            && st["device"]["wifi"].as_bool().unwrap_or(false),
    );
    // What the device still needs before Start can work ("" = ready).
    let need = first
        .map(|d| match d.get("need").and_then(Value::as_str) {
            Some(n) => n.to_string(),
            None if !d.get("ready").and_then(Value::as_bool).unwrap_or(true) => "trust".into(),
            None => String::new(),
        })
        .unwrap_or_default();
    ui.set_device_need(need.into());
    let fresh = APP.with_borrow(|a| {
        a.flow_started
            .map(|t| t.elapsed() < Duration::from_secs(3))
            .unwrap_or(false)
    });
    let step = ui.get_flow_step();
    match phase.as_str() {
        "connecting" | "activating" if airplay => ui.set_flow_step(-1),
        "connecting" | "activating" => {
            let n = if phase == "connecting" { 1 } else { 2 };
            ui.set_flow_failed(false);
            ui.set_flow_step(step.max(n));
        }
        "streaming" => {
            ui.set_flow_step(-1);
            ui.set_flow_failed(false);
            APP.with_borrow_mut(|a| a.flow_started = None);
        }
        "error" if step >= 0 => ui.set_flow_failed(true),
        _ if step >= 0 && !fresh && !ui.get_flow_failed() => ui.set_flow_step(-1),
        _ => {}
    }
    let rot = st.get("rotation").and_then(Value::as_u64).unwrap_or(0) as u32;
    let live = phase == "streaming";
    // iOS 27 sends H.265 only: without a HEVC decoder the window stays black (B-58).
    let needs_hevc = live
        && str_of(st, &["capture", "codec"]).is_some_and(|c| c.eq_ignore_ascii_case("hevc"))
        && !APP.with_borrow(|a| a.streaming)
        && !hevc_ok();
    if needs_hevc {
        log::warn!("apple: the stream is H.265 but VAAPI hardware decoding is not available");
        open_sheet(
            ui,
            "hevc",
            i18n::tr("H.265 (HEVC) decoder missing"),
            i18n::tr("This iPhone/iPad sends its screen as H.265, and VAAPI hardware decoding is not available on this PC, so the picture stays black. Install or update the VA-API driver for your graphics card (Intel: intel-media-va-driver; AMD: mesa-va-drivers), then press Restart. Or use Lemrinux Studio, which sends H.264."),
            String::new(),
            i18n::tr("Later"),
        );
    }
    APP.with_borrow_mut(|a| {
        a.device_rotation = if [0, 90, 180, 270].contains(&rot) {
            rot
        } else {
            0
        };
        if live != a.streaming {
            a.streaming = live;
            a.fitted = None;
            if let Some(v) = a.view.as_mut() {
                if live {
                    start_apple_video(v);
                } else {
                    v.stop();
                }
            }
            a.live_since = live.then(Instant::now);
            if live {
                log::info!("apple: streaming ({backend}, device {device:?})");
                push_audio(&ui.get_prefs(), ui.get_muted());
            }
        }
    });
}

fn effective_rotation(p: &Prefs, shown: (u32, u32), device_rotation: u32) -> u32 {
    match p.rotation.as_str() {
        "auto" => {
            if shown.0 > shown.1 {
                0
            } else {
                device_rotation
            }
        }
        r => r.parse().unwrap_or(0),
    }
}

/// Logical work area of the monitor the window is on. winit does not report
/// a work area, so the whole monitor is used; panels are handled by the
/// window manager.
fn work_area(ui: &AppWindow) -> Option<(f32, f32, f32, f32)> {
    let sf = ui.window().scale_factor();
    let (x, y, w, h) = monitor_rect(ui.window())?;
    Some((x as f32 / sf, y as f32 / sf, w as f32 / sf, h as f32 / sf))
}

/// Size the window around the picture (portrait or landscape).
/// Gap between the picture and the glass stage edge (logical px).
const PIC_INSET: f32 = 6.0;
/// Narrowest window that still fits the header (logo, name, buttons,
/// window controls).
const MIN_W: f32 = 470.0;
/// How long Lemrinux trusts that an overlay it opened is still open.
const PANEL_TTL: Duration = Duration::from_secs(20);

/// Stage width (logical px) while there is no picture yet: the smallest
/// one; [`idle_stage_w`] widens it on larger screens.
const IDLE_STAGE_W: f32 = 440.0;

/// Idle stage width for this screen: 42% of the work area, 440-820 px
/// (the owner found 440 px next to Settings too narrow on a large screen,
/// and asked for a wider start again with the device menu, 2026-11-09).
fn idle_stage_w(ui: &AppWindow) -> f32 {
    work_area(ui)
        .map(|(_, _, ww, _)| (ww * 0.42).clamp(IDLE_STAGE_W, 820.0))
        .unwrap_or(IDLE_STAGE_W)
}

/// Picture prefs that change the window's fitted size.
fn fit_prefs_key(p: &Prefs) -> String {
    format!(
        "{}|{}|{}|{}|{}|{}|{}",
        p.fit, p.rotation, p.fit_window, p.crop_l, p.crop_t, p.crop_r, p.crop_b
    )
}

/// Default fitted picture size (logical px, without chrome) for `shown`.
fn default_fit(ui: &AppWindow, shown: (u32, u32)) -> Option<(f32, f32)> {
    let (_, _, ww, wh) = work_area(ui)?;
    let chrome_w = ui.get_chrome_w() + 2.0 * PIC_INSET;
    let chrome_h = ui.get_chrome_h() + 2.0 * PIC_INSET;
    let aspect = shown.0 as f32 / shown.1.max(1) as f32;
    // The window takes up to 85% of the screen's height (was 62%: too small).
    let max_h = wh * 0.85 - chrome_h;
    let max_w = ww * 0.6 - chrome_w;
    let (mut sw, mut sh) = (max_h * aspect, max_h);
    if sw > max_w {
        sw = max_w;
        sh = sw / aspect;
    }
    Some((sw.max(1.0), sh.max(1.0)))
}

/// Fit the window to the picture. `scale` > 0: the size the user chose by
/// resizing, relative to the default fit (kept within the screen).
fn fit_window(ui: &AppWindow, shown: (u32, u32), scale: f32) -> Option<(f32, f32)> {
    let (wx, wy, ww, wh) = work_area(ui)?;
    let chrome_w = ui.get_chrome_w() + 2.0 * PIC_INSET;
    let chrome_h = ui.get_chrome_h() + 2.0 * PIC_INSET;
    let (mut sw, mut sh) = default_fit(ui, shown)?;
    if scale > 0.0 {
        let k = scale
            .min((ww - chrome_w) / sw)
            .min((wh - chrome_h) / sh)
            .max(0.2);
        sw *= k;
        sh *= k;
    }
    let size = LogicalSize::new((sw + chrome_w).max(MIN_W), (sh + chrome_h).max(440.0));
    ui.window().set_size(size);
    keep_on_screen(ui, (wx, wy, ww, wh), size);
    Some((size.width, size.height))
}

/// Show the connection mode chooser, widening the window so the sheet fits.
fn open_chooser(ui: &AppWindow) {
    ui.set_chooser_open(true);
    widen_for_sheet(ui);
}

/// Widens the window so a full-window sheet (mode chooser, platform screen) fits.
fn widen_for_sheet(ui: &AppWindow) {
    let Some((wx, wy, ww, wh)) = work_area(ui) else {
        return;
    };
    let cur = ui.window().size().to_logical(ui.window().scale_factor());
    // A slide still running (Home from a mirror with a panel open) would end on
    // the narrow mirror stage: let it end on the idle stage instead.
    let idle = idle_stage_w(ui);
    APP.with_borrow_mut(|a| {
        if let Some(s) = a.hold_stage.as_mut() {
            *s = s.max(idle);
        }
    });
    // Never narrower than the idle stage plus the open settings panel (the
    // window may not have taken that size yet when this runs at launch).
    let want = if ui.get_settings_open() || ui.get_menu_open() {
        idle_stage_w(ui) + 16.0 + 368.0 * ui.get_sp() + 216.0 * ui.get_mp()
    } else {
        600.0
    };
    let w = cur.width.max(want.max(600.0).min(ww - 16.0));
    let start = APP
        .with_borrow(|a| a.start_h)
        .filter(|(_, at)| at.elapsed() < Duration::from_secs(2))
        .map_or(0.0, |(h, _)| h);
    let h = cur.height.max(start).max(820.0f32.min(wh - 16.0));
    if (w, h) != (cur.width, cur.height) {
        let size = LogicalSize::new(w, h);
        ui.window().set_size(size);
        keep_on_screen(ui, (wx, wy, ww, wh), size);
    }
}

/// The data folder (settings.json, devices.json): a source checkout uses
/// `<repo>/data` (or `LEMRINUX_DATA_DIR`), a portable folder its own folder,
/// an installed build `$XDG_DATA_HOME/Lemrinux-Next`.
pub fn backend_data_dir() -> Option<std::path::PathBuf> {
    // Source checkout: LEMRINUX_SOURCE names it.
    let source = std::env::var_os("LEMRINUX_SOURCE")
        .filter(|s| !s.is_empty())
        .map(std::path::PathBuf::from);
    let data = std::env::var_os("LEMRINUX_DATA_DIR")
        .filter(|s| !s.is_empty())
        .map(std::path::PathBuf::from);
    if let Ok(exe) = std::env::current_exe() {
        let dirs = source
            .into_iter()
            .chain(exe.ancestors().skip(1).map(|d| d.to_path_buf()));
        for dir in dirs {
            if dir.join("apps").join("desktop").join("Cargo.toml").exists() {
                return Some(data.unwrap_or_else(|| dir.join("data")));
            }
            if dir.join("portable.txt").exists() {
                return Some(dir);
            }
        }
    }
    lemrinux_core::local_data_dir()
}

/// True when the backend's settings.json remembers a connection mode.
fn mode_remembered() -> bool {
    backend_data_dir()
        .and_then(|d| std::fs::read(d.join("settings.json")).ok())
        .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
        .is_some_and(|v| {
            v.get("rememberConnectionMode")
                .and_then(Value::as_bool)
                .unwrap_or(false)
                && matches!(
                    v.get("connectionMode").and_then(Value::as_str),
                    Some("apple" | "usbdirect")
                )
        })
}

thread_local! {
    /// The prefs the last Settings change started from (see on_prefs_changed).
    static LAST_PREFS: std::cell::RefCell<Option<Prefs>> = const { std::cell::RefCell::new(None) };
}

/// Sets the window's prefs from code (not from Settings), so the next Settings change is
/// compared with these values, not older ones.
fn set_prefs(ui: &AppWindow, p: Prefs) {
    LAST_PREFS.with_borrow_mut(|l| *l = Some(p.clone()));
    ui.set_prefs(p);
}
/// Short message above the dock for 3.5 s.
fn show_toast(ui: &AppWindow, text: String) {
    // Only the newest toast's timer clears it (an older one would cut a new toast short).
    thread_local!(static GEN: std::cell::Cell<u64> = const { std::cell::Cell::new(0) });
    let gen = GEN.with(|g| {
        g.set(g.get() + 1);
        g.get()
    });
    ui.set_toast("".into());
    ui.set_toast(text.into());
    let w = ui.as_weak();
    slint::Timer::single_shot(Duration::from_millis(3500), move || {
        if GEN.with(|g| g.get()) != gen {
            return;
        }
        if let Some(ui) = w.upgrade() {
            ui.set_toast("".into());
        }
    });
}

/// "Check drivers" result, one line per device.
fn drivers_summary(d: &Value) -> String {
    let mut lines = Vec::new();
    for dev in d
        .get("devices")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let fam = dev
            .get("family")
            .and_then(Value::as_str)
            .unwrap_or("iPhone");
        let serial = dev.get("serial").and_then(Value::as_str).unwrap_or("");
        lines.push(format!("{fam}: {} ({serial})", i18n::tr("USB ready (libusb-1.0)")));
    }
    if lines.is_empty() {
        lines.push(i18n::tr("No iPhone/iPad on USB"));
    }
    lines.join("\n")
}

fn open_sheet(ui: &AppWindow, kind: &str, title: String, body: String, ok: String, cancel: String) {
    APP.with_borrow_mut(|a| a.sheet = Some(kind.into()));
    ui.set_sheet_title(title.into());
    ui.set_sheet_body(body.into());
    ui.set_sheet_ok(ok.into());
    ui.set_sheet_cancel(cancel.into());
    ui.set_sheet_open(true);
}

/// Move the window back inside the work area if a resize pushed it out.
fn keep_on_screen(ui: &AppWindow, (wx, wy, ww, wh): (f32, f32, f32, f32), size: LogicalSize) {
    let sf = ui.window().scale_factor();
    let pos = ui.window().position().to_logical(sf);
    let (w, h) = (size.width, size.height); // frameless: client = window
    let x = pos.x.min(wx + ww - w).max(wx);
    let y = pos.y.min(wy + wh - h).max(wy);
    if (x - pos.x).abs() > 0.5 || (y - pos.y).abs() > 0.5 {
        ui.window().set_position(slint::LogicalPosition::new(x, y));
    }
}

/// The bundled `LemrinuxIcons.ttf` is Material Design Icons (Apache-2.0) with
/// its character map remapped onto the PUA code points the UI uses, so every
/// icon renders. Registered with Slint at startup by [`register_icon_font`].
fn icon_font() -> &'static str {
    "Lemrinux Icons"
}

/// Registers the bundled remapped Material Design Icons font with Slint's
/// shared font collection. Call after the backend is selected and before any
/// window/component is created.
fn register_icon_font() {
    use slint::fontique_011::{fontique, shared_collection};
    static FONT: &[u8] = include_bytes!("../assets/fonts/LemrinuxIcons.ttf");
    let blob = fontique::Blob::new(std::sync::Arc::new(FONT.to_vec()));
    let mut collection = shared_collection();
    let families = collection.register_fonts(blob, None);
    if families.is_empty() {
        log::warn!("icon font: LemrinuxIcons.ttf did not register");
    } else {
        let names: Vec<String> = families
            .iter()
            .filter_map(|(id, _)| collection.family_name(*id).map(str::to_owned))
            .collect();
        log::info!("icon font: registered {names:?}");
    }
}

/// Mirrors the startup navigation into the window.
fn apply_flow(ui: &AppWindow, f: &flow::Flow) {
    ui.set_screen(f.screen.as_str().into());
    ANDROID_POLL.store(
        match f.screen {
            // 2 on Home too: the device menu shows phone names there.
            flow::Screen::Platform => 2,
            flow::Screen::Android => 2,
            flow::Screen::Apple => 2,
        },
        Relaxed,
    );
    if f.apple_chooser {
        ui.set_chooser_cancelable(false);
        open_chooser(ui);
    } else if f.screen != flow::Screen::Apple {
        ui.set_chooser_open(false);
    }
    if f.screen == flow::Screen::Platform {
        widen_for_sheet(ui);
    }
    // The menu highlight follows the page on screen.
    rail_refresh(ui);
}

/// What the Android poll does: 0 = nothing (Apple workspace), 1 = count
/// devices without names, 2 = list them with names (Home and both workspaces).
static ANDROID_POLL: AtomicU8 = AtomicU8::new(0);
/// Set after adb was installed: the poll tries to start the ADB server again.
static ADB_RETRY: AtomicBool = AtomicBool::new(false);
/// An adb download runs (one at a time).
static ADB_INSTALLING: AtomicBool = AtomicBool::new(false);
/// Lemrinux started the running ADB server: it stops it again on exit.
static ADB_STARTED: AtomicBool = AtomicBool::new(false);

/// On exit: stop the ADB server only when Lemrinux started it, so a server
/// another tool (Android Studio, scrcpy) started keeps running.
fn stop_own_adb_server() {
    if ADB_STARTED.swap(false, Relaxed) {
        let client = lemrinux_android::adb::AdbClient {
            timeout: Duration::from_millis(500),
            ..lemrinux_android::adb::AdbClient::default()
        };
        if let Err(e) = client.kill_server() {
            log::info!("android: stop the ADB server: {e}");
        }
    }
}

enum AdbView {
    /// No ADB server, and no `adb` program to start one with.
    NoAdb,
    /// No ADB server yet; Lemrinux is starting it.
    Starting,
    /// No ADB server; starting it failed.
    NotRunning,
    /// Port 5037 answers, but not as an ADB server.
    Foreign,
    /// An ADB server runs; `other` = a different version than Lemrinux's.
    Running { version: u32, other: bool },
}

/// Polls the ADB server while the platform screen or the Android workspace
/// shows. When none runs, it starts one with the `adb` it finds (once; it
/// never kills or replaces a running server, only its own one on exit). Properties are read once per
/// transport and cached.
fn start_android_poll(ui: &AppWindow) {
    use lemrinux_android::adb::{check_server, AdbClient, ServerStatus, BUNDLED_SERVER_VERSION};
    use lemrinux_android::{devices, discovery};
    let weak = ui.as_weak();
    std::thread::spawn(move || {
        let client = AdbClient {
            timeout: Duration::from_millis(500),
            ..AdbClient::default()
        };
        let mut cache: std::collections::HashMap<
            (String, Option<u64>),
            lemrinux_android::props::Props,
        > = Default::default();
        let mut tried_start = false;
        loop {
            let mode = ANDROID_POLL.load(Relaxed);
            if ADB_RETRY.swap(false, Relaxed) {
                tried_start = false;
            }
            if mode == 0 {
                std::thread::sleep(Duration::from_millis(500));
                continue;
            }
            let (view, list) = match check_server(&client, BUNDLED_SERVER_VERSION) {
                ServerStatus::NotRunning if !tried_start => {
                    tried_start = true;
                    match android::find_adb() {
                        None => (AdbView::NoAdb, Vec::new()),
                        Some(adb) => {
                            log::info!("android: starting the ADB server with {}", adb.display());
                            let port = client.addr.port();
                            let w = weak.clone();
                            let _ = slint::invoke_from_event_loop(move || {
                                if let Some(ui) = w.upgrade() {
                                    show_android(&ui, &AdbView::Starting, &[], false);
                                }
                            });
                            match lemrinux_android::adb::start_server(&adb, port) {
                                Ok(s) if s.success() => {
                                    ADB_STARTED.store(true, Relaxed);
                                    // Next round lists the devices.
                                    continue;
                                }
                                Ok(s) => {
                                    log::warn!("android: adb start-server exited with {s}");
                                    (AdbView::NotRunning, Vec::new())
                                }
                                Err(e) => {
                                    log::warn!("android: adb start-server: {e}");
                                    (AdbView::NotRunning, Vec::new())
                                }
                            }
                        }
                    }
                }
                ServerStatus::NotRunning => (
                    if android::find_adb().is_some() {
                        AdbView::NotRunning
                    } else {
                        AdbView::NoAdb
                    },
                    Vec::new(),
                ),
                ServerStatus::Foreign(_) => (AdbView::Foreign, Vec::new()),
                s => {
                    // Running again: if another tool stops it later, start it once more.
                    tried_start = false;
                    let (version, other) = match s {
                        ServerStatus::Mismatch { found, .. } => (found, true),
                        ServerStatus::Compatible(v) => (v, false),
                        _ => (0, true),
                    };
                    let entries = client
                        .devices_l()
                        .map(|t| devices::parse_list(&t))
                        .unwrap_or_default();
                    cache.retain(|k, _| {
                        entries
                            .iter()
                            .any(|e| (e.serial.clone(), e.transport_id) == *k)
                    });
                    let list = discovery::build(entries, |d| {
                        if mode < 2 {
                            return None;
                        }
                        let key = (d.serial.clone(), d.transport_id);
                        if let Some(p) = cache.get(&key) {
                            return Some(p.clone());
                        }
                        let target = match d.transport_id {
                            Some(id) => lemrinux_android::adb::Target::TransportId(id),
                            None => lemrinux_android::adb::Target::Serial(&d.serial),
                        };
                        let p = client.getprop(&target).ok()?;
                        cache.insert(key, p.clone());
                        Some(p)
                    });
                    (AdbView::Running { version, other }, list)
                }
            };
            // B-15: nothing in ADB, but the USB bus sees a phone (MTP/PTP).
            let phone_seen = list.is_empty()
                && matches!(view, AdbView::Running { .. })
                && usbphones::phone_without_adb();
            let w = weak.clone();
            if slint::invoke_from_event_loop(move || {
                if let Some(ui) = w.upgrade() {
                    show_android(&ui, &view, &list, phone_seen);
                }
            })
            .is_err()
            {
                return;
            }
            std::thread::sleep(Duration::from_secs(2));
        }
    });
}

fn show_android(
    ui: &AppWindow,
    view: &AdbView,
    list: &[lemrinux_android::discovery::AndroidDevice],
    phone_seen: bool,
) {
    use lemrinux_android::devices::Connection;
    use lemrinux_android::discovery::Readiness;
    ui.set_android_count(list.len() as i32);
    ui.set_adb_missing(matches!(view, AdbView::NoAdb) || ADB_INSTALLING.load(Relaxed));
    let status = match view {
        AdbView::NoAdb => i18n::tr("adb is not installed yet."),
        AdbView::Starting => i18n::tr("Starting ADB…"),
        AdbView::NotRunning => {
            i18n::tr("ADB did not start. Close other apps that use ADB, then try again.")
        }
        AdbView::Foreign => {
            i18n::tr("ADB port 5037 is used by another program. Lemrinux does not change it.")
        }
        AdbView::Running { version, other } => {
            let base = if list.is_empty() && phone_seen {
                i18n::tr("This PC sees a phone on USB, but ADB does not yet. Turn on USB debugging (steps below), then unplug and plug the cable in again.")
            } else if list.is_empty() {
                i18n::tr("No Android device yet. Follow the steps below.")
            } else {
                format!("{} {}", list.len(), i18n::tr("device(s) seen through ADB."))
            };
            if *other {
                format!(
                    "{base} {}",
                    trf!("Another app's ADB server (version {version}) is running; Lemrinux does not stop it.", version = version)
                )
            } else {
                base
            }
        }
    };
    ui.set_android_status(status.into());
    let rows: Vec<AndroidRow> = list
        .iter()
        .map(|d| {
            let link = match d.primary.connection {
                Connection::Usb => "USB".to_string(),
                Connection::WifiTcp { .. } | Connection::WifiTls { .. } => "Wi-Fi".to_string(),
                Connection::Emulator => i18n::tr("Emulator"),
                Connection::Unknown => "?".to_string(),
            };
            let state = match &d.readiness {
                Readiness::Ready => i18n::tr("Ready"),
                Readiness::NeedsAuthorization => i18n::tr("Tap Allow on the phone"),
                Readiness::Offline => i18n::tr("Offline, reconnect the cable"),
                Readiness::NoPermission => i18n::tr("No USB permission or driver"),
                Readiness::NotAndroidSystem => i18n::tr("Recovery or bootloader mode"),
                Readiness::TooOld { sdk } => {
                    trf!("Android too old (API {sdk}, needs 21+)", sdk = sdk)
                }
                Readiness::Unknown => i18n::tr("Reading device info…"),
            };
            let both_links = d.transports.iter().any(|t| t.connection == Connection::Usb)
                && d.transports.iter().any(|t| t.connection.is_wireless());
            let mut sub = vec![if both_links {
                "USB + Wi-Fi".to_string()
            } else {
                link
            }];
            if let Some(r) = &d.android_release {
                sub.push(format!("Android {r}"));
            }
            sub.push(state);
            let on_wifi = d.transports.iter().any(|t| {
                matches!(
                    t.connection,
                    Connection::WifiTcp { .. } | Connection::WifiTls { .. }
                )
            });
            let on_usb = d.transports.iter().any(|t| t.connection == Connection::Usb);
            AndroidRow {
                selected: false,
                title: d.name.display.clone().into(),
                sub: sub.join(" · ").into(),
                ok: d.readiness == Readiness::Ready,
                both: d.readiness == Readiness::Ready && on_usb && on_wifi,
                wifi: d.readiness == Readiness::Ready
                    && d.primary.connection == Connection::Usb
                    && !on_wifi,
            }
        })
        .collect();
    ui.set_android_devices(std::rc::Rc::new(slint::VecModel::from(rows)).into());
    APP.with_borrow_mut(|a| a.android_list = list.to_vec());
    rail_refresh(ui);
    android_mark_picked(ui);
    // Test hook: show the QR pairing card (no phone needed to see it).
    static QR_TEST: AtomicBool = AtomicBool::new(false);
    if std::env::var_os("LEMRINUX_QR_TEST").is_some() && !QR_TEST.swap(true, Relaxed) {
        android_wifi_qr(ui);
    }
    // Test hook: play a recorded scrcpy stream as soon as the workspace shows.
    let fixture = std::env::var_os("LEMRINUX_ANDROID_FIXTURE").is_some();
    if fixture && !APP.with_borrow(|a| a.fixture_started) {
        APP.with_borrow_mut(|a| a.fixture_started = true);
        android_start(ui, -1);
        // Test hook: a toast over the playing picture (the picture must not hide it).
        if let Some(t) = std::env::var_os("LEMRINUX_TOAST_TEST") {
            let (w, t) = (ui.as_weak(), t.to_string_lossy().into_owned());
            slint::Timer::single_shot(Duration::from_secs(4), move || {
                if let Some(ui) = w.upgrade() {
                    show_toast(&ui, t);
                }
            });
        }
    }
}

/// The bundled scrcpy server, read once.
/// Whether the PC can decode H.265 (checked once, cached).
///
/// FFmpeg's software H.265 decoder is too slow for smooth mirroring, so H.265
/// counts as available only with VAAPI hardware decoding; `decoder_available`
/// probes the VAAPI driver for that.
fn hevc_ok() -> bool {
    static OK: OnceLock<bool> = OnceLock::new();
    // On its own thread: the VAAPI probe opens the GPU driver and can take a
    // moment, so it must not delay the UI.
    *OK.get_or_init(|| {
        std::thread::spawn(|| lemrinux_video::decoder_available(&lemrinux_core::api::Codec::Hevc))
            .join()
            .unwrap_or(false)
    })
}

/// scrcpy server options from Settings › Android video and Settings › Audio.
/// H.265 falls back to H.264 when the PC has no HEVC decoder.
/// The codec and encoder come from the Smart Encoder plan (`android.rs`).
fn android_options(
    p: &Prefs,
    audio_supported: bool,
    sdk: Option<u32>,
) -> lemrinux_android::mirror::VideoOptions {
    let num = |s: &str, d: u32| s.parse::<u32>().unwrap_or(d);
    lemrinux_android::mirror::VideoOptions {
        max_size: num(&p.android_max_size, 1920),
        bit_rate: num(&p.android_bitrate, 8).saturating_mul(1_000_000),
        max_fps: num(&p.android_fps, 60),
        codec: "h264",
        encoder: None,
        audio: audio_supported && p.audio_out.as_str() != "device",
        // Both: the phone keeps its sound (Android 13+); older phones go
        // silent while the PC plays it.
        audio_dup: p.audio_out.as_str() == "both" && sdk.is_some_and(|s| s >= 33),
        control: true,
        new_display: None,
    }
}

/// What the user chose for codec and encoder.
fn android_pref(p: &Prefs) -> lemrinux_android::encoders::Preference {
    lemrinux_android::encoders::Preference {
        codec: p.android_codec.to_string(),
        encoder: p.android_encoder.to_string(),
    }
}

fn android_decoders() -> lemrinux_android::encoders::Decoders {
    lemrinux_android::encoders::Decoders {
        h265: hevc_ok(),
        av1: false,
    }
}

/// Runs `f` on the per-device store (loaded on first use) and saves it.
fn with_store<R>(f: impl FnOnce(&mut lemrinux_android::profiles::Store) -> R) -> R {
    APP.with_borrow_mut(|a| {
        let s = a.android_store.get_or_insert_with(devprofiles::load);
        let r = f(s);
        devprofiles::save(s);
        r
    })
}

/// Loads a device's own settings into Settings before it starts. A phone
/// seen for the first time takes the current Settings as its own.
fn android_select_device(ui: &AppWindow, d: &lemrinux_android::discovery::AndroidDevice) {
    use lemrinux_android::devices::Connection;
    let key = d.id.key.clone();
    let mut p = ui.get_prefs();
    let known = with_store(|s| {
        let known = s.get(&key).is_some();
        let e = s.entry(&key);
        e.name = d.name.display.clone();
        e.manufacturer = d.manufacturer.clone().unwrap_or_default();
        e.model = d.model.clone().unwrap_or_default();
        e.android = d.android_release.clone().unwrap_or_default();
        e.connection = match d.primary.connection {
            Connection::WifiTcp { .. } | Connection::WifiTls { .. } => "wifi",
            _ => "usb",
        }
        .into();
        if known {
            devprofiles::apply(&mut p, e);
        } else {
            e.set_picture(devprofiles::picture_of(&p));
        }
        known
    });
    if known {
        prefs::save(&p);
        set_prefs(ui, p);
    }
    APP.with_borrow_mut(|a| a.android_dev = Some(key));
    refresh_encoder_ui(ui);
}

/// Settings changed: store them for the selected device.
fn android_store_prefs(p: &Prefs) {
    let Some(key) = APP.with_borrow(|a| a.android_dev.clone()) else {
        return;
    };
    with_store(|s| {
        let e = s.entry(&key);
        e.set_picture(devprofiles::picture_of(p));
    });
}

/// Short button label for an encoder: the vendor part of its name and how
/// it runs, e.g. `qti hw`, `android sw`.
fn encoder_label(e: &lemrinux_android::encoders::Encoder) -> String {
    let parts: Vec<&str> = e.name.split('.').collect();
    let vendor = match parts.as_slice() {
        ["c2" | "OMX", v, ..] => v,
        [v, ..] => v,
        [] => "?",
    };
    let vendor: String = vendor.chars().take(10).collect();
    let accel = e.accel.as_str();
    if accel.is_empty() {
        vendor
    } else {
        format!("{vendor} {accel}")
    }
}

/// Fills the encoder choices and the detection summary in Settings.
fn refresh_encoder_ui(ui: &AppWindow) {
    use lemrinux_android::encoders::{usable_codecs, video_encoders, Accel};
    let list = APP.with_borrow(|a| {
        a.android_dev
            .as_ref()
            .and_then(|k| a.android_encoders.get(k).cloned())
    });
    let g = ui.global::<AndroidEnc>();
    let Some(list) = list else {
        g.set_options(slint::ModelRc::new(slint::VecModel::from(vec!["".into()])));
        g.set_labels(slint::ModelRc::new(slint::VecModel::from(vec![
            slint::SharedString::from("Auto"),
        ])));
        g.set_codecs(slint::ModelRc::new(slint::VecModel::from(Vec::<
            slint::SharedString,
        >::new())));
        g.set_detected(slint::SharedString::new());
        return;
    };
    let p = ui.get_prefs();
    let codec = match p.android_codec.as_str() {
        "h265" => "h265",
        _ => "h264",
    };
    let encs = video_encoders(&list, codec);
    let mut options: Vec<slint::SharedString> = vec!["".into()];
    let mut labels: Vec<slint::SharedString> = vec!["Auto".into()];
    // Seg shows at most six options.
    for e in encs.iter().take(5) {
        options.push(e.name.as_str().into());
        labels.push(encoder_label(e).into());
    }
    g.set_options(slint::ModelRc::new(slint::VecModel::from(options)));
    g.set_labels(slint::ModelRc::new(slint::VecModel::from(labels)));
    let codecs: Vec<slint::SharedString> = usable_codecs(&list, android_decoders())
        .into_iter()
        .map(Into::into)
        .collect();
    g.set_codecs(slint::ModelRc::new(slint::VecModel::from(codecs)));
    // "H.264: 2 (1 hw) · H.265: 1 (1 hw) · AV1: 1 (no PC decoder)"
    let mut parts = Vec::new();
    for (c, name) in [("h264", "H.264"), ("h265", "H.265"), ("av1", "AV1")] {
        let v = video_encoders(&list, c);
        if v.is_empty() {
            continue;
        }
        let hw = v.iter().filter(|e| e.accel == Accel::Hardware).count();
        let mut s = format!("{name}: {} ({hw} hw)", v.len());
        if c == "av1" || (c == "h265" && !hevc_ok()) {
            s.push_str(&i18n::tr(", no PC decoder"));
        }
        parts.push(s);
    }
    g.set_detected(parts.join(" · ").into());
}

/// Alt+C: reads the text on the picture with Tesseract OCR and puts it on
/// the PC clipboard. Lines from earlier captures are stitched (Alt+R clears).
fn copy_screen_text(ui: &AppWindow) {
    static BUSY: AtomicBool = AtomicBool::new(false);
    let live = APP.with_borrow(|a| a.streaming || a.android_live);
    if !live {
        show_toast(ui, i18n::tr("Start mirroring first."));
        return;
    }
    if BUSY.swap(true, Relaxed) {
        return;
    }
    let shot = APP.with_borrow(|a| a.view.as_ref()?.snapshot(Duration::from_millis(400)));
    let Some(shot) = shot else {
        BUSY.store(false, Relaxed);
        show_toast(ui, i18n::tr("No picture to read yet."));
        return;
    };
    show_toast(ui, i18n::tr("Reading the text on the screen…"));
    let weak = ui.as_weak();
    std::thread::spawn(move || {
        let r = Some(
            match ocr::add_capture(shot.width, shot.height, &shot.bgra) {
                Ok((text, added, total)) => {
                    json!({ "ok": true, "text": text, "added": added, "total": total })
                }
                Err(e) => {
                    log::warn!("ocr: {e}");
                    json!({ "ok": false })
                }
            },
        );
        let _ = slint::invoke_from_event_loop(move || {
            BUSY.store(false, Relaxed);
            let Some(ui) = weak.upgrade() else { return };
            let ok = r
                .as_ref()
                .and_then(|v| v.get("ok"))
                .and_then(Value::as_bool)
                == Some(true);
            let text = r
                .as_ref()
                .and_then(|v| v.get("text"))
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            let num = |k: &str| {
                r.as_ref()
                    .and_then(|v| v.get(k))
                    .and_then(Value::as_u64)
                    .unwrap_or(0)
            };
            let msg = if !ok {
                ocr_failed_text()
            } else if text.is_empty() {
                i18n::tr("No text found on the screen.")
            } else if !set_pc_clipboard_text(&text) {
                clipboard_failed_text()
            } else if num("added") == 0 {
                i18n::tr("Nothing new on this screen; the copied text is unchanged.")
            } else {
                let (n, total) = (num("added"), num("total"));
                trf!(
                    "Copied to the PC: {n} new line(s) ({total} in total). Alt+R starts over.",
                    n = n,
                    total = total
                )
            };
            show_toast(&ui, msg);
        });
    });
}

fn ocr_failed_text() -> String {
    i18n::tr(
        "Text recognition failed (Tesseract). Install tesseract-ocr and tesseract-ocr-eng.",
    )
}

fn clipboard_failed_text() -> String {
    i18n::tr("Text read, but no clipboard tool could copy it. Install xclip.")
}

fn phone_clipboard_failed_text() -> String {
    i18n::tr("Text copied on the phone, but no clipboard tool could copy it. Install xclip.")
}

/// X11 has no always-present clipboard API in the standard library.
/// Use xclip or xsel when installed (Mint ships one of them); false otherwise.
fn set_pc_clipboard_text(text: &str) -> bool {
    use std::io::Write;
    use std::process::{Command, Stdio};
    for (cmd, args) in [
        ("xclip", &["-selection", "clipboard"][..]),
        ("xsel", &["--clipboard", "--input"][..]),
    ] {
        let Ok(mut c) = Command::new(cmd)
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        else {
            continue;
        };
        let written = c
            .stdin
            .as_mut()
            .is_some_and(|s| s.write_all(text.as_bytes()).is_ok());
        drop(c.stdin.take());
        if written && c.wait().is_ok_and(|s| s.success()) {
            return true;
        }
    }
    false
}

/// Clipboard text through xclip or xsel, `None` without text.
fn pc_clipboard_text() -> Option<String> {
    use std::process::Command;
    for (cmd, args) in [
        ("xclip", &["-selection", "clipboard", "-o"][..]),
        ("xsel", &["--clipboard", "--output"][..]),
    ] {
        if let Ok(out) = Command::new(cmd).args(args).output() {
            if out.status.success() {
                let s = String::from_utf8_lossy(&out.stdout).into_owned();
                if !s.is_empty() {
                    return Some(s);
                }
            }
        }
    }
    None
}

/// The settings a running Android session depends on.
fn android_key(p: &Prefs) -> String {
    format!(
        "{}|{}|{}|{}|{}|{}",
        p.audio_out,
        p.android_max_size,
        p.android_fps,
        p.android_bitrate,
        p.android_codec,
        p.android_encoder
    )
}

/// Log of the app view (`--android-app`), next to the main log.
const APP_LOG_FILE_NAME: &str = "lemrinux-next-v25-apps.log";

/// App picker rows for `filter` (name or package, any case), at most 80.
fn apps_matching<'a>(
    all: &'a [lemrinux_android::apps::DeviceApp],
    filter: &str,
) -> Vec<&'a lemrinux_android::apps::DeviceApp> {
    let f = filter.trim().to_lowercase();
    all.iter()
        .filter(|a| f.is_empty() || a.name.to_lowercase().contains(&f) || a.package.contains(&f))
        .take(80)
        .collect()
}

/// Launcher tile text: the first letter of the first two words ("Google
/// Maps" → "GM", "Chrome" → "C").
fn app_letters(name: &str) -> String {
    name.split_whitespace()
        .filter_map(|w| w.chars().find(|c| c.is_alphanumeric()))
        .take(2)
        .flat_map(char::to_uppercase)
        .collect::<String>()
        .chars()
        .take(2)
        .collect()
}

/// Launcher tile colour: one of 12 hues, fixed per package.
fn app_tint(package: &str) -> slint::Color {
    const HUES: [u32; 12] = [
        0xef4444, 0xf97316, 0xf59e0b, 0x84cc16, 0x22c55e, 0x14b8a6, 0x06b6d4, 0x3b82f6, 0x6366f1,
        0x8b5cf6, 0xd946ef, 0xec4899,
    ];
    // FNV-1a: stable across runs (std's hasher is randomly seeded).
    let h = package.bytes().fold(0x811c_9dc5u32, |h, b| {
        (h ^ b as u32).wrapping_mul(0x0100_0193)
    });
    let c = HUES[(h % HUES.len() as u32) as usize];
    slint::Color::from_rgb_u8((c >> 16) as u8, (c >> 8) as u8, c as u8)
}

/// Shows the picker's rows for `filter`.
fn apps_show(ui: &AppWindow, filter: &str) {
    let rows = APP.with_borrow_mut(|a| {
        let key = a.apps_device.as_ref().map(|d| d.id.key.clone())?;
        let all = a.apps_cache.get(&key)?;
        a.apps_shown = apps_matching(all, filter).into_iter().cloned().collect();
        Some((a.apps_shown.clone(), all.len()))
    });
    let Some((shown, total)) = rows else { return };
    let model: Vec<AppRow> = shown
        .iter()
        .map(|a| AppRow {
            letter: app_letters(&a.name).into(),
            tint: app_tint(&a.package),
            name: a.name.clone().into(),
            sub: if a.system {
                format!("{} · {}", a.package, i18n::tr("system"))
            } else {
                a.package.clone()
            }
            .into(),
        })
        .collect();
    let status = if total == 0 {
        i18n::tr("The phone listed no apps.")
    } else if shown.is_empty() {
        i18n::tr("No app matches.")
    } else if shown.len() < total {
        trf!(
            "{_0} of {total} apps. Type to search.",
            _0 = shown.len(),
            total = total
        )
    } else {
        trf!("{total} apps.", total = total)
    };
    ui.set_android_apps_status(status.into());
    ui.set_android_apps(std::rc::Rc::new(slint::VecModel::from(model)).into());
}

/// Opens the app picker for list entry `index` and reads its apps (once per
/// device; about a second or two on the phone).
fn apps_open(ui: &AppWindow) {
    if ui.get_android_apps_open() {
        ui.set_android_apps_open(false);
        return;
    }
    // The phone being mirrored (set in android_start), on the link in use.
    let Some(d) = APP.with_borrow(|a| a.android.as_ref().and(a.apps_device.clone())) else {
        show_toast(ui, i18n::tr("Start mirroring an Android phone first."));
        return;
    };
    ui.set_android_apps_window_ok(d.sdk.unwrap_or(0) >= lemrinux_android::apps::MIN_SDK_NEW_DISPLAY);
    ui.set_android_apps_title(trf!("Apps on {_0}", _0 = d.name.display).into());
    ui.set_android_apps_open(true);
    let cached = APP.with_borrow_mut(|a| {
        a.apps_device = Some(d.clone());
        a.apps_cache.contains_key(&d.id.key)
    });
    if cached {
        ui.set_android_apps_busy(false);
        apps_show(ui, "");
        return;
    }
    let server = match scrcpy_server() {
        Ok(s) => s,
        Err(e) => {
            ui.set_android_apps_status(e.into());
            return;
        }
    };
    ui.set_android_apps_busy(true);
    ui.set_android_apps(std::rc::Rc::new(slint::VecModel::<AppRow>::default()).into());
    ui.set_android_apps_status(i18n::tr("Reading the phone's apps…").into());
    let weak = ui.as_weak();
    std::thread::spawn(move || {
        let client = lemrinux_android::adb::AdbClient::default();
        let got = lemrinux_android::apps::query(&client, &d.target(), &server);
        let _ = slint::invoke_from_event_loop(move || {
            let Some(ui) = weak.upgrade() else { return };
            ui.set_android_apps_busy(false);
            match got {
                Ok(list) => {
                    log::info!("android: {} apps on {}", list.len(), d.name.display);
                    APP.with_borrow_mut(|a| {
                        a.apps_cache.insert(
                            d.id.key.clone(),
                            lemrinux_android::apps::sorted_for_picker(list),
                        );
                    });
                    apps_show(&ui, "");
                }
                Err(e) => {
                    log::warn!("android: app list failed: {e}");
                    ui.set_android_apps_status(trf!("Could not read the apps: {e}", e = e).into());
                }
            }
        });
    });
}

/// Opens picker row `index` in its own window.
fn apps_launch(ui: &AppWindow, index: i32, place: &str) {
    let Some((d, app)) = APP.with_borrow(|a| {
        Some((
            a.apps_device.clone()?,
            a.apps_shown.get(index.max(0) as usize)?.clone(),
        ))
    }) else {
        return;
    };
    ui.set_android_apps_open(false);
    if place != "window" {
        // On the phone's own screen, in the picture being mirrored.
        match android::active() {
            Some(sh) => {
                sh.send(&[lemrinux_android::control::Control::StartApp(
                    app.package.clone(),
                )]);
                log::info!("android: start {} on the phone", app.package);
                show_toast(ui, trf!("Opening {_0}…", _0 = app.name));
            }
            None => show_toast(ui, i18n::tr("Phone control is not ready.")),
        }
        return;
    }
    let args = appwin::AppArgs {
        serial: d.primary.serial.clone(),
        transport_id: d.primary.transport_id,
        package: app.package.clone(),
        name: app.name.clone(),
        device: d.name.display.clone(),
        screen: false,
    };
    match appwin::spawn(&args) {
        Ok(_) => show_toast(ui, trf!("Opening {_0}…", _0 = app.name)),
        Err(e) => {
            log::warn!("android: app window failed: {e}");
            show_toast(ui, trf!("The app window did not open: {e}", e = e));
        }
    }
}

fn scrcpy_server() -> Result<Arc<Vec<u8>>, String> {
    static SERVER: OnceLock<Result<Arc<Vec<u8>>, String>> = OnceLock::new();
    SERVER
        .get_or_init(|| android::load_server().map(Arc::new))
        .clone()
}

/// Starts mirroring list entry `index` (-1 = the first ready device), or the
/// recording in LEMRINUX_ANDROID_FIXTURE.
/// Runs one Wi-Fi step on a worker thread (the ADB calls block for
/// seconds) and shows its message. `Ok` is a success message.
/// Shows the current step of a Wi-Fi job under the device list.
type Step<'a> = &'a dyn Fn(String);

fn android_wifi_job(
    ui: &AppWindow,
    job: impl FnOnce(Step) -> Result<(String, String), (String, String)> + Send + 'static,
) {
    if ui.get_android_wifi_busy() {
        return;
    }
    ui.set_android_wifi_busy(true);
    ui.set_android_wifi_status("".into());
    let weak = ui.as_weak();
    std::thread::spawn(move || {
        let w = weak.clone();
        let step = move |s: String| {
            let w = w.clone();
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(ui) = w.upgrade() {
                    ui.set_android_wifi_status(s.into());
                }
            });
        };
        let r = job(&step);
        let _ = slint::invoke_from_event_loop(move || {
            let Some(ui) = weak.upgrade() else { return };
            ui.set_android_wifi_busy(false);
            ui.set_android_wifi_status("".into());
            let ((msg, detail), _ok) = match r {
                Ok(m) => (m, true),
                Err(m) => (m, false),
            };
            let tail = if detail.is_empty() {
                String::new()
            } else {
                format!(" ({detail})")
            };
            show_toast(&ui, format!("{msg}{tail}"));
        });
    });
}

/// One compact line for the app log (adb replies can span several lines).
fn log_line(s: &str) -> String {
    let one: String = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if one.chars().count() > 240 {
        let mut short: String = one.chars().take(240).collect();
        short.push_str("...");
        short
    } else {
        one
    }
}

/// Short guidance for a failed `host:connect`; the raw adb reply is shown in
/// parentheses and logged.
fn connect_failure_hint(reply: &str) -> String {
    let r = reply.to_ascii_lowercase();
    if r.contains("refused") {
        i18n::tr(
            "Couldn't connect. Pair first, then use the IP:port on the main Wireless debugging screen (not the pairing one)",
        )
    } else if r.contains("timed out")
        || r.contains("timeout")
        || r.contains("no route")
        || r.contains("unreachable")
        || r.contains("network")
    {
        i18n::tr("Couldn't connect. Check the phone and PC are on the same Wi-Fi (no VPN or guest network)")
    } else {
        i18n::tr("Couldn't connect. Use the IP:port from the main Wireless debugging screen, after pairing")
    }
}

/// Short guidance for a failed `host:pair`.
fn pair_failure_hint(reply: &str) -> String {
    let r = reply.to_ascii_lowercase();
    if r.contains("wrong password") {
        i18n::tr("Pairing failed. Check the 6-digit code shown in the pairing dialog")
    } else if r.contains("refused")
        || r.contains("timed out")
        || r.contains("timeout")
        || r.contains("no route")
        || r.contains("unreachable")
    {
        i18n::tr("Pairing failed. Use the address and code from the Pair device with pairing code dialog, with both devices on the same Wi-Fi")
    } else {
        i18n::tr("Pairing failed. Use the address and code from the Pair device with pairing code dialog")
    }
}

/// "Wi-Fi" on a USB device: read its Wi-Fi address, switch adbd to TCP
/// (`adb tcpip 5555`) and `adb connect` to it. The settings follow the
/// device, because its identity is the hardware serial.
fn android_wifi_device(ui: &AppWindow, index: i32) {
    use lemrinux_android::adb::{AdbClient, Target};
    use lemrinux_android::wireless::{Reply, TCPIP_PORT};
    let dev = APP.with_borrow(|a| a.android_list.get(index.max(0) as usize).cloned());
    let Some(d) = dev else { return };
    android_wifi_job(ui, move |step| {
        let c = AdbClient::default();
        let serial = d.primary.serial.clone();
        step(i18n::tr("1/3 · Reading the phone's Wi-Fi address…"));
        let target = match d.primary.transport_id {
            Some(id) => Target::TransportId(id),
            None => Target::Serial(&serial),
        };
        let ip = match c.wifi_address(&target) {
            Ok(Some(ip)) => {
                log::info!("android: Wi-Fi address of {serial} is {ip}");
                ip
            }
            Ok(None) => {
                log::warn!("android: {serial} is not on Wi-Fi (no Wi-Fi IPv4 address)");
                return Err((i18n::tr("The phone is not on Wi-Fi"), String::new()));
            }
            Err(e) => {
                log::warn!("android: couldn't read Wi-Fi address of {serial}: {e}");
                return Err((i18n::tr("Couldn't read the Wi-Fi address"), e.to_string()));
            }
        };
        step(i18n::tr(
            "2/3 · Turning on ADB over Wi-Fi on the phone (its screen may flicker)…",
        ));
        match c.tcpip(&target, TCPIP_PORT) {
            Ok(m) => log::info!(
                "android: tcpip:{TCPIP_PORT} enabled on {serial}: {}",
                log_line(&m)
            ),
            Err(e) => {
                log::warn!("android: tcpip:{TCPIP_PORT} on {serial} failed: {e}");
                return Err((i18n::tr("Couldn't turn on TCP/IP mode"), e.to_string()));
            }
        }
        // adbd restarts on the phone; give it a moment, then retry for a
        // while (newer phones can take several seconds to listen again).
        step(i18n::tr("3/3 · Connecting over Wi-Fi…"));
        let attempts: u32 = 12;
        let started = Instant::now();
        let mut last = String::new();
        for attempt in 1..=attempts {
            if attempt > 1 && started.elapsed() > Duration::from_secs(20) {
                break;
            }
            let wait_ms = if attempt <= 2 {
                700
            } else if attempt <= 4 {
                1200
            } else {
                1800
            };
            std::thread::sleep(Duration::from_millis(wait_ms));
            match c.connect_device(&ip, TCPIP_PORT) {
                Ok(Reply::Ok(m)) => {
                    log::info!(
                        "android: Wi-Fi connected to {ip}:{TCPIP_PORT} on attempt {attempt}/{attempts}: {}",
                        log_line(&m)
                    );
                    return Ok((
                        i18n::tr("Connected over Wi-Fi. You can unplug the cable"),
                        format!("{ip}:{TCPIP_PORT}"),
                    ));
                }
                Ok(Reply::Failed(m)) => {
                    log::info!(
                        "android: Wi-Fi connect attempt {attempt}/{attempts} to {ip}:{TCPIP_PORT} failed: {}",
                        log_line(&m)
                    );
                    last = m;
                }
                Err(e) => {
                    log::info!(
                        "android: Wi-Fi connect attempt {attempt}/{attempts} to {ip}:{TCPIP_PORT} error: {e}"
                    );
                    last = e.to_string();
                }
            }
        }
        log::warn!(
            "android: Wi-Fi connect to {ip}:{TCPIP_PORT} failed after retries: {}",
            log_line(&last)
        );
        Err((
            i18n::tr(
                "Couldn't connect over Wi-Fi. The PC and the phone must be on the same Wi-Fi network",
            ),
            last,
        ))
    });
}

/// "Connect": `adb connect IP:port`.
fn android_wifi_connect(ui: &AppWindow, addr: String) {
    use lemrinux_android::adb::AdbClient;
    use lemrinux_android::wireless::{parse_endpoint, Reply};
    let Some((host, port)) = parse_endpoint(&addr) else {
        log::warn!("android: Wi-Fi connect rejected invalid address {addr:?}");
        show_toast(ui, i18n::tr("Invalid address. Example: 192.168.1.20:37099"));
        return;
    };
    log::info!("android: Wi-Fi connect requested for {host}:{port}");
    android_wifi_job(ui, move |step| {
        step(i18n::tr("Connecting to the phone over Wi-Fi…"));
        match AdbClient::default().connect_device(&host, port) {
            Ok(Reply::Ok(m)) => {
                log::info!(
                    "android: Wi-Fi connect {host}:{port} succeeded: {}",
                    log_line(&m)
                );
                Ok((i18n::tr("Connected over Wi-Fi"), format!("{host}:{port}")))
            }
            Ok(Reply::Failed(m)) => {
                log::warn!(
                    "android: Wi-Fi connect {host}:{port} failed: {}",
                    log_line(&m)
                );
                let hint = connect_failure_hint(&m);
                Err((hint, m))
            }
            Err(e) => {
                log::warn!("android: Wi-Fi connect {host}:{port} error: {e}");
                let detail = e.to_string();
                let hint = connect_failure_hint(&detail);
                Err((hint, detail))
            }
        }
    });
}

/// "Pair": `adb pair IP:port CODE` (Android 11+ wireless debugging).
fn android_wifi_pair(ui: &AppWindow, addr: String, code: String) {
    use lemrinux_android::adb::AdbClient;
    use lemrinux_android::wireless::{parse_endpoint, valid_pair_code, Reply};
    let Some((host, port)) = parse_endpoint(&addr) else {
        log::warn!("android: Wi-Fi pair rejected invalid address {addr:?}");
        show_toast(
            ui,
            i18n::tr("Enter the pairing address (IP:port) shown on the phone."),
        );
        return;
    };
    if !valid_pair_code(&code) {
        log::warn!("android: Wi-Fi pair rejected invalid code for {host}:{port}");
        show_toast(ui, i18n::tr("The pairing code has 6 digits."));
        return;
    }
    log::info!("android: Wi-Fi pair requested for {host}:{port}");
    android_wifi_job(ui, move |step| {
        step(i18n::tr("Pairing with the phone…"));
        match AdbClient::default().pair(&host, port, &code) {
            Ok(Reply::Ok(m)) => {
                log::info!(
                    "android: Wi-Fi pair {host}:{port} succeeded: {}",
                    log_line(&m)
                );
                Ok((
                    i18n::tr("Paired. Now enter the address on the Wireless debugging screen and press Connect"),
                    String::new(),
                ))
            }
            Ok(Reply::Failed(m)) => {
                log::warn!(
                    "android: Wi-Fi pair {host}:{port} failed: {}",
                    log_line(&m)
                );
                let hint = pair_failure_hint(&m);
                Err((hint, m))
            }
            Err(e) => {
                log::warn!("android: Wi-Fi pair {host}:{port} error: {e}");
                let detail = e.to_string();
                let hint = pair_failure_hint(&detail);
                Err((hint, detail))
            }
        }
    });
}

/// Current QR pairing attempt; a new attempt or Cancel bumps it and the
/// old poll thread stops.
static QR_RUN: AtomicU64 = AtomicU64::new(0);

/// Black-on-white QR code with a 4-module quiet zone, 5 whole pixels per
/// module. Returns the image and its side in pixels so Slint shows it 1:1
/// (scaling a QR module to a fractional size blurs the edges and phones
/// often refuse to scan it).
fn qr_image(qr: &qrcodegen::QrCode) -> (slint::Image, i32) {
    const SCALE: usize = 5;
    const QUIET: i32 = 4;
    let n = (qr.size() + QUIET * 2) as usize;
    let side = n * SCALE;
    let mut buf = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::new(side as u32, side as u32);
    let px = buf.make_mut_slice();
    for (i, p) in px.iter_mut().enumerate() {
        let (x, y) = ((i % side) / SCALE, (i / side) / SCALE);
        let dark = qr.get_module(x as i32 - QUIET, y as i32 - QUIET);
        let v = if dark { 0 } else { 255 };
        *p = slint::Rgba8Pixel {
            r: v,
            g: v,
            b: v,
            a: 255,
        };
    }
    (slint::Image::from_rgba8(buf), side as i32)
}

/// mDNS discovery for one QR pairing attempt. Prefer the ADB server's own
/// mDNS. Linux Mint's apt `adb` (34.0.4) has mDNS stubs (`host:mdns:check`
/// returns an error/empty), so when the primary server cannot do mDNS and
/// the official platform-tools `adb` is available, start a private-port
/// server with it just for discovery (pair/connect still go through the
/// primary server) and stop it when the attempt ends. If that is not
/// possible, use the built-in legacy-unicast browser.
enum QrDiscovery {
    System,
    Private(lemrinux_android::adb::AdbClient),
    Builtin(lemrinux_android::mdns::MdnsClient),
}

impl Drop for QrDiscovery {
    fn drop(&mut self) {
        if let Self::Private(c) = self {
            let port = c.addr.port();
            match c.kill_server() {
                Ok(()) => log::info!("android: stopped private QR mDNS adb server on port {port}"),
                Err(e) => log::info!("android: stop private QR mDNS adb server on port {port}: {e}"),
            }
        }
    }
}

impl QrDiscovery {
    fn detect(c: &lemrinux_android::adb::AdbClient) -> Self {
        use lemrinux_android::wireless::mdns_check_ok;
        let primary = c.mdns_check();
        match &primary {
            Ok(text) if mdns_check_ok(text) => {
                log::info!("android: qr discovery uses the adb server's mDNS ({text})");
                return Self::System;
            }
            Ok(text) => log::info!("android: primary adb mDNS check returned {text:?}"),
            Err(e) => log::info!("android: primary adb mDNS check failed: {e}"),
        }
        // Distribution adb packages can lack working mDNS; keep a private
        // server on another port when the installed adb answers `mdns check`.
        if let Some(private) = Self::private_server() {
            return private;
        }
        log::info!("android: qr discovery falls back to the built-in mDNS browser");
        Self::Builtin(lemrinux_android::mdns::MdnsClient::new())
    }

    /// A second `adb` server on its own port, started with the official
    /// platform-tools binary, only for `host:mdns:*`.
    fn private_server() -> Option<Self> {
        use lemrinux_android::wireless::mdns_check_ok;
        let adb = crate::android::find_adb()?;
        let port = {
            let l = std::net::TcpListener::bind(("127.0.0.1", 0)).ok()?;
            l.local_addr().ok()?.port()
        };
        if port == lemrinux_android::adb::DEFAULT_PORT {
            return None;
        }
        match lemrinux_android::adb::start_server(&adb, port) {
            Ok(st) if st.success() => {}
            Ok(st) => {
                log::info!(
                    "android: private adb server on port {port} ({}) exited with {st}",
                    adb.display()
                );
                return None;
            }
            Err(e) => {
                log::info!(
                    "android: could not start a private adb server on port {port} ({}): {e}",
                    adb.display()
                );
                return None;
            }
        }
        let client = lemrinux_android::adb::AdbClient::new(port);
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut last;
        loop {
            match client.mdns_check() {
                Ok(text) if mdns_check_ok(&text) => {
                    log::info!(
                        "android: qr discovery uses a private adb server ({}) on port {port} for mDNS ({text})",
                        adb.display()
                    );
                    return Some(Self::Private(client));
                }
                Ok(text) => last = format!("check: {text:?}"),
                Err(e) => last = e.to_string(),
            }
            if Instant::now() >= deadline {
                break;
            }
            std::thread::sleep(Duration::from_millis(200));
        }
        log::info!(
            "android: private adb server on port {port} ({}) has no mDNS ({last}); stopping it",
            adb.display()
        );
        let _ = client.kill_server();
        None
    }

    fn label(&self) -> &'static str {
        match self {
            Self::System => "adb-server",
            Self::Private(_) => "private-adb",
            Self::Builtin(_) => "built-in",
        }
    }

    fn services(
        &self,
        c: &lemrinux_android::adb::AdbClient,
        service_type: &str,
    ) -> Result<Vec<lemrinux_android::wireless::MdnsService>, String> {
        match self {
            Self::System => c.mdns_services().map_err(|e| e.to_string()),
            Self::Private(private) => private.mdns_services().map_err(|e| e.to_string()),
            Self::Builtin(mdns) => mdns.browse(service_type).map(|found| {
                found
                    .into_iter()
                    .map(lemrinux_android::wireless::MdnsService::from)
                    .collect()
            }),
        }
    }
}

/// "Pair with QR" (Android 11+): show `WIFI:T:ADB;S:<name>;P:<password>;;`,
/// wait until the phone that scanned it announces `_adb-tls-pairing` with
/// that name over mDNS, pair with the password, then connect to the
/// phone's `_adb-tls-connect` service. Gives up after two minutes.
fn android_wifi_qr(ui: &AppWindow) {
    use lemrinux_android::adb::AdbClient;
    use lemrinux_android::wireless::{
        find_connect, find_pairing, qr_payload, random_token, Reply, CONNECT_TYPE, PAIRING_TYPE,
    };
    let run = QR_RUN.fetch_add(1, Relaxed) + 1;
    let name = format!("lemrinux-{}", random_token(8));
    let password = random_token(10);
    let Ok(qr) =
        qrcodegen::QrCode::encode_text(&qr_payload(&name, &password), qrcodegen::QrCodeEcc::Medium)
    else {
        return;
    };
    let (img, side) = qr_image(&qr);
    log::info!(
        "android: qr code v{} ({} modules, {}x{} px, 5 px per module)",
        (qr.size() - 17) / 4,
        qr.size(),
        side,
        side
    );
    ui.set_android_qr(img);
    ui.set_android_qr_side(side);
    ui.set_android_qr_status(i18n::tr("Waiting for the phone to scan…").into());
    ui.set_android_qr_on(true);
    let weak = ui.as_weak();
    // Status line (and a toast when the attempt ends) for this attempt only.
    let report = move |text: String, detail: String, end: bool| {
        let weak = weak.clone();
        let _ = slint::invoke_from_event_loop(move || {
            let Some(ui) = weak.upgrade() else { return };
            if QR_RUN.load(Relaxed) != run {
                return;
            }
            let tail = if detail.is_empty() {
                String::new()
            } else {
                format!(" ({detail})")
            };
            let msg = format!("{text}{tail}");
            if end {
                ui.set_android_qr_on(false);
                show_toast(&ui, msg);
            } else {
                ui.set_android_qr_status(msg.into());
            }
        });
    };
    std::thread::spawn(move || {
        let c = AdbClient::default();
        let discovery = QrDiscovery::detect(&c);
        let live = || QR_RUN.load(Relaxed) == run;
        let t0 = Instant::now();
        let mut last_err = String::new();
        let mut polls = 0u32;
        let mut last_seen = 0usize;
        let found = loop {
            if !live() {
                return;
            }
            if t0.elapsed() > Duration::from_secs(120) {
                break None;
            }
            polls += 1;
            match discovery.services(&c, PAIRING_TYPE) {
                Ok(list) => {
                    if list.len() != last_seen {
                        log::info!(
                            "android: qr pairing mDNS poll found {} service(s) via {}",
                            list.len(),
                            discovery.label()
                        );
                        last_seen = list.len();
                    }
                    if let Some(s) = find_pairing(&list, &name) {
                        log::info!(
                            "android: qr pairing service '{}' at {}:{}",
                            s.name,
                            s.host,
                            s.port
                        );
                        break Some(s.clone());
                    }
                }
                Err(e) => {
                    if last_err != e {
                        log::info!(
                            "android: qr pairing mDNS error ({}): {}",
                            discovery.label(),
                            e
                        );
                        last_err = e;
                    }
                }
            }
            std::thread::sleep(Duration::from_millis(800));
        };
        let Some(svc) = found else {
            log::info!(
                "android: qr pairing timed out after {polls} poll(s) via {} (last mDNS error: {:?})",
                discovery.label(),
                last_err
            );
            report(i18n::tr("The QR code was not scanned within 2 minutes. Try again, or use a pairing code"), last_err, true);
            return;
        };
        report(i18n::tr("Phone found, pairing…"), String::new(), false);
        match c.pair(&svc.host, svc.port, &password) {
            Ok(Reply::Ok(m)) => log::info!(
                "android: qr pair to {}:{} succeeded: {}",
                svc.host,
                svc.port,
                log_line(&m)
            ),
            Ok(Reply::Failed(m)) => {
                log::warn!(
                    "android: qr pair to {}:{} failed: {}",
                    svc.host,
                    svc.port,
                    log_line(&m)
                );
                return report(i18n::tr("Pairing failed"), m, true);
            }
            Err(e) => {
                log::warn!("android: qr pair to {}:{} error: {e}", svc.host, svc.port);
                return report(i18n::tr("Pairing failed"), e.to_string(), true);
            }
        }
        report(i18n::tr("Paired, connecting…"), String::new(), false);
        // The connect service may be announced a moment after pairing.
        let t1 = Instant::now();
        let mut connect_polls = 0u32;
        let mut connect_err = String::new();
        let mut connect_seen = 0usize;
        while live() && t1.elapsed() < Duration::from_secs(30) {
            connect_polls += 1;
            match discovery.services(&c, CONNECT_TYPE) {
                Ok(list) => {
                    if list.len() != connect_seen {
                        log::info!(
                            "android: qr connect mDNS poll found {} service(s) via {}",
                            list.len(),
                            discovery.label()
                        );
                        connect_seen = list.len();
                    }
                    if let Some(s) = find_connect(&list, &svc.host) {
                        log::info!(
                            "android: qr connect service '{}' at {}:{}",
                            s.name,
                            s.host,
                            s.port
                        );
                        match c.connect_device(&s.host, s.port) {
                            Ok(Reply::Ok(m)) => {
                                log::info!(
                                    "android: qr connect {}:{} succeeded: {}",
                                    s.host,
                                    s.port,
                                    log_line(&m)
                                );
                                return report(
                                    i18n::tr("Connected over Wi-Fi"),
                                    format!("{}:{}", s.host, s.port),
                                    true,
                                );
                            }
                            Ok(Reply::Failed(m)) => {
                                log::warn!(
                                    "android: qr connect {}:{} failed: {}",
                                    s.host,
                                    s.port,
                                    log_line(&m)
                                );
                                let hint = connect_failure_hint(&m);
                                return report(hint, m, true);
                            }
                            Err(e) => {
                                log::warn!(
                                    "android: qr connect {}:{} error: {e}",
                                    s.host,
                                    s.port
                                );
                                let detail = e.to_string();
                                let hint = connect_failure_hint(&detail);
                                return report(hint, detail, true);
                            }
                        }
                    }
                }
                Err(e) => {
                    if connect_err != e {
                        log::info!(
                            "android: qr connect mDNS error ({}): {}",
                            discovery.label(),
                            e
                        );
                        connect_err = e;
                    }
                }
            }
            std::thread::sleep(Duration::from_millis(800));
        }
        if live() {
            log::info!(
                "android: qr paired with {} but no connect service in {} poll(s) via {} (last mDNS error: {:?})",
                svc.host,
                connect_polls,
                discovery.label(),
                connect_err
            );
            report(
                i18n::tr(
                    "Paired. Keep Wireless debugging on, enter the IP:port on its screen and press Connect",
                ),
                String::new(),
                true,
            );
        }
    });
}

/// The list row Start uses: the phone picked here or in the device menu,
/// else the first ready one (like the Apple list).
fn android_picked_index() -> Option<usize> {
    use lemrinux_android::discovery::Readiness;
    APP.with_borrow(|a| {
        let picked = a.rail_sel.as_deref().and_then(|k| k.strip_prefix("a:"));
        picked
            .and_then(|k| a.android_list.iter().position(|d| d.id.key == k))
            .or_else(|| {
                a.android_list
                    .iter()
                    .position(|d| d.readiness == Readiness::Ready)
            })
    })
}

/// Highlights the picked row.
fn android_mark_picked(ui: &AppWindow) {
    use slint::Model;
    let sel = android_picked_index();
    let model = ui.get_android_devices();
    for i in 0..model.row_count() {
        if let Some(mut r) = model.row_data(i) {
            if r.selected != (sel == Some(i)) {
                r.selected = sel == Some(i);
                model.set_row_data(i, r);
            }
        }
    }
    ui.set_android_selected(sel.map_or(-1, |i| i as i32));
}

fn android_start(ui: &AppWindow, index: i32) {
    use lemrinux_android::devices::Connection;
    use lemrinux_android::discovery::Readiness;
    android_stop(ui);
    let shared = Arc::new(android::Shared::default());
    let (source, link): (Box<dyn lemrinux_core::source::VideoSource>, String) = if let Some(f) =
        std::env::var_os("LEMRINUX_ANDROID_FIXTURE")
    {
        (
            Box::new(android::FixtureSource::new(f.into(), shared.clone())),
            i18n::tr("Test recording"),
        )
    } else {
        let dev = APP.with_borrow(|a| {
            let ready =
                |d: &&lemrinux_android::discovery::AndroidDevice| d.readiness == Readiness::Ready;
            // -1: the picked row (title-bar Start).
            let i = usize::try_from(index).ok();
            i.or_else(android_picked_index)
                .and_then(|i| a.android_list.get(i))
                .filter(ready)
                .cloned()
        });
        // A phone on both USB and Wi-Fi: use the link the user picked.
        let via = APP.with_borrow(|a| a.android_via);
        let dev = dev.map(|mut d| {
            if let Some(t) = via.and_then(|w| {
                d.transports
                    .iter()
                    .find(|t| t.connection.is_wireless() == w)
                    .cloned()
            }) {
                d.primary = t;
            }
            d
        });
        let Some(d) = dev else {
            let msg = if android_picked_index().is_some() {
                i18n::tr(
                    "The picked device is not ready yet. Follow the steps below, then press Start.",
                )
            } else {
                i18n::tr("Pick a device first. Plug in the phone with USB debugging on, or connect it over Wi-Fi.")
            };
            show_toast(ui, msg);
            return;
        };
        let server = match scrcpy_server() {
            Ok(s) => s,
            Err(e) => {
                log::warn!("android: {e}");
                ui.set_android_message(
                    trf!(
                        "The scrcpy server file is missing ({e}). Reinstall Lemrinux.",
                        e = e
                    )
                    .into(),
                );
                return;
            }
        };
        let link = match d.primary.connection {
            Connection::Usb => "USB",
            Connection::WifiTcp { .. } | Connection::WifiTls { .. } => "Wi-Fi",
            Connection::Emulator => "Emulator",
            Connection::Unknown => "",
        };
        android_select_device(ui, &d);
        APP.with_borrow_mut(|a| a.apps_device = Some(d.clone()));
        let known = APP.with_borrow(|a| a.android_encoders.get(&d.id.key).cloned());
        let p = ui.get_prefs();
        (
            Box::new(android::DeviceSource::new(
                d.primary.serial.clone(),
                d.primary.transport_id,
                d.name.display.clone(),
                server,
                shared.clone(),
                android_options(&p, d.audio_supported, d.sdk),
                android::Smart {
                    pref: android_pref(&p),
                    dec: android_decoders(),
                    known,
                },
            )),
            link.to_string(),
        )
    };
    ui.set_android_message("".into());
    APP.with_borrow_mut(|a| {
        android::set_active(Some(shared.clone()));
        a.android = Some(shared);
        let src = Arc::new(Mutex::new(source));
        let source: Box<dyn lemrinux_core::source::VideoSource> =
            Box::new(android::Kept(src.clone()));
        a.android_src = Some(src);
        a.android_index = index;
        a.android_good_saved = false;
        a.android_key = Some(android_key(&ui.get_prefs()));
        a.android_link = link;
        a.android_shown = None;
        a.fitted = None;
        match a.view.as_mut() {
            Some(v) => v.start_source(source),
            None => a.android_pending = Some(source),
        }
    });
    android_tick(ui);
}

/// v2.6 device menu: Android phones (ADB) and iPhones/iPads (backend) in
/// one list, the selected one first in line for Start and Files.
fn rail_refresh(ui: &AppWindow) {
    use slint::Model;
    use lemrinux_android::devices::Connection;
    use lemrinux_android::discovery::Readiness;
    let live_name =
        (ui.get_android_phase().as_str() == "streaming").then(|| ui.get_android_device());
    let (list, popped, sel) =
        APP.with_borrow(|a| (a.android_list.clone(), a.popped.clone(), a.rail_sel.clone()));
    let mut rows = Vec::new();
    let mut keys = Vec::new();
    for d in &list {
        let key = format!("a:{}", d.id.key);
        let ready = d.readiness == Readiness::Ready;
        let pop = popped.contains(&key);
        let live = live_name.as_deref() == Some(d.name.display.as_str());
        let state = if pop {
            "window"
        } else if live {
            "live"
        } else if ready {
            "ready"
        } else {
            "need"
        };
        let link = match d.primary.connection {
            Connection::Usb => "USB",
            Connection::WifiTcp { .. } | Connection::WifiTls { .. } => "Wi-Fi",
            Connection::Emulator => "Emulator",
            Connection::Unknown => "",
        };
        let word = match state {
            "live" => "Live".to_string(),
            "ready" => i18n::tr("Ready"),
            _ => i18n::tr("Needs attention"),
        };
        rows.push(RailDev {
            kind: "android".into(),
            title: d.name.display.clone().into(),
            sub: format!("{link} · {word}").into(),
            state: state.into(),
            selected: false,
            files: ready && !pop,
            pop: ready && !pop,
        });
        keys.push(key);
    }
    let apple_live = ui.get_phase().as_str() == "streaming";
    let mut apple_default = None;
    let mut apple_streaming = None;
    for r in ui.get_apple_devices().iter() {
        let key = format!("i:{}", r.id);
        if r.selected {
            apple_default = Some(key.clone());
        }
        let state = match r.state.as_str() {
            "ready" if apple_live && r.selected => "live",
            "live" => "live",
            "ready" => "ready",
            "need" => "need",
            _ => "off",
        };
        // The engine's own "live" beats the guess from the selected device.
        if r.state.as_str() == "live" || (state == "live" && apple_streaming.is_none()) {
            apple_streaming = Some(key.clone());
        }
        rows.push(RailDev {
            kind: "apple".into(),
            title: r.title.clone(),
            sub: if state == "live" {
                "Live".into()
            } else {
                r.sub.clone()
            },
            state: state.into(),
            selected: false,
            files: matches!(state, "ready" | "live"),
            pop: false,
        });
        keys.push(key);
    }
    // Keep the pick while it is listed; otherwise the first phone of the
    // workspace on screen.
    // A pick of the other family (Android while the Apple page shows) would
    // highlight a page that is not on screen.
    let want = match ui.get_screen().as_str() {
        "apple" => "i:",
        "android" => "a:",
        _ => "",
    };
    // The device on screen wins over an older pick (the picture is the iPad, so is the highlight).
    let sel = apple_streaming
        .filter(|_| want == "i:")
        .or(sel)
        .filter(|k| keys.contains(k) && k.starts_with(want))
        .or_else(|| {
            if ui.get_screen().as_str() == "apple" {
                apple_default.or_else(|| keys.iter().find(|k| k.starts_with("i:")).cloned())
            } else {
                keys.iter().find(|k| k.starts_with("a:")).cloned()
            }
        });
    // On Home only Home is highlighted; the pick is kept for coming back.
    let home = ui.get_screen().as_str() == "platform";
    for (r, k) in rows.iter_mut().zip(&keys) {
        r.selected = !home && sel.as_ref() == Some(k);
    }
    ui.set_rail_devices(std::rc::Rc::new(slint::VecModel::from(rows)).into());
    APP.with_borrow_mut(|a| {
        a.rail_keys = keys;
        a.rail_sel = sel;
    });
}

/// The Android phone selected in the device menu, if it is one.
fn rail_android() -> Option<lemrinux_android::discovery::AndroidDevice> {
    APP.with_borrow(|a| {
        let key = a.rail_sel.as_deref()?.strip_prefix("a:")?;
        a.android_list.iter().find(|d| d.id.key == key).cloned()
    })
}

fn rail_pick(ui: &AppWindow, i: i32) {
    let Some(key) = APP.with_borrow(|a| a.rail_keys.get(usize::try_from(i).ok()?).cloned()) else {
        return;
    };
    APP.with_borrow_mut(|a| a.rail_sel = Some(key.clone()));
    let remember = ui.get_prefs().remember_platform;
    let keep_files = ui.get_drawer_files();
    if let Some(id) = key.strip_prefix("i:") {
        ui.set_drawer_screen(false);
        if !keep_files {
            ui.set_drawer_files(false);
            ui.invoke_panel_toggled(false);
        }
        if ui.get_screen().as_str() != "apple" {
            if !android_park(true) {
                android_stop(ui);
            }
            ui.invoke_choose_platform("apple".into(), remember);
        }
        // Straight to the device: its session (if any) shows at once.
        apple::engine().show(Some(id.to_string()));
        ui.invoke_apple_pick(id.into());
        if keep_files {
            files_show_selected(ui);
        }
    } else {
        if ui.get_screen().as_str() != "android" {
            if apple::in_use() {
                apple::engine().show(None); // Apple sessions keep running off screen
            } else if matches!(
                ui.get_phase().as_str(),
                "connecting" | "activating" | "streaming"
            ) {
                ui.invoke_stop_cast(); // Hybrid / Lemrinux Studio run in the backend
            }
            ui.invoke_choose_platform("android".into(), remember);
            android_park(false);
        }
        if ui.get_drawer_files() {
            files_show_selected(ui);
        }
    }
    rail_refresh(ui);
}

/// Shows the selected device in the Files drawer; false (and a toast) when
/// no ready phone is selected.
fn files_show_selected(ui: &AppWindow) -> bool {
    use lemrinux_android::discovery::Readiness;
    let selected = APP.with_borrow(|a| a.rail_sel.clone());
    if let Some(id) = selected.as_deref().and_then(|k| k.strip_prefix("i:")) {
        let row = ui
            .get_apple_devices()
            .iter()
            .find(|r| r.id.as_str() == id)
            .map(|r| (r.state.to_string(), r.title.to_string()));
        let ready = row
            .as_ref()
            .is_some_and(|(state, _)| matches!(state.as_str(), "ready" | "live"));
        if !ready {
            show_toast(
                ui,
                i18n::tr("Pick a ready iPhone/iPad in Apple Driver mode first."),
            );
            return false;
        }
        let name = row
            .map(|(_, title)| title)
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| id.to_string());
        filewin::show(
            ui,
            filewin::FileArgs {
                target: filewin::FileTarget::Apple {
                    udid: id.to_string(),
                },
                device: name,
            },
        );
        return true;
    }
    match rail_android().filter(|d| d.readiness == Readiness::Ready) {
        Some(d) => {
            filewin::show(
                ui,
                filewin::FileArgs {
                    target: filewin::FileTarget::Android {
                        serial: d.primary.serial.clone(),
                        transport_id: d.primary.transport_id,
                    },
                    device: d.name.display.clone(),
                },
            );
            true
        }
        None => {
            show_toast(ui, i18n::tr("Pick a ready Android phone first."));
            false
        }
    }
}

/// Moves menu row `i` (a ready Android phone) to a window of its own, like
/// dragging a Chrome tab out. The window's Merge button brings it back.
fn rail_pop(ui: &AppWindow, i: i32) {
    use lemrinux_android::discovery::Readiness;
    let Some((key, d)) = APP.with_borrow(|a| {
        let key = a.rail_keys.get(usize::try_from(i).ok()?)?.clone();
        let id = key.strip_prefix("a:")?;
        let d = a.android_list.iter().find(|d| d.id.key == id)?.clone();
        Some((key, d))
    }) else {
        return;
    };
    if d.readiness != Readiness::Ready {
        return;
    }
    // One phone, one mirror: the main window lets go of it first.
    if ui.get_android_phase().as_str() != "idle"
        && ui.get_android_device() == d.name.display.as_str()
    {
        android_stop(ui);
    }
    let name = d.name.display.clone();
    let child = appwin::spawn(&appwin::AppArgs {
        serial: d.primary.serial.clone(),
        transport_id: d.primary.transport_id,
        package: String::new(),
        name: name.clone(),
        device: name.clone(),
        screen: true,
    });
    let mut child = match child {
        Ok(c) => c,
        Err(e) => {
            log::warn!("android: window failed: {e}");
            show_toast(ui, trf!("The window did not open: {e}", e = e));
            return;
        }
    };
    log::info!("android: {name} moved to its own window");
    APP.with_borrow_mut(|a| a.popped.push(key.clone()));
    rail_refresh(ui);
    let weak = ui.as_weak();
    std::thread::spawn(move || {
        let merge = child.wait().ok().and_then(|s| s.code()) == Some(appwin::MERGE_EXIT);
        let _ = slint::invoke_from_event_loop(move || {
            let Some(ui) = weak.upgrade() else { return };
            APP.with_borrow_mut(|a| a.popped.retain(|k| *k != key));
            if merge {
                log::info!("android: {name} merged back into the main window");
                APP.with_borrow_mut(|a| a.rail_sel = Some(key.clone()));
                if ui.get_screen().as_str() != "android" {
                    let remember = ui.get_prefs().remember_platform;
                    ui.invoke_choose_platform("android".into(), remember);
                }
                android_start(&ui, -1);
            }
            rail_refresh(&ui);
        });
    });
}

/// Another device goes on screen (`true`): a live Android session keeps running, neither
/// drawn nor heard. `false` brings a parked one back. Returns whether a session moved.
fn android_park(park: bool) -> bool {
    APP.with_borrow_mut(|a| {
        let (Some(s), Some(src)) = (a.android.clone(), a.android_src.clone()) else {
            return false;
        };
        if park {
            if s.parked() || s.status().phase != android::Phase::Streaming {
                return false;
            }
            s.park(true);
            if let Some(v) = a.view.as_mut() {
                v.stop();
            }
        } else {
            if !s.parked() {
                return false;
            }
            // The Apple picture leaves first, so its state change does not stop this one.
            a.streaming = false;
            s.park(false);
            if let Some(v) = a.view.as_mut() {
                v.start_source(Box::new(android::Kept(src)));
            }
        }
        // `android_live` stays: it only counts on the Android screen.
        a.fitted = None;
        true
    })
}

/// Ends the Android session, if any.
fn android_stop(ui: &AppWindow) {
    ui.set_android_apps_open(false);
    let had = APP.with_borrow_mut(|a| {
        a.android_pending = None;
        a.android_src = None;
        let Some(s) = a.android.take() else {
            return false;
        };
        android::set_active(None);
        let parked = s.parked(); // then the view shows another device
        s.stop();
        if let Some(v) = a.view.as_mut().filter(|_| !parked) {
            v.stop();
        }
        a.android_live = false;
        a.android_shown = None;
        a.fitted = None;
        true
    });
    if had {
        ui.set_android_phase("idle".into());
        rail_refresh(ui);
    }
}

/// Mirrors the Android session's status into the window (every frame tick;
/// cheap when nothing changed).
fn android_tick(ui: &AppWindow) {
    let Some((st, link)) = APP.with_borrow(|a| {
        let st = a.android.as_ref()?.status();
        (a.android_shown.as_ref() != Some(&st)).then(|| (st, a.android_link.clone()))
    }) else {
        return;
    };
    let live = st.phase == android::Phase::Streaming;
    ui.set_android_phase(st.phase.as_str().into());
    ui.set_android_device(st.device.clone().into());
    rail_refresh(ui);
    ui.set_android_link(link.into());
    let message = match st.phase {
        android::Phase::Error => trf!("Mirroring failed: {_0}. Reconnect the cable or tap Allow on the phone, then Start again.", _0 = st.error),
        android::Phase::Connecting if !st.error.is_empty() => trf!("Retrying… ({_0})", _0 = st.error),
        _ => String::new(),
    };
    ui.set_android_message(message.into());
    let using = if st.encoder.is_empty() {
        st.codec.to_uppercase().replace("H26", "H.26")
    } else {
        format!(
            "{} · {}",
            st.codec.to_uppercase().replace("H26", "H.26"),
            st.encoder
        )
    };
    ui.global::<AndroidEnc>().set_using(if st.codec.is_empty() {
        "".into()
    } else {
        using.clone().into()
    });
    if live {
        android_session_ok(ui, &st, &using);
    }
    let was_blocked =
        APP.with_borrow(|a| a.android_shown.as_ref().is_some_and(|s| s.input_blocked));
    if st.input_blocked && !was_blocked {
        open_sheet(
            ui,
            "mi-input",
            i18n::tr("Turn on mouse control on this phone"),
            i18n::tr("Xiaomi, Redmi and POCO phones (MIUI / HyperOS) ignore the mouse and keyboard until you allow it: on the phone open Settings › Additional settings › Developer options and turn on \"USB debugging (Security settings)\" (it may ask for a Mi account and a SIM card). Then press Stop and Start again."),
            i18n::tr("Open Developer options on the phone"),
            i18n::tr("Later"),
        );
    }
    APP.with_borrow_mut(|a| {
        if live != a.android_live {
            a.android_live = live;
            a.fitted = None;
        }
        a.android_shown = Some(st);
    });
}

/// X11 click-through (XFixes input shape), opacity and always-on-top via
/// `_NET_WM_*`; the leaving key is grabbed on the root window.
fn set_ghost(ui: &AppWindow, on: bool) {
    let Some(h) = hwnd_of(ui.window()) else {
        return;
    };
    let p = ui.get_prefs();
    if !on {
        ghost::leave(h, p.on_top);
        show_toast(ui, i18n::tr("Ghost mode off").to_string());
        return;
    }
    let weak = ui.as_weak();
    ghost::enter(h, &p.ghost_key, p.ghost_opacity, move || {
        let weak = weak.clone();
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(ui) = weak.upgrade() {
                set_ghost(&ui, false);
            }
        });
    });
    if !ghost::is_on() {
        show_toast(ui, i18n::tr("Ghost mode could not start.").to_string());
        return;
    }
    show_toast(
        ui,
        i18n::tr("Ghost mode: clicks go to the app behind. Press {key} again (or click the tray icon) to leave.")
            .replace("{key}", &p.ghost_key),
    );
}

/// Performs a window shortcut (B-26).
fn run_shortcut(
    ui: &AppWindow,
    input: &Input,
    s: shortcuts::Shortcut,
    android_screen: bool,
    apple_live: bool,
) {
    use shortcuts::Shortcut;
    let need_apple = || {
        show_toast(
            ui,
            i18n::tr("This shortcut needs Apple Driver mode while mirroring."),
        );
    };
    match s {
        Shortcut::Mute => {
            ui.invoke_action("mute".into());
            let msg = if ui.get_muted() {
                i18n::tr("Sound on the PC: off (Alt+M)")
            } else {
                i18n::tr("Sound on the PC: on (Alt+M)")
            };
            show_toast(ui, msg);
        }
        Shortcut::Settings => {
            let open = !ui.get_settings_open();
            ui.set_settings_open(open);
            ui.invoke_settings_toggled(open);
        }
        Shortcut::Rotate => {
            ui.invoke_action("rotate".into());
            let r = ui.get_prefs().rotation;
            let label = if r.as_str() == "auto" {
                "Auto".to_string()
            } else {
                format!("{r}°")
            };
            show_toast(ui, trf!("Rotation: {label}", label = label));
        }
        Shortcut::Back => ui.invoke_action(
            if android_screen {
                "back"
            } else {
                "swipe-right"
            }
            .into(),
        ),
        Shortcut::Lock => ui.invoke_action("lock".into()),
        Shortcut::CopyText => copy_screen_text(ui),
        Shortcut::ClearText => {
            ocr::clear();
            show_toast(
                ui,
                i18n::tr("Copy history cleared. The next Alt+C starts fresh."),
            );
        }
        Shortcut::Android(a) => ui.invoke_action(a.into()),
        Shortcut::Apple(_) if !apple_live => need_apple(),
        Shortcut::Apple("paste-pc") => match pc_clipboard_text() {
            Some(t) => {
                let n = t.chars().count();
                input.send(Cmd::TypeText(t));
                show_toast(ui, trf!("Typing {n} characters on the device.", n = n));
            }
            None => show_toast(ui, i18n::tr("The PC clipboard has no text.")),
        },
        Shortcut::Apple(a) => input.send(Cmd::Action(a)),
    }
}

/// First frame of a session: remember the encoder list and the working
/// configuration, and say so when a fallback was needed.
fn android_session_ok(ui: &AppWindow, st: &android::Status, using: &str) {
    let Some((key, shared, saved)) = APP.with_borrow(|a| {
        Some((
            a.android_dev.clone()?,
            a.android.clone()?,
            a.android_good_saved,
        ))
    }) else {
        return;
    };
    if saved {
        return;
    }
    if let Some(list) = shared.encoders() {
        APP.with_borrow_mut(|a| a.android_encoders.insert(key.clone(), list));
    }
    let (w, h) = shared.frame_size();
    with_store(|s| {
        s.entry(&key).last_good = Some(lemrinux_android::profiles::LastGood {
            codec: st.codec.clone(),
            encoder: st.encoder.clone(),
            width: w,
            height: h,
        });
    });
    APP.with_borrow_mut(|a| a.android_good_saved = true);
    refresh_encoder_ui(ui);
    if st.fell_back {
        show_toast(
            ui,
            trf!(
                "The chosen encoder failed; now using {using}. Your choice is kept.",
                using = using
            ),
        );
    }
}

/// Tray menu words in the UI language.
fn tray_labels(p: &Prefs) -> (String, String) {
    i18n::set(p.lang.as_str()); // prefs_changed asks before apply_prefs runs
    (i18n::tr("Open Lemrinux"), i18n::tr("Quit"))
}

/// Hides the window (keeping the session alive) and shows the
/// StatusNotifierItem icon in the panel.
fn hide_to_tray(ui: &AppWindow) {
    if let Some(h) = hwnd_of(ui.window()) {
        // A hidden window in Ghost mode would need two tray clicks to come back.
        ghost::leave(h, ui.get_prefs().on_top);
        let p = ui.get_prefs();
        let (open, quit) = tray_labels(&p);
        tray::set_icon(true, &open, &quit);
        let _ = ui
            .window()
            .with_winit_window(|ww| ww.set_visible(false));
        tray::HIDDEN.store(true, Relaxed);
    }
}

/// Shows, un-minimises and focuses the window again (from the tray, from a
/// second start or when the icon is clicked).
fn show_window(ui: &AppWindow) {
    if hwnd_of(ui.window()).is_some() {
        let _ = ui.window().with_winit_window(|ww| {
            ww.set_visible(true);
            ww.set_minimized(false);
            ww.focus_window();
        });
        tray::HIDDEN.store(false, Relaxed);
        let p = ui.get_prefs();
        let (open, quit) = tray_labels(&p);
        tray::set_icon(p.close_action == "tray", &open, &quit);
    }
}

fn quit_app(ui: &AppWindow) {
    tray::set_icon(false, "", "");
    let _ = ui.window().hide();
    let _ = slint::quit_event_loop();
}

/// "Start with Linux" follows the autostart `.desktop` file (the desktop's
/// Startup Applications tool can disable it without deleting it).
fn sync_start_with_autostart(ui: &AppWindow) {
    let on = tray::autostart_on();
    let mut p = ui.get_prefs();
    if p.start_with_linux != on {
        p.start_with_linux = on;
        prefs::save(&p);
        set_prefs(ui, p);
    }
}

/// The window's close button and Alt+F4 (the tray's Quit never asks).
fn close_requested(ui: &AppWindow) {
    match ui.get_prefs().close_action.as_str() {
        "tray" => hide_to_tray(ui),
        "quit" => quit_app(ui),
        _ => ui.set_close_ask(true),
    }
}

// ---- Updates (v2.5.1): see updater.rs and lemrinux_core::update. ----

thread_local! {
    /// The last offer from "Check for updates" (`None` = nothing to install).
    static UPDATE_OFFER: RefCell<Option<(lemrinux_core::update::Release, bool)>> = const { RefCell::new(None) };
}

fn update_channel(p: &Prefs) -> lemrinux_core::update::Channel {
    use lemrinux_core::update::Channel;
    Channel::parse(p.update_channel.as_str())
        .unwrap_or_else(|| Channel::of(&updater::current_version()))
}

fn update_clear(ui: &AppWindow) {
    UPDATE_OFFER.with_borrow_mut(|o| *o = None);
    ui.set_upd_version("".into());
    ui.set_upd_notes("".into());
    ui.set_upd_switch(false);
    ui.set_upd_progress(-1.0);
}

/// Asks GitHub for the newest release on the chosen channel. `manual`: the
/// user pressed the button (a startup check only shows a toast when there
/// is something new).
fn update_check(ui: &AppWindow, manual: bool) {
    use lemrinux_core::update::Offer;
    if ui.get_upd_busy() {
        return;
    }
    let channel = update_channel(&ui.get_prefs());
    update_clear(ui);
    ui.set_upd_busy(true);
    ui.set_upd_status(i18n::tr("Checking for updates…").into());
    let weak = ui.as_weak();
    std::thread::spawn(move || {
        let r = updater::check(channel);
        let _ = slint::invoke_from_event_loop(move || {
            let Some(ui) = weak.upgrade() else { return };
            ui.set_upd_busy(false);
            match r {
                Ok(Offer::UpToDate) => {
                    log::info!("update: up to date ({channel:?})");
                    ui.set_upd_status(i18n::tr("Lemrinux is up to date.").into());
                }
                Ok(offer) => {
                    let (rel, switch) = match offer {
                        Offer::Update(r) => (r, false),
                        Offer::Switch(r) => (r, true),
                        Offer::UpToDate => unreachable!(),
                    };
                    log::info!("update: offer {} (switch {switch})", rel.tag);
                    let v = rel.version.to_string();
                    let status = if switch {
                        trf!("Channel switch: v{v}", v = v)
                    } else {
                        trf!("New version available: v{v}", v = v)
                    };
                    ui.set_upd_status(status.into());
                    ui.set_upd_notes(lemrinux_core::update::short_notes(&rel.notes, 360).into());
                    ui.set_upd_version(v.clone().into());
                    ui.set_upd_switch(switch);
                    if !manual && !switch {
                        let t = trf!("Lemrinux v{v} is available. Open Settings › Updates.", v = v);
                        show_toast(&ui, t);
                    }
                    UPDATE_OFFER.with_borrow_mut(|o| *o = Some((rel, switch)));
                }
                Err(e) => {
                    log::warn!("update: check failed: {e}");
                    if manual {
                        ui.set_upd_status(trf!("Could not check: {e}", e = e).into());
                    } else {
                        ui.set_upd_status("".into());
                    }
                }
            }
        });
    });
}

/// Opens a file, folder or URL with the desktop's default handler.
pub(crate) fn open_external(target: &str) -> std::io::Result<()> {
    std::process::Command::new("xdg-open")
        .arg(target)
        .spawn()
        .map(|_| ())
}

/// Opens a page of this repository's releases in the default browser.
fn open_release_page(url: &str) {
    if url.starts_with("https://github.com/yaya0631/lemrinux/") {
        let _ = open_external(url);
    }
}

/// "Update to vX": download, verify, replace or unpack, then restart.
/// Debian packages run APT through the signed repository instead.
fn update_install_debian(ui: &AppWindow, rel: &lemrinux_core::update::Release) {
    if rel.debian.is_none() {
        open_release_page(&rel.page);
        return;
    }
    ui.set_upd_busy(true);
    ui.set_upd_progress(-1.0);
    let status = trf!("Installing v{v} with APT…", v = rel.version.to_string());
    log::info!("update: installing {} with APT", rel.tag);
    ui.set_upd_status(status.into());
    let weak = ui.as_weak();
    let version = rel.version.clone();
    let tag = rel.tag.clone();
    std::thread::spawn(move || {
        let r = updater::install_debian(&version);
        let _ = slint::invoke_from_event_loop(move || {
            let Some(ui) = weak.upgrade() else { return };
            ui.set_upd_busy(false);
            ui.set_upd_progress(-1.0);
            match r {
                Ok(()) => {
                    log::info!("update: installed {tag} with APT, restarting");
                    quit_app(&ui);
                }
                Err(e) => {
                    log::warn!("update: APT: {e}");
                    ui.set_upd_status(trf!("Update failed: {e}", e = e).into());
                }
            }
        });
    });
}

fn update_install(ui: &AppWindow) {
    let Some((rel, _switch)) = UPDATE_OFFER.with_borrow(|o| o.clone()) else {
        return;
    };
    if ui.get_upd_busy() {
        return;
    }
    let kind = updater::kind();
    if kind == updater::Kind::Debian {
        update_install_debian(ui, &rel);
        return;
    }
    let Some(asset) = updater::asset_for(kind, &rel).cloned() else {
        // A source checkout (or a release without a verified file):
        // the page, where the user downloads it.
        open_release_page(&rel.page);
        return;
    };
    let dest = match updater::download_path(kind, &asset) {
        Ok(d) => d,
        Err(e) => {
            ui.set_upd_status(trf!("Failed: {e}", e = e).into());
            return;
        }
    };
    ui.set_upd_busy(true);
    ui.set_upd_progress(0.0);
    ui.set_upd_status(trf!("Downloading {_0}…", _0 = asset.name).into());
    let weak = ui.as_weak();
    std::thread::spawn(move || {
        let w = weak.clone();
        let progress = move |done: u64, total: u64| {
            let w = w.clone();
            let f = if total > 0 {
                done as f32 / total as f32
            } else {
                0.0
            };
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(ui) = w.upgrade() {
                    ui.set_upd_progress(f);
                }
            });
        };
        let r = updater::download(&asset, &dest, &progress).and_then(|_| {
            log::info!(
                "update: {} verified (sha256 {})",
                dest.display(),
                asset.sha256
            );
            updater::launch(kind, &dest, true)
        });
        let _ = slint::invoke_from_event_loop(move || {
            let Some(ui) = weak.upgrade() else { return };
            ui.set_upd_busy(false);
            ui.set_upd_progress(-1.0);
            match r {
                Ok(()) => {
                    log::info!("update: installed {}, restarting", rel.tag);
                    quit_app(&ui);
                }
                Err(e) => {
                    log::warn!("update: {e}");
                    ui.set_upd_status(trf!("Update failed: {e}", e = e).into());
                }
            }
        });
    });
}

fn main() -> Result<(), slint::PlatformError> {
    // `Lemrinux --android-app …` is one Android app in its own window (no
    // backend, no tray, no single-instance check).
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some(appwin::ARG) {
        init_log_named(APP_LOG_FILE_NAME);
        let Some(a) = appwin::AppArgs::parse(&args) else {
            log::warn!("app window: bad arguments {args:?}");
            return Ok(());
        };
        return appwin::run(a);
    }
    // Tests run with their own prefs file (LEMRINUX_PREFS) and may run next to the
    // user's Lemrinux; everyone else gets one Lemrinux per user: a second start
    // shows the running one (also when it is hidden in the tray).
    let test_mode = std::env::var_os("LEMRINUX_PREFS").is_some();
    if !test_mode && tray::show_running_instance() {
        return Ok(());
    }
    let background = std::env::args().any(|a| a == tray::BACKGROUND_ARG);
    init_log();
    let selector = slint::BackendSelector::new()
        .backend_name("winit".into())
        .renderer_name("femtovg".into());
    // Frameless glass like the main window. X11 gets the transparent,
    // decoration-free window.
    let selector = selector.with_winit_window_attributes_hook(|attrs| {
        attrs.with_transparent(true).with_decorations(false)
    });
    selector.select()?;
    register_icon_font();

    let ui = AppWindow::new()?;
    ui.global::<Theme>().set_icons(icon_font().into());
    ui.global::<AppInfo>()
        .set_version(env!("CARGO_PKG_VERSION").into());
    ui.set_prefs(prefs::load());
    {
        let weak = ui.as_weak();
        tray::install(move |e| {
            let w = weak.clone();
            let _ = slint::invoke_from_event_loop(move || {
                let Some(ui) = w.upgrade() else { return };
                match e {
                    // In Ghost mode the window cannot be clicked: the tray brings it back.
                    tray::Event::Toggle | tray::Event::Show if ghost::is_on() => {
                        set_ghost(&ui, false)
                    }
                    tray::Event::Toggle if !tray::HIDDEN.load(Relaxed) => hide_to_tray(&ui),
                    tray::Event::Toggle | tray::Event::Show => show_window(&ui),
                    tray::Event::Quit => quit_app(&ui),
                }
            });
        });
        let p = ui.get_prefs();
        let (open, quit) = tray_labels(&p);
        tray::set_icon(p.close_action == "tray", &open, &quit);
        if !test_mode {
            // Keeps the autostart entry pointing at this executable. The
            // toggle shows the real state (desktop settings can disable it);
            // off never writes anything, so a first launch leaves no entry.
            sync_start_with_autostart(&ui);
            if ui.get_prefs().start_with_linux {
                tray::set_autostart(true, false);
            }
        }
        filedrop::install(&ui);
        filewin::install(&ui);
        {
            // Close dialog: act, and with "Remember" keep it as the close action.
            let weak = ui.as_weak();
            ui.on_close_choice(move |act, remember| {
                let Some(ui) = weak.upgrade() else { return };
                ui.set_close_ask(false);
                if remember {
                    let mut p = ui.get_prefs();
                    p.close_action = act.clone();
                    ui.invoke_prefs_changed(p);
                }
                match act.as_str() {
                    "tray" => hide_to_tray(&ui),
                    "quit" => quit_app(&ui),
                    _ => {}
                }
            });
        }
        let weak = ui.as_weak();
        ui.window().on_close_requested(move || {
            if let Some(ui) = weak.upgrade() {
                close_requested(&ui);
            }
            slint::CloseRequestResponse::KeepWindowShown
        });
    }
    lemrinux_core::api::serve(backend::handle);
    let api = Api::new();
    let input = Input::new();
    let touch_on = Arc::new(AtomicBool::new(ui.get_prefs().touch));
    let gestures_on = Arc::new(AtomicBool::new(ui.get_prefs().gestures));
    ui.set_message("Menyiapkan Lemrinux…".into());
    // Test hook: every settings card starts with its explanation open.
    if std::env::var_os("LEMRINUX_INFO_OPEN").is_some() {
        ui.global::<UiTest>().set_info_open(true);
    }
    if std::env::var_os("LEMRINUX_OPEN_SETTINGS").is_some() {
        ui.set_settings_open(true);
    }

    // The in-process API (backend.rs), then a state poll loop.
    {
        let weak = ui.as_weak();
        let api = api.clone();
        std::thread::spawn(move || loop {
            if let Some(mut st) = api.state() {
                apple::overlay(&mut st);
                airplay::overlay(&mut st);
                usbdirect::overlay(&mut st);
                backend::observe(&st);
                let w = weak.clone();
                if slint::invoke_from_event_loop(move || {
                    if let Some(ui) = w.upgrade() {
                        on_state(&ui, &st);
                    }
                })
                .is_err()
                {
                    return;
                }
            }
            std::thread::sleep(Duration::from_millis(400));
        });
    }

    // Callbacks.
    {
        let api = api.clone();
        let weak = ui.as_weak();
        ui.on_start_cast(move || {
            if let Some(ui) = weak.upgrade() {
                // The card opens at step 0 (detect device) at once.
                let airplay = ui.get_mode_link().as_str() == "wireless"
                    && ui.get_flow_kind().as_str() == "usbdirect";
                let picked = ui
                    .get_apple_devices()
                    .iter()
                    .any(|d| d.selected && d.state != "offline");
                if !airplay && !picked {
                    show_toast(
                        &ui,
                        i18n::tr("Pick an iPhone or iPad first. Plug it in with the cable and unlock it; it shows up in the list."),
                    );
                    return;
                }
                if !airplay {
                    ui.set_flow_failed(false);
                    ui.set_flow_step(0);
                    APP.with_borrow_mut(|a| a.flow_started = Some(Instant::now()));
                }
            }
            let a = api.clone();
            std::thread::spawn(move || cast_start(&a));
        });
    }
    {
        let weak = ui.as_weak();
        ui.on_flow_dismiss(move || {
            if let Some(ui) = weak.upgrade() {
                ui.set_flow_step(-1);
                ui.set_flow_failed(false);
            }
        });
    }
    {
        // Apple device list: pick the device Start uses, or forget a saved one.
        let weak = ui.as_weak();
        let api2 = api.clone();
        ui.on_apple_pick(move |id| {
            let Some(ui) = weak.upgrade() else { return };
            let offline = ui
                .get_apple_devices()
                .iter()
                .find(|d| d.id == id)
                .map(|d| (d.state == "offline", d.title.to_string()));
            if let Some((true, name)) = offline {
                let t = trf!("{name} is not connected. Plug in the cable (or join the same Wi-Fi), unlock it, then press Start.", name = name);
                show_toast(&ui, t);
            }
            let a = api2.clone();
            let id = id.to_string();
            std::thread::spawn(move || a.post("/api/device/select", &json!({ "id": id })));
        });
        let api2 = api.clone();
        ui.on_apple_forget(move |id| {
            let a = api2.clone();
            let id = id.to_string();
            std::thread::spawn(move || {
                a.post("/api/device/select", &json!({ "id": id, "forget": true }))
            });
        });
    }
    {
        // AirPlay waiting view: show the distribution's firewall guidance.
        let weak = ui.as_weak();
        ui.on_allow_network(move || {
            let Some(ui) = weak.upgrade() else { return };
            let msg = match drivers::allow_network() {
                Ok(()) => {
                    ui.set_firewall_blocked(false);
                    String::new()
                }
                Err(e) => tr_backend(&e),
            };
            ui.set_firewall_msg(msg.into());
        });
    }
    {
        // The ready view's button when the device needs something first.
        let weak = ui.as_weak();
        ui.on_need_fix(move || {
            let Some(ui) = weak.upgrade() else { return };
            match ui.get_device_need().as_str() {
                "mode" => {
                    ui.set_chooser_cancelable(true);
                    open_chooser(&ui);
                }
                // usbmuxd: its hint and install command are in Settings.
                "service" => {
                    ui.set_settings_open(true);
                    ui.invoke_settings_toggled(true);
                }
                _ => {
                    ui.set_settings_open(true);
                    ui.invoke_settings_toggled(true);
                }
            }
        });
    }
    {
        let weak = ui.as_weak();
        let api = api.clone();
        ui.on_sheet_answer(move |yes| {
            let Some(ui) = weak.upgrade() else { return };
            let kind = APP.with_borrow_mut(|a| a.sheet.take()).unwrap_or_default();
            if kind == "busy" {
                APP.with_borrow_mut(|a| a.sheet = Some(kind));
                return; // no buttons while the change runs
            }
            ui.set_sheet_open(false);
            if !yes {
                return;
            }
            if kind == "mi-input" {
                if let Some(sh) = APP.with_borrow(|a| a.android.clone()) {
                    sh.open_developer_options();
                }
            } else if kind == "restart" {
                show_toast(&ui, i18n::tr("Restarting the Lemrinux service…"));
                let api = api.clone();
                std::thread::spawn(move || api.post_slow("/api/app/restart", &json!({}), 20));
            }
        });
    }
    {
        let api = api.clone();
        ui.on_stop_cast(move || {
            let a = api.clone();
            std::thread::spawn(move || cast_stop(&a));
        });
    }
    {
        let api = api.clone();
        let weak = ui.as_weak();
        ui.on_restart(move || {
            if let Some(ui) = weak.upgrade() {
                show_toast(&ui, i18n::tr("Restarting the connection…"));
            }
            let a = api.clone();
            std::thread::spawn(move || {
                if apple::in_use() {
                    apple::engine().stop();
                    if apple::start() {
                        return;
                    }
                }
                if usbdirect::stop() {
                    usbdirect::start();
                    return;
                }
                a.stop_cast();
                // The backend ignores Start while the old session is still
                // closing (that can take a few seconds): wait until it is
                // gone ("capture" is null), then start again.
                let t0 = Instant::now();
                while t0.elapsed() < Duration::from_secs(15) {
                    match a.state() {
                        Some(st) if st.get("capture").is_none_or(Value::is_null) => break,
                        _ => std::thread::sleep(Duration::from_millis(250)),
                    }
                }
                std::thread::sleep(Duration::from_millis(300));
                a.start_cast();
            });
        });
    }
    {
        let weak = ui.as_weak();
        let (t, g) = (touch_on.clone(), gestures_on.clone());
        LAST_PREFS.with_borrow_mut(|l| *l = Some(ui.get_prefs()));
        ui.on_prefs_changed(move |mut p| {
            let last = LAST_PREFS
                .with_borrow(|l| l.clone())
                .unwrap_or_else(|| p.clone());
            // Video profile logic (phase A5), then store for the device.
            devprofiles::normalize(&last, &mut p);
            if p.start_with_linux != last.start_with_linux && !test_mode {
                tray::set_autostart(p.start_with_linux, true);
            }
            let (open, quit) = tray_labels(&p);
            tray::set_icon(
                p.close_action == "tray" || tray::HIDDEN.load(Relaxed),
                &open,
                &quit,
            );
            let android_changed = devprofiles::picture_of(&p) != devprofiles::picture_of(&last)
                || p.android_profile != last.android_profile;
            LAST_PREFS.with_borrow_mut(|l| *l = Some(p.clone()));
            if let Some(ui) = weak.upgrade() {
                if ui.get_prefs() != p {
                    ui.set_prefs(p.clone());
                }
                if android_changed {
                    android_store_prefs(&p);
                    refresh_encoder_ui(&ui);
                }
            }
            prefs::save(&p);
            t.store(p.touch, Relaxed);
            g.store(p.gestures, Relaxed);
            if let Some(ui) = weak.upgrade() {
                apply_look(&ui);
                push_audio(&p, ui.get_muted());
                // "Device only" sound and the Android picture options are
                // server start options: restart a running Android session.
                let key = android_key(&p);
                let restart = APP.with_borrow_mut(|a| {
                    let changed = a.android_key.as_deref() != Some(key.as_str());
                    if changed {
                        a.android_key = Some(key);
                    }
                    changed && a.android.is_some()
                });
                if restart {
                    let i = APP.with_borrow(|a| a.android_index);
                    show_toast(&ui, i18n::tr("Applying the Android settings…"));
                    android_start(&ui, i);
                }
                // Only picture settings refit the window. Any other setting
                // (volume, lip sync, theme...) used to shrink a window the
                // user had resized back to the default fit.
                let key = fit_prefs_key(&p);
                APP.with_borrow_mut(|a| {
                    if a.fit_prefs.as_deref() != Some(key.as_str()) {
                        a.fit_prefs = Some(key);
                        a.fitted = None;
                    }
                });
            }
        });
    }
    {
        let weak = ui.as_weak();
        ui.on_settings_toggled(move |open| {
            let Some(ui) = weak.upgrade() else { return };
            if std::env::var_os("LEMRINUX_INPUT_LOG").is_some() {
                log::info!("input: settings-toggled {open}");
            }
            if open && !test_mode {
                sync_start_with_autostart(&ui);
            }
            // The window grows/shrinks frame by frame with the panel slide
            // (see the frame timer), keeping the picture size steady.
            let sf = ui.window().scale_factor();
            let stage = ui.window().size().to_logical(sf).width - ui.get_chrome_w();
            // Same timing as the v2.2.31 Slint animation: 320 ms open, 240 ms close.
            let dur = Duration::from_millis(if open { 320 } else { 240 });
            let to = if open { 1.0 } else { 0.0 };
            let from = ui.get_sp();
            APP.with_borrow_mut(|a| {
                a.slide = Some((from, to, Instant::now(), dur));
                a.hold_stage = Some(stage);
                if let Some((w, h, _)) = a.fitted {
                    a.fitted = Some((w, h, open));
                }
            });
        });
    }
    ui.set_sp(if ui.get_settings_open() { 1.0 } else { 0.0 });
    ui.set_mp(if ui.get_menu_open() { 1.0 } else { 0.0 });
    if ui.get_settings_open() || ui.get_menu_open() {
        // Settings start open: the window is the usual idle stage plus the
        // panel, not the panel squeezed into the default window (the window
        // has no size yet here, so do not measure it).
        APP.with_borrow_mut(|a| a.hold_stage = Some(IDLE_STAGE_W));
    }
    // First screen: the platform selector, unless the user opted in to
    // remembering the platform. On iPhone / iPad the Apple chooser shows at
    // once unless a remembered mode exists (the backend can take a while).
    {
        let p = ui.get_prefs();
        android::set_audio(
            p.audio_out.as_str() != "device",
            p.volume / 100.0,
            ui.get_muted(),
        );
        apple::set_audio(
            p.audio_out.as_str() != "device",
            p.volume / 100.0,
            ui.get_muted(),
        );
        ui.set_hevc_ok(hevc_ok());
        let f = flow::Flow::launch(&p.platform, p.remember_platform, mode_remembered());
        apply_flow(&ui, &f);
        APP.with_borrow_mut(|a| a.flow = Some(f));
        // Widen once the window exists on screen.
        let w = ui.as_weak();
        slint::Timer::single_shot(Duration::from_millis(60), move || {
            if let Some(ui) = w.upgrade() {
                if ui.get_chooser_open() || ui.get_screen().as_str() == "platform" {
                    widen_for_sheet(&ui);
                }
            }
        });
    }
    {
        let weak = ui.as_weak();
        ui.on_choose_platform(move |platform, remember| {
            let Some(ui) = weak.upgrade() else { return };
            let Some(screen) = flow::parse_platform(platform.as_str()) else {
                return;
            };
            let mut p = ui.get_prefs();
            p.platform = platform.clone();
            p.remember_platform = remember;
            set_prefs(&ui, p.clone());
            prefs::save(&p);
            // Before the backend answered, its settings file tells whether
            // the Apple chooser is needed.
            let needs = APP
                .with_borrow(|a| a.apple_needs)
                .unwrap_or_else(|| !mode_remembered());
            let f = APP.with_borrow_mut(|a| {
                let f = a
                    .flow
                    .get_or_insert_with(|| flow::Flow::launch("", false, true));
                f.choose(screen, needs);
                f.clone()
            });
            apply_flow(&ui, &f);
        });
    }
    {
        let weak = ui.as_weak();
        let api = api.clone();
        ui.on_change_platform(move || {
            let Some(ui) = weak.upgrade() else { return };
            // Leave safely: end a running Apple session first.
            if APP.with_borrow(|a| a.streaming)
                || matches!(
                    ui.get_phase().as_str(),
                    "connecting" | "activating" | "streaming"
                )
            {
                let a = api.clone();
                std::thread::spawn(move || cast_stop(&a));
            }
            android_stop(&ui);
            let f = APP.with_borrow_mut(|a| {
                let f = a
                    .flow
                    .get_or_insert_with(|| flow::Flow::launch("", false, true));
                f.back();
                f.clone()
            });
            apply_flow(&ui, &f);
        });
    }
    {
        let weak = ui.as_weak();
        ui.on_android_wifi_device(move |i| {
            if let Some(ui) = weak.upgrade() {
                android_wifi_device(&ui, i);
            }
        });
        let weak = ui.as_weak();
        ui.on_android_wifi_connect(move |addr| {
            if let Some(ui) = weak.upgrade() {
                android_wifi_connect(&ui, addr.to_string());
            }
        });
        let weak = ui.as_weak();
        ui.on_android_wifi_pair(move |addr, code| {
            if let Some(ui) = weak.upgrade() {
                android_wifi_pair(&ui, addr.to_string(), code.to_string());
            }
        });
        let weak = ui.as_weak();
        ui.on_android_wifi_qr(move || {
            if let Some(ui) = weak.upgrade() {
                android_wifi_qr(&ui);
            }
        });
        let weak = ui.as_weak();
        ui.on_install_adb(move || {
            if ADB_INSTALLING.swap(true, Relaxed) {
                return;
            }
            if let Some(ui) = weak.upgrade() {
                ui.set_adb_error("".into());
                ui.set_adb_progress(0.0);
            }
            let weak = weak.clone();
            std::thread::spawn(move || {
                let w = weak.clone();
                let progress = move |done: u64, total: u64| {
                    let f = if total > 0 { done as f32 / total as f32 } else { 0.0 };
                    let w = w.clone();
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(ui) = w.upgrade() {
                            ui.set_adb_progress(f);
                        }
                    });
                };
                let result = android::install_adb(&progress);
                match &result {
                    Ok(p) => log::info!("android: adb installed at {}", p.display()),
                    Err(e) => log::warn!("android: adb install failed: {e}"),
                }
                ADB_INSTALLING.store(false, Relaxed);
                ADB_RETRY.store(true, Relaxed);
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = weak.upgrade() {
                        ui.set_adb_progress(-1.0);
                        if let Err(e) = result {
                            ui.set_adb_error(
                                format!(
                                    "{} ({e})",
                                    i18n::tr("Could not install adb. Check the internet connection and try again.")
                                )
                                .into(),
                            );
                        } else {
                            ui.set_adb_missing(false);
                        }
                    }
                });
            });
        });
        let weak = ui.as_weak();
        ui.on_android_wifi_qr_cancel(move || {
            QR_RUN.fetch_add(1, Relaxed);
            if let Some(ui) = weak.upgrade() {
                ui.set_android_qr_on(false);
            }
        });
    }
    {
        let weak = ui.as_weak();
        ui.on_android_start(move |i| {
            if let Some(ui) = weak.upgrade() {
                APP.with_borrow_mut(|a| a.android_via = None);
                android_start(&ui, i);
            }
        });
        let weak = ui.as_weak();
        ui.on_android_pick(move |i| {
            if let Some(ui) = weak.upgrade() {
                let key = APP.with_borrow(|a| {
                    a.android_list
                        .get(usize::try_from(i).ok()?)
                        .map(|d| d.id.key.clone())
                });
                if let Some(key) = key {
                    APP.with_borrow_mut(|a| a.rail_sel = Some(format!("a:{key}")));
                    rail_refresh(&ui);
                    android_mark_picked(&ui);
                }
            }
        });
        let weak = ui.as_weak();
        ui.on_android_start_via(move |i, via| {
            if let Some(ui) = weak.upgrade() {
                APP.with_borrow_mut(|a| a.android_via = Some(via.as_str() == "wifi"));
                android_start(&ui, i);
            }
        });
        let weak = ui.as_weak();
        ui.on_rail_pick(move |i| {
            if let Some(ui) = weak.upgrade() {
                rail_pick(&ui, i);
            }
        });
        let weak = ui.as_weak();
        ui.on_rail_pop(move |i| {
            if let Some(ui) = weak.upgrade() {
                rail_pop(&ui, i);
            }
        });
        let weak = ui.as_weak();
        ui.on_adding_opened(move || {
            // The window may be as narrow as a phone picture: room for the page.
            if let Some(ui) = weak.upgrade() {
                widen_for_sheet(&ui);
            }
        });
        let weak = ui.as_weak();
        ui.on_files_toggled(move |open| {
            if let Some(ui) = weak.upgrade() {
                if open && !files_show_selected(&ui) {
                    ui.set_drawer_files(false);
                    ui.invoke_panel_toggled(false);
                }
            }
        });
        let weak = ui.as_weak();
        ui.on_panel_toggled(move |_| {
            let Some(ui) = weak.upgrade() else { return };
            // One panel at a time: switching Screen <-> Files keeps it open.
            let open = ui.get_drawer_screen() || ui.get_drawer_files();
            let to = if open { 1.0 } else { 0.0 };
            let from = ui.get_pp();
            if (from - to).abs() < 0.001 {
                return;
            }
            let sf = ui.window().scale_factor();
            let stage = ui.window().size().to_logical(sf).width - ui.get_chrome_w();
            let dur = Duration::from_millis(if open { 320 } else { 240 });
            APP.with_borrow_mut(|a| {
                a.panel_slide = Some((from, to, Instant::now(), dur));
                a.hold_stage = Some(stage);
            });
        });
        let weak = ui.as_weak();
        ui.on_menu_toggled(move |open| {
            let Some(ui) = weak.upgrade() else { return };
            let sf = ui.window().scale_factor();
            let stage = ui.window().size().to_logical(sf).width - ui.get_chrome_w();
            let dur = Duration::from_millis(if open { 320 } else { 240 });
            let from = ui.get_mp();
            APP.with_borrow_mut(|a| {
                a.menu_slide = Some((from, if open { 1.0 } else { 0.0 }, Instant::now(), dur));
                a.hold_stage = Some(stage);
            });
        });
    }
    {
        let weak = ui.as_weak();
        ui.on_android_stop(move || {
            if let Some(ui) = weak.upgrade() {
                android_stop(&ui);
            }
        });
    }
    {
        let weak = ui.as_weak();

        ui.on_android_apps_filter(move |s| {
            if let Some(ui) = weak.upgrade() {
                apps_show(&ui, s.as_str());
            }
        });
        let weak = ui.as_weak();
        ui.on_android_app_launch(move |i, place| {
            if let Some(ui) = weak.upgrade() {
                apps_launch(&ui, i, place.as_str());
            }
        });
        let weak = ui.as_weak();
        ui.on_android_apps_close(move || {
            if let Some(ui) = weak.upgrade() {
                ui.set_android_apps_open(false);
            }
        });
    }
    {
        let weak = ui.as_weak();
        ui.on_android_restart(move || {
            if let Some(ui) = weak.upgrade() {
                let i = APP.with_borrow(|a| a.android_index);
                show_toast(&ui, i18n::tr("Restarting the connection…"));
                android_start(&ui, i);
            }
        });
    }
    start_android_poll(&ui);
    // Test hook: LEMRINUX_DEMO_SETTINGS=1 opens/closes settings every 1.5 s so the
    // slide can be filmed frame by frame.
    let demo = slint::Timer::default();
    if std::env::var_os("LEMRINUX_DEMO_SETTINGS").is_some() {
        let weak = ui.as_weak();
        demo.start(
            slint::TimerMode::Repeated,
            Duration::from_millis(1500),
            move || {
                if let Some(ui) = weak.upgrade() {
                    let open = !ui.get_settings_open();
                    ui.set_settings_open(open);
                    ui.invoke_settings_toggled(open);
                }
            },
        );
    }
    {
        let weak = ui.as_weak();
        let input = input.clone();
        ui.on_action(move |a| {
            let Some(ui) = weak.upgrade() else { return };
            if a.as_str() == "apps" {
                apps_open(&ui);
                return;
            }
            if ui.get_screen().as_str() == "android" {
                if let Some(sh) = android::active() {
                    if sh.action(a.as_str()) {
                        return;
                    }
                }
            }
            // Control Center / Notification Center: press again to close,
            // press the other one to switch (close first, then open).
            if let Some(name) = match a.as_str() {
                "control-center" => Some("control-center"),
                "notifications" => Some("notifications"),
                _ => None,
            } {
                let open = |input: &Input, n: &str| {
                    if n == "control-center" {
                        input.send(Cmd::Stroke(0.92, 0.0, 0.92, 0.62, 12, 16));
                    } else {
                        input.send(Cmd::Stroke(0.22, 0.0, 0.22, 0.62, 12, 16));
                    }
                };
                // Swipe up from the bottom closes either overlay.
                let close = |input: &Input| input.send(Cmd::Stroke(0.5, 0.97, 0.5, 0.25, 12, 16));
                let was = APP
                    .with_borrow(|x| x.panel)
                    .filter(|(_, at)| at.elapsed() < PANEL_TTL)
                    .map(|(n, _)| n);
                match was {
                    Some(p) if p == name => {
                        close(&input);
                        APP.with_borrow_mut(|x| x.panel = None);
                    }
                    Some(_) => {
                        close(&input);
                        APP.with_borrow_mut(|x| x.panel = Some((name, Instant::now())));
                        let input = input.clone();
                        slint::Timer::single_shot(Duration::from_millis(550), move || {
                            open(&input, name)
                        });
                    }
                    None => {
                        open(&input, name);
                        APP.with_borrow_mut(|x| x.panel = Some((name, Instant::now())));
                    }
                }
                return;
            }
            if matches!(
                a.as_str(),
                "swipe-left" | "swipe-right" | "home" | "switcher" | "lock"
            ) {
                APP.with_borrow_mut(|x| x.panel = None);
            }
            match a.as_str() {
                "swipe-left" => input.send(Cmd::Stroke(1.0, 0.5, 0.12, 0.5, 10, 20)),
                "swipe-right" => input.send(Cmd::Stroke(0.0, 0.5, 0.88, 0.5, 10, 20)),
                "home" => input.send(Cmd::Home(1)),
                "switcher" => input.send(Cmd::Home(2)),
                "control-center" => input.send(Cmd::Stroke(0.92, 0.0, 0.92, 0.62, 12, 16)),
                "notifications" => input.send(Cmd::Stroke(0.22, 0.0, 0.22, 0.62, 12, 16)),
                "lock" => input.send(Cmd::Action("lock")),
                "mute" => {
                    let m = !ui.get_muted();
                    ui.set_muted(m);
                    push_audio(&ui.get_prefs(), m);
                }
                "rotate" => {
                    let mut p = ui.get_prefs();
                    p.rotation = match p.rotation.as_str() {
                        "auto" => "90",
                        "90" => "180",
                        "180" => "270",
                        "270" => "0",
                        _ => "auto",
                    }
                    .into();
                    set_prefs(&ui, p.clone());
                    prefs::save(&p);
                    APP.with_borrow_mut(|a| a.fitted = None);
                }
                _ => {}
            }
        });
    }
    {
        let api = api.clone();
        let weak = ui.as_weak();
        ui.on_choose_mode(move |mode, link, remember| {
            APP.with_borrow_mut(|a| a.mode_pending = true);
            let (api, w) = (api.clone(), weak.clone());
            let (mode, link) = (mode.to_string(), link.to_string());
            std::thread::spawn(move || {
                // The backend may still be starting (the chooser shows at
                // launch): wait for it, up to a minute.
                let t0 = Instant::now();
                let mut cur = api.get("/api/connection");
                while cur.is_none() && t0.elapsed() < Duration::from_secs(60) {
                    std::thread::sleep(Duration::from_millis(500));
                    cur = api.get("/api/connection");
                }
                let ok_link = cur.is_some()
                    && (cur
                        .as_ref()
                        .and_then(|c| c.get("link"))
                        .and_then(Value::as_str)
                        == Some(link.as_str())
                        || api
                            .post("/api/connection", &json!({ "link": link }))
                            .is_some());
                // A refused choice answers HTTP 400 (post() gives None). The
                // reply is the whole app state, whose "error" field is
                // usually null: not a failure.
                let failed = !ok_link
                    || api
                        .post(
                            "/api/connection",
                            &json!({ "mode": mode, "remember": remember }),
                        )
                        .is_none();
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = w.upgrade() else { return };
                    APP.with_borrow_mut(|a| {
                        a.mode_pending = false;
                        a.mode_sent = (!failed).then(Instant::now);
                    });
                    if failed {
                        show_toast(&ui, i18n::tr("The mode was not saved, try again."));
                        open_chooser(&ui);
                    }
                });
            });
        });
    }
    {
        // Cable / Wi-Fi from Settings (both modes). The backend ends a
        // running session first.
        let api = api.clone();
        let weak = ui.as_weak();
        ui.on_set_link(move |link| {
            let Some(ui) = weak.upgrade() else { return };
            if ui.get_mode_link() == link {
                return;
            }
            ui.set_mode_link(link.clone());
            show_toast(
                &ui,
                if link.as_str() == "wireless" {
                    i18n::tr("Switching to Wi-Fi…")
                } else {
                    i18n::tr("Switching to the cable…")
                },
            );
            let (api, w) = (api.clone(), weak.clone());
            let link = link.to_string();
            std::thread::spawn(move || {
                let ok = api
                    .post("/api/connection", &json!({ "link": link }))
                    .is_some();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = w.upgrade() {
                        if !ok {
                            show_toast(
                                &ui,
                                i18n::tr("The connection could not be changed, try again."),
                            );
                        }
                    }
                });
            });
        });
    }
    {
        let weak = ui.as_weak();
        ui.on_save_passcode(move |code| {
            if let Some(ui) = weak.upgrade() {
                passcode_query(&ui, Some(code.to_string()));
            }
        });
    }
    {
        ui.set_upd_channel_own(
            match lemrinux_core::update::Channel::of(&updater::current_version()) {
                lemrinux_core::update::Channel::Beta => "beta",
                lemrinux_core::update::Channel::Stable => "stable",
            }
            .into(),
        );
        let weak = ui.as_weak();
        ui.on_update_action(move |a: slint::SharedString| {
            let Some(ui) = weak.upgrade() else { return };
            match a.as_str() {
                "check" => update_check(&ui, true),
                "store" => open_release_page(lemrinux_core::update::RELEASES_PAGE),
                "install" => update_install(&ui),
                "notes" => {
                    let page =
                        UPDATE_OFFER.with_borrow(|o| o.as_ref().map(|(r, _)| r.page.clone()));
                    open_release_page(
                        &page.unwrap_or_else(|| lemrinux_core::update::RELEASES_PAGE.into()),
                    );
                }
                _ => {}
            }
        });
        // Startup check: a few seconds after start so it never slows the
        // first screen; never in tests (LEMRINUX_PREFS) unless a test feed is set.
        let feed_test = std::env::var_os("LEMRINUX_UPDATE_FEED").is_some();
        if ui.get_prefs().update_check && (!test_mode || feed_test) {
            let weak = ui.as_weak();
            slint::Timer::single_shot(
                Duration::from_secs(if feed_test { 1 } else { 8 }),
                move || {
                    if let Some(ui) = weak.upgrade() {
                        update_check(&ui, false);
                    }
                },
            );
        }
    }
    {
        let api = api.clone();
        let weak = ui.as_weak();
        ui.on_driver_action(move |a: slint::SharedString| {
            if matches!(a.as_str(), "restore" | "bind" | "removefilter") {
                return;
            }
            if a.as_str() == "mode" {
                if let Some(ui) = weak.upgrade() {
                    ui.set_chooser_cancelable(true);
                    open_chooser(&ui);
                }
                return;
            }
            if a.as_str() == "platform" {
                if let Some(ui) = weak.upgrade() {
                    ui.invoke_change_platform();
                }
                return;
            }
            if a.as_str() == "logs" {
                // The log folder in the file manager, for bug reports.
                let _ = std::fs::create_dir_all(lemrinux_core::log_dir());
                let dir = updater::visible_log_dir();
                let _ = open_external(&dir.to_string_lossy());
                return;
            }
            if let Some(ui) = weak.upgrade() {
                show_toast(
                    &ui,
                    if a.as_str() == "wifi" {
                        i18n::tr("Setting up Wi-Fi…")
                    } else {
                        i18n::tr("Checking drivers…")
                    },
                );
            }
            let (api, w) = (api.clone(), weak.clone());
            let a = a.to_string();
            std::thread::spawn(move || {
                let r = if a == "wifi" {
                    Some(apple::prepare_wifi())
                } else {
                    api.get("/api/drivers")
                };
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = w.upgrade() else { return };
                    let Some(r) = r else {
                        show_toast(&ui, i18n::tr("The backend did not answer."));
                        return;
                    };
                    if a == "wifi" {
                        let ok = r.get("ok").and_then(Value::as_bool).unwrap_or(false);
                        let msg = r
                            .get("message")
                            .and_then(Value::as_str)
                            .map(|m| tr_backend(m))
                            .unwrap_or_else(|| {
                                if ok {
                                    i18n::tr("Wi-Fi is ready. You can unplug the cable.")
                                } else {
                                    i18n::tr("Wi-Fi could not be set up.")
                                }
                            });
                        show_toast(&ui, msg);
                    } else {
                        let t = drivers_summary(&r);
                        APP.with_borrow_mut(|x| x.drivers_text = Some(t));
                        show_toast(&ui, i18n::tr("Drivers checked."));
                    }
                });
            });
        });
    }

    // The picture is drawn by Slint, so its touch area sends pointer events
    // to the video view. The view's own callback closes overlays, focuses
    // keys and forwards to the phone.
    {
        ui.on_video_pointer(move |kind, u, v, button| {
            let Some(e) = video::pointer_event(kind.as_str(), u, v, button) else {
                return;
            };
            APP.with_borrow(|a| {
                if let Some(v) = a.view.as_ref() {
                    v.dispatch_pointer(e);
                }
            });
        });
        ui.on_video_scroll(move |dx, dy, ctrl, u, v| {
            let Some(e) = video::scroll_event(dx, dy, ctrl, u, v) else {
                return;
            };
            APP.with_borrow(|a| {
                if let Some(v) = a.view.as_ref() {
                    v.dispatch_pointer(e);
                }
            });
        });
    }

    // Frameless window: move, resize, minimise, maximise, close.
    {
        let weak = ui.as_weak();
        let last_drag = std::cell::Cell::new(None::<Instant>);
        ui.on_window_action(move |a| {
            use slint::winit_030::winit::window::ResizeDirection as R;
            let Some(ui) = weak.upgrade() else { return };
            if std::env::var_os("LEMRINUX_INPUT_LOG").is_some() {
                log::info!("input: window-action {a}");
            }
            let w = ui.window();
            match a.as_str() {
                "close" => close_requested(&ui),
                "min" => w.set_minimized(true),
                "max" if is_full() => {}
                "max" => w.set_maximized(!w.is_maximized()),
                "fullscreen" => {
                    if !is_full() {
                        let was_max = w.is_maximized();
                        if was_max {
                            w.set_maximized(false);
                        }
                        if let Some((x, y, mw, mh)) = monitor_rect(w) {
                            let (pos, size) = (w.position(), w.size());
                            APP.with_borrow_mut(|a| a.full_restore = Some((pos, size, was_max)));
                            w.set_position(slint::PhysicalPosition::new(x, y));
                            // One pixel taller than the monitor: a GL window that
                            // exactly covers it is switched by the driver to an
                            // opaque full-screen mode that stayed after leaving
                            // (no glass, grey window, until a restart).
                            w.set_size(slint::PhysicalSize::new(mw, mh + 1));
                        }
                    } else if let Some((pos, size, was_max)) =
                        APP.with_borrow_mut(|a| a.full_restore.take())
                    {
                        w.set_position(pos);
                        w.set_size(size);
                        if was_max {
                            w.set_maximized(true);
                        }
                    }
                    ui.set_fullscreen(is_full());
                    // Our own fullscreen toggle does not look like a WM-driven
                    // change to the timer below, so re-apply the backdrop here:
                    // full screen is solid with no blur, leaving it restores
                    // the rounded glass.
                    APP.with_borrow_mut(|a| a.backdrop = None);
                    apply_look(&ui);
                    // Leaving full screen: fit the window to the picture again.
                    APP.with_borrow_mut(|a| {
                        a.fitted = None;
                    });
                }
                "drag" if is_full() => {}
                "drag" => {
                    // Second press within 400 ms = double-click: maximise / restore.
                    let now = Instant::now();
                    if last_drag
                        .get()
                        .map(|t| now - t < Duration::from_millis(400))
                        .unwrap_or(false)
                    {
                        last_drag.set(None);
                        w.set_maximized(!w.is_maximized());
                    } else {
                        last_drag.set(Some(now));
                        if primary_button_down() {
                            w.with_winit_window(|ww| ww.drag_window());
                            drop_grab_after_wm_move(&ui);
                        }
                    }
                }
                r if r.starts_with("resize-") => {
                    let dir = match &r[7..] {
                        "n" => R::North,
                        "s" => R::South,
                        "w" => R::West,
                        "e" => R::East,
                        "nw" => R::NorthWest,
                        "ne" => R::NorthEast,
                        "sw" => R::SouthWest,
                        _ => R::SouthEast,
                    };
                    if primary_button_down() {
                        w.with_winit_window(|ww| ww.drag_resize_window(dir));
                        drop_grab_after_wm_move(&ui);
                    }
                }
                _ => {}
            }
        });
    }

    // PC keyboard to Android (Settings › PC keyboard).
    {
        // Android Ctrl+C / Ctrl+X: the phone's clipboard comes back here.
        let weak = ui.as_weak();
        lemrinux_android::mirror::on_device_clipboard(move |text| {
            let msg = if text.is_empty() {
                i18n::tr("Nothing was copied on the phone.")
            } else if set_pc_clipboard_text(&text) {
                i18n::tr("Copied from the phone. Paste it on the PC with Ctrl+V.")
            } else {
                phone_clipboard_failed_text()
            };
            let _ = weak.upgrade_in_event_loop(move |ui| show_toast(&ui, msg));
        });
    }
    {
        let weak = ui.as_weak();
        let input_keys = input.clone();
        ui.on_key_input(move |text, ctrl, shift, alt| {
            let Some(ui) = weak.upgrade() else {
                return false;
            };
            if !ctrl && !alt && ghost::is_key(&text, &ui.get_prefs().ghost_key) {
                set_ghost(&ui, true);
                return true;
            }
            let android_screen = ui.get_screen().as_str() == "android";
            let keyboard = ui.get_prefs().keyboard;
            let apple_live = !android_screen && APP.with_borrow(|a| a.streaming);
            let typing = keyboard
                && (if android_screen {
                    android::active().is_some()
                } else {
                    apple_live
                });
            if let Some(s) =
                shortcuts::route(android_screen, text.as_str(), ctrl, shift, alt, typing)
            {
                run_shortcut(&ui, &input_keys, s, android_screen, apple_live);
                return true;
            }
            if !keyboard {
                return false;
            }
            if !android_screen {
                // Apple Driver mode: the PC keyboard as a hardware keyboard.
                if !apple_live || ctrl || alt {
                    return false;
                }
                let mut chars = text.chars();
                let (Some(c), None) = (chars.next(), chars.next()) else {
                    return false;
                };
                let Some((usage, shifted)) = shortcuts::hid_usage(c) else {
                    return false;
                };
                let mut usages = Vec::with_capacity(2);
                if shifted {
                    usages.push(shortcuts::HID_SHIFT);
                }
                usages.push(usage);
                input_keys.send(Cmd::Keys(usages));
                return true;
            }
            let Some(sh) = android::active() else {
                return false;
            };
            match android::key_input(text.as_str(), ctrl, shift, alt) {
                android::KeyInput::Send(m) => sh.send(&m),
                android::KeyInput::Paste => {
                    if let Some(t) = pc_clipboard_text() {
                        sh.paste(t);
                    }
                }
                android::KeyInput::Ignore => return false,
            }
            true
        });
    }

    // Frame timer: native view placement, window fitting, stats.
    let timer = slint::Timer::default();
    {
        let weak = ui.as_weak();
        let input = input.clone();
        let (t, g) = (touch_on.clone(), gestures_on.clone());
        let clamped = std::cell::Cell::new(false);
        // Startup: the window is re-centred while its size still settles
        // (fit to the picture), until the user moves it or 3 s pass.
        let centring = std::cell::Cell::new(None::<(Instant, slint::PhysicalPosition)>);
        if std::env::var_os("LEMRINUX_PERF").is_some() {
            perf::install(&ui);
        }
        timer.start(slint::TimerMode::Repeated, Duration::from_millis(16), move || {
            let _tick = perf::Tick::new();
            let Some(ui) = weak.upgrade() else { return };
            // The first tick sizes the window for the screen; the settings
            // slide below waits a tick, else it would resize with the old
            // height (seen: the window stayed 900 px high).
            let first = !clamped.replace(true);
            if first {
                clamp_to_work_area(&ui);
                centring.set(Some((Instant::now(), ui.window().position())));
            } else if let Some((at, pos)) = centring.get() {
                let w = ui.window();
                let sliding = APP.with_borrow(|a| {
                    a.slide.is_some() || a.menu_slide.is_some() || a.panel_slide.is_some()
                });
                if at.elapsed() > Duration::from_secs(3) || w.position() != pos {
                    centring.set(None); // settled, or the user moved it
                } else if !sliding {
                    if let Some(wa) = work_area(&ui) {
                        let size = w.size().to_logical(w.scale_factor());
                        let (x, y) = centered(wa, (size.width, size.height));
                        let want = slint::LogicalPosition::new(x, y).to_physical(w.scale_factor());
                        if (want.x - pos.x).abs() > 1 || (want.y - pos.y).abs() > 1 {
                            w.set_position(want);
                            centring.set(Some((at, want)));
                        }
                    }
                }
            }
            // Auto unlock, a moment after the picture started.
            let unlock = APP.with_borrow_mut(|a| {
                let due = a.unlock_at.is_some_and(|at| Instant::now() >= at);
                if due {
                    a.unlock_at = None;
                }
                due
            });
            if unlock && ui.get_phase().as_str() == "streaming" {
                input.send(Cmd::Action("wake"));
                show_toast(&ui, i18n::tr("Unlocking the device…"));
            }
            APP.with_borrow_mut(|a| {
                if a.view.is_none() {
                    let Some(h) = hwnd_of(ui.window()) else { return };
                    match VideoView::new(h.0 as isize) {
                        Ok(v) => {
                            let input = input.clone();
                            let (t, g) = (t.clone(), g.clone());
                            let weak = ui.as_weak();
                            v.on_pointer(move |e| {
                                if matches!(e, PointerEvent::Down(..)) {
                                    // Keys go to the device (and the window's
                                    // shortcuts work) after a click on it.
                                    let weak = weak.clone();
                                    let _ = slint::invoke_from_event_loop(move || {
                                        // A click on the picture may close a
                                        // device overlay: forget it.
                                        APP.with_borrow_mut(|a| a.panel = None);
                                        if let Some(ui) = weak.upgrade() {
                                            ui.invoke_focus_keys();
                                        }
                                    });
                                }
                                // Android: the scrcpy control socket (touch,
                                // scroll, right click = BACK, middle = HOME).
                                if let Some(sh) = android::active() {
                                    if t.load(Relaxed) {
                                        sh.pointer(e, input.rotation.load(Relaxed));
                                    }
                                    return;
                                }
                                match e {
                                PointerEvent::Down(u, v) if t.load(Relaxed) => input.send(Cmd::Down(u, v)),
                                PointerEvent::Move(u, v) if t.load(Relaxed) => input.send(Cmd::Move(u, v)),
                                PointerEvent::Up(u, v) if t.load(Relaxed) => input.send(Cmd::Up(u, v)),
                                PointerEvent::Back if g.load(Relaxed) => input.send(Cmd::Stroke(0.0, 0.5, 0.65, 0.5, 14, 16)),
                                PointerEvent::Wheel(u, v, d) if g.load(Relaxed) => {
                                    let end = (v + 0.12 * d).clamp(0.02, 0.98);
                                    input.send(Cmd::Stroke(u, v, u, end, 5, 10));
                                }
                                PointerEvent::Pinch(u, v, d) if t.load(Relaxed) => {
                                    let input = input.clone();
                                    pinch::zoom(u, v, d, std::sync::Arc::new(move |p, f| input.send(Cmd::Fingers(p, f))));
                                }
                                _ => {}
                                }
                            });
                            {
                                // Paint each decoded picture as soon as it arrives; the 16 ms
                                // timer still presents as a fallback. At most one wake-up is
                                // queued at a time, so a burst of pictures cannot flood the loop.
                                let weak = ui.as_weak();
                                let pending = std::sync::Arc::new(AtomicBool::new(false));
                                v.on_frame(move || {
                                    if pending.swap(true, std::sync::atomic::Ordering::AcqRel) {
                                        return;
                                    }
                                    let weak = weak.clone();
                                    let pending_in = pending.clone();
                                    if slint::invoke_from_event_loop(move || {
                                        pending_in.store(false, std::sync::atomic::Ordering::Release);
                                        let Some(ui) = weak.upgrade() else { return };
                                        APP.with_borrow(|a| {
                                            if let Some(v) = a.view.as_ref() {
                                                crate::video::present_frame(&ui, v);
                                            }
                                        });
                                    })
                                    .is_err()
                                    {
                                        pending.store(false, std::sync::atomic::Ordering::Release);
                                    }
                                });
                            }
                            a.view = Some(v);
                            if a.streaming {
                                start_apple_video(a.view.as_mut().unwrap());
                            } else if let Some(src) = a.android_pending.take() {
                                a.view.as_mut().unwrap().start_source(src);
                            }
                        }
                        Err(e) => {
                            ui.set_message(format!("Video: {e}").into());
                        }
                    }
                }
            });
            if APP.with_borrow(|a| a.backdrop.is_none()) {
                apply_look(&ui);
            }
            let p = ui.get_prefs();
            let sf = ui.window().scale_factor();
            let lw = ui.window().size().width as f32 / sf;
            if (lw < 640.0) != ui.get_compact() {
                ui.set_compact(lw < 640.0);
            }
            let (maxed, full) = (ui.window().is_maximized(), is_full());
            if maxed != ui.get_is_maximized() || full != ui.get_fullscreen() {
                // Window style changed: corners and glass go again.
                APP.with_borrow_mut(|a| a.backdrop = None);
            }
            ui.set_is_maximized(maxed);
            ui.set_fullscreen(full);
            // Settings slide: window width follows the animated chrome so
            // the picture keeps its size; ends when the slide settles.
            // LEMRINUX_SETTINGS_DEMO=1 (tests): open and close Settings every 1.5 s,
            // so the slide can be measured without touching the mouse.
            if std::env::var_os("LEMRINUX_SETTINGS_DEMO").is_some() {
                thread_local!(static DEMO: std::cell::Cell<Option<Instant>> = const { std::cell::Cell::new(None) });
                let due = DEMO.with(|d| {
                    let at = d.get().unwrap_or_else(Instant::now);
                    let due = at.elapsed() >= Duration::from_millis(1500);
                    d.set(Some(if due { Instant::now() } else { at }));
                    due
                });
                if due {
                    let open = !ui.get_settings_open();
                    ui.set_settings_open(open);
                    ui.invoke_settings_toggled(open);
                }
            }
            if std::env::var_os("LEMRINUX_SETTINGS_DEMO").is_some() {
                log::info!(
                    "tick t={} window={lw:.1} stage_w={:.1} chrome={:.1} hold={:?}",
                    DEMO_T0.get_or_init(Instant::now).elapsed().as_millis(),
                    ui.get_stage_w(),
                    ui.get_chrome_w(),
                    APP.with_borrow(|a| a.hold_stage)
                );
            }
            // Settings slide: progress and window width change on the same
            // tick, so the layout never sees a panel wider than the window.
            if let Some((from, to, at, dur)) = APP.with_borrow(|a| a.slide) {
                let k = (at.elapsed().as_secs_f32() / dur.as_secs_f32()).min(1.0);
                ui.set_sp(from + (to - from) * slide_ease(k));
                if k >= 1.0 {
                    APP.with_borrow_mut(|a| a.slide = None);
                }
            }
            // Device menu and side panel: like Settings, the window widens on
            // its right edge on the same tick, and the picture moves over.
            if let Some((from, to, at, dur)) = APP.with_borrow(|a| a.menu_slide) {
                let k = (at.elapsed().as_secs_f32() / dur.as_secs_f32()).min(1.0);
                ui.set_mp(from + (to - from) * slide_ease(k));
                if k >= 1.0 {
                    APP.with_borrow_mut(|a| a.menu_slide = None);
                }
            }
            if let Some((from, to, at, dur)) = APP.with_borrow(|a| a.panel_slide) {
                let k = (at.elapsed().as_secs_f32() / dur.as_secs_f32()).min(1.0);
                ui.set_pp(from + (to - from) * slide_ease(k));
                if k >= 1.0 {
                    APP.with_borrow_mut(|a| a.panel_slide = None);
                }
            }
            if let Some(stage) = APP.with_borrow(|a| a.hold_stage) {
                // Held before the window had a monitor: size it for this screen.
                let stage = if stage == IDLE_STAGE_W {
                    idle_stage_w(&ui)
                } else {
                    stage
                };
                if std::env::var_os("LEMRINUX_STATS_LOG").is_some() {
                    log::info!(
                        "slide window={lw:.1} stage_w={:.1} chrome={:.1} held={stage:.1}",
                        ui.get_stage_w(),
                        ui.get_chrome_w()
                    );
                }
                let chrome = ui.get_chrome_w();
                let target = (stage + chrome).max(MIN_W);
                let mut lh = ui.window().size().height as f32 / sf;
                if let Some((h, at)) = APP.with_borrow(|a| a.start_h) {
                    if at.elapsed() < Duration::from_secs(2) {
                        lh = lh.max(h);
                    }
                }
                if !first && (lw - target).abs() > 0.5 && !ui.window().is_maximized() && !is_full() {
                    let size = LogicalSize::new(target, lh);
                    ui.window().set_size(size);
                    if let Some(wa) = work_area(&ui) {
                        keep_on_screen(&ui, wa, size);
                    }
                }
                let end = 16.0
                    + if ui.get_settings_open() { 368.0 } else { 0.0 }
                    + if ui.get_menu_open() { 216.0 } else { 0.0 }
                    + if ui.get_drawer_screen() || ui.get_drawer_files() { 448.0 } else { 0.0 };
                if (chrome - end).abs() < 0.01 {
                    APP.with_borrow_mut(|a| {
                        a.hold_stage = None;
                        a.fit_set = Some((target, lh));
                    });
                }
            }
            // Labelled dock is ~690 px wide (measured): icons only below that.
            let bar = ui.get_stage_w() < 720.0;
            if bar != ui.get_compact_bar() {
                ui.set_compact_bar(bar);
            }
            let on_apple = ui.get_screen().as_str() == "apple";
            let on_android = ui.get_screen().as_str() == "android";
            if on_android {
                android_tick(&ui);
            }
            APP.with_borrow_mut(|a| {
                // The "Connect a device" page and the close dialog cover the stage: hide the picture meanwhile.
                let streaming = ((a.streaming && on_apple) || (a.android_live && on_android))
                    && !ui.get_adding()
                    && !ui.get_close_ask();
                // scrcpy sends the picture already turned; Apple reports the angle separately.
                let device_rotation = if on_android { 0 } else { a.device_rotation };
                let Some(v) = a.view.as_ref() else { return };
                v.set_crop(p.crop_l as u32, p.crop_t as u32, p.crop_r as u32, p.crop_b as u32);
                v.set_fit(match p.fit.as_str() {
                    "cover" => Fit::Cover,
                    "fill" => Fit::Fill,
                    _ => Fit::Contain,
                });
                // Rotation decision uses the unrotated frame size (read
                // directly: briefly setting rotation 0 let the render thread
                // draw a wrong frame).
                let raw = v.source_size();
                let rot = effective_rotation(&p, raw, device_rotation);
                v.set_rotation(rot);
                input.rotation.store(rot, Relaxed);
                v.set_background(0x000000);
                let (mut x, mut y, mut w, mut h) = (ui.get_stage_x() * sf, ui.get_stage_y() * sf, ui.get_stage_w() * sf, ui.get_stage_h() * sf);
                // Auto-Fit: shrink the native view to the picture itself, so the
                // glass stage shows around it instead of black letterbox bars.
                // Even inset on every side inside the glass stage.
                let inset = PIC_INSET * sf;
                if p.fit != "fill" {
                    x += inset;
                    y += inset;
                    w = (w - 2.0 * inset).max(1.0);
                    h = (h - 2.0 * inset).max(1.0);
                }
                let pic = v.shown_size();
                if p.fit != "cover" && p.fit != "fill" && pic.0 > 0 && pic.1 > 0 && w > 0.0 && h > 0.0 {
                    let aspect = pic.0 as f32 / pic.1 as f32;
                    let (pw, ph) = if w / h > aspect { (h * aspect, h) } else { (w, w / aspect) };
                    x += (w - pw) / 2.0;
                    y += (h - ph) / 2.0;
                    (w, h) = (pw, ph);
                }
                // Toast and tooltip stay visible over the picture.
                let mut holes = Vec::new();
                let px = |v: f32| (v * sf).round() as i32;
                if ui.get_tip_on() {
                    holes.push((px(ui.get_tip_x()), px(ui.get_tip_y()), px(ui.get_tip_w()), px(ui.get_tip_h())));
                }
                if !ui.get_toast().is_empty() {
                    // 36 px high, rising 16 px into place above the dock.
                    let (ww, wh) = (ui.window().size().to_logical(sf).width, ui.window().size().to_logical(sf).height);
                    let tw = ui.get_toast_w();
                    holes.push((px((ww - tw) / 2.0), px(wh - 104.0), px(tw), px(52.0)));
                }
                if !ui.get_transfer().is_empty() {
                    let (ww, wh) = (ui.window().size().to_logical(sf).width, ui.window().size().to_logical(sf).height);
                    let tw = ui.get_transfer_w();
                    holes.push((px((ww - tw) / 2.0), px(wh - 150.0), px(tw), px(40.0)));
                }
                if (ui.get_android_apps_open() && on_android) || ui.get_drop_hover() || ui.get_files_open() {
                    holes.push((
                        px(ui.get_launcher_x()),
                        px(ui.get_launcher_y()),
                        px(ui.get_launcher_w()),
                        px(ui.get_launcher_h()),
                    ));
                }
                v.set_holes(&holes);
                v.set_bounds(x.round() as i32, y.round() as i32, w.round() as i32, h.round() as i32, streaming, ((22.0 - PIC_INSET) * sf).round() as i32);
                // Paint the picture with Slint.
                crate::video::present(&ui, v, sf);
                let shown = v.shown_size();
                if a.fit_prefs.is_none() {
                    a.fit_prefs = Some(fit_prefs_key(&p));
                }
                let free = a.full_restore.is_none() && !ui.window().is_maximized();
                if streaming && p.fit_window && shown.0 > 0 && free {
                    let key = (shown.0, shown.1, ui.get_settings_open());
                    if a.fitted != Some(key) {
                        a.fitted = Some(key);
                        a.fit_set = fit_window(&ui, shown, a.user_scale);
                    } else if a.hold_stage.is_none() {
                        // Not a size Lemrinux set: the user resized the window.
                        // Remember how big they want the picture.
                        let cur = ui.window().size().to_logical(sf);
                        let moved = a.fit_set.map(|(w, h)| (cur.width - w).abs() > 2.0 || (cur.height - h).abs() > 2.0).unwrap_or(false);
                        if moved {
                            if let Some((dw, dh)) = default_fit(&ui, shown) {
                                let cw = ui.get_chrome_w() + 2.0 * PIC_INSET;
                                let ch = ui.get_chrome_h() + 2.0 * PIC_INSET;
                                let k = ((cur.width - cw) / dw).min((cur.height - ch) / dh);
                                if k.is_finite() && k > 0.0 {
                                    a.user_scale = k.clamp(0.2, 4.0);
                                }
                            }
                            a.fit_set = Some((cur.width, cur.height));
                        }
                    }
                }
                // Dot field: ~30 fps, only while there is no picture.
                let minimized = ui.window().is_minimized();
                if !streaming && ui.get_dots_on() && !minimized && !tray::HIDDEN.load(Relaxed) {
                    // 30 fps. Each change costs ~2 window draws (Slint's frame throttle redraws at
                    // the monitor's rate while a redraw is pending), so every tick would double it.
                    let fresh = a.dots_at.map(|t| t.elapsed() >= Duration::from_millis(30)).unwrap_or(true);
                    // Frozen while another window has focus (B-60): OBS / TikTok LIVE Studio Game
                    // Capture binds to whichever swap chain presents first, and a moving dot field
                    // made that the whole OpenGL window instead of the picture. Also saves CPU.
                    let focused = ui.window().with_winit_window(|w| w.has_focus()).unwrap_or(true);
                    if fresh && (focused || a.dots.is_none()) {
                        a.dots_at = Some(Instant::now());
                        let t = START.with(|s| s.elapsed().as_secs_f32());
                        let mouse = ui.get_stage_hover().then(|| (ui.get_stage_mouse_x(), ui.get_stage_mouse_y()));
                        let dark = a.dark;
                        let dots = a.dots.get_or_insert_with(dots::Dots::new);
                        if let Some(m) = dots.render(ui.get_stage_w(), ui.get_stage_h(), sf, t, mouse, dark) {
                            ui.set_dots_tiles(m);
                        }
                    }
                } else if a.dots.take().is_some() {
                    ui.set_dots_tiles(slint::ModelRc::default());
                }
                let due = a.meter_at.map(|t| t.elapsed() >= Duration::from_secs(1)).unwrap_or(true);
                if due {
                    a.meter_at = Some(Instant::now());
                    let s = v.stats();
                    // Apple: the backend says "streaming" but no frame came (B-56).
                    // Say what to do instead of an empty window, and log it.
                    if streaming && s.width > 0 {
                        a.live_since = None;
                    } else if let Some(t) = a.live_since.filter(|t| streaming && !on_android && t.elapsed() > Duration::from_secs(10)) {
                        a.live_since = None;
                        log::warn!("apple: no picture {:.0} s after streaming started (decoded {:.1} fps, hardware {})", t.elapsed().as_secs_f32(), s.decoded_fps, s.hardware);
                        let msg = i18n::tr("No picture from the iPhone/iPad yet. Unlock the device and press Restart. If it stays empty, send the logs (Settings › About › Open log folder).");
                        show_toast(&ui, msg.to_string());
                    }
                    if streaming && s.width > 0 && std::env::var_os("LEMRINUX_STATS_LOG").is_some() {
                        // Measuring frame pacing (tests): once a second, to the log.
                        log::info!("stats decoded={:.1} presented={:.1} dropped_total={}", s.decoded_fps, s.presented_fps, s.replaced);
                    }
                    if streaming && s.width > 0 {
                        // Android: sound latency (queue + output) next to the video numbers.
                        let sound = a
                            .android
                            .as_ref()
                            .filter(|_| on_android)
                            .and_then(|sh| sh.audio_ms())
                            .map(|ms| format!("  ·  {} {ms} ms", i18n::tr("sound")))
                            .unwrap_or_default();
                        ui.set_stats_line(format!("{}×{}  ·  {:.0} fps  ·  {:.1} Mbps  ·  decode {:.1} ms{sound}", s.width, s.height, s.presented_fps.min(s.decoded_fps), s.mbps, s.decode_ms).into());
                        ui.set_stats_full(
                            format!(
                                "Resolusi      {}×{}\nDecode        {:.1} fps ({})\nTampil        {:.1} fps\nTerlewat      {}\nDecode frame  {:.1} ms\nBitrate       {:.1} Mbps",
                                s.width,
                                s.height,
                                s.decoded_fps,
                                if s.hardware { "GPU" } else { "CPU" },
                                s.presented_fps,
                                s.replaced,
                                s.decode_ms,
                                s.mbps
                            )
                            .into(),
                        );
                    } else {
                        ui.set_stats_line("".into());
                        ui.set_stats_full("—".into());
                    }
                }
            });
        });
    }

    // Follow the desktop theme while "System" is selected.
    let theme_timer = slint::Timer::default();
    {
        let weak = ui.as_weak();
        theme_timer.start(
            slint::TimerMode::Repeated,
            Duration::from_secs(2),
            move || {
                if let Some(ui) = weak.upgrade() {
                    if ui.get_prefs().theme.as_str() == "system"
                        && system_dark() != APP.with_borrow(|a| a.dark)
                    {
                        apply_look(&ui);
                    }
                }
            },
        );
    }

    apply_look(&ui);
    // "Start with Linux" (--background): into the tray when "Close to the
    // tray" is on, else minimised. The window exists once the loop runs.
    let start_timer = slint::Timer::default();
    if background {
        let weak = ui.as_weak();
        let tries = std::cell::Cell::new(0);
        start_timer.start(
            slint::TimerMode::Repeated,
            Duration::from_millis(15),
            move || {
                let Some(ui) = weak.upgrade() else { return };
                if tries.get() >= 1000 {
                    return; // done
                }
                tries.set(tries.get() + 1);
                if hwnd_of(ui.window()).is_none() && tries.get() < 200 {
                    return;
                }
                if ui.get_prefs().close_action == "tray" {
                    hide_to_tray(&ui);
                } else {
                    ui.window().set_minimized(true);
                }
                tries.set(1000);
            },
        );
    }
    // Until quit: the window may be hidden in the tray.
    let r = ui.show().and_then(|_| slint::run_event_loop_until_quit());
    drop(start_timer);
    tray::set_icon(false, "", "");
    let _ = ui.hide();
    APP.with_borrow_mut(|a| a.view = None);
    cast_stop_all();
    stop_own_adb_server();
    r
}

#[cfg(test)]
mod icon_font_tests {
    /// Every PUA code point the Slint UI uses for an icon (also kept in
    /// `scripts/build-icon-font.mjs`).
    const USED: [u16; 70] = [
        0xE700, 0xE701, 0xE70A, 0xE70D, 0xE70E, 0xE710, 0xE711, 0xE713, 0xE714, 0xE71A,
        0xE71B, 0xE71D, 0xE722, 0xE72A, 0xE72B, 0xE72C, 0xE72E, 0xE73E, 0xE73F, 0xE740,
        0xE74A, 0xE74D, 0xE74F, 0xE765, 0xE767, 0xE768, 0xE76B, 0xE76C, 0xE777, 0xE790,
        0xE7A8, 0xE7AD, 0xE7B8, 0xE7BA, 0xE7C3, 0xE7E8, 0xE7F4, 0xE80F, 0xE83D, 0xE88E,
        0xE895, 0xE896, 0xE898, 0xE8A0, 0xE8A5, 0xE8A7, 0xE8A9, 0xE8AB, 0xE8B7, 0xE8BB,
        0xE8D6, 0xE8D7, 0xE8EA, 0xE8F4, 0xE90F, 0xE921, 0xE922, 0xE923, 0xE92E, 0xE945,
        0xE946, 0xE993, 0xE995, 0xE9D9, 0xE9E9, 0xEA8F, 0xEB9F, 0xED14, 0xEDA2, 0xF012,
    ];

    fn u16be(b: &[u8], at: usize) -> u16 {
        u16::from_be_bytes([b[at], b[at + 1]])
    }
    fn u32be(b: &[u8], at: usize) -> u32 {
        u32::from_be_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
    }

    fn table<'a>(font: &'a [u8], tag: &[u8; 4]) -> &'a [u8] {
        for i in 0..u16be(font, 4) as usize {
            let r = 12 + i * 16;
            if &font[r..r + 4] == tag {
                let off = u32be(font, r + 8) as usize;
                let len = u32be(font, r + 12) as usize;
                return &font[off..off + len];
            }
        }
        panic!("no {} table", String::from_utf8_lossy(tag));
    }

    fn glyph(cmap: &[u8], cp: u16) -> u16 {
        let rec = 4;
        let off = u32be(cmap, rec + 4) as usize;
        assert_eq!(u16be(cmap, off), 4, "format 4 cmap");
        let segs = u16be(cmap, off + 6) as usize / 2;
        let end = off + 14;
        let start = end + segs * 2 + 2;
        let delta = start + segs * 2;
        let range = delta + segs * 2;
        for i in 0..segs {
            let s = u16be(cmap, start + i * 2);
            let e = u16be(cmap, end + i * 2);
            if (s..=e).contains(&cp) {
                let d = u16be(cmap, delta + i * 2);
                let r = u16be(cmap, range + i * 2);
                if r == 0 {
                    return cp.wrapping_add(d);
                }
                let g = u16be(cmap, range + i * 2 + r as usize + (cp - s) as usize * 2);
                return if g == 0 { 0 } else { g.wrapping_add(d) };
            }
        }
        0
    }

    #[test]
    fn bundled_icon_font_covers_every_icon_code_point() {
        let font: &[u8] = include_bytes!("../assets/fonts/LemrinuxIcons.ttf");
        assert_eq!(font[..4], 0x0001_0000u32.to_be_bytes(), "TrueType sfnt");
        let cmap = table(font, b"cmap");
        let num_glyphs = u16be(table(font, b"maxp"), 4);
        assert!(num_glyphs > 1000, "expected the full MDI glyph set");
        for cp in USED {
            let g = glyph(cmap, cp);
            assert_ne!(g, 0, "U+{cp:04X} has no glyph");
            assert!(g < num_glyphs, "U+{cp:04X} -> glyph {g} out of range");
        }
        // Key/placeholder code points in the private use area are not icons
        // and must not borrow a glyph from the icon font.
        for cp in [0xF700u16, 0xF701, 0xF703, 0xF704, 0xF70E] {
            assert_eq!(glyph(cmap, cp), 0, "U+{cp:04X} should stay unmapped");
        }
    }
}

/// Serializes tests that read or change environment variables: the process environment
/// is global, so without a lock parallel tests see each other's values (and changing it
/// while another thread reads it is a data race). Poison-tolerant: a failed test must
/// not break the others.
#[cfg(test)]
pub(crate) fn env_lock() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

/// Saves environment variables and restores them on drop (also on panic). Hold
/// [`env_lock`] first, and declare the guard after the lock so variables are restored
/// before the lock is released.
#[cfg(test)]
pub(crate) struct EnvGuard(Vec<(&'static str, Option<std::ffi::OsString>)>);

#[cfg(test)]
impl EnvGuard {
    pub(crate) fn save(keys: &[&'static str]) -> Self {
        Self(keys.iter().map(|k| (*k, std::env::var_os(k))).collect())
    }
}

#[cfg(test)]
impl Drop for EnvGuard {
    fn drop(&mut self) {
        for (k, v) in &self.0 {
            match v {
                Some(v) => std::env::set_var(k, v),
                None => std::env::remove_var(k),
            }
        }
    }
}

#[cfg(test)]
mod launcher_tests {
    use super::*;

    #[test]
    fn tile_letters() {
        assert_eq!(app_letters("Google Maps"), "GM");
        assert_eq!(app_letters("Chrome"), "C");
        assert_eq!(app_letters("  (Beta) app store x"), "BA");
        assert_eq!(app_letters("ñandu"), "Ñ");
        assert_eq!(app_letters(""), "");
    }

    #[test]
    fn tile_colour_is_fixed_per_package() {
        assert_eq!(
            app_tint("com.android.chrome"),
            app_tint("com.android.chrome")
        );
        let hues: std::collections::HashSet<_> = ["a.b", "c.d", "e.f", "g.h", "i.j", "k.l"]
            .iter()
            .map(|p| app_tint(p).as_argb_encoded())
            .collect();
        assert!(hues.len() > 1);
    }
}

#[cfg(test)]
mod window_tests {
    use super::centered;

    #[test]
    fn first_window_opens_in_the_middle_of_the_work_area() {
        // 2560 x 1392 work area (taskbar at the bottom), 1024 x 1183 window.
        assert_eq!(
            centered((0.0, 0.0, 2560.0, 1392.0), (1024.0, 1183.0)),
            (768.0, 105.0)
        );
        // Second monitor left of the primary one.
        assert_eq!(
            centered((-1920.0, 148.0, 1920.0, 1032.0), (1000.0, 900.0)),
            (-1460.0, 214.0)
        );
        // Never above or left of the work area.
        assert_eq!(
            centered((0.0, 0.0, 800.0, 600.0), (900.0, 700.0)),
            (0.0, 0.0)
        );
    }
}

#[cfg(test)]
mod slide_tests {
    use super::slide_ease;

    #[test]
    fn slide_curve_matches_the_css_bezier() {
        assert!(slide_ease(0.0).abs() < 1e-4);
        assert!((slide_ease(1.0) - 1.0).abs() < 1e-4);
        // Fast start, slow end (ease-out like the Slint curve it replaces).
        assert!(slide_ease(0.25) > 0.6, "{}", slide_ease(0.25));
        let mut last = 0.0;
        for i in 1..=100 {
            let y = slide_ease(i as f32 / 100.0);
            assert!(y >= last - 1e-5, "monotonic at {i}");
            last = y;
        }
    }
}
