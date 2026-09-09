use std::{
    net::IpAddr,
    time::{Duration, Instant},
};
use tracing::warn;
struct Discovery(mdns_sd::ServiceDaemon);
impl Drop for Discovery {
    fn drop(&mut self) {
        let _ = self.0.stop_browse("_ledstrip._udp.local.");
        if let Ok(done) = self.0.shutdown() {
            let _ = done.recv_timeout(Duration::from_secs(1));
        }
    }
}
pub fn discover_ledstrip(timeout: Duration) -> Option<IpAddr> {
    discover(timeout, true).into_iter().next().map(|(_, ip)| ip)
}
pub fn discover_ledstrip_all(timeout: Duration) -> Vec<(String, IpAddr)> {
    discover(timeout, false)
}
fn discover(timeout: Duration, first: bool) -> Vec<(String, IpAddr)> {
    let Ok(daemon) = mdns_sd::ServiceDaemon::new() else {
        warn!("Cannot start mDNS discovery");
        return Vec::new();
    };
    let daemon = Discovery(daemon);
    let Ok(rx) = daemon.0.browse("_ledstrip._udp.local.") else {
        return Vec::new();
    };
    let mut found = std::collections::BTreeSet::new();
    let deadline = Instant::now() + timeout;
    while let Some(wait) = deadline.checked_duration_since(Instant::now()) {
        if let Ok(mdns_sd::ServiceEvent::ServiceResolved(info)) = rx.recv_timeout(wait) {
            if info.get_property_val_str("ver") != Some("2") {
                continue;
            }
            for ip in info.get_addresses_v4() {
                found.insert((info.get_fullname().to_owned(), IpAddr::V4(ip)));
            }
            if first && !found.is_empty() {
                break;
            }
        }
    }
    found.into_iter().collect()
}
