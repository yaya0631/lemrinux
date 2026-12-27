//! Files and folders dropped on the window (v2.5.1, folders v2.6): while an
//! Android phone is mirrored, a top-level `.apk` is installed and anything
//! else (files, whole folders recursively) goes to the phone's Download
//! folder `Download/phonescreen`, streamed through
//! `browse::push_items`. On iPhone/iPad a whole dropped batch goes to the
//! app picked once in the app picker (recursive files and folders through
//! `lemrinux_apple::files::push_items_to_app`). With the Files drawer open
//! the drop goes into the folder the drawer shows (`filewin::dropped_many`).
//! One job at a time, in a background thread; the window shows a progress
//! pill and a result toast.

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::AtomicBool;
use std::sync::mpsc::{channel, Sender};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use lemrinux_android::adb::{AdbClient, Target};
use lemrinux_android::browse::{self, UploadProgress, UploadSummary};
use lemrinux_android::files::{self, Installed, Kind};
use slint::winit_030::winit::event::WindowEvent;
use slint::winit_030::{EventResult, WinitWindowAccessor};
use slint::ComponentHandle;

use crate::{i18n, show_toast, AppWindow, APP};

/// One dropped item (file or folder) and the phone it goes to.
struct Job {
    path: PathBuf,
    kind: Kind,
    serial: String,
    transport_id: Option<u64>,
    device: String,
}

fn queue(ui: &AppWindow) -> &'static Mutex<Sender<Job>> {
    static Q: OnceLock<Mutex<Sender<Job>>> = OnceLock::new();
    Q.get_or_init(|| {
        let (tx, rx) = channel::<Job>();
        let weak = ui.as_weak();
        std::thread::spawn(move || {
            for job in rx {
                run(&weak, job);
            }
        });
        Mutex::new(tx)
    })
}

/// Sets the pill from any thread: `text` (empty hides it), `progress` 0..1.
fn pill(weak: &slint::Weak<AppWindow>, text: &str, progress: f32) {
    let text = text.to_string();
    let w = weak.clone();
    let _ = slint::invoke_from_event_loop(move || {
        if let Some(ui) = w.upgrade() {
            ui.set_transfer(text.into());
            ui.set_transfer_p(progress);
        }
    });
}

fn finished(weak: &slint::Weak<AppWindow>, t: String) {
    let w = weak.clone();
    let _ = slint::invoke_from_event_loop(move || {
        if let Some(ui) = w.upgrade() {
            ui.set_transfer("".into());
            ui.set_transfer_p(-1.0);
            show_toast(&ui, t);
        }
    });
}

/// Where a drop outside the Files drawer lands on the phone.
fn copy_target() -> &'static str {
    files::PHONE_DOWNLOAD_DIR
}

/// Folder name shown in messages for [`copy_target`].
fn copy_folder() -> &'static str {
    "Download/phonescreen"
}

/// Pill text while a file or folder is sent: name, and `(done/total)` once
/// there is more than one file.
fn copy_pill_text(name: &str, p: &UploadProgress) -> String {
    let (done, total) = if p.files_total > 0 {
        (p.files_done, p.files_total)
    } else {
        (p.dirs_done, p.dirs_total)
    };
    if total > 1 {
        trf!(
            "Sending {name} ({done}/{total})…",
            name = name,
            done = done,
            total = total
        )
    } else {
        trf!("Sending {name}…", name = name)
    }
}

/// Pill text while a dropped batch is sent to an iPhone/iPad app.
fn ios_pill_text(app: &str, p: &UploadProgress) -> String {
    let (done, total) = if p.files_total > 0 {
        (p.files_done, p.files_total)
    } else {
        (p.dirs_done, p.dirs_total)
    };
    if total > 1 {
        trf!(
            "Sending to {app} ({done}/{total})…",
            app = app,
            done = done,
            total = total
        )
    } else {
        trf!("Sending to {app}…", app = app)
    }
}

/// Toast after a closed-drawer iPhone/iPad drop: combined result with
/// counts, skipped items, first failure, cancellation, or the iOS
/// File Sharing/container/connection guidance.
fn ios_result_text(app: &str, s: &UploadSummary) -> String {
    let sent = s.files > 0 || s.dirs > 0;
    let skipped = |m: String| {
        if s.skipped > 0 {
            format!("{} {}", m, trf!("{n} item(s) skipped.", n = s.skipped))
        } else {
            m
        }
    };
    if let Some(fatal) = &s.fatal {
        let why = crate::filewin::apple_upload_fatal_text("", fatal);
        return if sent {
            trf!(
                "Upload stopped: {why} ({files} file(s) and {dirs} folder(s) were already sent to {app}).",
                why = why,
                files = s.files,
                dirs = s.dirs,
                app = app
            )
        } else {
            trf!("Could not send to {app}: {why}", app = app, why = why)
        };
    }
    if s.cancelled {
        return if sent {
            trf!(
                "Upload cancelled. {files} file(s) and {dirs} folder(s) were already sent to {app}.",
                files = s.files,
                dirs = s.dirs,
                app = app
            )
        } else {
            i18n::tr("Upload cancelled.")
        };
    }
    if let Some(first) = s.failed.first() {
        let mut detail = format!("{}: {}", first.name, first.error);
        if s.failed.len() > 1 {
            detail = format!("{detail}; +{} more", s.failed.len() - 1);
        }
        let msg = if sent {
            trf!(
                "Sent {files} file(s) and {dirs} folder(s) to {app}; {failed} failed: {detail}.",
                files = s.files,
                dirs = s.dirs,
                app = app,
                failed = s.failed.len(),
                detail = detail
            )
        } else {
            trf!(
                "Could not send to {app}: {failed} item(s) failed ({detail}).",
                app = app,
                failed = s.failed.len(),
                detail = detail
            )
        };
        return skipped(msg);
    }
    if !sent {
        return skipped(i18n::tr("Nothing to upload."));
    }
    let base = if s.files == 1 && s.dirs == 0 && s.top.len() == 1 {
        let saved = s.top[0]
            .rsplit('/')
            .next()
            .filter(|n| !n.is_empty())
            .unwrap_or("1");
        trf!(
            "{saved} sent to {app}. Open {app} or Files › On My iPhone.",
            saved = saved,
            app = app
        )
    } else if s.files == 0 {
        trf!(
            "Sent {dirs} folder(s) to {app}. Open {app} or Files › On My iPhone.",
            dirs = s.dirs,
            app = app
        )
    } else if s.dirs == 0 {
        trf!(
            "Sent {files} file(s) to {app}. Open {app} or Files › On My iPhone.",
            files = s.files,
            app = app
        )
    } else {
        trf!(
            "Sent {files} file(s) and {dirs} folder(s) to {app}. Open {app} or Files › On My iPhone.",
            files = s.files,
            dirs = s.dirs,
            app = app
        )
    };
    skipped(base)
}

/// Toast after a closed-drawer Android drop: saved, partly saved, cancelled
/// or failed, with the Android 11+ explanation when `dir` is `Android/data`
/// or `Android/obb`.
fn push_result_text(
    device: &str,
    folder: &str,
    dir: &str,
    is_dir: bool,
    name: &str,
    s: &UploadSummary,
) -> String {
    if let Some(fatal) = &s.fatal {
        let why = crate::filewin::upload_fatal_text(dir, fatal);
        return trf!("Could not send {name}: {why}", name = name, why = why);
    }
    if s.cancelled {
        return i18n::tr("Upload cancelled.");
    }
    if let Some(first) = s.failed.first() {
        let mut detail = format!("{}: {}", first.name, first.error);
        if s.failed.len() > 1 {
            detail = format!("{detail}; +{} more", s.failed.len() - 1);
        }
        if s.files > 0 || s.dirs > 0 {
            return trf!(
                "Saved {files} file(s) and {dirs} folder(s) on {device} › {folder}, but {failed} failed: {detail}.",
                files = s.files,
                dirs = s.dirs,
                device = device,
                folder = folder,
                failed = s.failed.len(),
                detail = detail
            );
        }
        return trf!(
            "Could not send {name}: {detail}.",
            name = name,
            detail = detail
        );
    }
    if s.files == 0 && s.dirs == 0 {
        return if s.skipped > 0 {
            trf!("Nothing to upload: {n} item(s) skipped.", n = s.skipped)
        } else {
            i18n::tr("Nothing to upload: the folder already exists on the phone.")
        };
    }
    // The phone-side name from `top` (it may have got " (1)"); for several
    // top-level items, the first plus the count.
    let saved = if s.top.len() == 1 {
        s.top[0]
            .rsplit('/')
            .next()
            .filter(|n| !n.is_empty())
            .unwrap_or(name)
            .to_string()
    } else if s.top.len() > 1 {
        let first = s.top[0].rsplit('/').next().unwrap_or(name);
        format!("{first} (+{})", s.top.len() - 1)
    } else {
        name.to_string()
    };
    let mut msg = if !is_dir && s.dirs == 0 && s.files == 1 {
        trf!(
            "Saved on {device} › {folder}: {saved}",
            device = device,
            folder = folder,
            saved = saved
        )
    } else {
        trf!(
            "Saved on {device} › {folder}: {saved} ({files} file(s), {dirs} folder(s)).",
            device = device,
            folder = folder,
            saved = saved,
            files = s.files,
            dirs = s.dirs
        )
    };
    if s.skipped > 0 {
        msg.push(' ');
        msg.push_str(&trf!("{n} item(s) skipped.", n = s.skipped));
    }
    msg
}

fn run(weak: &slint::Weak<AppWindow>, job: Job) {
    let name = job
        .path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let client = AdbClient::default();
    let target = match job.transport_id {
        Some(id) => Target::TransportId(id),
        None => Target::Serial(&job.serial),
    };
    let device = &job.device;
    let t = Instant::now();
    match job.kind {
        Kind::Copy => {
            let target_dir = copy_target();
            let is_dir = job.path.is_dir();
            let start = trf!("Sending {name}…", name = name);
            pill(weak, &start, 0.0);
            let mut last = Instant::now();
            let mut first = true;
            let w = weak.clone();
            let label_name = name.clone();
            let mut progress = move |p: &UploadProgress| {
                // The first report carries the totals from the local walk, so
                // the bar shows a real percentage right away.
                if !first && last.elapsed() < Duration::from_millis(100) {
                    return;
                }
                first = false;
                last = Instant::now();
                let text = copy_pill_text(&label_name, p);
                pill(&w, &text, p.fraction().unwrap_or(0.0));
            };
            let cancel = AtomicBool::new(false);
            let summary = browse::push_items(
                &client,
                &target,
                std::slice::from_ref(&job.path),
                target_dir,
                &mut progress,
                &cancel,
            );
            if summary.ok() {
                log::info!(
                    "drop: {} (folder: {is_dir}) to {target_dir} on {device}: {} file(s), {} folder(s), {} bytes in {:?}",
                    job.path.display(),
                    summary.files,
                    summary.dirs,
                    summary.bytes,
                    t.elapsed()
                );
            } else {
                log::warn!(
                    "drop: {} to {target_dir} on {device} ended: fatal={:?} cancelled={} failed={}",
                    job.path.display(),
                    summary.fatal,
                    summary.cancelled,
                    summary.failed.len()
                );
            }
            let text = push_result_text(device, copy_folder(), target_dir, is_dir, &name, &summary);
            finished(weak, text);
        }
        Kind::Install => {
            let size = std::fs::metadata(&job.path).map(|m| m.len()).unwrap_or(0);
            let start = trf!("Installing {name}…", name = name);
            pill(weak, &start, 0.0);
            let mut last = Instant::now();
            let w = weak.clone();
            let mut progress = move |n: u64| {
                if last.elapsed().as_millis() >= 100 && size > 0 {
                    last = Instant::now();
                    pill(&w, &start, (n as f64 / size as f64).min(1.0) as f32);
                }
            };
            // The copy is most of the time; the install itself has no progress.
            let r = files::install_apk(&client, &target, &job.path, &mut progress);
            match r {
                Ok(Installed::Ok) => {
                    log::info!(
                        "drop: installed {} on {device} in {:?}",
                        job.path.display(),
                        t.elapsed()
                    );
                    finished(
                        weak,
                        trf!(
                            "{name} is installed on {device}.",
                            name = name,
                            device = device
                        ),
                    );
                }
                Ok(Installed::Failed(why)) => {
                    log::warn!("drop: install {} failed: {why}", job.path.display());
                    finished(
                        weak,
                        trf!("{name} was not installed: {why}", name = name, why = why),
                    );
                }
                Err(e) => {
                    log::warn!("drop: install {} failed: {e}", job.path.display());
                    finished(
                        weak,
                        trf!("{name} was not installed: {e}", name = name, e = e),
                    );
                }
            }
        }
    }
    pill(weak, "", -1.0);
}

/// The phone files go to: the one being mirrored, if any.
fn phone() -> Option<(String, Option<u64>, String)> {
    APP.with_borrow(|a| {
        a.android.as_ref()?;
        let d = a.apps_device.as_ref()?;
        Some((
            d.primary.serial.clone(),
            d.primary.transport_id,
            d.name.display.clone(),
        ))
    })
}

/// Watches the window for files and folders dragged in from the file manager.
pub fn install(ui: &AppWindow) {
    install_ios(ui);
    let weak = ui.as_weak();
    // winit sends one `DroppedFile` per item and no "finished" event, so the
    // paths are collected and sent together after a short pause (or when the
    // drag is cancelled). `gen` drops a timer that belongs to an older batch.
    let pending: Rc<RefCell<Vec<PathBuf>>> = Rc::new(RefCell::new(Vec::new()));
    let gen: Rc<Cell<u64>> = Rc::new(Cell::new(0));
    ui.window().on_winit_window_event(move |_, ev| {
        let Some(ui) = weak.upgrade() else {
            return EventResult::Propagate;
        };
        match ev {
            WindowEvent::HoveredFile(_) => {
                let apple = ui.get_screen().as_str() != "android";
                ui.set_drop_hover(true);
                ui.set_drop_apple(apple);
                ui.set_drop_ok(if apple {
                    ui.get_mode_active().as_str() == "apple"
                } else {
                    phone().is_some() || ui.get_drawer_files()
                });
                EventResult::PreventDefault
            }
            WindowEvent::HoveredFileCancelled => {
                ui.set_drop_hover(false);
                if !pending.borrow().is_empty() {
                    gen.set(gen.get() + 1);
                    let paths = std::mem::take(&mut *pending.borrow_mut());
                    drop_files(&ui, paths);
                }
                EventResult::PreventDefault
            }
            WindowEvent::DroppedFile(path) => {
                ui.set_drop_hover(false);
                pending.borrow_mut().push(path.clone());
                gen.set(gen.get() + 1);
                let my = gen.get();
                let pending = pending.clone();
                let gen = gen.clone();
                let weak = weak.clone();
                slint::Timer::single_shot(Duration::from_millis(160), move || {
                    if gen.get() != my {
                        return;
                    }
                    let paths = std::mem::take(&mut *pending.borrow_mut());
                    if paths.is_empty() {
                        return;
                    }
                    if let Some(ui) = weak.upgrade() {
                        drop_files(&ui, paths);
                    }
                });
                EventResult::PreventDefault
            }
            _ => EventResult::Propagate,
        }
    });
}

/// Sends one batch of dropped items: into the folder open in the Files drawer
/// when it is open, else to the mirroring Android phone's Download folder
/// (top-level `.apk` files install), else to the iPhone/iPad app picker.
fn drop_files(ui: &AppWindow, paths: Vec<PathBuf>) {
    if paths.is_empty() {
        return;
    }
    // The Files drawer is open: everything goes into the folder it shows.
    if crate::filewin::dropped_many(ui, &paths) {
        return;
    }
    if ui.get_screen().as_str() != "android" {
        ios::dropped(ui, paths);
        return;
    }
    let Some((serial, transport_id, device)) = phone() else {
        show_toast(
            ui,
            i18n::tr("Start mirroring an Android phone first, then drop files and folders here."),
        );
        return;
    };
    for path in paths {
        // Only top-level .apk files install; an .apk inside a dropped folder
        // is copied with the rest of the folder.
        let kind = if path.is_file() && files::kind(&path) == Kind::Install {
            Kind::Install
        } else {
            Kind::Copy
        };
        let _ = queue(ui).lock().unwrap().send(Job {
            path,
            kind,
            serial: serial.clone(),
            transport_id,
            device: device.clone(),
        });
    }
}

/// Registers the iPhone/iPad app picker's callbacks.
fn install_ios(ui: &AppWindow) {
    let weak = ui.as_weak();
    ui.on_files_pick(move |i| {
        if let Some(ui) = weak.upgrade() {
            ios::pick(&ui, i);
        }
    });
    let weak = ui.as_weak();
    ui.on_files_close(move || {
        if let Some(ui) = weak.upgrade() {
            ios::close(&ui);
        }
    });
}

/// iPhone/iPad (Apple Driver mode): the files go into the Documents folder of an app with
/// File Sharing (lemrinux_apple::files).
mod ios {
    use std::cell::RefCell;
    use std::path::PathBuf;
    use std::sync::atomic::AtomicBool;
    use std::time::{Duration, Instant};

    use slint::ComponentHandle;

    use super::{finished, ios_pill_text, ios_result_text, pill};
    use crate::{app_letters, app_tint, i18n, show_toast, AppRow, AppWindow};
    use lemrinux_core::files::UploadProgress;

    thread_local! {
        /// Files and folders waiting for the user to pick an app.
        static PENDING: RefCell<Vec<PathBuf>> = const { RefCell::new(Vec::new()) };
        /// (bundle id, name) of the apps shown.
        static APPS: RefCell<Vec<(String, String)>> = const { RefCell::new(Vec::new()) };
    }

    /// The File Sharing apps: (bundle id, name). `Err(None)`: no message to show.
    fn list_apps() -> Result<Vec<(String, String)>, Option<String>> {
        let udid = crate::apple::file_device().ok_or(None)?;
        crate::apple::block_on(lemrinux_apple::files::sharing_apps(&udid)).map_err(|e| {
            log::warn!("files: app list failed: {e}");
            None
        })
    }

    fn set_title(ui: &AppWindow) {
        let n = PENDING.with_borrow(Vec::len);
        let t = trf!("Send {n} item(s) to an app on the iPhone/iPad", n = n);
        ui.set_files_title(t.into());
    }

    fn list_error(m: Option<String>) -> String {
        if let Some(m) = m {
            return m;
        }
        i18n::tr("Could not read the iPhone/iPad apps. Check that the device is connected in Apple Driver mode and trusted.")
    }

    /// A whole dropped batch (files and folders) goes to the app picker once.
    pub fn dropped(ui: &AppWindow, paths: Vec<PathBuf>) {
        if paths.is_empty() {
            return;
        }
        if ui.get_mode_active().as_str() != "apple" {
            show_toast(
                ui,
                i18n::tr("Sending files and folders to an iPhone/iPad needs Apple Driver mode (Lemrinux Studio cannot)."),
            );
            return;
        }
        let first = PENDING.with_borrow_mut(|p| {
            let was_empty = p.is_empty();
            p.extend(paths);
            was_empty
        });
        set_title(ui);
        if !first || ui.get_files_open() {
            return;
        }
        ui.set_files_open(true);
        ui.set_files_busy(true);
        ui.set_files_apps(std::rc::Rc::new(slint::VecModel::<AppRow>::default()).into());
        ui.set_files_status(i18n::tr("Reading the iPhone/iPad apps…").into());
        let weak = ui.as_weak();
        std::thread::spawn(move || {
            let r = list_apps();
            let _ = slint::invoke_from_event_loop(move || {
                let Some(ui) = weak.upgrade() else { return };
                ui.set_files_busy(false);
                let apps = match r {
                    Ok(a) => a,
                    Err(m) => {
                        let m = list_error(m);
                        ui.set_files_status(m.into());
                        return;
                    }
                };
                let rows: Vec<AppRow> = apps
                    .iter()
                    .map(|(b, n)| AppRow {
                        name: n.as_str().into(),
                        sub: b.as_str().into(),
                        letter: app_letters(n).into(),
                        tint: app_tint(b),
                    })
                    .collect();
                let status = if rows.is_empty() {
                    i18n::tr("No app accepts files (File Sharing). Install e.g. VLC or Documents from the App Store.")
                } else {
                    i18n::tr(
                        "Pick an app: the files and folders go to its Documents folder and show in Files › On My iPhone.",
                    )
                };
                ui.set_files_status(status.into());
                APPS.with_borrow_mut(|a| *a = apps);
                ui.set_files_apps(std::rc::Rc::new(slint::VecModel::from(rows)).into());
            });
        });
    }

    pub fn close(ui: &AppWindow) {
        ui.set_files_open(false);
        PENDING.with_borrow_mut(Vec::clear);
    }

    pub fn pick(ui: &AppWindow, index: i32) {
        let Some((bundle, app)) = APPS.with_borrow(|a| a.get(index.max(0) as usize).cloned())
        else {
            return;
        };
        let paths = PENDING.with_borrow_mut(std::mem::take);
        if paths.is_empty() {
            return;
        }
        ui.set_files_open(false);
        let weak = ui.as_weak();
        std::thread::spawn(move || {
            let Some(udid) = crate::apple::file_device() else {
                let msg = i18n::tr(
                    "The iPhone/iPad is not connected. Connect it in Apple Driver mode, unlock it and tap Trust, then try again.",
                );
                finished(&weak, msg);
                return;
            };
            let t = Instant::now();
            let start = ios_pill_text(&app, &UploadProgress::default());
            pill(&weak, &start, 0.0);
            let app_for_progress = app.clone();
            let pweak = weak.clone();
            let mut last = Instant::now();
            let mut first = true;
            let mut progress = move |p: &UploadProgress| {
                if !first && last.elapsed() < Duration::from_millis(100) {
                    return;
                }
                first = false;
                last = Instant::now();
                let text = ios_pill_text(&app_for_progress, p);
                pill(&pweak, &text, p.fraction().unwrap_or(0.0));
            };
            let cancel = AtomicBool::new(false);
            let summary = crate::apple::block_on(lemrinux_apple::files::push_items_to_app(
                &udid,
                &bundle,
                &app,
                &paths,
                &mut progress,
                &cancel,
            ));
            if summary.ok() {
                log::info!(
                    "drop: {} item(s) to {bundle}/Documents on {udid}: {} file(s), {} folder(s), {} bytes in {:?}",
                    paths.len(),
                    summary.files,
                    summary.dirs,
                    summary.bytes,
                    t.elapsed()
                );
            } else {
                log::warn!(
                    "drop: to {bundle}/Documents on {udid} ended: fatal={:?} cancelled={} failed={}",
                    summary.fatal,
                    summary.cancelled,
                    summary.failed.len()
                );
            }
            let text = ios_result_text(&app, &summary);
            finished(&weak, text);
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lemrinux_android::browse::UploadFailure;

    fn sum(files: u64, dirs: u64) -> UploadSummary {
        UploadSummary {
            files,
            dirs,
            ..Default::default()
        }
    }

    #[test]
    fn pill_shows_counts_only_for_several_files() {
        let mut p = UploadProgress::default();
        assert_eq!(copy_pill_text("a.jpg", &p), "Sending a.jpg…");
        p.files_done = 2;
        p.files_total = 3;
        assert_eq!(copy_pill_text("Photos", &p), "Sending Photos (2/3)…");
        // A tree of only empty folders counts folders instead.
        let p = UploadProgress {
            dirs_done: 1,
            dirs_total: 4,
            ..Default::default()
        };
        assert_eq!(copy_pill_text("Empty", &p), "Sending Empty (1/4)…");
    }

    #[test]
    fn closed_drawer_drop_messages_are_honest() {
        // One file: the phone-side name (after a " (1)" rename) is shown.
        let mut s = sum(1, 0);
        s.top = vec!["/sdcard/Download/a (1).jpg".into()];
        assert_eq!(
            push_result_text("Pixel", "Download", "/sdcard/Download", false, "a.jpg", &s),
            "Saved on Pixel › Download: a (1).jpg"
        );
        // A folder tree: counts and folder name.
        let mut s = sum(3, 2);
        s.top = vec!["/sdcard/Download/Photos".into()];
        let m = push_result_text("Pixel", "Download", "/sdcard/Download", true, "Photos", &s);
        assert_eq!(
            m,
            "Saved on Pixel › Download: Photos (3 file(s), 2 folder(s))."
        );
        // Several dropped items.
        let mut s = sum(2, 1);
        s.top = vec!["/sdcard/Download/One".into(), "/sdcard/Download/Two".into()];
        let m = push_result_text("Pixel", "Download", "/sdcard/Download", true, "One", &s);
        assert!(m.contains("One (+1)"), "{m}");
        // Skipped links/files are mentioned.
        let mut s = sum(1, 0);
        s.top = vec!["/sdcard/Download/Photos".into()];
        s.skipped = 2;
        let m = push_result_text("Pixel", "Download", "/sdcard/Download", true, "Photos", &s);
        assert!(m.ends_with("2 item(s) skipped."), "{m}");
        let mut s = UploadSummary::default();
        s.skipped = 1;
        assert_eq!(
            push_result_text("Pixel", "Download", "/sdcard/Download", false, "link", &s),
            "Nothing to upload: 1 item(s) skipped."
        );
        // Nothing new (merged into an existing empty folder).
        let m = push_result_text(
            "Pixel",
            "Download",
            "/sdcard/Download",
            true,
            "Empty",
            &sum(0, 0),
        );
        assert!(m.contains("Nothing to upload"), "{m}");
        // One file failed, the rest arrived.
        let mut s = sum(2, 1);
        s.top = vec!["/sdcard/Download/Photos".into()];
        s.failed.push(UploadFailure {
            name: "Photos/b.bin".into(),
            error: "I/O error".into(),
        });
        let m = push_result_text("Pixel", "Download", "/sdcard/Download", true, "Photos", &s);
        assert!(m.contains("Saved 2 file(s) and 1 folder(s)"), "{m}");
        assert!(m.contains("1 failed"), "{m}");
        assert!(m.contains("Photos/b.bin: I/O error"), "{m}");
        // Everything failed: no "Saved".
        let mut s = UploadSummary::default();
        s.failed.push(UploadFailure {
            name: "x.bin".into(),
            error: "boom".into(),
        });
        assert_eq!(
            push_result_text("Pixel", "Download", "/sdcard/Download", true, "Stuff", &s),
            "Could not send Stuff: x.bin: boom."
        );
        // Android/data on Android 11+: the explanation, never "Saved".
        let mut s = UploadSummary::default();
        s.fatal = Some("Permission denied".into());
        let m = push_result_text(
            "Pixel",
            "Download",
            "/sdcard/Android/data/com.x/files",
            true,
            "files",
            &s,
        );
        assert!(m.starts_with("Could not send files:"), "{m}");
        assert!(m.contains("Android 11"), "{m}");
        assert!(m.contains("Android 10"), "{m}");
        assert!(m.contains("adb root"), "{m}");
        assert!(!m.contains("Saved"), "{m}");
        // Cancelled has its own line.
        let s = UploadSummary {
            cancelled: true,
            ..Default::default()
        };
        assert_eq!(
            push_result_text("Pixel", "Download", "/sdcard/Download", false, "a", &s),
            "Upload cancelled."
        );
    }

    #[test]
    fn ios_pill_counts_files_or_empty_folders() {
        let mut p = UploadProgress::default();
        assert_eq!(ios_pill_text("VLC", &p), "Sending to VLC…");
        p.files_done = 2;
        p.files_total = 5;
        assert_eq!(ios_pill_text("VLC", &p), "Sending to VLC (2/5)…");
        let p = UploadProgress {
            dirs_done: 1,
            dirs_total: 3,
            ..Default::default()
        };
        assert_eq!(
            ios_pill_text("Documents", &p),
            "Sending to Documents (1/3)…"
        );
    }

    #[test]
    fn ios_drop_results_cover_success_failures_cancel_and_limits() {
        // One file: its remote name after a " (1)" rename.
        let mut s = sum(1, 0);
        s.top = vec!["/VLC/a (1).jpg".into()];
        assert_eq!(
            ios_result_text("VLC", &s),
            "a (1).jpg sent to VLC. Open VLC or Files › On My iPhone."
        );
        // Folders, files, both, plus skipped items.
        let s = sum(0, 2);
        assert_eq!(
            ios_result_text("VLC", &s),
            "Sent 2 folder(s) to VLC. Open VLC or Files › On My iPhone."
        );
        let s = sum(3, 0);
        assert_eq!(
            ios_result_text("VLC", &s),
            "Sent 3 file(s) to VLC. Open VLC or Files › On My iPhone."
        );
        let mut s = sum(2, 1);
        s.skipped = 2;
        assert_eq!(
            ios_result_text("VLC", &s),
            "Sent 2 file(s) and 1 folder(s) to VLC. Open VLC or Files › On My iPhone. 2 item(s) skipped."
        );
        assert_eq!(
            ios_result_text("VLC", &UploadSummary::default()),
            "Nothing to upload."
        );
        // Per-item failure continues, shows first reason and the rest count.
        let mut s = sum(2, 1);
        s.skipped = 1;
        s.failed.push(UploadFailure {
            name: "Photos/b.bin".into(),
            error: "I/O error".into(),
        });
        s.failed.push(UploadFailure {
            name: "c.bin".into(),
            error: "disk full".into(),
        });
        let m = ios_result_text("VLC", &s);
        assert!(m.starts_with("Sent 2 file(s) and 1 folder(s) to VLC; 2 failed: Photos/b.bin: I/O error; +1 more."), "{m}");
        assert!(m.ends_with("1 item(s) skipped."), "{m}");
        let mut s = UploadSummary::default();
        s.failed.push(UploadFailure {
            name: "x.bin".into(),
            error: "boom".into(),
        });
        assert_eq!(
            ios_result_text("VLC", &s),
            "Could not send to VLC: 1 item(s) failed (x.bin: boom)."
        );
        // Cancellation reports what already arrived.
        let mut s = sum(1, 1);
        s.cancelled = true;
        assert_eq!(
            ios_result_text("VLC", &s),
            "Upload cancelled. 1 file(s) and 1 folder(s) were already sent to VLC."
        );
        let s = UploadSummary {
            cancelled: true,
            ..Default::default()
        };
        assert_eq!(ios_result_text("VLC", &s), "Upload cancelled.");
        // Fatal: not sharing, disconnected, write denied, read-only app list.
        let mut s = UploadSummary::default();
        s.fatal = Some("Not found: app \"Gone\" is not installed or does not share files".into());
        let m = ios_result_text("Gone", &s);
        assert!(m.starts_with("Could not send to Gone:"), "{m}");
        assert!(m.contains("does not share files"), "{m}");
        assert!(!m.contains("Android"), "{m}");
        let mut s = sum(1, 0);
        s.fatal = Some("device not connected or not trusted".into());
        let m = ios_result_text("VLC", &s);
        assert!(m.starts_with("Upload stopped: "), "{m}");
        assert!(
            m.contains("(1 file(s) and 0 folder(s) were already sent to VLC)."),
            "{m}"
        );
        assert!(m.contains("not connected"), "{m}");
        assert!(m.contains("Trust"), "{m}");
        let mut s = UploadSummary::default();
        s.fatal = Some("cannot write to the app list: open an app folder first".into());
        let m = ios_result_text("VLC", &s);
        assert!(
            m.contains("The app list is not a folder you can upload to"),
            "{m}"
        );
        assert!(!m.contains("Android"), "{m}");
        let mut s = UploadSummary::default();
        s.fatal = Some("Permission denied".into());
        let m = ios_result_text("VLC", &s);
        assert!(m.contains("does not allow writing"), "{m}");
        assert!(m.contains("Documents"), "{m}");
        assert!(!m.contains("Android 11"), "{m}");
        let mut s = UploadSummary::default();
        s.fatal = Some("only an app's Documents folder can be accessed; other app containers stay private to iOS".into());
        let m = ios_result_text("VLC", &s);
        assert!(m.contains("private"), "{m}");
        assert!(m.contains("Documents"), "{m}");
        assert!(!m.contains("Android"), "{m}");
    }
}
