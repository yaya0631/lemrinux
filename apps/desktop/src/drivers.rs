//! Linux USB and usbmuxd diagnostics.
//!
//! Linux talks to phones through udev and libusb-1.0, so there is no driver to
//! bind or restore. Lemrinux Studio drives the device directly with libusb-1.0
//! (`lemrinux-apple`'s `usbdirect::usb`); the devices it can use are listed from
//! libusb here. Apple Driver mode uses usbmuxd: udev starts the daemon when an
//! iPhone/iPad is plugged in, so a missing socket while idle is normal; only its
//! absence from the system means "not installed". See docs/linux-apple.md (udev
//! rule, `idevicepair pair`).

use serde_json::{json, Value};

/// libusb lists every USB device; only Apple's 12xx iPhone/iPad products count.
fn is_ios_pid(product_id: u16) -> bool {
    (0x1200..=0x12FF).contains(&product_id)
}

/// iPhone/iPad by product id, falling back to the product string.
fn family(product_id: u16, product: &str) -> &'static str {
    match product_id {
        0x12A8 => "iPhone",
        0x12AB => "iPad",
        _ if product.to_lowercase().contains("ipad") => "iPad",
        _ => "iPhone",
    }
}

fn usbmuxd_running() -> bool {
    lemrinux_apple::link::usbmuxd_socket_present()
}

fn device_entry(serial: &str, product_id: u16, product: &str) -> Value {
    let pid = format!("{product_id:04X}");
    let family = family(product_id, product);
    json!({
        "serial": serial, "pid": pid, "family": family, "mode": "libusb",
        "ready": true,
    })
}

fn snapshot_from(
    devices: Result<Vec<(String, u16, String)>, String>,
    usbmuxd_running: bool,
    usbmuxd_installed: bool,
) -> Value {
    let (devices, error) = match devices {
        Ok(list) => (
            list.into_iter()
                .filter(|(_, product_id, _)| is_ios_pid(*product_id))
                .map(|(serial, product_id, product)| device_entry(&serial, product_id, &product))
                .collect::<Vec<Value>>(),
            Value::Null,
        ),
        Err(e) => {
            log::warn!("drivers: USB device list: {e}");
            // Keep the reason (e.g. the udev permission hint): an empty list alone tells the
            // user nothing about why the iPhone/iPad is missing.
            (Vec::new(), json!(e))
        }
    };
    json!({
        "usbmuxd": { "installed": usbmuxd_installed, "running": usbmuxd_running },
        "usb": { "libusb": true },
        "devices": devices,
        "error": error,
    })
}

pub fn snapshot() -> Value {
    let devices = lemrinux_apple::usbdirect::usb::apple_devices()
        .map(|list| list.into_iter().map(|(s, d)| (s, d.product_id, d.product)).collect());
    snapshot_from(
        devices,
        usbmuxd_running(),
        lemrinux_apple::link::usbmuxd_installed(),
    )
}

pub fn firewall_blocked() -> bool {
    false
}

pub fn allow_network() -> Result<(), String> {
    Err("Linux firewalls are managed by the desktop or the distribution. Allow mDNS (UDP 5353) and TCP port 7000 for Lemrinux, for example with `sudo ufw allow 5353/udp` and `sudo ufw allow 7000/tcp`.".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn apple_pids_only() {
        for pid in [0x1200, 0x12A8, 0x12AB, 0x12FF] {
            assert!(is_ios_pid(pid), "{pid:04X}");
        }
        for pid in [0x05AC, 0x11FF, 0x1300, 0x0000] {
            assert!(!is_ios_pid(pid), "{pid:04X}");
        }
    }

    #[test]
    fn family_by_pid_then_product() {
        assert_eq!(family(0x12A8, "USB Composite Device"), "iPhone");
        assert_eq!(family(0x12A8, "iPad"), "iPhone");
        assert_eq!(family(0x12AB, "iPhone"), "iPad");
        assert_eq!(family(0x12C1, "iPad Pro"), "iPad");
        assert_eq!(family(0x12C1, "iPhone 16"), "iPhone");
        assert_eq!(family(0x12C1, ""), "iPhone");
    }

    #[test]
    fn device_entry_shape() {
        let d = device_entry("00008110000A1B2C3D4E5F60", 0x12A8, "iPhone");
        assert_eq!(d["serial"], "00008110000A1B2C3D4E5F60");
        assert_eq!(d["pid"], "12A8");
        assert_eq!(d["family"], "iPhone");
        assert_eq!(d["mode"], "libusb");
        assert_eq!(d["ready"], true);
        let d = device_entry("00008110-000A1B2C3D4E5F60", 0x12AB, "iPad");
        assert_eq!(d["family"], "iPad");
    }

    #[test]
    fn snapshot_lists_only_ios_devices_and_survives_errors() {
        let list = Ok(vec![
            ("00008110000A1B2C3D4E5F60".to_string(), 0x12A8, "iPhone".to_string()),
            ("0000".to_string(), 0x05AC, "Keyboard".to_string()),
            ("000081200011223344556677".to_string(), 0x12AB, "iPad".to_string()),
        ]);
        let snap = snapshot_from(list, true, true);
        assert_eq!(snap["usbmuxd"], json!({ "installed": true, "running": true }));
        assert_eq!(snap["usb"]["libusb"], true);
        let devs = snap["devices"].as_array().unwrap();
        assert_eq!(devs.len(), 2);
        assert_eq!(devs[0]["family"], "iPhone");
        assert_eq!(devs[1]["family"], "iPad");
        assert_eq!(devs[1]["pid"], "12AB");
        assert!(snap["error"].is_null());

        // libusb unavailable: no devices, service state still reported, reason kept for the UI.
        let snap = snapshot_from(Err("libusb init failed".into()), false, true);
        assert_eq!(snap["devices"], json!([]));
        assert_eq!(snap["usbmuxd"], json!({ "installed": true, "running": false }));
        assert_eq!(snap["error"], "libusb init failed");
    }

    struct EnvGuard(Option<std::ffi::OsString>);

    impl Drop for EnvGuard {
        fn drop(&mut self) {
            match &self.0 {
                Some(v) => std::env::set_var("USBMUXD_SOCKET_ADDRESS", v),
                None => std::env::remove_var("USBMUXD_SOCKET_ADDRESS"),
            }
        }
    }

    #[test]
    fn usbmuxd_socket_address_decides_the_service_state() {
        let _env = crate::env_lock();
        let _g = EnvGuard(std::env::var_os("USBMUXD_SOCKET_ADDRESS"));
        std::env::set_var("USBMUXD_SOCKET_ADDRESS", "127.0.0.1:27015");
        assert!(usbmuxd_running());
        let missing = std::env::temp_dir().join(format!("lemrinux-no-usbmuxd-{}.sock", std::process::id()));
        let _ = std::fs::remove_file(&missing);
        std::env::set_var("USBMUXD_SOCKET_ADDRESS", &missing);
        assert!(!usbmuxd_running());
        std::fs::write(&missing, b"").unwrap();
        assert!(usbmuxd_running());
        let _ = std::fs::remove_file(&missing);
        std::env::set_var("USBMUXD_SOCKET_ADDRESS", "");
        let fallback = usbmuxd_running();
        assert_eq!(
            fallback,
            std::path::Path::new("/var/run/usbmuxd").exists()
                || std::path::Path::new("/run/usbmuxd").exists()
        );
    }

    /// Real enumeration smoke test: no USB hardware needed, libusb errors are tolerated.
    #[test]
    fn snapshot_has_the_linux_shape() {
        let _env = crate::env_lock();
        let snap = snapshot();
        assert!(snap["usbmuxd"]["running"].is_boolean());
        assert!(snap["usbmuxd"]["installed"].is_boolean());
        assert_eq!(snap["usb"]["libusb"], true);
        let devs = snap["devices"].as_array().unwrap();
        for d in devs {
            assert_eq!(d["mode"], "libusb");
            assert!(is_ios_pid(u16::from_str_radix(d["pid"].as_str().unwrap(), 16).unwrap()));
            assert!(!d["serial"].as_str().unwrap().is_empty());
        }
    }
}
