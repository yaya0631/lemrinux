# Files and uploads on Linux

The **Files** drawer browses an Android phone's shared storage over the ADB sync
protocol and an iPhone/iPad's File Sharing app folders over HouseArrest/AFC. On both
platforms it copies files to the PC and supports recursive uploads, a file/folder
picker and clear result messages.

## What the drawer does (Android)

- **Browse** `/sdcard` (Internal storage, Camera, Download, Pictures, Movies, Documents,
  Music, hidden files switch).
- **Copy to PC**: `~/Downloads/phonescreen` (the XDG download folder, e.g. a custom
  `XDG_DOWNLOAD_DIR`, else `~/Downloads`).
- **Upload** (row 2 of the drawer toolbar): opens a small sheet with **Files...** (one or
  more files) and **Folder...** (one folder with everything inside). Everything goes into
  the folder that is open in the drawer right now — not a fixed Download path.
  - Folders are walked recursively. Every file is streamed in 64 KB chunks (`u64` byte
    counts), so file count and file size (multi-GB) are not limited and no file is held in
    memory.
  - Existing folders on the phone are **merged**. Existing files are **never overwritten**:
    the new copy gets a free name like `photo (1).jpg`, and a folder whose name collides
    with a file becomes `Folder (1)`.
  - Hidden files come along; symlinks, special files and folder cycles are skipped and
    counted.
  - A first local walk counts bytes, files and folders for the progress bar. The status
    strip shows the name, a bar and the percentage; **Cancel** stops between chunks and
    removes the half-sent file on the phone.
  - One file that fails (e.g. unreadable) is recorded and the rest goes on. A destination
    that is not writable, or a lost connection, stops the upload.
  - The result is shown in the status strip **and** as a toast: uploaded counts and the
    destination, cancellation with what already arrived, partial failures with the first
    reason, or the fatal reason. The folder listing refreshes afterwards. One media-scan
    broadcast is sent per top-level item that got something new.

## iPhone / iPad (Apple Driver mode)

iOS has no shared storage a USB tool can write to freely. Finder's **File Sharing**
uses `house_arrest`: an app that enables `UIFileSharingEnabled` exposes its own
`Documents` folder, and what is written there shows in that app and in **Files › On My
iPhone/iPad**. The drawer mirrors the Android workflow on top of that:

- The iPhone/iPad root `/` is a virtual list of File Sharing apps (`AppCatalog`); each
  `/AppName` is that app's shared Documents folder, and `/AppName/...` is inside it.
  Display names are made unique, and the bundle id is used when the name is missing.
- **Upload** (Files... / Folder...) works inside an app folder with the same recursive
  scan (`UploadProgress` with files/folders/bytes), streaming, merge-existing-folders,
  never-overwrite collision naming (`name (1)`, `Folder (1)`), symlink/special-file/cycle
  skipping, per-item failure continuation, fatal-stop reporting, cancel that removes the
  half-sent file, and combined result message as Android. **Copy to PC** downloads any
  file under `~/Downloads/phonescreen`.
- The app-list root `/` is read-only: Upload, New folder and Delete are disabled there
  (and guarded in `filewin.rs` / `dropped_many`) with a message to open an app folder
  first. **New folder** and **Delete** work inside an app folder.
- iOS limits are explained explicitly instead of as generic permission failures: private
  app containers/system folders outside shared Documents, an app that does not share
  files (not installed, no `UIFileSharingEnabled`), an untrusted/locked/disconnected
  device, and a write refusal inside an app folder. Only `Documents` of apps with File
  Sharing is reachable; other app containers stay private to iOS.

## Drag and drop

- **Files drawer open**: dropped files and folders (one or many) go into the folder the
  drawer shows, through the same recursive upload, on Android and inside an iPhone/iPad
  app folder. Dropping at the iPhone/iPad app-list root explains to open an app folder
  first.
- **Drawer closed, Android phone mirrored**:
  - A top-level `.apk` is installed (as before).
  - Everything else — files and whole folders — goes to `/sdcard/Download/phonescreen`
    through the same recursive upload. `.apk` files inside a dropped folder are copied,
    not installed.
  - winit delivers one `DroppedFile` per item and no "done" event; the app batches them
    for ~160 ms (or until the drag ends) and then sends the batch.
- **Drawer closed, iPhone/iPad in Apple Driver mode**: the whole dropped batch (files and
  folders) opens the app picker once; after picking a File Sharing app, every item is
  uploaded recursively into that app's Documents folder with a progress pill and one
  combined result toast (sent counts, skipped items, first failure or fatal reason,
  cancellation with what already arrived, and the iOS File Sharing/container guidance).
  Sending requires Apple Driver mode; Lemrinux Studio (USB Direct) cannot send files.

## Pickers

`zenity` (`--file-selection --multiple` / `--file-selection --directory`) is used first,
falling back to `kdialog`. Install with `sudo apt install zenity` (included in
`build-linux.sh` and CI). If neither program is installed the drawer says so and points to
drag and drop.

## Android 11+ and `Android/data` / `Android/obb`

Android 11 introduced scoped storage. On Android 11 and newer, **no USB/ADB tool on the
PC** (including Lemrinux, even if the user grants an app "full access" / All files access)
can read or write another app's `Android/data` or `Android/obb` through `adbd`. Only the
owning app, a rooted phone (`adb root`), or Android 10 or older can.

Lemrinux does not pretend otherwise:

- Uploading or changing folders in `Android/data` / `Android/obb` works where the phone
  permits it: **Android 10 or older**, a **rooted phone with `adb root`**, and any folder
  the drawer can open.
- When the phone answers `Permission denied`, the drawer and toasts explain the Android
  11+ limit instead of showing a generic failure. A folder merely *named*
  `Android/data` somewhere else (e.g. `Download/Android/data`) is a normal folder and is
  not affected.

## Status

| Feature | Status | How it was checked |
| --- | --- | --- |
| Recursive streaming upload (`browse::push_items`) | Implemented | Unit tests against a stateful fake adb+sync phone: folder trees, merging, name collisions, no overwrite inside a batch, restricted destination, one failed file among good ones, cancel mid-file removes the partial file, empty folders/zero-byte files, missing local item |
| Upload UI, picker, drop batching, messages | Implemented | Unit tests for message/restriction helpers and picker output parsing; Slint UI and Linux picker compile in CI |
| Real Android phone upload (folders, multi-GB, restricted folders) | Automated fake-phone tests pass | Quick live check with a connected Android phone and USB debugging is the final hardware verification |
| iPhone / iPad Files drawer, recursive upload, app picker and drop (`lemrinux-apple::files`) | Implemented, experimental, simulated/unit-tested only | Fake-AFC/FilesBackend unit tests cover virtual app root mapping, restricted paths/errors, recursion, merge/collision naming, skips, per-item failure, fatal stop, cancel cleanup and result messages; desktop helper tests cover iOS guidance and drop/result text. **No physical iPhone/iPad was available**, so real HouseArrest/AFC behavior on iOS hardware is unverified |

## Manual test checklist (Android)

1. Open the Files drawer, go to e.g. Pictures, press **Upload** → **Folder...**, pick a
   folder with nested folders and large files. Watch the bar and percentage; the files
   appear in Pictures after the listing refreshes and in the Files/Gallery app.
2. Repeat with a folder whose name already exists on the phone: contents merge; a file
   with the same name is kept and the new one is named `name (1).ext`.
3. Drop several files and a folder on the window with the drawer open: all go into the
   open folder.
4. Cancel in the middle of a large file: the half-sent file is gone from the phone.
5. Try to open or upload into `Android/data`: on Android 11+ the drawer shows the
   Android 11+ explanation.

## Manual test checklist (iPhone / iPad, requires hardware)

No physical iPhone/iPad was available for the automated work; the checks below must be
done on a real device in Apple Driver mode after pairing and Trust:

1. Open **Files** for a ready iPhone/iPad: `/` lists installed apps with File Sharing
   (`UIFileSharingEnabled`, e.g. VLC or Documents). Upload/New folder/Delete are disabled
   at `/`.
2. Open an app folder, press **Upload** → **Folder...**, pick a nested folder: progress
   counts files/folders/bytes, the tree appears under that app's Documents folder in
   Lemrinux and in Files › On My iPhone, and uploading the same folder again merges
   folders while renaming conflicting files `name (1)`.
3. Drag several files and folders onto the window with the drawer closed: pick the app
   once, watch the combined progress/result, and confirm the files show in the app.
4. Cancel mid-file and confirm the partial remote file is removed; lock/unplug the device
   and confirm the guidance says to unlock/trust/reconnect instead of a generic error.
5. Try an app without File Sharing or a path outside Documents and confirm the explicit
   File Sharing/private-container explanation appears.
