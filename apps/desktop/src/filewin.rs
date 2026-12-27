//! v2.6: the selected Android phone's or iPhone/iPad's files, in the drawer
//! under the picture.
//!
//! Android browses the phone's shared storage over the ADB sync protocol
//! (`lemrinux_android::browse`). iPhone/iPad lists File Sharing apps as a
//! virtual root (`/`), each app folder is its shared Documents folder over
//! HouseArrest/AFC (`lemrinux_apple::files`). Both copy files to the PC
//! (`~/Downloads/phonescreen`) and upload files and folders (picked with
//! Upload, or dropped on the window) into the folder that is open,
//! recursively and streamed. Copies run one at a time on their own thread
//! with progress and cancel; browsing stays responsive meanwhile. State lives
//! in the Slint `Files` global.
//!
//! Android 11 and newer keep USB tools (adbd) out of other apps' `Android/data`
//! and `Android/obb`. Uploads there work on Android 10 or older, on a rooted
//! phone with `adb root`, and in any folder the phone lets the drawer open;
//! when the phone says permission denied the drawer explains that limit.
//! iOS keeps every other app container and system folder private; the drawer
//! explains that File Sharing/Apple Driver limits instead of showing a
//! generic permission error.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{channel, Sender};
use std::time::{Duration, Instant};

use lemrinux_android::adb::{AdbClient, Target};
use lemrinux_android::browse::{self, CopyError, Entry, UploadProgress, UploadSummary};
use lemrinux_apple::files as apple_files;
use lemrinux_core::files::TransferError;
use slint::{ComponentHandle, ModelRc, VecModel};

use crate::filepick::{self, PickError};
use crate::{i18n, show_toast, AppWindow, FileRow, Files, PlaceRow};

/// Which transport the drawer uses for a device.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FileTarget {
    Android {
        serial: String,
        transport_id: Option<u64>,
    },
    Apple {
        udid: String,
    },
}

/// The device the drawer shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileArgs {
    pub target: FileTarget,
    pub device: String,
}

impl Default for FileArgs {
    fn default() -> Self {
        Self {
            target: FileTarget::Android {
                serial: String::new(),
                transport_id: None,
            },
            device: String::new(),
        }
    }
}

impl FileArgs {
    fn is_apple(&self) -> bool {
        matches!(self.target, FileTarget::Apple { .. })
    }

    fn home_path(&self) -> &'static str {
        if self.is_apple() {
            "/"
        } else {
            "/sdcard"
        }
    }

    fn adb_target(&self) -> Option<Target<'_>> {
        match &self.target {
            FileTarget::Android {
                serial,
                transport_id,
            } => Some(match transport_id {
                Some(id) => Target::TransportId(*id),
                None => Target::Serial(serial),
            }),
            FileTarget::Apple { .. } => None,
        }
    }
}

fn same_device(a: &FileTarget, b: &FileTarget) -> bool {
    match (a, b) {
        (FileTarget::Android { serial: a, .. }, FileTarget::Android { serial: b, .. }) => a == b,
        (FileTarget::Apple { udid: a }, FileTarget::Apple { udid: b }) => a == b,
        _ => false,
    }
}

fn can_up_for(apple: bool, path: &str) -> bool {
    if apple {
        !path.is_empty() && path != "/"
    } else {
        path != "/" && path != "/sdcard"
    }
}

fn can_modify_for(apple: bool, path: &str) -> bool {
    !apple || (!path.is_empty() && path != "/")
}

fn list_device(phone: &FileArgs, path: &str, hidden: bool) -> Result<Vec<Entry>, String> {
    match &phone.target {
        FileTarget::Android { .. } => {
            let target = phone.adb_target().expect("android target");
            browse::list(&AdbClient::default(), &target, path, hidden).map_err(|e| e.to_string())
        }
        FileTarget::Apple { udid } => {
            crate::apple::block_on(apple_files::list(udid, path, hidden)).map_err(|e| e.to_string())
        }
    }
}

enum PullFailure {
    Cancelled,
    Failed(String),
}

fn pull_device(
    phone: &FileArgs,
    remote: &str,
    local_dir: &Path,
    progress: &mut dyn FnMut(u64),
    cancel: &AtomicBool,
) -> Result<PathBuf, PullFailure> {
    match &phone.target {
        FileTarget::Android { .. } => {
            let target = phone.adb_target().expect("android target");
            browse::pull(
                &AdbClient::default(),
                &target,
                remote,
                local_dir,
                progress,
                cancel,
            )
            .map_err(|e| match e {
                CopyError::Cancelled => PullFailure::Cancelled,
                CopyError::Adb(e) => PullFailure::Failed(e.to_string()),
            })
        }
        FileTarget::Apple { udid } => {
            crate::apple::block_on(apple_files::pull(udid, remote, local_dir, progress, cancel))
                .map_err(|e| match e {
                    TransferError::Cancelled => PullFailure::Cancelled,
                    TransferError::Failed(e) => PullFailure::Failed(e),
                })
        }
    }
}

fn push_device(
    phone: &FileArgs,
    items: &[PathBuf],
    dir: &str,
    progress: &mut dyn FnMut(&UploadProgress),
    cancel: &AtomicBool,
) -> UploadSummary {
    match &phone.target {
        FileTarget::Android { .. } => {
            let target = phone.adb_target().expect("android target");
            browse::push_items(&AdbClient::default(), &target, items, dir, progress, cancel)
        }
        FileTarget::Apple { udid } => {
            crate::apple::block_on(apple_files::push_items(udid, items, dir, progress, cancel))
        }
    }
}

fn make_dir_device(phone: &FileArgs, path: &str) -> Result<(), String> {
    match &phone.target {
        FileTarget::Android { .. } => {
            let target = phone.adb_target().expect("android target");
            browse::make_dir(&AdbClient::default(), &target, path).map_err(|e| e.to_string())
        }
        FileTarget::Apple { udid } => {
            crate::apple::block_on(apple_files::make_dir(udid, path)).map_err(|e| e.to_string())
        }
    }
}

fn delete_device(phone: &FileArgs, path: &str) -> Result<(), String> {
    match &phone.target {
        FileTarget::Android { .. } => {
            let target = phone.adb_target().expect("android target");
            browse::delete(&AdbClient::default(), &target, path).map_err(|e| e.to_string())
        }
        FileTarget::Apple { udid } => {
            crate::apple::block_on(apple_files::delete(udid, path)).map_err(|e| e.to_string())
        }
    }
}

/// "12.3 MB"; folders show a word instead.
pub fn size_text(bytes: u64) -> String {
    const U: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut v = bytes as f64;
    let mut i = 0;
    while v >= 1024.0 && i < U.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    if i == 0 {
        format!("{bytes} B")
    } else if v < 10.0 {
        format!("{v:.1} {}", U[i])
    } else {
        format!("{v:.0} {}", U[i])
    }
}

/// `YYYY-MM-DD` (UTC) from Unix seconds; empty for 0.
pub fn date_text(secs: u32) -> String {
    if secs == 0 {
        return String::new();
    }
    // Civil-from-days (Howard Hinnant), no time zone library needed.
    let z = i64::from(secs) / 86_400 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02}")
}

/// Bundled icon font code point for an entry.
pub fn icon_for(e: &Entry) -> &'static str {
    if e.is_dir() {
        return "\u{E8B7}";
    }
    let ext = e
        .name
        .rsplit_once('.')
        .map(|(_, x)| x.to_ascii_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "jpg" | "jpeg" | "png" | "gif" | "webp" | "heic" | "heif" | "bmp" | "dng" => "\u{EB9F}",
        "mp4" | "mkv" | "mov" | "webm" | "3gp" | "avi" => "\u{E714}",
        "mp3" | "m4a" | "aac" | "flac" | "wav" | "ogg" | "opus" | "amr" => "\u{E8D6}",
        "apk" | "apks" | "xapk" => "\u{E7B8}",
        "pdf" | "doc" | "docx" | "txt" | "xls" | "xlsx" | "ppt" | "pptx" | "md" => "\u{E8A5}",
        "zip" | "rar" | "7z" | "tar" | "gz" => "\u{F012}",
        _ => "\u{E7C3}",
    }
}

/// Where copies from the phone land: `phonescreen` inside the user's download
/// folder (`XDG_DOWNLOAD_DIR` from `~/.config/user-dirs.dirs`, else
/// `~/Downloads`).
pub fn download_dir(device: &str) -> PathBuf {
    let _ = device;
    linux_download_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join("phonescreen")
}

/// The user's download folder from `XDG_CONFIG_HOME/user-dirs.dirs`
/// (normally `~/.config/user-dirs.dirs`).
fn linux_download_dir() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")
        .filter(|h| !h.is_empty())
        .map(PathBuf::from)?;
    let xdg = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|h| !h.is_empty())
        .map(PathBuf::from);
    let config = linux_config_home(&home, xdg);
    Some(xdg_download_dir(&home, Some(&config)))
}

/// `XDG_CONFIG_HOME` when it is an absolute path, else `home/.config`.
fn linux_config_home(home: &Path, xdg_config_home: Option<PathBuf>) -> PathBuf {
    xdg_config_home
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| home.join(".config"))
}

/// The download folder configured by xdg-user-dirs, or `home/Downloads` when
/// the file is missing, has no `XDG_DOWNLOAD_DIR`, disables it (`$HOME`) or
/// names a relative path.
fn xdg_download_dir(home: &Path, config_home: Option<&Path>) -> PathBuf {
    let home_s = home.to_string_lossy();
    let configured = config_home
        .and_then(|c| std::fs::read_to_string(c.join("user-dirs.dirs")).ok())
        .and_then(|t| parse_user_dirs(&t, &home_s));
    match configured {
        Some(dir) if dir.is_absolute() && dir != home => dir,
        _ => home.join("Downloads"),
    }
}

/// `XDG_DOWNLOAD_DIR` from the contents of `user-dirs.dirs`. The line is shell
/// style: the value may be quoted, `$HOME` / `${HOME}` expand to `home`, and
/// backslash escapes work inside double quotes. `None` when the line is
/// missing or the path is not absolute.
fn parse_user_dirs(text: &str, home: &str) -> Option<PathBuf> {
    let home = home.trim_end_matches('/');
    for line in text.lines() {
        let Some(rest) = line.trim().strip_prefix("XDG_DOWNLOAD_DIR=") else {
            continue;
        };
        let rest = rest.trim();
        let quote = rest.chars().next().filter(|c| *c == '"' || *c == '\'');
        let value = match quote {
            Some(q) => {
                let mut end = None;
                let mut escaped = false;
                for (i, c) in rest.char_indices().skip(1) {
                    if escaped {
                        escaped = false;
                    } else if c == '\\' && q == '"' {
                        escaped = true;
                    } else if c == q {
                        end = Some(i);
                        break;
                    }
                }
                &rest[1..end?]
            }
            None => rest,
        };
        let mut out = String::new();
        let mut chars = value.chars().peekable();
        while let Some(c) = chars.next() {
            if c == '\\' && quote == Some('"') {
                if let Some(next) = chars.next() {
                    out.push(next);
                }
                continue;
            }
            if c == '$' && quote != Some('\'') {
                let after: String = chars.clone().collect();
                if let Some(tail) = after.strip_prefix("HOME") {
                    if tail.is_empty() || tail.starts_with('/') {
                        out.push_str(home);
                        for _ in 0..4 {
                            chars.next();
                        }
                        continue;
                    }
                } else if after.starts_with("{HOME}") {
                    out.push_str(home);
                    for _ in 0..6 {
                        chars.next();
                    }
                    continue;
                }
            }
            out.push(c);
        }
        let path = PathBuf::from(out);
        return path.is_absolute().then_some(path);
    }
    None
}

#[derive(Clone)]
enum CopyJob {
    Pull {
        phone: FileArgs,
        remote: String,
        size: u64,
        open: bool,
    },
    Push {
        phone: FileArgs,
        /// Files and folders to upload recursively, all into `dir`.
        items: Vec<PathBuf>,
        dir: String,
    },
}

impl CopyJob {
    fn label(&self) -> String {
        match self {
            CopyJob::Pull { remote, .. } => remote.rsplit('/').next().unwrap_or("").to_string(),
            CopyJob::Push { items, .. } => {
                let first = items
                    .first()
                    .and_then(|p| p.file_name())
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                if items.len() > 1 {
                    format!("{first} (+{})", items.len() - 1)
                } else {
                    first
                }
            }
        }
    }
}

#[derive(Clone)]
struct ListedEntry {
    path: String,
    entry: Entry,
}

struct State {
    /// The device shown; `None` until the drawer first opens.
    phone: Option<FileArgs>,
    path: String,
    entries: Vec<ListedEntry>,
    hidden: bool,
    /// Bumped on every listing request; a late answer for an older folder is dropped.
    gen: u64,
    copier: Option<Sender<CopyJob>>,
}

thread_local! {
    static ST: RefCell<State> = const {
        RefCell::new(State {
            phone: None,
            path: String::new(),
            entries: Vec::new(),
            hidden: false,
            gen: 0,
            copier: None,
        })
    };
    /// True while an Upload picker dialog is open (one at a time).
    static PICKING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

static CANCEL: AtomicBool = AtomicBool::new(false);
static QUEUED: AtomicUsize = AtomicUsize::new(0);

/// What one copy job ended with.
enum Outcome {
    Pulled {
        name: String,
        path: PathBuf,
        open: bool,
    },
    PullFailed {
        apple: bool,
        remote: String,
        failure: PullFailure,
    },
    Pushed {
        apple: bool,
        items: Vec<PathBuf>,
        dir: String,
        summary: UploadSummary,
        elapsed: Duration,
    },
}

fn show_entries(ui: &AppWindow) {
    let rows: Vec<FileRow> = ST.with_borrow(|s| {
        s.entries
            .iter()
            .map(|row| {
                let e = &row.entry;
                FileRow {
                    path: row.path.clone().into(),
                    name: e.name.clone().into(),
                    size: if e.is_dir() {
                        "".into()
                    } else {
                        size_text(e.size).into()
                    },
                    date: date_text(e.mtime).into(),
                    dir: e.is_dir(),
                    icon: icon_for(e).into(),
                }
            })
            .collect()
    });
    let f = ui.global::<Files>();
    f.set_rows(ModelRc::from(Rc::new(VecModel::from(rows))));
    f.set_selected(-1);
}

/// Lists `path` on a short-lived thread and shows it when it arrives.
fn go(ui: &AppWindow, path: String) {
    let Some((phone, gen, hidden)) = ST.with_borrow_mut(|s| {
        let phone = s.phone.clone()?;
        s.gen += 1;
        s.path = path.clone();
        Some((phone, s.gen, s.hidden))
    }) else {
        return;
    };
    let apple = phone.is_apple();
    let f = ui.global::<Files>();
    f.set_path(path.clone().into());
    f.set_phase("loading".into());
    f.set_apple(apple);
    f.set_can_up(can_up_for(apple, &path));
    f.set_can_modify(can_modify_for(apple, &path));
    let weak = ui.as_weak();
    let list_path = path.clone();
    std::thread::spawn(move || {
        let r = list_device(&phone, &list_path, hidden);
        let _ = slint::invoke_from_event_loop(move || {
            let Some(ui) = weak.upgrade() else { return };
            if ST.with_borrow(|s| s.gen) != gen {
                return;
            }
            let f = ui.global::<Files>();
            match r {
                Ok(v) => {
                    let entries: Vec<ListedEntry> = v
                        .into_iter()
                        .map(|e| {
                            let path = browse::join(&list_path, &e.name);
                            ListedEntry { path, entry: e }
                        })
                        .collect();
                    ST.with_borrow_mut(|s| s.entries = entries);
                    show_entries(&ui);
                    f.set_phase("ready".into());
                }
                Err(e) => {
                    log::warn!("files: list {list_path}: {e}");
                    f.set_message(list_error_text_for(apple, &list_path, &e).into());
                    f.set_phase("error".into());
                }
            }
        });
    });
}

fn current_path() -> String {
    ST.with_borrow(|s| s.path.clone())
}

fn notice(ui: &AppWindow, text: String) {
    ui.global::<Files>().set_notice(text.into());
}

fn error_text(e: &str) -> String {
    let low = e.to_lowercase();
    if low.contains("permission denied") {
        i18n::tr("Android does not allow opening this folder.")
    } else if low.contains("not found") || low.contains("offline") || low.contains("no devices") {
        i18n::tr("The phone is not connected. Connect it again, then Refresh.")
    } else {
        format!("{}: {e}", i18n::tr("Failed"))
    }
}

/// True for folders Android 11+ keeps USB tools (adbd) out of: another app's
/// `Android/data` or `Android/obb` on the shared storage. A folder merely
/// *named* `Android/data` somewhere else (e.g. `Download/Android/data`) is a
/// normal folder and stays allowed.
pub(crate) fn restricted_path(path: &str) -> bool {
    let low = path.trim_end_matches('/').to_ascii_lowercase();
    const ROOTS: [&str; 4] = [
        "/sdcard",
        "/storage/emulated/0",
        "/storage/self/primary",
        "/mnt/sdcard",
    ];
    ROOTS.iter().any(|root| {
        ["/android/data", "/android/obb"]
            .iter()
            .any(|sub| low == format!("{root}{sub}") || low.starts_with(&format!("{root}{sub}/")))
    })
}

/// True when an ADB error string means the phone refused access.
pub(crate) fn is_denied(e: &str) -> bool {
    let low = e.to_lowercase();
    low.contains("permission denied")
        || low.contains("operation not permitted")
        || low.contains("read-only file system")
}

/// Why `Android/data` and `Android/obb` cannot be written on Android 11+,
/// even when the app has full access, and when it does work.
pub(crate) fn restricted_text() -> String {
    i18n::tr(
        "Android 11 and newer do not let USB tools write to Android/data or Android/obb, even with full access. Upload there works on Android 10 or older, on a rooted phone with adb root, or in folders the phone lets Lemrinux open.",
    )
}

fn list_error_text(path: &str, e: &str) -> String {
    let low = e.to_lowercase();
    if is_denied(e) {
        if restricted_path(path) {
            restricted_text()
        } else {
            i18n::tr("Android does not allow opening this folder.")
        }
    } else if low.contains("not found") || low.contains("offline") || low.contains("no devices") {
        i18n::tr("The phone is not connected. Connect it again, then Refresh.")
    } else {
        format!("{}: {e}", i18n::tr("Failed"))
    }
}

fn change_error_text(path: &str, e: &str) -> String {
    if is_denied(e) {
        if restricted_path(path) {
            restricted_text()
        } else {
            i18n::tr("Android does not allow changing this folder.")
        }
    } else {
        list_error_text(path, e)
    }
}

/// Why an upload stopped for the whole destination `dir` (not one file).
pub(crate) fn upload_fatal_text(dir: &str, fatal: &str) -> String {
    let low = fatal.to_lowercase();
    if is_denied(fatal) {
        if restricted_path(dir) {
            restricted_text()
        } else {
            i18n::tr("The phone does not allow writing to this folder.")
        }
    } else if [
        "device offline",
        "device not found",
        "no devices",
        "unauthorized",
        "closed",
        "connection reset",
        "broken pipe",
    ]
    .iter()
    .any(|p| low.contains(p))
    {
        i18n::tr("The phone is not connected. Connect it again, then Refresh.")
    } else {
        format!("{}: {fatal}", i18n::tr("Failed"))
    }
}

/// iOS equivalent of the Android 11+ explanation: apps only expose their
/// shared Documents folder through File Sharing; other containers and system
/// folders stay private.
pub(crate) fn apple_restricted_text() -> String {
    i18n::tr(
        "iPhone and iPad keep other app containers and system folders private. Lemrinux can only open an app's shared Documents folder (File Sharing) in Apple Driver mode. Open the app folder here, or use an app that shares files, then Refresh.",
    )
}

/// Why an app's folder cannot be opened at all (File Sharing disabled/unsupported).
pub(crate) fn apple_not_sharing_text() -> String {
    i18n::tr(
        "This app does not share files with the computer. Only apps with File Sharing (like VLC or Documents) share their Documents folder; install one or pick another app, then Refresh.",
    )
}

/// The device is gone, locked, or not trusted by the computer.
pub(crate) fn apple_not_connected_text() -> String {
    i18n::tr(
        "The iPhone/iPad is not connected, is locked, or this computer is not trusted. Unlock it, tap Trust, reconnect it in Apple Driver mode, then Refresh.",
    )
}

/// iOS refused a write inside an app's Documents folder.
pub(crate) fn apple_write_denied_text() -> String {
    i18n::tr(
        "The iPhone/iPad does not allow writing to this folder. iOS only lets Lemrinux change files inside an app's shared Documents folder (File Sharing).",
    )
}

fn list_error_text_for(apple: bool, path: &str, e: &str) -> String {
    if apple {
        apple_list_error_text(path, e)
    } else {
        list_error_text(path, e)
    }
}

fn change_error_text_for(apple: bool, path: &str, e: &str) -> String {
    if apple {
        apple_change_error_text(path, e)
    } else {
        change_error_text(path, e)
    }
}

pub(crate) fn apple_list_error_text(path: &str, e: &str) -> String {
    if apple_files::is_not_sharing_error(e) {
        apple_not_sharing_text()
    } else if apple_files::is_not_connected_error(e) {
        apple_not_connected_text()
    } else if apple_files::is_denied_error(e) || apple_files::is_restricted_path(path) {
        apple_restricted_text()
    } else {
        format!("{}: {e}", i18n::tr("Failed"))
    }
}

pub(crate) fn apple_change_error_text(path: &str, e: &str) -> String {
    if apple_files::is_root_error_message(e) || !can_modify_for(true, path) {
        i18n::tr("The app list is not a folder you can change. Open an app folder first.")
    } else if apple_files::is_not_sharing_error(e) {
        apple_not_sharing_text()
    } else if apple_files::is_not_connected_error(e) {
        apple_not_connected_text()
    } else if apple_files::is_denied_error(e) || apple_files::is_restricted_path(path) {
        if (!path.is_empty() && apple_files::is_restricted_path(path))
            || apple_files::is_private_container_error(e)
        {
            apple_restricted_text()
        } else {
            apple_write_denied_text()
        }
    } else {
        format!("{}: {e}", i18n::tr("Failed"))
    }
}

pub(crate) fn apple_upload_fatal_text(dir: &str, fatal: &str) -> String {
    if apple_files::is_root_error_message(fatal) || (!dir.is_empty() && !can_modify_for(true, dir))
    {
        i18n::tr("The app list is not a folder you can upload to. Open an app folder first.")
    } else if apple_files::is_not_sharing_error(fatal) {
        apple_not_sharing_text()
    } else if apple_files::is_not_connected_error(fatal) {
        apple_not_connected_text()
    } else if apple_files::is_denied_error(fatal) {
        if (!dir.is_empty() && apple_files::is_restricted_path(dir))
            || apple_files::is_private_container_error(fatal)
        {
            apple_restricted_text()
        } else {
            apple_write_denied_text()
        }
    } else if !dir.is_empty() && apple_files::is_restricted_path(dir) {
        apple_restricted_text()
    } else {
        format!("{}: {fatal}", i18n::tr("Failed"))
    }
}

/// Name used for a single uploaded item in messages: the remote name when
/// the phone had to rename it (`name (1)`), else the local name.
fn saved_label(items: &[PathBuf], summary: &UploadSummary) -> String {
    if items.len() == 1 {
        if let [top] = summary.top.as_slice() {
            if let Some(n) = top.rsplit('/').next().filter(|n| !n.is_empty()) {
                return n.to_string();
            }
        }
    }
    items
        .first()
        .and_then(|p| p.file_name())
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// The line shown after an upload: success, cancel, partial failures or a
/// fatal stop, with the Android 11+ explanation when the destination is
/// `Android/data` or `Android/obb`.
pub fn upload_message(items: &[PathBuf], dir: &str, s: &UploadSummary) -> String {
    upload_message_for(false, items, dir, s)
}

/// Platform-aware version of [`upload_message`]. On iPhone/iPad the fatal
/// explanation covers File Sharing/app-container limits instead of Android's.
pub(crate) fn upload_message_for(
    apple: bool,
    items: &[PathBuf],
    dir: &str,
    s: &UploadSummary,
) -> String {
    let sent = s.files > 0 || s.dirs > 0;
    if let Some(fatal) = &s.fatal {
        let why = if apple {
            apple_upload_fatal_text(dir, fatal)
        } else {
            upload_fatal_text(dir, fatal)
        };
        return if sent {
            trf!(
                "Upload stopped: {why} ({files} file(s) and {dirs} folder(s) were already sent to {dir}).",
                why = why, files = s.files, dirs = s.dirs, dir = dir
            )
        } else {
            trf!("Could not upload to {dir}: {why}", dir = dir, why = why)
        };
    }
    if s.cancelled {
        return if sent {
            trf!(
                "Upload cancelled. {files} file(s) and {dirs} folder(s) were already sent to {dir}.",
                files = s.files, dirs = s.dirs, dir = dir
            )
        } else {
            i18n::tr("Upload cancelled.")
        };
    }
    let skipped = |m: String| {
        if s.skipped > 0 {
            format!("{} {}", m, trf!("{n} item(s) skipped.", n = s.skipped))
        } else {
            m
        }
    };
    if let Some(first) = s.failed.first() {
        let mut detail = format!("{}: {}", first.name, first.error);
        if s.failed.len() > 1 {
            detail = format!("{detail}; +{} more", s.failed.len() - 1);
        }
        let msg = if sent {
            trf!(
                "Uploaded {files} file(s) and {dirs} folder(s) to {dir}; {failed} failed: {detail}.",
                files = s.files, dirs = s.dirs, dir = dir, failed = s.failed.len(), detail = detail
            )
        } else {
            trf!(
                "Could not upload to {dir}: {failed} item(s) failed ({detail}).",
                dir = dir,
                failed = s.failed.len(),
                detail = detail
            )
        };
        return skipped(msg);
    }
    if !sent {
        return if s.skipped > 0 {
            skipped(i18n::tr("Nothing to upload."))
        } else if apple {
            i18n::tr("Nothing to upload: the folder already exists on the iPhone/iPad.")
        } else {
            i18n::tr("Nothing to upload: the folder already exists on the phone.")
        };
    }
    if s.files == 1 && s.dirs == 0 && items.len() == 1 && s.skipped == 0 {
        return trf!(
            "Uploaded {name} to {dir}.",
            name = saved_label(items, s),
            dir = dir
        );
    }
    let msg = if s.files == 0 {
        trf!(
            "Uploaded {dirs} folder(s) to {dir}.",
            dirs = s.dirs,
            dir = dir
        )
    } else if s.dirs == 0 {
        trf!(
            "Uploaded {files} file(s) to {dir}.",
            files = s.files,
            dir = dir
        )
    } else {
        trf!(
            "Uploaded {files} file(s) and {dirs} folder(s) to {dir}.",
            files = s.files,
            dirs = s.dirs,
            dir = dir
        )
    };
    skipped(msg)
}

fn entry_at(i: i32) -> Option<(FileArgs, String, Entry)> {
    ST.with_borrow(|s| {
        let row = s.entries.get(usize::try_from(i).ok()?)?.clone();
        Some((s.phone.clone()?, row.path, row.entry))
    })
}

fn enqueue(job: CopyJob) {
    QUEUED.fetch_add(1, Ordering::Relaxed);
    ST.with_borrow(|s| {
        if let Some(tx) = &s.copier {
            let _ = tx.send(job);
        }
    });
}

/// The copy thread: one job at a time, progress shown in the strip.
fn start_copier(ui: &AppWindow) -> Sender<CopyJob> {
    let (tx, rx) = channel::<CopyJob>();
    let weak = ui.as_weak();
    std::thread::spawn(move || {
        for job in rx {
            QUEUED.fetch_sub(1, Ordering::Relaxed);
            CANCEL.store(false, Ordering::Relaxed);
            let label = job.label();
            // Pulls know their size; uploads get a real bar when push_items
            // reports its totals (until then the strip shows "unknown").
            let (total, start_p) = match &job {
                CopyJob::Pull { size, .. } => (*size, 0.0),
                CopyJob::Push { .. } => (0, -1.0),
            };
            {
                let weak = weak.clone();
                let label = label.clone();
                let q = QUEUED.load(Ordering::Relaxed) as i32;
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = weak.upgrade() {
                        let f = ui.global::<Files>();
                        f.set_busy(true);
                        f.set_job(label.into());
                        f.set_job_progress(start_p);
                        f.set_queued(q);
                    }
                });
            }
            let t = Instant::now();
            let outcome = match &job {
                CopyJob::Pull {
                    phone,
                    remote,
                    open,
                    ..
                } => {
                    let mut last = Instant::now();
                    let mut progress = |done: u64| {
                        if total == 0 || last.elapsed() < Duration::from_millis(80) {
                            return;
                        }
                        last = Instant::now();
                        let p = (done as f64 / total as f64).min(1.0) as f32;
                        let weak = weak.clone();
                        let _ = slint::invoke_from_event_loop(move || {
                            if let Some(ui) = weak.upgrade() {
                                ui.global::<Files>().set_job_progress(p);
                            }
                        });
                    };
                    let dir = download_dir(&phone.device);
                    let r = std::fs::create_dir_all(&dir)
                        .map_err(|e| PullFailure::Failed(e.to_string()))
                        .and_then(|_| pull_device(phone, remote, &dir, &mut progress, &CANCEL));
                    match r {
                        Ok(path) => Outcome::Pulled {
                            name: label.clone(),
                            path,
                            open: *open,
                        },
                        Err(failure) => Outcome::PullFailed {
                            apple: phone.is_apple(),
                            remote: remote.clone(),
                            failure,
                        },
                    }
                }
                CopyJob::Push { phone, items, dir } => {
                    let mut last = Instant::now();
                    let mut first = true;
                    let mut progress = |p: &UploadProgress| {
                        if !first && last.elapsed() < Duration::from_millis(80) {
                            return;
                        }
                        first = false;
                        last = Instant::now();
                        let f = p.fraction().unwrap_or(-1.0);
                        let weak = weak.clone();
                        let _ = slint::invoke_from_event_loop(move || {
                            if let Some(ui) = weak.upgrade() {
                                ui.global::<Files>().set_job_progress(f);
                            }
                        });
                    };
                    let summary = push_device(phone, items, dir, &mut progress, &CANCEL);
                    Outcome::Pushed {
                        apple: phone.is_apple(),
                        items: items.clone(),
                        dir: dir.clone(),
                        summary,
                        elapsed: t.elapsed(),
                    }
                }
            };
            let refresh = matches!(job, CopyJob::Push { .. });
            let weak = weak.clone();
            let left = QUEUED.load(Ordering::Relaxed);
            let _ = slint::invoke_from_event_loop(move || {
                let Some(ui) = weak.upgrade() else { return };
                if left == 0 {
                    ui.global::<Files>().set_busy(false);
                }
                match outcome {
                    Outcome::Pulled { name, path, open } => {
                        log::info!("files: copied {} to {}", name, path.display());
                        notice(&ui, format!("{} {}", i18n::tr("Copied to"), path.display()));
                        if open {
                            open_on_pc(&path);
                        }
                    }
                    Outcome::PullFailed {
                        apple,
                        remote,
                        failure,
                    } => match failure {
                        PullFailure::Cancelled => notice(&ui, i18n::tr("Cancelled.")),
                        PullFailure::Failed(e) => {
                            log::warn!("files: copy failed: {e}");
                            let msg = if apple {
                                apple_list_error_text(&remote, &e)
                            } else {
                                error_text(&e)
                            };
                            notice(&ui, msg);
                        }
                    },
                    Outcome::Pushed {
                        apple,
                        items,
                        dir,
                        summary,
                        elapsed,
                    } => {
                        let msg = if apple {
                            upload_message_for(true, &items, &dir, &summary)
                        } else {
                            upload_message(&items, &dir, &summary)
                        };
                        if summary.ok() {
                            log::info!(
                                "files: uploaded into {dir}: {} file(s), {} folder(s), {} bytes in {elapsed:?}",
                                summary.files,
                                summary.dirs,
                                summary.bytes
                            );
                        } else {
                            log::warn!("files: upload into {dir} ended: {msg}");
                        }
                        notice(&ui, msg.clone());
                        show_toast(&ui, msg);
                    }
                }
                if refresh {
                    go(&ui, current_path());
                }
            });
        }
    });
    tx
}

/// Files that would run code when opened; from the phone they are only shown
/// in their folder, never started.
fn runs_code(path: &Path) -> bool {
    const RISKY: &[&str] = &[
        // Programs and libraries.
        "exe", "dll", "so", "msi", "jar", "appimage", "bin", "run", "deb", "rpm",
        // Shells, scripts and desktop launchers.
        "sh", "bash", "zsh", "fish", "py", "pyw", "pl", "rb", "js", "cgi", "desktop",
        // Macros, add-ins and files that can run commands when opened.
        "bat", "cmd", "ps1", "vbs", "wsf", "hta", "lnk", "docm", "xlsm", "pptm", "pyw", "sct", "ws",
        "msp",
    ];
    path.extension()
        .and_then(|e| e.to_str())
        .is_none_or(|e| RISKY.contains(&e.to_ascii_lowercase().as_str()))
}

/// Linux: xdg-open; a file that would run code opens its folder instead
/// (there is no "select this file" switch).
fn open_on_pc(path: &Path) {
    let target = if path.is_file() && runs_code(path) {
        path.parent().unwrap_or(path)
    } else {
        path
    };
    if let Err(e) = crate::open_external(&target.to_string_lossy()) {
        log::warn!("files: open: {e}");
    }
}

/// Runs a folder change on a thread, then shows the result and re-lists.
/// `target` is the folder being changed, for the platform-specific
/// explanation when the phone refuses `Android/data`, `Android/obb`, or a
/// private iOS container.
fn change(
    ui: &AppWindow,
    target: String,
    ok: String,
    work: impl FnOnce(&FileArgs) -> Result<(), String> + Send + 'static,
) {
    let Some(phone) = ST.with_borrow(|s| s.phone.clone()) else {
        return;
    };
    let apple = phone.is_apple();
    let weak = ui.as_weak();
    std::thread::spawn(move || {
        let r = work(&phone);
        let _ = slint::invoke_from_event_loop(move || {
            let Some(ui) = weak.upgrade() else { return };
            match r {
                Ok(()) => {
                    if !ok.is_empty() {
                        notice(&ui, ok);
                    }
                }
                Err(e) => notice(&ui, change_error_text_for(apple, &target, &e)),
            }
            go(&ui, current_path());
        });
    });
}

/// Places offered in the drawer sidebar: Android quick folders, or the
/// iPhone/iPad virtual File Sharing root.
fn places_for(apple: bool) -> Vec<PlaceRow> {
    if apple {
        return vec![PlaceRow {
            label: "File Sharing apps".into(),
            path: "/".into(),
            icon: "\u{E8B7}".into(),
        }];
    }
    browse::QUICK_DIRS
        .iter()
        .map(|(label, path)| {
            // The label is an English key; the drawer shows it translated.
            let icon = match *label {
                "Internal storage" => "\u{EDA2}",
                "Camera" => "\u{E722}",
                "Download" => "\u{E896}",
                "Pictures" => "\u{EB9F}",
                "Movies" => "\u{E714}",
                "Documents" => "\u{E8A5}",
                "Music" => "\u{E8D6}",
                _ => "\u{E8B7}",
            };
            PlaceRow {
                label: (*label).into(),
                path: (*path).into(),
                icon: icon.into(),
            }
        })
        .collect()
}

fn set_places(ui: &AppWindow, apple: bool) {
    let places = places_for(apple);
    ui.global::<Files>()
        .set_places(ModelRc::from(Rc::new(VecModel::from(places))));
}

/// Registers the drawer's callbacks; call once at start.
pub fn install(ui: &AppWindow) {
    let f = ui.global::<Files>();
    set_places(ui, false);
    let tx = start_copier(ui);
    ST.with_borrow_mut(|s| s.copier = Some(tx));

    let weak = ui.as_weak();
    f.on_go(move |path| {
        if let Some(ui) = weak.upgrade() {
            go(&ui, path.to_string());
        }
    });
    let weak = ui.as_weak();
    f.on_up(move || {
        let Some(ui) = weak.upgrade() else { return };
        if let Some(p) = browse::parent(&current_path()) {
            go(&ui, p.to_string());
        }
    });
    let weak = ui.as_weak();
    f.on_refresh(move || {
        if let Some(ui) = weak.upgrade() {
            go(&ui, current_path());
        }
    });
    let weak = ui.as_weak();
    f.on_show_hidden(move |on| {
        let Some(ui) = weak.upgrade() else { return };
        ST.with_borrow_mut(|s| s.hidden = on);
        ui.global::<Files>().set_hidden_files(on);
        go(&ui, current_path());
    });
    let weak = ui.as_weak();
    f.on_open_row(move |i| {
        let Some(ui) = weak.upgrade() else { return };
        let Some((phone, path, e)) = entry_at(i) else {
            return;
        };
        if e.is_dir() || e.is_link() {
            go(&ui, path);
        } else {
            enqueue(CopyJob::Pull {
                phone,
                remote: path,
                size: e.size,
                open: true,
            });
        }
    });
    f.on_copy_to_pc(move |i| {
        if let Some((phone, path, e)) = entry_at(i) {
            if !e.is_dir() {
                enqueue(CopyJob::Pull {
                    phone,
                    remote: path,
                    size: e.size,
                    open: false,
                });
            }
        }
    });
    let weak = ui.as_weak();
    f.on_delete_row(move |i| {
        let Some(ui) = weak.upgrade() else { return };
        let Some((_, path, _)) = entry_at(i) else {
            return;
        };
        log::info!("files: delete {path}");
        let ok = i18n::tr("Deleted.");
        let target = path.clone();
        change(&ui, target, ok, move |phone| delete_device(phone, &path));
    });
    let weak = ui.as_weak();
    f.on_new_folder(move |name| {
        let Some(ui) = weak.upgrade() else { return };
        let Some(phone) = ST.with_borrow(|s| s.phone.clone()) else {
            return;
        };
        let apple = phone.is_apple();
        let clean = if apple {
            apple_files::safe_name(name.as_str())
        } else {
            lemrinux_android::files::safe_name(name.as_str())
        };
        let Some(name) = clean else {
            notice(&ui, i18n::tr("That folder name cannot be used."));
            return;
        };
        let cur = current_path();
        if apple && !can_modify_for(true, &cur) {
            notice(
                &ui,
                i18n::tr("Open an app folder first. The app list is not a folder you can change."),
            );
            return;
        }
        let dir = browse::join(&cur, &name);
        let target = dir.clone();
        change(&ui, target, String::new(), move |phone| {
            make_dir_device(phone, &dir)
        });
    });
    let weak = ui.as_weak();
    f.on_upload(move |folder| {
        let Some(ui) = weak.upgrade() else { return };
        if PICKING.with(|p| p.replace(true)) {
            return;
        }
        let Some(phone) = ST.with_borrow(|s| s.phone.clone()) else {
            PICKING.with(|p| p.set(false));
            return;
        };
        // The folder open when Upload was pressed; navigating while the
        // dialog is up does not move the destination.
        let dir = current_path();
        let apple = phone.is_apple();
        let weak = ui.as_weak();
        std::thread::spawn(move || {
            let r = filepick::pick(folder);
            let _ = slint::invoke_from_event_loop(move || {
                PICKING.with(|p| p.set(false));
                let Some(ui) = weak.upgrade() else { return };
                match r {
                    Ok(paths) if !paths.is_empty() => {
                        if apple && !can_modify_for(true, &dir) {
                            notice(
                                &ui,
                                i18n::tr("Open an app folder first. The app list is not a folder you can upload to."),
                            );
                            return;
                        }
                        if dir.is_empty() {
                            notice(&ui, i18n::tr("Open a folder on the phone first."));
                            return;
                        }
                        enqueue(CopyJob::Push {
                            phone,
                            items: paths,
                            dir,
                        });
                    }
                    Ok(_) | Err(PickError::Cancelled) => {}
                    Err(PickError::Unavailable) => {
                        let msg = i18n::tr(
                            "No file picker found. Install zenity (sudo apt install zenity), or drag and drop files and folders on the window.",
                        );
                        notice(&ui, msg.clone());
                        show_toast(&ui, msg);
                    }
                    Err(PickError::Failed(e)) => {
                        log::warn!("files: picker failed: {e}");
                        let msg = trf!("Could not open the file picker: {e}", e = e);
                        notice(&ui, msg.clone());
                        show_toast(&ui, msg);
                    }
                }
            });
        });
    });
    f.on_cancel_job(|| CANCEL.store(true, Ordering::Relaxed));
    f.on_open_downloads(|| {
        if let Some(phone) = ST.with_borrow(|s| s.phone.clone()) {
            let dir = download_dir(&phone.device);
            let _ = std::fs::create_dir_all(&dir);
            open_on_pc(&dir);
        }
    });
}

/// Shows `phone` in the drawer: Android starts at `/sdcard`, iPhone/iPad at
/// the File Sharing app list `/`. The same device keeps its folder and
/// refreshes.
pub fn show(ui: &AppWindow, phone: FileArgs) {
    let apple = phone.is_apple();
    let home = phone.home_path();
    {
        let f = ui.global::<Files>();
        f.set_device(phone.device.clone().into());
        f.set_apple(apple);
    }
    set_places(ui, apple);
    // Always keep the newest target: a reconnected phone has a new transport id.
    let same = ST.with_borrow_mut(|s| {
        let same = s
            .phone
            .as_ref()
            .is_some_and(|p| same_device(&p.target, &phone.target));
        s.phone = Some(phone);
        same
    });
    if same {
        go(ui, current_path());
        return;
    }
    ST.with_borrow_mut(|s| s.entries.clear());
    notice(ui, String::new());
    go(ui, home.into());
}

/// Files and folders dropped on the window while the drawer shows a phone:
/// all go into the folder that is open, on every platform (recursive folders
/// and free names are handled by the device push on the copy thread). False
/// when the drawer is closed (filedrop handles it).
pub fn dropped_many(ui: &AppWindow, paths: &[PathBuf]) -> bool {
    if !ui.get_drawer_files() {
        return false;
    }
    let Some(phone) = ST.with_borrow(|s| s.phone.clone()) else {
        return false;
    };
    if paths.is_empty() {
        return true;
    }
    let apple = phone.is_apple();
    let mut dir = current_path();
    if apple && !can_modify_for(true, &dir) {
        let msg = i18n::tr("Open a File Sharing app folder first, then drop files or folders.");
        notice(ui, msg.clone());
        show_toast(ui, msg);
        return true;
    }
    if dir.is_empty() {
        dir = phone.home_path().into();
    }
    enqueue(CopyJob::Push {
        phone,
        items: paths.to_vec(),
        dir,
    });
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_and_dates() {
        assert_eq!(size_text(512), "512 B");
        assert_eq!(size_text(1536), "1.5 KB");
        assert_eq!(size_text(250 * 1024 * 1024), "250 MB");
        assert_eq!(date_text(0), "");
        assert_eq!(date_text(1_700_000_000), "2023-11-14");
        assert_eq!(date_text(951_782_400), "2000-02-29");
    }

    #[test]
    fn icons_by_kind() {
        let e = |n: &str, mode| Entry {
            name: n.into(),
            mode,
            size: 0,
            mtime: 0,
        };
        assert_eq!(icon_for(&e("DCIM", 0o040771)), "\u{E8B7}");
        assert_eq!(icon_for(&e("IMG_1.JPG", 0o100660)), "\u{EB9F}");
        assert_eq!(icon_for(&e("a.apk", 0o100660)), "\u{E7B8}");
        assert_eq!(icon_for(&e("noext", 0o100660)), "\u{E7C3}");
    }

    #[test]
    fn phone_files_that_run_code_are_never_started() {
        for n in [
            "setup.sh",
            "a.py",
            "x.desktop",
            "y.AppImage",
            "z.bin",
            "noext",
        ] {
            assert!(runs_code(Path::new(n)), "{n}");
        }
        for n in ["IMG_1.jpg", "song.mp3", "doc.pdf", "clip.MP4"] {
            assert!(!runs_code(Path::new(n)), "{n}");
        }
    }

    #[test]
    fn downloads_go_to_a_safe_folder() {
        let _env = crate::env_lock();
        let d = download_dir("Pixel: 8/Pro");
        assert_eq!(d.file_name().and_then(|n| n.to_str()), Some("phonescreen"));
        assert!(d.is_absolute());
    }

    #[test]
    fn user_dirs_download_folder() {
        let tmp = std::env::temp_dir().join(format!("lemrinux-user-dirs-{}", std::process::id()));
        let home = tmp.join("home");
        let cfg = tmp.join("config");
        std::fs::create_dir_all(&cfg).unwrap();
        // No user-dirs.dirs: `~/Downloads`.
        assert_eq!(xdg_download_dir(&home, Some(&cfg)), home.join("Downloads"));
        std::fs::write(
            cfg.join("user-dirs.dirs"),
            "# written by xdg-user-dirs-update\n\
             XDG_DESKTOP_DIR=\"$HOME/Desktop\"\n\
             XDG_DOWNLOAD_DIR=\"$HOME/My Downloads\"\n\
             XDG_MUSIC_DIR=\"$HOME/Music\"\n",
        )
        .unwrap();
        assert_eq!(
            xdg_download_dir(&home, Some(&cfg)),
            home.join("My Downloads")
        );
        // `$HOME` and `${HOME}` expand.
        std::fs::write(
            cfg.join("user-dirs.dirs"),
            "XDG_DOWNLOAD_DIR=\"${HOME}/dl\"\n",
        )
        .unwrap();
        assert_eq!(xdg_download_dir(&home, Some(&cfg)), home.join("dl"));
        // Any absolute folder is used as written.
        let custom = tmp.join("custom dl");
        let quoted = custom.to_string_lossy().replace('\\', "\\\\");
        std::fs::write(
            cfg.join("user-dirs.dirs"),
            format!("XDG_DOWNLOAD_DIR=\"{quoted}\"\n"),
        )
        .unwrap();
        assert_eq!(xdg_download_dir(&home, Some(&cfg)), custom);
        // A disabled (`$HOME`) or relative download folder falls back to `~/Downloads`.
        std::fs::write(cfg.join("user-dirs.dirs"), "XDG_DOWNLOAD_DIR=\"$HOME/\"\n").unwrap();
        assert_eq!(xdg_download_dir(&home, Some(&cfg)), home.join("Downloads"));
        std::fs::write(
            cfg.join("user-dirs.dirs"),
            "XDG_DOWNLOAD_DIR=\"Downloads\"\n",
        )
        .unwrap();
        assert_eq!(xdg_download_dir(&home, Some(&cfg)), home.join("Downloads"));
        // Escaped quotes inside the value.
        std::fs::write(
            cfg.join("user-dirs.dirs"),
            "XDG_DOWNLOAD_DIR=\"$HOME/a \\\"b\\\"\"\n",
        )
        .unwrap();
        assert_eq!(xdg_download_dir(&home, Some(&cfg)), home.join("a \"b\""));
        // XDG_CONFIG_HOME unset or relative: ~/.config/user-dirs.dirs is read.
        let dot = home.join(".config");
        std::fs::create_dir_all(&dot).unwrap();
        std::fs::write(
            dot.join("user-dirs.dirs"),
            "XDG_DOWNLOAD_DIR=\"$HOME/FromDotConfig\"\n",
        )
        .unwrap();
        for xdg in [None, Some(PathBuf::from("relative-config"))] {
            let c = linux_config_home(&home, xdg);
            assert_eq!(c, dot);
            assert_eq!(
                xdg_download_dir(&home, Some(&c)),
                home.join("FromDotConfig")
            );
        }
        // An absolute XDG_CONFIG_HOME wins.
        assert_eq!(linux_config_home(&home, Some(cfg.clone())), cfg);
        assert_eq!(xdg_download_dir(&home, Some(&cfg)), home.join("a \"b\""));
        std::fs::remove_dir_all(&tmp).unwrap();
    }

    #[test]
    fn restricted_folders_are_only_android_data_and_obb_on_shared_storage() {
        for p in [
            "/sdcard/Android/data",
            "/sdcard/Android/data/com.example.app/files",
            "/sdcard/Android/obb/com.example.app/",
            "/storage/emulated/0/Android/data/x",
            "/storage/self/primary/Android/obb/y",
            "/sdcard/android/DATA",
        ] {
            assert!(restricted_path(p), "{p}");
        }
        for p in [
            "/sdcard",
            "/sdcard/Android",
            "/sdcard/Android/data2/com.x",
            "/sdcard/Download/Android/data",
            "/sdcard/Download/Android/obb",
            "/sdcard/DCIM",
        ] {
            assert!(!restricted_path(p), "{p}");
        }
    }

    #[test]
    fn upload_message_covers_success_cancel_failure_and_the_android_limit() {
        let file = vec![PathBuf::from("C:/tmp/a.jpg")];
        let sum = |files, dirs, bytes| UploadSummary {
            files,
            dirs,
            bytes,
            ..Default::default()
        };
        // One file: its remote name (after any " (1)" rename) and the folder.
        let mut s = sum(1, 0, 10);
        s.top = vec!["/sdcard/Download/a.jpg".into()];
        assert_eq!(
            upload_message(&file, "/sdcard/Download", &s),
            "Uploaded a.jpg to /sdcard/Download."
        );
        s.top = vec!["/sdcard/Download/a (1).jpg".into()];
        assert!(upload_message(&file, "/sdcard/Download", &s).contains("a (1).jpg"));
        // A folder tree with folders and files.
        let folder = vec![PathBuf::from("C:/tmp/Photos")];
        let m = upload_message(&folder, "/sdcard/Pictures", &sum(3, 2, 100));
        assert!(m.contains("3 file(s)"), "{m}");
        assert!(m.contains("2 folder(s)"), "{m}");
        assert!(m.contains("/sdcard/Pictures"), "{m}");
        assert_eq!(
            upload_message(&file, "/sdcard/Download", &sum(0, 1, 0)),
            "Uploaded 1 folder(s) to /sdcard/Download."
        );
        // Skipped special files are mentioned.
        let mut s = sum(1, 0, 10);
        s.skipped = 2;
        let m = upload_message(&file, "/sdcard/Download", &s);
        assert!(m.contains("2 item(s) skipped"), "{m}");
        // Nothing new (an existing empty folder was merged).
        let m = upload_message(&folder, "/sdcard/Download", &sum(0, 0, 0));
        assert!(m.contains("Nothing to upload"), "{m}");
        // Cancel says what already arrived.
        let mut s = sum(1, 0, 10);
        s.cancelled = true;
        let m = upload_message(&file, "/sdcard/Download", &s);
        assert!(m.contains("cancelled"), "{m}");
        assert!(m.contains("already sent"), "{m}");
        assert_eq!(
            upload_message(
                &file,
                "/sdcard/Download",
                &UploadSummary {
                    cancelled: true,
                    ..Default::default()
                }
            ),
            "Upload cancelled."
        );
        // One failed file among good ones: partial success with the reason.
        let mut s = sum(2, 1, 30);
        s.failed.push(lemrinux_android::browse::UploadFailure {
            name: "Photos/b.bin".into(),
            error: "I/O error".into(),
        });
        let m = upload_message(&folder, "/sdcard/Download", &s);
        assert!(m.contains("2 file(s)"), "{m}");
        assert!(m.contains("1 failed"), "{m}");
        assert!(m.contains("Photos/b.bin: I/O error"), "{m}");
        assert!(!m.contains("Could not upload"), "{m}");
        // All failed: no false success.
        let mut s = UploadSummary::default();
        s.failed.push(lemrinux_android::browse::UploadFailure {
            name: "x.bin".into(),
            error: "boom".into(),
        });
        let m = upload_message(&folder, "/sdcard/Download", &s);
        assert!(
            m.starts_with("Could not upload to /sdcard/Download:"),
            "{m}"
        );
        assert!(m.contains("x.bin: boom"), "{m}");
        // Fatal permission denied inside Android/data: the honest Android 11+
        // explanation, never "Uploaded".
        let mut s = UploadSummary::default();
        s.fatal = Some("Permission denied".into());
        s.failed.push(lemrinux_android::browse::UploadFailure {
            name: "/sdcard/Android/data/com.x/files".into(),
            error: "Permission denied".into(),
        });
        let m = upload_message(&folder, "/sdcard/Android/data/com.x/files", &s);
        assert_eq!(
            m,
            format!(
                "Could not upload to /sdcard/Android/data/com.x/files: {}",
                restricted_text()
            )
        );
        assert!(m.contains("Android 11"), "{m}");
        assert!(m.contains("Android 10"), "{m}");
        assert!(m.contains("adb root"), "{m}");
        assert!(!m.contains("Uploaded"), "{m}");
        // Permission denied elsewhere: no misleading Android/data story.
        let mut s = UploadSummary::default();
        s.fatal = Some("Permission denied".into());
        let m = upload_message(&file, "/sdcard/Download", &s);
        assert!(m.contains("does not allow writing"), "{m}");
        assert!(!m.contains("Android 11"), "{m}");
        // Phone gone mid-upload: says it is not connected and counts what arrived.
        let mut s = sum(1, 0, 10);
        s.fatal = Some("device offline".into());
        let m = upload_message(&file, "/sdcard/Download", &s);
        assert!(m.contains("not connected"), "{m}");
        assert!(m.contains("already sent"), "{m}");
    }

    #[test]
    fn list_and_change_errors_explain_restricted_folders() {
        assert_eq!(
            list_error_text("/sdcard/Android/data/com.x", "Permission denied"),
            restricted_text()
        );
        assert_eq!(
            list_error_text("/sdcard/DCIM", "Permission denied"),
            "Android does not allow opening this folder."
        );
        assert_eq!(
            change_error_text("/sdcard/Android/obb/com.x", "mkdir: Permission denied"),
            restricted_text()
        );
        assert_eq!(
            change_error_text("/sdcard/Documents", "Permission denied"),
            "Android does not allow changing this folder."
        );
        assert_eq!(
            list_error_text("/sdcard/DCIM", "device offline"),
            "The phone is not connected. Connect it again, then Refresh."
        );
        assert_eq!(list_error_text("/sdcard/DCIM", "weird"), "Failed: weird");
        // Reading `Android/data` itself fails the same way on Android 11+.
        assert_eq!(
            error_text("Permission denied"),
            "Android does not allow opening this folder."
        );
    }

    #[test]
    fn copy_job_labels_show_batch_size() {
        let phone = FileArgs::default();
        let pull = CopyJob::Pull {
            phone: phone.clone(),
            remote: "/sdcard/DCIM/a.jpg".into(),
            size: 1,
            open: false,
        };
        assert_eq!(pull.label(), "a.jpg");
        let push = CopyJob::Push {
            phone,
            items: vec![PathBuf::from("C:/x/One"), PathBuf::from("C:/y/Two")],
            dir: "/sdcard/Download".into(),
        };
        assert_eq!(push.label(), "One (+1)");
    }

    #[test]
    fn file_targets_have_platform_homes_and_rules() {
        let android = FileArgs {
            target: FileTarget::Android {
                serial: "S1".into(),
                transport_id: Some(3),
            },
            device: "Pixel".into(),
        };
        let apple = FileArgs {
            target: FileTarget::Apple {
                udid: "00008110-001".into(),
            },
            device: "iPhone".into(),
        };
        assert!(!android.is_apple());
        assert_eq!(android.home_path(), "/sdcard");
        assert_eq!(android.adb_target(), Some(Target::TransportId(3)));
        assert!(apple.is_apple());
        assert_eq!(apple.home_path(), "/");
        assert_eq!(apple.adb_target(), None);
        assert!(same_device(&android.target, &android.target.clone()));
        assert!(same_device(&apple.target, &apple.target.clone()));
        assert!(!same_device(&android.target, &apple.target));
        let android_serial = FileArgs {
            target: FileTarget::Android {
                serial: "S1".into(),
                transport_id: None,
            },
            device: String::new(),
        };
        assert!(same_device(&android.target, &android_serial.target));
        assert_eq!(android_serial.adb_target(), Some(Target::Serial("S1")));
        // Up: not at the Android shared root or the iOS virtual root; modify:
        // not at the iOS app list root (Android keeps its existing behavior).
        assert!(!can_up_for(false, "/sdcard"));
        assert!(!can_up_for(false, "/"));
        assert!(can_up_for(false, "/sdcard/Download"));
        assert!(!can_up_for(true, "/"));
        assert!(!can_up_for(true, ""));
        assert!(can_up_for(true, "/VLC"));
        assert!(can_modify_for(false, "/sdcard"));
        assert!(can_modify_for(false, "/sdcard/Download"));
        assert!(!can_modify_for(true, "/"));
        assert!(!can_modify_for(true, ""));
        assert!(can_modify_for(true, "/VLC"));
        assert!(can_modify_for(true, "/VLC/Sub"));
        let places = places_for(true);
        assert_eq!(places.len(), 1);
        assert_eq!(places[0].label, "File Sharing apps");
        assert_eq!(places[0].path, "/");
        assert!(!places_for(false).is_empty());
        assert!(places_for(false).iter().all(|p| p.path != "/"));
    }

    #[test]
    fn apple_errors_explain_file_sharing_instead_of_android() {
        let restricted = apple_list_error_text("/VLC", "Permission denied");
        assert_eq!(restricted, apple_restricted_text());
        assert!(restricted.contains("File Sharing"), "{restricted}");
        assert!(restricted.contains("Documents"), "{restricted}");
        assert!(restricted.contains("private"), "{restricted}");
        assert!(!restricted.contains("Android"), "{restricted}");
        // Traversal/private container paths hit the same explanation.
        assert_eq!(
            apple_list_error_text("/VLC/../Library", "weird error"),
            apple_restricted_text()
        );
        let not_sharing = apple_list_error_text(
            "/Gone",
            "Not found: app \"Gone\" is not installed or does not share files",
        );
        assert_eq!(not_sharing, apple_not_sharing_text());
        assert!(
            not_sharing.contains("does not share files"),
            "{not_sharing}"
        );
        let disconnected = apple_list_error_text("/VLC", "device not connected or not trusted");
        assert_eq!(disconnected, apple_not_connected_text());
        assert!(disconnected.contains("Trust"), "{disconnected}");
        assert_eq!(apple_list_error_text("/VLC", "weird"), "Failed: weird");

        // Changing the virtual root is refused with guidance, not "Failed".
        assert_eq!(
            apple_change_error_text(
                "/",
                "cannot write to the app list: open an app folder first"
            ),
            "The app list is not a folder you can change. Open an app folder first."
        );
        assert_eq!(
            apple_change_error_text("/VLC", "Permission denied"),
            apple_write_denied_text()
        );
        assert!(apple_write_denied_text().contains("Documents"));
        assert!(!apple_write_denied_text().contains("Android"));
        assert_eq!(
            apple_change_error_text("/VLC/../Library", "Permission denied"),
            apple_restricted_text()
        );
        assert_eq!(
            apple_change_error_text("/VLC", "app does not share files"),
            apple_not_sharing_text()
        );
        assert_eq!(
            apple_change_error_text("/VLC", "usbmuxd: connection refused"),
            apple_not_connected_text()
        );
    }

    #[test]
    fn apple_upload_messages_use_ios_guidance() {
        let file = vec![PathBuf::from("/tmp/a.jpg")];
        let folder = vec![PathBuf::from("/tmp/Photos")];
        let sum = |files, dirs, bytes| UploadSummary {
            files,
            dirs,
            bytes,
            ..Default::default()
        };
        // Success messages keep the shared counts/wording.
        let mut s = sum(1, 0, 10);
        s.top = vec!["/VLC/a.jpg".into()];
        assert_eq!(
            upload_message_for(true, &file, "/VLC", &s),
            "Uploaded a.jpg to /VLC."
        );
        let m = upload_message_for(true, &folder, "/VLC", &sum(2, 1, 30));
        assert!(m.contains("2 file(s)"), "{m}");
        assert!(m.contains("1 folder(s)"), "{m}");
        assert!(m.contains("/VLC"), "{m}");
        assert_eq!(
            upload_message_for(true, &folder, "/VLC", &sum(0, 0, 0)),
            "Nothing to upload: the folder already exists on the iPhone/iPad."
        );
        // Cancellation reports already-sent counts.
        let mut s = sum(1, 1, 10);
        s.cancelled = true;
        let m = upload_message_for(true, &folder, "/VLC", &s);
        assert!(m.contains("Upload cancelled"), "{m}");
        assert!(m.contains("already sent to /VLC"), "{m}");
        // Per-item failure continues and is counted.
        let mut s = sum(2, 1, 30);
        s.skipped = 1;
        s.failed.push(lemrinux_android::browse::UploadFailure {
            name: "Photos/b.bin".into(),
            error: "I/O error".into(),
        });
        let m = upload_message_for(true, &folder, "/VLC", &s);
        assert!(m.contains("2 file(s)"), "{m}");
        assert!(m.contains("Photos/b.bin: I/O error"), "{m}");
        assert!(m.contains("1 item(s) skipped"), "{m}");
        // Fatal root write is explained as the read-only app list.
        let mut s = UploadSummary::default();
        s.fatal = Some("cannot write to the app list: open an app folder first".into());
        let m = upload_message_for(true, &file, "/", &s);
        assert_eq!(
            m,
            format!(
                "Could not upload to /: {}",
                "The app list is not a folder you can upload to. Open an app folder first."
            )
        );
        assert!(!m.contains("Android"), "{m}");
        // Fatal app-not-sharing and trust failures get the iOS guidance.
        let mut s = sum(1, 0, 10);
        s.fatal = Some("Not found: app \"Gone\" is not installed or does not share files".into());
        let m = upload_message_for(true, &file, "/VLC", &s);
        assert!(m.contains("Upload stopped"), "{m}");
        assert!(m.contains("already sent to /VLC"), "{m}");
        assert!(m.contains("does not share files"), "{m}");
        assert!(!m.contains("Android"), "{m}");
        let mut s = UploadSummary::default();
        s.fatal = Some("device not connected or not trusted".into());
        let m = upload_message_for(true, &file, "/VLC", &s);
        assert!(m.contains("not connected"), "{m}");
        assert!(m.contains("Trust"), "{m}");
        let mut s = UploadSummary::default();
        s.fatal = Some("Permission denied".into());
        let m = upload_message_for(true, &file, "/VLC", &s);
        assert!(m.contains("does not allow writing"), "{m}");
        assert!(m.contains("Documents"), "{m}");
        assert!(!m.contains("Android 11"), "{m}");
        // A private/traversal destination uses the File Sharing explanation.
        let mut s = UploadSummary::default();
        s.fatal = Some("Permission denied".into());
        let m = upload_message_for(true, &file, "/VLC/../Library", &s);
        assert!(m.contains("File Sharing"), "{m}");
        assert!(m.contains("private"), "{m}");
        assert!(!m.contains("Android"), "{m}");
    }
}
