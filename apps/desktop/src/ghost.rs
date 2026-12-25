//! Ghost mode on X11: the window stays on top, fades to the chosen opacity and lets mouse
//! clicks pass through to the app behind it. The shortcut turns it on while Lemrinux has
//! focus; while Ghost mode is on the same key is grabbed on the root window and turns it
//! off. The grab exists only then, so the key stays free for other apps the rest of the
//! time. A tray click also leaves Ghost mode.
//!
//! Click-through is an empty XFixes input shape; opacity is `_NET_WM_WINDOW_OPACITY`
//! (needs a compositor such as xfwm4's) and "always on top" is `_NET_WM_STATE_ABOVE`.

use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::Mutex;
use std::thread::JoinHandle;
use std::time::Duration;

use x11rb::connection::Connection;
use x11rb::protocol::shape::{self, SO};
use x11rb::protocol::shape::SK;
use x11rb::protocol::xfixes;
use x11rb::protocol::xproto::{self, AtomEnum, ClientMessageEvent, EventMask, GrabMode, ModMask, PropMode};
use x11rb::protocol::Event;
use x11rb::rust_connection::RustConnection;
use x11rb::NONE;

use crate::Hwnd;

/// The keys Settings offers (F11 is full screen, F10 opens window menus).
pub const KEYS: [&str; 4] = ["F4", "F6", "F8", "F9"];

static ON: AtomicBool = AtomicBool::new(false);
/// Tells the hotkey thread to stop (tray leave, window hidden, ...).
static STOP: AtomicBool = AtomicBool::new(false);
/// Thread that owns the key grab.
static THREAD: Mutex<Option<JoinHandle<()>>> = Mutex::new(None);

pub fn is_on() -> bool {
    ON.load(Relaxed)
}

/// `F<n>` as a number, for the keys in [`KEYS`].
fn f_number(key: &str) -> Option<u32> {
    let n: u32 = key.strip_prefix('F')?.parse().ok()?;
    KEYS.contains(&key).then_some(n)
}

/// Whether a Slint key event (`text`) is this shortcut. Slint's F1 is U+F704.
pub fn is_key(text: &str, key: &str) -> bool {
    f_number(key)
        .and_then(|n| char::from_u32(0xF703 + n))
        .is_some_and(|c| {
            let mut it = text.chars();
            it.next() == Some(c) && it.next().is_none()
        })
}

fn connect() -> Result<(RustConnection, u32), String> {
    let (conn, screen_num) = x11rb::connect(None).map_err(|e| e.to_string())?;
    let root = conn.setup().roots[screen_num].root;
    Ok((conn, root))
}

fn intern(conn: &RustConnection, name: &str) -> Result<u32, String> {
    xproto::intern_atom(conn, false, name.as_bytes())
        .map_err(|e| e.to_string())?
        .reply()
        .map(|r| r.atom)
        .map_err(|e| e.to_string())
}

fn ewmh_state(conn: &RustConnection, root: u32, win: u32, add: bool) -> Result<(), String> {
    let net_wm_state = intern(conn, "_NET_WM_STATE")?;
    let above = intern(conn, "_NET_WM_STATE_ABOVE")?;
    let action = if add { 1u32 } else { 0u32 };
    // data.l[0] = add/remove, l[1] = _NET_WM_STATE_ABOVE, l[2] = 0 (no second
    // property), l[3] = 1 (normal application), l[4] = 0.
    let ev = ClientMessageEvent::new(32, win, net_wm_state, [action, above, 0, 1, 0]);
    xproto::send_event(
        conn,
        false,
        root,
        EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY,
        ev,
    )
    .map_err(|e| e.to_string())?
    .check()
    .map_err(|e| e.to_string())
}

/// Turns click-through, opacity and always-on-top on for `win`.
fn apply_on(win: u32, alpha: u8) -> Result<(), String> {
    let (conn, root) = connect()?;
    xfixes::query_version(&conn, 5, 0)
        .map_err(|e| e.to_string())?
        .reply()
        .map_err(|e| e.to_string())?;

    // An empty input region: no click ever lands on the window.
    let region = conn.generate_id().map_err(|e| e.to_string())?;
    xfixes::create_region(&conn, region, &[])
        .map_err(|e| e.to_string())?
        .check()
        .map_err(|e| e.to_string())?;
    let shaped = xfixes::set_window_shape_region(&conn, win, SK::INPUT, 0, 0, region)
        .map_err(|e| e.to_string())?
        .check()
        .map_err(|e| e.to_string());
    let _ = xfixes::destroy_region(&conn, region);
    shaped?;

    // From here on any failure must put the input shape back, else the window
    // would stay unclickable.
    let rest = (|| -> Result<(), String> {
        let opacity = intern(&conn, "_NET_WM_WINDOW_OPACITY")?;
        let value = (alpha as u32) * 0x0101_0101;
        xproto::change_property(
            &conn,
            PropMode::REPLACE,
            win,
            opacity,
            AtomEnum::CARDINAL,
            32,
            1,
            &value.to_ne_bytes(),
        )
        .map_err(|e| e.to_string())?
        .check()
        .map_err(|e| e.to_string())?;
        ewmh_state(&conn, root, win, true)?;
        conn.flush().map_err(|e| e.to_string())
    })();
    if let Err(e) = rest {
        let _ = shape::mask(&conn, SO::SET, SK::INPUT, win, 0, 0, NONE)
            .map(|c| c.check())
            .map_err(|e| e.to_string())
            .and_then(|r| r.map_err(|e| e.to_string()));
        let _ = conn.flush();
        return Err(e);
    }
    Ok(())
}

/// Undo [`apply_on`]. `on_top`: the window's normal "Always on top" setting.
fn apply_off(win: u32, on_top: bool) -> Result<(), String> {
    let (conn, root) = connect()?;
    // Resetting the Input shape via core Shape (mask None) restores the default
    // rectangular input region. (XFixesSetWindowShapeRegion rejects region None
    // with BadRequest, which used to leave Ghost mode's click-through shape on.)
    shape::mask(&conn, SO::SET, SK::INPUT, win, 0, 0, NONE)
        .map_err(|e| e.to_string())?
        .check()
        .map_err(|e| e.to_string())?;
    // Drop the opacity override so the window is fully opaque again.
    let atom = xproto::intern_atom(&conn, true, b"_NET_WM_WINDOW_OPACITY")
        .map_err(|e| e.to_string())?
        .reply()
        .map_err(|e| e.to_string())?
        .atom;
    if atom != NONE {
        xproto::delete_property(&conn, win, atom)
            .map_err(|e| e.to_string())?
            .check()
            .map_err(|e| e.to_string())?;
    }
    if !on_top {
        ewmh_state(&conn, root, win, false)?;
    }
    conn.flush().map_err(|e| e.to_string())
}

/// Grabs the key on the root window and waits for it. Returns after the key
/// was pressed (after calling `off`), on a grab error, or when [`STOP`] is set.
fn grab_loop(n: u32, off: &(dyn Fn() + Send)) -> Result<(), String> {
    let (conn, root) = connect()?;
    // X11 keysyms: F1 = 0xFFBE.
    let keysym = 0xFFBE + (n - 1);
    let setup = conn.setup();
    let min = setup.min_keycode;
    let max = setup.max_keycode;
    let count = max.saturating_sub(min) + 1;
    let map = xproto::get_keyboard_mapping(&conn, min, count)
        .map_err(|e| e.to_string())?
        .reply()
        .map_err(|e| e.to_string())?;
    let per = map.keysyms_per_keycode.max(1) as usize;
    let keycode = map
        .keysyms
        .chunks(per)
        .position(|c| c.contains(&keysym))
        .map(|i| min + i as u8)
        .ok_or_else(|| format!("no keycode for keysym {keysym:#x}"))?;

    // CapsLock, NumLock (Mod2) and ScrollLock (Mod5) must not stop the shortcut.
    let locks = [
        u16::from(ModMask::LOCK),
        u16::from(ModMask::M2),
        u16::from(ModMask::M5),
    ];
    for bits in 0u16..8 {
        let mut mods = 0u16;
        for (i, lock) in locks.iter().enumerate() {
            if bits & (1 << i) != 0 {
                mods |= *lock;
            }
        }
        xproto::grab_key(
            &conn,
            false,
            root,
            ModMask::from(mods),
            keycode,
            GrabMode::ASYNC,
            GrabMode::ASYNC,
        )
        .map_err(|e| e.to_string())?
        .check()
        .map_err(|e| e.to_string())?;
    }

    while !STOP.load(Relaxed) {
        match conn.poll_for_event() {
            Ok(Some(Event::KeyPress(_))) => {
                off();
                return Ok(());
            }
            Ok(Some(_)) => {}
            Ok(None) => std::thread::sleep(Duration::from_millis(20)),
            Err(e) => return Err(e.to_string()),
        }
    }
    Ok(())
}

/// Turns Ghost mode on. `off` runs on the hotkey thread when the key is pressed again.
pub fn enter(hwnd: Hwnd, key: &str, opacity: f32, off: impl Fn() + Send + 'static) {
    let Some(n) = f_number(key) else { return };
    if ON.swap(true, Relaxed) {
        return;
    }
    let alpha = (opacity.clamp(20.0, 100.0) * 2.55).round() as u8;
    let win = hwnd.0 as u32;
    if let Err(e) = apply_on(win, alpha) {
        ON.store(false, Relaxed);
        log::warn!("ghost: could not start: {e}");
        return;
    }
    STOP.store(false, Relaxed);
    let spawned = std::thread::Builder::new()
        .name("ghost-hotkey".into())
        .spawn(move || {
            if let Err(e) = grab_loop(n, &off) {
                // Another app owns the key: the tray still leaves Ghost mode.
                log::warn!("ghost: F{n} is taken by another app ({e})");
            }
        });
    match spawned {
        Ok(h) => {
            if let Ok(mut slot) = THREAD.lock() {
                *slot = Some(h);
            }
        }
        Err(e) => log::warn!("ghost: could not start the hotkey thread: {e}"),
    }
    log::info!("ghost: on (F{n}, {alpha}/255)");
}

/// Turns Ghost mode off; `on_top`: the window's normal "Always on top" setting.
pub fn leave(hwnd: Hwnd, on_top: bool) {
    if !ON.swap(false, Relaxed) {
        return;
    }
    STOP.store(true, Relaxed);
    let handle = THREAD.lock().ok().and_then(|mut slot| slot.take());
    if let Some(h) = handle {
        let _ = h.join();
    }
    if let Err(e) = apply_off(hwnd.0 as u32, on_top) {
        log::warn!("ghost: could not turn off cleanly: {e}");
    }
    log::info!("ghost: off");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys() {
        assert!(is_key("\u{F707}", "F4"));
        assert!(is_key("\u{F70C}", "F9"));
        assert!(!is_key("\u{F707}", "F6"));
        assert!(!is_key("\u{F70E}", "F11"), "only the offered keys");
        assert!(!is_key("4", "F4"));
    }
}
