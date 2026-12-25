//! Android over Wi-Fi (phase A6, master prompt section 4 "Wireless Mode").
//!
//! Two ways, both through the ADB server's own services:
//!
//! - **TCP/IP from USB** (any Android version): with the cable in,
//!   `tcpip:5555` restarts adbd on the phone in TCP mode; Lemrinux reads the
//!   phone's Wi-Fi address and sends `host:connect:<ip>:5555`. The cable can
//!   then be removed.
//! - **Wireless debugging** (Android 11+): the phone shows an address and a
//!   six-digit code under Developer options › Wireless debugging › Pair
//!   device with pairing code. `host:pair:<code>:<ip>:<port>` pairs once;
//!   `host:connect:<ip>:<port>` (the address on the Wireless debugging
//!   screen) connects.
//!
//! - **QR code** (Android 11+): Lemrinux shows a QR code
//!   `WIFI:T:ADB;S:<name>;P:<password>;;` (the format Android Studio uses).
//!   The phone scans it under Wireless debugging › Pair device with QR code
//!   and then announces `_adb-tls-pairing._tcp` with that name over mDNS.
//!   The ADB server lists it (`host:mdns:services`); Lemrinux pairs with the
//!   password, then connects to the phone's `_adb-tls-connect._tcp` service.
//!
//! The device keeps the same stable identity over Wi-Fi (hardware serial,
//! `identity.rs`), so its settings follow it. No secret is stored by
//! Lemrinux: the pairing key lives in the ADB server's own key store.

use std::io::Read;

use crate::adb::{AdbClient, AdbError, Target};

/// Default port of `adb tcpip`.
pub const TCPIP_PORT: u16 = 5555;

/// `host` and `port` from user input such as `192.168.1.20:37099`.
/// Accepts IPv4 addresses and plain host names; the port is required.
pub fn parse_endpoint(s: &str) -> Option<(String, u16)> {
    let s = s.trim();
    let (host, port) = s.rsplit_once(':')?;
    let port: u16 = port.trim().parse().ok().filter(|p| *p > 0)?;
    let host = host.trim();
    let ok_host = !host.is_empty()
        && host.len() <= 253
        && host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-');
    ok_host.then(|| (host.to_string(), port))
}

/// A pairing code is exactly six digits.
pub fn valid_pair_code(s: &str) -> bool {
    let s = s.trim();
    s.len() == 6 && s.bytes().all(|b| b.is_ascii_digit())
}

/// What the ADB server answered to `host:connect` / `host:pair`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Reply {
    Ok(String),
    Failed(String),
}

/// `host:connect` answers `connected to <ip>:<port>` or `already connected
/// to ...` on success, and a reason (`failed to connect to ...`, `cannot
/// connect to ...`) otherwise; both come with OKAY.
pub fn connect_reply(text: &str) -> Reply {
    let t = text.trim();
    if t.starts_with("connected to") || t.starts_with("already connected to") {
        Reply::Ok(t.to_string())
    } else {
        Reply::Failed(t.to_string())
    }
}

/// `host:pair` answers `Successfully paired to <ip>:<port> [guid=...]` or
/// `Failed: ...`.
pub fn pair_reply(text: &str) -> Reply {
    let t = text.trim();
    if t.starts_with("Successfully paired") {
        Reply::Ok(t.to_string())
    } else {
        Reply::Failed(t.to_string())
    }
}

/// The phone's IPv4 address on Wi-Fi from `ip -f inet addr show wlan0`
/// (`inet 192.168.1.20/24 brd ... scope global wlan0`). Loopback and
/// link-local addresses are ignored.
pub fn wlan_ip(ip_output: &str) -> Option<String> {
    ip_output.lines().find_map(|l| {
        let rest = l.trim().strip_prefix("inet ")?;
        let addr = rest.split(['/', ' ']).next()?;
        usable_ipv4(addr).then(|| addr.to_string())
    })
}

fn usable_ipv4(addr: &str) -> bool {
    let parts: Vec<u8> = addr.split('.').filter_map(|p| p.parse().ok()).collect();
    parts.len() == 4 && parts[0] != 0 && parts[0] != 127 && !(parts[0] == 169 && parts[1] == 254)
}

/// `None` for links that never carry normal Wi-Fi LAN traffic (loopback,
/// VPN, cellular, Wi-Fi Direct, ...); higher scores prefer Wi-Fi interfaces.
fn wifi_iface_score(name: &str) -> Option<i32> {
    let n = name.to_ascii_lowercase();
    if n.is_empty()
        || n == "lo"
        || [
            "tun", "tap", "ppp", "rmnet", "dummy", "sit", "ip6", "docker", "virbr", "p2p",
            "ccmni", "clat", "v4-",
        ]
        .iter()
        .any(|p| n.starts_with(*p))
    {
        return None;
    }
    if ["wlan", "wlp", "wifi", "swlan"]
        .iter()
        .any(|p| n.starts_with(*p))
    {
        Some(2)
    } else if ["eth", "en", "usb", "br", "sw"]
        .iter()
        .any(|p| n.starts_with(*p))
    {
        Some(1)
    } else {
        Some(0)
    }
}

/// The phone's IPv4 address from `ip -4 addr` (all interfaces), when `wlan0`
/// is not the interface that carries Wi-Fi (or does not exist). Prefers Wi-Fi
/// links and skips loopback, link-local, cellular, VPN and Wi-Fi Direct ones.
pub fn wifi_ip_from_all(ip_output: &str) -> Option<String> {
    let mut iface = String::new();
    let mut best: Option<(i32, String)> = None;
    for line in ip_output.lines() {
        if !line.starts_with(' ') && !line.starts_with('\t') {
            if let Some((_, rest)) = line.split_once(": ") {
                let name = rest.split([':', '@']).next().unwrap_or("").trim();
                iface = name.to_string();
            }
            continue;
        }
        let Some(rest) = line.trim_start().strip_prefix("inet ") else {
            continue;
        };
        let Some(addr) = rest.split(['/', ' ']).next() else {
            continue;
        };
        if !usable_ipv4(addr) {
            continue;
        }
        let Some(score) = wifi_iface_score(&iface) else {
            continue;
        };
        if best.as_ref().map_or(true, |(s, _)| score > *s) {
            best = Some((score, addr.to_string()));
        }
    }
    best.map(|(_, addr)| addr)
}

/// `host:mdns:check` answer is usable when it is not empty and not an error.
/// Ubuntu/Mint's apt `adb` was built without mDNS and returns an empty string.
pub fn mdns_check_ok(reply: &str) -> bool {
    let t = reply.trim();
    !t.is_empty() && !t.to_ascii_lowercase().starts_with("error")
}

/// mDNS service type the phone announces after scanning the QR code.
pub const PAIRING_SERVICE: &str = "_adb-tls-pairing";
/// mDNS service type of a phone that accepts wireless debugging connections.
pub const CONNECT_SERVICE: &str = "_adb-tls-connect";
/// Service type browsed over mDNS for QR pairing.
pub const PAIRING_TYPE: &str = "_adb-tls-pairing._tcp";
/// Service type browsed over mDNS for connecting after pairing.
pub const CONNECT_TYPE: &str = "_adb-tls-connect._tcp";

/// One line of `host:mdns:services` (or one resolved built-in mDNS service).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MdnsService {
    pub name: String,
    pub kind: String,
    pub host: String,
    pub port: u16,
}

impl From<crate::mdns::FoundService> for MdnsService {
    fn from(f: crate::mdns::FoundService) -> Self {
        Self {
            name: f.instance,
            kind: f.service_type,
            host: f.host,
            port: f.port,
        }
    }
}

/// Parses `host:mdns:services`: one service per line,
/// `<instance>\t<service type>\t<ipv4>:<port>` (AOSP adb,
/// `mdns_list_discovered_services`).
pub fn parse_mdns_services(text: &str) -> Vec<MdnsService> {
    text.lines()
        .filter_map(|l| {
            let mut f = l.split('\t');
            let (name, kind, addr) = (f.next()?, f.next()?, f.next()?);
            let (host, port) = parse_endpoint(addr)?;
            Some(MdnsService {
                name: name.trim().to_string(),
                kind: kind.trim().to_string(),
                host,
                port,
            })
        })
        .collect()
}

/// The pairing service the phone announced for our QR `name`.
pub fn find_pairing<'a>(list: &'a [MdnsService], name: &str) -> Option<&'a MdnsService> {
    list.iter().find(|s| {
        s.name.eq_ignore_ascii_case(name) && s.kind.starts_with(PAIRING_SERVICE)
    })
}

/// The phone's connect service, found by its address (the instance name
/// differs from the pairing one).
pub fn find_connect<'a>(list: &'a [MdnsService], host: &str) -> Option<&'a MdnsService> {
    list.iter()
        .find(|s| s.host == host && s.kind.starts_with(CONNECT_SERVICE))
}

/// Text of the pairing QR code.
pub fn qr_payload(name: &str, password: &str) -> String {
    format!("WIFI:T:ADB;S:{name};P:{password};;")
}

/// A random token of letters and digits for the QR name and password. It
/// lives for one pairing attempt (about two minutes) on the local network.
pub fn random_token(len: usize) -> String {
    use std::collections::hash_map::RandomState;
    use std::hash::{BuildHasher, Hasher};
    const A: &[u8] = b"abcdefghijkmnpqrstuvwxyz23456789";
    let mut out = String::with_capacity(len);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let mut h = RandomState::new().build_hasher();
    h.write_u128(nanos);
    let mut x = h.finish();
    for i in 0..len {
        if i % 10 == 0 {
            let mut h = RandomState::new().build_hasher();
            h.write_u64(x ^ i as u64);
            x = h.finish();
        }
        out.push(A[(x % A.len() as u64) as usize] as char);
        x /= A.len() as u64;
    }
    out
}

impl AdbClient {
    /// `host:mdns:check`: the server's mDNS backend version, or an empty /
    /// `ERROR:` string when the server was built without mDNS.
    pub fn mdns_check(&self) -> Result<String, AdbError> {
        let out = self.host_query("host:mdns:check")?;
        Ok(String::from_utf8_lossy(&out).trim().to_string())
    }

    /// Services the ADB server found over mDNS (`adb mdns services`).
    pub fn mdns_services(&self) -> Result<Vec<MdnsService>, AdbError> {
        let out = self.host_query("host:mdns:services")?;
        Ok(parse_mdns_services(&String::from_utf8_lossy(&out)))
    }

    /// `adb connect host:port`.
    pub fn connect_device(&self, host: &str, port: u16) -> Result<Reply, AdbError> {
        // A connect to an unreachable address takes the server several seconds.
        let mut slow = self.clone();
        slow.timeout = self.timeout.max(std::time::Duration::from_secs(15));
        let out = slow.host_query(&format!("host:connect:{host}:{port}"))?;
        Ok(connect_reply(&String::from_utf8_lossy(&out)))
    }

    /// `adb pair host:port code` (Android 11+ wireless debugging).
    pub fn pair(&self, host: &str, port: u16, code: &str) -> Result<Reply, AdbError> {
        let mut slow = self.clone();
        slow.timeout = self.timeout.max(std::time::Duration::from_secs(20));
        let out = slow.host_query(&format!("host:pair:{}:{host}:{port}", code.trim()))?;
        Ok(pair_reply(&String::from_utf8_lossy(&out)))
    }

    /// `adb tcpip <port>`: the phone's adbd restarts listening on TCP. The
    /// USB connection drops for a moment.
    pub fn tcpip(&self, target: &Target, port: u16) -> Result<String, AdbError> {
        let s = self.open_service(target, &format!("tcpip:{port}"))?;
        let mut out = String::new();
        let _ = s.take(4096).read_to_string(&mut out);
        Ok(out.trim().to_string())
    }

    /// The phone's Wi-Fi IPv4 address, `None` when it is not on Wi-Fi.
    pub fn wifi_address(&self, target: &Target) -> Result<Option<String>, AdbError> {
        let out = self.shell(target, "ip -f inet addr show wlan0", 16 * 1024)?;
        let text = String::from_utf8_lossy(&out);
        if let Some(ip) = wlan_ip(&text) {
            return Ok(Some(ip));
        }
        // Some phones name the Wi-Fi interface differently: look at all links
        // and prefer a Wi-Fi one.
        let all = self.shell(target, "ip -4 addr", 48 * 1024)?;
        Ok(wifi_ip_from_all(&String::from_utf8_lossy(&all)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mdns_list_and_qr_pairing_lookup() {
        let text = "adb-R58N1-AbCd\t_adb-tls-connect._tcp\t192.168.1.20:41234\n\
                    lemrinux-x7k2p9\t_adb-tls-pairing._tcp.\t192.168.1.20:37099\n\
                    junk line\n";
        let list = parse_mdns_services(text);
        assert_eq!(list.len(), 2);
        let p = find_pairing(&list, "lemrinux-x7k2p9").unwrap();
        assert_eq!((p.host.as_str(), p.port), ("192.168.1.20", 37099));
        assert!(find_pairing(&list, "other").is_none());
        let c = find_connect(&list, &p.host).unwrap();
        assert_eq!(c.port, 41234);
        assert!(parse_mdns_services("").is_empty());
    }

    #[test]
    fn qr_text_and_tokens() {
        assert_eq!(
            qr_payload("lemrinux-ab", "pw12"),
            "WIFI:T:ADB;S:lemrinux-ab;P:pw12;;"
        );
        let a = random_token(12);
        let b = random_token(12);
        assert_eq!(a.len(), 12);
        assert!(a.bytes().all(|c| c.is_ascii_alphanumeric()));
        assert_ne!(a, b);
    }

    #[test]
    fn endpoints_are_parsed_and_checked() {
        assert_eq!(
            parse_endpoint("192.168.1.20:37099"),
            Some(("192.168.1.20".into(), 37099))
        );
        assert_eq!(
            parse_endpoint(" 10.0.0.5 : 5555 "),
            Some(("10.0.0.5".into(), 5555))
        );
        assert_eq!(
            parse_endpoint("phone.local:5555"),
            Some(("phone.local".into(), 5555))
        );
        assert_eq!(parse_endpoint("192.168.1.20"), None);
        assert_eq!(parse_endpoint("192.168.1.20:0"), None);
        assert_eq!(parse_endpoint("192.168.1.20:99999"), None);
        assert_eq!(parse_endpoint(":5555"), None);
        assert_eq!(parse_endpoint("a;reboot:5555"), None);
    }

    #[test]
    fn pair_codes_are_six_digits() {
        assert!(valid_pair_code("123456"));
        assert!(valid_pair_code(" 012345 "));
        assert!(!valid_pair_code("12345"));
        assert!(!valid_pair_code("1234567"));
        assert!(!valid_pair_code("12a456"));
    }

    #[test]
    fn server_replies_are_classified() {
        assert!(matches!(
            connect_reply("connected to 192.168.1.20:5555"),
            Reply::Ok(_)
        ));
        assert!(matches!(
            connect_reply("already connected to 192.168.1.20:5555"),
            Reply::Ok(_)
        ));
        assert!(matches!(
            connect_reply("failed to connect to '192.168.1.20:5555': Connection refused"),
            Reply::Failed(_)
        ));
        assert!(matches!(
            pair_reply("Successfully paired to 192.168.1.20:37099 [guid=adb-X]"),
            Reply::Ok(_)
        ));
        assert!(matches!(
            pair_reply("Failed: Wrong password or connection was dropped."),
            Reply::Failed(_)
        ));
    }

    #[test]
    fn wifi_address_from_ip_output() {
        let out = "\
3: wlan0: <BROADCAST,MULTICAST,UP,LOWER_UP> mtu 1500 qdisc mq state UP group default qlen 3000
    inet 192.168.1.20/24 brd 192.168.1.255 scope global wlan0
       valid_lft forever preferred_lft forever
";
        assert_eq!(wlan_ip(out), Some("192.168.1.20".into()));
        assert_eq!(wlan_ip("Device \"wlan0\" does not exist."), None);
        assert_eq!(wlan_ip("    inet 169.254.3.4/16 scope link wlan0"), None);
        assert_eq!(wlan_ip("    inet 127.0.0.1/8 scope host lo"), None);
    }

    #[test]
    fn connect_and_pair_use_the_host_services() {
        use crate::adb::fake::{frame, FakeAdb};
        use std::collections::HashMap;
        let mut script = HashMap::new();
        script.insert(
            "host:connect:192.168.1.20:5555".to_string(),
            frame("connected to 192.168.1.20:5555"),
        );
        script.insert(
            "host:pair:123456:192.168.1.20:37099".to_string(),
            frame("Successfully paired to 192.168.1.20:37099 [guid=adb-X]"),
        );
        let fake = FakeAdb::start(script);
        let c = fake.client();
        assert!(matches!(
            c.connect_device("192.168.1.20", 5555).unwrap(),
            Reply::Ok(_)
        ));
        assert!(matches!(
            c.pair("192.168.1.20", 37099, "123456").unwrap(),
            Reply::Ok(_)
        ));
    }

    #[test]
    fn mdns_check_distinguishes_built_without_mdns() {
        assert!(mdns_check_ok("mdns daemon version [Openscreen discovery 0.0.0]"));
        assert!(mdns_check_ok("mdns daemon version [350.1.1]"));
        assert!(!mdns_check_ok(""));
        assert!(!mdns_check_ok("   "));
        assert!(!mdns_check_ok("ERROR: mdns discovery disabled"));
        assert!(!mdns_check_ok("error: mdns daemon unavailable"));
    }

    #[test]
    fn built_in_mdns_services_match_the_adb_server_format() {
        let found = crate::mdns::FoundService {
            instance: "lemrinux-x7k2p9".into(),
            service_type: "_adb-tls-pairing._tcp.".into(),
            host: "192.168.1.20".into(),
            port: 37099,
        };
        let list = vec![MdnsService::from(found)];
        let p = find_pairing(&list, "Lemrinux-X7K2P9").unwrap();
        assert_eq!((p.host.as_str(), p.port), ("192.168.1.20", 37099));
        assert!(find_pairing(&list, "lemrinux-other").is_none());
    }

    #[test]
    fn wifi_address_falls_back_to_all_interfaces() {
        let out = "\
1: lo: <LOOPBACK,UP,LOWER_UP> mtu 65536 qdisc noqueue state UNKNOWN group default qlen 1000
    inet 127.0.0.1/8 scope host lo
       valid_lft forever preferred_lft forever
2: rmnet_data0: <BROADCAST,MULTICAST,UP,LOWER_UP> mtu 1500 qdisc mq state UP group default qlen 1000
    inet 10.20.30.40/30 brd 10.20.30.43 scope global rmnet_data0
3: swlan0: <BROADCAST,MULTICAST,UP,LOWER_UP> mtu 1500 qdisc mq state UP group default qlen 3000
    inet 192.168.1.44/24 brd 192.168.1.255 scope global swlan0
       valid_lft forever preferred_lft forever
4: p2p0: <BROADCAST,MULTICAST,UP,LOWER_UP> mtu 1500 qdisc mq state UP group default qlen 3000
    inet 192.168.49.1/24 brd 192.168.49.255 scope global p2p0
";
        assert_eq!(wifi_ip_from_all(out), Some("192.168.1.44".into()));
        assert_eq!(wifi_ip_from_all(""), None);
        // Only cellular / VPN / link-local links: not on Wi-Fi.
        let no_wifi = "\
2: rmnet_data0: <UP> mtu 1500
    inet 10.20.30.40/30 scope global rmnet_data0
3: tun0: <UP> mtu 1500
    inet 10.8.0.2/24 scope global tun0
4: wlan0: <UP> mtu 1500
    inet 169.254.3.4/16 scope link wlan0
";
        assert_eq!(wifi_ip_from_all(no_wifi), None);
    }

    #[test]
    fn mdns_check_and_services_use_the_host_protocol() {
        use crate::adb::fake::{frame, FakeAdb};
        use std::collections::HashMap;
        let mut script = HashMap::new();
        script.insert("host:mdns:check".to_string(), frame("mdns daemon version [test]"));
        script.insert(
            "host:mdns:services".to_string(),
            frame("lemrinux-x7k2p9\t_adb-tls-pairing._tcp.\t192.168.1.20:37099\n"),
        );
        let fake = FakeAdb::start(script);
        let c = fake.client();
        let check = c.mdns_check().unwrap();
        assert!(mdns_check_ok(&check));
        let list = c.mdns_services().unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].port, 37099);
    }
}
