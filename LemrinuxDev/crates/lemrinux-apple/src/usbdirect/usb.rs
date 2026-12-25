//! USB access through libusb-1.0 (the system library usbmuxd also links against).
//!
//! The flow cooperates with usbmuxd: the capture configuration is selected only when the
//! device is not already running it, and only the capture interface (class 0xFF, subclass
//! 0x2A) is claimed. The trust check itself goes through usbmuxd (link.rs), never through the
//! mux interface.

use std::time::Duration;

use rusb::{Device as RusbDevice, DeviceHandle, Error as RusbError, GlobalContext};

/// `session.rs` treats -ETIMEDOUT (-116) as "no data yet"; rusb reports `Error::Timeout`,
/// mapped to the same value.
pub const TIMEOUT: i32 = -116;

/// Shown when `/dev/bus/usb/...` refuses this user: the udev rule from docs/linux-apple.md.
pub const PERMISSION_HINT: &str = "No permission to open the iPhone/iPad over USB. Add this udev rule, \
    reload udev and plug the device in again: SUBSYSTEM==\"usb\", ATTR{idVendor}==\"05ac\", TAG+=\"uaccess\" \
    (see docs/linux-apple.md).";

/// libusb-1.0 errors as negative errno values.
fn errno(e: RusbError) -> i32 {
    match e {
        RusbError::Timeout => TIMEOUT,
        RusbError::InvalidParam => -22,   // EINVAL
        RusbError::Access => -13,         // EACCES
        RusbError::NoDevice => -19,       // ENODEV
        RusbError::NotFound => -2,        // ENOENT
        RusbError::Busy => -16,           // EBUSY
        RusbError::Overflow => -75,       // EOVERFLOW
        RusbError::Pipe => -32,           // EPIPE
        RusbError::Interrupted => -4,     // EINTR
        RusbError::NoMem => -12,          // ENOMEM
        RusbError::NotSupported => -95,   // EOPNOTSUPP
        RusbError::BadDescriptor | RusbError::Io | RusbError::Other => -5, // EIO
    }
}

fn timeout(ms: u32) -> Duration {
    Duration::from_millis(ms as u64)
}

#[derive(Clone, Debug)]
pub struct Endpoint {
    pub address: u8,
    pub max_packet: u16,
}

#[derive(Clone, Debug)]
pub struct Iface {
    pub number: u8,
    pub class: u8,
    pub subclass: u8,
    pub endpoints: Vec<Endpoint>,
}

impl Iface {
    pub fn ep_in(&self) -> Option<&Endpoint> {
        self.endpoints.iter().find(|e| e.address & 0x80 != 0)
    }

    pub fn ep_out(&self) -> Option<&Endpoint> {
        self.endpoints.iter().find(|e| e.address & 0x80 == 0)
    }
}

#[derive(Clone, Debug)]
pub struct Config {
    pub value: u8,
    pub interfaces: Vec<Iface>,
}

/// Serial strings from Apple may carry dashes (the 24-character UDIDs) or whitespace;
/// session.rs and the backend use the undashed upper-case form.
pub fn normalize_serial(serial: &str) -> String {
    serial
        .trim_matches(|c: char| c == '\0' || c.is_whitespace())
        .replace('-', "")
        .to_uppercase()
}

/// One USB device as libusb lists it (a snapshot of its descriptors).
pub struct Device {
    dev: RusbDevice<GlobalContext>,
    pub configs: Vec<Config>,
    pub product_id: u16,
    /// The product string descriptor ("iPhone", "iPad", ...); empty when unreadable.
    pub product: String,
}

/// Descriptors of a libusb device: every configuration, each interface at alternate setting 0
/// (alternate setting 0).
fn configs_of(dev: &RusbDevice<GlobalContext>) -> Vec<Config> {
    let Ok(desc) = dev.device_descriptor() else {
        return Vec::new();
    };
    (0..desc.num_configurations())
        .filter_map(|i| dev.config_descriptor(i).ok())
        .map(|c| Config {
            value: c.number(),
            interfaces: c
                .interfaces()
                .filter_map(|it| {
                    let alt = it.descriptors().find(|d| d.setting_number() == 0)?;
                    let endpoints = alt
                        .endpoint_descriptors()
                        .map(|e| Endpoint {
                            address: e.address(),
                            max_packet: e.max_packet_size(),
                        })
                        .collect();
                    Some(Iface {
                        number: it.number(),
                        class: alt.class_code(),
                        subclass: alt.sub_class_code(),
                        endpoints,
                    })
                })
                .collect(),
        })
        .collect()
}

/// Apple devices on libusb-1.0 with their serial numbers (dashes removed, upper case).
pub fn apple_devices() -> Result<Vec<(String, Device)>, String> {
    let list = rusb::devices().map_err(|e| format!("Could not list USB devices: {e}"))?;
    let mut out = Vec::new();
    for dev in list.iter() {
        let Ok(desc) = dev.device_descriptor() else {
            continue; // unreadable descriptor: not a usable device
        };
        // Apple vendor 0x05AC, iPhone/iPad product ids 0x12xx only: other Apple USB devices
        // (keyboards, trackpads) are never ours to open.
        if desc.vendor_id() != 0x05AC || !(0x1200..=0x12FF).contains(&desc.product_id()) {
            continue;
        }
        let handle = match dev.open() {
            Ok(h) => h,
            Err(RusbError::Access) => return Err(PERMISSION_HINT.into()),
            Err(_) => continue, // vanished mid-scan, or not readable for this one device
        };
        let serial = handle
            .read_serial_number_string_ascii(&desc)
            .unwrap_or_default();
        let serial = normalize_serial(&serial);
        let product = handle
            .read_product_string_ascii(&desc)
            .map(|p| {
                p.trim_matches(|c: char| c == '\0' || c.is_whitespace())
                    .to_string()
            })
            .unwrap_or_default();
        drop(handle);
        if serial.is_empty() {
            continue;
        }
        let configs = configs_of(&dev);
        out.push((
            serial,
            Device {
                dev,
                configs,
                product_id: desc.product_id(),
                product,
            },
        ));
    }
    Ok(out)
}

pub fn find(serial: &str) -> Result<Option<Device>, String> {
    let want = normalize_serial(serial);
    Ok(apple_devices()?
        .into_iter()
        .find(|(s, _)| *s == want)
        .map(|(_, d)| d))
}

/// An open device handle; closed on drop (rusb releases claimed interfaces).
pub struct Open {
    handle: DeviceHandle<GlobalContext>,
}

impl Device {
    pub fn open(&self) -> Result<Open, String> {
        match self.dev.open() {
            Ok(handle) => {
                // Let claim() detach a kernel driver from the interface it takes over.
                let _ = handle.set_auto_detach_kernel_driver(true);
                Ok(Open { handle })
            }
            Err(RusbError::Access) => Err(PERMISSION_HINT.into()),
            Err(e) => Err(format!("Could not open the device: {e}")),
        }
    }
}

impl Open {
    /// Selects `value` unless the device already runs it: on Linux usbmuxd shares the
    /// device, and SET_CONFIGURATION on the active configuration resets the port.
    pub fn set_configuration(&self, value: u8) -> Result<(), i32> {
        if self.active_configuration() == Some(value) {
            return Ok(());
        }
        self.handle.set_active_configuration(value).map_err(errno)
    }

    /// 0 means "not configured" in libusb; report that as None.
    pub fn active_configuration(&self) -> Option<u8> {
        self.handle
            .active_configuration()
            .ok()
            .filter(|&value| value != 0)
    }

    pub fn claim(&self, iface: u8) -> Result<(), i32> {
        self.handle.claim_interface(iface).map_err(errno)
    }

    pub fn release(&self, iface: u8) {
        let _ = self.handle.release_interface(iface);
    }

    pub fn clear_halt(&self, ep: u8) -> Result<(), i32> {
        self.handle.clear_halt(ep).map_err(errno)
    }

    pub fn control(
        &self,
        req_type: u8,
        req: u8,
        value: u16,
        index: u16,
        data: &mut [u8],
        timeout_ms: u32,
    ) -> Result<usize, i32> {
        let t = timeout(timeout_ms);
        if req_type & 0x80 != 0 {
            self.handle
                .read_control(req_type, req, value, index, data, t)
                .map_err(errno)
        } else {
            self.handle
                .write_control(req_type, req, value, index, &*data, t)
                .map_err(errno)
        }
    }

    pub fn write(&self, ep: u8, data: &[u8], timeout_ms: u32) -> Result<usize, i32> {
        self.handle
            .write_bulk(ep, data, timeout(timeout_ms))
            .map_err(errno)
    }

    /// Bulk read; `Err(TIMEOUT)` when nothing came in time.
    pub fn read(&self, ep: u8, buf: &mut [u8], timeout_ms: u32) -> Result<usize, i32> {
        self.handle
            .read_bulk(ep, buf, timeout(timeout_ms))
            .map_err(errno)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn serials_are_normalized() {
        assert_eq!(
            normalize_serial("00008110-000A1B2C3D4E5F60"),
            "00008110000A1B2C3D4E5F60"
        );
        assert_eq!(
            normalize_serial(" 00008120-0011223344556677\0"),
            "000081200011223344556677"
        );
        assert_eq!(normalize_serial("abc-def"), "ABCDEF");
        assert_eq!(normalize_serial(""), "");
    }

    #[test]
    fn errno_maps_timeout_to_the_session_constant() {
        assert_eq!(TIMEOUT, -116);
        assert_eq!(errno(RusbError::Timeout), TIMEOUT);
        assert_eq!(errno(RusbError::Access), -13);
        assert_eq!(errno(RusbError::Busy), -16);
        assert_eq!(errno(RusbError::NoDevice), -19);
        assert_eq!(errno(RusbError::InvalidParam), -22);
        assert_eq!(errno(RusbError::Io), -5);
        assert_eq!(errno(RusbError::Other), -5);
        for e in [
            RusbError::Io,
            RusbError::InvalidParam,
            RusbError::Access,
            RusbError::NoDevice,
            RusbError::NotFound,
            RusbError::Busy,
            RusbError::Overflow,
            RusbError::Pipe,
            RusbError::Interrupted,
            RusbError::NoMem,
            RusbError::NotSupported,
            RusbError::BadDescriptor,
            RusbError::Other,
        ] {
            assert!(errno(e) < 0, "{e:?}");
        }
    }

    #[test]
    fn permission_hint_names_the_udev_rule_and_doc() {
        assert!(PERMISSION_HINT.contains("udev"));
        assert!(PERMISSION_HINT.contains("SUBSYSTEM==\"usb\", ATTR{idVendor}==\"05ac\", TAG+=\"uaccess\""));
        assert!(PERMISSION_HINT.contains("docs/linux-apple.md"));
    }

    #[test]
    fn endpoint_directions() {
        let iface = Iface {
            number: 0,
            class: 0xFF,
            subclass: 0x2A,
            endpoints: vec![
                Endpoint {
                    address: 0x03,
                    max_packet: 1024,
                },
                Endpoint {
                    address: 0x83,
                    max_packet: 1024,
                },
            ],
        };
        assert_eq!(iface.ep_in().map(|e| e.address), Some(0x83));
        assert_eq!(iface.ep_out().map(|e| e.address), Some(0x03));
    }

    /// Enumeration smoke test: works with or without Apple hardware/permissions attached.
    #[test]
    fn enumeration_does_not_panic() {
        match apple_devices() {
            Ok(list) => {
                for (serial, dev) in &list {
                    assert!(!serial.is_empty());
                    assert_eq!(*serial, normalize_serial(serial));
                    let _ = (dev.product_id, &dev.product, dev.configs.len());
                }
                assert!(find("").unwrap().is_none());
            }
            Err(e) => assert!(!e.is_empty()),
        }
    }
}
