//! Real compositor backdrop blur behind the X11 window.
//!
//! X11 has no DWM, so the blur comes from the running compositor. The app
//! drives the two compositor protocols that exist for client windows:
//!
//! * picom / forks: `blur-background-exclude = ["! _LEMRINUX_BLUR@:32c",
//!   "_LEMRINUX_BLUR@:32c = 0"]` in the picom config, and `_LEMRINUX_BLUR` as a
//!   32-bit CARDINAL: 0 = off, 1 = blur with rounded corners, 2 = blur with
//!   square corners (maximised). `corner-radius = 12` with
//!   `rounded-corners-exclude` restricts the rounded clip to value 1, so the
//!   blur never shows outside our transparent rounded corners and maximised
//!   windows stay square like Windows' DWMWCP_DONOTROUND. Other windows are
//!   untouched, and the app can toggle blur live without restarting picom.
//! * KWin (X11/XWayland): `_KDE_NET_WM_BLUR_BEHIND_REGION` with one CARDINAL
//!   means "blur behind the whole window"; deleting it turns blur off.
//!
//! The window itself is transparent (`with_transparent(true)`):
//! femtovg paints the Liquid Glass surfaces with per-pixel alpha. The
//! compositor blurs what is behind the transparent pixels and draws the alpha
//! surface over it, like DWM Acrylic does on Windows. Shape/clip corners stay
//! in Slint (`border-radius`); maximal and full-screen switch them off.

use x11rb::connection::Connection;
use x11rb::protocol::xproto::{self, AtomEnum, PropMode};

use crate::Hwnd;

/// Window property picom matches in `blur-background-exclude`.
pub const BLUR_PROP: &str = "_LEMRINUX_BLUR";
/// KDE/KWin X11 blur-behind protocol (one element = whole window).
pub const KDE_BLUR_PROP: &str = "_KDE_NET_WM_BLUR_BEHIND_REGION";

/// Whether the compositor should blur behind this window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Backdrop {
    /// No blur: solid surfaces (Liquid Glass off, 100% thickness) or clear
    /// glass at thickness 0%, where Windows' Acrylic is off as well.
    None,
    /// Blur the desktop behind the window, live even while inactive.
    Blur,
}

/// Values the compositor reads for enabled/disabled and rounded/square.
/// Pure helper so the protocol choices are unit-tested without an X server.
pub fn property_plan(enabled: bool, round: bool) -> (bool, &'static str, u32, u32) {
    // (set kde prop, property name, lemrinux blur value, kde blur value)
    // Enabling sets both; disabling explicitly writes 0 to _LEMRINUX_BLUR and
    // deletes _KDE_NET_WM_BLUR_BEHIND_REGION (KWin stops blurring when the
    // property is absent).
    if !enabled {
        (false, BLUR_PROP, 0, 0)
    } else if round {
        (true, BLUR_PROP, 1, 1)
    } else {
        (true, BLUR_PROP, 2, 1)
    }
}

/// Apply `mode` to the toplevel X11 window `hwnd`; `round` selects rounded
/// versus square edges while blur is on. Returns an error string when X11 is
/// unavailable; callers log and keep the last successful state.
pub fn apply(hwnd: Hwnd, mode: Backdrop, round: bool) -> Result<(), String> {
    let win = u32::try_from(hwnd.0).map_err(|_| format!("invalid window id {}", hwnd.0))?;
    if win == 0 {
        return Err("invalid window id 0".into());
    }
    let (conn, _screen) = x11rb::connect(None).map_err(|e| format!("X11 connect: {e}"))?;
    let enabled = mode == Backdrop::Blur;
    let (set_kde, blur_prop, lemrinux_blur_value, kde_value) = property_plan(enabled, round);
    let atom = |name: &str| -> Result<u32, String> {
        xproto::intern_atom(&conn, false, name.as_bytes())
            .map_err(|e| format!("intern {name}: {e}"))?
            .reply()
            .map(|r| r.atom)
            .map_err(|e| format!("intern {name}: {e}"))
    };
    let lemrinux_blur_atom = atom(blur_prop)?;
    let value = lemrinux_blur_value;
    xproto::change_property(
        &conn,
        PropMode::REPLACE,
        win,
        lemrinux_blur_atom,
        AtomEnum::CARDINAL,
        32,
        1,
        &value.to_ne_bytes(),
    )
    .map_err(|e| format!("set {blur_prop}: {e}"))?
    .check()
    .map_err(|e| format!("set {blur_prop}: {e}"))?;

    let kde_atom = atom(KDE_BLUR_PROP)?;
    if set_kde {
        xproto::change_property(
            &conn,
            PropMode::REPLACE,
            win,
            kde_atom,
            AtomEnum::CARDINAL,
            32,
            1,
            &kde_value.to_ne_bytes(),
        )
        .map_err(|e| format!("set {KDE_BLUR_PROP}: {e}"))?
        .check()
        .map_err(|e| format!("set {KDE_BLUR_PROP}: {e}"))?;
    } else {
        xproto::delete_property(&conn, win, kde_atom)
            .map_err(|e| format!("clear {KDE_BLUR_PROP}: {e}"))?
            .check()
            .map_err(|e| format!("clear {KDE_BLUR_PROP}: {e}"))?;
    }
    conn.flush().map_err(|e| format!("X11 flush: {e}"))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn protocol_properties_are_explicit() {
        assert_eq!(property_plan(true, true), (true, "_LEMRINUX_BLUR", 1, 1));
        assert_eq!(property_plan(true, false), (true, "_LEMRINUX_BLUR", 2, 1));
        assert_eq!(property_plan(false, true), (false, "_LEMRINUX_BLUR", 0, 0));
        assert_eq!(property_plan(false, false), (false, "_LEMRINUX_BLUR", 0, 0));
        assert_eq!(BLUR_PROP, "_LEMRINUX_BLUR");
        assert_eq!(KDE_BLUR_PROP, "_KDE_NET_WM_BLUR_BEHIND_REGION");
    }
}
