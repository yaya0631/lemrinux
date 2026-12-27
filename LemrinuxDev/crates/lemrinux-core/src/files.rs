//! Shared file-listing and upload types used by the Android and Apple Files
//! backends. Keeping the types here makes the drawer, progress strip, result
//! messages and drag-and-drop consistent across platforms.

/// One entry of a folder listing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub name: String,
    /// Unix mode bits (`0o040000` folder, `0o100000` file, `0o120000` link).
    pub mode: u32,
    pub size: u64,
    /// Seconds since 1970.
    pub mtime: u32,
}

impl Entry {
    pub fn is_dir(&self) -> bool {
        self.mode & 0o170000 == 0o040000
    }
    pub fn is_link(&self) -> bool {
        self.mode & 0o170000 == 0o120000
    }
}

/// Unix mode bits for a folder / regular file / symlink / other special entry.
pub const MODE_DIR: u32 = 0o040000;
pub const MODE_FILE: u32 = 0o100000;
pub const MODE_LINK: u32 = 0o120000;
pub const MODE_OTHER: u32 = 0o020000;

/// Progress of an upload of several files and folders, reported after every
/// chunk and whenever a file or folder starts or ends.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct UploadProgress {
    /// Bytes sent so far, and the total size found by the first walk.
    pub bytes_done: u64,
    pub bytes_total: u64,
    pub files_done: u64,
    pub files_total: u64,
    pub dirs_done: u64,
    pub dirs_total: u64,
    /// Local path being sent, relative to the dropped items ("" when idle).
    pub current: String,
}

impl UploadProgress {
    /// Share done, 0..1; `None` while there is nothing to measure yet.
    /// Bytes are used when there are any, else files, else folders (a tree
    /// of empty folders still shows a moving bar).
    pub fn fraction(&self) -> Option<f32> {
        let ratio = |done: u64, total: u64| (done as f64 / total as f64).min(1.0) as f32;
        if self.bytes_total > 0 {
            Some(ratio(self.bytes_done, self.bytes_total))
        } else if self.files_total > 0 {
            Some(ratio(self.files_done, self.files_total))
        } else if self.dirs_total > 0 {
            Some(ratio(self.dirs_done, self.dirs_total))
        } else {
            None
        }
    }
}

/// One file or folder that could not be sent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UploadFailure {
    /// Local path relative to the dropped item (or the item's name).
    pub name: String,
    pub error: String,
}

/// Outcome of an upload. Never an `Err`: an upload can partly succeed,
/// be cancelled, or stop on a fatal error, and the caller shows all three.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct UploadSummary {
    /// Files sent completely.
    pub files: u64,
    /// Folders created on the device (existing ones are merged).
    pub dirs: u64,
    /// Bytes of the files sent completely.
    pub bytes: u64,
    /// Symlinks, special files and folder cycles left out.
    pub skipped: u64,
    /// Files or folders that failed while the rest went on.
    pub failed: Vec<UploadFailure>,
    /// Cancelled between chunks; files finished before stay on the device,
    /// the half-sent one is removed.
    pub cancelled: bool,
    /// Set when the upload stopped for a reason that affects all of it
    /// (destination not writable, device gone, protocol error).
    pub fatal: Option<String>,
    /// Remote paths of top-level items that got something new.
    pub top: Vec<String>,
}

impl UploadSummary {
    pub fn ok(&self) -> bool {
        !self.cancelled && self.fatal.is_none() && self.failed.is_empty()
    }
}

/// A local copy cancelled by the user, or failed for one item.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TransferError {
    Cancelled,
    Failed(String),
}

impl std::fmt::Display for TransferError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Cancelled => write!(f, "cancelled"),
            Self::Failed(e) => write!(f, "{e}"),
        }
    }
}

impl From<std::io::Error> for TransferError {
    fn from(e: std::io::Error) -> Self {
        Self::Failed(e.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn progress_fraction_prefers_bytes_then_files_then_dirs() {
        let mut p = UploadProgress::default();
        assert_eq!(p.fraction(), None);
        p.dirs_done = 1;
        p.dirs_total = 4;
        assert_eq!(p.fraction(), Some(0.25));
        p.files_done = 1;
        p.files_total = 2;
        assert_eq!(p.fraction(), Some(0.5));
        p.bytes_done = 50;
        p.bytes_total = 200;
        assert_eq!(p.fraction(), Some(0.25));
        p.bytes_done = 500;
        assert_eq!(p.fraction(), Some(1.0));
    }

    #[test]
    fn summary_ok_only_when_complete() {
        let mut s = UploadSummary {
            files: 1,
            dirs: 1,
            bytes: 4,
            ..Default::default()
        };
        assert!(s.ok());
        s.skipped = 2;
        assert!(s.ok(), "skipped items do not fail an upload");
        s.cancelled = true;
        assert!(!s.ok());
        s.cancelled = false;
        s.fatal = Some("gone".into());
        assert!(!s.ok());
        s.fatal = None;
        s.failed.push(UploadFailure {
            name: "a".into(),
            error: "no".into(),
        });
        assert!(!s.ok());
    }

    #[test]
    fn entry_modes() {
        let e = |mode| Entry {
            name: "x".into(),
            mode,
            size: 0,
            mtime: 0,
        };
        assert!(e(MODE_DIR).is_dir());
        assert!(!e(MODE_FILE).is_dir());
        assert!(e(MODE_LINK).is_link());
        assert!(!e(MODE_FILE).is_link());
    }
}
