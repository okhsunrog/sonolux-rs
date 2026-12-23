//! DNS parsing and reply construction, shared with host-side regression tests.
use crate::protocol::UDP_PORT;
use core::net::{Ipv4Addr, Ipv6Addr};
use edge_mdns::{
    HostAnswersMdnsHandler, MdnsError, MdnsHandler, MdnsRequest, MdnsResponse, NameSlice,
    domain::{
        base::{Message, Rtype, ToName, Ttl},
        rdata::AllRecordData,
    },
    host::{Host, Service, ServiceAnswers},
};

/// Value of the `ver` TXT key: the protocol version as text.
pub const TXT_VERSION: &str = "3";

pub fn answer(
    hostname: &str,
    ip: Ipv4Addr,
    ttl: u32,
    request: Option<(&[u8], bool)>,
    out: &mut [u8],
) -> Result<usize, MdnsError> {
    let ttl = if request.is_some_and(|(_, legacy)| legacy) {
        ttl.min(10)
    } else {
        ttl
    };
    let host = Host {
        hostname,
        ipv4: ip,
        ipv6: Ipv6Addr::UNSPECIFIED,
        ttl: Ttl::from_secs(ttl),
    };
    let service = Service {
        name: hostname,
        priority: 0,
        weight: 0,
        service: "_ledstrip",
        protocol: "_udp",
        port: UDP_PORT,
        service_subtypes: &[],
        txt_kvs: &[
            ("ver", TXT_VERSION),
            ("proto", "ergot"),
            ("max_pixels", "480"),
        ],
    };
    let answers = ServiceAnswers::new(&host, &service);
    let request = match request {
        Some((data, legacy)) => MdnsRequest::Request {
            data,
            legacy,
            multicast: !legacy,
        },
        None => MdnsRequest::None,
    };
    match HostAnswersMdnsHandler::new(&answers).handle(request, out)? {
        MdnsResponse::None => Ok(0),
        MdnsResponse::Reply { data, .. } => Ok(data.len()),
    }
}
/// Return requested unicast bit only for relevant, valid questions. Responses
/// and unrelated traffic must never trigger another response.
pub fn relevant_query(packet: &[u8], hostname: &str) -> Option<bool> {
    let message = Message::from_octets(packet).ok()?;
    if message.header().qr()
        || message.header().opcode().to_int() != 0
        || message.header().rcode().to_int() != 0
    {
        return None;
    }
    let mut relevant = false;
    let mut unicast = false;
    for question in message.question() {
        let q = question.ok()?;
        if q.qclass().to_int() & 0x7fff != 1 {
            continue;
        }
        let name = q.qname();
        let ty = q.qtype();
        let matched = (name.name_eq(&NameSlice::new(&[hostname, "local"]))
            && matches!(ty, Rtype::A | Rtype::ANY))
            || (name.name_eq(&NameSlice::new(&[hostname, "_ledstrip", "_udp", "local"]))
                && matches!(ty, Rtype::SRV | Rtype::TXT | Rtype::ANY))
            || (name.name_eq(&NameSlice::new(&["_ledstrip", "_udp", "local"]))
                && matches!(ty, Rtype::PTR | Rtype::ANY))
            || (name.name_eq(&edge_mdns::DNS_SD_OWNER) && matches!(ty, Rtype::PTR | Rtype::ANY));
        if matched {
            relevant = true;
            unicast |= q.qclass().to_int() & 0x8000 != 0;
        }
    }
    relevant.then_some(unicast)
}
/// Conflicting unique A/SRV records, including simultaneous probes' authority
/// sections. Yield the name and probe a fresh suffix instead of overwriting peers.
pub fn conflict(packet: &[u8], hostname: &str, ip: Ipv4Addr) -> bool {
    let Ok(message) = Message::from_octets(packet) else {
        return false;
    };
    for section in [
        message.answer().ok().filter(|_| message.header().qr()),
        message.authority().ok(),
        message.additional().ok().filter(|_| message.header().qr()),
    ]
    .into_iter()
    .flatten()
    {
        for record in section.flatten() {
            let Ok(Some(record)) = record.into_record::<AllRecordData<_, _>>() else {
                continue;
            };
            if record.ttl().as_secs() == 0 {
                continue;
            }
            match record.data() {
                AllRecordData::A(a)
                    if record
                        .owner()
                        .name_eq(&NameSlice::new(&[hostname, "local"]))
                        && a.addr().octets() != ip.octets() =>
                {
                    return true;
                }
                AllRecordData::Srv(srv)
                    if record.owner().name_eq(&NameSlice::new(&[
                        hostname,
                        "_ledstrip",
                        "_udp",
                        "local",
                    ])) && (srv.port() != UDP_PORT
                        || !srv.target().name_eq(&NameSlice::new(&[hostname, "local"]))) =>
                {
                    return true;
                }
                _ => {}
            }
        }
    }
    false
}
fn name(out: &mut [u8], pos: &mut usize, labels: &[&str]) {
    for label in labels {
        out[*pos] = label.len() as u8;
        *pos += 1;
        out[*pos..*pos + label.len()].copy_from_slice(label.as_bytes());
        *pos += label.len();
    }
    out[*pos] = 0;
    *pos += 1;
}
/// Probe both unique names and propose A and SRV records. Hostnames are generated
/// locally from the hardware address and bounded to 40 ASCII bytes.
pub fn probe(hostname: &str, ip: Ipv4Addr, out: &mut [u8; 1536]) -> usize {
    assert!(hostname.len() <= 40 && hostname.is_ascii());
    out.fill(0);
    out[5] = 2;
    out[9] = 2;
    let mut p = 12;
    for labels in [
        &[hostname, "local"][..],
        &[hostname, "_ledstrip", "_udp", "local"][..],
    ] {
        name(out, &mut p, labels);
        out[p..p + 4].copy_from_slice(&[0, 255, 0, 1]);
        p += 4;
    }
    name(out, &mut p, &[hostname, "local"]);
    out[p..p + 10].copy_from_slice(&[0, 1, 0, 1, 0, 0, 0, 120, 0, 4]);
    p += 10;
    out[p..p + 4].copy_from_slice(&ip.octets());
    p += 4;
    name(out, &mut p, &[hostname, "_ledstrip", "_udp", "local"]);
    out[p..p + 8].copy_from_slice(&[0, 33, 0, 1, 0, 0, 0, 120]);
    p += 8;
    let len_at = p;
    p += 2;
    let start = p;
    let [port_high, port_low] = UDP_PORT.to_be_bytes();
    out[p..p + 6].copy_from_slice(&[0, 0, 0, 0, port_high, port_low]);
    p += 6;
    name(out, &mut p, &[hostname, "local"]);
    out[len_at..len_at + 2].copy_from_slice(&((p - start) as u16).to_be_bytes());
    p
}
#[cfg(all(test, feature = "std"))]
mod tests {
    use super::*;
    #[test]
    fn advertises_the_protocol_version() {
        assert_eq!(TXT_VERSION, crate::protocol::VERSION.to_string());
    }
    #[test]
    fn filters_responses_and_detects_conflicts() {
        let ip = Ipv4Addr::new(192, 0, 2, 1);
        let mut buf = [0; 1536];
        let n = answer("sonolux-a", ip, 120, None, &mut buf).unwrap();
        assert_eq!(relevant_query(&buf[..n], "sonolux-a"), None);
        assert!(!conflict(&buf[..n], "sonolux-a", ip));
        assert!(conflict(
            &buf[..n],
            "sonolux-a",
            Ipv4Addr::new(192, 0, 2, 2)
        ));
        let n = probe("sonolux-a", ip, &mut buf);
        assert_eq!(relevant_query(&buf[..n], "sonolux-a"), Some(false));
        assert_eq!(relevant_query(&buf[..n], "sonolux-b"), None);
        assert!(conflict(
            &buf[..n],
            "sonolux-a",
            Ipv4Addr::new(192, 0, 2, 2)
        ));
        for n in 0..12 {
            assert_eq!(relevant_query(&buf[..n], "sonolux-a"), None);
        }
    }
}
