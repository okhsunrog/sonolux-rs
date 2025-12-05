use defmt::{info, warn};
use embassy_net::{
    Stack,
    udp::{PacketMetadata, UdpSocket},
};
use embassy_time::{Duration, Timer};

const MDNS_PORT: u16 = 5353;
const MDNS_MCAST: embassy_net::Ipv4Address = embassy_net::Ipv4Address::new(224, 0, 0, 251);

const TYPE_A: u16 = 0x0001;
const TYPE_PTR: u16 = 0x000c;
const TYPE_TXT: u16 = 0x0010;
const TYPE_SRV: u16 = 0x0021;
const CLASS_IN: u16 = 0x0001;
const CLASS_FLUSH: u16 = 0x8000;

fn be16(buf: &mut [u8], off: &mut usize, v: u16) {
    buf[*off..*off + 2].copy_from_slice(&v.to_be_bytes());
    *off += 2;
}
fn be32(buf: &mut [u8], off: &mut usize, v: u32) {
    buf[*off..*off + 4].copy_from_slice(&v.to_be_bytes());
    *off += 4;
}

fn write_name(buf: &mut [u8], off: &mut usize, name: &str) {
    for label in name.split('.') {
        let b = label.as_bytes();
        buf[*off] = b.len() as u8;
        *off += 1;
        buf[*off..*off + b.len()].copy_from_slice(b);
        *off += b.len();
    }
    buf[*off] = 0;
    *off += 1;
}

fn encode_txt(buf: &mut [u8], off: &mut usize, kvs: &[(&str, &str)]) {
    for (k, v) in kvs {
        let mut n = 0usize;
        let mut arr = [0u8; 255];
        for &b in k.as_bytes() {
            arr[n] = b;
            n += 1;
        }
        if !v.is_empty() {
            arr[n] = b'=';
            n += 1;
            for &b in v.as_bytes() {
                arr[n] = b;
                n += 1;
            }
        }
        let len = n as u8;
        buf[*off] = len;
        *off += 1;
        buf[*off..*off + n].copy_from_slice(&arr[..n]);
        *off += n;
    }
}

fn build_announcement(
    out: &mut [u8],
    instance: &str,
    service: &str,
    hostname: &str,
    port: u16,
    ip: [u8; 4],
    txt: &[(&str, &str)],
) -> usize {
    let mut off = 0usize;
    be16(out, &mut off, 0); // ID
    be16(out, &mut off, 0x8400); // Flags: QR=1, AA=1
    be16(out, &mut off, 0); // QDCOUNT
    let answer_count_pos = off;
    be16(out, &mut off, 0); // ANCOUNT (fill later)
    be16(out, &mut off, 0); // NSCOUNT
    be16(out, &mut off, 0); // ARCOUNT

    let mut answers = 0u16;

    let instance_fq = {
        let mut s: heapless::String<128> = heapless::String::new();
        s.push_str(instance).ok();
        s.push_str(".").ok();
        s.push_str(service).ok();
        s
    };
    let hostname_fq = {
        let mut s: heapless::String<128> = heapless::String::new();
        s.push_str(hostname).ok();
        s.push_str(".local").ok();
        s
    };

    // PTR: service -> instance
    write_name(out, &mut off, service);
    be16(out, &mut off, TYPE_PTR);
    be16(out, &mut off, CLASS_IN);
    be32(out, &mut off, 120); // TTL
    let rdlen_pos = off;
    be16(out, &mut off, 0); // RDLENGTH (fill)
    let rdata_start = off;
    write_name(out, &mut off, &instance_fq);
    let rdlen = (off - rdata_start) as u16;
    out[rdlen_pos..rdlen_pos + 2].copy_from_slice(&rdlen.to_be_bytes());
    answers += 1;

    // SRV: instance -> hostname:port
    write_name(out, &mut off, &instance_fq);
    be16(out, &mut off, TYPE_SRV);
    be16(out, &mut off, CLASS_IN | CLASS_FLUSH);
    be32(out, &mut off, 120);
    let rdlen_pos = off;
    be16(out, &mut off, 0);
    let rdata_start = off;
    be16(out, &mut off, 0); // priority
    be16(out, &mut off, 0); // weight
    be16(out, &mut off, port); // port
    write_name(out, &mut off, &hostname_fq);
    let rdlen = (off - rdata_start) as u16;
    out[rdlen_pos..rdlen_pos + 2].copy_from_slice(&rdlen.to_be_bytes());
    answers += 1;

    // TXT: instance -> kv pairs
    write_name(out, &mut off, &instance_fq);
    be16(out, &mut off, TYPE_TXT);
    be16(out, &mut off, CLASS_IN | CLASS_FLUSH);
    be32(out, &mut off, 120);
    let rdlen_pos = off;
    be16(out, &mut off, 0);
    let rdata_start = off;
    encode_txt(out, &mut off, txt);
    let rdlen = (off - rdata_start) as u16;
    out[rdlen_pos..rdlen_pos + 2].copy_from_slice(&rdlen.to_be_bytes());
    answers += 1;

    // A: hostname -> ip
    write_name(out, &mut off, &hostname_fq);
    be16(out, &mut off, TYPE_A);
    be16(out, &mut off, CLASS_IN | CLASS_FLUSH);
    be32(out, &mut off, 120);
    be16(out, &mut off, 4);
    out[off..off + 4].copy_from_slice(&ip);
    off += 4;
    answers += 1;

    // Service enumeration: _services._dns-sd._udp.local PTR -> service
    write_name(out, &mut off, "_services._dns-sd._udp.local");
    be16(out, &mut off, TYPE_PTR);
    be16(out, &mut off, CLASS_IN);
    be32(out, &mut off, 120);
    let rdlen_pos = off;
    be16(out, &mut off, 0);
    let rdata_start = off;
    write_name(out, &mut off, service);
    let rdlen = (off - rdata_start) as u16;
    out[rdlen_pos..rdlen_pos + 2].copy_from_slice(&rdlen.to_be_bytes());
    answers += 1;

    // fill ANCOUNT
    out[answer_count_pos..answer_count_pos + 2].copy_from_slice(&answers.to_be_bytes());
    off
}

#[embassy_executor::task]
pub async fn mdns_task(stack: Stack<'static>) {
    // Wait for IP address
    loop {
        if stack.config_v4().is_some() {
            break;
        }
        Timer::after(Duration::from_millis(100)).await;
    }

    let ip = stack.config_v4().unwrap().address.address();
    info!("mDNS: Starting on {}", defmt::Display2Format(&ip));

    let rx_meta = mk_static!([PacketMetadata; 4], [PacketMetadata::EMPTY; 4]);
    let rx_buf = mk_static!([u8; 1024], [0u8; 1024]);
    let tx_meta = mk_static!([PacketMetadata; 4], [PacketMetadata::EMPTY; 4]);
    let tx_buf = mk_static!([u8; 1024], [0u8; 1024]);

    let mut socket = UdpSocket::new(
        stack,
        &mut rx_meta[..],
        &mut rx_buf[..],
        &mut tx_meta[..],
        &mut tx_buf[..],
    );
    socket.bind(MDNS_PORT).unwrap();

    // Join mDNS IPv4 multicast group using Stack API
    // Join IPv4 multicast group so we can receive multicast queries
    if let Err(e) = stack.join_multicast_group(MDNS_MCAST) {
        warn!("mDNS: join multicast failed: {:?}", defmt::Debug2Format(&e));
    } else {
        info!("mDNS: Joined 224.0.0.251:5353");
    }

    // Build our announcement once
    let instance = "ledstrip"; // TODO: make unique with MAC suffix
    let service = "_ledstrip._udp.local";
    let hostname = "ledstrip"; // hostname.local
    let port = 7777u16;
    let ip_bytes = ip.octets();
    let txt: &[(&str, &str)] = &[("ver", "1"), ("proto", "udp")];

    let mut pkt = [0u8; 1024];
    let n = build_announcement(&mut pkt, instance, service, hostname, port, ip_bytes, txt);

    // Unsolicited startup announcements as per RFC 6762
    let mcast_ep =
        embassy_net::IpEndpoint::new(embassy_net::IpAddress::Ipv4(MDNS_MCAST), MDNS_PORT);
    let _ = socket.send_to(&pkt[..n], mcast_ep).await;
    Timer::after(Duration::from_millis(250)).await;
    let _ = socket.send_to(&pkt[..n], mcast_ep).await;
    Timer::after(Duration::from_secs(1)).await;
    let _ = socket.send_to(&pkt[..n], mcast_ep).await;

    info!(
        "mDNS: Advertising as {}.local, service {}",
        hostname, service
    );

    // Periodic reannounce and opportunistic responses
    let mut buf = [0u8; 1024];
    let mut ticks: u32 = 0;
    loop {
        if ticks.is_multiple_of(600) {
            // ~60s at 100ms tick
            let _ = socket.send_to(&pkt[..n], mcast_ep).await;
        }
        if socket.may_recv()
            && let Ok((_n, _src)) = socket.recv_from(&mut buf).await
        {
            let _ = socket.send_to(&pkt[..n], mcast_ep).await;
        }
        ticks = ticks.wrapping_add(1);
        Timer::after(Duration::from_millis(100)).await;
    }
}
