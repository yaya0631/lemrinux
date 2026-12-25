//! An open RSD link to a device: the USB tunnel (CoreDeviceProxy) or the Wi-Fi tunnel
//! (RemotePairing), both into idevice's in-process TCP stack, plus the Developer Disk Image.

use idevice::{
    amfi::AmfiClient,
    core_device_proxy::CoreDeviceProxy,
    cryptexd::{install_ddi, installed_ddi, Cryptex1Assets},
    lockdown::LockdownClient,
    mobile_image_mounter::ImageMounter,
    provider::{IdeviceProvider as _, UsbmuxdProvider},
    remote_pairing::{RemotePairingClient, RpPairingSocket},
    rsd::RsdHandshake,
    tcp::handle::AdapterHandle,
    usbmuxd::{UsbmuxdAddr, UsbmuxdConnection},
    IdeviceService, RsdService as _,
};
use tokio::net::TcpStream;

use crate::ddi::{self, Kind};
use crate::wifi;

pub const DISPLAY_SERVICE: &str = "com.apple.coredevice.displayservice";

/// What lockdown says about a device (USB only).
#[derive(Clone, Debug, Default)]
pub struct Info {
    pub name: String,
    pub product_type: String,
    pub version: String,
    pub device_class: String,
}

pub struct Link {
    pub adapter: AdapterHandle,
    pub rsd: RsdHandshake,
    rsd_port: u16,
    pub wifi: bool,
    /// USB: the usbmuxd provider (the image mounter needs lockdown).
    provider: Option<UsbmuxdProvider>,
    /// Wi-Fi: the RemotePairing connection; the device drops the tunnel when it closes.
    _control: Option<RemotePairingClient<RpPairingSocket<TcpStream>>>,
}

fn err(what: &str) -> impl Fn(idevice::IdeviceError) -> String + '_ {
    move |e| format!("{what}: {e:?}")
}

/// Prefix of the error when usbmuxd cannot be reached (udev starts the daemon when an
/// iPhone/iPad is plugged in).
pub const SERVICE_ERR: &str = "usbmuxd:";

/// Connects to usbmuxd, honoring `USBMUXD_SOCKET_ADDRESS` (a Unix socket path or `host:port`)
/// so a fake daemon can stand in for tests. Without the variable this is the system daemon
/// (`/var/run/usbmuxd`).
pub async fn usbmux() -> Result<UsbmuxdConnection, String> {
    let addr = UsbmuxdAddr::from_env_var().map_err(|e| format!("{SERVICE_ERR} {e:?}"))?;
    let sock = addr
        .to_socket()
        .await
        .map_err(|e| format!("{SERVICE_ERR} {e:?}"))?;
    Ok(UsbmuxdConnection::new(sock, 0))
}

/// Does the usbmuxd socket exist? udev starts the daemon when an iPhone/iPad is plugged in
/// and stops it when the last one is removed, so a missing socket while idle is normal.
/// `USBMUXD_SOCKET_ADDRESS` overrides the system socket (a TCP address counts as present:
/// it cannot be checked as a path).
pub fn usbmuxd_socket_present() -> bool {
    match std::env::var("USBMUXD_SOCKET_ADDRESS") {
        Ok(addr) if !addr.is_empty() => {
            addr.contains(':') || std::path::Path::new(&addr).exists()
        }
        _ => {
            std::path::Path::new("/var/run/usbmuxd").exists()
                || std::path::Path::new("/run/usbmuxd").exists()
        }
    }
}

/// Is the usbmuxd binary installed? "Not running" is the normal idle state, so the UI must
/// not tell the user to install it just because the socket is missing.
pub fn usbmuxd_installed() -> bool {
    const FIXED: [&str; 4] = [
        "/usr/sbin/usbmuxd",
        "/usr/bin/usbmuxd",
        "/sbin/usbmuxd",
        "/bin/usbmuxd",
    ];
    FIXED.iter().any(|p| std::path::Path::new(p).is_file())
        || std::env::var_os("PATH").is_some_and(|path| {
            std::env::split_paths(&path).any(|dir| dir.join("usbmuxd").is_file())
        })
}

/// The remedy for an unreachable usbmuxd, distinguishing "idle" (installed, started by udev
/// on plug-in) from "not installed".
pub fn service_error(e: &str) -> String {
    if usbmuxd_installed() {
        format!(
            "usbmuxd is installed but not running. It starts when an iPhone/iPad is plugged in; \
             wait a moment and retry, or run `sudo systemctl start usbmuxd` ({e})."
        )
    } else {
        format!(
            "usbmuxd isn't installed. Install it with `sudo apt install usbmuxd`, then plug the \
             iPhone/iPad in again ({e})."
        )
    }
}

/// `ensure_ddi`'s error when Developer Mode is off (the Developer Disk Image needs it).
pub const DEV_MODE_OFF: &str = "Developer Mode is off";

/// Developer Mode on? When it is off, its switch is revealed in Settings › Privacy & Security
/// (iOS hides it until a developer tool asks). An unknown state (AMFI unavailable) counts as on,
/// so the mount itself reports what is wrong.
async fn developer_mode(provider: &UsbmuxdProvider) -> bool {
    let Ok(mut amfi) = AmfiClient::connect(provider).await else {
        return true;
    };
    match amfi.get_developer_mode_status().await {
        Ok(false) => {
            if let Err(e) = amfi.reveal_developer_mode_option_in_ui().await {
                log::warn!("amfi: reveal Developer Mode: {e:?}");
            }
            false
        }
        _ => true,
    }
}

/// Is a Personalized Developer Disk Image mounted? CopyDevices lists it even when LookupImage
/// returns no signature (pymobiledevice3, `is_image_mounted`). Logs what is mounted.
async fn personalized_mounted(mounter: &mut ImageMounter) -> bool {
    match mounter.copy_devices().await {
        Ok(list) => {
            let types: Vec<&str> = list
                .iter()
                .filter_map(|v| v.as_dictionary()?.get("DiskImageType")?.as_string())
                .collect();
            log::info!("ddi: mounted images {types:?}");
            types.contains(&"Personalized")
        }
        Err(e) => {
            log::warn!("ddi: CopyDevices: {e:?}");
            false
        }
    }
}

/// Devices on USB with whether this PC has their pair record (Trust done).
pub async fn usb_devices() -> Result<Vec<(String, bool)>, String> {
    let mut mux = usbmux().await?;
    let list = mux.get_devices().await.map_err(err("device list"))?;
    let mut out = Vec::new();
    for d in list
        .into_iter()
        .filter(|d| d.connection_type == idevice::usbmuxd::Connection::Usb)
    {
        let paired = mux.get_pair_record(&d.udid).await.is_ok();
        out.push((d.udid, paired));
    }
    Ok(out)
}

/// The device's names and iOS version over lockdown. Needs Trust (a pair record).
pub async fn info(udid: &str) -> Result<Info, String> {
    let provider = provider(udid).await?;
    let mut lockdown = LockdownClient::connect(&provider)
        .await
        .map_err(err("lockdown"))?;
    let pairing = provider
        .get_pairing_file()
        .await
        .map_err(err("pair record (Trust this computer)"))?;
    lockdown
        .start_session(&pairing)
        .await
        .map_err(err("lockdown session"))?;
    Ok(read_info(&mut lockdown).await)
}

async fn read_info(lockdown: &mut LockdownClient) -> Info {
    let mut get = async |k: &str| -> String {
        lockdown
            .get_value(Some(k), None)
            .await
            .ok()
            .and_then(|v| v.as_string().map(str::to_owned))
            .unwrap_or_default()
    };
    Info {
        name: get("DeviceName").await,
        product_type: get("ProductType").await,
        version: get("ProductVersion").await,
        device_class: get("DeviceClass").await,
    }
}

pub(crate) async fn provider(udid: &str) -> Result<UsbmuxdProvider, String> {
    let mut mux = usbmux().await?;
    let dev = mux.get_device(udid).await.map_err(err("device"))?;
    let addr = UsbmuxdAddr::from_env_var().map_err(|e| format!("usbmuxd address: {e}"))?;
    Ok(dev.to_provider(addr, "lemrinux"))
}

/// Dashed UDID (`00008110-000A1B2C3D4E5F60`): libusb reads 24-hex serials undashed, while
/// usbmuxd lists them dashed.
fn dashed_udid(serial: &str) -> Option<String> {
    let s = serial.trim_matches('\0');
    (s.len() == 24 && s.is_ascii() && !s.contains('-')).then(|| format!("{}-{}", &s[..8], &s[8..]))
}

/// Errors that usually clear up while udev starts usbmuxd after a device (re)appears.
fn transient_probe_error(e: &str) -> bool {
    e.starts_with(SERVICE_ERR)
        || [
            "DeviceNotFound",
            "NoDevice",
            "Busy",
            "busy",
            "Connection refused",
            "timed out",
        ]
        .iter()
        .any(|k| e.contains(k))
}

/// How long the trust probe keeps retrying "usbmuxd is still starting" errors: udev starts
/// the daemon when the device re-enumerates, and it can take several seconds to list it.
const PROBE_BUDGET: std::time::Duration = std::time::Duration::from_secs(8);

/// Delay before retrying the trust probe after failed `attempt` (1-based): 300 ms, 600 ms,
/// 1 s, then 2 s for every further attempt.
fn retry_delay(attempt: u32) -> std::time::Duration {
    match attempt {
        0 | 1 => std::time::Duration::from_millis(300),
        2 => std::time::Duration::from_millis(600),
        3 => std::time::Duration::from_millis(1000),
        _ => std::time::Duration::from_millis(2000),
    }
}

/// Linux USB Direct trust probe: through usbmuxd, load the pairing record of the device (by
/// serial, retrying with the dashed UDID usbmuxd lists), connect to lockdown, read the
/// ProductType and start and stop a session. A device with no pair record is `NOT_TRUSTED`.
/// Retries transient errors for up to [`PROBE_BUDGET`].
pub(crate) async fn lockdown_probe(serial: &str) -> Result<Option<String>, String> {
    lockdown_probe_within(serial, PROBE_BUDGET).await
}

/// The retry loop behind [`lockdown_probe`]: tries at once, retries only transient errors
/// (usbmuxd starting, device not listed yet, lockdown not answering yet) while `budget`
/// remains, and never sleeps past the deadline. A zero budget tries exactly once.
async fn lockdown_probe_within(
    serial: &str,
    budget: std::time::Duration,
) -> Result<Option<String>, String> {
    let start = tokio::time::Instant::now();
    let mut attempt = 0u32;
    loop {
        attempt += 1;
        match lockdown_probe_once(serial).await {
            Ok(v) => return Ok(v),
            Err(e) => {
                let left = budget.saturating_sub(start.elapsed());
                let retry = transient_probe_error(&e) && !left.is_zero();
                log::warn!(
                    "usb direct: trust probe attempt {attempt} failed: {e}{}",
                    if retry { " (retrying)" } else { "" }
                );
                if !retry {
                    return Err(e);
                }
                let delay = retry_delay(attempt);
                tokio::time::sleep(delay.min(left)).await;
            }
        }
    }
}

async fn lockdown_probe_once(serial: &str) -> Result<Option<String>, String> {
    let provider = match provider(serial).await {
        Ok(p) => p,
        Err(e) => match dashed_udid(serial) {
            Some(d) if e.contains("DeviceNotFound") => provider(&d).await?,
            _ => return Err(e),
        },
    };
    let pairing = provider.get_pairing_file().await.map_err(|e| {
        let msg = format!("{e:?}");
        if msg.contains("PairRecordData") {
            crate::usbdirect::trust::NOT_TRUSTED.to_string()
        } else {
            msg
        }
    })?;
    let mut client = LockdownClient::connect(&provider)
        .await
        .map_err(|e| format!("lockdown: {e:?}"))?;
    let product = tokio::time::timeout(
        std::time::Duration::from_secs(4),
        client.get_value(Some("ProductType"), None),
    )
    .await
    .map_err(|_| "timed out waiting for lockdown (no answer to GetValue)".to_string())?
    .ok()
    .and_then(|v| v.as_string().map(String::from));
    log::info!("usb direct: lockdown answered (ProductType {product:?})");
    client
        .start_session(&pairing)
        .await
        .map_err(|e| format!("{e:?}"))?;
    let _ = client.stop_session().await;
    Ok(product)
}

impl Link {
    pub async fn usb(udid: &str) -> Result<Self, String> {
        let provider = provider(udid).await?;
        let proxy = CoreDeviceProxy::connect(&provider)
            .await
            .map_err(err("CoreDeviceProxy (iOS 17.4 or later?)"))?;
        let rsd_port = proxy.tunnel_info().server_rsd_port;
        let adapter = proxy
            .create_software_tunnel()
            .map_err(err("tunnel"))?
            .to_async_handle();
        Self::finish(adapter, rsd_port, false, Some(provider), None).await
    }

    pub async fn wifi(addr: std::net::SocketAddr, record: &wifi::Record) -> Result<Self, String> {
        let t = wifi::connect(addr, record).await?;
        Self::finish(
            t.adapter.to_async_handle(),
            t.rsd_port,
            true,
            None,
            Some(t.control),
        )
        .await
    }

    async fn finish(
        mut adapter: AdapterHandle,
        rsd_port: u16,
        wifi: bool,
        provider: Option<UsbmuxdProvider>,
        control: Option<RemotePairingClient<RpPairingSocket<TcpStream>>>,
    ) -> Result<Self, String> {
        let s = adapter
            .connect(rsd_port)
            .await
            .map_err(|e| format!("RSD connect: {e:?}"))?;
        let rsd = RsdHandshake::new(s).await.map_err(err("RSD handshake"))?;
        Ok(Self {
            adapter,
            rsd,
            rsd_port,
            wifi,
            provider,
            _control: control,
        })
    }

    /// The device's names and iOS version over the link (trusted lockdown through RSD), so a
    /// device first seen on Wi-Fi gets its name too.
    pub async fn info(&mut self) -> Result<Info, String> {
        let mut lockdown = LockdownClient::connect_rsd(&mut self.adapter, &mut self.rsd)
            .await
            .map_err(err("lockdown over RSD"))?;
        Ok(read_info(&mut lockdown).await)
    }

    /// The screen's size in pixels, portrait (lockdown's iTunes domain).
    pub async fn screen(&mut self) -> Option<(u32, u32)> {
        let mut lockdown = LockdownClient::connect_rsd(&mut self.adapter, &mut self.rsd)
            .await
            .ok()?;
        let domain = Some("com.apple.mobile.iTunes");
        let num = |v: Result<plist::Value, _>| {
            let v = v.ok()?;
            v.as_unsigned_integer()
                .or_else(|| v.as_signed_integer().map(|i| i as u64))
        };
        let w = num(lockdown.get_value(Some("ScreenWidth"), domain).await)?;
        let h = num(lockdown.get_value(Some("ScreenHeight"), domain).await)?;
        (w > 0 && h > 0).then_some((w as u32, h as u32))
    }

    pub fn display_offered(&self) -> bool {
        self.rsd.services.contains_key(DISPLAY_SERVICE)
    }

    /// Makes sure the Developer Disk Image is there (pymobiledevice3's order: already there?
    /// then Apple's TSS). `progress` gets a short note before a download-sized step.
    /// Installing needs USB; over Wi-Fi a missing DDI is an error.
    pub async fn ensure_ddi(
        &mut self,
        version: &str,
        mut progress: impl FnMut(&str),
    ) -> Result<(), String> {
        if self.display_offered() {
            return Ok(());
        }
        let kind = Kind::for_version(version).ok_or("iOS 17 or later is needed")?;
        if kind == Kind::Cryptex
            && installed_ddi(&mut self.adapter, &mut self.rsd)
                .await
                .map_err(err("cryptexd"))?
                .is_some()
        {
            return Ok(());
        }
        let Some(provider) = self.provider.as_ref() else {
            return Err("Developer Disk Image missing: connect the cable once".into());
        };
        if !developer_mode(provider).await {
            return Err(DEV_MODE_OFF.into());
        }
        let dirs = ddi::search_dirs(kind);
        let dir = match ddi::find(kind, &dirs) {
            Some(d) => d,
            None => {
                progress("Downloading Developer Disk Image");
                let dest = ddi::cache_dir(kind)
                    .ok_or("Developer Disk Image files not found (no data folder)")?;
                tokio::task::spawn_blocking(move || ddi::download(kind, &dest))
                    .await
                    .map_err(|e| format!("DDI download task: {e}"))??
            }
        };
        progress("Preparing the device (first time)");
        let f = ddi::read(kind, &dir).map_err(|e| format!("read DDI: {e}"))?;
        match kind {
            Kind::Cryptex => {
                let manifest: plist::Dictionary = plist::from_bytes(&f.build_manifest)
                    .map_err(|e| format!("BuildManifest: {e}"))?;
                let identity = idevice::tss::select_cryptex_build_identity(&manifest)
                    .map_err(err("build identity"))?
                    .clone();
                let assets = Cryptex1Assets::from_parts(
                    f.image,
                    f.trustcache,
                    f.cryptex_info,
                    f.root_hash,
                    identity,
                );
                install_ddi(&mut self.adapter, &mut self.rsd, &assets)
                    .await
                    .map_err(err("cryptex install"))?;
            }
            Kind::Personalized => {
                let mut mounter = ImageMounter::connect(provider)
                    .await
                    .map_err(err("image mounter"))?;
                let mut lockdown = LockdownClient::connect(provider)
                    .await
                    .map_err(err("lockdown"))?;
                let ecid = lockdown
                    .get_value(Some("UniqueChipID"), None)
                    .await
                    .ok()
                    .and_then(|v| v.as_unsigned_integer())
                    .ok_or("UniqueChipID")?;
                // pymobiledevice3 checks this first: MountImage on an image that is already
                // mounted (an earlier run, Xcode, another tool) fails with ImageMountFailed (#13).
                if personalized_mounted(&mut mounter).await {
                    log::info!("ddi: a Personalized image is already mounted");
                } else if let Err(e) = mounter
                    .mount_personalized(
                        provider,
                        f.image,
                        f.trustcache,
                        &f.build_manifest,
                        None,
                        ecid,
                    )
                    .await
                {
                    // The device may have mounted it after all; ask on a fresh connection.
                    let mut check = ImageMounter::connect(provider)
                        .await
                        .map_err(err("image mounter"))?;
                    if !personalized_mounted(&mut check).await {
                        return Err(format!("personalized mount: {e:?}"));
                    }
                    log::info!("ddi: mount reported {e:?}, but the image is mounted");
                }
            }
        }
        // The display service appears in a fresh RSD handshake after the install.
        let s = self
            .adapter
            .connect(self.rsd_port)
            .await
            .map_err(|e| format!("RSD reconnect: {e:?}"))?;
        self.rsd = RsdHandshake::new(s).await.map_err(err("RSD handshake"))?;
        if self.display_offered() {
            Ok(())
        } else {
            Err("the screen service is still missing after the Developer Disk Image".into())
        }
    }
}

/// A fake usbmuxd on a Unix socket speaking the plist protocol (16-byte header + XML plist:
/// ListDevices, ReadPairRecord). It covers the device list and Trust states without a phone.
#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::test_env::EnvGuard;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::{UnixListener, UnixStream};

    const TRUSTED: &str = "00008110-000A1B2C3D4E5F60";
    const UNTRUSTED: &str = "00008120-0011223344556677";

    /// PairRecordData as usbmuxd returns it: a plist with the pairing certificates and keys.
    fn pairing_record(udid: &str) -> Vec<u8> {
        let mut d = plist::Dictionary::new();
        d.insert("DeviceCertificate".into(), plist::Value::Data(vec![1, 2, 3]));
        d.insert("HostPrivateKey".into(), plist::Value::Data(vec![4, 5, 6]));
        d.insert("HostCertificate".into(), plist::Value::Data(vec![7, 8, 9]));
        d.insert("RootPrivateKey".into(), plist::Value::Data(vec![10, 11, 12]));
        d.insert("RootCertificate".into(), plist::Value::Data(vec![13, 14, 15]));
        d.insert(
            "SystemBUID".into(),
            "00000000-0000-0000-0000-000000000000".into(),
        );
        d.insert("HostID".into(), "lemrinux-test-host".into());
        d.insert("WiFiMACAddress".into(), "AA:BB:CC:DD:EE:FF".into());
        d.insert("UDID".into(), udid.into());
        let mut bytes = Vec::new();
        plist::to_writer_xml(&mut bytes, &d).unwrap();
        bytes
    }

    async fn read_request(s: &mut UnixStream) -> Option<(plist::Dictionary, [u8; 4])> {
        let mut head = [0u8; 16];
        s.read_exact(&mut head).await.ok()?;
        let size = u32::from_le_bytes(head[..4].try_into().unwrap()) as usize;
        if size < 16 {
            return None;
        }
        let mut body = vec![0u8; size - 16];
        s.read_exact(&mut body).await.ok()?;
        let req: plist::Dictionary = plist::from_bytes(&body).ok()?;
        Some((req, head[12..16].try_into().unwrap()))
    }

    async fn write_reply(s: &mut UnixStream, tag: [u8; 4], dict: plist::Dictionary) {
        let mut body = Vec::new();
        plist::to_writer_xml(&mut body, &dict).unwrap();
        let mut out = Vec::with_capacity(16 + body.len());
        out.extend_from_slice(&((16 + body.len()) as u32).to_le_bytes());
        out.extend_from_slice(&UsbmuxdConnection::XML_PLIST_VERSION.to_le_bytes());
        out.extend_from_slice(&UsbmuxdConnection::PLIST_MESSAGE_TYPE.to_le_bytes());
        out.extend_from_slice(&tag);
        out.extend_from_slice(&body);
        let _ = s.write_all(&out).await;
    }

    /// A fake usbmuxd: answers `devices` and uses `missing_number` as the Number code when a
    /// device has no pair record (ReadPairRecord) or cannot be connected to. The real
    /// daemon's Number for a missing pair record is unconfirmed; idevice 0.1.68 ignores
    /// Number on ReadPairRecord and only looks at `PairRecordData`, so every code is
    /// reported as untrusted.
    async fn handle_client(mut s: UnixStream, devices: Vec<(String, bool)>, missing_number: u32) {
        while let Some((req, tag)) = read_request(&mut s).await {
            let mut res = plist::Dictionary::new();
            res.insert("MessageType".into(), "Result".into());
            match req.get("MessageType").and_then(|v| v.as_string()) {
                Some("ListDevices") => {
                    res.insert("Number".into(), 0u32.into());
                    let mut list = Vec::new();
                    for (i, (udid, _)) in devices.iter().enumerate() {
                        let id = i as u32 + 1;
                        let mut props = plist::Dictionary::new();
                        props.insert("ConnectionType".into(), "USB".into());
                        props.insert("DeviceID".into(), id.into());
                        props.insert("LocationID".into(), 1u32.into());
                        props.insert("ProductID".into(), 4776u32.into());
                        props.insert("SerialNumber".into(), udid.clone().into());
                        let mut dev = plist::Dictionary::new();
                        dev.insert("DeviceID".into(), id.into());
                        dev.insert("MessageType".into(), "Attached".into());
                        dev.insert("Properties".into(), plist::Value::Dictionary(props));
                        list.push(plist::Value::Dictionary(dev));
                    }
                    // A Wi-Fi device on the same daemon: the cable list only takes USB.
                    let mut props = plist::Dictionary::new();
                    props.insert("ConnectionType".into(), "Network".into());
                    props.insert("DeviceID".into(), 99u32.into());
                    props.insert(
                        "NetworkAddress".into(),
                        plist::Value::Data(vec![
                            0x10, 2, 0, 0, 192, 168, 1, 50, 0, 0, 0, 0, 0, 0, 0, 0,
                        ]),
                    );
                    props.insert("SerialNumber".into(), "wifi-only-device".into());
                    let mut dev = plist::Dictionary::new();
                    dev.insert("DeviceID".into(), 99u32.into());
                    dev.insert("MessageType".into(), "Attached".into());
                    dev.insert("Properties".into(), plist::Value::Dictionary(props));
                    list.push(plist::Value::Dictionary(dev));
                    res.insert("DeviceList".into(), plist::Value::Array(list));
                }
                Some("ReadPairRecord") => {
                    let id = req
                        .get("PairRecordID")
                        .and_then(|v| v.as_string())
                        .unwrap_or("");
                    match devices.iter().find(|(u, _)| u == id) {
                        Some((udid, true)) => {
                            res.insert("Number".into(), 0u32.into());
                            res.insert(
                                "PairRecordData".into(),
                                plist::Value::Data(pairing_record(udid)),
                            );
                        }
                        // Untrusted: no pair record stored for this device yet.
                        _ => {
                            res.insert("Number".into(), missing_number.into());
                        }
                    }
                }
                Some("Connect") => {
                    let id = req
                        .get("DeviceID")
                        .and_then(|v| v.as_unsigned_integer())
                        .unwrap_or(0);
                    let trusted = id
                        .checked_sub(1)
                        .and_then(|i| devices.get(i as usize))
                        .filter(|(_, trusted)| *trusted)
                        .is_some();
                    if trusted {
                        res.insert("Number".into(), 0u32.into());
                        write_reply(&mut s, tag, res).await;
                        serve_lockdown(s).await;
                        return;
                    }
                    res.insert("Number".into(), missing_number.into());
                }
                _ => {
                    res.insert("Number".into(), 1u32.into());
                }
            }
            write_reply(&mut s, tag, res).await;
        }
    }

    /// Serves `devices` on `listener` until the task is aborted.
    async fn serve(listener: UnixListener, devices: Vec<(String, bool)>, missing_number: u32) {
        loop {
            let Ok((s, _)) = listener.accept().await else {
                break;
            };
            tokio::spawn(handle_client(s, devices.clone(), missing_number));
        }
    }

    /// After a usbmuxd Connect the socket is a raw lockdown stream (4-byte big-endian length +
    /// XML plist). Enough of lockdownd for `lockdown_probe`: GetValue and StartSession.
    async fn serve_lockdown(mut s: UnixStream) {
        loop {
            let mut head = [0u8; 4];
            if s.read_exact(&mut head).await.is_err() {
                return;
            }
            let mut body = vec![0u8; u32::from_be_bytes(head) as usize];
            if s.read_exact(&mut body).await.is_err() {
                return;
            }
            let Ok(req) = plist::from_bytes::<plist::Dictionary>(&body) else {
                return;
            };
            let request = req
                .get("Request")
                .and_then(|v| v.as_string())
                .unwrap_or("")
                .to_string();
            let mut res = plist::Dictionary::new();
            res.insert("Request".into(), request.clone().into());
            match request.as_str() {
                "GetValue" => {
                    let key = req.get("Key").and_then(|v| v.as_string()).unwrap_or("");
                    let value = match key {
                        "ProductType" => "iPad13,18",
                        "ProductVersion" => "18.0",
                        _ => "",
                    };
                    res.insert("Key".into(), key.into());
                    res.insert("Value".into(), value.into());
                }
                // A pair record exists but this host isn't accepted: the error name must
                // reach the session's message mapping.
                "StartSession" => {
                    res.insert("Error".into(), "InvalidHostID".into());
                }
                _ => {
                    res.insert("Error".into(), "MalformedCommand".into());
                }
            }
            let mut out = Vec::new();
            plist::to_writer_xml(&mut out, &plist::Value::Dictionary(res)).unwrap();
            if s.write_all(&(out.len() as u32).to_be_bytes()).await.is_err() {
                return;
            }
            if s.write_all(&out).await.is_err() {
                return;
            }
        }
    }

    #[test]
    fn transient_probe_errors_get_retried() {
        assert!(transient_probe_error(&format!(
            "{SERVICE_ERR} Connection refused"
        )));
        assert!(transient_probe_error("device: DeviceNotFound"));
        assert!(transient_probe_error("open: NoDevice"));
        assert!(transient_probe_error("resource busy"));
        assert!(transient_probe_error("lockdown: timed out"));
        assert!(!transient_probe_error("InvalidHostID"));
        assert!(!transient_probe_error(crate::usbdirect::trust::NOT_TRUSTED));
    }

    #[test]
    fn probe_retry_delays_back_off_and_cap() {
        let ms = |attempt| retry_delay(attempt).as_millis();
        assert_eq!(ms(1), 300);
        assert_eq!(ms(2), 600);
        assert_eq!(ms(3), 1000);
        assert_eq!(ms(4), 2000);
        assert_eq!(ms(5), 2000);
        assert_eq!(ms(10), 2000);
        assert_eq!(PROBE_BUDGET, std::time::Duration::from_secs(8));
    }

    #[tokio::test]
    async fn usbmux_honors_the_socket_and_reports_trust() {
        let _lock = crate::test_env::lock();
        let base = std::env::temp_dir().join(format!("lemrinux-usbmux-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        let sock = base.join("mux.sock");
        let listener = UnixListener::bind(&sock).unwrap();
        let devices = vec![(TRUSTED.to_string(), true), (UNTRUSTED.to_string(), false)];
        let server = tokio::spawn(serve(listener, devices, 2));

        let _env = EnvGuard::save(&["USBMUXD_SOCKET_ADDRESS"]);
        let path = sock.to_str().unwrap().to_string();
        assert!(!path.contains(':'), "usbmuxd treats a colon as a TCP address");
        std::env::set_var("USBMUXD_SOCKET_ADDRESS", &path);

        // Trusted (pair record present) and untrusted (no pair record yet) USB devices;
        // the Wi-Fi (Network) entry on the same daemon is not a cable device.
        let list = usb_devices().await.unwrap();
        assert_eq!(
            list,
            vec![(TRUSTED.to_string(), true), (UNTRUSTED.to_string(), false)]
        );

        // provider() uses the same env address for the device probe.
        if let Err(e) = provider(TRUSTED).await {
            panic!("provider: {e}");
        }
        assert!(provider("not-a-device").await.is_err());

        // Linux USB Direct trust probe: a device without a pair record is NOT_TRUSTED, for
        // both the dashed UDID usbmuxd lists and the undashed 24-hex serial libusb reads.
        let not_trusted = crate::usbdirect::trust::NOT_TRUSTED;
        assert_eq!(lockdown_probe(UNTRUSTED).await.unwrap_err(), not_trusted);
        assert_eq!(
            lockdown_probe("000081200011223344556677")
                .await
                .unwrap_err(),
            not_trusted
        );
        // A device usbmuxd doesn't list at all keeps its DeviceNotFound error. (Zero budget:
        // DeviceNotFound is transient, so the default probe would wait out its retry budget.)
        let err = lockdown_probe_within("not-a-device", std::time::Duration::ZERO)
            .await
            .unwrap_err();
        assert!(err.contains("DeviceNotFound"), "{err}");
        // Paired device: the pair record loads, lockdown is asked for ProductType and the
        // version, and StartSession is rejected with its error name (the fake daemon stops
        // before the TLS session).
        let err = lockdown_probe(TRUSTED).await.unwrap_err();
        assert!(err.contains("InvalidHostID"), "{err}");
        let err = lockdown_probe("00008110000A1B2C3D4E5F60")
            .await
            .unwrap_err();
        assert!(err.contains("InvalidHostID"), "{err}");

        // No daemon at the configured address: the UI's "service missing" state.
        let missing = base.join("missing.sock");
        std::env::set_var("USBMUXD_SOCKET_ADDRESS", missing.to_str().unwrap());
        let err = usb_devices().await.unwrap_err();
        assert!(err.starts_with(SERVICE_ERR), "{err}");
        let err = usbmux().await.unwrap_err();
        assert!(err.starts_with(SERVICE_ERR), "{err}");

        // An address that does not even parse is reported the same way.
        std::env::set_var("USBMUXD_SOCKET_ADDRESS", "127.0.0.1:not-a-port");
        let err = usbmux().await.unwrap_err();
        assert!(err.starts_with(SERVICE_ERR), "{err}");

        server.abort();
        let _ = std::fs::remove_dir_all(&base);
    }

    /// F-10: whatever Number the daemon answers for a missing pair record, the device is
    /// reported as present but untrusted AND `NOT_TRUSTED` (never paired, never a retry).
    #[tokio::test]
    async fn missing_pair_record_is_untrusted_for_any_daemon_number() {
        let _lock = crate::test_env::lock();
        let base = std::env::temp_dir().join(format!("lemrinux-usbmux-missing-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        let not_trusted = crate::usbdirect::trust::NOT_TRUSTED;
        for code in [0u32, 1, 2, 5] {
            let sock = base.join(format!("mux-{code}.sock"));
            let listener = UnixListener::bind(&sock).unwrap();
            let devices = vec![(UNTRUSTED.to_string(), false)];
            let server = tokio::spawn(serve(listener, devices, code));
            let env = EnvGuard::save(&["USBMUXD_SOCKET_ADDRESS"]);
            std::env::set_var("USBMUXD_SOCKET_ADDRESS", &sock);
            let list = usb_devices().await.unwrap();
            assert_eq!(
                list,
                vec![(UNTRUSTED.to_string(), false)],
                "Number {code}"
            );
            let err = lockdown_probe_within(UNTRUSTED, std::time::Duration::from_secs(1))
                .await
                .unwrap_err();
            assert_eq!(err, not_trusted, "Number {code}");
            drop(env);
            server.abort();
        }
        let _ = std::fs::remove_dir_all(&base);
    }

    /// F-02: usbmuxd can start listening seconds after the device re-enumerates. The probe
    /// keeps retrying through the socket's "connection refused / not found" phase and then
    /// reaches the daemon (here it binds 250 ms after the probe starts).
    #[tokio::test]
    async fn trust_probe_waits_for_a_late_usbmuxd() {
        let _lock = crate::test_env::lock();
        let base = std::env::temp_dir().join(format!("lemrinux-usbmux-late-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        let sock = base.join("mux.sock");
        let _env = EnvGuard::save(&["USBMUXD_SOCKET_ADDRESS"]);
        std::env::set_var("USBMUXD_SOCKET_ADDRESS", &sock);
        let late = sock.clone();
        let server = tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(250)).await;
            let listener = UnixListener::bind(&late).unwrap();
            serve(listener, vec![(TRUSTED.to_string(), true)], 2).await;
        });
        let err = lockdown_probe_within(TRUSTED, std::time::Duration::from_secs(3))
            .await
            .unwrap_err();
        assert!(err.contains("InvalidHostID"), "{err}");
        server.abort();
        let _ = std::fs::remove_dir_all(&base);
    }

    /// F-02: with no retry budget a missing daemon fails at once with the service error.
    #[tokio::test]
    async fn trust_probe_without_budget_fails_at_once() {
        let _lock = crate::test_env::lock();
        let base = std::env::temp_dir().join(format!("lemrinux-usbmux-zero-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        let missing = base.join("missing.sock");
        let _env = EnvGuard::save(&["USBMUXD_SOCKET_ADDRESS"]);
        std::env::set_var("USBMUXD_SOCKET_ADDRESS", &missing);
        let started = std::time::Instant::now();
        let err = lockdown_probe_within(TRUSTED, std::time::Duration::ZERO)
            .await
            .unwrap_err();
        assert!(err.starts_with(SERVICE_ERR), "{err}");
        assert!(
            started.elapsed() < std::time::Duration::from_millis(1000),
            "zero budget waited {:?}",
            started.elapsed()
        );
        let _ = std::fs::remove_dir_all(&base);
    }
}
