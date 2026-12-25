//! Device file manager (v2.6): browse the phone's shared storage and copy
//! files both ways with progress and cancel.
//!
//! Everything goes through the ADB **sync** protocol of the official `adb`
//! server (AOSP `packages/modules/adb/SYNC.TXT`), the same one `adb ls`,
//! `adb pull` and `adb push` use; nothing is installed on the phone:
//!
//! - `LIST <path>` -> `DENT` (mode, size, mtime, name) ... `DONE`;
//! - `RECV <path>` -> `DATA` chunks ... `DONE`, or `FAIL <message>`;
//! - `SEND <path>,<mode>` + `DATA` ... `DONE <mtime>` -> `OKAY` / `FAIL`.
//!
//! Folder changes (new folder, delete) use `shell:` with every path
//! quoted as one word. Version-1 sync messages carry sizes as 32 bits, so a
//! listed file over 4 GiB shows a wrong size; the copy itself is not
//! limited (it streams until `DONE`).
//!
//! A copy runs on its own sync socket and does not disturb mirroring. Cancel
//! is cooperative: the loop checks the flag between chunks, then the socket
//! is dropped (the protocol has no abort) and the half-written file is
//! removed.

use std::collections::HashSet;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use crate::adb::{sync_stat, AdbClient, AdbError, Result, Target};
use crate::files::{free_name, mtime, safe_name, shell_quote};

/// Largest DATA chunk the device sends or accepts (`SYNC_DATA_MAX`).
const SYNC_DATA_MAX: usize = 64 * 1024;

/// Folders offered as shortcuts; each exists on a normal phone (`/sdcard`
/// is the user's shared storage, the one the Files app shows).
pub const QUICK_DIRS: &[(&str, &str)] = &[
    ("Internal storage", "/sdcard"),
    ("Camera", "/sdcard/DCIM/Camera"),
    ("Download", "/sdcard/Download"),
    ("Pictures", "/sdcard/Pictures"),
    ("Movies", "/sdcard/Movies"),
    ("Documents", "/sdcard/Documents"),
    ("Music", "/sdcard/Music"),
];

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

/// Why a copy ended early.
#[derive(Debug)]
pub enum CopyError {
    Cancelled,
    Adb(AdbError),
}

impl std::fmt::Display for CopyError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Cancelled => write!(f, "cancelled"),
            Self::Adb(e) => e.fmt(f),
        }
    }
}

impl From<AdbError> for CopyError {
    fn from(e: AdbError) -> Self {
        Self::Adb(e)
    }
}

impl From<io::Error> for CopyError {
    fn from(e: io::Error) -> Self {
        Self::Adb(AdbError::Io(e))
    }
}

/// Progress of an upload of several files and folders (`push_items`),
/// reported after every chunk and whenever a file or folder starts or ends.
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

/// Outcome of [`push_items`]. Never an `Err`: an upload can partly succeed,
/// be cancelled, or stop on a fatal error, and the caller shows all three.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct UploadSummary {
    /// Files sent completely.
    pub files: u64,
    /// Folders created on the phone (existing ones are merged).
    pub dirs: u64,
    /// Bytes of the files sent completely.
    pub bytes: u64,
    /// Symlinks, special files and folder cycles left out.
    pub skipped: u64,
    /// Files or folders that failed while the rest went on.
    pub failed: Vec<UploadFailure>,
    /// Cancelled between chunks; files finished before stay on the phone,
    /// the half-sent one is removed.
    pub cancelled: bool,
    /// Set when the upload stopped for a reason that affects all of it
    /// (destination not writable, phone gone, protocol error).
    pub fatal: Option<String>,
    /// Remote paths of top-level items that got something new (for the
    /// media scanner).
    pub top: Vec<String>,
}

impl UploadSummary {
    pub fn ok(&self) -> bool {
        !self.cancelled && self.fatal.is_none() && self.failed.is_empty()
    }
}

fn request(cmd: &[u8; 4], arg: &str) -> Result<Vec<u8>> {
    if arg.len() > 1024 {
        return Err(AdbError::Protocol("remote path too long".into()));
    }
    let mut r = Vec::with_capacity(8 + arg.len());
    r.extend_from_slice(cmd);
    r.extend_from_slice(&(arg.len() as u32).to_le_bytes());
    r.extend_from_slice(arg.as_bytes());
    Ok(r)
}

fn u32_at(b: &[u8], i: usize) -> u32 {
    u32::from_le_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]])
}

fn read_fail<S: Read>(s: &mut S, len: usize) -> AdbError {
    let mut msg = vec![0u8; len.min(0xFFFF)];
    match s.read_exact(&mut msg) {
        Ok(()) => AdbError::Fail(String::from_utf8_lossy(&msg).into_owned()),
        Err(e) => AdbError::Io(e),
    }
}

/// `LIST` on an open sync socket: the folder's entries without `.` and `..`.
pub fn sync_list<S: Read + Write>(s: &mut S, path: &str) -> Result<Vec<Entry>> {
    s.write_all(&request(b"LIST", path)?)?;
    let mut out = Vec::new();
    loop {
        let mut h = [0u8; 20];
        s.read_exact(&mut h)?;
        match &h[..4] {
            b"DENT" => {
                let len = u32_at(&h, 16) as usize;
                if len > 4096 {
                    return Err(AdbError::Protocol("sync: name too long".into()));
                }
                let mut name = vec![0u8; len];
                s.read_exact(&mut name)?;
                let name = String::from_utf8_lossy(&name).into_owned();
                if name != "." && name != ".." {
                    out.push(Entry {
                        name,
                        mode: u32_at(&h, 4),
                        size: u64::from(u32_at(&h, 8)),
                        mtime: u32_at(&h, 12),
                    });
                }
            }
            b"DONE" => return Ok(out),
            b"FAIL" => {
                // FAIL carries its length in the second word; 12 bytes of the
                // 20 already read belong to the message.
                let len = u32_at(&h, 4) as usize;
                let mut msg = h[8..20.min(8 + len)].to_vec();
                if len > 12 {
                    let mut rest = vec![0u8; (len - 12).min(0xFFFF)];
                    s.read_exact(&mut rest)?;
                    msg.extend_from_slice(&rest);
                }
                return Err(AdbError::Fail(String::from_utf8_lossy(&msg).into_owned()));
            }
            other => {
                return Err(AdbError::Protocol(format!(
                    "sync: expected DENT/DONE, got {:?}",
                    String::from_utf8_lossy(other)
                )))
            }
        }
    }
}

/// `RECV` on an open sync socket into `dst`, calling `progress(bytes)` after
/// every chunk. Returns the bytes received.
pub fn sync_recv_to<S: Read + Write>(
    s: &mut S,
    remote: &str,
    dst: &mut dyn Write,
    progress: &mut dyn FnMut(u64),
    cancel: &AtomicBool,
) -> std::result::Result<u64, CopyError> {
    s.write_all(&request(b"RECV", remote)?)?;
    let mut buf = vec![0u8; SYNC_DATA_MAX];
    let mut got = 0u64;
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err(CopyError::Cancelled);
        }
        let mut h = [0u8; 8];
        s.read_exact(&mut h)?;
        let len = u32_at(&h, 4) as usize;
        match &h[..4] {
            b"DATA" => {
                if len > SYNC_DATA_MAX {
                    return Err(AdbError::Protocol("sync: chunk too large".into()).into());
                }
                s.read_exact(&mut buf[..len])?;
                dst.write_all(&buf[..len])?;
                got += len as u64;
                progress(got);
            }
            b"DONE" => return Ok(got),
            b"FAIL" => return Err(read_fail(s, len).into()),
            other => {
                return Err(AdbError::Protocol(format!(
                    "sync: expected DATA/DONE, got {:?}",
                    String::from_utf8_lossy(other)
                ))
                .into())
            }
        }
    }
}

/// `SEND` on an open sync socket from `src` (streamed in 64 KB chunks),
/// checking `cancel` between chunks.
pub fn sync_send_cancellable<S: Read + Write>(
    s: &mut S,
    remote: &str,
    mode: u32,
    src: &mut dyn Read,
    mtime: u32,
    progress: &mut dyn FnMut(u64),
    cancel: &AtomicBool,
) -> std::result::Result<(), CopyError> {
    let spec = format!("{remote},{mode}");
    s.write_all(&request(b"SEND", &spec)?)?;
    let mut d = vec![0u8; 8 + SYNC_DATA_MAX];
    let mut sent = 0u64;
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err(CopyError::Cancelled);
        }
        let mut n = 0;
        while n < SYNC_DATA_MAX {
            match src.read(&mut d[8 + n..])? {
                0 => break,
                k => n += k,
            }
        }
        if n == 0 {
            break;
        }
        d[..4].copy_from_slice(b"DATA");
        d[4..8].copy_from_slice(&(n as u32).to_le_bytes());
        s.write_all(&d[..8 + n])?;
        sent += n as u64;
        progress(sent);
        if n < SYNC_DATA_MAX {
            break;
        }
    }
    let mut done = Vec::with_capacity(8);
    done.extend_from_slice(b"DONE");
    done.extend_from_slice(&mtime.to_le_bytes());
    s.write_all(&done)?;
    s.flush()?;
    let mut reply = [0u8; 8];
    s.read_exact(&mut reply)?;
    match &reply[..4] {
        b"OKAY" => Ok(()),
        b"FAIL" => Err(read_fail(s, u32_at(&reply, 4) as usize).into()),
        other => Err(AdbError::Protocol(format!(
            "sync: expected OKAY/FAIL, got {:?}",
            String::from_utf8_lossy(other)
        ))
        .into()),
    }
}

/// `parent/name` on the phone.
pub fn join(parent: &str, name: &str) -> String {
    if parent.ends_with('/') {
        format!("{parent}{name}")
    } else {
        format!("{parent}/{name}")
    }
}

/// The parent folder, `None` at `/`.
pub fn parent(path: &str) -> Option<&str> {
    let p = path.trim_end_matches('/');
    if p.is_empty() {
        return None;
    }
    match p.rfind('/') {
        Some(0) => Some("/"),
        Some(i) => Some(&p[..i]),
        None => None,
    }
}

/// Folders first, then names, case-insensitive (like the phone's Files app).
pub fn sort_entries(v: &mut [Entry]) {
    v.sort_by(|a, b| {
        b.is_dir()
            .cmp(&a.is_dir())
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
}

/// Lists a folder, sorted. Hidden entries (leading dot) stay unless `hidden`.
pub fn list(client: &AdbClient, target: &Target, path: &str, hidden: bool) -> Result<Vec<Entry>> {
    let mut s = client.open_sync(target)?;
    let mut v = sync_list(&mut s, path)?;
    let _ = s.write_all(b"QUIT\0\0\0\0");
    if !hidden {
        v.retain(|e| !e.name.starts_with('.'));
    }
    sort_entries(&mut v);
    Ok(v)
}

/// A local path that does not exist yet: `name`, `name (1)`, ...
pub fn free_local(dir: &Path, name: &str) -> PathBuf {
    let name = crate::files::safe_path_name(safe_name(name).unwrap_or_else(|| "file".into()));
    let mut taken = |n: &str| -> std::result::Result<bool, AdbError> { Ok(dir.join(n).exists()) };
    let n = free_name(&name, &mut taken).unwrap_or(name);
    dir.join(n)
}

/// Copies one file from the phone into `local_dir` under a free name.
/// Writes to `<name>.part` first, so a cancelled or failed copy never
/// leaves a broken file with the real name.
pub fn pull(
    client: &AdbClient,
    target: &Target,
    remote: &str,
    local_dir: &Path,
    progress: &mut dyn FnMut(u64),
    cancel: &AtomicBool,
) -> std::result::Result<PathBuf, CopyError> {
    let name = remote.rsplit('/').next().unwrap_or("file");
    let dest = free_local(local_dir, name);
    // A free name too: never truncate a file the user already has.
    let part = free_local(
        local_dir,
        &format!(
            "{}.part",
            dest.file_name().and_then(|n| n.to_str()).unwrap_or("file")
        ),
    );
    let result = (|| {
        let mut s = client.open_sync(target)?;
        let mut f = io::BufWriter::new(std::fs::File::create(&part)?);
        sync_recv_to(&mut s, remote, &mut f, progress, cancel)?;
        f.flush()?;
        drop(f);
        let _ = s.write_all(b"QUIT\0\0\0\0");
        std::fs::rename(&part, &dest)?;
        Ok(dest.clone())
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&part);
    }
    result
}

/// Copies one local file into `remote_dir` on the phone under a free name,
/// creating `remote_dir` first if needed (the sync protocol does not create
/// folders), then asks the media scanner to index it. A cancelled copy is
/// removed.
pub fn push(
    client: &AdbClient,
    target: &Target,
    local: &Path,
    remote_dir: &str,
    progress: &mut dyn FnMut(u64),
    cancel: &AtomicBool,
) -> std::result::Result<String, CopyError> {
    let name = local
        .file_name()
        .and_then(|n| n.to_str())
        .and_then(safe_name)
        .ok_or_else(|| AdbError::Protocol("unusable file name".into()))?;
    make_dir(client, target, remote_dir)?;
    let mut f = std::fs::File::open(local)?;
    let mut s = client.open_sync(target)?;
    let name = free_name(&name, &mut |n| {
        Ok(sync_stat(&mut s, &join(remote_dir, n))?.is_some())
    })?;
    let remote = join(remote_dir, &name);
    let r = sync_send_cancellable(
        &mut s,
        &remote,
        0o100660,
        &mut f,
        mtime(local),
        progress,
        cancel,
    );
    if r.is_ok() {
        let _ = s.write_all(b"QUIT\0\0\0\0");
    }
    drop(s);
    match r {
        Ok(()) => {
            let _ = client.shell(
                target,
                &format!(
                    "am broadcast -a android.intent.action.MEDIA_SCANNER_SCAN_FILE -d {} >/dev/null 2>&1",
                    shell_quote(&format!("file://{remote}"))
                ),
                4096,
            );
            Ok(name)
        }
        Err(e) => {
            let _ = client.shell(target, &format!("rm -f {}", shell_quote(&remote)), 1024);
            Err(e)
        }
    }
}

/// A folder entry found by the local walk.
struct Child {
    name: std::ffi::OsString,
    path: PathBuf,
    dir: bool,
}

/// `dir`'s entries, sorted by name, without symlinks or special files (they
/// are counted in the second value).
fn read_children(dir: &Path) -> io::Result<(Vec<Child>, u64)> {
    let mut v = Vec::new();
    let mut skipped = 0u64;
    for e in std::fs::read_dir(dir)? {
        let e = e?;
        let ft = e.file_type()?;
        if ft.is_symlink() {
            skipped += 1;
        } else if ft.is_dir() {
            v.push(Child {
                name: e.file_name(),
                path: e.path(),
                dir: true,
            });
        } else if ft.is_file() {
            v.push(Child {
                name: e.file_name(),
                path: e.path(),
                dir: false,
            });
        } else {
            skipped += 1;
        }
    }
    v.sort_by(|a, b| a.name.cmp(&b.name));
    Ok((v, skipped))
}

/// A folder's identity for cycle detection (a junction or mount point that
/// points back at a parent folder must not be followed forever).
fn canonical_dir(dir: &Path) -> PathBuf {
    std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf())
}

/// First walk: counts bytes, files and folders so the progress bar has a
/// total. Nothing is kept in memory per file.
fn scan_dir(
    dir: &Path,
    totals: &mut UploadProgress,
    ancestors: &mut HashSet<PathBuf>,
    skipped: &mut u64,
    cancel: &AtomicBool,
) {
    if cancel.load(Ordering::Relaxed) {
        return;
    }
    let key = canonical_dir(dir);
    if !ancestors.insert(key.clone()) {
        *skipped += 1;
        return;
    }
    match read_children(dir) {
        Ok((children, sk)) => {
            *skipped += sk;
            for child in children {
                if cancel.load(Ordering::Relaxed) {
                    break;
                }
                if child.dir {
                    totals.dirs_total += 1;
                    scan_dir(&child.path, totals, ancestors, skipped, cancel);
                } else if let Ok(m) = std::fs::metadata(&child.path) {
                    if m.is_file() {
                        totals.files_total += 1;
                        totals.bytes_total = totals.bytes_total.saturating_add(m.len());
                    }
                }
            }
        }
        Err(_) => *skipped += 1,
    }
    ancestors.remove(&key);
}

/// An error that makes continuing pointless: the destination cannot be
/// written, or the phone is gone. Anything else is reported for that one
/// entry and the upload goes on.
fn fatal_adb_error(e: &AdbError) -> bool {
    match e {
        AdbError::Io(_) => true,
        AdbError::Protocol(_) => false,
        AdbError::Fail(m) => {
            let m = m.to_lowercase();
            [
                "permission denied",
                "operation not permitted",
                "read-only file system",
                "device offline",
                "device not found",
                "not found",
                "no devices",
                "unauthorized",
                "closed",
                "connection reset",
                "broken pipe",
            ]
            .iter()
            .any(|p| m.contains(p))
        }
    }
}

struct Upload<'a, 'p> {
    client: &'a AdbClient,
    target: &'a Target<'a>,
    cancel: &'a AtomicBool,
    progress: &'p mut dyn FnMut(&UploadProgress),
    p: UploadProgress,
    summary: UploadSummary,
    /// Canonical paths of the folders being walked (cycle detection).
    ancestors: HashSet<PathBuf>,
    cancelled: bool,
}

impl Upload<'_, '_> {
    fn stopped(&self) -> bool {
        self.cancelled || self.summary.fatal.is_some() || self.cancel.load(Ordering::Relaxed)
    }

    fn report(&mut self) {
        let Self { progress, p, .. } = self;
        (*progress)(p);
    }

    fn fail(&mut self, name: &str, error: impl Into<String>) {
        self.summary.failed.push(UploadFailure {
            name: name.to_string(),
            error: error.into(),
        });
    }

    /// Records an ADB error for one entry; stops the whole upload when it
    /// affects all of it. Returns true when it stopped.
    fn adb_error(&mut self, name: &str, e: AdbError) -> bool {
        let msg = e.to_string();
        let fatal = fatal_adb_error(&e);
        self.fail(name, msg.clone());
        if fatal {
            self.summary.fatal = Some(msg);
        }
        fatal
    }

    /// Sends one local file into `remote_dir` under a free name. Returns
    /// the remote path when the whole file arrived.
    fn upload_file(&mut self, local: &Path, rel: &str, remote_dir: &str) -> Option<String> {
        if self.stopped() {
            return None;
        }
        let Some(name) = local
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .and_then(|n| safe_name(&n))
        else {
            self.fail(rel, "unusable file name");
            return None;
        };
        self.p.current = rel.to_string();
        self.report();
        let mut f = match std::fs::File::open(local) {
            Ok(f) => f,
            Err(e) => {
                self.fail(rel, e.to_string());
                return None;
            }
        };
        // One sync socket for the free-name check and the SEND.
        let mut s = match self.client.open_sync(self.target) {
            Ok(s) => s,
            Err(e) => {
                self.adb_error(rel, e);
                return None;
            }
        };
        let chosen = free_name(&name, &mut |n| {
            Ok(sync_stat(&mut s, &join(remote_dir, n))?.is_some())
        });
        let name = match chosen {
            Ok(n) => n,
            Err(e) => {
                self.adb_error(rel, e);
                return None;
            }
        };
        let remote = join(remote_dir, &name);
        let base = self.p.bytes_done;
        let r = {
            let Self {
                p,
                progress,
                cancel,
                ..
            } = self;
            let cancel: &AtomicBool = *cancel;
            let mut on_chunk = |sent: u64| {
                p.bytes_done = base + sent;
                (*progress)(p);
            };
            sync_send_cancellable(
                &mut s,
                &remote,
                0o100660,
                &mut f,
                mtime(local),
                &mut on_chunk,
                cancel,
            )
        };
        match r {
            Ok(()) => {
                let _ = s.write_all(b"QUIT\0\0\0\0");
                drop(s);
                let sent = self.p.bytes_done - base;
                self.summary.files += 1;
                self.summary.bytes += sent;
                self.p.files_done += 1;
                self.p.current = rel.to_string();
                self.report();
                Some(remote)
            }
            Err(CopyError::Cancelled) => {
                drop(s);
                let _ = self.client.shell(
                    self.target,
                    &format!("rm -f {}", shell_quote(&remote)),
                    1024,
                );
                self.cancelled = true;
                None
            }
            Err(CopyError::Adb(e)) => {
                drop(s);
                let _ = self.client.shell(
                    self.target,
                    &format!("rm -f {}", shell_quote(&remote)),
                    1024,
                );
                self.adb_error(rel, e);
                None
            }
        }
    }

    /// `parent/name` on the phone for local folder `local`: the existing
    /// folder (merged into), or a newly created one. When a file has that
    /// name, a free name (`name (1)`) is used instead.
    fn resolve_remote_dir(&mut self, local: &Path, rel: &str, parent: &str) -> Option<String> {
        let Some(name) = local
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .and_then(|n| safe_name(&n))
        else {
            self.fail(rel, "unusable folder name");
            return None;
        };
        let mut s = match self.client.open_sync(self.target) {
            Ok(s) => s,
            Err(e) => {
                self.adb_error(rel, e);
                return None;
            }
        };
        let target = join(parent, &name);
        let found = match sync_stat(&mut s, &target) {
            Ok(m) => m,
            Err(e) => {
                self.adb_error(rel, e);
                return None;
            }
        };
        let remote = match found {
            Some(mode) if mode & 0o170000 == 0o040000 => return Some(target),
            Some(_) => {
                let picked = free_name(&name, &mut |n| {
                    Ok(sync_stat(&mut s, &join(parent, n))?.is_some())
                });
                match picked {
                    Ok(n) => join(parent, &n),
                    Err(e) => {
                        self.adb_error(rel, e);
                        return None;
                    }
                }
            }
            None => target,
        };
        drop(s);
        if let Err(e) = make_dir(self.client, self.target, &remote) {
            self.adb_error(rel, e);
            return None;
        }
        self.summary.dirs += 1;
        Some(remote)
    }

    fn upload_dir(&mut self, local: &Path, rel: &str, parent_dir: &str) -> Option<String> {
        if self.stopped() {
            return None;
        }
        let key = canonical_dir(local);
        if !self.ancestors.insert(key.clone()) {
            self.summary.skipped += 1;
            return None;
        }
        let out = self.upload_dir_inner(local, rel, parent_dir);
        self.ancestors.remove(&key);
        out
    }

    fn upload_dir_inner(&mut self, local: &Path, rel: &str, parent_dir: &str) -> Option<String> {
        let remote = self.resolve_remote_dir(local, rel, parent_dir)?;
        self.p.dirs_done += 1;
        self.p.current = rel.to_string();
        self.report();
        let (children, skipped) = match read_children(local) {
            Ok(v) => v,
            Err(e) => {
                self.fail(rel, e.to_string());
                return Some(remote);
            }
        };
        self.summary.skipped += skipped;
        for child in children {
            if self.stopped() {
                return Some(remote);
            }
            let crel = format!("{rel}/{}", child.name.to_string_lossy());
            if child.dir {
                self.upload_dir(&child.path, &crel, &remote);
            } else {
                self.upload_file(&child.path, &crel, &remote);
            }
        }
        Some(remote)
    }

    fn upload_root(&mut self, item: &Path, remote_dir: &str) {
        if self.stopped() {
            return;
        }
        let name = item
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| item.to_string_lossy().into_owned());
        let meta = match std::fs::metadata(item) {
            Ok(m) => m,
            Err(e) => {
                self.fail(&name, e.to_string());
                return;
            }
        };
        if meta.is_dir() {
            let before = self.summary.files + self.summary.dirs;
            if let Some(remote) = self.upload_dir(item, &name, remote_dir) {
                if self.summary.files + self.summary.dirs > before {
                    self.summary.top.push(remote);
                }
            }
        } else if meta.is_file() {
            if let Some(remote) = self.upload_file(item, &name, remote_dir) {
                self.summary.top.push(remote);
            }
        } else {
            self.summary.skipped += 1;
        }
    }
}

/// Uploads local files and folders into `remote_dir` on the phone, merging
/// folders that already exist and never overwriting a remote file (free
/// names `name (1)` are used instead). Everything streams in 64 KB chunks,
/// so file count and size are not limited; `cancel` is checked between
/// chunks and a half-sent file is removed.
///
/// The local tree is walked once first to count bytes, files and folders for
/// [`UploadProgress`], then walked again while sending. Folders created by
/// this upload count as progress before their contents; top-level items that
/// got something new are scanned by the phone's media scanner at the end.
///
/// A file that cannot be read or sent is recorded in
/// [`UploadSummary::failed`] and the upload goes on; a destination that
/// cannot be written or a lost connection ends it with
/// [`UploadSummary::fatal`].
pub fn push_items(
    client: &AdbClient,
    target: &Target,
    items: &[PathBuf],
    remote_dir: &str,
    progress: &mut dyn FnMut(&UploadProgress),
    cancel: &AtomicBool,
) -> UploadSummary {
    let mut totals = UploadProgress::default();
    {
        let mut ancestors = HashSet::new();
        let mut skipped = 0u64;
        for item in items {
            if cancel.load(Ordering::Relaxed) {
                break;
            }
            let Ok(meta) = std::fs::metadata(item) else {
                continue;
            };
            if meta.is_dir() {
                totals.dirs_total += 1;
                scan_dir(item, &mut totals, &mut ancestors, &mut skipped, cancel);
            } else if meta.is_file() {
                totals.files_total += 1;
                totals.bytes_total = totals.bytes_total.saturating_add(meta.len());
            }
        }
    }
    if items.is_empty() {
        return UploadSummary::default();
    }
    // Totals are known: the bar can leave the "unknown" state before any
    // connection is made.
    progress(&totals);
    if cancel.load(Ordering::Relaxed) {
        return UploadSummary {
            cancelled: true,
            ..Default::default()
        };
    }
    let mut up = Upload {
        client,
        target,
        cancel,
        progress,
        p: totals,
        summary: UploadSummary::default(),
        ancestors: HashSet::new(),
        cancelled: false,
    };
    if let Err(e) = make_dir(client, target, remote_dir) {
        let msg = e.to_string();
        up.fail(remote_dir, msg.clone());
        up.summary.fatal = Some(msg);
    } else {
        for item in items {
            if up.stopped() {
                break;
            }
            up.upload_root(item, remote_dir);
        }
    }
    if cancel.load(Ordering::Relaxed) && up.summary.fatal.is_none() {
        up.cancelled = true;
    }
    up.summary.cancelled = up.cancelled;
    // Gallery and Files see the new files at once. One broadcast per
    // top-level item: a file, or a whole folder, not one per file in a tree.
    let top = up.summary.top.clone();
    for remote in &top {
        let _ = client.shell(
            target,
            &format!(
                "am broadcast -a android.intent.action.MEDIA_SCANNER_SCAN_FILE -d {} >/dev/null 2>&1",
                shell_quote(&format!("file://{remote}"))
            ),
            4096,
        );
    }
    up.p.current = String::new();
    up.report();
    up.summary
}

/// Runs a shell command that prints nothing on success; its output is the error.
fn quiet(client: &AdbClient, target: &Target, cmd: &str) -> Result<()> {
    let out = client.shell(target, &format!("{cmd} 2>&1"), 4096)?;
    let msg = String::from_utf8_lossy(&out).trim().to_string();
    if msg.is_empty() {
        Ok(())
    } else {
        Err(AdbError::Fail(msg))
    }
}

pub fn make_dir(client: &AdbClient, target: &Target, path: &str) -> Result<()> {
    quiet(client, target, &format!("mkdir -p {}", shell_quote(path)))
}

/// Deletes a file or a whole folder. Refuses anything outside `/sdcard`
/// and the shared-storage root itself.
pub fn delete(client: &AdbClient, target: &Target, path: &str) -> Result<()> {
    let p = path.trim_end_matches('/');
    let inside = ["/sdcard/", "/storage/emulated/0/"]
        .iter()
        .any(|root| p.starts_with(root) && p.len() > root.len());
    // "." and ".." segments or "//" could point back at the storage root itself.
    let odd = p
        .split('/')
        .skip(1)
        .any(|seg| seg.is_empty() || seg == "." || seg == "..");
    if !inside || odd {
        return Err(AdbError::Protocol(
            "only files in the phone's storage can be deleted".into(),
        ));
    }
    quiet(client, target, &format!("rm -rf {}", shell_quote(p)))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A sync socket stand-in: reads scripted bytes, records what is written.
    struct Duplex {
        input: io::Cursor<Vec<u8>>,
        output: Vec<u8>,
    }

    impl Duplex {
        fn new(input: Vec<u8>) -> Self {
            Self {
                input: io::Cursor::new(input),
                output: Vec::new(),
            }
        }
    }
    impl Read for Duplex {
        fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
            self.input.read(b)
        }
    }
    impl Write for Duplex {
        fn write(&mut self, b: &[u8]) -> io::Result<usize> {
            self.output.extend_from_slice(b);
            Ok(b.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    fn dent(name: &str, mode: u32, size: u32, mtime: u32) -> Vec<u8> {
        let mut v = b"DENT".to_vec();
        for x in [mode, size, mtime, name.len() as u32] {
            v.extend_from_slice(&x.to_le_bytes());
        }
        v.extend_from_slice(name.as_bytes());
        v
    }

    fn chunk(tag: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut v = tag.to_vec();
        v.extend_from_slice(&(body.len() as u32).to_le_bytes());
        v.extend_from_slice(body);
        v
    }

    #[test]
    fn list_parses_entries_and_skips_dots() {
        let mut input = Vec::new();
        input.extend(dent(".", 0o040771, 3452, 1));
        input.extend(dent("..", 0o040771, 3452, 1));
        input.extend(dent("DCIM", 0o040771, 3452, 1_700_000_000));
        input.extend(dent("song.mp3", 0o100660, 4_000_000, 1_700_000_100));
        input.extend(b"DONE".iter().copied().chain([0u8; 16]));
        let mut s = Duplex::new(input);
        let v = sync_list(&mut s, "/sdcard").unwrap();
        assert_eq!(&s.output[..8], b"LIST\x07\0\0\0");
        assert_eq!(&s.output[8..], b"/sdcard");
        assert_eq!(v.len(), 2);
        assert!(v[0].is_dir());
        assert_eq!(v[1].name, "song.mp3");
        assert_eq!(v[1].size, 4_000_000);
        assert!(!v[1].is_dir());
    }

    #[test]
    fn list_fail_carries_the_message() {
        let mut input = b"FAIL".to_vec();
        input.extend_from_slice(&17u32.to_le_bytes());
        input.extend_from_slice(b"permission denied");
        let mut s = Duplex::new(input);
        match sync_list(&mut s, "/data") {
            Err(AdbError::Fail(m)) => assert_eq!(m, "permission denied"),
            r => panic!("{r:?}"),
        }
    }

    #[test]
    fn recv_streams_chunks_with_progress() {
        let a = vec![1u8; SYNC_DATA_MAX];
        let b = vec![2u8; 10];
        let mut input = chunk(b"DATA", &a);
        input.extend(chunk(b"DATA", &b));
        input.extend(chunk(b"DONE", &[]));
        let mut s = Duplex::new(input);
        let mut out = Vec::new();
        let mut seen = Vec::new();
        let n = sync_recv_to(
            &mut s,
            "/sdcard/x",
            &mut out,
            &mut |p| seen.push(p),
            &AtomicBool::new(false),
        )
        .unwrap();
        assert_eq!(n, SYNC_DATA_MAX as u64 + 10);
        assert_eq!(out.len(), n as usize);
        assert_eq!(seen, vec![SYNC_DATA_MAX as u64, n]);
        assert_eq!(&s.output[..4], b"RECV");
    }

    #[test]
    fn recv_fail_and_cancel() {
        let mut s = Duplex::new(chunk(b"FAIL", b"No such file or directory"));
        match sync_recv_to(
            &mut s,
            "/x",
            &mut Vec::new(),
            &mut |_| {},
            &AtomicBool::new(false),
        ) {
            Err(CopyError::Adb(AdbError::Fail(m))) => assert!(m.contains("No such file")),
            r => panic!("{r:?}"),
        }
        let mut s = Duplex::new(chunk(b"DATA", b"abc"));
        let r = sync_recv_to(
            &mut s,
            "/x",
            &mut Vec::new(),
            &mut |_| {},
            &AtomicBool::new(true),
        );
        assert!(matches!(r, Err(CopyError::Cancelled)));
    }

    #[test]
    fn send_cancel_stops_before_data() {
        let mut s = Duplex::new(Vec::new());
        let r = sync_send_cancellable(
            &mut s,
            "/sdcard/Download/a.bin",
            0o100660,
            &mut io::Cursor::new(vec![0u8; 200_000]),
            0,
            &mut |_| {},
            &AtomicBool::new(true),
        );
        assert!(matches!(r, Err(CopyError::Cancelled)));
        assert!(!s.output.windows(4).any(|w| w == b"DATA"));
    }

    #[test]
    fn send_streams_and_reads_okay() {
        let mut s = Duplex::new(b"OKAY\0\0\0\0".to_vec());
        let mut last = 0;
        sync_send_cancellable(
            &mut s,
            "/sdcard/a",
            0o100660,
            &mut io::Cursor::new(vec![7u8; 70_000]),
            5,
            &mut |p| last = p,
            &AtomicBool::new(false),
        )
        .unwrap();
        assert_eq!(last, 70_000);
        assert!(s.output.ends_with(b"DONE\x05\0\0\0"));
    }

    #[test]
    fn paths_and_sorting() {
        assert_eq!(join("/sdcard", "a"), "/sdcard/a");
        assert_eq!(join("/", "sdcard"), "/sdcard");
        assert_eq!(parent("/sdcard/DCIM/"), Some("/sdcard"));
        assert_eq!(parent("/sdcard"), Some("/"));
        assert_eq!(parent("/"), None);
        let f = |n: &str, d: bool| Entry {
            name: n.into(),
            mode: if d { 0o040000 } else { 0o100000 },
            size: 0,
            mtime: 0,
        };
        let mut v = vec![
            f("b.txt", false),
            f("Zed", true),
            f("a.txt", false),
            f("alpha", true),
        ];
        sort_entries(&mut v);
        let names: Vec<_> = v.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, ["alpha", "Zed", "a.txt", "b.txt"]);
    }

    #[test]
    fn delete_refuses_outside_storage() {
        let c = AdbClient::new(1);
        let t = Target::Serial("x");
        for p in [
            "/",
            "/sdcard",
            "/sdcard/",
            "/system/app",
            "/sdcard/../data",
            "/sdcard/a/..",
        ] {
            assert!(
                matches!(delete(&c, &t, p), Err(AdbError::Protocol(_))),
                "{p}"
            );
        }
    }

    #[test]
    fn push_creates_the_destination_folder_first() {
        use crate::adb::fake::{FakeAdb, Reply};
        use std::collections::HashMap;
        let dir = std::env::temp_dir().join(format!("lemrinux-browse-push-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let local = dir.join("a.txt");
        std::fs::write(&local, b"x").unwrap();
        let fake = FakeAdb::start(HashMap::from([
            ("host:transport:SER".to_string(), Reply::Okay),
            (
                "shell:mkdir -p '/sdcard/Download/phonescreen' 2>&1".to_string(),
                Reply::Stream(b"mkdir: permission denied\n".to_vec()),
            ),
        ]));
        match push(
            &fake.client(),
            &Target::Serial("SER"),
            &local,
            crate::files::PHONE_DOWNLOAD_DIR,
            &mut |_| {},
            &AtomicBool::new(false),
        ) {
            Err(CopyError::Adb(AdbError::Fail(m))) => assert!(m.contains("permission denied")),
            r => panic!("{r:?}"),
        }
        assert_eq!(
            fake.requests(),
            [
                "host:transport:SER",
                "shell:mkdir -p '/sdcard/Download/phonescreen' 2>&1"
            ]
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn free_local_avoids_existing_files() {
        let dir = std::env::temp_dir().join(format!("lemrinux-browse-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.jpg"), b"x").unwrap();
        assert_eq!(free_local(&dir, "a.jpg"), dir.join("a (1).jpg"));
        assert_eq!(free_local(&dir, "b.jpg"), dir.join("b.jpg"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    // ---- push_items: a stateful adb + sync server stand-in ----

    const DIR_MODE: u32 = 0o040755;
    const FILE_MODE: u32 = 0o100660;

    #[derive(Default)]
    struct Phone {
        /// Remote paths that exist -> Unix mode.
        entries: std::collections::BTreeMap<String, u32>,
        sends: Vec<(String, Vec<u8>)>,
        mkdirs: Vec<String>,
        shell: Vec<String>,
        deny: Vec<String>,
        fail_sends: std::collections::HashMap<String, String>,
    }

    impl Phone {
        fn add_dir(&mut self, path: &str) {
            let mut cur = String::new();
            for seg in path.split('/').skip(1) {
                cur.push('/');
                cur.push_str(seg);
                self.entries.insert(cur.clone(), DIR_MODE);
            }
        }
        fn denied(&self, path: &str) -> bool {
            self.deny
                .iter()
                .any(|p| path == p || path.starts_with(&format!("{p}/")))
        }
    }

    struct FakePhone {
        port: u16,
        state: std::sync::Arc<std::sync::Mutex<Phone>>,
    }

    impl FakePhone {
        fn start(existing: &[(&str, bool)]) -> Self {
            use std::net::TcpListener;
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let port = listener.local_addr().unwrap().port();
            let state = std::sync::Arc::new(std::sync::Mutex::new(Phone::default()));
            {
                let mut st = state.lock().unwrap();
                st.add_dir("/sdcard");
                st.add_dir("/sdcard/Download");
                for (path, is_dir) in existing {
                    if *is_dir {
                        st.add_dir(path);
                    } else {
                        st.entries.insert((*path).to_string(), FILE_MODE);
                    }
                }
            }
            let shared = state.clone();
            std::thread::spawn(move || {
                for conn in listener.incoming() {
                    let Ok(c) = conn else { break };
                    let state = shared.clone();
                    std::thread::spawn(move || serve(c, state));
                }
            });
            Self { port, state }
        }

        fn client(&self) -> AdbClient {
            let mut c = AdbClient::new(self.port);
            c.timeout = std::time::Duration::from_secs(5);
            c
        }

        fn gets(&self, path: &str) -> Option<u32> {
            self.state.lock().unwrap().entries.get(path).copied()
        }
        fn sent_paths(&self) -> Vec<String> {
            self.state
                .lock()
                .unwrap()
                .sends
                .iter()
                .map(|(p, _)| p.clone())
                .collect()
        }
        fn shell(&self) -> Vec<String> {
            self.state.lock().unwrap().shell.clone()
        }
    }

    fn serve(mut c: std::net::TcpStream, state: std::sync::Arc<std::sync::Mutex<Phone>>) {
        use std::io::{Read, Write};
        let Ok(transport) = crate::adb::read_frame(&mut c) else {
            return;
        };
        if !String::from_utf8_lossy(&transport).starts_with("host:transport") {
            let _ = c.write_all(b"FAIL0004nope");
            return;
        }
        if c.write_all(b"OKAY").is_err() {
            return;
        }
        let Ok(svc) = crate::adb::read_frame(&mut c) else {
            return;
        };
        let svc = String::from_utf8_lossy(&svc).into_owned();
        if c.write_all(b"OKAY").is_err() {
            return;
        }
        if let Some(cmd) = svc.strip_prefix("shell:") {
            let out = shell_cmd(cmd, &state);
            let _ = c.write_all(out.as_bytes());
            return;
        }
        if svc != "sync:" {
            return;
        }
        loop {
            let mut head = [0u8; 8];
            if c.read_exact(&mut head).is_err() {
                return;
            }
            let len = u32::from_le_bytes([head[4], head[5], head[6], head[7]]) as usize;
            let mut body = vec![0u8; len];
            if c.read_exact(&mut body).is_err() {
                return;
            }
            match &head[..4] {
                b"STAT" => {
                    let path = String::from_utf8_lossy(&body).into_owned();
                    let mode = state
                        .lock()
                        .unwrap()
                        .entries
                        .get(&path)
                        .copied()
                        .unwrap_or(0);
                    let mut r = [0u8; 16];
                    r[..4].copy_from_slice(b"STAT");
                    r[4..8].copy_from_slice(&mode.to_le_bytes());
                    let _ = c.write_all(&r);
                }
                b"SEND" => {
                    let spec = String::from_utf8_lossy(&body).into_owned();
                    let path = match spec.rsplit_once(',') {
                        Some((p, _)) => p.to_string(),
                        None => spec,
                    };
                    // Read DATA... DONE from the client, then answer, so a
                    // scripted failure arrives instead of a reset socket.
                    let mut data = Vec::new();
                    loop {
                        let mut h = [0u8; 8];
                        if c.read_exact(&mut h).is_err() {
                            return;
                        }
                        if &h[..4] == b"DONE" {
                            break;
                        }
                        if &h[..4] != b"DATA" {
                            return;
                        }
                        let n = u32::from_le_bytes([h[4], h[5], h[6], h[7]]) as usize;
                        let start = data.len();
                        data.resize(start + n, 0);
                        if c.read_exact(&mut data[start..]).is_err() {
                            return;
                        }
                    }
                    let failure = {
                        let st = state.lock().unwrap();
                        if st.denied(&path) {
                            Some("Permission denied".to_string())
                        } else {
                            st.fail_sends.get(&path).cloned()
                        }
                    };
                    if let Some(msg) = failure {
                        let mut r = b"FAIL".to_vec();
                        r.extend_from_slice(&(msg.len() as u32).to_le_bytes());
                        r.extend_from_slice(msg.as_bytes());
                        let _ = c.write_all(&r);
                    } else {
                        let mut st = state.lock().unwrap();
                        st.entries.insert(path.clone(), FILE_MODE);
                        st.sends.push((path, data));
                        let _ = c.write_all(b"OKAY\0\0\0\0");
                    }
                }
                _ => return, // QUIT
            }
        }
    }

    fn shell_cmd(cmd: &str, state: &std::sync::Mutex<Phone>) -> String {
        let mut st = state.lock().unwrap();
        st.shell.push(cmd.to_string());
        if let Some(rest) = cmd
            .strip_prefix("mkdir -p ")
            .and_then(|r| r.strip_suffix(" 2>&1"))
        {
            let path = rest.trim_matches('\'').to_string();
            st.mkdirs.push(path.clone());
            if st.denied(&path) {
                return format!("mkdir: '{path}': Permission denied\n");
            }
            st.add_dir(&path);
            return String::new();
        }
        if let Some(rest) = cmd.strip_prefix("rm -f ") {
            let path = rest.trim_matches('\'');
            st.entries.remove(path);
        }
        String::new()
    }

    fn tmp_tree(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("lemrinux-push-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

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
        p.bytes_done = 500; // a file grew after the scan
        assert_eq!(p.fraction(), Some(1.0));
    }

    #[test]
    fn push_items_uploads_a_folder_tree_and_merges_existing_folders() {
        let tmp = tmp_tree("tree");
        let src = tmp.join("Photos");
        std::fs::create_dir_all(src.join("sub").join("empty")).unwrap();
        std::fs::write(src.join(".hidden"), b"hi").unwrap();
        std::fs::write(src.join("a.jpg"), b"hello").unwrap();
        std::fs::write(src.join("sub").join("b.txt"), b"abc").unwrap();
        let fake = FakePhone::start(&[
            ("/sdcard/Download/Photos", true),
            ("/sdcard/Download/Photos/a.jpg", false),
        ]);
        let mut seen: Vec<UploadProgress> = Vec::new();
        let cancel = AtomicBool::new(false);
        let s = push_items(
            &fake.client(),
            &Target::Serial("SER"),
            &[src],
            "/sdcard/Download",
            &mut |p| seen.push(p.clone()),
            &cancel,
        );
        assert!(s.ok(), "{s:?}");
        assert_eq!((s.files, s.dirs, s.bytes, s.skipped), (3, 2, 10, 0));
        assert_eq!(s.failed, []);
        assert_eq!(s.top, ["/sdcard/Download/Photos"]);
        // Existing folder merged, new folders created, existing file kept.
        assert_eq!(fake.gets("/sdcard/Download/Photos/sub/empty"), Some(DIR_MODE));
        assert_eq!(fake.gets("/sdcard/Download/Photos/a.jpg"), Some(FILE_MODE));
        // Hidden files come along; a taken name gets " (1)".
        let sends = fake.state.lock().unwrap().sends.clone();
        let names: Vec<&str> = sends.iter().map(|(p, _)| p.as_str()).collect();
        assert_eq!(
            names,
            [
                "/sdcard/Download/Photos/.hidden",
                "/sdcard/Download/Photos/a (1).jpg",
                "/sdcard/Download/Photos/sub/b.txt",
            ]
        );
        assert_eq!(sends[0].1, b"hi");
        assert_eq!(sends[1].1, b"hello");
        assert_eq!(sends[2].1, b"abc");
        // Totals were reported up front, then progress reached 100%.
        assert_eq!(
            (seen[0].bytes_total, seen[0].files_total, seen[0].dirs_total),
            (10, 3, 3)
        );
        let last = seen.last().unwrap();
        assert_eq!((last.bytes_done, last.files_done, last.dirs_done), (10, 3, 3));
        assert_eq!(last.fraction(), Some(1.0));
        assert_eq!(last.current, "");
        assert!(seen
            .iter()
            .any(|p| p.current == "Photos/sub/b.txt" && p.bytes_done == 10));
        // One media scan for the whole folder, not one per file.
        let scans: Vec<String> = fake
            .shell()
            .into_iter()
            .filter(|c| c.starts_with("am broadcast"))
            .collect();
        assert_eq!(scans.len(), 1);
        assert!(scans[0].contains("-d 'file:///sdcard/Download/Photos'"), "{scans:?}");
        std::fs::remove_dir_all(&tmp).unwrap();
    }

    #[test]
    fn push_items_renames_folders_that_collide_with_files() {
        let tmp = tmp_tree("collide");
        let stuff = tmp.join("Stuff");
        std::fs::create_dir_all(&stuff).unwrap();
        std::fs::write(stuff.join("x.txt"), b"1").unwrap();
        let other = tmp.join("Other");
        std::fs::create_dir_all(other.join("docs")).unwrap();
        std::fs::write(other.join("docs").join("note.txt"), b"2").unwrap();
        let fake = FakePhone::start(&[
            ("/sdcard/Download/Stuff", false),
            ("/sdcard/Download/Other", true),
            ("/sdcard/Download/Other/docs", false),
        ]);
        let s = push_items(
            &fake.client(),
            &Target::Serial("SER"),
            &[stuff, other],
            "/sdcard/Download",
            &mut |_| {},
            &AtomicBool::new(false),
        );
        assert!(s.ok(), "{s:?}");
        assert_eq!((s.files, s.dirs), (2, 2));
        // The existing file "Stuff" is untouched; the folder became "Stuff (1)".
        assert_eq!(fake.gets("/sdcard/Download/Stuff"), Some(FILE_MODE));
        assert_eq!(fake.gets("/sdcard/Download/Stuff (1)"), Some(DIR_MODE));
        // Existing folder "Other" was merged; its file "docs" pushed the
        // local folder to "docs (1)".
        assert_eq!(fake.gets("/sdcard/Download/Other/docs"), Some(FILE_MODE));
        assert_eq!(fake.gets("/sdcard/Download/Other/docs (1)"), Some(DIR_MODE));
        assert_eq!(
            fake.sent_paths(),
            [
                "/sdcard/Download/Stuff (1)/x.txt",
                "/sdcard/Download/Other/docs (1)/note.txt",
            ]
        );
        assert_eq!(s.top, ["/sdcard/Download/Stuff (1)", "/sdcard/Download/Other"]);
        std::fs::remove_dir_all(&tmp).unwrap();
    }

    #[test]
    fn push_items_never_overwrites_within_one_batch() {
        let tmp = tmp_tree("same-name");
        std::fs::create_dir_all(tmp.join("a")).unwrap();
        std::fs::create_dir_all(tmp.join("b")).unwrap();
        let one = tmp.join("a").join("note.txt");
        let two = tmp.join("b").join("note.txt");
        std::fs::write(&one, b"one").unwrap();
        std::fs::write(&two, b"two").unwrap();
        let fake = FakePhone::start(&[]);
        let s = push_items(
            &fake.client(),
            &Target::Serial("SER"),
            &[one, two],
            "/sdcard/Download",
            &mut |_| {},
            &AtomicBool::new(false),
        );
        assert!(s.ok(), "{s:?}");
        assert_eq!(
            fake.sent_paths(),
            ["/sdcard/Download/note.txt", "/sdcard/Download/note (1).txt"]
        );
        assert_eq!(s.top.len(), 2);
        // One media scan per top-level file.
        assert_eq!(
            fake.shell()
                .iter()
                .filter(|c| c.starts_with("am broadcast"))
                .count(),
            2
        );
        std::fs::remove_dir_all(&tmp).unwrap();
    }

    #[test]
    fn push_items_stops_when_the_destination_is_not_writable() {
        let tmp = tmp_tree("denied");
        let src = tmp.join("AndroidData");
        std::fs::create_dir_all(&src).unwrap();
        for n in ["a.bin", "b.bin", "c.bin"] {
            std::fs::write(src.join(n), vec![1u8; 70_000]).unwrap();
        }
        let fake = FakePhone::start(&[]);
        fake.state.lock().unwrap().deny.push("/sdcard/Android/data".into());
        let mut seen = Vec::new();
        let s = push_items(
            &fake.client(),
            &Target::Serial("SER"),
            &[src],
            "/sdcard/Android/data",
            &mut |p| seen.push(p.clone()),
            &AtomicBool::new(false),
        );
        assert_eq!(s.files, 0);
        assert_eq!(s.dirs, 0);
        assert!(s.top.is_empty());
        let fatal = s.fatal.as_deref().expect("fatal");
        assert!(fatal.to_lowercase().contains("permission denied"), "{fatal}");
        assert_eq!(s.failed.len(), 1);
        // Stopped right away: no file was attempted and no scan ran.
        assert!(fake.state.lock().unwrap().sends.is_empty());
        assert!(!fake.shell().iter().any(|c| c.starts_with("am broadcast")));
        assert!(!seen.is_empty());
        assert_eq!(seen[0].files_total, 3);
        std::fs::remove_dir_all(&tmp).unwrap();
    }

    #[test]
    fn push_items_records_a_failed_file_and_goes_on() {
        let tmp = tmp_tree("one-fails");
        let src = tmp.join("Batch");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(src.join("a.bin"), b"aaa").unwrap();
        std::fs::write(src.join("b.bin"), b"bbbb").unwrap();
        std::fs::write(src.join("c.bin"), b"ccccc").unwrap();
        let fake = FakePhone::start(&[]);
        fake.state
            .lock()
            .unwrap()
            .fail_sends
            .insert("/sdcard/Download/Batch/b.bin".into(), "I/O error".into());
        let mut seen = Vec::new();
        let s = push_items(
            &fake.client(),
            &Target::Serial("SER"),
            &[src],
            "/sdcard/Download",
            &mut |p| seen.push(p.clone()),
            &AtomicBool::new(false),
        );
        assert!(s.fatal.is_none());
        assert!(!s.cancelled);
        assert_eq!((s.files, s.bytes), (2, 8));
        assert_eq!(s.failed.len(), 1);
        assert_eq!(s.failed[0].name, "Batch/b.bin");
        assert!(s.failed[0].error.contains("I/O error"), "{:?}", s.failed);
        assert_eq!(
            fake.sent_paths(),
            ["/sdcard/Download/Batch/a.bin", "/sdcard/Download/Batch/c.bin"]
        );
        assert_eq!(fake.gets("/sdcard/Download/Batch/b.bin"), None);
        // The failed path was cleaned up on the phone.
        assert!(fake
            .shell()
            .iter()
            .any(|c| c == "rm -f '/sdcard/Download/Batch/b.bin'"));
        let last = seen.last().unwrap();
        assert_eq!((last.files_done, last.files_total), (2, 3));
        // Bytes the phone received before refusing b.bin still count as sent
        // on the bar; the summary counts only complete files (2+5).
        assert_eq!(last.bytes_done, 12);
        assert_eq!(s.bytes, 8);
        std::fs::remove_dir_all(&tmp).unwrap();
    }

    #[test]
    fn push_items_cancels_between_chunks_and_removes_the_half_sent_file() {
        let tmp = tmp_tree("cancel");
        let src = tmp.join("big.bin");
        std::fs::write(&src, vec![7u8; 200_000]).unwrap();
        let fake = FakePhone::start(&[]);
        let cancel = AtomicBool::new(false);
        let s = push_items(
            &fake.client(),
            &Target::Serial("SER"),
            &[src],
            "/sdcard/Download",
            &mut |p| {
                if p.bytes_done >= SYNC_DATA_MAX as u64 {
                    cancel.store(true, Ordering::Relaxed);
                }
            },
            &cancel,
        );
        assert!(s.cancelled, "{s:?}");
        assert!(s.fatal.is_none());
        assert_eq!((s.files, s.bytes), (0, 0));
        assert!(s.failed.is_empty());
        assert!(fake.state.lock().unwrap().sends.is_empty());
        assert!(fake
            .shell()
            .iter()
            .any(|c| c == "rm -f '/sdcard/Download/big.bin'"));
        std::fs::remove_dir_all(&tmp).unwrap();
    }

    #[test]
    fn push_items_handles_empty_folders_and_zero_byte_files() {
        let tmp = tmp_tree("empty");
        let src = tmp.join("Empty");
        std::fs::create_dir_all(src.join("Sub")).unwrap();
        std::fs::write(src.join("zero.txt"), b"").unwrap();
        let fake = FakePhone::start(&[]);
        let mut seen = Vec::new();
        let s = push_items(
            &fake.client(),
            &Target::Serial("SER"),
            &[src],
            "/sdcard/Download",
            &mut |p| seen.push(p.clone()),
            &AtomicBool::new(false),
        );
        assert!(s.ok(), "{s:?}");
        assert_eq!((s.files, s.dirs, s.bytes), (1, 2, 0));
        assert_eq!(fake.gets("/sdcard/Download/Empty/Sub"), Some(DIR_MODE));
        let sends = fake.state.lock().unwrap().sends.clone();
        assert_eq!(sends, [("/sdcard/Download/Empty/zero.txt".to_string(), Vec::new())]);
        // No bytes at all: the bar follows files, then folders.
        let first = &seen[0];
        assert_eq!((first.bytes_total, first.files_total, first.dirs_total), (0, 1, 2));
        assert_eq!(first.fraction(), Some(0.0));
        assert_eq!(seen.last().unwrap().fraction(), Some(1.0));
        std::fs::remove_dir_all(&tmp).unwrap();
    }

    #[test]
    fn push_items_reports_a_missing_local_item() {
        let tmp = tmp_tree("missing");
        let ghost = tmp.join("ghost.txt");
        let fake = FakePhone::start(&[]);
        let s = push_items(
            &fake.client(),
            &Target::Serial("SER"),
            &[ghost],
            "/sdcard/Download",
            &mut |_| {},
            &AtomicBool::new(false),
        );
        assert!(s.fatal.is_none());
        assert_eq!((s.files, s.dirs), (0, 0));
        assert!(s.top.is_empty());
        assert_eq!(s.failed.len(), 1);
        assert_eq!(s.failed[0].name, "ghost.txt");
        assert!(fake.state.lock().unwrap().sends.is_empty());
        std::fs::remove_dir_all(&tmp).unwrap();
    }

    #[test]
    fn push_items_stops_creating_folders_when_cancelled() {
        let tmp = tmp_tree("cancel-dirs");
        let src = tmp.join("Tree");
        for n in ["a", "b", "c", "d"] {
            std::fs::create_dir_all(src.join(n)).unwrap();
        }
        let fake = FakePhone::start(&[]);
        let cancel = AtomicBool::new(false);
        let s = push_items(
            &fake.client(),
            &Target::Serial("SER"),
            &[src],
            "/sdcard/Download",
            &mut |p| {
                if p.dirs_done >= 1 {
                    cancel.store(true, Ordering::Relaxed);
                }
            },
            &cancel,
        );
        assert!(s.cancelled, "{s:?}");
        assert!(s.fatal.is_none());
        assert!(s.failed.is_empty());
        // The destination and the root folder were made, then cancel stopped
        // the walk before the first subfolder; nothing was sent and no
        // subfolder was created or scanned.
        assert_eq!(
            fake.state.lock().unwrap().mkdirs.clone(),
            ["/sdcard/Download", "/sdcard/Download/Tree"]
        );
        assert!(fake.state.lock().unwrap().sends.is_empty());
        let scans: Vec<String> = fake
            .shell()
            .into_iter()
            .filter(|c| c.starts_with("am broadcast"))
            .collect();
        assert!(
            scans
                .iter()
                .all(|c| c.contains("-d 'file:///sdcard/Download/Tree'")),
            "{scans:?}"
        );
        assert!(scans.len() <= 1, "{scans:?}");
        std::fs::remove_dir_all(&tmp).unwrap();
    }
}
