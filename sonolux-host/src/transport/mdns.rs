use anyhow::{Context, Result};
use sonolux_shared::mdns::TXT_VERSION;
use std::{
    collections::BTreeMap,
    net::{IpAddr, SocketAddr},
    time::{Duration, Instant},
};
const SERVICE: &str = "_ledstrip._udp.local.";

/// A device found on the local network.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Discovered {
    pub name: String,
    pub address: SocketAddr,
}

struct Discovery(mdns_sd::ServiceDaemon);
impl Drop for Discovery {
    fn drop(&mut self) {
        let _ = self.0.stop_browse(SERVICE);
        if let Ok(done) = self.0.shutdown() {
            let _ = done.recv_timeout(Duration::from_secs(1));
        }
    }
}

/// Collect every compatible device that answers within `timeout`.
pub fn discover(timeout: Duration) -> Result<Vec<Discovered>> {
    let daemon = Discovery(mdns_sd::ServiceDaemon::new().context("start mDNS discovery")?);
    let events = daemon.0.browse(SERVICE).context("browse mDNS services")?;
    let mut found = BTreeMap::new();
    let deadline = Instant::now() + timeout;
    while let Some(wait) = deadline.checked_duration_since(Instant::now()) {
        let Ok(mdns_sd::ServiceEvent::ServiceResolved(info)) = events.recv_timeout(wait) else {
            continue;
        };
        let name = info
            .get_fullname()
            .trim_end_matches(SERVICE)
            .trim_end_matches('.')
            .to_owned();
        let version = info.get_property_val_str("ver");
        if version != Some(TXT_VERSION) {
            tracing::warn!(%name, ?version, "Ignoring device with another protocol version");
            continue;
        }
        for ip in info.get_addresses_v4() {
            let address = SocketAddr::new(IpAddr::V4(ip), info.get_port());
            found.insert(address, name.clone());
        }
    }
    Ok(found
        .into_iter()
        .map(|(address, name)| Discovered { name, address })
        .collect())
}
