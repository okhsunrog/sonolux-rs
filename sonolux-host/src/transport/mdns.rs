use std::net::IpAddr;
use std::time::{Duration, Instant};

use tracing::{info, warn};

/// Discover a LED device via mDNS browsing the _ledstrip._udp.local. service.
/// Returns the first IPv4 address found within `timeout`.
pub fn discover_ledstrip(timeout: Duration) -> Option<IpAddr> {
    let mdns = match mdns_sd::ServiceDaemon::new() {
        Ok(m) => m,
        Err(e) => {
            warn!(?e, "mDNS: failed to start service daemon");
            return None;
        }
    };

    let service_type = "_ledstrip._udp.local.";
    let receiver = match mdns.browse(service_type) {
        Ok(rx) => rx,
        Err(e) => {
            warn!(?e, "mDNS: browse failed");
            return None;
        }
    };

    let start = Instant::now();
    while start.elapsed() < timeout {
        // mdns-sd receiver blocks; use try_recv style with small sleeps by polling
        match receiver.recv_timeout(Duration::from_millis(200)) {
            Ok(event) => match event {
                mdns_sd::ServiceEvent::ServiceFound(_ty, _name) => {
                    // Daemon will auto-resolve; nothing to do here.
                }
                mdns_sd::ServiceEvent::ServiceResolved(info) => {
                    for addr in info.get_addresses().iter().copied() {
                        if let std::net::IpAddr::V4(ipv4) = addr {
                            let ip = IpAddr::V4(ipv4);
                            info!(%ip, instance = info.get_fullname(), "mDNS: discovered device");
                            return Some(ip);
                        }
                    }
                }
                _ => {}
            },
            Err(_timeout) => {
                // loop until total timeout
            }
        }
    }
    None
}

/// Discover multiple LED devices via mDNS within a timeout.
/// Returns a list of (instance fullname, IPv4 address).
#[allow(dead_code)]
pub fn discover_ledstrip_all(timeout: Duration) -> Vec<(String, IpAddr)> {
    let mdns = match mdns_sd::ServiceDaemon::new() {
        Ok(m) => m,
        Err(e) => {
            warn!(?e, "mDNS: failed to start service daemon");
            return Vec::new();
        }
    };

    let service_type = "_ledstrip._udp.local.";
    let receiver = match mdns.browse(service_type) {
        Ok(rx) => rx,
        Err(e) => {
            warn!(?e, "mDNS: browse failed");
            return Vec::new();
        }
    };

    use std::collections::BTreeSet;
    let mut set: BTreeSet<(String, IpAddr)> = BTreeSet::new();

    let start = Instant::now();
    while start.elapsed() < timeout {
        match receiver.recv_timeout(Duration::from_millis(200)) {
            Ok(event) => match event {
                mdns_sd::ServiceEvent::ServiceFound(_ty, _name) => {
                    // auto-resolve
                }
                mdns_sd::ServiceEvent::ServiceResolved(info) => {
                    let name = info.get_fullname().to_string();
                    for addr in info.get_addresses().iter().copied() {
                        if let std::net::IpAddr::V4(ipv4) = addr {
                            let ip = IpAddr::V4(ipv4);
                            set.insert((name.clone(), ip));
                        }
                    }
                }
                _ => {}
            },
            Err(_timeout) => {}
        }
    }
    set.into_iter().collect()
}
