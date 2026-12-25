# Third-party components used with Lemrinux on Linux

Design references for the Rust window are listed in `LemrinuxDev/docs/rust/THIRD_PARTY.md`.

## System FFmpeg (decode and resample)

- What: Lemrinux links dynamically against the distribution's FFmpeg libraries
  (`libavcodec`, `libavformat`, ``libavutil`, `libswscale`, `libswresample`) for
  H.264 / H.265 decoding through VAAPI or software decoders, and for AAC / AAC-ELD
  decoding in Apple Driver mode and AirPlay. Nothing is bundled in the repository;
  the libraries come from the Linux distribution's packages.
- Ubuntu / Linux Mint packages used by `./build-linux.sh`: `libavcodec-dev`,
  `libavformat-dev`, `libavutil-dev`, `libswscale-dev`, `libswresample-dev` (runtime
  packages: `libavcodec60`, `libavformat60`, `libavutil58`, `libswscale7`,
  `libswresample4`).
- Licence: **LGPL-2.1-or-later** or GPL depending on how the distribution builds
  FFmpeg. The distribution package is used as installed; its licence and source
  information are in the system package metadata (`apt show ffmpeg`). LGPL-2.1+ is
  compatible with Lemrinux's GPL-3.0-or-later.
- Hardware decode uses the VA-API driver packages (`intel-media-va-driver`,
  `i965-va-driver`, `mesa-va-drivers`).

## playfair, in `LemrinuxDev/resources/native/playfair/`

- What: FairPlay key-exchange C code used by the AirPlay receiver (`libplayfair.so`),
  built from the sources in that folder. Loaded at runtime by `lemrinux-airplay`
  from this folder or next to the `Lemrinux` binary.
- Licence: **GPL-3.0** (`LemrinuxDev/resources/native/playfair/LICENSE.md`).

## Test fixtures only (not bundled)

- `LemrinuxDev/resources/native/aac/` keeps the reference AAC-ELD C entry point
  and a developer tool to build `make_eld_fixture` from the Fraunhofer FDK AAC
  encoder 2.0.3 (https://github.com/mstorsjo/fdk-aac, tag v2.0.3, tarball SHA-256
  `e25671cd96b10bad896aa42ab91a695a9e573395262baed4e4a2ff178d6a3a78`) via
  `LemrinuxDev/resources/native/aac/tools/build_fixture_tool.sh`. It generates
  `LemrinuxDev/tooling/dev/fixtures/eld_*.aac`, which are AAC-ELD streams of a
  synthetic signal. No FDK code or binary is part of Lemrinux or its repository.
- `apps/desktop/tests/fixtures/android/synthetic-h264-360x640.scrcpy` is a generated picture
  (colour bars, a moving block, a frame counter) encoded to H.264 with libx264
  through PyAV in the developer venv (`LemrinuxDev/tooling/dev/make_android_fixture.py`) and
  wrapped in the scrcpy v5.0.1 video socket format. It holds no third-party
  content; no x264 code or binary is part of Lemrinux.

## scrcpy server, in `LemrinuxDev/resources/third_party/scrcpy/`

- What: the official scrcpy server (`scrcpy-server-v5.0.1`), pushed to the
  Android device at `/data/local/tmp/scrcpy-server.jar` and run there with
  `app_process`. Lemrinux has its own Rust client (`LemrinuxDev/crates/lemrinux-android`);
  no scrcpy client code or window is used.
- Version: scrcpy **5.0.1**, pinned in `lemrinux_android::scrcpy::SCRCPY_VERSION`.
  The server and the client protocol must match exactly.
- Source: https://github.com/Genymobile/scrcpy/releases/tag/v5.0.1, asset
  `scrcpy-server-v5.0.1` (733,930 bytes).
  - SHA-256 `764eb6f79811d5211fe9df341120882ba9994c7a61b897d7bf3fb662e53bc536`,
    as listed in the release's `SHA256SUMS.txt`.
  - `SHA256SUMS.txt.asc` verified: "Good signature from Romain Vimont", primary key
    `4569 58E8 5A18 5DD5 C2D1 E4E8 0C82 2B29 8461 FA03`.
  - The checksum file, its signature and the licence are kept next to the server.
- Licence: **Apache-2.0** (`LemrinuxDev/resources/third_party/scrcpy/LICENSE`), Copyright (C) 2018 Genymobile,
  Copyright (C) 2018-2026 Romain Vimont. Apache-2.0 is compatible with GPL-3.0.
  Credited in the README, in Settings › About & credits, and in the installed
  `THIRD_PARTY.md` with `third_party/scrcpy/LICENSE`.
- Checked by the Rust test
  `scrcpy::tests::bundled_server_is_present_with_the_pinned_size`.

## Android platform-tools `adb` (downloaded on request)

- What: `adb` and `NOTICE.txt` from Google's Android SDK Platform-Tools for Linux,
  **unmodified**. Lemrinux starts this adb only when no ADB server runs; it never
  stops another program's server. Decision and evidence:
  `LemrinuxDev/docs/android/ADB.md`.
- Version: platform-tools **37.0.1** (`source.properties` `Pkg.Revision=37.0.1`).
  - Source: Google's official platform-tools for Linux
    (https://dl.google.com/android/repository/platform-tools_r37.0.1-linux.zip,
    listed in https://dl.google.com/android/repository/repository2-3.xml).
  - Archive: **9,054,187 bytes**, SHA-256
    `d230f13842f60f782a8645f9c813f8f845bf36089ea7289f28c48f17979313f1`,
    both checked before anything is extracted (`apps/desktop/src/android.rs`
    `install_adb`, constants pinned in `build-linux.sh`).
- Where: no Lemrinux package carries adb. When Android is chosen and no adb is
  found, Lemrinux offers "Install adb": it downloads that Linux platform-tools
  zip, verifies its size and SHA-256, extracts `adb` and `NOTICE.txt`, marks `adb`
  executable (0755) and installs it under
  `~/.local/share/Lemrinux-Next/platform-tools` (`$XDG_DATA_HOME/Lemrinux-Next`).
  System `adb`, an existing Android SDK or `platform-tools/adb` next to the app
  are used when present. The download goes through the shared `curl`-based
  downloader (`crate::updater::download`).
- Licence (audit for B-10, 2026-11-07; a reading of the texts, not legal advice):
  - The platform-tools package comes with the Android SDK License Agreement
    (`package.xml`, `android-sdk-license`). §3.4 forbids redistributing the
    SDK "except to the extent required by applicable third party licenses".
  - §3.5: "Use, reproduction and distribution of components of the SDK
    licensed under an open source software license are governed solely by
    the terms of that open source software license".
  - `NOTICE.txt` lists adb's components (Android Open Source Project, mainly
    Apache-2.0, plus the notices of its libraries). adb is AOSP code
    (`packages/modules/adb`).
  - So redistribution rests on §3.5 and Apache-2.0: ship the files unmodified
    with `NOTICE.txt` and credit them. Apache-2.0 programs can be shipped next
    to a GPL-3.0 program; adb runs as a separate process.
  - The owner decides whether this reading is enough before a public release
    (B-10).
