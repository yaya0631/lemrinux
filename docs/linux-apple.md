# Apple devices on Linux (Lemrinux port)

Lemrinux's Apple features run on Linux (developed on Linux Mint XFCE, X11):
Apple Driver mode over USB, Lemrinux Studio over USB (USB Direct) and the AirPlay
receiver over Wi-Fi, using Linux's own stacks:

- **libusb-1.0** for Lemrinux Studio over USB,
- **usbmuxd** (`usbmuxd`, `libimobiledevice-utils`) for Apple Driver mode and pairing,
- **libsecret** (`secret-tool`) for the passcode key,
- **curl** for the Developer Disk Image download,
- **FFmpeg** + **VAAPI** hardware decoding (H.264, and H.265 when the driver offers it)
  with automatic software fallback, plus the receiver in `lemrinux-airplay`, and
- `libplayfair.so` built from the C sources in `LemrinuxDev/resources/native/playfair`.

## Status

| Feature | Status on Linux | How it was checked |
| --- | --- | --- |
| Passcode sealing (`apple.rs`) | Implemented | Unit test with a fake `secret-tool`; depends on an unlocked Secret Service keyring. A saved passcode that cannot be unsealed skips auto-unlock with a warning instead of typing an empty passcode; `secrets.json` is written `0600` |
| DDI download (`ddi.rs`) | Implemented | Unit tests with a fake `curl`; real download endpoints not contacted in CI |
| AirPlay receiver (`lemrinux-airplay`) | Implemented; works end to end with the simulator | Verified on Linux Mint (X11, Intel i965): video, sound, rotation and restart with `airplay_sim.py`. CI replays a recorded H.264 clip through the receiver (`--replay`). No real iPhone/iPad tried |
| Apple Driver mode over USB | Implemented, experimental, **untested on real iOS hardware** | Unit tests against a fake usbmuxd daemon |
| iPhone/iPad Files drawer, uploads and drag-and-drop (`lemrinux-apple::files`) | Implemented, experimental, **untested on real iOS hardware** | Unit tests with a deterministic fake `FilesBackend`/AFC transport: virtual File Sharing app root, HouseArrest/AFC error classification, recursive folder upload, merge/collision naming, skipped special files, per-item failures, fatal stop, cancel cleanup; desktop tests cover iOS guidance, result messages and drop helpers. No physical iPhone/iPad was available |
| Lemrinux Studio over USB (USB Direct) | Implemented, experimental, **untested on real iOS hardware** | Unit tests (`configs_of`, open/claim retries, diagnostic switches, serial/errno mapping) against fake devices; tester switches exist to collect data from a real device (see below) |
| VAAPI hardware decode (`lemrinux-video`) | Implemented (H.264 always; H.265 only with a VAAPI HEVC Main profile) | **VAAPI H.264 confirmed on Linux Mint with an Intel i965 GPU** (`decoder H264 ... VAAPI hardware`, 720p60 AirPlay). That driver did not offer HEVC. CI has no `/dev/dri`, so it only checks the software fallback |
| CPU frame-threaded decode | Implemented (`LEMRINUX_DECODE_THREADS=1` keeps the old single thread) | Measured on Mint (i5-3337U, 4 logical CPUs) with VAAPI disabled on the 1170x2532 60 fps `clip.ts`: default `frame-threaded x4` averaged 54.0 fps decoded / 53.5 fps presented vs 48.4 / 48.4 for `LEMRINUX_DECODE_THREADS=1` (sender paced 1200 frames in 22.5 s = ~53 fps, so not a 60 fps measurement); x2 51.9/51.5, auto x5 51.2/50.6. Latency was not instrumented (theoretical threads-1 frames ≈ 50 ms at x4/60 fps). See `docs/linux-mint-verification-report.md` |

There was no iPhone/iPad available while the Linux port was written. Treat USB Apple
modes as experimental until verified on a real device. The Mint check above used the
simulator for AirPlay, so it proves the receiver and the Linux decode/present path, not
AirPlay against iOS or any USB path.

## Files on iPhone / iPad

The **Files** drawer and drag-and-drop work on iPhone/iPad in **Apple Driver mode** over
the same `usbmuxd` connection as mirroring (see [docs/linux-files.md](linux-files.md) for
the full workflow shared with Android). iOS has no general shared storage for USB tools;
this port uses **File Sharing** (`house_arrest`'s vend-documents service plus AFC):

- `/` is a virtual list of installed apps that share their `Documents` folder
  (`UIFileSharingEnabled`); `/AppName` is that app's `Documents` folder and `/AppName/...`
  is nested inside it. App display names resolve to bundle ids; path separators,
  control characters and outer dots are sanitized, and duplicate names get ` (2)`, ...
  deterministically.
- Inside an app folder, the drawer and dropped batches support recursive folder upload
  with a local pre-scan for file/folder/byte totals, streaming chunks, progress, cancel
  (removes the half-sent remote file), merge-existing-folders, collision-safe naming
  (`name (1)`, `Folder (1)`), skipping symlinks/special files/cycles, continuing past
  per-item failures, stopping on fatal errors, and combined result messages. **Copy to
  PC** saves to `~/Downloads/phonescreen`.
- The app-list root `/` is read-only: Upload, New folder and Delete are disabled there
  and guarded with a message to open an app folder first.
- iOS restrictions have their own explanations (the equivalent of Android's
  `Android/data` note): other app containers and system folders are private to iOS and
  only an app's shared Documents folder can be opened/changed; an app that does not
  share files (`UIFileSharingEnabled` absent, or removed/uninstalled) is named as such;
  a locked/untrusted/disconnected device explains Trust and Apple Driver mode; a write
  denial inside an app folder explains the File Sharing boundary. Dropping at the root or
  picking an app without File Sharing never shows a generic "permission denied".
- **Verification caveat:** there was no physical iPhone/iPad for this work. Everything is
  verified through unit tests and deterministic fake-backend/fixture tests (plus Slint/CI
  compilation); real HouseArrest/AFC behavior on iOS hardware remains to be confirmed.

## Packages

```sh
sudo apt install libsecret-tools usbmuxd libimobiledevice-utils libusb-1.0-0
```

Build dependencies (Rust, `gcc`, `pkg-config`, FFmpeg, X11/Slint libraries) are installed by
`build-linux.sh` and listed in `.github/workflows/linux-app.yml`.

- `libusb-1.0-0` is the runtime library Lemrinux Studio over USB uses (`rusb` talks to the
  device bus through it). `libusb-1.0-0-dev` is only needed to build (the `rusb` crate's
  headers/link file; the `-dev` package pulls in the runtime package).
- `usbmuxd` provides the USB multiplexer daemon the Apple side talks to.
- `libimobiledevice-utils` provides `idevicepair` for Trust.
- `libsecret-tools` provides `secret-tool`, which stores the passcode encryption key in the
  desktop keyring.

### usbmuxd runs on demand

`usbmuxd` is socket-activated: udev starts it when an iPhone/iPad is plugged in and stops it
when the last device is removed. **No `/var/run/usbmuxd` while idle is normal.** Check the
binary rather than the socket:

```sh
dpkg -s usbmuxd | grep Status        # install ok installed
systemctl status usbmuxd --no-pager  # inactive (dead) is normal when idle
```

In that state Lemrinux's driver text says that usbmuxd starts when an iPhone/iPad is plugged
in, and only suggests `sudo apt install usbmuxd` when `/usr/sbin/usbmuxd` is missing. To
prove the daemon works without a phone, run `sudo usbmuxd -f -v` in one terminal: the socket
then exists, and `idevice_id -l` prints nothing without an error.

While no Apple device is on the USB bus, an unreachable usbmuxd does not mark the service as
failed (no warning, no "Needs usbmuxd"). When an Apple device is on the bus and the usbmuxd
connection fails, the Apple screen says "Needs usbmuxd", explains how to install/start it,
and its "Fix usbmuxd" button opens Settings.

## USB permissions (udev rule)

libusb needs raw access to `/dev/bus/usb/...`. Without it the app reports a permission
error naming this rule, in the driver text and when Start is pressed, instead of showing an
empty device list:

```sh
sudo tee /etc/udev/rules.d/39-lemrinux-apple.rules >/dev/null <<'EOF'
SUBSYSTEM=="usb", ATTR{idVendor}=="05ac", TAG+="uaccess"
EOF
sudo udevadm control --reload-rules
sudo udevadm trigger
```

Unplug and replug the cable afterwards. `TAG+="uaccess"` grants the locally logged-in user
of the current seat access to Apple (vendor `05ac`) USB devices.

## Trusting the computer (`idevicepair pair`)

usbmuxd stores one pairing record per device. With the device unlocked and connected:

```sh
idevicepair pair
```

Tap **Trust** on the iPhone/iPad (enter the passcode if asked). Check it with:

```sh
idevicepair validate
```

Lemrinux Studio over USB checks trust through usbmuxd during start-up: it loads the pair
record, opens a lockdown connection, reads `ProductType`, then starts and stops a lockdown
session. If there is no pair record it stops with an "isn't trusted by the device yet"
message; if the device rejects the host it says to run `idevicepair pair` and tap Trust.
The probe retries errors that may clear up by themselves for up to 8 s (300 ms, 600 ms,
1 s, then 2 s between attempts, never past the budget), enough for udev to start usbmuxd
and list a re-enumerated device. Those are a `usbmuxd:` connection error, `DeviceNotFound`,
`NoDevice`, busy, `Connection refused`, or a timeout. Every failed
attempt is logged as `usb direct: trust probe attempt N failed: ...` (with `(retrying)` while
it will try again); other errors, such as a missing pair record, return at once.

A missing pair record is recognized by the absence of `PairRecordData` in usbmuxd's
`ReadPairRecord` answer (the `idevice` crate ignores the `Number` field). The tests run a
fake usbmuxd that answers several `Number` codes without `PairRecordData`; all of them end
as "not trusted". What the real daemon puts in `Number` for a missing record is not confirmed
on hardware, and does not matter to this check as long as no `PairRecordData` is sent.

## Lemrinux Studio over USB (USB Direct)

- The device list comes from libusb (`lemrinux-apple`'s `usbdirect::usb`, backed by
  `rusb`). Only Apple vendor `05ac` devices with product id `12xx` are listed.
- **Plan A (implemented):** usbmuxd keeps running. Lemrinux selects the capture
  configuration only when the device is not already running it, claims only the capture
  interface (class `0xFF`, subclass `0x2A`) and leaves the mux interface (class `0xFF`,
  subclass `0xFE`) to usbmuxd. On stop it sends the disable request (vendor request
  `0x40/0x52`, `wIndex 0`) and does **not** switch the configuration back itself, because a
  `SET_CONFIGURATION` resets the port usbmuxd is using.
- The trust check goes through the usbmuxd socket (Plan A) because usbmuxd owns the
  device's mux interface.
- Whether usbmuxd keeps serving the device after the capture-mode request on real hardware
  is **not yet verified**. If it does not, a Plan B (stopping usbmuxd while capturing) would
  need the pair record, which lives root-only under `/var/lib/lockdown`; that fallback is
  not implemented.
- The stock udev rule resets `bConfigurationValue` to 0 and starts usbmuxd when the device
  (re)enumerates, so the daemon and Lemrinux can race to choose the configuration. Lemrinux
  waits up to 1.5 s for an active configuration, retries open/SET_CONFIGURATION (3 attempts,
  300 ms apart, on busy/no-device/no-configuration errors), then claims the capture
  interface in up to 3 attempts (retrying the whole open/select/claim sequence, 300 ms
  apart, on `EBUSY`/`ENODEV` or when the active configuration changed after the claim). It
  logs the active configuration and whether the usbmuxd socket exists on every attempt.
  That makes a lost race recoverable and visible in the log; it does not prove the race is
  won on real hardware. If it still fails it says `Could not select the capture
  configuration (...)` or `Could not open the capture interface (...)` and asks to unplug
  and retry. The decision logic has unit tests with fake devices.

### Tester diagnostics (USB Direct)

To answer how a real iPhone/iPad and usbmuxd behave after the capture switch (F-01), every
Linux activation logs the device's configuration layout and the active switches:

```text
usb direct: configurations: config 1: if 0 class 0xff/0xfe eps 81,01; if 1 ... | config 2: ...
usb direct: capture config 2 has usbmux interface: false
usb direct: diagnostics: no_config=false skip_trust=false trust_first=false settle_ms=0
```

Environment switches, read once per activation (flags are on for `1`, `true`,
`yes` or `on`, case-insensitive):

| Variable | Effect |
| --- | --- |
| `LEMRINUX_USB_NO_CONFIG=1` | Never select a configuration (`SET_CONFIGURATION`); the post-claim active-configuration check is skipped too |
| `LEMRINUX_USB_SKIP_TRUST=1` | Skip the trust probe through usbmuxd |
| `LEMRINUX_USB_TRUST_FIRST=1` | Prove trust while the device is still in its normal configuration, before the capture-mode request (then skip the later probe; a device found already in capture mode still gets the probe) |
| `LEMRINUX_USB_SETTLE_MS=N` | Wait N ms (clamped to 60 000) after the capture-mode reconnect, before opening the capture configuration; Stop ends the wait at once |

Normal runs need none of them. They exist so one session on real hardware can tell which
step fails when `capture config has usbmux interface: false`.

## AirPlay receiver over Wi-Fi

Build the playfair library from the pinned C sources:

```sh
P=LemrinuxDev/resources/native/playfair
gcc -O2 -fPIC -shared -w -D'__declspec(x)=' -o $P/libplayfair.so \
  $P/{export,playfair,omg_hax,hand_garble,modified_md5,sap_hash}.c
```

`lemrinux-airplay` loads `libplayfair.so`. Its mDNS discovery skips virtual and VPN
interfaces (`docker`, `veth`, `virbr`, `br-`, `lxc`, `tun`, `wg`, `tailscale`).

### Firewall

The AirPlay receiver listens on the LAN. If `ufw` (or another firewall) is active, allow
your local network to reach this computer, for example:

```sh
sudo ufw allow from 192.168.0.0/16 to any
```

(adjust to your subnet; mDNS uses UDP 5353 and the AirPlay mirroring/control ports are TCP).
Without that rule the device will not see Lemrinux in Screen Mirroring.

### Trying the receiver without an iPhone

`LemrinuxDev/tooling/dev/airplay_sim.py` sends an AirPlay stream from this computer.
It needs Python 3 with `av`, `pycryptodome` and `cryptography`:

```sh
python3 -m venv .venv
. .venv/bin/activate
pip install av pycryptodome cryptography
python LemrinuxDev/tooling/dev/airplay_sim.py --host 127.0.0.1 --port 7100 \
  --seconds 20 --fps 60 --audio
```

Without extra options it generates a moving test pattern in Python. That generator is one
thread and cannot produce large frames at 60 fps, so at iPad sizes it, rather than Lemrinux,
is often the limit (F-12). To send a real recording instead, use `--replay FILE` with an
H.264 Annex B file (for example from
`ffmpeg -i clip.mp4 -c copy -bsf:v h264_mp4toannexb -f h264 clip.h264`):

```sh
python LemrinuxDev/tooling/dev/airplay_sim.py --host 127.0.0.1 --port 7100 \
  --replay clip.h264 --audio
```

`--replay` demuxes the file with PyAV, sends the avcC configuration built from the first
SPS/PPS (or from the container extradata), and paces frames by their PTS, falling back to
the frame rate when the file has no timestamps. `--seconds N` limits how much it sends; by
default the whole file is sent. `--size`, `--mbps` and the encoder options only apply to
the generated pattern.

To start the receiver with the app (as a normal user would by choosing Lemrinux Studio +
Wi-Fi), write `settings.json` with `{"connectionMode":"usbdirect","rememberConnectionMode":true,"appleLink":"wireless"}`
in the data folder. The Linux CI does this and replays an 8 s 640x360 30 fps H.264 clip
generated by `ffmpeg`; the smoke test checks the log for `airplay: received`,
`video: first picture 640x360` and (with `LEMRINUX_STATS_LOG=1`) `stats decoded`.

The simulator loads `libplayfair.so` next to the playfair sources (built above) and
defaults to `127.0.0.1:7100`.

The Mint run with the simulator confirmed video, sound, rotation and restart. A real iOS
device, real FairPlay and discovery from a second device were not tested.

## Hardware video decoding (VAAPI)

`lemrinux-video` uses FFmpeg's **VAAPI** hardware decoding for both Android mirroring and
Apple streams:

- The decoder opens the default DRM render node (`/dev/dri/renderD128`, or
  `LEMRINUX_VAAPI_DEVICE=/dev/dri/renderD129` to pick another). It asks the driver through
  libva which profiles it really decodes. **H.264** is tried on the GPU whenever a VAAPI device
  exists; **H.265** is enabled only when the driver reports `VAProfileHEVCMain` with VLD
  decoding, because FFmpeg's CPU H.265 decoder is too slow for smooth mirroring.
- A decoded GPU picture is copied to system memory (NV12) and converted to RGBA with swscale
  as before, so the Slint picture path is unchanged. The stats window shows **GPU** instead of
  **CPU** once frames come from VAAPI.
- If the VAAPI device cannot be opened, or a stream fails to decode on the GPU (unsupported
  profile, driver error), the decoder logs the reason and falls back to FFmpeg's software
  decoder. Software H.264 always works; the fallback never crashes or leaves a black window.
- `hevc_ok()` on Linux asks the same probe, so the Android Smart Encoder only offers H.265
  when the GPU can hardware-decode it, and an iOS H.265-only stream shows a clear message
  to install the VA-API driver.

Drivers (also installed by `build-linux.sh`):

```sh
sudo apt install intel-media-va-driver i965-va-driver mesa-va-drivers   # Intel Gen8+, older Intel, AMD
```

Check the log for `VAAPI: GPU decode available (H.264=..., HEVC Main=...)` or the no-device
message. `vainfo` (package `vainfo`) prints the driver profiles outside Lemrinux.

**Verified on a real GPU (Linux Mint, Intel i965 driver, not in CI):** VAAPI H.264 decode
was active for AirPlay at 1280x720 60 fps (`decoder H264 ... VAAPI hardware`, stats showed
GPU decode). That driver did not offer HEVC, so only H.264 is confirmed there. GitHub's
Ubuntu runner has no `/dev/dri` render node, so CI only proves the no-GPU fallback compiles
and decodes in software; hardware decoding on another GPU or HEVC VAAPI still needs a run
on that machine.

## CPU decoding and AirPlay frame rate

When there is no VAAPI device (or VAAPI falls back for a stream), H.264 is decoded by
FFmpeg with **frame threading** on 2-4 CPU threads, depending on the core count. The log
line shows what FFmpeg actually engaged:

```text
decoder H264 via FFmpeg (h264), CPU, frame-threaded x4
decoder H264 via FFmpeg (h264), VAAPI hardware, single-threaded x1
```

Earlier builds also set `AV_CODEC_FLAG_LOW_DELAY` on the CPU decoder. FFmpeg treats
frame threading as incompatible with that flag (`validate_thread_parameters()` in
`libavcodec/pthread.c`) and silently forces one thread, which capped 2302x1600 AirPlay at
about 30 fps on the CPU. Now only the VAAPI decoder sets `LOW_DELAY`; the CPU decoder does
not. Frame threading keeps `count - 1` frames inside the decoder (three frames, about
50 ms at 60 fps, with four threads), so the count is bounded instead of FFmpeg's automatic
16. `LEMRINUX_DECODE_THREADS` overrides it for measurements: `1` is the old single-threaded
decode, `0` lets FFmpeg choose, `6` or `8` trade decoder delay for throughput.

**Latency trade-off (F-13):** frame threading makes each picture wait for the threads to
finish their frames before it is output: with 4 threads that is 3 frames, about 50 ms at
60 fps. That is why the default is 2-4 threads instead of FFmpeg's automatic count. The old
build ran one thread (`LOW_DELAY` forced it), which gives lower latency but capped the
2302x1600 AirPlay stream at about 30 fps. Set `LEMRINUX_DECODE_THREADS=1` to get the
low-latency single thread back, or `2`/`3` for less delay than the default. On the Mint
i5-3337U (4 logical CPUs) with VAAPI disabled and the 1170x2532 60 fps `clip.ts` clip,
the default `frame-threaded x4` averaged 54.0 fps decoded / 53.5 fps presented vs
48.4 / 48.4 fps for `LEMRINUX_DECODE_THREADS=1` (x2: 51.9/51.5; `=0` auto x5: 51.2/50.6).
The simulator paced 1200 frames in 22.5–23.8 s in CPU mode (50–53 fps offered), so
this is not a full 60 fps measurement; actual CPU latency was not instrumented, only the
theoretical `threads - 1` frames in flight. Details in
`docs/linux-mint-verification-report.md`.

To measure where a stream loses frames, start the app with `LEMRINUX_STATS_LOG=1` (once a second:
`stats decoded=.. presented=.. dropped_total=..`) and `LEMRINUX_PERF=1` (render and timer cost
every 5 s), next to the receiver's `airplay: received .. fps` line. `Decode` (GPU/CPU) and
`Tampil` in the stats window separate decoder throughput from what the Slint window paints.

### Present path (F-11)

On the Mint 720p60 AirPlay run the receiver got 59.9-60.0 fps and the decoder produced
59.5-60.4 fps (`stats decoded`), but only 52-57 fps were painted (`presented`) and
`dropped_total` grew by about 5.5/s, while each render took only about 5.2 ms. The window
painted the newest picture on its 16 ms Slint timer, so when a picture arrived just after a
tick it was replaced by the next one before the timer fired. Now:

- the decoder calls a callback (on the decode thread, outside its frame lock) after every
  published picture; the app turns that into a coalesced `invoke_from_event_loop` wake-up
  (at most one queued) that presents the newest picture immediately. The 16 ms timer stays
  as a fallback, so slow streams still paint;
- quarter turns copy whole rows instead of pixels (180 degrees reverses each source row),
  and the Slint image is filled straight from a shared pixel buffer
  (`Image::from_rgba8_premultiplied`; FFmpeg's RGBA output is opaque, so premultiplied and
  straight RGBA are identical).

The presenter also counts every picture it hands to Slint (`note_presented`). Measured
on Mint (real X11 display, VAAPI, 1170x2532 60 fps `clip.ts`): received 59.4-60.6 fps,
decoded mean 60.5/61.4 fps, presented mean 59.9/60.3 fps (98.4-99.0% of decoded), vs the
pre-F-11 baseline of 52-57 presented at 1280x720; `dropped_total` grew 0.66/s (run 1)
and 0.33/s after startup (run 2) instead of ~5.5/s. Details in
`docs/linux-mint-verification-report.md`.

Software note: CI checks that the CPU decoder opens with frame threading and that the
no-GPU fallback decodes. On Mint with VAAPI disabled, `frame-threaded x4` reached about
54 fps decoded / 53.5 fps presented at 1170x2532 with the sender paced at 22.5 s (53 fps
offered), so a full 60 fps CPU run was not demonstrated on this hardware.

## Data paths

- App data: `$XDG_DATA_HOME/Lemrinux-Next` (default `~/.local/share/Lemrinux-Next`).
- Logs: `.../Lemrinux-Next/logs/lemrinux-next-v25.log`.
- Developer Disk Images: `.../Lemrinux-Next/ddi/<kind>` (`Xcode_iOS_DDI_Personalized` or
  `Xcode_iOS_DDI_Cryptex`); an existing `~/.pymobiledevice3/<kind>` copy is also used.
- Wi-Fi pairing records (`remote_<udid>.plist`): `~/.pymobiledevice3/`.

## Tests

```sh
cargo test -p lemrinux-core -p lemrinux-video -p lemrinux-airplay -p lemrinux-apple
cargo test -p lemrinux-app
python3 -m py_compile LemrinuxDev/tooling/dev/airplay_sim.py
```

The iPhone/iPad Files backend tests in `lemrinux-apple` use a fake `FilesBackend` and do
not touch real iOS hardware; desktop `lemrinux-app` tests cover the iOS error/guidance
and drop result text. No physical iPhone/iPad verification exists for these paths.

On CI, `.github/workflows/linux-app.yml` installs the packages above, builds
`libplayfair.so` and runs those tests on Ubuntu 24.04.
