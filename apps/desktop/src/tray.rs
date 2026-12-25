//! Linux tray icon (`Close to the tray`), "Start with Linux" and one window per user.
//!
//! The icon is a StatusNotifierItem (`org.kde.StatusNotifierItem`) served through
//! D-Bus; the XFCE panel shows it via the Status Notifier plugin. The icon is
//! created lazily when the window is first hidden or "Close to the tray" is on,
//! and removed when the app quits.
//!
//! One window per user: the first Lemrinux listens on a Unix socket and a second
//! start asks it to show its window instead. Autostart is a `.desktop` file in
//! `~/.config/autostart`.

use std::io::{Read, Write};
use std::net::Shutdown;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use ksni::blocking::{Handle, TrayMethods};
use ksni::menu::{MenuItem, StandardItem};

/// Command-line flag of the "Start with Linux" entry.
pub const BACKGROUND_ARG: &str = "--background";

/// True while the window is hidden in the tray (no work for it then).
pub static HIDDEN: AtomicBool = AtomicBool::new(false);

/// What the tray asks the window to do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    /// Left click: show the window, or hide it when it is shown.
    Toggle,
    /// Menu "Open", or a second Lemrinux was started.
    Show,
    Quit,
}

type Handler = Arc<dyn Fn(Event) + Send + Sync>;

static HANDLER: Mutex<Option<Handler>> = Mutex::new(None);
static ICON: Mutex<Option<Handle<LemrinuxTray>>> = Mutex::new(None);

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn emit(e: Event) {
    // Clone out first: never hold the lock while the handler runs.
    let h = lock(&HANDLER).clone();
    if let Some(h) = h {
        h(e);
    }
}

// ---------------------------------------------------------------------------
// Single instance: a Unix socket per user.

/// A file-name-safe name for the current user (for the socket path).
fn user_tag() -> String {
    if let Ok(u) = std::env::var("USER").or_else(|_| std::env::var("LOGNAME")) {
        let clean: String = u
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
            .collect();
        if !clean.is_empty() {
            return clean;
        }
    }
    if let Ok(status) = std::fs::read_to_string("/proc/self/status") {
        for line in status.lines() {
            if let Some(rest) = line.strip_prefix("Uid:") {
                if let Some(uid) = rest.split_whitespace().next() {
                    return format!("u{uid}");
                }
            }
        }
    }
    "default".into()
}

fn socket_path() -> PathBuf {
    let name = format!("lemrinux-{}.sock", user_tag());
    if let Some(dir) = std::env::var_os("XDG_RUNTIME_DIR") {
        let dir = PathBuf::from(dir);
        if !dir.as_os_str().is_empty() && dir.is_dir() {
            return dir.join(name);
        }
    }
    std::env::temp_dir().join(name)
}

/// A second Lemrinux asks the running one to show its window and exits.
pub fn show_running_instance() -> bool {
    match UnixStream::connect(socket_path()) {
        Ok(mut s) => {
            let _ = s.write_all(b"show\n");
            let _ = s.flush();
            let _ = s.shutdown(Shutdown::Write);
            true
        }
        Err(_) => false,
    }
}

/// True while a Lemrinux window (any copy) runs for this user.
#[allow(dead_code)] // Used by the single-instance check and tests.
pub fn is_running() -> bool {
    UnixStream::connect(socket_path()).is_ok()
}

fn spawn_single_instance() {
    let path = socket_path();
    // No listener answered (else the caller would have exited): a leftover
    // socket file from a crash can go.
    let _ = std::fs::remove_file(&path);
    let listener = match UnixListener::bind(&path) {
        Ok(l) => l,
        Err(e) => {
            log::warn!(
                "single instance: could not listen on {}: {e}",
                path.display()
            );
            return;
        }
    };
    let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
    let spawned = std::thread::Builder::new()
        .name("single-instance".into())
        .spawn(move || {
            for stream in listener.incoming() {
                let mut s = match stream {
                    Ok(s) => s,
                    Err(e) => {
                        log::warn!("single instance: accept failed: {e}");
                        break;
                    }
                };
                let _ = s.set_read_timeout(Some(Duration::from_secs(1)));
                let mut buf = [0u8; 32];
                let n = s.read(&mut buf).unwrap_or(0);
                let text = String::from_utf8_lossy(&buf[..n]);
                if text.trim() == "show" {
                    emit(Event::Show);
                }
            }
        });
    if let Err(e) = spawned {
        log::warn!("single instance: could not start the listener: {e}");
    }
}

/// Stores `handler` and binds the single-instance socket.
///
/// `handler` runs on a background thread (tray D-Bus or the single-instance
/// socket); it should defer Slint work with `slint::invoke_from_event_loop`.
pub fn install(handler: impl Fn(Event) + Send + Sync + 'static) {
    *lock(&HANDLER) = Some(Arc::new(handler));
    if std::env::var_os("LEMRINUX_PREFS").is_some() {
        // Tests / smoke runs: do not take over the user's single instance.
        return;
    }
    spawn_single_instance();
}

// ---------------------------------------------------------------------------
// StatusNotifierItem.

struct LemrinuxTray {
    handler: Handler,
    visible: bool,
    open_label: String,
    quit_label: String,
}

fn menu_item(label: String, handler: Handler, event: Event) -> MenuItem<LemrinuxTray> {
    StandardItem {
        label,
        activate: Box::new(move |_: &mut LemrinuxTray| handler(event)),
        ..Default::default()
    }
    .into()
}

impl ksni::Tray for LemrinuxTray {
    fn id(&self) -> String {
        "lemrinux".into()
    }

    fn title(&self) -> String {
        "Lemrinux".into()
    }

    fn category(&self) -> ksni::Category {
        ksni::Category::ApplicationStatus
    }

    fn status(&self) -> ksni::Status {
        if self.visible {
            ksni::Status::Active
        } else {
            ksni::Status::Passive
        }
    }

    fn icon_pixmap(&self) -> Vec<ksni::Icon> {
        static ICON_64: &[u8] = include_bytes!("../assets/icons/tray-64.argb");
        static ICON_32: &[u8] = include_bytes!("../assets/icons/tray-32.argb");
        vec![
            ksni::Icon {
                width: 64,
                height: 64,
                data: ICON_64.to_vec(),
            },
            ksni::Icon {
                width: 32,
                height: 32,
                data: ICON_32.to_vec(),
            },
        ]
    }

    fn tool_tip(&self) -> ksni::ToolTip {
        ksni::ToolTip {
            title: "Lemrinux".into(),
            ..Default::default()
        }
    }

    fn menu(&self) -> Vec<MenuItem<Self>> {
        vec![
            menu_item(self.open_label.clone(), self.handler.clone(), Event::Show),
            MenuItem::Separator,
            menu_item(self.quit_label.clone(), self.handler.clone(), Event::Quit),
        ]
    }

    // Left click: show / hide. The panel may use the secondary click for the
    // same thing.
    fn activate(&mut self, _x: i32, _y: i32) {
        (self.handler)(Event::Toggle);
    }

    fn secondary_activate(&mut self, _x: i32, _y: i32) {
        (self.handler)(Event::Toggle);
    }
}

/// Shows or removes the tray icon and sets the menu language.
pub fn set_icon(on: bool, open: &str, quit: &str) {
    let mut slot = lock(&ICON);
    if on {
        let mut visible_handle = None;
        if let Some(h) = slot.as_ref() {
            if !h.is_closed() {
                let _ = h.update(|t| {
                    t.visible = true;
                    t.open_label = open.to_string();
                    t.quit_label = quit.to_string();
                });
                visible_handle = Some(());
            }
        }
        if visible_handle.is_none() {
            // A closed service (e.g. the watcher went away and came back with
            // a different bus): start a fresh one.
            *slot = None;
            let handler = lock(&HANDLER)
                .clone()
                .unwrap_or_else(|| Arc::new(|_| {}));
            let tray = LemrinuxTray {
                handler,
                visible: true,
                open_label: open.to_string(),
                quit_label: quit.to_string(),
            };
            // A tray host may start after the app (autostart): keep the
            // service alive and let ksni tell us when the watcher is missing.
            match tray.assume_sni_available(true).spawn() {
                Ok(h) => *slot = Some(h),
                Err(e) => log::warn!("tray: could not create the tray icon: {e}"),
            }
        }
    } else if let Some(h) = slot.take() {
        h.shutdown().wait();
    }
}

// ---------------------------------------------------------------------------
// "Start with Linux": ~/.config/autostart/lemrinux.desktop.

fn autostart_path() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME")
                .filter(|v| !v.is_empty())
                .map(|h| PathBuf::from(h).join(".config"))
        })?;
    Some(base.join("autostart").join("lemrinux.desktop"))
}

/// Quotes one `Exec` argument for the desktop-entry spec and escapes the
/// result for a desktop-entry string value (the parser unescapes once, then
/// `Exec` unquotes once).
fn exec_quote(exe: &Path) -> String {
    let arg = exe.to_string_lossy();
    // Desktop Entry spec: reserved characters require double quotes.
    const RESERVED: &[char] = &[
        ' ', '\t', '\n', '"', '\'', '\\', '>', '<', '~', '|', '&', ';', '$', '*', '?', '#', '(',
        ')', '`',
    ];
    let quote = arg.is_empty() || arg.contains(RESERVED);
    let mut out = String::new();
    if quote {
        out.push('"');
    }
    for c in arg.chars() {
        match c {
            '"' | '`' | '$' | '\\' => {
                out.push('\\');
                out.push(c);
            }
            // A literal percent must not be taken for a field code (%f, %u, ...).
            '%' => out.push_str("%%"),
            _ => out.push(c),
        }
    }
    if quote {
        out.push('"');
    }
    // String-value layer: every backslash is an escape, so double them.
    out.replace('\\', "\\\\")
}

fn desktop_body(exe: &Path) -> String {
    format!(
        "[Desktop Entry]\n\
         Type=Application\n\
         Name=Lemrinux\n\
         Comment=Phone screen on your PC\n\
         Exec={} {}\n\
         Terminal=false\n\
         X-GNOME-Autostart-enabled=true\n",
        exec_quote(exe),
        BACKGROUND_ARG
    )
}

fn exec_line(body: &str) -> Option<&str> {
    body.lines()
        .find_map(|l| l.trim().strip_prefix("Exec="))
        .map(str::trim)
}

/// True when the session manager would skip the entry.
fn desktop_disabled(body: &str) -> bool {
    body.lines().any(|l| {
        let Some((key, value)) = l.trim().split_once('=') else {
            return false;
        };
        let (key, value) = (key.trim(), value.trim());
        (key == "Hidden" && value.eq_ignore_ascii_case("true"))
            || (key == "X-GNOME-Autostart-enabled" && value.eq_ignore_ascii_case("false"))
    })
}

/// Writes or removes the autostart entry. Only the user's own file: no admin
/// rights, nothing hidden. Removing at start-up ("off") only touches an entry
/// that points to this exe, so a second copy that the user set to start is
/// left alone.
pub fn set_autostart(on: bool, user_action: bool) {
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    let Some(path) = autostart_path() else {
        return;
    };
    let want_exec = format!("{} {}", exec_quote(&exe), BACKGROUND_ARG);
    if on {
        let want = desktop_body(&exe);
        let have = std::fs::read_to_string(&path).ok();
        if have.as_deref() != Some(want.as_str()) {
            if let Some(dir) = path.parent() {
                let _ = std::fs::create_dir_all(dir);
            }
            if let Err(e) = std::fs::write(&path, want) {
                log::warn!(
                    "start with Linux: could not write {}: {e}",
                    path.display()
                );
            }
        }
    } else if let Ok(have) = std::fs::read_to_string(&path) {
        if user_action || exec_line(&have) == Some(want_exec.as_str()) {
            if let Err(e) = std::fs::remove_file(&path) {
                log::warn!(
                    "start with Linux: could not remove {}: {e}",
                    path.display()
                );
            }
        }
    }
}

/// The real state: the autostart entry exists and the session does not skip it.
pub fn autostart_on() -> bool {
    let Some(path) = autostart_path() else {
        return false;
    };
    let Ok(body) = std::fs::read_to_string(&path) else {
        return false;
    };
    exec_line(&body).is_some() && !desktop_disabled(&body)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exec_quotes_and_escapes_like_a_desktop_entry() {
        assert_eq!(
            exec_quote(Path::new("/home/me/Lemrinux")),
            "/home/me/Lemrinux"
        );
        assert_eq!(
            exec_quote(Path::new("/home/me/My Apps/Lemrinux")),
            "\"/home/me/My Apps/Lemrinux\""
        );
        assert_eq!(
            exec_quote(Path::new("/home/me/100%/Lemrinux")),
            "/home/me/100%%/Lemrinux"
        );
        // Exec-level escapes are backslashes, which the desktop-entry string
        // layer doubles again.
        assert_eq!(
            exec_quote(Path::new("/home/me/a\"b/Lemrinux")),
            "\"/home/me/a\\\\\"b/Lemrinux\""
        );
        assert_eq!(
            exec_quote(Path::new("/home/me/$x/Lemrinux")),
            "\"/home/me/\\\\$x/Lemrinux\""
        );
        assert_eq!(
            exec_quote(Path::new("/home/me/a\\b/Lemrinux")),
            "\"/home/me/a\\\\\\\\b/Lemrinux\""
        );
        assert_eq!(
            exec_quote(Path::new("/home/me/tick`x/Lemrinux")),
            "\"/home/me/tick\\\\`x/Lemrinux\""
        );
    }

    #[test]
    fn desktop_body_has_background_and_comment() {
        let body = desktop_body(Path::new("/opt/Lemrinux/Lemrinux"));
        assert!(body.contains("Type=Application\n"));
        assert!(body.contains("Name=Lemrinux\n"));
        assert!(body.contains("Exec=/opt/Lemrinux/Lemrinux --background\n"));
        assert!(body.contains("Terminal=false\n"));
        assert!(body.contains("X-GNOME-Autostart-enabled=true\n"));
    }

    #[test]
    fn exec_line_finds_the_command() {
        let body = desktop_body(Path::new("/home/me/My Apps/Lemrinux"));
        assert_eq!(
            exec_line(&body),
            Some("\"/home/me/My Apps/Lemrinux\" --background")
        );
        assert_eq!(exec_line("[Desktop Entry]\nName=Lemrinux\n"), None);
    }

    #[test]
    fn autostart_disabled_flags() {
        let base = "[Desktop Entry]\nType=Application\nExec=/x --background\n";
        assert!(!desktop_disabled(base));
        assert!(desktop_disabled(&format!(
            "{base}X-GNOME-Autostart-enabled=false\n"
        )));
        assert!(!desktop_disabled(&format!(
            "{base}X-GNOME-Autostart-enabled=true\n"
        )));
        assert!(desktop_disabled(&format!("{base}Hidden=true\n")));
        assert!(!desktop_disabled(&format!("{base}Hidden=false\n")));
    }
}
