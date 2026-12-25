# ADR-0001: Native Rust application (Linux)

Status: accepted; platform target is Linux (X11). Branch: `rust-next`.

## Context

Lemrinux is a native Rust application:
- no Python runtime;
- native Slint UI and a single process for the window, protocol clients and audio;
- Linux-native platform integrations (X11, PulseAudio/PipeWire, libusb-1.0, usbmuxd,
  Secret Service, Tesseract, XDG);
- every feature in `AUDIT.md` kept.

## Decision

The Python sidecar and HTTP contract are gone. Everything runs in `lemrinux-app` and
the workspace crates:

- `lemrinux-app` (desktop): Slint UI (femtovg backend, X11), settings, tray via
  StatusNotifier (`ksni`), single-instance Unix socket, X11 Ghost mode, clipboard
  (`xclip`/`xsel`), OCR (`tesseract`), file picker (`zenity`/`kdialog`), updates
  (AppImage / tarball) and orchestration of the crates below.
- `lemrinux-video`: FFmpeg decode with VAAPI hardware acceleration and software
  fallback; frames are presented into the Slint window.
- `lemrinux-audio`: PulseAudio / PipeWire output with an adaptive jitter buffer.
- `lemrinux-core`: shared records, XDG paths, stream framing, NAL conversion, update
  manifest parsing.
- `lemrinux-android`: ADB host-protocol client, device discovery, scrcpy session,
  file browser, package listing, encoder discovery.
- `lemrinux-apple`: usbmuxd client, lockdown/pairing, Apple Driver mode and Lemrinux
  Studio over libusb-1.0.
- `lemrinux-airplay`: mDNS (`mdns-sd`), RTSP, FairPlay via `libplayfair.so`, AES
  decryption and the mirroring stream receiver.

## Consequences

- One process, one binary; size and startup no longer depend on Python or a web view.
- Platform features use the Linux desktop stack, so no driver installation or
  service replacement is needed: USB access is handled by udev permissions and
  libusb-1.0, Apple devices by the distribution's usbmuxd.
- No latency, size or frame-drop claims are made without measurements on the target
  machine; see `docs/linux-mint-verification-report.md` for measured results.
- Apple hardware-dependent flows are verified through simulated usbmuxd/lockdown/
  FairPlay fixtures and unit tests, and the AirPlay pipeline additionally through an
  end-to-end simulator; real iPhone/iPad hardware verification remains pending where
  marked `[Simulated & Unit-Tested]`.
