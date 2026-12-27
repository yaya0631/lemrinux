# Lemrinux

Lemrinux is a native Linux desktop application for mirroring and controlling Android, iPhone and iPad screens over USB or Wi-Fi, created by [yaya0631](https://github.com/yaya0631). It focuses on Linux packaging, X11 desktop integration and real compositor-based backdrop blur.

The application is written in Rust with a Slint interface. Video is decoded with FFmpeg and VAAPI hardware acceleration when available, audio goes through PulseAudio or PipeWire, and the release builds ship as an AppImage, a Debian package and a portable tarball.

## Quick install (Ubuntu 24.04 / Linux Mint 22.x, amd64)

```sh
curl -fsSL https://yaya0631.github.io/lemrinux/install.sh | sudo bash
```

This verifies the signing key, adds the official signed APT repository and installs Lemrinux in one command. After that, standard APT manages the app:

```sh
sudo apt update
sudo apt install lemrinux
sudo apt upgrade lemrinux
```

See [Installation](#installation) for AppImage, tarball and manual `.deb` options.

## Status

| Area | Linux status |
| --- | --- |
| Android USB and Wi-Fi mirroring | Working. Validated on a physical Samsung SM-M145F over both USB and Wi-Fi, including input, audio, app windows, files and wireless pairing with the bundled official `adb` 37.0.1. |
| AirPlay receiver | Working. Tested end to end with the AirPlay simulator on Linux with VAAPI H.264 decode, audio, rotation and reconnect. No physical iPhone or iPad was available for hardware verification. |
| Apple Driver mode and USB screen capture | Experimental. Exercised against mocked `usbmuxd`, `libusb` and CoreDevice services; not verified on physical Apple hardware. The iPhone/iPad Files drawer and drag-and-drop uploads are tested with a deterministic fake File Sharing/AFC backend and fixtures only; no physical iPhone or iPad was available. |
| Compositor backdrop blur | Working on X11 with picom 10+ (`dual_kawase`) and on KDE Plasma through the KWin blur property. Covered by automated Xvfb + xfwm4 + picom regressions and a live X11 check. |

Apple hardware paths are clearly marked as simulated or unit-tested in the technical notes. Linux Android paths and packaging are tested against the real device and automated fixtures.

## Features

- **Android mirroring** over USB or Wi-Fi (Android 5.0+ for USB, Android 11+ for wireless debugging and audio). Uses the bundled official Google `adb` platform-tools and scrcpy server v5.0.1; nothing needs to be installed on the phone.
- **AirPlay receiver** for iPhone and iPad over the local network, including H.264/HEVC streams, audio, rotation and automatic recovery.
- **Apple Driver mode** via `usbmuxd` and `libimobiledevice`, with supported iOS 17+ Developer Mode workflows (experimental on Linux).
- **Video pipeline** based on FFmpeg, with VAAPI hardware decode for H.264 and H.265 when the driver exposes the profile, automatic software fallback and frame-threaded CPU decoding.
- **Audio** through PulseAudio or PipeWire with an adaptive jitter buffer, lip-sync handling, output routing (This PC, Device, Both) and reconnect when the sound server restarts.
- **Native desktop UI** built with Rust and Slint: light/dark/system themes, bundling icon font, X11 Ghost mode, StatusNotifier tray, single-instance socket, XDG autostart and close-to-tray behaviour.
- **Liquid Glass backdrop blur** on X11 through picom, including rounded corners, square blur when maximised, solid full screen and off/clear glass states matching the Windows DWM/Acrylic behaviour.
- **Desktop integration**: Tesseract OCR (`Alt+C`), X11 clipboard through `xclip` or `xsel`, zenity/kdialog file pickers, drag-and-drop uploads and a file drawer for Android internal storage and iPhone/iPad File Sharing app folders.
- **Android files**: recursive folder uploads, collision-safe file naming, copy to `~/Downloads/phonescreen` and progress/cancel handling.
- **iPhone/iPad files (Apple Driver mode, experimental)**: browse File Sharing apps over `house_arrest`/AFC, copy to `~/Downloads/phonescreen`, recursive folder uploads and batched drops with the same progress, collision-safe naming and cancellation behavior as Android, plus clear iOS explanations for private app containers and apps that do not share files. Verified with fake-backend/unit tests only; no physical iPhone/iPad was available.
- **Updates**: GitHub release checks with size and SHA-256 verification; AppImage builds replace themselves atomically, tarballs unpack into the XDG data folder, and Debian packages update through the signed Lemrinux APT repository with administrator authorization. Stable and Beta are separate channels, with release notes from `CHANGELOG.md` shown in the app. See [docs/updates.md](docs/updates.md) for the full update and release process.
- **Translations**: English, Bahasa Indonesia, Simplified Chinese and Japanese built in, with additional `.po` language files loaded from the user data directory.

## Installation

### APT (recommended — Ubuntu 24.04 / Linux Mint 22.x, amd64)

Install Lemrinux and configure its signed APT repository in one command:

```sh
curl -fsSL https://yaya0631.github.io/lemrinux/install.sh | sudo bash
```

To inspect the installer before running it:

```sh
curl -fsSL https://yaya0631.github.io/lemrinux/install.sh -o /tmp/lemrinux-install.sh
less /tmp/lemrinux-install.sh
sudo bash /tmp/lemrinux-install.sh
```

The installer checks OS/architecture support, verifies the archive keyring fingerprint, writes `/usr/share/keyrings/lemrinux-archive-keyring.gpg` and `/etc/apt/sources.list.d/lemrinux.sources`, then runs `apt-get update` and installs `lemrinux`. From then on the app is managed like any other APT package:

```sh
sudo apt update
sudo apt install lemrinux
sudo apt upgrade lemrinux
```

The signed APT repository and landing page are published at [yaya0631.github.io/lemrinux](https://yaya0631.github.io/lemrinux/). Stable releases use the `stable` suite; prereleases live in `beta`, marked `NotAutomatic` so stable installs do not silently switch channels.

### Release downloads

Download the latest release from the [Releases](https://github.com/yaya0631/lemrinux/releases/latest) page.

### AppImage

```sh
chmod +x Lemrinux-v2.7.0-Linux.AppImage
./Lemrinux-v2.7.0-Linux.AppImage
```

The AppImage embeds GitHub release update information (`gh-releases-zsync`) so Gear Lever, AppImageUpdate and similar update clients can discover new releases. Every release also publishes a matching `.AppImage.zsync` asset that Gear Lever and AppImageUpdate use to detect updates and perform delta downloads. The AppImage bundles the application, `libplayfair.so`, the phone viewer, the official `adb` platform-tools, icons, desktop entry and license notices. Install the runtime libraries listed below first.

### Debian package

Also built for Ubuntu 24.04 / Linux Mint 22.x (amd64, FFmpeg 6 libraries). The one-command APT installer above is recommended; a downloaded `.deb` can also be installed directly:

```sh
sudo apt install ./Lemrinux-v2.7.0-Linux.deb
```

The package installs a **Lemrinux** application-menu entry, icon, desktop integration, the blur setup helper, documentation, the signed APT repository source/keyring and the in-app APT update helper. Runtime dependencies are resolved by `apt`; recommended packages cover the optional features such as OCR, Apple device support, file pickers and the X11 blur compositor. Future updates install from the app through the signed repository: stable releases by default, and beta prereleases only when you choose the Beta channel. Once installed, `sudo apt update && sudo apt install lemrinux` and `sudo apt upgrade lemrinux` work with standard APT.

### Portable tarball

```sh
tar -xzf Lemrinux-v2.7.0-Linux.tar.gz
./lemrinux-v2.7.0/usr/bin/Lemrinux
```

The tarball is portable: it includes the application, phone viewer, `libplayfair.so`, official `adb`, blur helper, icon, desktop entry, documentation and license notices. Install the runtime packages below first.

### Runtime packages

The AppImage expects the distribution libraries and helper tools to be present. On Ubuntu 24.04 or Linux Mint 22.x:

```sh
sudo apt install libpulse0 libavcodec60 libavutil58 libswscale7 libswresample4 \
  libfontconfig1 libusb-1.0-0 libgl1 libegl1 \
  libx11-6 libxext6 libxfixes3 libxrender1 libxcursor1 libxi6 libxrandr2 \
  libxkbcommon0 libxkbcommon-x11-0 \
  curl xclip xsel zenity tesseract-ocr tesseract-ocr-eng \
  libsecret-tools usbmuxd libimobiledevice-utils \
  intel-media-va-driver i965-va-driver mesa-va-drivers
```

For real backdrop blur on X11 install picom 10 or newer (`sudo apt install picom`). KDE Plasma uses KWin's own Blur effect; enable it in Desktop Effects.

### Enable X11 backdrop blur

After installing the Debian package, run once in your X11 session:

```sh
lemrinux-setup-blur
```

For the AppImage:

```sh
./Lemrinux-v2.7.0-Linux.AppImage --setup-blur
```

The helper copies the picom configuration to `~/.config/Lemrinux-Next/picom.conf`, installs an XDG autostart entry, turns off xfwm4's built-in compositor on XFCE so picom can own the compositor selection, and starts picom. Log out and back in for autostart to take effect.

## Device setup

### Android

1. Enable **Developer options** and **USB debugging** on the phone.
2. Connect the USB cable and accept the **Allow USB debugging** prompt.
3. Start mirroring from Lemrinux. No app is installed on the phone.

For Wi-Fi on Android 11+, use wireless debugging with a QR code or pairing code. The bundled official `adb` provides the mDNS discovery needed for wireless pairing on Linux Mint/Ubuntu, where the distribution `adb` may be older.

If the device is not listed, check `adb devices` using the bundled `adb` in the AppImage or package, and confirm the phone is unlocked and the debugging prompt was accepted.

### iPhone and iPad

- **AirPlay receiver**: connect the PC and device to the same network, open **Control Center → Screen Mirroring** on the device, and select the receiver shown in Lemrinux. If a firewall is active, allow UDP 5353 and TCP 7000.
- **USB / Apple Driver**: install `usbmuxd` and `libimobiledevice-utils`, add a udev rule for Apple USB devices, and pair the device with `idevicepair pair`. Apple Driver mode on iOS 17+ requires Developer Mode. In that mode the **Files** drawer (and dropped files/folders) can access only apps that enable File Sharing (`UIFileSharingEnabled`, such as VLC or Documents) and only their shared `Documents` folder; other app containers stay private to iOS. This path is verified by simulated/fake-backend tests, not on physical Apple hardware.
- **USB capture** uses `libusb-1.0` directly; this path is experimental on Linux and has only been verified with simulated hardware.

Example udev rule for Apple USB access:

```sh
sudo tee /etc/udev/rules.d/39-lemrinux-apple.rules >/dev/null <<'EOF'
SUBSYSTEM=="usb", ATTR{idVendor}=="05ac", TAG+="uaccess"
EOF
sudo udevadm control --reload-rules
sudo udevadm trigger
```

## Build from source

Install the build dependencies by running the build script once:

```sh
git clone https://github.com/yaya0631/lemrinux.git
cd lemrinux
./build-linux.sh
./target/debug/Lemrinux
```

`build-linux.sh` installs the Rust toolchain, C/C++ compiler, FFmpeg and PulseAudio development libraries, X11/Slint dependencies, Tesseract, USB and imobiledevice packages, Xvfb, and downloads the pinned official Linux `adb` platform-tools. It builds `libplayfair.so`, runs the Linux test suites, builds the application and runs the headless Android fixture smoke test.

Release packages can be built with:

```sh
bash scripts/build-appimage.sh    # dist/Lemrinux-vX.Y.Z-Linux.AppImage and .AppImage.zsync
bash scripts/build-deb.sh         # dist/Lemrinux-vX.Y.Z-Linux.deb
bash scripts/build-tarball.sh     # dist/Lemrinux-vX.Y.Z-Linux.tar.gz
```

All three scripts compile release binaries and build `libplayfair.so` from the bundled C sources. None requires root; the Debian package is assembled with `dpkg-deb --root-owner-group`. AppImage packaging requires `zsyncmake` from the `zsync` package; `scripts/build-appimage.sh` fetches the pinned official `appimagetool` automatically.

Release metadata, changelog notes and APT repository signing/keyring invariants are checked with:

```sh
bash scripts/check-release-metadata.sh
```

The full update pipeline, signing key setup, APT repository layout and mandatory checklist for future changes are documented in [docs/updates.md](docs/updates.md).

### Tests

```sh
cargo check --workspace
cargo test --workspace
```

Headless Android fixture run:

```sh
LEMRINUX_ANDROID_FIXTURE=apps/desktop/tests/fixtures/android/synthetic-h264-360x640.scrcpy \
  target/debug/Lemrinux
```

Real compositor blur and window-manager regressions (require picom 10+, xfwm4, xdotool, ImageMagick and the X11 development headers used by the workflow):

```sh
bash scripts/x11-wm-click-test.sh
bash scripts/x11-app-blur-test.sh
```

AirPlay receiver end-to-end test with the replay simulator:

```sh
python3 -m venv .venv && . .venv/bin/activate
pip install av pycryptodome cryptography
python3 LemrinuxDev/tooling/dev/airplay_sim.py --host 127.0.0.1 --port 7100 \
  --seconds 20 --fps 60 --replay clip.h264 --audio
```

## Project layout

| Path | Contents |
| --- | --- |
| `apps/desktop/` | Desktop application: Slint UI, X11 integration, Android/Apple/AirPlay orchestration, tray, OCR, files and updates. |
| `apps/phone-viewer/` | Standalone Android viewer binary used for fixture and stage checks. |
| `LemrinuxDev/crates/` | Shared Rust crates: core API and XDG paths, Android ADB/scrcpy client, Apple usbmuxd/libusb layer, AirPlay receiver, FFmpeg/VAAPI video and PulseAudio audio. |
| `LemrinuxDev/resources/` | Icons, native C helpers and playfair sources, scrcpy server, translations and third-party notices. |
| `LemrinuxDev/tooling/` | AirPlay replay simulator, Android fixture tools and translation extraction. |
| `docs/` | Linux port notes, update/release process (`docs/updates.md`), file handling notes and the privacy policy. |
| `scripts/` | Build, AppImage, Debian/tarball packaging, APT repository, release validation and X11 compositor test scripts. |

## Privacy

Lemrinux does not require an account and includes no telemetry, analytics or advertising. Video, audio, OCR results and keystrokes stay on the PC and the connected device. Settings live in XDG config directories, logs and downloaded helpers in XDG data directories, and the optional passcode is sealed with ChaCha20-Poly1305 using the desktop Secret Service keyring. See [docs/privacy.html](docs/privacy.html) for the full policy.

## Credits and license

Lemrinux is developed by [yaya0631](https://github.com/yaya0631) and contributors and is released under the **GNU General Public License v3.0** ([LICENSE](LICENSE)).

Third-party components include scrcpy (Apache-2.0), Google Android platform-tools `adb` (Apache-2.0, notice included), FFmpeg (LGPL/GPL depending on the distribution build), PulseAudio client libraries (LGPL), Slint (GPL-3.0), libusb (LGPL-2.1+), usbmuxd/libimobiledevice, Tesseract (Apache-2.0), Rust crates and the Material Design Icons font (Apache-2.0). Full notices are included in the source tree and in the release packages.

Android is a trademark of Google LLC. iPhone, iPad, iOS and AirPlay are trademarks of Apple Inc. Lemrinux is not affiliated with Apple or Google.
