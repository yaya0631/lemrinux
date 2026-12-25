//! Small built-in multicast DNS browser for Android wireless debugging.
//!
//! The ADB server normally does mDNS discovery itself (`host:mdns:services`),
//! but some Linux distributions build `adb` without an mDNS backend: Ubuntu
//! and Linux Mint's apt `adb` returns an empty list for every query. When
//! that happens Lemrinux queries the phone's `_adb-tls-pairing._tcp` and
//! `_adb-tls-connect._tcp` services directly.
//!
//! The browser sends ordinary DNS queries from an ephemeral UDP port to
//! `224.0.0.251:5353`. Responders treat those as legacy unicast queries
//! (RFC 6762 section 6.7) and send the answer directly to the sender, so no
//! multicast group membership or socket options are needed. Only `A`, `PTR`,
//! `SRV` and `TXT` records are understood; everything else is skipped.

use std::io;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket};
use std::sync::atomic::{AtomicU16, Ordering};
use std::time::{Duration, Instant};

/// IPv4 multicast address mDNS uses.
pub const MDNS_GROUP: Ipv4Addr = Ipv4Addr::new(224, 0, 0, 251);
/// UDP port mDNS uses.
pub const MDNS_PORT: u16 = 5353;

const TYPE_A: u16 = 1;
const TYPE_PTR: u16 = 12;
const TYPE_TXT: u16 = 16;
const TYPE_SRV: u16 = 33;
const CLASS_IN: u16 = 1;
const FLAG_RESPONSE: u16 = 0x8000;
const MAX_NAME_LEN: usize = 255;
const MAX_JUMPS: usize = 32;
const DEFAULT_WINDOW: Duration = Duration::from_millis(500);

/// One DNS question.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Question {
    pub name: String,
    pub qtype: u16,
}

/// Record data we understand; other types are skipped.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RData {
    A(Ipv4Addr),
    Ptr(String),
    Srv {
        priority: u16,
        weight: u16,
        port: u16,
        target: String,
    },
    Txt(Vec<u8>),
    Other,
}

/// One resource record of a parsed message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Record {
    pub name: String,
    pub rtype: u16,
    /// Class without the cache-flush bit.
    pub class: u16,
    pub ttl: u32,
    pub data: RData,
}

/// A parsed DNS message (query or response).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Message {
    pub id: u16,
    pub flags: u16,
    pub questions: Vec<Question>,
    pub records: Vec<Record>,
}

impl Message {
    pub fn is_response(&self) -> bool {
        self.flags & FLAG_RESPONSE != 0
    }
}

/// A resolved mDNS service instance.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FoundService {
    /// Instance label, e.g. `lemrinux-x7k2p9` or `adb-R58N1-AbCd`.
    pub instance: String,
    /// Service type as adb prints it, e.g. `_adb-tls-pairing._tcp.`.
    pub service_type: String,
    /// IPv4 address as a dotted string, e.g. `192.168.1.20`.
    pub host: String,
    pub port: u16,
}

/// Writes a DNS name (`a.b.local`) in wire format; labels are separated by
/// dots and a trailing dot is ignored. Returns false for invalid names.
pub fn encode_name(out: &mut Vec<u8>, name: &str) -> bool {
    let name = name.trim().trim_end_matches('.');
    if name.is_empty() {
        out.push(0);
        return true;
    }
    if name.len() > 253 {
        return false;
    }
    for label in name.split('.') {
        let b = label.as_bytes();
        if b.is_empty() || b.len() > 63 {
            return false;
        }
        out.push(b.len() as u8);
        out.extend_from_slice(b);
    }
    out.push(0);
    true
}

/// Decodes a DNS name at `start`, following compression pointers. Returns
/// the name and the offset right after it in the original stream.
pub fn decode_name(buf: &[u8], start: usize) -> Option<(String, usize)> {
    let mut labels: Vec<String> = Vec::new();
    let mut pos = start;
    let mut after: Option<usize> = None;
    let mut jumps = 0usize;
    let mut wire_len = 0usize;
    loop {
        let len = *buf.get(pos)?;
        match len & 0xC0 {
            0xC0 => {
                let lo = *buf.get(pos.checked_add(1)?)?;
                if after.is_none() {
                    after = Some(pos + 2);
                }
                jumps += 1;
                if jumps > MAX_JUMPS {
                    return None;
                }
                pos = (((len as usize) & 0x3F) << 8) | lo as usize;
                if pos >= buf.len() {
                    return None;
                }
            }
            0x00 => {
                pos += 1;
                if len == 0 {
                    break;
                }
                let n = len as usize;
                let end = pos.checked_add(n)?;
                let label = buf.get(pos..end)?;
                wire_len = wire_len.checked_add(n + 1)?;
                if wire_len > MAX_NAME_LEN || labels.len() >= 127 {
                    return None;
                }
                labels.push(String::from_utf8_lossy(label).into_owned());
                pos = end;
            }
            _ => return None,
        }
    }
    Some((labels.join("."), after.unwrap_or(pos)))
}

/// Builds a standard DNS query packet. Sent from an ephemeral UDP port it is
/// a legacy unicast mDNS query.
pub fn build_query(id: u16, questions: &[Question]) -> Option<Vec<u8>> {
    if questions.is_empty() || questions.len() > u16::MAX as usize {
        return None;
    }
    let mut out = Vec::with_capacity(12 + questions.len() * 32);
    out.extend_from_slice(&id.to_be_bytes());
    out.extend_from_slice(&0u16.to_be_bytes()); // standard query
    out.extend_from_slice(&(questions.len() as u16).to_be_bytes());
    out.extend_from_slice(&0u16.to_be_bytes()); // answers
    out.extend_from_slice(&0u16.to_be_bytes()); // authority
    out.extend_from_slice(&0u16.to_be_bytes()); // additional
    for q in questions {
        if !encode_name(&mut out, &q.name) {
            return None;
        }
        out.extend_from_slice(&q.qtype.to_be_bytes());
        out.extend_from_slice(&CLASS_IN.to_be_bytes());
    }
    Some(out)
}

fn be16(buf: &[u8], at: usize) -> Option<u16> {
    let b = buf.get(at..at.checked_add(2)?)?;
    Some(u16::from_be_bytes([b[0], b[1]]))
}

fn be32(buf: &[u8], at: usize) -> Option<u32> {
    let b = buf.get(at..at.checked_add(4)?)?;
    Some(u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
}

/// Parses a DNS message; malformed or truncated packets return `None`.
pub fn parse_message(buf: &[u8]) -> Option<Message> {
    if buf.len() < 12 {
        return None;
    }
    let id = be16(buf, 0)?;
    let flags = be16(buf, 2)?;
    let qd = be16(buf, 4)? as usize;
    let an = be16(buf, 6)? as usize;
    let ns = be16(buf, 8)? as usize;
    let ar = be16(buf, 10)? as usize;
    let total = an.checked_add(ns)?.checked_add(ar)?;
    if total > 1024 {
        return None;
    }
    let mut pos = 12usize;
    let mut questions = Vec::with_capacity(qd.min(64));
    for _ in 0..qd {
        let (name, next) = decode_name(buf, pos)?;
        let qtype = be16(buf, next)?;
        let _qclass = be16(buf, next + 2)?;
        pos = next.checked_add(4)?;
        if pos > buf.len() {
            return None;
        }
        if questions.len() < 64 {
            questions.push(Question { name, qtype });
        }
    }
    let mut records = Vec::with_capacity(total);
    for _ in 0..total {
        let (name, next) = decode_name(buf, pos)?;
        let rtype = be16(buf, next)?;
        let class_raw = be16(buf, next + 2)?;
        let ttl = be32(buf, next + 4)?;
        let rdlen = be16(buf, next + 8)? as usize;
        let rstart = next.checked_add(10)?;
        let rend = rstart.checked_add(rdlen)?;
        if rend > buf.len() {
            return None;
        }
        let class = class_raw & 0x7FFF;
        let data = match rtype {
            TYPE_A if rdlen == 4 => {
                let b = buf.get(rstart..rend)?;
                RData::A(Ipv4Addr::new(b[0], b[1], b[2], b[3]))
            }
            TYPE_PTR => {
                let (target, consumed) = decode_name(buf, rstart)?;
                if consumed > rend {
                    return None;
                }
                RData::Ptr(target)
            }
            TYPE_SRV if rdlen >= 7 => {
                let priority = be16(buf, rstart)?;
                let weight = be16(buf, rstart + 2)?;
                let port = be16(buf, rstart + 4)?;
                let (target, consumed) = decode_name(buf, rstart + 6)?;
                if consumed > rend {
                    return None;
                }
                RData::Srv {
                    priority,
                    weight,
                    port,
                    target,
                }
            }
            TYPE_TXT => RData::Txt(buf.get(rstart..rend)?.to_vec()),
            _ => RData::Other,
        };
        records.push(Record {
            name,
            rtype,
            class,
            ttl,
            data,
        });
        pos = rend;
    }
    Some(Message {
        id,
        flags,
        questions,
        records,
    })
}

fn eq_name(a: &str, b: &str) -> bool {
    a.trim_end_matches('.')
        .eq_ignore_ascii_case(b.trim_end_matches('.'))
}

/// `s` without `suffix` (case-insensitive, trailing dots on `s` ignored).
fn strip_suffix_ci<'a>(s: &'a str, suffix: &str) -> Option<&'a str> {
    let s = s.trim_end_matches('.');
    let sb = s.as_bytes();
    let suffix = suffix.as_bytes();
    if sb.len() < suffix.len() {
        return None;
    }
    let cut = sb.len() - suffix.len();
    if !sb[cut..].eq_ignore_ascii_case(suffix) {
        return None;
    }
    s.get(..cut)
}

fn ptr_instances(records: &[Record], service_fqdn: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for r in records {
        if r.class != CLASS_IN || r.rtype != TYPE_PTR {
            continue;
        }
        let RData::Ptr(target) = &r.data else {
            continue;
        };
        if !eq_name(&r.name, service_fqdn) {
            continue;
        }
        if !out.iter().any(|n| eq_name(n, target)) {
            out.push(target.clone());
        }
    }
    out
}

fn srv_for(records: &[Record], name: &str) -> Option<(String, u16, u16, u16)> {
    for r in records {
        if r.class != CLASS_IN || r.rtype != TYPE_SRV || !eq_name(&r.name, name) {
            continue;
        }
        if let RData::Srv {
            priority,
            weight,
            port,
            target,
        } = &r.data
        {
            return Some((target.clone(), *port, *priority, *weight));
        }
    }
    None
}

fn a_for(records: &[Record], name: &str) -> Option<Ipv4Addr> {
    records.iter().find_map(|r| {
        if r.class != CLASS_IN || r.rtype != TYPE_A || !eq_name(&r.name, name) {
            return None;
        }
        match &r.data {
            RData::A(ip) => Some(*ip),
            _ => None,
        }
    })
}

/// A minimal mDNS browser using legacy unicast queries.
pub struct MdnsClient {
    target: SocketAddr,
    window: Duration,
}

impl Default for MdnsClient {
    fn default() -> Self {
        Self {
            target: SocketAddr::V4(SocketAddrV4::new(MDNS_GROUP, MDNS_PORT)),
            window: DEFAULT_WINDOW,
        }
    }
}

impl MdnsClient {
    pub fn new() -> Self {
        Self::default()
    }

    fn next_id() -> u16 {
        static NEXT: AtomicU16 = AtomicU16::new(0x4d2d);
        loop {
            let n = NEXT.fetch_add(1, Ordering::Relaxed);
            if n != 0 {
                return n;
            }
        }
    }

    /// Sends `questions` and collects records from every response that
    /// arrives within `window`.
    fn exchange(
        &self,
        sock: &UdpSocket,
        questions: &[Question],
        window: Duration,
    ) -> Result<Vec<Record>, String> {
        if questions.is_empty() {
            return Ok(Vec::new());
        }
        let id = Self::next_id();
        let packet =
            build_query(id, questions).ok_or_else(|| "mDNS query too long".to_string())?;
        sock.send_to(&packet, self.target)
            .map_err(|e| format!("mDNS send: {e}"))?;
        let deadline = Instant::now() + window;
        let mut out = Vec::new();
        let mut buf = [0u8; 9000];
        loop {
            let now = Instant::now();
            if now >= deadline {
                break;
            }
            let timeout = (deadline - now).min(Duration::from_millis(200));
            if sock.set_read_timeout(Some(timeout)).is_err() {
                break;
            }
            match sock.recv_from(&mut buf) {
                Ok((n, _from)) => {
                    let Some(msg) = parse_message(&buf[..n]) else {
                        continue;
                    };
                    if !msg.is_response() {
                        continue;
                    }
                    if msg.id != 0 && msg.id != id {
                        continue;
                    }
                    out.extend(msg.records);
                }
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                    ) =>
                {
                    continue;
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(_) => break,
            }
        }
        Ok(out)
    }

    /// Browses `service` (e.g. `_adb-tls-pairing._tcp`; the `.local` domain is
    /// added) and resolves every instance's SRV and A records.
    pub fn browse(&self, service: &str) -> Result<Vec<FoundService>, String> {
        let base = service.trim().trim_end_matches('.');
        let base = base.strip_suffix(".local").unwrap_or(base);
        if base.is_empty() {
            return Ok(Vec::new());
        }
        let service_fqdn = format!("{base}.local");
        let suffix = format!(".{service_fqdn}");
        let sock = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))
            .map_err(|e| format!("mDNS socket: {e}"))?;
        let browse_q = [Question {
            name: service_fqdn.clone(),
            qtype: TYPE_PTR,
        }];
        let mut records = self.exchange(&sock, &browse_q, self.window)?;
        let follow = self.window.min(Duration::from_millis(400));

        let instances = ptr_instances(&records, &service_fqdn);
        let missing_srv: Vec<String> = instances
            .iter()
            .filter(|inst| srv_for(&records, inst).is_none())
            .cloned()
            .collect();
        if !missing_srv.is_empty() {
            let qs: Vec<Question> = missing_srv
                .iter()
                .map(|name| Question {
                    name: name.clone(),
                    qtype: TYPE_SRV,
                })
                .collect();
            if let Ok(more) = self.exchange(&sock, &qs, follow) {
                records.extend(more);
            }
        }

        let mut missing_a: Vec<String> = Vec::new();
        for inst in &instances {
            if let Some((target, _port, _, _)) = srv_for(&records, inst) {
                if a_for(&records, &target).is_none()
                    && !missing_a.iter().any(|h| eq_name(h, &target))
                {
                    missing_a.push(target);
                }
            }
        }
        if !missing_a.is_empty() {
            let qs: Vec<Question> = missing_a
                .iter()
                .map(|name| Question {
                    name: name.clone(),
                    qtype: TYPE_A,
                })
                .collect();
            if let Ok(more) = self.exchange(&sock, &qs, follow) {
                records.extend(more);
            }
        }

        let mut out: Vec<FoundService> = Vec::new();
        for inst in &instances {
            let Some((target, port, _, _)) = srv_for(&records, inst) else {
                continue;
            };
            if port == 0 {
                continue;
            }
            let Some(ip) = a_for(&records, &target) else {
                continue;
            };
            let Some(short) = strip_suffix_ci(inst, &suffix) else {
                continue;
            };
            let instance = short.trim_end_matches('.').to_string();
            if instance.is_empty() {
                continue;
            }
            let svc = FoundService {
                instance,
                service_type: format!("{base}."),
                host: ip.to_string(),
                port,
            };
            if !out.contains(&svc) {
                out.push(svc);
            }
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn encoded(name: &str) -> Vec<u8> {
        let mut v = Vec::new();
        assert!(encode_name(&mut v, name));
        v
    }

    struct Rr {
        name: String,
        rtype: u16,
        class: u16,
        ttl: u32,
        rdata: Vec<u8>,
    }

    fn rr(name: &str, rtype: u16, rdata: Vec<u8>) -> Rr {
        Rr {
            name: name.to_string(),
            rtype,
            class: CLASS_IN,
            ttl: 10,
            rdata,
        }
    }

    fn response_packet(id: u16, answers: &[Rr], additionals: &[Rr]) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(&id.to_be_bytes());
        out.extend_from_slice(&0x8400u16.to_be_bytes());
        out.extend_from_slice(&0u16.to_be_bytes());
        out.extend_from_slice(&(answers.len() as u16).to_be_bytes());
        out.extend_from_slice(&0u16.to_be_bytes());
        out.extend_from_slice(&(additionals.len() as u16).to_be_bytes());
        for r in answers.iter().chain(additionals) {
            out.extend_from_slice(&encoded(&r.name));
            out.extend_from_slice(&r.rtype.to_be_bytes());
            out.extend_from_slice(&r.class.to_be_bytes());
            out.extend_from_slice(&r.ttl.to_be_bytes());
            out.extend_from_slice(&(r.rdata.len() as u16).to_be_bytes());
            out.extend_from_slice(&r.rdata);
        }
        out
    }

    fn srv_rdata(port: u16, target: &str) -> Vec<u8> {
        let mut v = vec![0, 0, 0, 0];
        v.extend_from_slice(&port.to_be_bytes());
        v.extend_from_slice(&encoded(target));
        v
    }

    #[test]
    fn names_round_trip_with_and_without_pointers() {
        let mut buf = Vec::new();
        assert!(encode_name(&mut buf, "_adb-tls-pairing._tcp.local"));
        assert_eq!(
            decode_name(&buf, 0),
            Some(("_adb-tls-pairing._tcp.local".to_string(), buf.len()))
        );
        let at = buf.len();
        buf.extend_from_slice(&[0xC0, 0x00]);
        assert_eq!(
            decode_name(&buf, at),
            Some(("_adb-tls-pairing._tcp.local".to_string(), at + 2))
        );
        // A pointer loop is rejected instead of spinning.
        assert_eq!(decode_name(&[0xC0, 0x00], 0), None);
        // Truncated and invalid names are rejected.
        assert_eq!(decode_name(&[0x03, b'a', b'b'], 0), None);
        assert_eq!(decode_name(&[], 0), None);
        assert!(!encode_name(&mut Vec::new(), "a..b"));
        assert!(!encode_name(&mut Vec::new(), &"x".repeat(64)));
        assert!(!encode_name(&mut Vec::new(), &format!("{}.com", "x".repeat(260))));
    }

    #[test]
    fn query_packet_has_one_ptr_question() {
        let q = [Question {
            name: "_adb-tls-connect._tcp.local".into(),
            qtype: TYPE_PTR,
        }];
        let pkt = build_query(0x1234, &q).unwrap();
        assert_eq!(&pkt[..2], &[0x12, 0x34]);
        assert_eq!(&pkt[2..4], &[0, 0]);
        assert_eq!(&pkt[4..6], &[0, 1]);
        assert_eq!(&pkt[6..12], &[0; 6]);
        let (name, next) = decode_name(&pkt, 12).unwrap();
        assert_eq!(name, "_adb-tls-connect._tcp.local");
        assert_eq!(&pkt[next..next + 2], &[0, 12]);
        assert_eq!(&pkt[next + 2..next + 4], &[0, 1]);
        assert_eq!(next + 4, pkt.len());
        assert!(build_query(1, &[]).is_none());
    }

    #[test]
    fn parses_compressed_legacy_response() {
        let question = "_adb-tls-pairing._tcp.local";
        let mut msg = Vec::new();
        msg.extend_from_slice(&0x1234u16.to_be_bytes());
        msg.extend_from_slice(&0x8400u16.to_be_bytes());
        msg.extend_from_slice(&1u16.to_be_bytes());
        msg.extend_from_slice(&1u16.to_be_bytes());
        msg.extend_from_slice(&0u16.to_be_bytes());
        msg.extend_from_slice(&3u16.to_be_bytes());
        let qname = msg.len();
        assert_eq!(qname, 12);
        msg.extend_from_slice(&encoded(question));
        msg.extend_from_slice(&TYPE_PTR.to_be_bytes());
        msg.extend_from_slice(&CLASS_IN.to_be_bytes());

        // PTR answer: name points at the question, data is an instance label
        // followed by a pointer to the service name in the question.
        let answer_at = msg.len();
        let mut ptr_rdata = vec![15];
        ptr_rdata.extend_from_slice(b"lemrinux-x7k2p9");
        ptr_rdata.push(0xC0);
        ptr_rdata.push(qname as u8);
        let inst_at = answer_at + 2 + 10;
        msg.extend_from_slice(&[0xC0, qname as u8]);
        msg.extend_from_slice(&TYPE_PTR.to_be_bytes());
        msg.extend_from_slice(&CLASS_IN.to_be_bytes());
        msg.extend_from_slice(&10u32.to_be_bytes());
        msg.extend_from_slice(&(ptr_rdata.len() as u16).to_be_bytes());
        msg.extend_from_slice(&ptr_rdata);
        assert_eq!(msg.len(), inst_at + ptr_rdata.len());

        // SRV addition: name points at the PTR's instance name, target is
        // written out uncompressed.
        let srv_at = msg.len();
        let mut srv_rdata = vec![0, 0, 0, 0];
        srv_rdata.extend_from_slice(&37099u16.to_be_bytes());
        srv_rdata.extend_from_slice(&encoded("phone.local"));
        let target_at = srv_at + 12 + 6;
        msg.extend_from_slice(&[0xC0, inst_at as u8]);
        msg.extend_from_slice(&TYPE_SRV.to_be_bytes());
        msg.extend_from_slice(&CLASS_IN.to_be_bytes());
        msg.extend_from_slice(&120u32.to_be_bytes());
        msg.extend_from_slice(&(srv_rdata.len() as u16).to_be_bytes());
        msg.extend_from_slice(&srv_rdata);
        assert_eq!(msg.len(), srv_at + 12 + srv_rdata.len());

        // TXT addition: name points at the instance.
        msg.extend_from_slice(&[0xC0, inst_at as u8]);
        msg.extend_from_slice(&TYPE_TXT.to_be_bytes());
        msg.extend_from_slice(&CLASS_IN.to_be_bytes());
        msg.extend_from_slice(&120u32.to_be_bytes());
        let txt = [9u8, b'v', b'e', b'r', b's', b'i', b'o', b'n', b'=', b'1'];
        msg.extend_from_slice(&(txt.len() as u16).to_be_bytes());
        msg.extend_from_slice(&txt);

        // A addition: name points at the SRV target, cache-flush bit set.
        msg.extend_from_slice(&[0xC0, target_at as u8]);
        msg.extend_from_slice(&TYPE_A.to_be_bytes());
        msg.extend_from_slice(&0x8001u16.to_be_bytes());
        msg.extend_from_slice(&120u32.to_be_bytes());
        msg.extend_from_slice(&4u16.to_be_bytes());
        msg.extend_from_slice(&[192, 168, 1, 20]);

        let m = parse_message(&msg).unwrap();
        assert!(m.is_response());
        assert_eq!(m.id, 0x1234);
        assert_eq!(
            m.questions,
            vec![Question {
                name: question.into(),
                qtype: TYPE_PTR
            }]
        );
        assert_eq!(m.records.len(), 4);
        assert_eq!(
            m.records[0].data,
            RData::Ptr("lemrinux-x7k2p9._adb-tls-pairing._tcp.local".into())
        );
        match &m.records[1].data {
            RData::Srv { port, target, .. } => {
                assert_eq!(*port, 37099);
                assert_eq!(target, "phone.local");
            }
            other => panic!("unexpected {other:?}"),
        }
        assert_eq!(m.records[2].data, RData::Txt(txt.to_vec()));
        assert_eq!(m.records[3].class, 1);
        assert_eq!(m.records[3].data, RData::A(Ipv4Addr::new(192, 168, 1, 20)));

        // Every prefix parses or fails cleanly, never panics.
        for n in 0..msg.len() {
            let _ = parse_message(&msg[..n]);
        }
    }

    #[test]
    fn malformed_packets_are_rejected() {
        assert!(parse_message(&[]).is_none());
        assert!(parse_message(&[0u8; 11]).is_none());
        // A header alone is a valid empty response.
        let header = |records: u16| -> Vec<u8> {
            let mut v = vec![0, 1, 0x84, 0, 0, 0];
            v.extend_from_slice(&records.to_be_bytes());
            v.extend_from_slice(&[0, 0, 0, 0]);
            v
        };
        assert!(parse_message(&header(0)).is_some());
        // A record count with no record bytes is rejected.
        assert!(parse_message(&header(1)).is_none());
        // A record that stops after its name is rejected.
        let mut cut_name = header(1);
        cut_name.extend_from_slice(&[1, b'x', 0]);
        assert!(parse_message(&cut_name).is_none());
        // A record whose rdata is shorter than its length field is rejected.
        let mut cut_rdata = header(1);
        cut_rdata.extend_from_slice(&[1, b'x', 0]);
        cut_rdata.extend_from_slice(&TYPE_A.to_be_bytes());
        cut_rdata.extend_from_slice(&CLASS_IN.to_be_bytes());
        cut_rdata.extend_from_slice(&10u32.to_be_bytes());
        cut_rdata.extend_from_slice(&4u16.to_be_bytes());
        cut_rdata.extend_from_slice(&[192, 168]);
        assert!(parse_message(&cut_rdata).is_none());
        // A name pointer to itself is rejected instead of looping.
        let mut looped = header(1);
        looped.extend_from_slice(&[0xC0, 0x0C]);
        looped.extend_from_slice(&TYPE_A.to_be_bytes());
        looped.extend_from_slice(&CLASS_IN.to_be_bytes());
        looped.extend_from_slice(&10u32.to_be_bytes());
        looped.extend_from_slice(&4u16.to_be_bytes());
        looped.extend_from_slice(&[192, 168, 1, 20]);
        assert!(parse_message(&looped).is_none());
        // A SRV whose target name runs past its declared rdata is rejected.
        let mut bad_srv = header(1);
        bad_srv.extend_from_slice(&[1, b'x', 0]);
        bad_srv.extend_from_slice(&TYPE_SRV.to_be_bytes());
        bad_srv.extend_from_slice(&CLASS_IN.to_be_bytes());
        bad_srv.extend_from_slice(&10u32.to_be_bytes());
        bad_srv.extend_from_slice(&7u16.to_be_bytes());
        bad_srv.extend_from_slice(&[0, 0, 0, 0, 0, 1, 1]); // port 1, truncated target label
        assert!(parse_message(&bad_srv).is_none());
    }

    #[test]
    fn browse_reads_unicast_response_with_additional_records() {
        let responder = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let addr = responder.local_addr().unwrap();
        let handle = std::thread::spawn(move || {
            let mut buf = [0u8; 2048];
            let (n, from) = responder.recv_from(&mut buf).unwrap();
            let q = parse_message(&buf[..n]).unwrap();
            assert!(!q.is_response());
            assert_eq!(
                q.questions,
                vec![Question {
                    name: "_adb-tls-pairing._tcp.local".into(),
                    qtype: TYPE_PTR
                }]
            );
            let inst = "lemrinux-abcd1234._adb-tls-pairing._tcp.local";
            let reply = response_packet(
                q.id,
                &[rr(
                    "_adb-tls-pairing._tcp.local",
                    TYPE_PTR,
                    encoded(inst),
                )],
                &[
                    rr(inst, TYPE_SRV, srv_rdata(37099, "phone.local")),
                    rr(inst, TYPE_TXT, vec![0]),
                    rr("phone.local", TYPE_A, vec![192, 168, 1, 20]),
                ],
            );
            responder.send_to(&reply, from).unwrap();
        });
        let client = MdnsClient {
            target: addr,
            window: Duration::from_millis(300),
        };
        let found = client.browse("_adb-tls-pairing._tcp").unwrap();
        handle.join().unwrap();
        assert_eq!(
            found,
            vec![FoundService {
                instance: "lemrinux-abcd1234".into(),
                service_type: "_adb-tls-pairing._tcp.".into(),
                host: "192.168.1.20".into(),
                port: 37099,
            }]
        );
    }

    #[test]
    fn browse_resolves_missing_srv_and_a_records() {
        let responder = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let addr = responder.local_addr().unwrap();
        let handle = std::thread::spawn(move || {
            let mut buf = [0u8; 2048];
            let inst = "adb-R58N1-AbCd._adb-tls-connect._tcp.local";
            for _ in 0..3 {
                let (n, from) = responder.recv_from(&mut buf).unwrap();
                let q = parse_message(&buf[..n]).unwrap();
                let qq = &q.questions[0];
                let reply = match qq.qtype {
                    TYPE_PTR => {
                        assert_eq!(qq.name, "_adb-tls-connect._tcp.local");
                        response_packet(
                            q.id,
                            &[rr(
                                "_adb-tls-connect._tcp.local",
                                TYPE_PTR,
                                encoded(inst),
                            )],
                            &[],
                        )
                    }
                    TYPE_SRV => {
                        assert_eq!(qq.name, inst);
                        response_packet(
                            q.id,
                            &[rr(inst, TYPE_SRV, srv_rdata(41234, "phone.local"))],
                            &[],
                        )
                    }
                    TYPE_A => {
                        assert_eq!(qq.name, "phone.local");
                        response_packet(
                            q.id,
                            &[rr("phone.local", TYPE_A, vec![192, 168, 1, 20])],
                            &[],
                        )
                    }
                    other => panic!("unexpected question type {other}"),
                };
                responder.send_to(&reply, from).unwrap();
            }
        });
        let client = MdnsClient {
            target: addr,
            window: Duration::from_millis(300),
        };
        let found = client.browse("_adb-tls-connect._tcp.local").unwrap();
        handle.join().unwrap();
        assert_eq!(
            found,
            vec![FoundService {
                instance: "adb-R58N1-AbCd".into(),
                service_type: "_adb-tls-connect._tcp.".into(),
                host: "192.168.1.20".into(),
                port: 41234,
            }]
        );
    }

    #[test]
    fn suffix_and_name_matching() {
        assert_eq!(
            strip_suffix_ci(
                "lemrinux-x7k2p9._adb-tls-pairing._tcp.local",
                "._adb-tls-pairing._tcp.local"
            ),
            Some("lemrinux-x7k2p9")
        );
        assert_eq!(
            strip_suffix_ci(
                "Lemrinux-X._ADB-TLS-Pairing._TCP.LOCAL.",
                "._adb-tls-pairing._tcp.local"
            ),
            Some("Lemrinux-X")
        );
        assert_eq!(
            strip_suffix_ci("other._adb-tls-pairing._tcp.local", "._adb-tls-connect._tcp.local"),
            None
        );
        assert!(eq_name("Phone.Local.", "phone.local"));
        assert!(!eq_name("phone.local", "phone.loca"));
    }
}
