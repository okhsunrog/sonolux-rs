use core::fmt::Write;
use defmt::{info, warn};
use embassy_net::{
    Stack,
    udp::{PacketMetadata, UdpSocket},
};
use embassy_time::{Instant, Timer};
use sonolux_shared::mdns::{answer, conflict, probe, relevant_query};
const GROUP: core::net::Ipv4Addr = core::net::Ipv4Addr::new(224, 0, 0, 251);
#[embassy_executor::task]
pub async fn mdns_task(stack: Stack<'static>) {
    let rx_meta = mk_static!([PacketMetadata; 4], [PacketMetadata::EMPTY; 4]);
    let rx_buf = mk_static!([u8; 6144], [0; 6144]);
    let tx_meta = mk_static!([PacketMetadata; 2], [PacketMetadata::EMPTY; 2]);
    let tx_buf = mk_static!([u8; 3072], [0; 3072]);
    let mut socket = UdpSocket::new(stack, rx_meta, rx_buf, tx_meta, tx_buf);
    socket.bind(5353).expect("bind mDNS");
    socket.set_hop_limit(Some(255));
    if stack.join_multicast_group(GROUP).is_err() {
        warn!("Cannot join mDNS multicast group");
        return;
    }
    let mut base = heapless::String::<40>::new();
    let _ = write!(base, "sonolux-{}", stack.hardware_address());
    // HardwareAddress display may use colons; DNS label uses hexadecimal only.
    let mut hostname = heapless::String::<40>::new();
    for ch in base
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-')
    {
        let _ = hostname.push(ch);
    }
    let base = hostname.clone();
    let rng = esp_hal::rng::Rng::new();
    let mut input = [0; 1536];
    let mut output = [0; 1536];
    let group = embassy_net::IpEndpoint::new(GROUP.into(), 5353);
    let mut previous = None;
    loop {
        let ip = loop {
            if stack.is_link_up()
                && let Some(cfg) = stack.config_v4()
            {
                break cfg.address.address();
            }
            Timer::after_millis(100).await;
        };
        if let Some(old) = previous
            && old != ip
            && let Ok(n) = answer(&hostname, old, 0, None, &mut output)
        {
            let _ = socket.send_to(&output[..n], group).await;
        }
        previous = Some(ip);
        let mut probes = 0;
        let mut announcements = 0;
        let mut deadline = Instant::now().as_millis() + u64::from(rng.random() % 251);
        let mut last_response = 0;
        loop {
            if !stack.is_link_up() || stack.config_v4().map(|c| c.address.address()) != Some(ip) {
                break;
            }
            let now = Instant::now().as_millis();
            if now >= deadline {
                let n = if probes < 3 {
                    probes += 1;
                    deadline = now + 250;
                    probe(&hostname, ip, &mut output)
                } else {
                    announcements += 1;
                    deadline = now + if announcements < 2 { 1000 } else { 60000 };
                    answer(&hostname, ip, 120, None, &mut output).unwrap_or(0)
                };
                if n > 0 {
                    let _ = socket.send_to(&output[..n], group).await;
                }
                if announcements == 1 {
                    info!("mDNS advertising {}.local", hostname.as_str());
                }
            }
            use embassy_futures::select::{Either, select};
            if let Either::First(Ok((n, meta))) =
                select(socket.recv_from(&mut input), Timer::after_millis(100)).await
            {
                if conflict(&input[..n], &hostname, ip) {
                    hostname = base.clone();
                    let _ = write!(hostname, "-{:08x}", rng.random());
                    warn!("mDNS conflict; probing {}", hostname.as_str());
                    probes = 0;
                    announcements = 0;
                    deadline = Instant::now().as_millis() + 1000;
                    continue;
                }
                if announcements == 0 {
                    continue;
                }
                if let Some(unicast) = relevant_query(&input[..n], &hostname) {
                    let legacy = meta.endpoint.port != 5353;
                    let now = Instant::now().as_millis();
                    if !legacy && !unicast && now.saturating_sub(last_response) < 100 {
                        continue;
                    }
                    if let Ok(len) =
                        answer(&hostname, ip, 120, Some((&input[..n], legacy)), &mut output)
                        && len > 0
                    {
                        if !legacy && !unicast {
                            Timer::after_millis(20 + u64::from(rng.random() % 101)).await;
                        }
                        let target = if legacy || unicast {
                            meta.endpoint
                        } else {
                            group
                        };
                        let _ = socket.send_to(&output[..len], target).await;
                        last_response = now;
                    }
                }
            }
        }
    }
}
