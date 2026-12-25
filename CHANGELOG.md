# Changelog

Release notes for Lemrinux on Linux are published on the
[Releases](https://github.com/yaya0631/lemrinux/releases) page.

## 2.5.17 (Linux release — 25 December 2026)

Lemrinux 2.5.17 is the first release under the Lemrinux name, with native
Linux packages and the completed Linux desktop port.

### Added

- **Debian package**: `Lemrinux-v2.5.17-Linux.deb` for Ubuntu 24.04 / Linux
  Mint 22.x amd64, with application-menu entry, hicolor icon, dependency
  metadata, documentation, license notices and the X11 blur setup helper.
- **AppImage**: `Lemrinux-v2.5.17-Linux.AppImage`, compatible with Gear Lever
  and other AppImage launchers, bundling `libplayfair.so`, the phone viewer and
  Google's official `adb` platform-tools 37.0.1.
- **Real Liquid Glass backdrop blur**: X11 compositor blur through picom 10+
  (`dual_kawase`, property-gated via 32-bit `_LEMRINUX_BLUR` / KWin
  `_KDE_NET_WM_BLUR_BEHIND_REGION`) with rounded corners, square blur while
  maximised, solid full screen and blur off for Liquid Glass off / 0% clear /
  100% solid states. `lemrinux-setup-blur` installs the picom configuration,
  XDG autostart entry, turns off xfwm4's built-in compositor on XFCE and starts
  picom.
- **Native Linux application**: Rust + Slint window in one process, with no
  Python runtime and no web view.
- **Video pipeline**: FFmpeg decoding with VAAPI hardware acceleration (H.264,
  and H.265 when the driver exposes the profile) and automatic software fallback.
- **Audio**: PulseAudio / PipeWire output with adaptive jitter buffer, lip sync
  and This PC / Device / Both routing.
- **Desktop integration**: X11 Ghost mode, StatusNotifier tray, XDG autostart,
  single-instance Unix socket, X11 clipboard (`xclip` / `xsel`), Tesseract OCR
  and `zenity` / `kdialog` file pickers.
- **Apple on Linux**: `usbmuxd` + `idevicepair` Apple Driver mode, USB screen
  capture over libusb-1.0 and an AirPlay receiver with `libplayfair.so`;
  passcode sealing with ChaCha20-Poly1305 through the Secret Service keyring.
- **Android on Linux**: bundled official `adb` discovery, scrcpy server v5.0.1,
  Wi-Fi mirroring, app windows, file drawer, recursive folder uploads and
  drag-and-drop.
- **Translations**: English, Bahasa Indonesia, Simplified Chinese and Japanese
  built in; additional `.po` files load from the user data directory.
- **Linux documentation**: build and runtime requirements, privacy policy,
  Apple/Android notes and Linux port notes under `docs/`.

### Fixed

- **Wi-Fi frame bursts after packet loss**: the Android video connection and
  Apple Wi-Fi tunnel enable immediate TCP acknowledgements (`TCP_QUICKACK`).
- **Stale iOS version after an update**: the device version is re-read at each
  application start.
- **Personalized mount failures**: already-mounted images are detected before
  mounting, and Wi-Fi recovery requests a new keyframe after 3 seconds without
  a picture.
- **File handling**: file names and risky extensions are checked before copying
  or opening files from a device.

### Verification

- Android USB and Wi-Fi mirroring, input, audio, file drawer and wireless
  pairing verified on a physical Samsung SM-M145F.
- AirPlay receiver verified end to end with the replay simulator (video, audio,
  rotation, reconnect); no physical Apple hardware was available.
- Apple Driver mode and USB Apple capture paths are simulated/unit-tested only.
- Real compositor blur and window-manager interaction verified under
  Xvfb + xfwm4 + picom and on a live X11 desktop. Automated Android fixture,
  AirPlay simulator and X11 compositor/window-manager tests passed on both the
  packaged AppImage and the Debian package.
