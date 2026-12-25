//! Apple Driver mode on [idevice] (Rust), replacing pymobiledevice3 step by step.
//! See `docs/RUST_TRANSITION_AUDIT.md` in the workspace.

pub mod ddi;
pub mod files;
pub mod hid;
pub mod link;
pub mod mirror;
pub mod models;
pub mod usbdirect;
pub mod watch;
pub mod wifi;

/// Test-only environment-variable handling: tests that change or read variables another
/// test may change must hold the crate-wide lock first, so they never race each other
/// (cargo runs tests in parallel threads of one process).
#[cfg(test)]
pub(crate) mod test_env {
    use std::ffi::OsString;
    use std::sync::{Mutex, MutexGuard};

    static LOCK: Mutex<()> = Mutex::new(());

    /// The crate-wide environment lock (poison-tolerant: a failed test must not break the
    /// others).
    pub(crate) fn lock() -> MutexGuard<'static, ()> {
        LOCK.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Saves environment variables and restores them on drop (also on panic). Hold
    /// [`lock`] first, and declare the guard after the lock so variables are restored
    /// before the lock is released.
    pub(crate) struct EnvGuard(Vec<(&'static str, Option<OsString>)>);

    impl EnvGuard {
        pub(crate) fn save(keys: &[&'static str]) -> Self {
            Self(keys.iter().map(|k| (*k, std::env::var_os(k))).collect())
        }
    }

    impl Drop for EnvGuard {
        fn drop(&mut self) {
            for (k, v) in &self.0 {
                match v {
                    Some(v) => std::env::set_var(k, v),
                    None => std::env::remove_var(k),
                }
            }
        }
    }
}
