//! v2.6: the selected Android phone's files, in the drawer under the picture.
//!
//! The drawer browses the phone's shared storage over the ADB sync protocol
//! (`lemrinux_android::browse`), copies files to the PC (`~/Downloads/phonescreen`)
//! and uploads files and folders (picked with Upload, or dropped on the window) into the folder that
//! is open, recursively and streamed (`browse::push_items`). Copies run one at
//! a time on their own thread with progress and cancel; browsing stays
//! responsive meanwhile. State lives in the Slint `Files` global.
//!
//! Android 11 and newer keep USB tools (adbd) out of other apps' `Android/data`
//! and `Android/obb`. Uploads there work on Android 10 or older, on a rooted
//! phone with `adb root`, and in any folder the phone lets the drawer open;
//! when the phone says permission denied the drawer explains that limit.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{channel, Sender};
use std::time::{Duration, Instant};

use slint::{ComponentHandle, ModelRc, VecModel};
use lemrinux_android::adb::{AdbClient, Target};
use lemrinux_android::browse::{self, CopyError, Entry, UploadProgress, UploadSummary};

use crate::filepick::{self, PickError};
use crate::{i18n, show_toast, AppWindow, FileRow, Files, PlaceRow};

/// The phone the drawer shows.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FileArgs {
    pub serial: String,
    pub transport_id: Option<u64>,
    pub device: String,
}

impl FileArgs {
    fn target(&self) -> Target<'_> {
        match self.transport_id {
            Some(id) => Target::TransportId(id),
            None => Target::Serial(&self.serial),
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

struct State {
    /// The phone shown; `None` until the drawer first opens.
    phone: Option<FileArgs>,
    path: String,
    entries: Vec<Entry>,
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
    PullFailed(CopyError),
    Pushed {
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
            .map(|e| FileRow {
                name: e.name.clone().into(),
                size: if e.is_dir() {
                    "".into()
                } else {
                    size_text(e.size).into()
                },
                date: date_text(e.mtime).into(),
                dir: e.is_dir(),
                icon: icon_for(e).into(),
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
    let f = ui.global::<Files>();
    f.set_path(path.clone().into());
    f.set_phase("loading".into());
    let weak = ui.as_weak();
    std::thread::spawn(move || {
        let r = browse::list(&AdbClient::default(), &phone.target(), &path, hidden);
        let _ = slint::invoke_from_event_loop(move || {
            let Some(ui) = weak.upgrade() else { return };
            if ST.with_borrow(|s| s.gen) != gen {
                return;
            }
            let f = ui.global::<Files>();
            match r {
                Ok(v) => {
                    ST.with_borrow_mut(|s| s.entries = v);
                    show_entries(&ui);
                    f.set_phase("ready".into());
                }
                Err(e) => {
                    log::warn!("files: list {path}: {e}");
                    f.set_message(list_error_text(&path, &e.to_string()).into());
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
        ["/android/data", "/android/obb"].iter().any(|sub| {
            low == format!("{root}{sub}") || low.starts_with(&format!("{root}{sub}/"))
        })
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
    let sent = s.files > 0 || s.dirs > 0;
    if let Some(fatal) = &s.fatal {
        let why = upload_fatal_text(dir, fatal);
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
                dir = dir, failed = s.failed.len(), detail = detail
            )
        };
        return skipped(msg);
    }
    if !sent {
        return if s.skipped > 0 {
            skipped(i18n::tr("Nothing to upload."))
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
        trf!("Uploaded {dirs} folder(s) to {dir}.", dirs = s.dirs, dir = dir)
    } else if s.dirs == 0 {
        trf!("Uploaded {files} file(s) to {dir}.", files = s.files, dir = dir)
    } else {
        trf!(
            "Uploaded {files} file(s) and {dirs} folder(s) to {dir}.",
            files = s.files, dirs = s.dirs, dir = dir
        )
    };
    skipped(msg)
}

fn entry_at(i: i32) -> Option<(FileArgs, String, Entry)> {
    ST.with_borrow(|s| {
        let e = s.entries.get(usize::try_from(i).ok()?)?.clone();
        Some((s.phone.clone()?, browse::join(&s.path, &e.name), e))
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
        let client = AdbClient::default();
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
                        .map_err(CopyError::from)
                        .and_then(|_| {
                            browse::pull(
                                &client,
                                &phone.target(),
                                remote,
                                &dir,
                                &mut progress,
                                &CANCEL,
                            )
                        });
                    match r {
                        Ok(path) => Outcome::Pulled {
                            name: label.clone(),
                            path,
                            open: *open,
                        },
                        Err(e) => Outcome::PullFailed(e),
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
                    let summary = browse::push_items(
                        &client,
                        &phone.target(),
                        items,
                        dir,
                        &mut progress,
                        &CANCEL,
                    );
                    Outcome::Pushed {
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
                    Outcome::PullFailed(CopyError::Cancelled) => {
                        notice(&ui, i18n::tr("Cancelled."))
                    }
                    Outcome::PullFailed(CopyError::Adb(e)) => {
                        log::warn!("files: copy failed: {e}");
                        notice(&ui, error_text(&e.to_string()));
                    }
                    Outcome::Pushed {
                        items,
                        dir,
                        summary,
                        elapsed,
                    } => {
                        let msg = upload_message(&items, &dir, &summary);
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
        "bat", "cmd", "ps1", "vbs", "wsf", "hta", "lnk", "docm", "xlsm", "pptm",
        "pyw", "sct", "ws", "msp",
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
/// `target` is the folder being changed, for the Android 11+ explanation
/// when the phone refuses `Android/data` or `Android/obb`.
fn change(
    ui: &AppWindow,
    target: String,
    ok: String,
    work: impl FnOnce(&AdbClient, &Target) -> lemrinux_android::adb::Result<()> + Send + 'static,
) {
    let Some(phone) = ST.with_borrow(|s| s.phone.clone()) else {
        return;
    };
    let weak = ui.as_weak();
    std::thread::spawn(move || {
        let r = work(&AdbClient::default(), &phone.target());
        let _ = slint::invoke_from_event_loop(move || {
            let Some(ui) = weak.upgrade() else { return };
            match r {
                Ok(()) => {
                    if !ok.is_empty() {
                        notice(&ui, ok);
                    }
                }
                Err(e) => notice(&ui, change_error_text(&target, &e.to_string())),
            }
            go(&ui, current_path());
        });
    });
}

/// Registers the drawer's callbacks; call once at start.
pub fn install(ui: &AppWindow) {
    let f = ui.global::<Files>();
    let places: Vec<PlaceRow> = browse::QUICK_DIRS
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
        .collect();
    f.set_places(ModelRc::from(Rc::new(VecModel::from(places))));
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
        change(&ui, target, ok, move |c, t| browse::delete(c, t, &path));
    });
    let weak = ui.as_weak();
    f.on_new_folder(move |name| {
        let Some(ui) = weak.upgrade() else { return };
        let Some(name) = lemrinux_android::files::safe_name(name.as_str()) else {
            notice(&ui, i18n::tr("That folder name cannot be used."));
            return;
        };
        let dir = browse::join(&current_path(), &name);
        let target = dir.clone();
        change(&ui, target, String::new(), move |c, t| {
            browse::make_dir(c, t, &dir)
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
        let weak = ui.as_weak();
        std::thread::spawn(move || {
            let r = filepick::pick(folder);
            let _ = slint::invoke_from_event_loop(move || {
                PICKING.with(|p| p.set(false));
                let Some(ui) = weak.upgrade() else { return };
                match r {
                    Ok(paths) if !paths.is_empty() => {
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

/// Shows `phone` in the drawer: a new phone starts at `/sdcard`, the same
/// phone keeps its folder and refreshes.
pub fn show(ui: &AppWindow, phone: FileArgs) {
    ui.global::<Files>().set_device(phone.device.clone().into());
    // Always keep the newest target: a reconnected phone has a new transport id.
    let same = ST.with_borrow_mut(|s| {
        let same = s.phone.as_ref().map(|p| &p.serial) == Some(&phone.serial);
        s.phone = Some(phone);
        same
    });
    if same {
        go(ui, current_path());
        return;
    }
    ST.with_borrow_mut(|s| s.entries.clear());
    notice(ui, String::new());
    go(ui, "/sdcard".into());
}

/// Files and folders dropped on the window while the drawer shows a phone:
/// all go into the folder that is open, on every platform. Recursive folders
/// and free names are handled by `browse::push_items` on the copy thread.
/// False when the drawer is closed (filedrop handles it).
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
    let mut dir = current_path();
    if dir.is_empty() {
        dir = "/sdcard".into();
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
        for n in ["setup.sh", "a.py", "x.desktop", "y.AppImage", "z.bin", "noext"] {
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
        std::fs::write(cfg.join("user-dirs.dirs"), "XDG_DOWNLOAD_DIR=\"Downloads\"\n").unwrap();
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
            assert_eq!(xdg_download_dir(&home, Some(&c)), home.join("FromDotConfig"));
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
            upload_message(&file, "/sdcard/Download", &UploadSummary { cancelled: true, ..Default::default() }),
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
        assert!(m.starts_with("Could not upload to /sdcard/Download:"), "{m}");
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
        assert_eq!(m, format!("Could not upload to /sdcard/Android/data/com.x/files: {}", restricted_text()));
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
}
