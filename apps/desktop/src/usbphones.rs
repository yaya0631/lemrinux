//! Detects an Android phone plugged into USB that ADB has not listed yet
//! (USB debugging off, or no udev permission for the ADB interface).
//!
//! Linux exposes every USB device in sysfs; known Android vendor ids are
//! enough to tell the user to turn on USB debugging without needing root.

use std::path::Path;

/// USB vendor ids of Android phone makers (Google, Samsung, Xiaomi, OnePlus,
/// Huawei, OPPO, vivo, HTC, Sony, LG, Motorola, Nothing, Fairphone, ...).
const ANDROID_VENDORS: &[&str] = &[
    "18d1", "04e8", "2717", "271d", "2a70", "2a96", "12d1", "22d9", "2d95",
    "0bb4", "0fce", "1004", "22b8", "2ae5", "0fce", "2916", "17ef", "1949",
];

fn android_device_present(sysfs: &Path) -> bool {
    let Ok(entries) = std::fs::read_dir(sysfs) else {
        return false;
    };
    entries.flatten().any(|e| {
        let p = e.path();
        let vendor = std::fs::read_to_string(p.join("idVendor")).unwrap_or_default();
        ANDROID_VENDORS.contains(&vendor.trim().to_ascii_lowercase().as_str())
    })
}

pub fn phone_without_adb() -> bool {
    android_device_present(Path::new("/sys/bus/usb/devices"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_android_vendor_in_sysfs() {
        let base = std::env::temp_dir().join(format!("lemrinux-usbphones-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(base.join("1-1")).unwrap();
        std::fs::write(base.join("1-1/idVendor"), "05ac\n").unwrap();
        assert!(!android_device_present(&base));
        std::fs::create_dir_all(base.join("1-2")).unwrap();
        std::fs::write(base.join("1-2/idVendor"), "18D1\n").unwrap();
        assert!(android_device_present(&base));
        let _ = std::fs::remove_dir_all(&base);
    }
}
