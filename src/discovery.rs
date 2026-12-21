//! mDNS service discovery (Issue #10): the host announces
//! `_parsrust._tcp.local.` with its port; clients browse for it instead of
//! requiring a manually typed IP. TXT properties carry **no secrets** —
//! never the PIN (any LAN listener can read mDNS announcements).

use anyhow::Result;
use mdns_sd::{ServiceDaemon, ServiceEvent, ServiceInfo};
use std::net::SocketAddr;
use std::time::{Duration, Instant};

pub const SERVICE_TYPE: &str = "_parsrust._tcp.local.";

#[derive(Debug, Clone)]
pub struct DiscoveredHost {
    /// Full instance name, e.g. "ParsRust-MYPC-47990._parsrust._tcp.local."
    pub instance: String,
    /// Preferred address (LAN private first, loopback excluded).
    pub addr: SocketAddr,
    /// All announced addresses of this instance.
    pub addrs: Vec<SocketAddr>,
}

/// Rank IPv4 addresses for connection preference: LAN 192.168 > 172.16/12 >
/// 10/8 > other private > public > link-local. Loopback is excluded by the
/// caller (it would point at the *client's* own machine).
fn ip_rank(ip: std::net::IpAddr) -> u8 {
    match ip {
        std::net::IpAddr::V4(v4) => {
            let o = v4.octets();
            if o[0] == 192 && o[1] == 168 {
                0
            } else if o[0] == 172 && (16..=31).contains(&o[1]) {
                1
            } else if o[0] == 10 {
                2
            } else if v4.is_private() {
                3
            } else if v4.is_link_local() {
                5
            } else {
                4
            }
        }
        std::net::IpAddr::V6(_) => 6,
    }
}

pub fn computer_hostname() -> String {
    for var in ["COMPUTERNAME", "HOSTNAME"] {
        if let Ok(h) = std::env::var(var) {
            let h: String = h
                .chars()
                .filter(|c| c.is_ascii_alphanumeric() || *c == '-')
                .collect();
            if !h.is_empty() {
                return h;
            }
        }
    }
    "parsrust".to_string()
}

/// Build the announcement. Properties are intentionally secret-free.
pub fn build_service_info(port: u16, hostname: &str) -> Result<ServiceInfo> {
    let instance = format!("ParsRust-{hostname}-{port}");
    let host_name = format!("{hostname}.local.");
    let properties = [("v", "1"), ("app", "parsrust")];
    let info = ServiceInfo::new(
        SERVICE_TYPE,
        &instance,
        &host_name,
        "",
        port,
        &properties[..],
    )
    .map_err(|e| anyhow::anyhow!("mdns service info: {e}"))?;
    Ok(info.enable_addr_auto())
}

/// Register this host's service; keep the returned daemon alive for the
/// host's lifetime (dropping it unregisters).
pub fn register(port: u16) -> Result<ServiceDaemon> {
    let daemon = ServiceDaemon::new().map_err(|e| anyhow::anyhow!("mdns daemon: {e}"))?;
    let info = build_service_info(port, &computer_hostname())?;
    daemon
        .register(info)
        .map_err(|e| anyhow::anyhow!("mdns register: {e}"))?;
    Ok(daemon)
}

/// Browse for ParsRust hosts for up to `timeout`, deduplicated by address.
pub fn discover(timeout: Duration) -> Result<Vec<DiscoveredHost>> {
    let daemon = ServiceDaemon::new().map_err(|e| anyhow::anyhow!("mdns daemon: {e}"))?;
    let receiver = daemon
        .browse(SERVICE_TYPE)
        .map_err(|e| anyhow::anyhow!("mdns browse: {e}"))?;
    let deadline = Instant::now() + timeout;
    // Group by instance: one host announces once per interface IP, and
    // counting IPs as separate hosts was confusing (and the first IP could
    // be a VPN address while the LAN address also works).
    let mut by_instance: Vec<(String, u16, Vec<std::net::IpAddr>)> = Vec::new();
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }
        match receiver.recv_timeout(remaining) {
            Ok(ServiceEvent::ServiceResolved(info)) => {
                let ips: Vec<std::net::IpAddr> = info
                    .addresses
                    .iter()
                    .map(|a| a.to_ip_addr())
                    .filter(|ip| !ip.is_loopback())
                    .collect();
                if ips.is_empty() {
                    continue;
                }
                match by_instance.iter_mut().find(|(name, _, _)| *name == info.fullname) {
                    Some((_, _, existing)) => {
                        for ip in ips {
                            if !existing.contains(&ip) {
                                existing.push(ip);
                            }
                        }
                    }
                    None => by_instance.push((info.fullname.clone(), info.port, ips)),
                }
            }
            Ok(_) => continue,
            Err(_) => break, // timeout or channel closed
        }
    }
    let mut found: Vec<DiscoveredHost> = by_instance
        .into_iter()
        .map(|(instance, port, ips)| {
            let mut addrs: Vec<SocketAddr> =
                ips.iter().map(|ip| SocketAddr::new(*ip, port)).collect();
            addrs.sort_by_key(|a| ip_rank(a.ip()));
            let addr = addrs[0];
            DiscoveredHost { instance, addr, addrs }
        })
        .collect();
    found.sort_by_key(|h| ip_rank(h.addr.ip()));
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn service_info_shape_without_secrets() {
        let info = build_service_info(47990, "TESTPC").unwrap();
        assert_eq!(info.get_type(), SERVICE_TYPE);
        assert_eq!(info.get_port(), 47990);
        assert!(info.get_fullname().contains("TESTPC"), "{}", info.get_fullname());
        // The PIN (and any secret) must never be announced.
        assert!(info.get_property("pin").is_none());
        assert!(info.get_property("password").is_none());
        assert_eq!(info.get_property_val_str("app"), Some("parsrust"));
    }

    #[test]
    fn hostname_is_instance_safe() {
        let h = computer_hostname();
        assert!(!h.is_empty());
        assert!(h.chars().all(|c| c.is_ascii_alphanumeric() || c == '-'), "{h}");
    }
}
