# Changelog

Release notes for Lemrinux on Linux are published on the
[Releases](https://github.com/yaya0631/lemrinux/releases) page. Every release
follows the [update and release checklist](docs/updates.md).

## 2.7.0 (Linux release — 27 December 2026)

Lemrinux 2.7.0 brings the Android Files workflow to iPhone and iPad in
Apple Driver mode: browse each File Sharing app's shared `Documents` folder,
copy files to the PC, upload files or whole folder trees, and drop batches
from the desktop with the same collision-safe naming, progress, cancellation
and result reporting as Android. This Apple path is experimental and has been
verified with unit tests and fake backends only, because no physical
iPhone/iPad was available.

### Added

- **iPhone/iPad Files drawer and uploads (experimental)**: the Files drawer
  serves ready iPhone/iPad devices in Apple Driver mode. `/` lists installed
  File Sharing apps (`house_arrest`/AFC; `UIFileSharingEnabled`), each app
  folder is its shared `Documents` folder, and uploads, new folders, delete and
  copy-to-PC work inside an app folder. Recursive folder uploads use a local
  pre-scan for file/folder/byte totals, streaming progress, merge-existing
  folders, collision-safe `name (1)` / `Folder (1)` naming, skipped
  symlinks/special files/cycles, per-item failure continuation, fatal-stop
  handling, cancellation that removes the partial remote file, and combined
  result messages. The app-list root is read-only.
- **iPhone/iPad drag-and-drop batches (experimental)**: dropping files and
  folders with the drawer closed opens the File Sharing app picker once and
  uploads the whole batch recursively into the chosen app, with one progress
  pill and combined result toast. Lemrinux Studio (USB Direct) remains unable
  to send files.
- **iOS restriction guidance**: private app containers, apps without File
  Sharing, locked/untrusted/disconnected devices, read-only app-list root and
  write denials get dedicated explanations instead of generic permission
  errors or Android-specific wording.
- **Shared file/upload model**: common `Entry`, `UploadProgress`,
  `UploadFailure`, `UploadSummary` and `TransferError` types live in
  `lemrinux-core::files`; the Android and Apple backends share them.

### Changed

- The Files drawer is target-aware: Apple devices open at the virtual app-list
  root while Android devices keep `/sdcard`; Apple root actions are disabled
  and guarded, and the Apple rail Files action is enabled only for ready/live
  devices.
- README, `docs/linux-files.md` and `docs/linux-apple.md` document the
  iPhone/iPad workflow, restrictions and the manual hardware test checklist;
  `docs/updates.md` records that older AppImages without embedded update
  information require a one-time manual install.

### Verification

- `cargo test --workspace` and `bash scripts/check-release-metadata.sh v2.7.0`
  pass, and the AppImage, Debian package and portable tarball build with the
  embedded `gh-releases-zsync` update information and matching `.zsync` asset.
- Unit tests and deterministic fake-backend/fixture tests cover the Apple Files
  backend (virtual app root, restriction/error classification, recursion,
  merge/collision naming, skipped items, partial/fatal/cancel) and desktop iOS
  guidance, drop and result messages. **No physical iPhone/iPad verification
  was available**; real HouseArrest/AFC behavior on iOS hardware remains to be
  tested using the manual checklist.

## 2.6.1 (Linux release — 27 December 2026)

Lemrinux 2.6.1 makes the signed APT repository available through an official
one-command installer and public landing page, while keeping the 2.6.0 update
pipeline intact and making AppImages discoverable by Gear Lever and
AppImageUpdate.

### Added

- **One-command APT installer**: `https://yaya0631.github.io/lemrinux/install.sh`
  is published with every release. It checks Ubuntu 24.04 / Linux Mint 22.x
  amd64 support, installs missing `curl`/`gnupg`/`ca-certificates`
  prerequisites, downloads and verifies the archive keyring fingerprint
  (`038E5A343C434A8AA7AD911EC7A0FDD8F0DADA1F`), writes the signed APT source
  and keyring, refreshes APT and installs `lemrinux` in one command. Supports
  `--dry-run` and `--help`.
- **Public landing page**: `https://yaya0631.github.io/lemrinux/` documents the
  one-line install, the standard `sudo apt update && sudo apt install lemrinux`
  workflow, portable release alternatives and repository links.
- **Gear Lever / AppImageUpdate metadata**: AppImages are built with pinned
  official `appimagetool -u` and embed
  `gh-releases-zsync|yaya0631|lemrinux|latest|Lemrinux-*-Linux.AppImage.zsync`.
  Each release publishes `Lemrinux-v<version>-Linux.AppImage.zsync` and includes
  it in `SHA256SUMS`, so Gear Lever and AppImageUpdate detect new releases and
  can perform delta updates.
- **Site publication script**: `scripts/build-site.sh` publishes the landing
  page, installer and signed APT repository together into `gh-pages` during
  tagged releases.

### Changed

- The release workflow now publishes the public site root alongside `/apt/`;
  `scripts/check-release-metadata.sh` validates the installer fingerprint,
  repository URL, APT source consistency and landing page install command.
- README and `docs/updates.md` document the one-command installation and the
  public-site maintenance checklist.

### Verification

- `cargo test --workspace`, `bash scripts/check-release-metadata.sh v2.6.1`,
  release package builds and local site publication with `gpgv` verification
  passed.
- A fresh public `apt-get update` against the signed repository resolves
  `lemrinux` `2.6.1-1`, and `install.sh --dry-run` verifies the live keyring
  fingerprint.
- AppImage verification confirms the embedded
  `gh-releases-zsync|yaya0631|lemrinux|latest|Lemrinux-*-Linux.AppImage.zsync`
  update information and matching `.zsync` hash/size metadata.

## 2.6.0 (Linux release — 26 December 2026)

Lemrinux 2.6.0 turns updates into a complete, signed Linux update pipeline:
Debian packages update through the official Lemrinux APT repository, portable
tarballs ship as a release asset, and tagged releases are built, checksummed
and published by CI with release notes checked against this file.

### Added

- **Signed APT repository**: `https://yaya0631.github.io/lemrinux/apt` with
  `stable` (final releases) and `beta` (prereleases, `NotAutomatic`) suites,
  signed `InRelease`/`Release.gpg` indexes and a dedicated RSA-4096 archive
  signing key. The Debian package installs the repository source list and
  public keyring into `/etc/apt/sources.list.d/lemrinux.sources` and
  `/usr/share/keyrings/lemrinux-archive-keyring.gpg`.
- **In-app Debian updates**: `.deb` installs detect `/usr/lib/lemrinux/Lemrinux`
  and update through `pkexec /usr/lib/lemrinux/lemrinux-apt-update`, which
  runs APT against the signed repository and installs the exact release package
  version for the selected channel (including explicit downgrades when
  switching channels) before Lemrinux restarts.
- **Portable tarball release asset**: `Lemrinux-v2.6.0-Linux.tar.gz` with the
  application, phone viewer, `libplayfair.so`, official `adb`, blur helper,
  desktop entry, icon, documentation and notices. The updater unpacks and
  runs it in the XDG data folder like the existing tarball update path.
- **Release automation**: `.github/workflows/release.yml` validates the
  version/tag/changelog metadata, fetches the pinned official Google `adb`
  platform-tools 37.0.1 on the clean runner, builds the AppImage, `.deb` and
  tarball, writes `Lemrinux-vX.Y.Z-SHA256SUMS`, publishes a GitHub Release with
  notes from `CHANGELOG.md`, and deploys the signed APT repository to
  `gh-pages`.
- **Pinned platform-tools fetch**: `scripts/fetch-platform-tools.sh` verifies
  the official platform-tools archive and extracted `adb`/`NOTICE.txt` by size
  and SHA-256 before packaging; all three release builders and the Linux app
  workflow use it.
- **Version and update policy**: `scripts/check-release-metadata.sh` enforces
  version, Debian changelog, release notes, APT source and signing key
  consistency in CI; `docs/updates.md` records the checklist every future
  change must follow.
- **Tarball builder**: `scripts/build-tarball.sh` produces the portable
  release archive; `scripts/build-apt-repo.sh` builds and signs the APT
  repository from published `.deb` files.

### Changed

- Release parsing in `lemrinux-core` recognizes `-Linux.deb` assets and maps
  SemVer versions to Debian versions (`2.6.0-beta.1` → `2.6.0~beta.1-1`).
- The Debian package now depends on `pkexec` and `ca-certificates`, ships the
  APT update helper/keyring/sources, and cleans its APT lists on purge.
- The Updates settings card explains SHA-256 verification for AppImage/tarball
  downloads and authorized signed-repository updates for Debian packages;
  translated in English, Bahasa Indonesia, Simplified Chinese and Japanese.
- The app-check workflow now runs on `main` instead of the retired `stage3`
  branch; both Linux workflows validate release metadata.

### Verification

- `cargo test --workspace` passed, including new tests for Debian install
  detection, `.deb` asset selection/trust rules and SemVer-to-Debian version
  mapping.
- `bash scripts/check-release-metadata.sh v2.6.0` passed.
- `scripts/build-deb.sh`, `scripts/build-appimage.sh` and
  `scripts/build-tarball.sh` built and self-verified their release assets
  after fetching pinned `adb` platform-tools via
  `scripts/fetch-platform-tools.sh`.
- `scripts/build-apt-repo.sh` generated signed `stable`/`beta` metadata that
  passed `gpgv` against the shipped public keyring.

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
