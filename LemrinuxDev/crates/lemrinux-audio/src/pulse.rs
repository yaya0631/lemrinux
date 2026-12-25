//! Linux output: PulseAudio API (also served by PipeWire on Linux Mint).
//!
//! The stream asks for 48 kHz stereo s16 and lets the server convert to the
//! output format. When the device goes away (headset unplugged) or the server
//! restarts, the output reopens on the new default device.
use std::sync::atomic::Ordering::Relaxed;
use std::sync::{mpsc, Arc};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use libpulse_binding::def::BufferAttr;
use libpulse_binding::sample::{Format, Spec};
use libpulse_binding::stream::Direction;
use libpulse_simple_binding::Simple;

use crate::Shared;

/// 10 ms at 48 kHz.
const FRAMES: usize = 480;
/// Wait before reopening after an output failure.
const RETRY: Duration = Duration::from_millis(300);
/// Bound on the first open so a dead sound server cannot hang the UI.
const START_TIMEOUT: Duration = Duration::from_secs(10);

fn open() -> Result<Simple, String> {
    let spec = Spec { format: Format::S16le, rate: 48_000, channels: 2 };
    // Ask for about 30 ms of server-side queue; the defaults are far longer.
    let attr = BufferAttr {
        maxlength: u32::MAX,
        tlength: (FRAMES * 4 * 3) as u32,
        prebuf: u32::MAX,
        minreq: u32::MAX,
        fragsize: u32::MAX,
    };
    Simple::new(None, "Lemrinux", Direction::Playback, None, "Phone sound", &spec, None, Some(&attr))
        .map_err(|e| format!("PulseAudio: {e}"))
}

/// The parts of a Pulse stream the writer uses; tests substitute a fake.
trait Output {
    fn write(&self, data: &[u8]) -> Result<(), String>;
    fn latency_ms(&self) -> Option<f32>;
}

impl Output for Simple {
    fn write(&self, data: &[u8]) -> Result<(), String> {
        Simple::write(self, data).map_err(|e| format!("{e}"))
    }

    fn latency_ms(&self) -> Option<f32> {
        self.get_latency().ok().map(|l| l.0 as f32 / 1000.0)
    }
}

pub(crate) fn spawn(shared: Arc<Shared>) -> Result<JoinHandle<()>, String> {
    spawn_with(shared, open, START_TIMEOUT, RETRY)
}

fn spawn_with<O: Output + 'static>(
    shared: Arc<Shared>,
    open: impl Fn() -> Result<O, String> + Send + 'static,
    start_timeout: Duration,
    retry: Duration,
) -> Result<JoinHandle<()>, String> {
    let (tx, rx) = mpsc::channel();
    let stopper = shared.clone();
    let thread = thread::Builder::new()
        .name("lemrinux-audio".into())
        .spawn(move || {
            let mut first = Some(tx);
            while !shared.stop.load(Relaxed) {
                match open() {
                    Ok(out) => {
                        if let Some(tx) = first.take() {
                            let _ = tx.send(Ok(()));
                        }
                        shared.running.store(true, Relaxed);
                        if let Some(ms) = out.latency_ms() {
                            shared.output_ms.store(ms.to_bits(), Relaxed);
                        }
                        log::info!("sound: PulseAudio output open");
                        let mut pcm = vec![0i16; crate::samples(FRAMES)];
                        let mut stopped = None;
                        while !shared.stop.load(Relaxed) {
                            shared.render(&mut pcm);
                            let bytes: Vec<u8> =
                                pcm.iter().flat_map(|s| s.to_le_bytes()).collect();
                            if let Err(e) = out.write(&bytes) {
                                stopped = Some(e);
                                break;
                            }
                            if let Some(ms) = out.latency_ms() {
                                shared.output_ms.store(ms.to_bits(), Relaxed);
                            }
                        }
                        drop(out);
                        shared.running.store(false, Relaxed);
                        shared.buf.lock().unwrap().clear();
                        if let Some(e) = stopped {
                            log::warn!("sound: output stopped: {e}");
                        }
                    }
                    Err(e) => {
                        if let Some(tx) = first.take() {
                            let _ = tx.send(Err(e));
                            break;
                        }
                        log::warn!("sound: reopening the output failed: {e}");
                    }
                }
                if !shared.stop.load(Relaxed) {
                    thread::sleep(retry);
                }
            }
            shared.running.store(false, Relaxed);
        })
        .map_err(|e| e.to_string())?;
    match rx.recv_timeout(start_timeout) {
        Ok(Ok(())) => Ok(thread),
        Ok(Err(e)) => {
            let _ = thread.join();
            Err(e)
        }
        Err(_) => {
            // The thread may still open later: make it stop instead of playing on its own.
            stopper.stop.store(true, Relaxed);
            Err("the sound output did not open".into())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize};
    use std::time::Instant;

    struct FakeOut {
        fail: bool,
        writes: Arc<AtomicUsize>,
    }

    impl Output for FakeOut {
        fn write(&self, _data: &[u8]) -> Result<(), String> {
            if self.fail {
                return Err("device gone".into());
            }
            self.writes.fetch_add(1, Relaxed);
            Ok(())
        }

        fn latency_ms(&self) -> Option<f32> {
            Some(23.0)
        }
    }

    fn shared() -> Arc<Shared> {
        Arc::new(Shared {
            buf: std::sync::Mutex::new(crate::buffer::JitterBuffer::default()),
            stop: AtomicBool::new(false),
            volume: AtomicU32::new(1.0f32.to_bits()),
            muted: AtomicBool::new(false),
            running: AtomicBool::new(false),
            output_ms: AtomicU32::new(0),
        })
    }

    #[test]
    fn initial_open_failure_is_reported() {
        let shared = shared();
        let r = spawn_with::<FakeOut>(
            shared.clone(),
            || Err("PulseAudio: Connection refused".into()),
            Duration::from_secs(1),
            Duration::from_millis(1),
        );
        match r {
            Err(e) => assert_eq!(e, "PulseAudio: Connection refused"),
            Ok(_) => panic!("a failed open must fail the start"),
        }
        assert!(!shared.running.load(Relaxed));
        assert!(!shared.stop.load(Relaxed));
    }

    #[test]
    fn slow_open_times_out_and_stops_the_thread() {
        let shared = shared();
        let r = spawn_with::<FakeOut>(
            shared.clone(),
            || {
                thread::sleep(Duration::from_millis(80));
                Err("late".into())
            },
            Duration::from_millis(10),
            Duration::from_millis(1),
        );
        match r {
            Err(e) => assert_eq!(e, "the sound output did not open"),
            Ok(_) => panic!("a blocked open must time out"),
        }
        assert!(shared.stop.load(Relaxed));
        assert!(!shared.running.load(Relaxed));
    }

    fn wait_for_writes(writes: &AtomicUsize) {
        let start = Instant::now();
        while writes.load(Relaxed) == 0 {
            assert!(start.elapsed() < Duration::from_secs(2), "no audio after reopen");
            thread::sleep(Duration::from_millis(1));
        }
    }

    #[test]
    fn write_failure_reopens_and_plays_again() {
        let shared = shared();
        let opens = Arc::new(AtomicUsize::new(0));
        let writes = Arc::new(AtomicUsize::new(0));
        let (o, w) = (opens.clone(), writes.clone());
        let h = match spawn_with(shared.clone(), move || {
            let n = o.fetch_add(1, Relaxed);
            Ok(FakeOut { fail: n == 0, writes: w.clone() })
        }, Duration::from_secs(1), Duration::from_millis(5)) {
            Ok(h) => h,
            Err(e) => panic!("start failed: {e}"),
        };
        wait_for_writes(&writes);
        assert_eq!(opens.load(Relaxed), 2);
        assert!(shared.running.load(Relaxed));
        assert_eq!(f32::from_bits(shared.output_ms.load(Relaxed)), 23.0);
        shared.stop.store(true, Relaxed);
        let _ = h.join();
        assert!(!shared.running.load(Relaxed));
    }

    #[test]
    fn failed_reopen_is_retried_until_the_device_returns() {
        let shared = shared();
        let opens = Arc::new(AtomicUsize::new(0));
        let writes = Arc::new(AtomicUsize::new(0));
        let (o, w) = (opens.clone(), writes.clone());
        let h = match spawn_with::<FakeOut>(shared.clone(), move || {
            let n = o.fetch_add(1, Relaxed);
            match n {
                0 => Ok(FakeOut { fail: true, writes: w.clone() }),
                1 | 2 => Err("no device".into()),
                _ => Ok(FakeOut { fail: false, writes: w.clone() }),
            }
        }, Duration::from_secs(1), Duration::from_millis(5)) {
            Ok(h) => h,
            Err(e) => panic!("start failed: {e}"),
        };
        wait_for_writes(&writes);
        assert_eq!(opens.load(Relaxed), 4);
        assert!(shared.running.load(Relaxed));
        shared.stop.store(true, Relaxed);
        let _ = h.join();
        assert!(!shared.running.load(Relaxed));
    }
}
