# Lemrinux feature inventory (Linux)

Current architecture: native Rust workspace with a Slint UI, one process, no Python
runtime and no web view. This file lists the features that must remain available and
where they live.

## 1. Architecture

| Layer | Where | Notes |
| --- | --- | --- |
| Window, tray, single instance | `apps/desktop/src/main.rs`, `tray.rs` | Slint foster/femtovg window, X11; StatusNotifier tray (`ksni`); single-instance Unix socket |
| Settings & local API | `apps/desktop/src/prefs.rs`, `main.rs`, `lemrinux-core/src/api.rs` | In-process API, XDG config in `~/.config/Lemrinux-Next` |
| Cast orchestration | `apps/desktop/src/apple.rs`, `airplay.rs`, `android.rs` | Picks Apple Driver / Lemrinux Studio / AirPlay / Android |
| Apple mode | `LemrinuxDev/crates/lemrinux-apple` | CoreDevice, RemoteXPC, screen + HID over usbmuxd |
| Lemrinux Studio (USB Direct) | `LemrinuxDev/crates/lemrinux-apple/src/usbdirect` | mux, lockdown, QuickTime-style stream over libusb-1.0 |
| AirPlay receiver | `LemrinuxDev/crates/lemrinux-airplay`, `LemrinuxDev/resources/native/playfair` (C) | mDNS, FairPlay, mirroring stream |
| Picture | `LemrinuxDev/crates/lemrinux-video`, `apps/desktop/src/video.rs`, `aac.rs` | FFmpeg decode, VAAPI hardware acceleration with software fallback, AAC/ELD decode |
| Sound | `LemrinuxDev/crates/lemrinux-audio` | PulseAudio / PipeWire output, jitter buffer, lip sync |
| Android | `LemrinuxDev/crates/lemrinux-android` | Google `adb` host protocol, scrcpy server v5.0.1, files, encoders |
| Platform helpers | `apps/desktop/src/{tray,filepick,filewin,appwin,filedrop,shortcuts,pinch,usbphones,devprofiles,backend,drivers,updater}.rs` | X11 Ghost, xclip/xsel, Tesseract, zenity/kdialog, udev/sysfs, XDG autostart, Linux updater |
| Secrets | `apps/desktop/src/apple.rs` | ChaCha20-Poly1305 sealed passcode with a Secret Service keyring key (`secret-tool`) |

Dependencies: Rust crates in `Cargo.toml`, Slint, FFmpeg, PulseAudio client,
libusb-1.0, usbmuxd/libimobiledevice, libsecret/`secret-tool`, Tesseract, xclip/xsel,
zenity/kdialog, x11rb, ksni, `mdns-sd`, `rusb`, `idevice`, RustCrypto/dalek.

## 2. Feature inventory

**Connection**
- Apple Driver mode (USB + Wi-Fi after setup).
- Lemrinux Studio (USB Direct over libusb-1.0, high bitrate; AirPlay over Wi-Fi).
- Android over USB or Wi-Fi (Google `adb` + scrcpy server).
- Connection chooser with "remember my choice".

**Picture**
- HEVC and H.264.
- Quality presets: best / normal / performance.
- Fit: contain / cover / fill, plus fit window to device.
- Smoothing.
- Rotation: auto, plus Alt+H.
- Un-cropped full-resolution decode.
- Stats in the header.
- FFmpeg decode with VAAPI hardware acceleration and software fallback.

**Input**
- Touch with the mouse.
- Keyboard: HID usages, Ctrl shortcuts.
- Gestures: Home swipe, App Switcher, back with the mouse Back button or Alt+Left, trackpad scroll.
- Control panel with Home, lock, volume, App Switcher, Notification Center and Control Center.
- Alt+U wake and unlock with the passcode (Secret Service keyring + ChaCha20-Poly1305).
- Alt+L lock.
- Alt+V paste from the PC.
- Alt+C copy text from the screen (Tesseract OCR).
- Alt+D stealth dim.
- Alt+R clear copied-text history.

**Audio**
- Audio on this PC or on the device only.
- Volume, lip sync, buffer size (low / normal / high).
- PulseAudio / PipeWire output.

**App**
- Tray and close to tray.
- Always on top.
- Auto start casting.
- Animated dots background.
- ID/EN/ZH/JA UI, language files in `~/.local/share/Lemrinux-Next/lang`.
- Themes: light, dark and system; X11 surfaces stay solid.
- Single instance.
- Restart.
- Support bundle.
- Firewall guidance (mDNS UDP 5353, TCP 7000).
- Start with Linux (XDG autostart).
- In-app updates for AppImage and tarball builds with size/SHA-256 checks.

## 3. Engineering constraints

1. **OBS capture.** The Slint/femtovg window is a normal X11 window; OBS Window Capture
   on X11 captures it directly. Frame pacing is measured rather than assumed.
2. **No driver installation.** Linux uses udev permissions, libusb-1.0 and usbmuxd;
   no kernel driver replacement, catalog signing or service patching exists.
3. **No added runtime.** One Rust binary with system libraries; no Python, no web view.
4. **Honest verification.** Apple hardware-dependent flows are marked
   `[Simulated & Unit-Tested]` until tested on real hardware; results are recorded in
   `docs/linux-port-checklist.md` and `docs/linux-mint-verification-report.md`.
