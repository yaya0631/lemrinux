# ADB transport decision

Decision: **use the official Google `adb` server** (Linux `platform-tools`, unmodified)
and talk to it from Rust over the documented ADB host protocol on
`127.0.0.1:5037` (`LemrinuxDev/crates/lemrinux-android/src/adb.rs`). A Rust USB ADB
client is **not** used.

## Evidence

| Point | Google `adb` server + Rust host-protocol client | Rust USB ADB client (e.g. `rusb`) |
| :--- | :--- | :--- |
| USB access | Uses Linux managed ADB USB interfaces and udev permissions (usually `plugdev`/`uaccess`). | Needs its own claim of the ADB USB interface. |
| Other tools | Shares one server with Android Studio, scrcpy and other adb tools. | Two programs cannot claim the same USB interface: a running `adb` server (very common) blocks it, or we block it. |
| Wi-Fi | TCP/IP, Android 11+ pairing, TLS and mDNS are built in. | Must reimplement pairing (SPAKE2), TLS and mDNS. |
| Authorization | Uses the user's existing `~/.android/adbkey`; phones already trusted stay trusted. | Needs its own RSA key handling; phones ask again. |
| Size | Downloaded on request only: Linux platform-tools zip **9,054,187 bytes** (platform-tools 37.0.1); only `adb` + `NOTICE.txt` are extracted (~9 MB installed). | Smaller on disk, but more code to own. |
| Distribution | Official Google Linux build, no driver installer or system modification. | Our own code; no extra binary. |

The size cost is real. It buys coexistence with other adb tools, standard USB
permissions and Wi-Fi pairing for free. A Rust USB client stays an option for later
if a measured need appears; the device list and naming code do not depend on the
transport.

## Discovery and install

- Existing tools are preferred: `LEMRINUX_ADB`, `ANDROID_HOME`/`ANDROID_SDK_ROOT`
  `platform-tools/adb`, `platform-tools/adb` next to the Lemrinux binary, then `adb`
  on `PATH`.
- If none exists, the UI offers **Install adb**. Lemrinux downloads
  `platform-tools_r37.0.1-linux.zip` from
  `https://dl.google.com/android/repository/`, checks its pinned size and SHA-256
  (`d230f13842f60f782a8645f9c813f8f845bf36089ea7289f28c48f17979313f1`), extracts
  `adb` and `NOTICE.txt` into `~/.local/share/Lemrinux-Next/platform-tools` and
  marks `adb` executable.

## Server rules

- `check_server` first. If a server with the bundled host version (41) runs,
  share it, even if another tool started it.
- If a server with a **different** version runs, do not start our `adb`: an adb
  client of another version kills the server ("adb server version (x) doesn't
  match this client (y); killing..."). Tell the user which tool is in the way and
  ask.
- Start our server only when nothing listens on the port, detached from the terminal
  (its own process group, no extra console).
- `ANDROID_ADB_SERVER_PORT` is honoured like `adb` does.

## Versions

- Latest platform-tools on 2026-11-06: **37.0.2** (`repository2-3.xml`).
- scrcpy 5.0 ships platform-tools 37.0.1; Lemrinux pins the Linux **37.0.1** zip
  (9,054,187 bytes, SHA-256
  `d230f13842f60f782a8645f9c813f8f845bf36089ea7289f28c48f17979313f1`), see
  `LemrinuxDev/docs/THIRD_PARTY.md`.

## Verified

- Behaviour with a real Android phone (authorization prompt, USB and Wi-Fi) on Linux.
- Installer download, size/SHA-256 verification and zip extraction are unit-tested;
  a bad checksum or truncated zip is rejected.
