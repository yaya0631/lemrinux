//! Developer Disk Image: which kind a device needs and where its files are.
//!
//! Same choice as pymobiledevice3 11.50 (`auto_mount_personalized`):
//! - iOS 27 and later: the Cryptex1 DDI, installed over `cryptexd` (needs the RSD tunnel).
//! - iOS 17 to 26: the Personalized DMG, mounted over the image mounter.
//!
//! The files come from github.com/doronz88/DeveloperDiskImage (`PersonalizedImages/...`), as in
//! pymobiledevice3. Lemrinux keeps them in `$XDG_DATA_HOME/Lemrinux-Next/ddi/<kind>`
//! (`~/.local/share/Lemrinux-Next/ddi/<kind>` by default); a copy that pymobiledevice3 already
//! downloaded (`~/.pymobiledevice3/<kind>`) is used too.

use std::path::{Path, PathBuf};

/// Base URL of doronz88's DeveloperDiskImage repository (`PersonalizedImages`).
pub const DDI_BASE_URL: &str =
    "https://raw.githubusercontent.com/doronz88/DeveloperDiskImage/main/PersonalizedImages";

/// The DDI kind a device needs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// iOS 17 to 26.
    Personalized,
    /// iOS 27 and later.
    Cryptex,
}

impl Kind {
    /// `None` below iOS 17 (signed DMG, not supported by Lemrinux's Apple Driver mode).
    pub fn for_version(product_version: &str) -> Option<Self> {
        let major: u32 = product_version.split('.').next()?.trim().parse().ok()?;
        match major {
            0..=16 => None,
            17..=26 => Some(Kind::Personalized),
            _ => Some(Kind::Cryptex),
        }
    }

    /// Folder name, the same as in the DeveloperDiskImage repository and pymobiledevice3's cache.
    pub fn folder(self) -> &'static str {
        match self {
            Kind::Personalized => "Xcode_iOS_DDI_Personalized",
            Kind::Cryptex => "Xcode_iOS_DDI_Cryptex",
        }
    }

    /// Files of this kind, relative to its folder.
    pub fn files(self) -> &'static [&'static str] {
        match self {
            Kind::Personalized => &["BuildManifest.plist", "Image.dmg", "Image.dmg.trustcache"],
            Kind::Cryptex => &[
                "BuildManifest.plist",
                "Image.dmg",
                "Image.dmg.trustcache",
                "Image.dmg.cryptex_info",
                "Image.dmg.root_hash",
            ],
        }
    }
}

/// Lemrinux's local DDI cache folder (`$XDG_DATA_HOME/Lemrinux-Next/ddi/<kind>`,
/// `~/.local/share/Lemrinux-Next/ddi/<kind>` by default).
pub fn cache_dir(kind: Kind) -> Option<PathBuf> {
    lemrinux_core::local_data_dir().map(|d| d.join("ddi").join(kind.folder()))
}

/// Folders to look in, first match wins.
pub fn search_dirs(kind: Kind) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(dir) = cache_dir(kind) {
        dirs.push(dir);
    }
    if let Some(home) = std::env::var_os("HOME") {
        dirs.push(
            PathBuf::from(home)
                .join(".pymobiledevice3")
                .join(kind.folder()),
        );
    }
    dirs
}

/// The first folder in `dirs` that has every file of `kind`.
pub fn find(kind: Kind, dirs: &[PathBuf]) -> Option<PathBuf> {
    dirs.iter()
        .find(|d| kind.files().iter().all(|f| d.join(f).is_file()))
        .cloned()
}

/// Raw files of a found DDI folder.
pub struct Files {
    pub build_manifest: Vec<u8>,
    pub image: Vec<u8>,
    pub trustcache: Vec<u8>,
    /// Cryptex only.
    pub cryptex_info: Vec<u8>,
    /// Cryptex only.
    pub root_hash: Vec<u8>,
}

pub fn read(kind: Kind, dir: &Path) -> std::io::Result<Files> {
    let r = |name: &str| std::fs::read(dir.join(name));
    let cryptex = kind == Kind::Cryptex;
    Ok(Files {
        build_manifest: r("BuildManifest.plist")?,
        image: r("Image.dmg")?,
        trustcache: r("Image.dmg.trustcache")?,
        cryptex_info: if cryptex {
            r("Image.dmg.cryptex_info")?
        } else {
            Vec::new()
        },
        root_hash: if cryptex {
            r("Image.dmg.root_hash")?
        } else {
            Vec::new()
        },
    })
}

/// Downloads all required files for `kind` into `dest` from `doronz88/DeveloperDiskImage`.
/// Skips files that already exist and are non-empty; writes atomically via `.tmp` files so
/// interrupted downloads never leave partial files behind.
pub fn download(kind: Kind, dest: &Path) -> Result<PathBuf, String> {
    download_with(kind, dest, download_file)
}

fn download_with(
    kind: Kind,
    dest: &Path,
    mut fetch: impl FnMut(&str, &Path) -> Result<(), String>,
) -> Result<PathBuf, String> {
    std::fs::create_dir_all(dest).map_err(|e| format!("{}: {e}", dest.display()))?;
    for file in kind.files() {
        let target = dest.join(file);
        if target.metadata().map(|m| m.len() > 0).unwrap_or(false) {
            continue;
        }
        let url = format!("{DDI_BASE_URL}/{}/{file}", kind.folder());
        let tmp = dest.join(format!("{file}.{}.tmp", std::process::id()));
        log::info!("ddi: downloading {url}");
        if let Err(e) = fetch(&url, &tmp) {
            let _ = std::fs::remove_file(&tmp);
            return Err(format!("download {file}: {e}"));
        }
        if let Err(e) = std::fs::rename(&tmp, &target) {
            let _ = std::fs::remove_file(&tmp);
            return Err(format!("save {file}: {e}"));
        }
    }
    Ok(dest.to_path_buf())
}

/// `curl` is installed by `build-linux.sh` and is the same downloader as the updater.
/// HTTPS only, fail on HTTP errors, retries for flaky networks; a failed or empty download is
/// an error so no partial file is renamed into place.
fn download_file(url: &str, dest: &Path) -> Result<(), String> {
    let st = std::process::Command::new("curl")
        .args([
            "-fsSL",
            "--proto",
            "=https",
            "--tlsv1.2",
            "--retry",
            "3",
            "--max-time",
            "900",
            "-o",
        ])
        .arg(dest)
        .arg(url)
        .status()
        .map_err(curl_spawn_error)?;
    if !st.success() {
        return Err(format!("curl failed: {st}"));
    }
    if dest.metadata().map(|m| m.len()).unwrap_or(0) == 0 {
        return Err("empty download".into());
    }
    Ok(())
}

/// Separates "curl is not installed" (a runtime package/install issue) from curl's own
/// transfer errors so Apple Driver setup can show an actionable message.
fn curl_spawn_error(e: std::io::Error) -> String {
    if e.kind() == std::io::ErrorKind::NotFound {
        "curl is required to download the Developer Disk Image; install curl".into()
    } else {
        format!("curl: {e}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kind_follows_pymobiledevice3() {
        assert_eq!(Kind::for_version("16.7.10"), None);
        assert_eq!(Kind::for_version("17.0"), Some(Kind::Personalized));
        assert_eq!(Kind::for_version("26.4.1"), Some(Kind::Personalized));
        assert_eq!(Kind::for_version("27.0"), Some(Kind::Cryptex));
        assert_eq!(Kind::for_version("28.1"), Some(Kind::Cryptex));
        assert_eq!(Kind::for_version(""), None);
    }

    #[test]
    fn find_needs_every_file() {
        let base = std::env::temp_dir().join(format!("lemrinux-ddi-{}", std::process::id()));
        let full = base.join("full");
        let part = base.join("part");
        for d in [&full, &part] {
            std::fs::create_dir_all(d).unwrap();
        }
        for f in Kind::Cryptex.files() {
            std::fs::write(full.join(f), b"x").unwrap();
        }
        std::fs::write(part.join("Image.dmg"), b"x").unwrap();
        assert_eq!(
            find(Kind::Cryptex, &[part.clone(), full.clone()]),
            Some(full.clone())
        );
        assert_eq!(find(Kind::Cryptex, &[part]), None);
        let files = read(Kind::Cryptex, &full).unwrap();
        assert_eq!(files.root_hash, b"x");
        std::fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn download_with_fetches_missing_and_cleans_tmp_on_error() {
        let base = std::env::temp_dir().join(format!("lemrinux-ddi-dl-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);

        // Pre-populate one file to verify it is skipped.
        std::fs::create_dir_all(&base).unwrap();
        std::fs::write(base.join("BuildManifest.plist"), b"cached").unwrap();

        let mut seen = Vec::new();
        let res = download_with(Kind::Personalized, &base, |url, tmp| {
            seen.push(url.to_string());
            std::fs::write(tmp, b"downloaded")
                .map_err(|e| format!("write: {e}"))
        });
        assert!(res.is_ok(), "{res:?}");
        assert_eq!(
            seen,
            vec![
                format!("{DDI_BASE_URL}/Xcode_iOS_DDI_Personalized/Image.dmg"),
                format!("{DDI_BASE_URL}/Xcode_iOS_DDI_Personalized/Image.dmg.trustcache"),
            ]
        );
        assert_eq!(std::fs::read(base.join("BuildManifest.plist")).unwrap(), b"cached");
        assert!(find(Kind::Personalized, &[base.clone()]).is_some());

        // Simulate failure on Cryptex: partial .tmp must be cleaned up.
        let fail_dir = base.join("fail");
        let err = download_with(Kind::Cryptex, &fail_dir, |url, tmp| {
            std::fs::write(tmp, b"partial").unwrap();
            if url.ends_with("Image.dmg") {
                return Err("network error".into());
            }
            Ok(())
        });
        assert!(err.is_err());
        assert!(find(Kind::Cryptex, &[fail_dir.clone()]).is_none());
        let leftovers: Vec<_> = std::fs::read_dir(&fail_dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty(), "leftover tmp files: {leftovers:?}");

        std::fs::remove_dir_all(base).unwrap();
    }

    /// `$XDG_DATA_HOME/Lemrinux-Next/ddi/<kind>` first, then `$HOME/.pymobiledevice3`.
    #[test]
    fn search_dirs_fall_back_to_home() {
        let _lock = crate::test_env::lock();
        let _env = crate::test_env::EnvGuard::save(&["XDG_DATA_HOME", "HOME"]);
        let base = std::env::temp_dir().join(format!("lemrinux-ddi-dirs-{}", std::process::id()));
        let (home, xdg) = (base.join("home"), base.join("xdg"));

        std::env::set_var("HOME", &home);
        std::env::set_var("XDG_DATA_HOME", &xdg);
        let dirs = search_dirs(Kind::Personalized);
        assert_eq!(
            dirs,
            vec![
                xdg.join("Lemrinux-Next")
                    .join("ddi")
                    .join("Xcode_iOS_DDI_Personalized"),
                home.join(".pymobiledevice3")
                    .join("Xcode_iOS_DDI_Personalized"),
            ]
        );

        // No XDG_DATA_HOME: the cache is under ~/.local/share.
        std::env::remove_var("XDG_DATA_HOME");
        let dirs = search_dirs(Kind::Cryptex);
        assert_eq!(
            dirs[0],
            home.join(".local/share/Lemrinux-Next/ddi/Xcode_iOS_DDI_Cryptex")
        );

        // HOME unset too: with XDG_DATA_HOME set only the cache folder remains.
        std::env::set_var("XDG_DATA_HOME", &xdg);
        std::env::remove_var("HOME");
        assert_eq!(
            search_dirs(Kind::Cryptex),
            vec![xdg
                .join("Lemrinux-Next")
                .join("ddi")
                .join("Xcode_iOS_DDI_Cryptex")]
        );

        // Neither XDG_DATA_HOME nor HOME: there is no folder to look in.
        std::env::remove_var("XDG_DATA_HOME");
        assert!(search_dirs(Kind::Cryptex).is_empty());
    }

    /// The curl download rejects failures and empty files and passes HTTPS-only flags.
    #[test]
    fn curl_download_checks_status_and_size() {
        use std::os::unix::fs::PermissionsExt;

        let _lock = crate::test_env::lock();
        let _env = crate::test_env::EnvGuard::save(&["PATH"]);
        let base = std::env::temp_dir().join(format!("lemrinux-ddi-curl-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let bin = base.join("bin");
        let out = base.join("out");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::create_dir_all(&out).unwrap();
        let log = base.join("args");
        let script = bin.join("curl");
        std::fs::write(
            &script,
            format!(
                "#!/bin/sh\nprintf '%s\\n' \"$@\" > '{}'\nout=''\nprev=''\nfor a in \"$@\"; do\n  [ \"$prev\" = \"-o\" ] && out=\"$a\"\n  prev=\"$a\"\ndone\n[ -f '{}/fail' ] && exit 22\nif [ -f '{}/empty' ]; then : > \"$out\"; exit 0; fi\nprintf 'payload' > \"$out\"\n",
                log.display(),
                base.display(),
                base.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let old = std::env::var_os("PATH");
        let mut paths = vec![bin.clone()];
        if let Some(old) = &old {
            paths.extend(std::env::split_paths(old));
        }
        std::env::set_var("PATH", std::env::join_paths(paths).unwrap());

        let url = "https://raw.githubusercontent.com/doronz88/DeveloperDiskImage/main/PersonalizedImages/Xcode_iOS_DDI_Personalized/Image.dmg";
        let dest = out.join("Image.dmg");
        assert_eq!(download_file(url, &dest), Ok(()));
        assert_eq!(std::fs::read(&dest).unwrap(), b"payload");
        let args: Vec<String> = std::fs::read_to_string(&log)
            .unwrap()
            .lines()
            .map(str::to_string)
            .collect();
        assert_eq!(
            args,
            [
                "-fsSL",
                "--proto",
                "=https",
                "--tlsv1.2",
                "--retry",
                "3",
                "--max-time",
                "900",
                "-o",
                dest.to_str().unwrap(),
                url,
            ]
        );

        // HTTP error (curl exit 22): reported, no payload accepted.
        std::fs::write(base.join("fail"), b"").unwrap();
        let failed = out.join("failed.dmg");
        let err = download_file(url, &failed).unwrap_err();
        assert!(err.contains("curl failed"), "{err}");
        assert!(!failed.exists());

        // Curl "succeeds" but writes nothing: reported as empty.
        std::fs::remove_file(base.join("fail")).unwrap();
        std::fs::write(base.join("empty"), b"").unwrap();
        let empty = out.join("empty.dmg");
        let err = download_file(url, &empty).unwrap_err();
        assert!(err.contains("empty download"), "{err}");

        // Missing curl: actionable message rather than a bare OS error.
        let missing = curl_spawn_error(std::io::Error::from(std::io::ErrorKind::NotFound));
        assert_eq!(
            missing,
            "curl is required to download the Developer Disk Image; install curl"
        );
        let other = curl_spawn_error(std::io::Error::from(std::io::ErrorKind::PermissionDenied));
        assert!(other.starts_with("curl: "), "{other}");

        let _ = std::fs::remove_dir_all(&base);
    }
}
