//! Linux update check and installation.
//!
//! Reads the GitHub releases feed (through `curl`, or a local file from
//! `LEMRINUX_UPDATE_FEED` for tests). A source checkout opens the release page;
//! an installed AppImage replaces itself atomically, a tarball install is
//! unpacked under `$XDG_DATA_HOME/Lemrinux-Next/updates`, and a Debian package
//! runs the fixed privileged helper through `pkexec` so APT installs the exact
//! signed package from the Lemrinux APT repository. Every GitHub download is
//! checked against the release's size and SHA-256 before it is used.

use std::io::{Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use sha2::{Digest, Sha256};
use lemrinux_core::update::{self, Asset, Channel, Offer, Release, Version};

/// Largest feed accepted (8 MiB).
const FEED_LIMIT: usize = 8 << 20;

/// How Lemrinux was started; decides whether an update can be installed in place.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// A `target/debug` or `target/release` build from a source checkout.
    Source,
    /// Started from an AppImage (`$APPIMAGE`).
    AppImage,
    /// A binary installed from a release tarball.
    Tarball,
    /// The official Debian package (`/usr/lib/lemrinux/Lemrinux`).
    Debian,
}

/// Privileged helper shipped by the Debian package; APT pins the exact
/// signed package version passed to it.
const APT_HELPER: &str = "/usr/lib/lemrinux/lemrinux-apt-update";
/// Installed application binary the Debian package exposes.
const DEBIAN_EXE: &str = "/usr/lib/lemrinux/Lemrinux";

pub fn kind() -> Kind {
    detect_kind(
        std::env::var_os("APPIMAGE").map(PathBuf::from),
        std::env::current_exe().ok().as_deref(),
    )
}

fn detect_kind(appimage: Option<PathBuf>, exe: Option<&Path>) -> Kind {
    if appimage.is_some_and(|p| p.is_file()) {
        return Kind::AppImage;
    }
    let source = exe.is_some_and(|p| {
        p.parent()
            .and_then(Path::file_name)
            .is_some_and(|d| d == "debug" || d == "release")
            && p.parent()
                .and_then(Path::parent)
                .and_then(Path::file_name)
                .is_some_and(|d| d == "target")
    });
    let debian = exe.is_some_and(|p| p == Path::new(DEBIAN_EXE));
    if source {
        Kind::Source
    } else if debian {
        Kind::Debian
    } else {
        Kind::Tarball
    }
}

pub fn visible_log_dir() -> PathBuf {
    lemrinux_core::log_dir()
}

pub fn current_version() -> Version {
    Version::parse(env!("CARGO_PKG_VERSION")).expect("Cargo version")
}

/// Reads the feed: an https URL through `curl`, anything else as a local file.
fn fetch_feed(src: &str) -> Result<Vec<u8>, String> {
    let bytes = if src.starts_with("https://") {
        let out = Command::new("curl")
            .arg("-fsSL")
            .arg("--max-time")
            .arg("30")
            .arg("--max-filesize")
            .arg(FEED_LIMIT.to_string())
            .arg("-H")
            .arg("Accept: application/vnd.github+json")
            .arg("-A")
            .arg(format!("Lemrinux-Updater/{}", current_version()))
            .arg("--")
            .arg(src)
            .output()
            .map_err(|e| format!("curl: {e}"))?;
        if !out.status.success() {
            let stderr = String::from_utf8_lossy(&out.stderr);
            let msg = stderr.trim();
            return Err(if msg.is_empty() {
                format!("curl: {}", out.status)
            } else {
                format!("curl: {msg}")
            });
        }
        out.stdout
    } else {
        std::fs::read(src).map_err(|e| format!("{src}: {e}"))?
    };
    if bytes.len() > FEED_LIMIT {
        return Err("feed too large".into());
    }
    Ok(bytes)
}

/// Parses one feed and picks what to offer a build at `current` on `channel`.
fn offer_from(bytes: &[u8], current: &Version, channel: Channel) -> Result<Offer, String> {
    if bytes.len() > FEED_LIMIT {
        return Err("feed too large".into());
    }
    let feed: serde_json::Value =
        serde_json::from_slice(bytes).map_err(|e| format!("feed: {e}"))?;
    Ok(update::pick(&feed, current, channel))
}

/// Asks GitHub what to offer this build on `channel`.
pub fn check(channel: Channel) -> Result<Offer, String> {
    let src = std::env::var("LEMRINUX_UPDATE_FEED").unwrap_or_else(|_| update::RELEASES_URL.to_string());
    let bytes = fetch_feed(&src)?;
    offer_from(&bytes, &current_version(), channel)
}

/// The release file to download for this install kind. Source checkouts open
/// the release page instead (they have no install layout to replace).
pub fn asset_for(kind: Kind, r: &Release) -> Option<&Asset> {
    match kind {
        Kind::Source => None,
        Kind::AppImage => r.appimage.as_ref().or_else(|| {
            r.linux
                .as_ref()
                .filter(|a| a.name.ends_with("-Linux.AppImage"))
        }),
        Kind::Tarball => r
            .linux
            .as_ref()
            .filter(|a| a.name.ends_with("-Linux.tar.gz")),
        Kind::Debian => r.debian.as_ref(),
    }
}

fn updates_dir() -> Result<PathBuf, String> {
    Ok(lemrinux_core::local_data_dir()
        .ok_or("no local data folder")?
        .join("updates"))
}

/// Where `download` writes the release file: the local data folder for
/// tarballs, or the AppImage's own folder so it can be renamed into place.
pub fn download_path(kind: Kind, asset: &Asset) -> Result<PathBuf, String> {
    if kind == Kind::AppImage {
        if let Some(appimage) = std::env::var_os("APPIMAGE").map(PathBuf::from) {
            let dir = appimage.parent().ok_or("AppImage path has no folder")?;
            return Ok(dir.join(format!(".{}.update", asset.name)));
        }
    }
    Ok(updates_dir()?.join(&asset.name))
}

fn sha256_file(path: &Path) -> Result<String, String> {
    let mut file = std::fs::File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut hash = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file
            .read(&mut buf)
            .map_err(|e| format!("{}: {e}", path.display()))?;
        if n == 0 {
            break;
        }
        hash.update(&buf[..n]);
    }
    Ok(hash
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect())
}

/// Downloads `asset` to `dest`, checking its exact size and SHA-256. A
/// failed or corrupt download leaves no file behind.
pub fn download(a: &Asset, dest: &Path, progress: &dyn Fn(u64, u64)) -> Result<(), String> {
    if !a.url.starts_with("https://") {
        return Err("downloads must use HTTPS".into());
    }
    if let Some(dir) = dest.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    let tmp = dest.with_extension(format!(
        "{}.{}.part",
        dest.extension().and_then(|e| e.to_str()).unwrap_or("download"),
        std::process::id()
    ));
    let r = (|| {
        let mut child = Command::new("curl")
            .args([
                "-fsSL",
                "--proto",
                "=https",
                "--tlsv1.2",
                "--retry",
                "3",
                "--connect-timeout",
                "15",
                "--max-time",
                "900",
                "--",
                &a.url,
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("curl: {e}"))?;
        let mut out = std::fs::File::create(&tmp).map_err(|e| format!("{}: {e}", tmp.display()))?;
        let mut stdout = child.stdout.take().ok_or("curl: no output")?;
        let mut buf = [0u8; 64 * 1024];
        let mut done = 0u64;
        progress(0, a.size);
        loop {
            let n = stdout
                .read(&mut buf)
                .map_err(|e| format!("curl: read: {e}"))?;
            if n == 0 {
                break;
            }
            done += n as u64;
            if done > a.size {
                return Err(format!(
                    "download larger than expected ({} > {} bytes)",
                    done, a.size
                ));
            }
            out.write_all(&buf[..n])
                .map_err(|e| format!("{}: {e}", tmp.display()))?;
            progress(done, a.size);
        }
        out.flush().map_err(|e| format!("{}: {e}", tmp.display()))?;
        drop(out);
        let out = child
            .wait_with_output()
            .map_err(|e| format!("curl: {e}"))?;
        if !out.status.success() {
            let stderr = String::from_utf8_lossy(&out.stderr);
            let msg = stderr.trim();
            return Err(if msg.is_empty() {
                format!("curl: {}", out.status)
            } else {
                format!("curl: {msg}")
            });
        }
        let size = tmp.metadata().map(|m| m.len()).unwrap_or(0);
        if size != a.size {
            return Err(format!(
                "size mismatch: got {size} bytes, expected {}",
                a.size
            ));
        }
        let got = sha256_file(&tmp)?;
        if got != a.sha256 {
            return Err(format!(
                "SHA-256 mismatch: got {got}, expected {}",
                a.sha256
            ));
        }
        std::fs::rename(&tmp, dest).map_err(|e| format!("{}: {e}", dest.display()))?;
        Ok(())
    })();
    if r.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    r
}

/// Replaces the running AppImage with the verified download.
fn install_appimage(downloaded: &Path, current: &Path) -> Result<(), String> {
    let name = current
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("Lemrinux.AppImage");
    let dir = current.parent().ok_or("AppImage path has no folder")?;
    let tmp = dir.join(format!(".{name}.{}.new", std::process::id()));
    std::fs::copy(downloaded, &tmp).map_err(|e| format!("{}: {e}", tmp.display()))?;
    std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755))
        .map_err(|e| format!("{}: {e}", tmp.display()))?;
    if let Err(e) = std::fs::rename(&tmp, current) {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("{}: {e}", current.display()));
    }
    Ok(())
}

/// Rejects archive members that would escape the extraction folder.
fn safe_tar_entry(name: &str) -> bool {
    !name.starts_with('/') && !name.split('/').any(|part| part == "..")
}

fn find_binary(dir: &Path, depth: usize) -> Option<PathBuf> {
    let entries = std::fs::read_dir(dir).ok()?;
    let mut dirs = Vec::new();
    for e in entries.flatten() {
        let p = e.path();
        let Ok(ft) = e.file_type() else { continue };
        if ft.is_file() && e.file_name() == "Lemrinux" {
            return Some(p);
        }
        if ft.is_dir() && depth > 0 {
            dirs.push(p);
        }
    }
    dirs.into_iter().find_map(|d| find_binary(&d, depth - 1))
}

/// Unpacks the release tarball and returns the `Lemrinux` binary in it.
fn extract_tarball(archive: &Path, into: &Path) -> Result<PathBuf, String> {
    let list = Command::new("tar")
        .arg("-tzf")
        .arg(archive)
        .output()
        .map_err(|e| format!("tar: {e}"))?;
    if !list.status.success() {
        return Err(format!(
            "tar: {}",
            String::from_utf8_lossy(&list.stderr).trim()
        ));
    }
    for name in String::from_utf8_lossy(&list.stdout).lines() {
        if !safe_tar_entry(name) {
            return Err(format!("unsafe archive entry: {name}"));
        }
    }
    let _ = std::fs::remove_dir_all(into);
    std::fs::create_dir_all(into).map_err(|e| format!("{}: {e}", into.display()))?;
    let st = Command::new("tar")
        .arg("-xzf")
        .arg(archive)
        .arg("-C")
        .arg(into)
        .status()
        .map_err(|e| format!("tar: {e}"))?;
    if !st.success() {
        return Err(format!("tar: {st}"));
    }
    let exe = find_binary(into, 3).ok_or("the archive does not contain Lemrinux")?;
    std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o755))
        .map_err(|e| format!("{}: {e}", exe.display()))?;
    Ok(exe)
}

/// Starts `exe` once this process (pid) has exited, detached from the
/// terminal and the dying process group.
fn spawn_after_exit(exe: &Path) -> Result<(), String> {
    let script = r#"pid=$1; shift; while kill -0 "$pid" 2>/dev/null; do sleep 0.2; done; exec "$@""#;
    Command::new("sh")
        .arg("-c")
        .arg(script)
        .arg("lemrinux-update")
        .arg(std::process::id().to_string())
        .arg(exe)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()
        .map_err(|e| format!("start updated Lemrinux: {e}"))?;
    Ok(())
}

/// Installs the exact release package from the signed APT repository through
/// the root helper (authorized with polkit) and starts the new binary after
/// this process exits.
pub fn install_debian(version: &Version) -> Result<(), String> {
    let helper = Path::new(APT_HELPER);
    if !helper.is_file() {
        return Err(
            "the APT update helper is missing; reinstall Lemrinux from the release page".into(),
        );
    }
    let package_version = update::debian_package_version(version);
    let out = Command::new("pkexec")
        .arg(helper)
        .arg(&package_version)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| match e.kind() {
            std::io::ErrorKind::NotFound => {
                "pkexec is not installed (install the pkexec package)".into()
            }
            _ => format!("pkexec: {e}"),
        })?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        let detail = stderr
            .lines()
            .rev()
            .find(|l| !l.trim().is_empty())
            .map(str::trim)
            .unwrap_or("");
        return Err(if detail.is_empty() {
            format!("APT update failed (exit {})", out.status)
        } else {
            format!("APT update failed: {detail}")
        });
    }
    let exe = Path::new(DEBIAN_EXE);
    if !exe.is_file() {
        return Err("the updated Lemrinux binary was not found".into());
    }
    spawn_after_exit(exe)
}

/// Installs a verified download and starts it after this process exits.
/// `kind` and `replace` are HTTP-independent; both channel editions use the
/// same file layout on Linux.
pub fn launch(kind: Kind, file: &Path, _replace: bool) -> Result<(), String> {
    let exe = match kind {
        Kind::AppImage => {
            let current = std::env::var_os("APPIMAGE")
                .map(PathBuf::from)
                .ok_or("APPIMAGE is not set")?;
            install_appimage(file, &current)?;
            current
        }
        Kind::Tarball => {
            let dir = updates_dir()?.join(format!("installed-{}", file_version(file)));
            extract_tarball(file, &dir)?
        }
        Kind::Debian => return Err("Debian packages update through APT".into()),
        Kind::Source => return Err("source checkouts update from the release page".into()),
    };
    spawn_after_exit(&exe)
}

fn file_version(file: &Path) -> String {
    file.file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("update")
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '.' || c == '-' { c } else { '_' })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};

    fn v(s: &str) -> Version {
        Version::parse(s).unwrap()
    }

    fn asset_json(tag: &str, suffix: &str) -> Value {
        let name = format!("Lemrinux-{tag}-{suffix}");
        json!({
            "name": name,
            "size": 40_000_000,
            "browser_download_url": format!("{}{tag}/{name}", update::DOWNLOAD_PREFIX),
            "digest": format!("sha256:{}", "AB".repeat(32)),
        })
    }

    fn rel(tag: &str, pre: bool) -> Value {
        json!({
            "tag_name": tag, "prerelease": pre, "draft": false,
            "body": "## Fixes\n- **Faster** start\n",
            "html_url": format!("https://github.com/{}/releases/tag/{tag}", update::REPO),
            "assets": [
                asset_json(tag, "Linux.tar.gz"),
                asset_json(tag, "Linux.AppImage"),
                asset_json(tag, "Linux.deb"),
            ],
        })
    }

    fn feed() -> Vec<u8> {
        serde_json::to_vec(&json!([
            rel("v2.6.0-beta.1", true),
            rel("v2.5.1", false),
            rel("v2.5.0", false),
        ]))
        .unwrap()
    }

    #[test]
    fn offers_the_newer_stable_release() {
        match offer_from(&feed(), &v("2.5.0"), Channel::Stable).unwrap() {
            Offer::Update(r) => {
                assert_eq!(r.version, v("2.5.1"));
                assert_eq!(r.linux.unwrap().name, "Lemrinux-v2.5.1-Linux.tar.gz");
                assert_eq!(r.appimage.unwrap().name, "Lemrinux-v2.5.1-Linux.AppImage");
            }
            o => panic!("{o:?}"),
        }
    }

    #[test]
    fn up_to_date_when_nothing_newer() {
        assert_eq!(
            offer_from(&feed(), &v("2.5.1"), Channel::Stable).unwrap(),
            Offer::UpToDate
        );
        assert_eq!(
            offer_from(&feed(), &v("2.6.0-beta.1"), Channel::Beta).unwrap(),
            Offer::UpToDate
        );
    }

    #[test]
    fn beta_channel_sees_prereleases() {
        match offer_from(&feed(), &v("2.5.1-beta.1"), Channel::Beta).unwrap() {
            Offer::Update(r) => assert_eq!(r.version, v("2.6.0-beta.1")),
            o => panic!("{o:?}"),
        }
    }

    #[test]
    fn rejects_oversized_and_broken_feeds() {
        let big = vec![b' '; FEED_LIMIT + 1];
        assert_eq!(
            offer_from(&big, &v("2.5.0"), Channel::Stable).unwrap_err(),
            "feed too large"
        );
        let err = offer_from(b"not json", &v("2.5.0"), Channel::Stable).unwrap_err();
        assert!(err.starts_with("feed:"), "{err}");
    }

    #[test]
    fn local_file_feed_is_read() {
        let path = std::env::temp_dir().join(format!("lemrinux-feed-{}.json", std::process::id()));
        std::fs::write(&path, feed()).unwrap();
        let src = path.to_string_lossy().to_string();
        let bytes = fetch_feed(&src).unwrap();
        std::fs::remove_file(&path).ok();
        assert!(matches!(
            offer_from(&bytes, &v("2.5.0"), Channel::Stable).unwrap(),
            Offer::Update(_)
        ));
        assert!(fetch_feed(&format!("{src}.missing")).is_err());
    }

    #[test]
    fn asset_selection_follows_install_kind() {
        let bytes = feed();
        let release = match offer_from(&bytes, &v("2.5.0"), Channel::Stable).unwrap() {
            Offer::Update(r) => r,
            o => panic!("{o:?}"),
        };
        assert!(asset_for(Kind::Source, &release).is_none());
        assert_eq!(
            asset_for(Kind::Tarball, &release).unwrap().name,
            "Lemrinux-v2.5.1-Linux.tar.gz"
        );
        assert_eq!(
            asset_for(Kind::AppImage, &release).unwrap().name,
            "Lemrinux-v2.5.1-Linux.AppImage"
        );
        assert_eq!(
            asset_for(Kind::Debian, &release).unwrap().name,
            "Lemrinux-v2.5.1-Linux.deb"
        );
        let no_tar = match offer_from(
            &serde_json::to_vec(&json!([{
                "tag_name": "v2.5.1", "prerelease": false, "draft": false,
                "assets": [asset_json("v2.5.1", "Linux.AppImage")],
            }]))
            .unwrap(),
            &v("2.5.0"),
            Channel::Stable,
        )
        .unwrap()
        {
            Offer::Update(r) => r,
            o => panic!("{o:?}"),
        };
        assert!(asset_for(Kind::Tarball, &no_tar).is_none());
        assert!(asset_for(Kind::AppImage, &no_tar).is_some());
        assert!(asset_for(Kind::Debian, &no_tar).is_none());
    }

    #[test]
    fn install_kind_detection() {
        let base = std::env::temp_dir().join(format!("lemrinux-upd-kind-{}", std::process::id()));
        let source = base.join("proj/target/debug/Lemrinux");
        let installed = base.join("opt/lemrinux/Lemrinux");
        assert_eq!(detect_kind(None, Some(&source)), Kind::Source);
        assert_eq!(detect_kind(None, Some(&installed)), Kind::Tarball);
        assert_eq!(detect_kind(None, None), Kind::Tarball);
        assert_eq!(
            detect_kind(None, Some(Path::new("/usr/lib/lemrinux/Lemrinux"))),
            Kind::Debian
        );
        let appimage = base.join("Lemrinux.AppImage");
        std::fs::create_dir_all(base.join("opt/lemrinux")).unwrap();
        std::fs::write(&appimage, b"appimage").unwrap();
        assert_eq!(detect_kind(Some(appimage), Some(&installed)), Kind::AppImage);
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn safe_tar_entries_reject_escapes() {
        assert!(safe_tar_entry("Lemrinux"));
        assert!(safe_tar_entry("lemrinux-1.0/Lemrinux"));
        assert!(safe_tar_entry("lemrinux-1.0/"));
        assert!(!safe_tar_entry("/etc/passwd"));
        assert!(!safe_tar_entry("../evil"));
        assert!(!safe_tar_entry("dir/../evil"));
    }

    struct PathGuard(Option<std::ffi::OsString>);
    impl Drop for PathGuard {
        fn drop(&mut self) {
            if let Some(v) = &self.0 {
                std::env::set_var("PATH", v);
            }
        }
    }

    #[test]
    fn download_verifies_size_sha_and_cleans_up_on_error() {
        use std::cell::Cell;
        let base = std::env::temp_dir().join(format!("lemrinux-upd-dl-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let bin = base.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let payload = b"verified payload";
        let sha = sha256_payload(payload);
        let fail = base.join("fail");
        let curl = bin.join("curl");
        std::fs::write(
            &curl,
            format!(
                "#!/bin/sh\n[ -f '{}' ] && {{ echo sim-error >&2; exit 22; }}\nprintf '{}'\n",
                fail.display(),
                std::str::from_utf8(payload).unwrap()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&curl, std::fs::Permissions::from_mode(0o755)).unwrap();
        let _guard = PathGuard(std::env::var_os("PATH"));
        let mut paths = vec![bin.clone()];
        if let Some(old) = std::env::var_os("PATH") {
            paths.extend(std::env::split_paths(&old));
        }
        std::env::set_var("PATH", std::env::join_paths(paths).unwrap());

        let asset = Asset {
            name: "Lemrinux-test-Linux.tar.gz".into(),
            url: "https://example.invalid/Lemrinux-test-Linux.tar.gz".into(),
            size: payload.len() as u64,
            sha256: sha.clone(),
        };
        let dest = base.join("out/update.tar.gz");
        let seen = Cell::new(0u64);
        let total = Cell::new(0u64);
        download(&asset, &dest, &|done, all| {
            seen.set(done);
            total.set(all);
        })
        .unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), payload);
        assert_eq!(seen.get(), payload.len() as u64);
        assert_eq!(total.get(), payload.len() as u64);

        // Wrong digest: rejected, and the destination is not created.
        let bad = Asset {
            sha256: "0".repeat(64),
            ..asset.clone()
        };
        let bad_dest = base.join("out/bad.tar.gz");
        let err = download(&bad, &bad_dest, &|_, _| {}).unwrap_err();
        assert!(err.contains("SHA-256 mismatch"), "{err}");
        assert!(!bad_dest.exists());

        // Wrong size: rejected.
        let wrong_size = Asset {
            size: payload.len() as u64 + 1,
            ..asset.clone()
        };
        let err = download(&wrong_size, &base.join("out/size.tar.gz"), &|_, _| {}).unwrap_err();
        assert!(err.contains("size mismatch"), "{err}");

        // curl failure: reported, nothing left behind.
        std::fs::write(&fail, b"x").unwrap();
        let err = download(&asset, &base.join("out/fail.tar.gz"), &|_, _| {}).unwrap_err();
        assert!(err.contains("sim-error"), "{err}");
        assert!(!base.join("out/fail.tar.gz").exists());
        let leftovers: Vec<_> = std::fs::read_dir(base.join("out"))
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().ends_with(".part"))
            .collect();
        assert!(leftovers.is_empty(), "{leftovers:?}");
        let _ = std::fs::remove_dir_all(base);
    }

    fn sha256_payload(data: &[u8]) -> String {
        Sha256::digest(data)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect()
    }

    #[test]
    fn appimage_install_replaces_atomically_and_executable() {
        let base = std::env::temp_dir().join(format!("lemrinux-upd-ai-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        let current = base.join("Lemrinux.AppImage");
        let new = base.join("new.AppImage");
        std::fs::write(&current, b"old").unwrap();
        std::fs::write(&new, b"new image").unwrap();
        install_appimage(&new, &current).unwrap();
        assert_eq!(std::fs::read(&current).unwrap(), b"new image");
        assert_eq!(
            std::fs::metadata(&current).unwrap().permissions().mode() & 0o777,
            0o755
        );
        assert!(new.exists());
        let _ = std::fs::remove_dir_all(base);
    }
}
