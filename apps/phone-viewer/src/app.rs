//! The viewer itself: argument parsing, the window, and the headless mode.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::Arc;
use std::time::{Duration, Instant};

use slint::{ComponentHandle, Image, Rgba8Pixel, SharedPixelBuffer, Timer, TimerMode};

use lemrinux_android::mirror::VideoOptions;
use lemrinux_video::Player;

use crate::source;

slint::include_modules!();

/// Prints to stderr; a viewer has no log file of its own.
struct StderrLog;

impl log::Log for StderrLog {
    fn enabled(&self, m: &log::Metadata) -> bool {
        m.level() <= log::Level::Info
    }

    fn log(&self, r: &log::Record) {
        if self.enabled(r.metadata()) {
            eprintln!("[{}] {}", r.level(), r.args());
        }
    }

    fn flush(&self) {}
}

static LOG: StderrLog = StderrLog;

fn init_log() {
    let _ = log::set_logger(&LOG).map(|()| log::set_max_level(log::LevelFilter::Info));
}

pub fn run() -> Result<(), String> {
    let args = Args::parse()?;
    if args.help {
        print_help();
        return Ok(());
    }
    init_log();
    log::info!(
        "lemrinux-phone-viewer {}",
        env!("CARGO_PKG_VERSION")
    );

    let status = Arc::new(source::Status::default());
    let stop = Arc::new(AtomicBool::new(false));
    let mut player = Player::new()?;
    let mut remote = None;

    if let Some(path) = &args.fixture {
        log::info!("playing the recording {}", path.display());
        let src = source::FixtureSource::new(path.clone(), status.clone(), stop.clone());
        player.start_source(Box::new(src));
    } else {
        let (client, serial, name) = source::connect(args.serial.as_deref())?;
        log::info!("mirroring {name} ({serial})");
        let mut options = VideoOptions::default();
        if let Some(v) = args.max_size {
            options.max_size = v;
        }
        if let Some(v) = args.max_fps {
            options.max_fps = v;
        }
        if let Some(v) = args.bit_rate {
            options.bit_rate = v;
        }
        if args.h265 {
            options.codec = "h265";
        }
        // Back / Home / keyframe need the scrcpy control socket.
        options.control = true;
        let src = source::AndroidSource::new(
            client,
            serial,
            name,
            options,
            status.clone(),
            stop.clone(),
        );
        remote = Some(src.remote());
        player.start_source(Box::new(src));
    }

    if args.headless {
        return headless(&player, &status, &args, &stop);
    }
    window(player, status, stop, remote, &args)
}

fn window(
    player: Player,
    status: Arc<source::Status>,
    stop: Arc<AtomicBool>,
    remote: Option<source::Remote>,
    args: &Args,
) -> Result<(), String> {
    let ui = ViewerWindow::new().map_err(|e| format!("window: {e}"))?;

    let label = match &args.fixture {
        Some(path) => match path.file_name() {
            Some(name) => format!("Recording: {}", name.to_string_lossy()),
            None => format!("Recording: {}", path.display()),
        },
        None => "Android phone".to_string(),
    };
    ui.set_device_text(label.as_str().into());
    ui.set_status_text("Starting…".into());
    ui.set_stats_text("".into());

    if let Some(remote) = remote {
        ui.set_controls_on(true);
        let r = remote.clone();
        ui.on_go_back(move || r.back());
        let r = remote.clone();
        ui.on_go_home(move || r.home());
        let r = remote;
        ui.on_request_keyframe(move || r.reset_video());
    }

    // 15 ms: about 60 looks per second; the decoder replaces pictures the
    // window did not take, so a slow paint never queues frames up.
    let weak = ui.as_weak();
    let status_view = status.clone();
    let mut last_status = String::new();
    let mut last_stats = Instant::now() - Duration::from_secs(1);
    let mut shown: u64 = 0;
    let timer = Timer::default();
    timer.start(
        TimerMode::Repeated,
        Duration::from_millis(15),
        move || {
            let Some(ui) = weak.upgrade() else { return };

            let view = status_view.view();
            let status_text = match view.phase {
                "streaming" => {
                    let name = if view.device.is_empty() {
                        String::new()
                    } else {
                        format!(" · {}", view.device)
                    };
                    let size = view
                        .size
                        .map(|(w, h)| format!(" · {w}×{h}"))
                        .unwrap_or_default();
                    format!("Streaming{name}{size}")
                }
                "connecting" => {
                    if view.device.is_empty() {
                        "Connecting to the phone…".to_string()
                    } else {
                        format!("Connecting to {}…", view.device)
                    }
                }
                "error" => format!("Error: {}", view.error),
                _ => "Starting…".to_string(),
            };
            if status_text != last_status {
                last_status = status_text;
                ui.set_status_text(last_status.as_str().into());
            }

            if let Some(frame) = player.latest() {
                let (w, h) = (frame.width, frame.height);
                let expected = (w as usize)
                    .checked_mul(h as usize)
                    .and_then(|n| n.checked_mul(4));
                if expected == Some(frame.rgba.len()) {
                    let mut buffer = SharedPixelBuffer::<Rgba8Pixel>::new(w, h);
                    buffer.make_mut_bytes().copy_from_slice(&frame.rgba);
                    ui.set_picture(Image::from_rgba8(buffer));
                    if shown == 0 {
                        ui.set_has_picture(true);
                    }
                    shown += 1;
                    player.note_presented();
                    if shown == 1 {
                        log::info!("first picture {w}×{h}");
                    }
                } else {
                    log::warn!("picture {w}×{h} has {} RGBA bytes; dropped", frame.rgba.len());
                }
            }

            if last_stats.elapsed() >= Duration::from_millis(500) {
                last_stats = Instant::now();
                let s = player.stats();
                let text = format!(
                    "{shown} shown · {:.1} decoded fps · {:.1} shown fps · {:.1} ms decode · {:.1} Mbit/s · {} replaced",
                    s.decoded_fps, s.presented_fps, s.decode_ms, s.mbps, s.replaced
                );
                ui.set_stats_text(text.as_str().into());
            }
        },
    );

    ui.show().map_err(|e| format!("window: {e}"))?;
    let quit = args.seconds.map(|seconds| {
        let deadline = Instant::now() + Duration::from_secs_f32(seconds);
        let timer = Timer::default();
        timer.start(TimerMode::Repeated, Duration::from_millis(100), move || {
            if Instant::now() >= deadline {
                let _ = slint::quit_event_loop();
            }
        });
        timer
    });
    slint::run_event_loop().map_err(|e| format!("event loop: {e}"))?;
    stop.store(true, Relaxed);
    log::info!("window closed");
    drop(quit);
    Ok(())
}

fn headless(
    player: &Player,
    status: &source::Status,
    args: &Args,
    stop: &AtomicBool,
) -> Result<(), String> {
    let started = Instant::now();
    let deadline = args
        .seconds
        .map(|s| started + Duration::from_secs_f32(s));
    let mut frames: u64 = 0;
    let mut printed = Instant::now();
    println!("decoding...");
    loop {
        if deadline.is_some_and(|d| Instant::now() >= d) {
            break;
        }
        if args.frames.is_some_and(|n| frames >= n) {
            break;
        }
        match player.wait_frame(Duration::from_millis(200)) {
            Some(frame) => {
                if frames == 0 {
                    println!("first picture {}×{}", frame.width, frame.height);
                }
                frames += 1;
                if printed.elapsed() >= Duration::from_secs(1) {
                    printed = Instant::now();
                    let s = player.stats();
                    println!(
                        "{frames} pictures · {:.1} fps · {:.1} ms · {:.1} Mbit/s · {} replaced",
                        s.decoded_fps, s.decode_ms, s.mbps, s.replaced
                    );
                }
            }
            None => {
                if !player.running() {
                    break;
                }
                if args.frames.is_none()
                    && args.seconds.is_none()
                    && frames == 0
                    && started.elapsed() >= Duration::from_secs(30)
                {
                    return Err("no picture after 30 s".into());
                }
            }
        }
    }
    stop.store(true, Relaxed);
    let elapsed = started.elapsed().as_secs_f32();
    if frames == 0 {
        let view = status.view();
        return Err(format!(
            "no picture decoded ({}: {})",
            view.phase, view.error
        ));
    }
    let s = player.stats();
    println!(
        "done: {frames} pictures in {elapsed:.1} s ({:.1} fps), last {}×{}",
        frames as f32 / elapsed.max(0.001),
        s.width,
        s.height
    );
    Ok(())
}

struct Args {
    fixture: Option<PathBuf>,
    serial: Option<String>,
    headless: bool,
    frames: Option<u64>,
    seconds: Option<f32>,
    max_size: Option<u32>,
    max_fps: Option<u32>,
    bit_rate: Option<u32>,
    h265: bool,
    help: bool,
}

impl Args {
    fn parse() -> Result<Self, String> {
        let mut args = Args {
            fixture: None,
            serial: None,
            headless: false,
            frames: None,
            seconds: None,
            max_size: None,
            max_fps: None,
            bit_rate: None,
            h265: false,
            help: false,
        };
        let mut it = std::env::args().skip(1);
        while let Some(flag) = it.next() {
            match flag.as_str() {
                "--fixture" => {
                    args.fixture = Some(PathBuf::from(value(&mut it, "--fixture")?));
                }
                "--serial" => args.serial = Some(value(&mut it, "--serial")?),
                "--headless" => args.headless = true,
                "--frames" => {
                    args.frames = Some(number(value(&mut it, "--frames")?, "--frames")?)
                }
                "--seconds" => {
                    args.seconds = Some(number(value(&mut it, "--seconds")?, "--seconds")?)
                }
                "--max-size" => {
                    args.max_size = Some(number(value(&mut it, "--max-size")?, "--max-size")?)
                }
                "--max-fps" => {
                    args.max_fps = Some(number(value(&mut it, "--max-fps")?, "--max-fps")?)
                }
                "--bit-rate" => {
                    args.bit_rate = Some(number(value(&mut it, "--bit-rate")?, "--bit-rate")?)
                }
                "--h265" => args.h265 = true,
                "--help" | "-h" => args.help = true,
                other => return Err(format!("unknown option {other:?}; try --help")),
            }
        }
        if args.fixture.is_some() && args.serial.is_some() {
            return Err("use either --fixture or --serial, not both".into());
        }
        if args.seconds.is_some_and(|s| !(s > 0.0)) {
            return Err("--seconds must be greater than zero".into());
        }
        Ok(args)
    }
}

fn value(it: &mut impl Iterator<Item = String>, flag: &str) -> Result<String, String> {
    it.next().ok_or_else(|| format!("{flag} needs a value"))
}

fn number<T: std::str::FromStr>(text: String, flag: &str) -> Result<T, String> {
    text.parse()
        .map_err(|_| format!("{flag}: {text:?} is not a number"))
}

fn print_help() {
    println!(
        "\
lemrinux-phone-viewer {version}

Stage 2 picture test for the Linux port: a phone's video, decoded by system
FFmpeg and shown in a Slint window.

Usage:
  lemrinux-phone-viewer [options]

Source:
  --fixture PATH     loop a recorded .scrcpy stream (no phone needed)
  --serial SERIAL    mirror this phone (default: the first authorized one)

Window:
  --seconds N        close after N seconds
  --max-size N       longest side sent by the phone (default 1920)
  --max-fps N        frame cap (default 60)
  --bit-rate N       bits per second (default 8000000)
  --h265             ask for H.265 instead of H.264

Headless (no window; CI uses this):
  --headless         decode and print statistics only
  --frames N         stop after N pictures
  --seconds N        stop after N seconds

  --help             this text

Examples:
  lemrinux-phone-viewer --fixture apps/desktop/tests/fixtures/android/synthetic-h264-360x640.scrcpy
  lemrinux-phone-viewer --headless --fixture apps/desktop/tests/fixtures/android/synthetic-h264-360x640.scrcpy --frames 30
  lemrinux-phone-viewer --serial R58M123ABC --seconds 20",
        version = env!("CARGO_PKG_VERSION")
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The shared recording used by the desktop tests: 360×640 H.264,
    /// paced by its timestamps and looped by `FixtureSource`.
    #[test]
    fn fixture_decodes_frames() {
        let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../desktop/tests/fixtures/android/synthetic-h264-360x640.scrcpy");
        let status = Arc::new(source::Status::default());
        let stop = Arc::new(AtomicBool::new(false));
        let mut player = Player::new().expect("FFmpeg starts");
        player.start_source(Box::new(source::FixtureSource::new(
            fixture,
            status.clone(),
            stop.clone(),
        )));

        let started = Instant::now();
        let mut frames = 0u32;
        while frames < 5 && started.elapsed() < Duration::from_secs(20) {
            if let Some(f) = player.wait_frame(Duration::from_millis(300)) {
                assert_eq!((f.width, f.height), (360, 640));
                assert_eq!(f.rgba.len(), 360 * 640 * 4);
                frames += 1;
            } else if !player.running() {
                break;
            }
        }
        stop.store(true, Relaxed);
        player.stop();
        assert!(
            frames >= 5,
            "decoded {frames} pictures; state {:?}",
            status.view()
        );
    }
}
