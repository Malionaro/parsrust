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

/// UDP discovery port (broadcast probes; mDNS does not cross routed
/// subnets such as VPN tunnels, these probes do).
pub const DISCOVERY_UDP_PORT: u16 = 47991;
const DISCOVERY_MAGIC: &[u8] = b"PARSRUST_DISCOVER_V1";
const DISCOVERY_REPLY_PREFIX: &str = "PARSRUST_HOST_V1";

/// Host side: answer UDP discovery probes with
/// `PARSRUST_HOST_V1 <tcp-port> <hostname>` (no secrets/PIN in the reply).
/// Runs until the process exits; bind failures just disable this channel.
pub fn spawn_udp_responder(tcp_port: u16) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        let sock = match std::net::UdpSocket::bind(("0.0.0.0", DISCOVERY_UDP_PORT)) {
            Ok(s) => s,
            Err(e) => {
                eprintln!("UDP-Discovery: Bind :{DISCOVERY_UDP_PORT} fehlgeschlagen ({e})");
                return;
            }
        };
        let mut buf = [0u8; 512];
        loop {
            let Ok((n, src)) = sock.recv_from(&mut buf) else {
                continue;
            };
            if buf[..n].starts_with(DISCOVERY_MAGIC) {
                let reply = format!(
                    "{DISCOVERY_REPLY_PREFIX} {tcp_port} {}",
                    computer_hostname()
                );
                let _ = sock.send_to(reply.as_bytes(), src);
            }
        }
    })
}

fn broadcast_addrs() -> Vec<SocketAddr> {
    use std::collections::HashSet;
    let mut ips: HashSet<std::net::IpAddr> = HashSet::new();
    ips.insert(std::net::IpAddr::V4(std::net::Ipv4Addr::BROADCAST));
    if let Ok(list) = local_ip_address::list_afinet_netifas() {
        for (_, ip) in list {
            let std::net::IpAddr::V4(v4) = ip else { continue };
            let o = v4.octets();
            // /24, /16 and /8 broadcast forms cover most LAN/VPN subnets
            // without needing each interface's netmask.
            ips.insert(std::net::IpAddr::V4(std::net::Ipv4Addr::new(o[0], o[1], o[2], 255)));
            ips.insert(std::net::IpAddr::V4(std::net::Ipv4Addr::new(o[0], o[1], 255, 255)));
            ips.insert(std::net::IpAddr::V4(std::net::Ipv4Addr::new(o[0], 255, 255, 255)));
        }
    }
    ips.into_iter()
        .map(|ip| SocketAddr::new(ip, DISCOVERY_UDP_PORT))
        .collect()
}

fn udp_probe_collect(timeout: Duration) -> Vec<DiscoveredHost> {
    use std::collections::HashMap;
    let Ok(sock) = std::net::UdpSocket::bind("0.0.0.0:0") else {
        return Vec::new();
    };
    sock.set_broadcast(true).ok();
    sock.set_read_timeout(Some(Duration::from_millis(300))).ok();
    let targets = broadcast_addrs();
    let deadline = Instant::now() + timeout;
    let mut found: HashMap<SocketAddr, DiscoveredHost> = HashMap::new();
    let mut buf = [0u8; 512];
    let mut round = 0;
    while Instant::now() < deadline {
        if round < 4 {
            for t in &targets {
                let _ = sock.send_to(DISCOVERY_MAGIC, t);
            }
            round += 1;
        }
        match sock.recv_from(&mut buf) {
            Ok((n, src)) => {
                let text = String::from_utf8_lossy(&buf[..n]);
                let Some(rest) = text.trim().strip_prefix(DISCOVERY_REPLY_PREFIX) else {
                    continue;
                };
                let mut parts = rest.splitn(2, ' ');
                let Ok(port) = parts.next().unwrap_or("").trim().parse::<u16>() else {
                    continue;
                };
                let name = format!("ParsRust-{}", parts.next().unwrap_or("").trim());
                let addr = SocketAddr::new(src.ip(), port);
                found
                    .entry(addr)
                    .or_insert_with(|| DiscoveredHost {
                        instance: name,
                        addr,
                        addrs: vec![addr],
                    });
            }
            Err(_) => continue,
        }
    }
    found.into_values().collect()
}

/// Browse for ParsRust hosts (mDNS + UDP broadcast probes, the latter
/// also across routed VPN subnets) for up to `timeout`.
pub fn discover(timeout: Duration) -> Result<Vec<DiscoveredHost>> {
    let udp_thread = std::thread::spawn(move || udp_probe_collect(timeout));
    let mut found = discover_mdns(timeout)?;
    if let Ok(udp_found) = udp_thread.join() {
        for h in udp_found {
            if !found.iter().any(|f| f.addr == h.addr) {
                found.push(h);
            }
        }
        found.sort_by_key(|h| ip_rank(h.addr.ip()));
    }
    Ok(found)
}

/// Browse via mDNS only (merged by `discover`).
fn discover_mdns(timeout: Duration) -> Result<Vec<DiscoveredHost>> {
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
