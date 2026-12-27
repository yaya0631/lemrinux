//! Files on an iPhone/iPad (port of backend/lemrinux/apple/files.py, extended
//! for v2.6 to browse, download, upload folders and manage files).
//!
//! iOS has no shared Download folder a PC can write to. Finder's "File Sharing"
//! uses house_arrest: an app with `UIFileSharingEnabled` exposes its Documents
//! folder over AFC, and the file then shows in that app and in Files > On My
//! iPhone. Needs Apple Mobile Device Service (usbmux) and a trusted device;
//! never starts a pairing.
//!
//! The virtual path model mirrors Android's Files drawer:
//!
//! - `/` is the list of File Sharing apps (a folder per app);
//! - `/AppName` is that app's Documents folder;
//! - `/AppName/sub/file` is a path inside its Documents folder.
//!
//! App display names are turned into deterministic, unique path segments
//! (`/`, `\` and control characters become `_`; duplicate names get ` (2)`,
//! ` (3)`, ...). Everything outside the app's Documents folder (other app
//! containers, system folders, `..` traversal) is private to iOS and is
//! rejected with an explicit error instead of a generic permission failure.

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::io;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::UNIX_EPOCH;

use idevice::{
    afc::{errors::AfcError, opcode::AfcFopenMode, AfcClient},
    house_arrest::HouseArrestClient,
    installation_proxy::InstallationProxyClient,
    IdeviceError, IdeviceService,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use lemrinux_core::files::{
    Entry, TransferError, UploadFailure, UploadProgress, UploadSummary, MODE_DIR, MODE_FILE,
    MODE_LINK, MODE_OTHER,
};

use crate::link::provider;

const DOCUMENTS: &str = "/Documents";
/// Per AFC write/read: smooth progress, bounded memory.
const CHUNK: usize = 1 << 20;

/// Errors the Apple Files backend distinguishes. The kind is kept so the
/// desktop can explain iOS's File Sharing limits, a removed/unsharing app, or
/// a disconnected/untrusted device instead of showing "permission denied".
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ErrorKind {
    /// iOS/AFC refused access (usually outside an app's shared Documents folder).
    Denied,
    /// The folder/file or app no longer exists.
    NotFound,
    /// A destination/folder expected to be a folder is a file.
    NotDir,
    /// A path expected to be a file is a folder.
    IsDir,
    /// The name is already taken.
    AlreadyExists,
    /// The device is gone, locked/not trusted, or usbmuxd is not reachable.
    NotConnected,
    /// The app does not expose its Documents folder through File Sharing.
    NotSharing,
    /// Any other failure (local I/O, protocol, ...).
    Other,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FilesError {
    pub kind: ErrorKind,
    pub message: String,
}

impl FilesError {
    pub fn new(kind: ErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }

    pub fn denied(message: impl Into<String>) -> Self {
        Self::new(ErrorKind::Denied, message)
    }

    pub fn not_found(message: impl Into<String>) -> Self {
        Self::new(ErrorKind::NotFound, message)
    }

    pub fn is_denied(&self) -> bool {
        self.kind == ErrorKind::Denied
    }
}

impl std::fmt::Display for FilesError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let msg = self.message.trim();
        match self.kind {
            ErrorKind::Denied => {
                if msg.is_empty() {
                    write!(f, "Permission denied")
                } else {
                    write!(f, "Permission denied: {msg}")
                }
            }
            ErrorKind::NotFound => {
                if msg.is_empty() {
                    write!(f, "Not found")
                } else {
                    write!(f, "Not found: {msg}")
                }
            }
            ErrorKind::NotDir => write!(f, "Not a folder: {msg}"),
            ErrorKind::IsDir => write!(f, "Is a folder: {msg}"),
            ErrorKind::AlreadyExists => write!(f, "Already exists: {msg}"),
            ErrorKind::NotConnected => {
                if msg.is_empty() {
                    write!(f, "device not connected or not trusted")
                } else {
                    write!(f, "device not connected or not trusted: {msg}")
                }
            }
            ErrorKind::NotSharing => {
                if msg.is_empty() {
                    write!(f, "app does not share files")
                } else {
                    write!(f, "app does not share files: {msg}")
                }
            }
            ErrorKind::Other => write!(f, "{msg}"),
        }
    }
}

impl std::error::Error for FilesError {}

fn map_afc(context: &str, e: AfcError) -> FilesError {
    let kind = match e {
        AfcError::PermDenied => ErrorKind::Denied,
        AfcError::ObjectNotFound => ErrorKind::NotFound,
        AfcError::ObjectIsDir => ErrorKind::IsDir,
        AfcError::ObjectExists => ErrorKind::AlreadyExists,
        AfcError::ServiceNotConnected | AfcError::MuxError => ErrorKind::NotConnected,
        _ => ErrorKind::Other,
    };
    FilesError::new(kind, format!("{context}: {e}"))
}

fn map_idevice(context: &str, e: IdeviceError) -> FilesError {
    match e {
        IdeviceError::Afc(ae) => map_afc(context, ae),
        IdeviceError::DeviceNotFound
        | IdeviceError::DeviceLocked
        | IdeviceError::NoEstablishedConnection
        | IdeviceError::InvalidHostID
        | IdeviceError::Socket(_) => {
            FilesError::new(ErrorKind::NotConnected, format!("{context}: {e}"))
        }
        IdeviceError::GetProhibited => FilesError::denied(context),
        _ => FilesError::new(ErrorKind::Other, format!("{context}: {e}")),
    }
}

fn map_vend(e: IdeviceError) -> FilesError {
    let text = e.to_string();
    if matches!(e, IdeviceError::UnexpectedResponse(_))
        || text.to_lowercase().contains("house_arrest")
    {
        FilesError::new(ErrorKind::NotSharing, text)
    } else {
        map_idevice("house_arrest", e)
    }
}

fn map_provider(e: String) -> FilesError {
    FilesError::new(ErrorKind::NotConnected, e)
}

fn map_installation(e: impl std::fmt::Display) -> FilesError {
    let text = e.to_string();
    let low = text.to_lowercase();
    let kind = if low.contains("device not found")
        || low.contains("no device")
        || low.contains("not connected")
        || low.contains("usbmuxd")
        || low.contains("connection refused")
        || low.contains("socket")
        || low.contains("not trusted")
        || low.contains("invalidhostid")
    {
        ErrorKind::NotConnected
    } else {
        ErrorKind::Other
    };
    FilesError::new(kind, format!("app list: {text}"))
}

/// A file name without folders or characters iOS/AFC would refuse; at most 200 bytes.
pub fn safe_name(name: &str) -> Option<String> {
    let clean: String = name
        .chars()
        .map(|c| {
            if (c as u32) < 32 || "\"*/:<>?\\|".contains(c) {
                '_'
            } else {
                c
            }
        })
        .collect();
    let mut clean = clean.trim().trim_end_matches('.').to_string();
    if clean.is_empty() || clean.chars().all(|c| c == '.' || c == '_') {
        return None;
    }
    if clean.len() > 200 {
        let (mut stem, ext) = split_ext(&clean);
        let ext = if ext.len() <= 10 { ext } else { String::new() };
        while stem.len() + ext.len() > 200 {
            stem.pop();
        }
        clean = stem + &ext;
    }
    Some(clean)
}

/// ("name", ".ext"); a leading dot alone is no extension (".bashrc").
fn split_ext(name: &str) -> (String, String) {
    match name.rfind('.') {
        Some(i) if i > 0 && name.len() - i <= 10 => (name[..i].to_string(), name[i..].to_string()),
        _ => (name.to_string(), String::new()),
    }
}

/// "a (n).txt"
pub fn numbered(name: &str, n: u32) -> String {
    let (stem, ext) = split_ext(name);
    format!("{stem} ({n}){ext}")
}

/// Deterministic virtual-root segment for an app display name. Keeps normal
/// names (`My App`) and replaces path separators/control characters; falls
/// back to the bundle id when nothing usable is left.
fn app_segment(name: &str, bundle: &str) -> String {
    let clean = |s: &str| -> String {
        let mut out: String = s
            .chars()
            .map(|c| {
                if c == '/' || c == '\\' || c.is_control() {
                    '_'
                } else {
                    c
                }
            })
            .collect();
        out = out.trim().trim_matches('.').trim().to_string();
        if out.is_empty() {
            out = "App".into();
        }
        while out.len() > 200 {
            out.pop();
        }
        out
    };
    let raw = name.trim().trim_matches('.').trim();
    let mut seg = clean(if raw.is_empty() { bundle } else { name });
    if seg == "." || seg == ".." {
        seg = clean(bundle);
    }
    seg
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AppEntry {
    pub bundle: String,
    /// Original app display name.
    pub name: String,
    /// Unique folder name under the virtual `/` root.
    pub segment: String,
}

/// The File Sharing apps as a virtual folder listing. Built from the device's
/// installation list on every operation so a changed app list is picked up.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AppCatalog {
    entries: Vec<AppEntry>,
}

impl AppCatalog {
    pub fn new(apps: &[(String, String)]) -> Self {
        let mut apps: Vec<&(String, String)> = apps.iter().collect();
        apps.sort_by(|a, b| {
            a.1.to_lowercase()
                .cmp(&b.1.to_lowercase())
                .then_with(|| a.0.cmp(&b.0))
        });
        let mut used: HashSet<String> = HashSet::new();
        let mut entries = Vec::with_capacity(apps.len());
        for (bundle, name) in apps {
            let base = app_segment(name, bundle);
            let mut segment = base.clone();
            let mut n = 2u32;
            while !used.insert(segment.to_lowercase()) {
                segment = format!("{base} ({n})");
                n += 1;
            }
            entries.push(AppEntry {
                bundle: bundle.clone(),
                name: name.clone(),
                segment,
            });
        }
        Self { entries }
    }

    pub fn entries(&self) -> &[AppEntry] {
        &self.entries
    }

    /// Virtual-root entries: one folder per File Sharing app.
    pub fn root_entries(&self) -> Vec<Entry> {
        self.entries
            .iter()
            .map(|a| Entry {
                name: a.segment.clone(),
                mode: MODE_DIR,
                size: 0,
                mtime: 0,
            })
            .collect()
    }

    pub fn find(&self, segment: &str) -> Option<&AppEntry> {
        self.entries
            .iter()
            .find(|a| a.segment.eq_ignore_ascii_case(segment))
    }

    /// Resolves `/` or `/AppName[/rel...]` to an app and its path inside Documents.
    pub fn resolve<'a>(&'a self, path: &str) -> Result<Location<'a>, FilesError> {
        let clean = clean_virtual_path(path)?;
        if clean == "/" {
            return Ok(Location::Root);
        }
        let body = clean.trim_start_matches('/');
        let (first, rest) = match body.split_once('/') {
            Some((first, rest)) => (first, rest),
            None => (body, ""),
        };
        let app = self.find(first).ok_or_else(|| {
            FilesError::not_found(format!(
                "app \"{first}\" is not installed or does not share files"
            ))
        })?;
        let rel = validate_rel(rest)?;
        Ok(Location::App { app, rel })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Location<'a> {
    Root,
    App { app: &'a AppEntry, rel: String },
}

/// True when `path` tries to leave the virtual app Documents model: relative
/// paths, empty/`.`/`..` components, NUL, or the app-list root itself when a
/// concrete folder/file is required. Such paths would otherwise reach an app
/// container (`Library`, `tmp`, another app) that iOS keeps private.
pub fn is_restricted_path(path: &str) -> bool {
    if path.is_empty() || !path.starts_with('/') {
        return true;
    }
    path.split('/').skip(1).any(|seg| {
        seg == "." || seg == ".." || seg.contains('\0') || (path.contains("//") && seg.is_empty())
    })
}

fn clean_virtual_path(path: &str) -> Result<String, FilesError> {
    if path.is_empty() {
        return Ok("/".into());
    }
    if !path.starts_with('/') {
        return Err(FilesError::denied(
            "only an app's Documents folder can be accessed; other app containers stay private to iOS",
        ));
    }
    if path.contains("//") {
        return Err(FilesError::denied(
            "only an app's Documents folder can be accessed; other app containers stay private to iOS",
        ));
    }
    let trimmed = path.trim_end_matches('/');
    if trimmed.is_empty() {
        return Ok("/".into());
    }
    let mut segs = Vec::new();
    for seg in trimmed.split('/').skip(1) {
        if seg.is_empty() || seg == "." || seg == ".." || seg.contains('\0') {
            return Err(FilesError::denied(
                "only an app's Documents folder can be accessed; other app containers stay private to iOS",
            ));
        }
        segs.push(seg);
    }
    Ok(format!("/{}", segs.join("/")))
}

fn validate_rel(rel: &str) -> Result<String, FilesError> {
    if rel.is_empty() {
        return Ok(String::new());
    }
    if rel.starts_with('/') || rel.ends_with('/') {
        return Err(FilesError::denied(
            "only an app's Documents folder can be accessed; other app containers stay private to iOS",
        ));
    }
    for seg in rel.split('/') {
        if seg.is_empty() || seg == "." || seg == ".." || seg.contains('\0') {
            return Err(FilesError::denied(
                "only an app's Documents folder can be accessed; other app containers stay private to iOS",
            ));
        }
    }
    Ok(rel.to_string())
}

fn root_denied() -> FilesError {
    FilesError::denied("cannot write to the app list: open an app folder first")
}

fn is_root_error_text(e: &str) -> bool {
    let low = e.to_lowercase();
    low.contains("app list") || low.contains("open an app folder")
}

/// True when an error string says the path is outside an app's shared
/// Documents folder (another app container, system folder or traversal).
pub fn is_private_container_error(e: &str) -> bool {
    let low = e.to_lowercase();
    low.contains("other app containers")
        || low.contains("private to ios")
        || low.contains("only an app's documents")
}

/// True when an error string is iOS permission/private-container restriction.
pub fn is_denied_error(e: &str) -> bool {
    let low = e.to_lowercase();
    low.contains("permission denied")
        || low.contains("operation not permitted")
        || low.contains("read-only file system")
        || is_private_container_error(e)
}

/// True when an error string means the app does not share files or vanished.
pub fn is_not_sharing_error(e: &str) -> bool {
    let low = e.to_lowercase();
    low.contains("does not share files")
        || low.contains("not sharing files")
        || low.contains("applicationnotinstalled")
        || low.contains("applicationlookupfailed")
        || low.contains("is not installed")
}

/// True when an error string means the iPhone/iPad is gone or not trusted.
pub fn is_not_connected_error(e: &str) -> bool {
    let low = e.to_lowercase();
    [
        "not connected",
        "not trusted",
        "device not found",
        "device locked",
        "no device",
        "offline",
        "usbmuxd",
        "pair record",
        "invalidhostid",
        "connection refused",
        "connection reset",
        "broken pipe",
        "socket",
    ]
    .iter()
    .any(|p| low.contains(p))
}

fn is_root_error(e: &str) -> bool {
    is_root_error_text(e)
}

fn is_fatal(e: &FilesError) -> bool {
    match e.kind {
        ErrorKind::Denied
        | ErrorKind::NotFound
        | ErrorKind::NotConnected
        | ErrorKind::NotSharing => true,
        ErrorKind::NotDir | ErrorKind::IsDir | ErrorKind::AlreadyExists | ErrorKind::Other => {
            let low = e.to_string().to_lowercase();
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
            .any(|p| low.contains(p))
        }
    }
}

/// What one backend write ended with. Local read errors do not make the
/// destination unwritable, so they are kept apart from remote errors.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PutError {
    Cancelled,
    Local(String),
    Remote(FilesError),
}

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + 'a>>;

/// Device file operations on one app's Documents folder. `rel` is relative to
/// `/Documents`, with `""` meaning the Documents root. Keeping this trait
/// separate lets the whole upload/list/download state machine be tested with a
/// deterministic in-memory fake (and optionally a fake AFC wire fixture).
pub trait FilesBackend {
    fn apps<'a>(&'a self) -> BoxFuture<'a, Result<Vec<(String, String)>, FilesError>>;
    fn list<'a>(
        &'a self,
        bundle: &'a str,
        rel: &'a str,
    ) -> BoxFuture<'a, Result<Vec<Entry>, FilesError>>;
    fn stat<'a>(
        &'a self,
        bundle: &'a str,
        rel: &'a str,
    ) -> BoxFuture<'a, Result<Option<Entry>, FilesError>>;
    fn make_dir<'a>(
        &'a self,
        bundle: &'a str,
        rel: &'a str,
    ) -> BoxFuture<'a, Result<(), FilesError>>;
    fn put<'a>(
        &'a self,
        bundle: &'a str,
        rel: &'a str,
        local: &'a Path,
        progress: &'a mut dyn FnMut(u64),
        cancel: &'a AtomicBool,
    ) -> BoxFuture<'a, Result<u64, PutError>>;
    fn get_to<'a>(
        &'a self,
        bundle: &'a str,
        rel: &'a str,
        dest: &'a Path,
        progress: &'a mut dyn FnMut(u64),
        cancel: &'a AtomicBool,
    ) -> BoxFuture<'a, Result<u64, TransferError>>;
    fn remove<'a>(
        &'a self,
        bundle: &'a str,
        rel: &'a str,
        dir: bool,
    ) -> BoxFuture<'a, Result<(), FilesError>>;
}

/// The real HouseArrest/AFC backend (one new connection per operation, so
/// browsing stays independent of mirroring and concurrent jobs never share a
/// socket).
#[derive(Clone, Debug)]
pub struct AfcBackend {
    udid: String,
}

impl AfcBackend {
    pub fn new(udid: impl Into<String>) -> Self {
        Self { udid: udid.into() }
    }

    async fn connect_documents(&self, bundle: &str) -> Result<AfcClient, FilesError> {
        let p = provider(&self.udid).await.map_err(map_provider)?;
        let house = HouseArrestClient::connect(&p)
            .await
            .map_err(|e| map_idevice("house_arrest", e))?;
        house
            .vend_documents(bundle.to_string())
            .await
            .map_err(map_vend)
    }
}

fn afc_path(rel: &str) -> Result<String, FilesError> {
    let rel = validate_rel(rel)?;
    if rel.is_empty() {
        Ok(DOCUMENTS.to_string())
    } else {
        Ok(format!("{DOCUMENTS}/{rel}"))
    }
}

fn parse_mtime(raw: Option<&String>) -> u32 {
    let Some(raw) = raw else { return 0 };
    let Ok(v) = raw.parse::<u64>() else { return 0 };
    // AFC reports st_mtime in nanoseconds; tolerate second-valued fixtures.
    let secs = if v >= 100_000_000_000 {
        v / 1_000_000_000
    } else {
        v
    };
    secs.min(u64::from(u32::MAX)) as u32
}

fn entry_from_kvs(name: &str, kvs: &HashMap<String, String>) -> Entry {
    let mode = match kvs
        .get("st_ifmt")
        .map(|s| s.to_ascii_uppercase())
        .as_deref()
    {
        Some("S_IFDIR") => MODE_DIR,
        Some("S_IFREG") => MODE_FILE,
        Some("S_IFLNK") => MODE_LINK,
        Some("S_IFIFO") | Some("S_IFCHR") | Some("S_IFBLK") | Some("S_IFSOCK") => MODE_OTHER,
        _ => MODE_FILE,
    };
    let size = kvs
        .get("st_size")
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(0);
    Entry {
        name: name.to_string(),
        mode,
        size,
        mtime: parse_mtime(kvs.get("st_mtime")),
    }
}

impl FilesBackend for AfcBackend {
    fn apps<'a>(&'a self) -> BoxFuture<'a, Result<Vec<(String, String)>, FilesError>> {
        Box::pin(async move {
            let p = provider(&self.udid).await.map_err(map_provider)?;
            let mut proxy = InstallationProxyClient::connect(&p)
                .await
                .map_err(|e| map_idevice("installation_proxy", e))?;
            let apps = proxy
                .get_apps(Some("User"), None)
                .await
                .map_err(map_installation)?;
            let mut out: Vec<(String, String)> = apps
                .into_iter()
                .filter_map(|(bundle, info)| {
                    let d = info.as_dictionary()?;
                    d.get("UIFileSharingEnabled")?.as_boolean().filter(|b| *b)?;
                    let s = |k: &str| d.get(k).and_then(|v| v.as_string()).map(str::to_owned);
                    let name = s("CFBundleDisplayName")
                        .or_else(|| s("CFBundleName"))
                        .unwrap_or(bundle.clone());
                    Some((bundle, name))
                })
                .collect();
            out.sort_by_key(|(_, n)| n.to_lowercase());
            Ok(out)
        })
    }

    fn list<'a>(
        &'a self,
        bundle: &'a str,
        rel: &'a str,
    ) -> BoxFuture<'a, Result<Vec<Entry>, FilesError>> {
        Box::pin(async move {
            let dir = afc_path(rel)?;
            let mut afc = self.connect_documents(bundle).await?;
            let names = afc
                .list_dir(dir.clone())
                .await
                .map_err(|e| map_idevice("list folder", e))?;
            let mut out = Vec::new();
            for name in names {
                if name == "." || name == ".." || name.is_empty() {
                    continue;
                }
                let child = if rel.is_empty() {
                    format!("{DOCUMENTS}/{name}")
                } else {
                    format!("{dir}/{name}")
                };
                match afc.get_file_info_raw(child).await {
                    Ok(kvs) => out.push(entry_from_kvs(&name, &kvs)),
                    // An entry removed between readdir and stat is simply gone.
                    Err(IdeviceError::Afc(AfcError::ObjectNotFound)) => continue,
                    Err(e) => return Err(map_idevice("file info", e)),
                }
            }
            Ok(out)
        })
    }

    fn stat<'a>(
        &'a self,
        bundle: &'a str,
        rel: &'a str,
    ) -> BoxFuture<'a, Result<Option<Entry>, FilesError>> {
        Box::pin(async move {
            let path = afc_path(rel)?;
            let mut afc = self.connect_documents(bundle).await?;
            let name = rel.rsplit('/').next().unwrap_or("");
            match afc.get_file_info_raw(path).await {
                Ok(kvs) => Ok(Some(entry_from_kvs(name, &kvs))),
                Err(IdeviceError::Afc(AfcError::ObjectNotFound)) => Ok(None),
                Err(e) => Err(map_idevice("file info", e)),
            }
        })
    }

    fn make_dir<'a>(
        &'a self,
        bundle: &'a str,
        rel: &'a str,
    ) -> BoxFuture<'a, Result<(), FilesError>> {
        Box::pin(async move {
            let path = afc_path(rel)?;
            let mut afc = self.connect_documents(bundle).await?;
            match afc.mk_dir(path).await {
                Ok(()) => Ok(()),
                // `mkdir -p` semantics: an existing folder is fine.
                Err(IdeviceError::Afc(AfcError::ObjectExists)) => Ok(()),
                Err(e) => Err(map_idevice("make folder", e)),
            }
        })
    }

    fn put<'a>(
        &'a self,
        bundle: &'a str,
        rel: &'a str,
        local: &'a Path,
        progress: &'a mut dyn FnMut(u64),
        cancel: &'a AtomicBool,
    ) -> BoxFuture<'a, Result<u64, PutError>> {
        Box::pin(async move {
            if cancel.load(Ordering::Relaxed) {
                return Err(PutError::Cancelled);
            }
            let mut file = tokio::fs::File::open(local)
                .await
                .map_err(|e| PutError::Local(e.to_string()))?;
            let rel = afc_path(rel).map_err(PutError::Remote)?;
            let mut afc = self
                .connect_documents(bundle)
                .await
                .map_err(PutError::Remote)?;
            if cancel.load(Ordering::Relaxed) {
                return Err(PutError::Cancelled);
            }
            let mut fd = afc
                .open(rel.clone(), AfcFopenMode::WrOnly)
                .await
                .map_err(|e| PutError::Remote(map_idevice("open", e)))?;
            let mut buf = vec![0u8; CHUNK];
            let mut sent = 0u64;
            let mut failure: Option<PutError> = None;
            loop {
                if cancel.load(Ordering::Relaxed) {
                    failure = Some(PutError::Cancelled);
                    break;
                }
                let n = match file.read(&mut buf).await {
                    Ok(0) => break,
                    Ok(n) => n,
                    Err(e) => {
                        failure = Some(PutError::Local(e.to_string()));
                        break;
                    }
                };
                if let Err(e) = fd.write_entire(&buf[..n]).await {
                    failure = Some(PutError::Remote(map_idevice("write", e)));
                    break;
                }
                sent += n as u64;
                progress(sent);
            }
            match failure {
                Some(e) => {
                    let _ = fd.close().await;
                    Err(e)
                }
                None => {
                    fd.close()
                        .await
                        .map_err(|e| PutError::Remote(map_idevice("close", e)))?;
                    let mtime = std::fs::metadata(local)
                        .ok()
                        .and_then(|m| m.modified().ok())
                        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                        .map(|d| d.as_nanos() as u64)
                        .unwrap_or(0);
                    if mtime > 0 {
                        let _ = afc.set_file_time(rel, mtime).await;
                    }
                    Ok(sent)
                }
            }
        })
    }

    fn get_to<'a>(
        &'a self,
        bundle: &'a str,
        rel: &'a str,
        dest: &'a Path,
        progress: &'a mut dyn FnMut(u64),
        cancel: &'a AtomicBool,
    ) -> BoxFuture<'a, Result<u64, TransferError>> {
        Box::pin(async move {
            if cancel.load(Ordering::Relaxed) {
                return Err(TransferError::Cancelled);
            }
            let path = afc_path(rel).map_err(|e| TransferError::Failed(e.to_string()))?;
            let mut afc = self
                .connect_documents(bundle)
                .await
                .map_err(|e| TransferError::Failed(e.to_string()))?;
            let mut fd = afc
                .open(path, AfcFopenMode::RdOnly)
                .await
                .map_err(|e| TransferError::Failed(map_idevice("open", e).to_string()))?;
            let mut local = tokio::fs::File::create(dest)
                .await
                .map_err(|e| TransferError::Failed(e.to_string()))?;
            let mut buf = vec![0u8; CHUNK];
            let mut got = 0u64;
            let mut failure: Option<TransferError> = None;
            loop {
                if cancel.load(Ordering::Relaxed) {
                    failure = Some(TransferError::Cancelled);
                    break;
                }
                match fd.read(&mut buf).await {
                    Ok(0) => break,
                    Ok(n) => {
                        if let Err(e) = local.write_all(&buf[..n]).await {
                            failure = Some(TransferError::Failed(e.to_string()));
                            break;
                        }
                        got += n as u64;
                        progress(got);
                    }
                    Err(e) => {
                        failure = Some(TransferError::Failed(format!("read: {e}")));
                        break;
                    }
                }
            }
            match failure {
                Some(e) => {
                    let _ = fd.close().await;
                    let _ = local.flush().await;
                    Err(e)
                }
                None => {
                    let _ = fd.close().await;
                    local
                        .flush()
                        .await
                        .map_err(|e| TransferError::Failed(e.to_string()))?;
                    Ok(got)
                }
            }
        })
    }

    fn remove<'a>(
        &'a self,
        bundle: &'a str,
        rel: &'a str,
        dir: bool,
    ) -> BoxFuture<'a, Result<(), FilesError>> {
        Box::pin(async move {
            let path = afc_path(rel)?;
            let mut afc = self.connect_documents(bundle).await?;
            if dir {
                afc.remove_all(path)
                    .await
                    .map_err(|e| map_idevice("delete folder", e))
            } else {
                afc.remove(path)
                    .await
                    .map_err(|e| map_idevice("delete file", e))
            }
        })
    }
}

fn sort_entries(v: &mut [Entry]) {
    v.sort_by(|a, b| {
        b.is_dir()
            .cmp(&a.is_dir())
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
}

fn join_rel(parent: &str, name: &str) -> String {
    if parent.is_empty() {
        name.to_string()
    } else {
        format!("{parent}/{name}")
    }
}

fn virtual_path(app_segment: &str, rel: &str) -> String {
    if rel.is_empty() {
        format!("/{app_segment}")
    } else {
        format!("/{app_segment}/{rel}")
    }
}

/// Lists a virtual path (`/`, `/AppName`, `/AppName/sub`), sorted. Hidden
/// entries are dropped inside app folders unless `hidden` is true.
pub async fn list_entries<B: FilesBackend + ?Sized>(
    backend: &B,
    path: &str,
    hidden: bool,
) -> Result<Vec<Entry>, FilesError> {
    let clean = clean_virtual_path(path)?;
    let apps = backend.apps().await?;
    let catalog = AppCatalog::new(&apps);
    match catalog.resolve(&clean)? {
        Location::Root => Ok(catalog.root_entries()),
        Location::App { app, rel } => {
            let mut v = backend.list(&app.bundle, &rel).await?;
            if !hidden {
                v.retain(|e| !e.name.starts_with('.'));
            }
            sort_entries(&mut v);
            Ok(v)
        }
    }
}

/// Local path that does not exist yet: `name`, `name (1)`, ...
fn free_local(dir: &Path, name: &str) -> PathBuf {
    let clean = safe_name(name).unwrap_or_else(|| "file".into());
    let first = dir.join(&clean);
    if !first.exists() {
        return first;
    }
    for n in 1..1000 {
        let candidate = dir.join(numbered(&clean, n));
        if !candidate.exists() {
            return candidate;
        }
    }
    dir.join(numbered(&clean, 999))
}

/// Copies one remote file into `local_dir` under a free name. Writes to
/// `<name>.part` first, so a cancelled or failed copy never leaves a broken
/// file with the real name.
pub async fn pull_file_to<B: FilesBackend + ?Sized>(
    backend: &B,
    remote: &str,
    local_dir: &Path,
    progress: &mut dyn FnMut(u64),
    cancel: &AtomicBool,
) -> Result<PathBuf, TransferError> {
    let clean = clean_virtual_path(remote).map_err(|e| TransferError::Failed(e.to_string()))?;
    let apps = backend
        .apps()
        .await
        .map_err(|e| TransferError::Failed(e.to_string()))?;
    let catalog = AppCatalog::new(&apps);
    let (bundle, rel) = match catalog.resolve(&clean) {
        Ok(Location::App { app, rel }) => (app.bundle.clone(), rel),
        Ok(Location::Root) => {
            return Err(TransferError::Failed(
                "cannot copy the app list folder".into(),
            ))
        }
        Err(e) => return Err(TransferError::Failed(e.to_string())),
    };
    if rel.is_empty() {
        return Err(TransferError::Failed(
            "cannot copy an app folder as a file".into(),
        ));
    }
    if let Some(e) = backend
        .stat(&bundle, &rel)
        .await
        .map_err(|e| TransferError::Failed(e.to_string()))?
    {
        if e.is_dir() {
            return Err(TransferError::Failed("remote path is a folder".into()));
        }
    }
    std::fs::create_dir_all(local_dir).map_err(|e| TransferError::Failed(e.to_string()))?;
    let name = rel.rsplit('/').next().unwrap_or("file");
    let dest = free_local(local_dir, name);
    let part_name = format!(
        "{}.part",
        dest.file_name().and_then(|n| n.to_str()).unwrap_or("file")
    );
    let part = free_local(local_dir, &part_name);
    let result = backend.get_to(&bundle, &rel, &part, progress, cancel).await;
    match result {
        Ok(_) => {
            if let Err(e) = std::fs::rename(&part, &dest) {
                let _ = std::fs::remove_file(&part);
                return Err(TransferError::Failed(e.to_string()));
            }
            Ok(dest)
        }
        Err(e) => {
            let _ = std::fs::remove_file(&part);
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

fn canonical_dir(dir: &Path) -> PathBuf {
    std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf())
}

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

#[derive(Clone, Debug)]
struct Destination {
    bundle: String,
    app_segment: String,
    rel: String,
}

struct Upload<'a, 'p, B: FilesBackend + ?Sized> {
    backend: &'a B,
    dest: &'a Destination,
    cancel: &'a AtomicBool,
    progress: &'p mut dyn FnMut(&UploadProgress),
    p: UploadProgress,
    summary: UploadSummary,
    ancestors: HashSet<PathBuf>,
    cancelled: bool,
}

impl<'a, 'p, B: FilesBackend + ?Sized> Upload<'a, 'p, B> {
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

    fn backend_error(&mut self, name: &str, e: FilesError) -> bool {
        let msg = e.to_string();
        let fatal = is_fatal(&e);
        self.fail(name, msg.clone());
        if fatal {
            self.summary.fatal = Some(msg);
        }
        fatal
    }

    async fn free_remote_name(&mut self, rel: &str, name: &str) -> Result<String, FilesError> {
        if let Err(e) = validate_rel(rel) {
            return Err(e);
        }
        let candidate = join_rel(rel, name);
        match self.backend.stat(&self.dest.bundle, &candidate).await? {
            None => return Ok(name.to_string()),
            Some(_) => {}
        }
        for n in 1..1000u32 {
            let cand = numbered(name, n);
            let path = join_rel(rel, &cand);
            if self.backend.stat(&self.dest.bundle, &path).await?.is_none() {
                return Ok(cand);
            }
        }
        Err(FilesError::new(
            ErrorKind::AlreadyExists,
            "no free file name after 999 tries",
        ))
    }

    /// Sends one local file into `remote_rel` under a free name.
    async fn upload_file(
        &mut self,
        local: &Path,
        rel_display: &str,
        remote_rel: &str,
    ) -> Option<String> {
        if self.stopped() {
            return None;
        }
        let Some(name) = local
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .and_then(|n| safe_name(&n))
        else {
            self.fail(rel_display, "unusable file name");
            return None;
        };
        self.p.current = rel_display.to_string();
        self.report();
        let chosen = match self.free_remote_name(remote_rel, &name).await {
            Ok(n) => n,
            Err(e) => {
                self.backend_error(rel_display, e);
                return None;
            }
        };
        let target_rel = join_rel(remote_rel, &chosen);
        let base = self.p.bytes_done;
        let result = {
            let Self {
                backend,
                dest,
                cancel,
                progress,
                p,
                ..
            } = self;
            let mut on_chunk = |sent: u64| {
                p.bytes_done = base + sent;
                (**progress)(p);
            };
            backend
                .put(&dest.bundle, &target_rel, local, &mut on_chunk, cancel)
                .await
        };
        match result {
            Ok(sent) => {
                self.summary.files += 1;
                self.summary.bytes += sent;
                self.p.files_done += 1;
                self.p.current = rel_display.to_string();
                self.report();
                Some(target_rel)
            }
            Err(PutError::Cancelled) => {
                let _ = self
                    .backend
                    .remove(&self.dest.bundle, &target_rel, false)
                    .await;
                self.cancelled = true;
                None
            }
            Err(PutError::Local(msg)) => {
                let _ = self
                    .backend
                    .remove(&self.dest.bundle, &target_rel, false)
                    .await;
                self.fail(rel_display, msg);
                None
            }
            Err(PutError::Remote(e)) => {
                let _ = self
                    .backend
                    .remove(&self.dest.bundle, &target_rel, false)
                    .await;
                self.backend_error(rel_display, e);
                None
            }
        }
    }

    async fn resolve_remote_dir(
        &mut self,
        local: &Path,
        rel_display: &str,
        parent_rel: &str,
    ) -> Option<String> {
        let Some(name) = local
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .and_then(|n| safe_name(&n))
        else {
            self.fail(rel_display, "unusable folder name");
            return None;
        };
        let target = join_rel(parent_rel, &name);
        let found = match self.backend.stat(&self.dest.bundle, &target).await {
            Ok(v) => v,
            Err(e) => {
                self.backend_error(rel_display, e);
                return None;
            }
        };
        let remote = match found {
            Some(e) if e.is_dir() => return Some(target),
            Some(_) => match self.free_remote_name(parent_rel, &name).await {
                Ok(n) => join_rel(parent_rel, &n),
                Err(e) => {
                    self.backend_error(rel_display, e);
                    return None;
                }
            },
            None => target,
        };
        if let Err(e) = self.backend.make_dir(&self.dest.bundle, &remote).await {
            self.backend_error(rel_display, e);
            return None;
        }
        self.summary.dirs += 1;
        Some(remote)
    }

    async fn upload_dir(
        &mut self,
        local: &Path,
        rel_display: &str,
        parent_rel: &str,
    ) -> Option<String> {
        if self.stopped() {
            return None;
        }
        let key = canonical_dir(local);
        if !self.ancestors.insert(key.clone()) {
            self.summary.skipped += 1;
            return None;
        }
        let out = Box::pin(self.upload_dir_inner(local, rel_display, parent_rel)).await;
        self.ancestors.remove(&key);
        out
    }

    async fn upload_dir_inner(
        &mut self,
        local: &Path,
        rel_display: &str,
        parent_rel: &str,
    ) -> Option<String> {
        let remote = self
            .resolve_remote_dir(local, rel_display, parent_rel)
            .await?;
        self.p.dirs_done += 1;
        self.p.current = rel_display.to_string();
        self.report();
        let (children, skipped) = match read_children(local) {
            Ok(v) => v,
            Err(e) => {
                self.fail(rel_display, e.to_string());
                return Some(remote);
            }
        };
        self.summary.skipped += skipped;
        for child in children {
            if self.stopped() {
                return Some(remote);
            }
            let crel = format!("{rel_display}/{}", child.name.to_string_lossy());
            if child.dir {
                Box::pin(self.upload_dir(&child.path, &crel, &remote)).await;
            } else {
                Box::pin(self.upload_file(&child.path, &crel, &remote)).await;
            }
        }
        Some(remote)
    }

    async fn upload_root(&mut self, item: &Path, remote_rel: &str) {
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
            if let Some(remote) = self.upload_dir(item, &name, remote_rel).await {
                if self.summary.files + self.summary.dirs > before {
                    self.summary
                        .top
                        .push(virtual_path(&self.dest.app_segment, &remote));
                }
            }
        } else if meta.is_file() {
            if let Some(remote) = self.upload_file(item, &name, remote_rel).await {
                self.summary
                    .top
                    .push(virtual_path(&self.dest.app_segment, &remote));
            }
        } else {
            self.summary.skipped += 1;
        }
    }
}

async fn ensure_dir_path<B: FilesBackend + ?Sized>(
    backend: &B,
    bundle: &str,
    rel: &str,
) -> Result<(), FilesError> {
    if rel.is_empty() {
        return Ok(());
    }
    let mut cur = String::new();
    for seg in rel.split('/') {
        cur = join_rel(&cur, seg);
        match backend.stat(bundle, &cur).await? {
            Some(e) if e.is_dir() => {}
            Some(_) => {
                return Err(FilesError::new(
                    ErrorKind::NotDir,
                    format!("{} is a file", virtual_path(bundle, &cur)),
                ));
            }
            None => backend.make_dir(bundle, &cur).await?,
        }
    }
    Ok(())
}

/// Scans the local tree, reports totals up front, then uploads into the
/// already-resolved destination. All operations are cancelled cooperatively
/// between chunks; a half-sent file is removed from the device.
async fn push_scanned<B: FilesBackend + ?Sized>(
    backend: &B,
    dest: &Destination,
    items: &[PathBuf],
    totals: UploadProgress,
    progress: &mut dyn FnMut(&UploadProgress),
    cancel: &AtomicBool,
) -> UploadSummary {
    if let Err(e) = ensure_dir_path(backend, &dest.bundle, &dest.rel).await {
        let msg = e.to_string();
        let mut p = totals;
        p.current.clear();
        progress(&p);
        return UploadSummary {
            failed: vec![UploadFailure {
                name: format!("{}", virtual_path(&dest.app_segment, &dest.rel)),
                error: msg.clone(),
            }],
            fatal: Some(msg),
            ..Default::default()
        };
    }
    let mut up = Upload {
        backend,
        dest,
        cancel,
        progress,
        p: totals,
        summary: UploadSummary::default(),
        ancestors: HashSet::new(),
        cancelled: false,
    };
    for item in items {
        if up.stopped() {
            break;
        }
        up.upload_root(item, &dest.rel).await;
    }
    if cancel.load(Ordering::Relaxed) && up.summary.fatal.is_none() {
        up.cancelled = true;
    }
    up.summary.cancelled = up.cancelled;
    up.p.current.clear();
    up.report();
    up.summary
}

fn scan_items(items: &[PathBuf], cancel: &AtomicBool) -> (UploadProgress, u64) {
    let mut totals = UploadProgress::default();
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
    (totals, skipped)
}

/// Uploads local files/folders into the virtual folder `remote_dir`
/// (`/AppName` or `/AppName/sub`). Mirrors Android's `browse::push_items`:
/// existing folders merge, existing files are never overwritten (`name (1)`),
/// a folder colliding with a file becomes `Folder (1)`, symlinks/special
/// files/cycles are skipped and counted, per-file failures continue, a fatal
/// destination/connection error stops, and Cancel removes the half-sent file.
pub async fn push_items_to<B: FilesBackend + ?Sized>(
    backend: &B,
    items: &[PathBuf],
    remote_dir: &str,
    progress: &mut dyn FnMut(&UploadProgress),
    cancel: &AtomicBool,
) -> UploadSummary {
    let (totals, _) = scan_items(items, cancel);
    if items.is_empty() {
        return UploadSummary::default();
    }
    progress(&totals);
    if cancel.load(Ordering::Relaxed) {
        return UploadSummary {
            cancelled: true,
            ..Default::default()
        };
    }
    let fatal =
        |e: FilesError, totals: &UploadProgress, progress: &mut dyn FnMut(&UploadProgress)| {
            let msg = e.to_string();
            let mut p = totals.clone();
            p.current.clear();
            progress(&p);
            UploadSummary {
                failed: vec![UploadFailure {
                    name: remote_dir.to_string(),
                    error: msg.clone(),
                }],
                fatal: Some(msg),
                ..Default::default()
            }
        };
    let clean = match clean_virtual_path(remote_dir) {
        Ok(p) => p,
        Err(e) => return fatal(e, &totals, progress),
    };
    if clean == "/" {
        return fatal(root_denied(), &totals, progress);
    }
    let apps = match backend.apps().await {
        Ok(a) => a,
        Err(e) => return fatal(e, &totals, progress),
    };
    let catalog = AppCatalog::new(&apps);
    let (app, rel) = match catalog.resolve(&clean) {
        Ok(Location::App { app, rel }) => (app, rel),
        Ok(Location::Root) => return fatal(root_denied(), &totals, progress),
        Err(e) => {
            let single = clean.trim_start_matches('/').split('/').count() == 1;
            if single && e.kind == ErrorKind::NotFound {
                return fatal(root_denied(), &totals, progress);
            }
            return fatal(e, &totals, progress);
        }
    };
    let dest = Destination {
        bundle: app.bundle.clone(),
        app_segment: app.segment.clone(),
        rel,
    };
    push_scanned(backend, &dest, items, totals, progress, cancel).await
}

/// Uploads into an app's Documents root chosen directly by bundle id (used by
/// the drop-to-app picker, which already knows the app).
pub async fn push_items_to_bundle<B: FilesBackend + ?Sized>(
    backend: &B,
    bundle: &str,
    app_label: &str,
    items: &[PathBuf],
    progress: &mut dyn FnMut(&UploadProgress),
    cancel: &AtomicBool,
) -> UploadSummary {
    let (totals, _) = scan_items(items, cancel);
    if items.is_empty() {
        return UploadSummary::default();
    }
    progress(&totals);
    if cancel.load(Ordering::Relaxed) {
        return UploadSummary {
            cancelled: true,
            ..Default::default()
        };
    }
    let dest = Destination {
        bundle: bundle.to_string(),
        app_segment: app_segment(app_label, bundle),
        rel: String::new(),
    };
    push_scanned(backend, &dest, items, totals, progress, cancel).await
}

/// Creates one folder inside an app's Documents folder (existing folder is
/// fine, like `mkdir -p`). The virtual root `/` and app roots cannot be
/// created: only apps installed on the device appear there.
pub async fn make_dir_at<B: FilesBackend + ?Sized>(
    backend: &B,
    path: &str,
) -> Result<(), FilesError> {
    let clean = clean_virtual_path(path)?;
    let apps = backend.apps().await?;
    let catalog = AppCatalog::new(&apps);
    match catalog.resolve(&clean) {
        Ok(Location::App { app, rel }) if !rel.is_empty() => {
            match backend.stat(&app.bundle, &rel).await? {
                Some(e) if e.is_dir() => Ok(()),
                Some(_) => Err(FilesError::new(
                    ErrorKind::AlreadyExists,
                    "a file with that name exists",
                )),
                None => backend.make_dir(&app.bundle, &rel).await,
            }
        }
        Ok(_) => Err(root_denied()),
        Err(e)
            if e.kind == ErrorKind::NotFound
                && clean.trim_start_matches('/').split('/').count() == 1 =>
        {
            Err(root_denied())
        }
        Err(e) => Err(e),
    }
}

/// Deletes a file or folder inside an app's Documents folder. Never deletes
/// the virtual app list or an app's Documents root.
pub async fn delete_at<B: FilesBackend + ?Sized>(
    backend: &B,
    path: &str,
) -> Result<(), FilesError> {
    let clean = clean_virtual_path(path)?;
    let apps = backend.apps().await?;
    let catalog = AppCatalog::new(&apps);
    let (app, rel) = match catalog.resolve(&clean)? {
        Location::App { app, rel } if !rel.is_empty() => (app, rel),
        _ => return Err(root_denied()),
    };
    match backend.stat(&app.bundle, &rel).await? {
        Some(e) => backend.remove(&app.bundle, &rel, e.is_dir()).await,
        None => Err(FilesError::not_found(format!(
            "{} does not exist",
            virtual_path(&app.segment, &rel)
        ))),
    }
}

/// Apps whose Documents folder is shared: (bundle id, name), sorted by name.
pub async fn sharing_apps(udid: &str) -> Result<Vec<(String, String)>, String> {
    let backend = AfcBackend::new(udid);
    backend.apps().await.map_err(|e| e.to_string())
}

/// Lists a virtual path (`/`, `/AppName`, `/AppName/sub`) on the device.
pub async fn list(udid: &str, path: &str, hidden: bool) -> Result<Vec<Entry>, FilesError> {
    let backend = AfcBackend::new(udid);
    list_entries(&backend, path, hidden).await
}

/// Copies one remote file from the device into `local_dir` under a free name.
pub async fn pull(
    udid: &str,
    remote: &str,
    local_dir: &Path,
    progress: &mut dyn FnMut(u64),
    cancel: &AtomicBool,
) -> Result<PathBuf, TransferError> {
    let backend = AfcBackend::new(udid);
    pull_file_to(&backend, remote, local_dir, progress, cancel).await
}

/// Uploads local files/folders into a virtual destination on the device.
pub async fn push_items(
    udid: &str,
    items: &[PathBuf],
    remote_dir: &str,
    progress: &mut dyn FnMut(&UploadProgress),
    cancel: &AtomicBool,
) -> UploadSummary {
    let backend = AfcBackend::new(udid);
    push_items_to(&backend, items, remote_dir, progress, cancel).await
}

/// Uploads local files/folders into the Documents root of a chosen app.
pub async fn push_items_to_app(
    udid: &str,
    bundle: &str,
    app_label: &str,
    items: &[PathBuf],
    progress: &mut dyn FnMut(&UploadProgress),
    cancel: &AtomicBool,
) -> UploadSummary {
    let backend = AfcBackend::new(udid);
    push_items_to_bundle(&backend, bundle, app_label, items, progress, cancel).await
}

/// Creates one folder inside an app's Documents folder.
pub async fn make_dir(udid: &str, path: &str) -> Result<(), FilesError> {
    let backend = AfcBackend::new(udid);
    make_dir_at(&backend, path).await
}

/// Deletes a file or folder inside an app's Documents folder.
pub async fn delete(udid: &str, path: &str) -> Result<(), FilesError> {
    let backend = AfcBackend::new(udid);
    delete_at(&backend, path).await
}

/// Backwards-compatible single-file sender: streams `local` into the app's
/// Documents folder. Returns the name used (numbered when taken).
pub async fn send(
    udid: &str,
    bundle: &str,
    local: &Path,
    mut progress: impl FnMut(u64, u64),
) -> Result<String, String> {
    let cancel = AtomicBool::new(false);
    let mut up = |p: &UploadProgress| progress(p.bytes_done, p.bytes_total);
    let s = push_items_to_app(
        udid,
        bundle,
        bundle,
        std::slice::from_ref(&local.to_path_buf()),
        &mut up,
        &cancel,
    )
    .await;
    if let Some(fatal) = &s.fatal {
        return Err(fatal.clone());
    }
    if let Some(f) = s.failed.first() {
        return Err(f.error.clone());
    }
    if s.cancelled {
        return Err("cancelled".into());
    }
    if s.files == 0 {
        return Err("nothing was sent".into());
    }
    Ok(s.top
        .first()
        .and_then(|p| p.rsplit('/').next())
        .or_else(|| local.file_name().and_then(|n| n.to_str()))
        .unwrap_or("file")
        .to_string())
}

/// True when an error string means "open an app folder first" (virtual root
/// write protection).
pub fn is_root_error_message(e: &str) -> bool {
    is_root_error(e)
}

#[cfg(test)]
mod tests {
    // No physical iPhone/iPad was available: these tests exercise the Files
    // state machine through a deterministic fake `FilesBackend`, not real
    // HouseArrest/AFC hardware transports.
    use super::*;

    #[test]
    fn names() {
        assert_eq!(safe_name("a/b:c.txt").as_deref(), Some("a_b_c.txt"));
        assert_eq!(safe_name(" x. ").as_deref(), Some("x"));
        assert_eq!(safe_name("..."), None);
        assert_eq!(safe_name("_._"), None);
        let long = format!("{}.mp4", "é".repeat(150));
        let s = safe_name(&long).unwrap();
        assert!(s.len() <= 200 && s.ends_with(".mp4"), "{s}");
        assert_eq!(numbered("a.txt", 2), "a (2).txt");
        assert_eq!(numbered(".bashrc", 1), ".bashrc (1)");
    }

    #[test]
    fn app_catalog_sanitizes_and_dedupes_segments() {
        let catalog = AppCatalog::new(&[
            ("com.b.app".into(), "My/App".into()),
            ("com.a.app".into(), "My_App".into()),
            ("com.c.app".into(), "..".into()),
            ("com.d.app".into(), "VLC".into()),
        ]);
        let names: Vec<&str> = catalog
            .entries()
            .iter()
            .map(|a| a.segment.as_str())
            .collect();
        assert_eq!(names, ["com.c.app", "My_App", "My_App (2)", "VLC"]);
        let root = catalog.root_entries();
        assert!(root.iter().all(|e| e.is_dir()));
        assert_eq!(root[1].name, "My_App");
        // Resolution maps the visible segment back to the bundle id. Sorting
        // is by display name, so "My/App" (which sanitizes to "My_App") gets
        // the base segment and the literal "My_App" gets " (2)".
        match catalog.resolve("/My_App/sub/x.txt").unwrap() {
            Location::App { app, rel } => {
                assert_eq!(app.bundle, "com.b.app");
                assert_eq!(rel, "sub/x.txt");
            }
            l => panic!("{l:?}"),
        }
        match catalog.resolve("/My_App (2)").unwrap() {
            Location::App { app, rel } => {
                assert_eq!(app.bundle, "com.a.app");
                assert_eq!(rel, "");
            }
            l => panic!("{l:?}"),
        }
        assert!(matches!(catalog.resolve("/").unwrap(), Location::Root));
        assert_eq!(
            catalog.resolve("/Missing").unwrap_err().kind,
            ErrorKind::NotFound
        );
    }

    #[test]
    fn private_paths_are_rejected_with_guidance() {
        for p in [
            "/VLC/../Library",
            "/VLC/./x",
            "/VLC//x",
            "relative/path",
            "/VLC/a\0b",
        ] {
            assert!(is_restricted_path(p), "{p}");
            let e = clean_virtual_path(p).unwrap_err();
            assert_eq!(e.kind, ErrorKind::Denied);
            assert!(is_denied_error(&e.to_string()), "{e}");
            assert!(e.to_string().contains("Documents"), "{e}");
        }
        assert!(!is_restricted_path("/VLC/My Documents/a.txt"));
        assert!(!is_restricted_path("/VLC/Library/notes.txt"));
    }

    #[test]
    fn error_classification_and_display() {
        let e = FilesError::denied("outside the app's Documents folder");
        assert!(is_denied_error(&e.to_string()));
        assert!(is_fatal(&e));
        let e = FilesError::new(ErrorKind::NotSharing, "house_arrest failed");
        assert!(is_not_sharing_error(&e.to_string()));
        assert!(is_fatal(&e));
        let e = FilesError::new(ErrorKind::NotConnected, "DeviceNotFound");
        assert!(is_not_connected_error(&e.to_string()));
        assert!(is_fatal(&e));
        let e = FilesError::new(ErrorKind::Other, "disk full");
        assert!(!is_fatal(&e));
        assert!(!is_denied_error(&e.to_string()));
        assert!(is_root_error_message(&root_denied().to_string()));
        let private = "only an app's Documents folder can be accessed; other app containers stay private to iOS";
        assert!(is_private_container_error(private));
        assert!(is_denied_error(private));
        assert!(!is_private_container_error("Permission denied"));
    }

    #[test]
    fn parses_afc_file_info() {
        let mut kvs = HashMap::new();
        kvs.insert("st_ifmt".into(), "S_IFDIR".into());
        kvs.insert("st_size".into(), "4096".into());
        kvs.insert("st_mtime".into(), "1700000000123456789".into());
        let e = entry_from_kvs("Photos", &kvs);
        assert!(e.is_dir());
        assert_eq!(e.mtime, 1_700_000_000);
        kvs.insert("st_ifmt".into(), "S_IFREG".into());
        kvs.insert("st_size".into(), "12".into());
        let e = entry_from_kvs("a.jpg", &kvs);
        assert!(!e.is_dir());
        assert_eq!(e.size, 12);
        let mut link = HashMap::new();
        link.insert("st_ifmt".into(), "S_IFLNK".into());
        assert!(entry_from_kvs("l", &link).is_link());
        assert_eq!(parse_mtime(Some(&"1700000000".into())), 1_700_000_000);
    }

    // ---- deterministic fake backend for the full upload state machine ----

    const DIR_MODE: u32 = 0o040755;
    const FILE_MODE: u32 = 0o100660;
    const FAKE_CHUNK: usize = 64 * 1024;

    struct FakeState {
        apps: Vec<(String, String)>,
        /// bundle -> relative path -> node
        trees: HashMap<String, std::collections::BTreeMap<String, FakeNode>>,
        puts: Vec<(String, Vec<u8>)>,
        gets: Vec<String>,
        mkdirs: Vec<String>,
        removed: Vec<(String, bool)>,
        deny: Vec<String>,
        fail_puts: HashMap<String, FilesError>,
        fail_apps: Option<FilesError>,
        fail_stat: HashMap<String, FilesError>,
    }

    #[derive(Clone, Debug)]
    enum FakeNode {
        Dir,
        File(Vec<u8>),
    }

    struct FakeBackend {
        state: std::sync::Mutex<FakeState>,
    }

    impl FakeBackend {
        fn new(apps: &[(&str, &str)]) -> Self {
            let mut state = FakeState {
                apps: apps
                    .iter()
                    .map(|(b, n)| ((*b).to_string(), (*n).to_string()))
                    .collect(),
                trees: HashMap::new(),
                puts: Vec::new(),
                gets: Vec::new(),
                mkdirs: Vec::new(),
                removed: Vec::new(),
                deny: Vec::new(),
                fail_puts: HashMap::new(),
                fail_apps: None,
                fail_stat: HashMap::new(),
            };
            for (b, _) in &state.apps {
                state.trees.insert(b.clone(), Default::default());
            }
            Self {
                state: std::sync::Mutex::new(state),
            }
        }

        fn add_dir(&self, bundle: &str, path: &str) {
            let mut st = self.state.lock().unwrap();
            let tree = st.trees.entry(bundle.to_string()).or_default();
            let mut cur = String::new();
            for seg in path.split('/').filter(|s| !s.is_empty()) {
                cur = join_rel(&cur, seg);
                tree.insert(cur.clone(), FakeNode::Dir);
            }
        }

        fn add_file(&self, bundle: &str, path: &str, data: &[u8]) {
            let mut st = self.state.lock().unwrap();
            let tree = st.trees.entry(bundle.to_string()).or_default();
            let mut cur = String::new();
            let mut segs: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
            let last = segs.pop().unwrap_or(path);
            for seg in segs {
                cur = join_rel(&cur, seg);
                tree.insert(cur.clone(), FakeNode::Dir);
            }
            tree.insert(join_rel(&cur, last), FakeNode::File(data.to_vec()));
        }

        fn get(&self, bundle: &str, path: &str) -> Option<FakeNode> {
            self.state
                .lock()
                .unwrap()
                .trees
                .get(bundle)
                .and_then(|t| t.get(path))
                .cloned()
        }

        fn denied(&self, rel: &str) -> bool {
            let st = self.state.lock().unwrap();
            st.deny
                .iter()
                .any(|p| rel == p || rel.starts_with(&format!("{p}/")))
        }

        fn puts(&self) -> Vec<(String, Vec<u8>)> {
            self.state.lock().unwrap().puts.clone()
        }
        fn removed(&self) -> Vec<(String, bool)> {
            self.state.lock().unwrap().removed.clone()
        }
        fn mkdirs(&self) -> Vec<String> {
            self.state.lock().unwrap().mkdirs.clone()
        }
    }

    impl FilesBackend for FakeBackend {
        fn apps<'a>(&'a self) -> BoxFuture<'a, Result<Vec<(String, String)>, FilesError>> {
            Box::pin(async move {
                let st = self.state.lock().unwrap();
                if let Some(e) = &st.fail_apps {
                    return Err(e.clone());
                }
                Ok(st.apps.clone())
            })
        }

        fn list<'a>(
            &'a self,
            bundle: &'a str,
            rel: &'a str,
        ) -> BoxFuture<'a, Result<Vec<Entry>, FilesError>> {
            Box::pin(async move {
                if self.denied(rel) {
                    return Err(FilesError::denied("fake deny"));
                }
                let st = self.state.lock().unwrap();
                let tree = st
                    .trees
                    .get(bundle)
                    .ok_or_else(|| FilesError::new(ErrorKind::NotSharing, "no app"))?;
                let prefix = if rel.is_empty() {
                    String::new()
                } else {
                    format!("{rel}/")
                };
                let mut out = Vec::new();
                for (path, node) in tree {
                    let Some(rest) = path.strip_prefix(&prefix) else {
                        continue;
                    };
                    if rest.is_empty() || rest.contains('/') {
                        continue;
                    }
                    if let Some(name) = path.rsplit('/').next() {
                        let (mode, size) = match node {
                            FakeNode::Dir => (DIR_MODE, 0),
                            FakeNode::File(d) => (FILE_MODE, d.len() as u64),
                        };
                        out.push(Entry {
                            name: name.to_string(),
                            mode,
                            size,
                            mtime: 0,
                        });
                    }
                }
                Ok(out)
            })
        }

        fn stat<'a>(
            &'a self,
            bundle: &'a str,
            rel: &'a str,
        ) -> BoxFuture<'a, Result<Option<Entry>, FilesError>> {
            Box::pin(async move {
                if let Some(e) = self.state.lock().unwrap().fail_stat.get(rel).cloned() {
                    return Err(e);
                }
                if self.denied(rel) {
                    return Err(FilesError::denied("fake deny"));
                }
                let st = self.state.lock().unwrap();
                let tree = st
                    .trees
                    .get(bundle)
                    .ok_or_else(|| FilesError::new(ErrorKind::NotSharing, "no app"))?;
                if rel.is_empty() {
                    return Ok(Some(Entry {
                        name: String::new(),
                        mode: DIR_MODE,
                        size: 0,
                        mtime: 0,
                    }));
                }
                Ok(tree.get(rel).map(|n| {
                    let (mode, size) = match n {
                        FakeNode::Dir => (DIR_MODE, 0),
                        FakeNode::File(d) => (FILE_MODE, d.len() as u64),
                    };
                    Entry {
                        name: rel.rsplit('/').next().unwrap_or("").to_string(),
                        mode,
                        size,
                        mtime: 0,
                    }
                }))
            })
        }

        fn make_dir<'a>(
            &'a self,
            bundle: &'a str,
            rel: &'a str,
        ) -> BoxFuture<'a, Result<(), FilesError>> {
            Box::pin(async move {
                if rel.is_empty() {
                    return Ok(());
                }
                if self.denied(rel) {
                    return Err(FilesError::denied("fake deny"));
                }
                let mut st = self.state.lock().unwrap();
                let tree = st
                    .trees
                    .get_mut(bundle)
                    .ok_or_else(|| FilesError::new(ErrorKind::NotSharing, "no app"))?;
                let mut cur = String::new();
                for seg in rel.split('/') {
                    cur = join_rel(&cur, seg);
                    match tree.get(&cur) {
                        Some(FakeNode::Dir) => {}
                        Some(FakeNode::File(_)) => {
                            return Err(FilesError::new(
                                ErrorKind::AlreadyExists,
                                "file in the way",
                            ))
                        }
                        None => {
                            tree.insert(cur.clone(), FakeNode::Dir);
                        }
                    }
                }
                st.mkdirs.push(format!("{bundle}:{rel}"));
                Ok(())
            })
        }

        fn put<'a>(
            &'a self,
            bundle: &'a str,
            rel: &'a str,
            local: &'a Path,
            progress: &'a mut dyn FnMut(u64),
            cancel: &'a AtomicBool,
        ) -> BoxFuture<'a, Result<u64, PutError>> {
            Box::pin(async move {
                if cancel.load(Ordering::Relaxed) {
                    return Err(PutError::Cancelled);
                }
                if self.denied(rel) {
                    return Err(PutError::Remote(FilesError::denied("fake deny")));
                }
                if let Some(e) = self.state.lock().unwrap().fail_puts.get(rel).cloned() {
                    return Err(PutError::Remote(e));
                }
                let data = std::fs::read(local).map_err(|e| PutError::Local(e.to_string()))?;
                let mut sent = 0usize;
                for chunk in data.chunks(FAKE_CHUNK) {
                    if cancel.load(Ordering::Relaxed) {
                        return Err(PutError::Cancelled);
                    }
                    sent += chunk.len();
                    progress(sent as u64);
                }
                let mut st = self.state.lock().unwrap();
                let tree = st.trees.get_mut(bundle).ok_or_else(|| {
                    PutError::Remote(FilesError::new(ErrorKind::NotSharing, "no app"))
                })?;
                if !tree.contains_key(rel)
                    && !tree.keys().any(|k| k.starts_with(&format!("{rel}/")))
                {
                    // Parent must exist as a folder.
                    let parent = rel.rsplit_once('/').map(|(p, _)| p).unwrap_or("");
                    if !parent.is_empty() && !matches!(tree.get(parent), Some(FakeNode::Dir)) {
                        return Err(PutError::Remote(FilesError::not_found("missing parent")));
                    }
                    tree.insert(rel.to_string(), FakeNode::File(data.clone()));
                    st.puts.push((rel.to_string(), data));
                } else {
                    return Err(PutError::Remote(FilesError::new(
                        ErrorKind::AlreadyExists,
                        "destination exists",
                    )));
                }
                Ok(sent as u64)
            })
        }

        fn get_to<'a>(
            &'a self,
            bundle: &'a str,
            rel: &'a str,
            dest: &'a Path,
            progress: &'a mut dyn FnMut(u64),
            cancel: &'a AtomicBool,
        ) -> BoxFuture<'a, Result<u64, TransferError>> {
            Box::pin(async move {
                if cancel.load(Ordering::Relaxed) {
                    return Err(TransferError::Cancelled);
                }
                let data = match self.get(bundle, rel) {
                    Some(FakeNode::File(d)) => d,
                    Some(FakeNode::Dir) => return Err(TransferError::Failed("is a folder".into())),
                    None => return Err(TransferError::Failed("not found".into())),
                };
                let mut f = std::fs::File::create(dest)
                    .map_err(|e| TransferError::Failed(e.to_string()))?;
                use std::io::Write;
                let mut done = 0u64;
                for chunk in data.chunks(FAKE_CHUNK) {
                    if cancel.load(Ordering::Relaxed) {
                        return Err(TransferError::Cancelled);
                    }
                    f.write_all(chunk)
                        .map_err(|e| TransferError::Failed(e.to_string()))?;
                    done += chunk.len() as u64;
                    progress(done);
                }
                let mut st = self.state.lock().unwrap();
                st.gets.push(rel.to_string());
                Ok(done)
            })
        }

        fn remove<'a>(
            &'a self,
            bundle: &'a str,
            rel: &'a str,
            dir: bool,
        ) -> BoxFuture<'a, Result<(), FilesError>> {
            Box::pin(async move {
                let mut st = self.state.lock().unwrap();
                let tree = st
                    .trees
                    .get_mut(bundle)
                    .ok_or_else(|| FilesError::new(ErrorKind::NotSharing, "no app"))?;
                if dir {
                    let prefix = format!("{rel}/");
                    tree.retain(|k, _| k != rel && !k.starts_with(&prefix));
                } else {
                    tree.remove(rel);
                }
                st.removed.push((rel.to_string(), dir));
                Ok(())
            })
        }
    }

    fn tmp_tree(tag: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("lemrinux-ios-push-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[tokio::test]
    async fn lists_apps_at_root_and_files_inside_an_app() {
        let fake = FakeBackend::new(&[
            ("com.b.app", "My/App"),
            ("com.a.app", "My_App"),
            ("com.c.vlc", "VLC"),
        ]);
        fake.add_dir("com.c.vlc", "Photos");
        fake.add_file("com.c.vlc", "Photos/a.jpg", b"hi");
        fake.add_file("com.c.vlc", ".secret", b"x");
        let root = list_entries(&fake, "/", false).await.unwrap();
        let names: Vec<&str> = root.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, ["My_App", "My_App (2)", "VLC"]);
        assert!(root.iter().all(|e| e.is_dir()));
        let app = list_entries(&fake, "/VLC", false).await.unwrap();
        assert_eq!(app.len(), 1, "hidden file hidden by default: {app:?}");
        assert_eq!(app[0].name, "Photos");
        assert!(app[0].is_dir());
        let nested = list_entries(&fake, "/VLC/Photos/", true).await.unwrap();
        assert_eq!(nested[0].name, "a.jpg");
        let all = list_entries(&fake, "/VLC", true).await.unwrap();
        assert!(all.iter().any(|e| e.name == ".secret"));
        // Duplicate segment resolves to the right bundle.
        let dup = list_entries(&fake, "/My_App (2)", true).await.unwrap();
        assert!(dup.is_empty());
    }

    #[tokio::test]
    async fn push_uploads_a_folder_tree_and_merges_existing_folders() {
        let tmp = tmp_tree("tree");
        let src = tmp.join("Photos");
        std::fs::create_dir_all(src.join("sub").join("empty")).unwrap();
        std::fs::write(src.join(".hidden"), b"hi").unwrap();
        std::fs::write(src.join("a.jpg"), b"hello").unwrap();
        std::fs::write(src.join("sub").join("b.txt"), b"abc").unwrap();
        let fake = FakeBackend::new(&[("com.c.vlc", "VLC")]);
        fake.add_dir("com.c.vlc", "Photos");
        fake.add_file("com.c.vlc", "Photos/a.jpg", b"old");
        let mut seen: Vec<UploadProgress> = Vec::new();
        let cancel = AtomicBool::new(false);
        let s = push_items_to(
            &fake,
            &[src],
            "/VLC",
            &mut |p| seen.push(p.clone()),
            &cancel,
        )
        .await;
        assert!(s.ok(), "{s:?}");
        assert_eq!((s.files, s.dirs, s.bytes, s.skipped), (3, 2, 10, 0));
        assert!(s.failed.is_empty());
        assert_eq!(s.top, ["/VLC/Photos"]);
        assert!(matches!(
            fake.get("com.c.vlc", "Photos/sub/empty"),
            Some(FakeNode::Dir)
        ));
        assert!(matches!(
            fake.get("com.c.vlc", "Photos/a.jpg"),
            Some(FakeNode::File(ref d)) if d == b"old"
        ));
        assert!(matches!(
            fake.get("com.c.vlc", "Photos/.hidden"),
            Some(FakeNode::File(ref d)) if d == b"hi"
        ));
        let sent: Vec<(String, Vec<u8>)> = fake.puts();
        let paths: Vec<&str> = sent.iter().map(|(p, _)| p.as_str()).collect();
        assert_eq!(
            paths,
            ["Photos/.hidden", "Photos/a (1).jpg", "Photos/sub/b.txt",]
        );
        assert_eq!(
            (seen[0].bytes_total, seen[0].files_total, seen[0].dirs_total),
            (10, 3, 3)
        );
        let last = seen.last().unwrap();
        assert_eq!(
            (last.bytes_done, last.files_done, last.dirs_done),
            (10, 3, 3)
        );
        assert_eq!(last.fraction(), Some(1.0));
        assert_eq!(last.current, "");
        assert!(seen
            .iter()
            .any(|p| p.current == "Photos/sub/b.txt" && p.bytes_done == 10));
        std::fs::remove_dir_all(&tmp).unwrap();
    }

    #[tokio::test]
    async fn push_renames_folders_that_collide_with_files() {
        let tmp = tmp_tree("collide");
        let stuff = tmp.join("Stuff");
        std::fs::create_dir_all(&stuff).unwrap();
        std::fs::write(stuff.join("x.txt"), b"1").unwrap();
        let other = tmp.join("Other");
        std::fs::create_dir_all(other.join("docs")).unwrap();
        std::fs::write(other.join("docs").join("note.txt"), b"2").unwrap();
        let fake = FakeBackend::new(&[("com.c.app", "App")]);
        fake.add_file("com.c.app", "Stuff", b"keep");
        fake.add_dir("com.c.app", "Other");
        fake.add_file("com.c.app", "Other/docs", b"keep");
        let s = push_items_to(
            &fake,
            &[stuff, other],
            "/App",
            &mut |_| {},
            &AtomicBool::new(false),
        )
        .await;
        assert!(s.ok(), "{s:?}");
        assert_eq!((s.files, s.dirs), (2, 2));
        assert!(matches!(
            fake.get("com.c.app", "Stuff"),
            Some(FakeNode::File(ref d)) if d == b"keep"
        ));
        assert!(matches!(
            fake.get("com.c.app", "Stuff (1)"),
            Some(FakeNode::Dir)
        ));
        assert!(matches!(
            fake.get("com.c.app", "Other/docs"),
            Some(FakeNode::File(ref d)) if d == b"keep"
        ));
        assert!(matches!(
            fake.get("com.c.app", "Other/docs (1)"),
            Some(FakeNode::Dir)
        ));
        let paths: Vec<String> = fake.puts().into_iter().map(|(p, _)| p).collect();
        assert_eq!(paths, ["Stuff (1)/x.txt", "Other/docs (1)/note.txt"]);
        assert_eq!(s.top, ["/App/Stuff (1)", "/App/Other"]);
        std::fs::remove_dir_all(&tmp).unwrap();
    }

    #[tokio::test]
    async fn push_never_overwrites_within_one_batch() {
        let tmp = tmp_tree("same-name");
        std::fs::create_dir_all(tmp.join("a")).unwrap();
        std::fs::create_dir_all(tmp.join("b")).unwrap();
        let one = tmp.join("a").join("note.txt");
        let two = tmp.join("b").join("note.txt");
        std::fs::write(&one, b"one").unwrap();
        std::fs::write(&two, b"two").unwrap();
        let fake = FakeBackend::new(&[("com.c.app", "App")]);
        let s = push_items_to(
            &fake,
            &[one, two],
            "/App",
            &mut |_| {},
            &AtomicBool::new(false),
        )
        .await;
        assert!(s.ok(), "{s:?}");
        let paths: Vec<String> = fake.puts().into_iter().map(|(p, _)| p).collect();
        assert_eq!(paths, ["note.txt", "note (1).txt"]);
        assert_eq!(s.top.len(), 2);
        assert_eq!(s.top, ["/App/note.txt", "/App/note (1).txt"]);
        std::fs::remove_dir_all(&tmp).unwrap();
    }

    #[tokio::test]
    async fn push_stops_when_destination_is_not_writable() {
        let tmp = tmp_tree("denied");
        let src = tmp.join("Batch");
        std::fs::create_dir_all(&src).unwrap();
        for n in ["a.bin", "b.bin", "c.bin"] {
            std::fs::write(src.join(n), vec![1u8; 70_000]).unwrap();
        }
        let fake = FakeBackend::new(&[("com.c.app", "App")]);
        fake.state.lock().unwrap().deny.push("AndroidData".into());
        let mut seen = Vec::new();
        let s = push_items_to(
            &fake,
            &[src],
            "/App/AndroidData",
            &mut |p| seen.push(p.clone()),
            &AtomicBool::new(false),
        )
        .await;
        assert_eq!((s.files, s.dirs), (0, 0));
        assert!(s.top.is_empty());
        let fatal = s.fatal.as_deref().expect("fatal");
        assert!(
            fatal.to_lowercase().contains("permission denied"),
            "{fatal}"
        );
        assert_eq!(s.failed.len(), 1);
        assert!(fake.puts().is_empty());
        assert!(!seen.is_empty());
        assert_eq!(seen[0].files_total, 3);
        std::fs::remove_dir_all(&tmp).unwrap();
    }

    #[tokio::test]
    async fn push_refuses_the_app_list_root() {
        let tmp = tmp_tree("root");
        let file = tmp.join("a.txt");
        std::fs::write(&file, b"x").unwrap();
        let fake = FakeBackend::new(&[("com.c.app", "App")]);
        let s = push_items_to(&fake, &[file], "/", &mut |_| {}, &AtomicBool::new(false)).await;
        assert!(s.fatal.as_deref().unwrap().contains("app list"));
        assert!(fake.puts().is_empty());
        assert!(is_root_error_message(s.fatal.as_deref().unwrap()));
        // A non-existent top-level folder cannot be created either.
        let tmp_file = tmp.join("x.txt");
        std::fs::write(&tmp_file, b"x").unwrap();
        let s = push_items_to(
            &fake,
            &[tmp_file],
            "/NewFolder",
            &mut |_| {},
            &AtomicBool::new(false),
        )
        .await;
        assert!(s.fatal.as_deref().unwrap().contains("app list"), "{s:?}");
        std::fs::remove_dir_all(&tmp).unwrap();
    }

    #[tokio::test]
    async fn push_records_a_failed_file_and_goes_on() {
        let tmp = tmp_tree("one-fails");
        let src = tmp.join("Batch");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(src.join("a.bin"), b"aaa").unwrap();
        std::fs::write(src.join("b.bin"), b"bbbb").unwrap();
        std::fs::write(src.join("c.bin"), b"ccccc").unwrap();
        let fake = FakeBackend::new(&[("com.c.app", "App")]);
        fake.state.lock().unwrap().fail_puts.insert(
            "Batch/b.bin".into(),
            FilesError::new(ErrorKind::Other, "I/O error"),
        );
        let mut seen = Vec::new();
        let s = push_items_to(
            &fake,
            &[src],
            "/App",
            &mut |p| seen.push(p.clone()),
            &AtomicBool::new(false),
        )
        .await;
        assert!(s.fatal.is_none());
        assert!(!s.cancelled);
        assert_eq!((s.files, s.bytes), (2, 8));
        assert_eq!(s.failed.len(), 1);
        assert_eq!(s.failed[0].name, "Batch/b.bin");
        assert!(s.failed[0].error.contains("I/O error"), "{:?}", s.failed);
        let paths: Vec<String> = fake.puts().into_iter().map(|(p, _)| p).collect();
        assert_eq!(paths, ["Batch/a.bin", "Batch/c.bin"]);
        assert!(fake.removed().iter().any(|(p, _)| p == "Batch/b.bin"));
        let last = seen.last().unwrap();
        assert_eq!((last.files_done, last.files_total), (2, 3));
        assert_eq!(s.bytes, 8);
        std::fs::remove_dir_all(&tmp).unwrap();
    }

    #[tokio::test]
    async fn push_cancels_between_chunks_and_removes_partial_file() {
        let tmp = tmp_tree("cancel");
        let src = tmp.join("big.bin");
        std::fs::write(&src, vec![7u8; 200_000]).unwrap();
        let fake = FakeBackend::new(&[("com.c.app", "App")]);
        let cancel = AtomicBool::new(false);
        let s = push_items_to(
            &fake,
            &[src],
            "/App",
            &mut |p| {
                if p.bytes_done >= FAKE_CHUNK as u64 {
                    cancel.store(true, Ordering::Relaxed);
                }
            },
            &cancel,
        )
        .await;
        assert!(s.cancelled, "{s:?}");
        assert!(s.fatal.is_none());
        assert_eq!((s.files, s.bytes), (0, 0));
        assert!(s.failed.is_empty());
        assert!(fake.puts().is_empty());
        assert!(fake
            .removed()
            .iter()
            .any(|(p, dir)| p == "big.bin" && !*dir));
        std::fs::remove_dir_all(&tmp).unwrap();
    }

    #[tokio::test]
    async fn push_handles_empty_folders_and_zero_byte_files() {
        let tmp = tmp_tree("empty");
        let src = tmp.join("Empty");
        std::fs::create_dir_all(src.join("Sub")).unwrap();
        std::fs::write(src.join("zero.txt"), b"").unwrap();
        let fake = FakeBackend::new(&[("com.c.app", "App")]);
        let mut seen = Vec::new();
        let s = push_items_to(
            &fake,
            &[src],
            "/App",
            &mut |p| seen.push(p.clone()),
            &AtomicBool::new(false),
        )
        .await;
        assert!(s.ok(), "{s:?}");
        assert_eq!((s.files, s.dirs, s.bytes), (1, 2, 0));
        assert!(matches!(
            fake.get("com.c.app", "Empty/Sub"),
            Some(FakeNode::Dir)
        ));
        assert_eq!(fake.puts(), [("Empty/zero.txt".to_string(), Vec::new())]);
        let first = &seen[0];
        assert_eq!(
            (first.bytes_total, first.files_total, first.dirs_total),
            (0, 1, 2)
        );
        assert_eq!(first.fraction(), Some(0.0));
        assert_eq!(seen.last().unwrap().fraction(), Some(1.0));
        std::fs::remove_dir_all(&tmp).unwrap();
    }

    #[tokio::test]
    async fn push_reports_a_missing_local_item() {
        let tmp = tmp_tree("missing");
        let ghost = tmp.join("ghost.txt");
        let fake = FakeBackend::new(&[("com.c.app", "App")]);
        let s = push_items_to(
            &fake,
            &[ghost],
            "/App",
            &mut |_| {},
            &AtomicBool::new(false),
        )
        .await;
        assert!(s.fatal.is_none());
        assert_eq!((s.files, s.dirs), (0, 0));
        assert!(s.top.is_empty());
        assert_eq!(s.failed.len(), 1);
        assert_eq!(s.failed[0].name, "ghost.txt");
        assert!(fake.puts().is_empty());
        std::fs::remove_dir_all(&tmp).unwrap();
    }

    #[tokio::test]
    async fn push_stops_creating_folders_when_cancelled() {
        let tmp = tmp_tree("cancel-dirs");
        let src = tmp.join("Tree");
        for n in ["a", "b", "c", "d"] {
            std::fs::create_dir_all(src.join(n)).unwrap();
        }
        let fake = FakeBackend::new(&[("com.c.app", "App")]);
        let cancel = AtomicBool::new(false);
        let s = push_items_to(
            &fake,
            &[src],
            "/App",
            &mut |p| {
                if p.dirs_done >= 1 {
                    cancel.store(true, Ordering::Relaxed);
                }
            },
            &cancel,
        )
        .await;
        assert!(s.cancelled, "{s:?}");
        assert!(s.fatal.is_none());
        assert!(s.failed.is_empty());
        assert_eq!(fake.mkdirs(), ["com.c.app:Tree"]);
        assert!(fake.puts().is_empty());
        assert_eq!(s.top, ["/App/Tree"]);
        std::fs::remove_dir_all(&tmp).unwrap();
    }

    #[tokio::test]
    async fn push_surfaces_a_disconnected_device_as_fatal() {
        let tmp = tmp_tree("offline");
        let file = tmp.join("a.txt");
        std::fs::write(&file, b"x").unwrap();
        let fake = FakeBackend::new(&[("com.c.app", "App")]);
        fake.state.lock().unwrap().fail_apps =
            Some(FilesError::new(ErrorKind::NotConnected, "DeviceNotFound"));
        let s = push_items_to(&fake, &[file], "/App", &mut |_| {}, &AtomicBool::new(false)).await;
        assert!(s.fatal.is_some());
        assert!(is_not_connected_error(s.fatal.as_deref().unwrap()));
        std::fs::remove_dir_all(&tmp).unwrap();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn push_skips_symlinks_and_counts_them() {
        use std::os::unix::fs::symlink;
        let tmp = tmp_tree("symlink");
        let src = tmp.join("Links");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(src.join("real.txt"), b"real").unwrap();
        std::fs::write(tmp.join("target.txt"), b"outside").unwrap();
        symlink(tmp.join("target.txt"), src.join("link.txt")).unwrap();
        let fake = FakeBackend::new(&[("com.c.app", "App")]);
        let s = push_items_to(&fake, &[src], "/App", &mut |_| {}, &AtomicBool::new(false)).await;
        assert!(s.ok(), "{s:?}");
        assert_eq!((s.files, s.dirs, s.skipped), (1, 1, 1));
        let paths: Vec<String> = fake.puts().into_iter().map(|(p, _)| p).collect();
        assert_eq!(paths, ["Links/real.txt"]);
        std::fs::remove_dir_all(&tmp).unwrap();
    }

    #[tokio::test]
    async fn pull_and_delete_work_inside_an_app_and_guard_the_root() {
        let fake = FakeBackend::new(&[("com.c.app", "App")]);
        fake.add_dir("com.c.app", "Docs");
        fake.add_file("com.c.app", "Docs/a.txt", b"hello");
        let tmp = tmp_tree("pull");
        let mut seen = Vec::new();
        let dest = pull_file_to(
            &fake,
            "/App/Docs/a.txt",
            &tmp,
            &mut |n| seen.push(n),
            &AtomicBool::new(false),
        )
        .await
        .unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), b"hello");
        assert_eq!(dest.file_name().and_then(|n| n.to_str()), Some("a.txt"));
        assert_eq!(seen, [5]);
        // A second copy uses a free name and never overwrites the first.
        let dest2 = pull_file_to(
            &fake,
            "/App/Docs/a.txt",
            &tmp,
            &mut |_| {},
            &AtomicBool::new(false),
        )
        .await
        .unwrap();
        assert_eq!(
            dest2.file_name().and_then(|n| n.to_str()),
            Some("a (1).txt")
        );
        assert_eq!(std::fs::read(&dest2).unwrap(), b"hello");
        assert_eq!(
            fake.state.lock().unwrap().gets,
            ["Docs/a.txt", "Docs/a.txt"]
        );
        // Delete a file and a folder.
        delete_at(&fake, "/App/Docs/a.txt").await.unwrap();
        assert!(matches!(
            fake.removed().first(),
            Some((p, false)) if p == "Docs/a.txt"
        ));
        delete_at(&fake, "/App/Docs").await.unwrap();
        assert!(matches!(fake.removed().last(), Some((p, true)) if p == "Docs"));
        // Root/app root and traversal are refused.
        for p in ["/", "/App", "/App/../Library", "/Other/a"] {
            assert!(delete_at(&fake, p).await.is_err(), "{p}");
        }
        assert!(make_dir_at(&fake, "/").await.is_err());
        assert!(make_dir_at(&fake, "/App").await.is_err());
        make_dir_at(&fake, "/App/New").await.unwrap();
        assert!(matches!(fake.get("com.c.app", "New"), Some(FakeNode::Dir)));
        std::fs::remove_dir_all(&tmp).unwrap();
    }

    #[tokio::test]
    async fn pull_cancel_leaves_no_partial_file() {
        let fake = FakeBackend::new(&[("com.c.app", "App")]);
        let data = vec![3u8; 200_000];
        fake.add_file("com.c.app", "big.bin", &data);
        let tmp = tmp_tree("pull-cancel");
        let cancel = AtomicBool::new(false);
        let r = pull_file_to(
            &fake,
            "/App/big.bin",
            &tmp,
            &mut |n| {
                if n >= FAKE_CHUNK as u64 {
                    cancel.store(true, Ordering::Relaxed);
                }
            },
            &cancel,
        )
        .await;
        assert!(matches!(r, Err(TransferError::Cancelled)));
        let left: Vec<_> = std::fs::read_dir(&tmp).unwrap().collect();
        assert!(left.is_empty(), "{left:?}");
        std::fs::remove_dir_all(&tmp).unwrap();
    }
}
