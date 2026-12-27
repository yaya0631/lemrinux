//! Shared pieces of the Lemrinux window: the backend API (served in this process since the
//! Python sidecar was removed), decoder records, data folders and updates.

use std::path::{Path, PathBuf};

pub mod api;
pub mod files;
pub mod nal;
pub mod source;
pub mod stream;
pub mod update;

/// Product name for window titles and messages.
pub const APP_NAME: &str = "Lemrinux";

/// Folder name under `$XDG_CONFIG_HOME` and `$XDG_DATA_HOME` for prefs,
/// settings and native libraries.
pub const DATA_DIR_NAME: &str = "Lemrinux-Next";

/// Window log file, in `log_dir()`.
pub const LOG_FILE_NAME: &str = "lemrinux-next-v25.log";

/// All logs (main window, app views, backend, crashes):
/// `$XDG_DATA_HOME/Lemrinux-Next/logs` (default `~/.local/share/Lemrinux-Next/logs`),
/// or the system temp folder when no home directory is available.
pub fn log_dir() -> PathBuf {
    local_data_dir()
        .map(|d| d.join("logs"))
        .unwrap_or_else(std::env::temp_dir)
}

/// The app's data folder inside a base folder such as `$XDG_CONFIG_HOME` or
/// `$XDG_DATA_HOME`.
pub fn data_dir_in(base: &Path) -> PathBuf {
    base.join(DATA_DIR_NAME)
}

/// `$XDG_DATA_HOME/Lemrinux-Next` (default `~/.local/share/Lemrinux-Next`).
pub fn local_data_dir() -> Option<PathBuf> {
    std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")))
        .map(|b| data_dir_in(&b))
}

#[cfg(test)]
mod isolation_tests {
    use super::*;

    #[test]
    fn beta_names_carry_beta() {
        assert_eq!(APP_NAME, "Lemrinux");
        assert!(DATA_DIR_NAME.contains("Next"));
        assert!(LOG_FILE_NAME.contains("next-v25"));
        assert_ne!(LOG_FILE_NAME, "lemrinux-next.log");
    }

    #[test]
    fn data_dir_is_beta_folder() {
        let base = Path::new("base");
        assert_eq!(data_dir_in(base), base.join("Lemrinux-Next"));
        assert_ne!(data_dir_in(base), base.join("Lemrinux"));
    }
}

/// `TCP_QUICKACK` asks the kernel to ACK segments at once instead of waiting for
/// delayed ACKs. The kernel clears the flag after each ACK, so it has to be
/// re-armed before every read on a busy stream: callers use
/// [`QuickAck::arm_quick_ack`] on the reader (see the AirPlay mirror loop and the
/// Wi-Fi tunnel reader).
pub fn quick_ack(s: &impl std::os::fd::AsRawFd) {
    let on: libc::c_int = 1;
    // SAFETY: `s` is an open socket for the call and `on` is a 4-byte int that outlives it.
    let r = unsafe {
        libc::setsockopt(
            s.as_raw_fd(),
            libc::IPPROTO_TCP,
            libc::TCP_QUICKACK,
            (&on as *const libc::c_int).cast(),
            std::mem::size_of::<libc::c_int>() as libc::socklen_t,
        )
    };
    if r != 0 {
        log::debug!(
            "quick ACK not available on this socket: {}",
            std::io::Error::last_os_error()
        );
    }
}

/// A socket on which quick ACK can be (re-)armed. Implemented for TCP streams
/// that expose a Unix file descriptor.
pub trait QuickAck {
    /// Ask for immediate ACKs on the next segment read.
    fn arm_quick_ack(&self);
}

impl<T: std::os::fd::AsRawFd> QuickAck for T {
    fn arm_quick_ack(&self) {
        quick_ack(self);
    }
}
