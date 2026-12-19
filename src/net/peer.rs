//! Peer bookkeeping: discovered vs. manual peers, address parsing, expiry.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv6Addr, SocketAddr};
use std::time::Instant;

use crate::model::Peer;


/// A peer learned by UDP discovery expires after this long without a hello.
pub(crate) const PEER_EXPIRE_AFTER: std::time::Duration = std::time::Duration::from_secs(6);

/// A manual peer is never expired by the 6 s discovery timeout.
#[derive(Clone, Debug)]
pub(crate) struct PeerEntry {
    pub peer: Peer,
    pub manual: bool,
    pub last_seen: Instant,
}

#[derive(Debug, Default)]
pub(crate) struct PeerTable {
    entries: HashMap<String, PeerEntry>,
}

fn sort_peers(peers: &mut [Peer]) {
    peers.sort_by(|a, b| {
        a.name
            .to_lowercase()
            .cmp(&b.name.to_lowercase())
            .then_with(|| a.id.cmp(&b.id))
            .then_with(|| a.addr.cmp(&b.addr))
    });
}

impl PeerTable {
    pub fn new() -> Self {
        Self::default()
    }

    /// Deterministic snapshot for `NetEvent::Peers`.
    pub fn snapshot(&self) -> Vec<Peer> {
        let mut peers: Vec<Peer> = self.entries.values().map(|e| e.peer.clone()).collect();
        sort_peers(&mut peers);
        peers
    }

    pub fn get(&self, id: &str) -> Option<Peer> {
        self.entries.get(id).map(|e| e.peer.clone())
    }

    /// Look up a peer name by its TCP address (used for outgoing transfers).
    pub fn name_for_addr(&self, addr: SocketAddr) -> Option<String> {
        self.entries
            .values()
            .find(|e| e.peer.addr == addr)
            .map(|e| e.peer.name.clone())
    }

    /// Handle a UDP discovery hello.  Manual peers stay manual and keep the
    /// address the user connected to; only their identity/sharing fields are
    /// refreshed.  Returns true when the visible peer set changed.
    pub fn upsert_discovered(&mut self, peer: Peer) -> bool {
        let now = Instant::now();
        match self.entries.get_mut(&peer.id) {
            Some(entry) => {
                entry.last_seen = now;
                if entry.manual {
                    let mut changed = false;
                    if entry.peer.name != peer.name {
                        entry.peer.name = peer.name;
                        changed = true;
                    }
                    if entry.peer.platform != peer.platform {
                        entry.peer.platform = peer.platform;
                        changed = true;
                    }
                    if entry.peer.sharing != peer.sharing {
                        entry.peer.sharing = peer.sharing;
                        changed = true;
                    }
                    changed
                } else {
                    // Discovery updates the address from packet source IP +
                    // advertised TCP port, so DHCP changes are picked up.
                    if entry.peer != peer {
                        entry.peer = peer;
                        true
                    } else {
                        false
                    }
                }
            }
            None => {
                self.entries.insert(
                    peer.id.clone(),
                    PeerEntry {
                        peer,
                        manual: false,
                        last_seen: now,
                    },
                );
                true
            }
        }
    }

    /// Insert or refresh a persistent manual peer.  Returns true when the
    /// visible peer set changed (new peer, promotion from discovered, or any
    /// identity/address field changed).
    pub fn upsert_manual(&mut self, peer: Peer) -> bool {
        let now = Instant::now();
        match self.entries.get_mut(&peer.id) {
            Some(entry) => {
                let changed = !entry.manual || entry.peer != peer;
                entry.manual = true;
                entry.peer = peer;
                entry.last_seen = now;
                changed
            }
            None => {
                self.entries.insert(
                    peer.id.clone(),
                    PeerEntry {
                        peer,
                        manual: true,
                        last_seen: now,
                    },
                );
                true
            }
        }
    }

    /// Drop discovered peers not seen for [`PEER_EXPIRE_AFTER`].  Returns true
    /// when at least one peer was removed.
    pub fn expire(&mut self) -> bool {
        let before = self.entries.len();
        let now = Instant::now();
        self.entries
            .retain(|_, entry| entry.manual || now.duration_since(entry.last_seen) < PEER_EXPIRE_AFTER);
        self.entries.len() != before
    }

    /// All manual peers (targets for the periodic TCP hello refresh).
    pub fn manual_peers(&self) -> Vec<Peer> {
        let mut peers: Vec<Peer> = self
            .entries
            .values()
            .filter(|e| e.manual)
            .map(|e| e.peer.clone())
            .collect();
        sort_peers(&mut peers);
        peers
    }
}

/// Clean an untrusted display name for a peer.  Control characters are
/// stripped, surrounding whitespace removed, length capped, and an empty name
/// becomes "未知设备".
pub(crate) fn clean_peer_name(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .filter(|c| !c.is_control())
        .collect::<String>()
        .trim()
        .chars()
        .take(64)
        .collect();
    if cleaned.is_empty() {
        "未知设备".to_string()
    } else {
        cleaned
    }
}

/// Clean our own device name from config / `UpdateName`.  Returns `None` when
/// the resulting name is empty (callers keep the previous name).
pub(crate) fn clean_device_name(raw: &str) -> Option<String> {
    let cleaned: String = raw
        .chars()
        .filter(|c| !c.is_control())
        .collect::<String>()
        .trim()
        .chars()
        .take(64)
        .collect();
    if cleaned.is_empty() {
        None
    } else {
        Some(cleaned)
    }
}

/// Parse a user-supplied peer address:
/// * `1.2.3.4` -> default port
/// * `1.2.3.4:5000`
/// * `::1` / `[::1]` / `2001:db8::1` -> default port
/// * `[::1]:5000`
/// * lenient unbracketed IPv6 + port: `fe80::1:6000` -> `[fe80::1]:6000`
///   (the host:port split is tried *before* the bare-IpAddr parse, so the
///   documented IPv6+port form is not swallowed as a bare address with the
///   default port; bare addresses whose last group is numeric, like `::1` or
///   `2001:db8::1`, still parse as bare IPs because the prefix before the last
///   colon is not a valid IP)
pub(crate) fn parse_peer_addr(input: &str, default_port: u16) -> Option<SocketAddr> {
    let text = input.trim();
    if text.is_empty() {
        return None;
    }
    // 1. Canonical SocketAddr: "1.2.3.4:5000", "[::1]:5000".
    if let Ok(addr) = text.parse::<SocketAddr>() {
        return if addr.port() == 0 { None } else { Some(addr) };
    }
    // 2. Bracketed bare IPv6: "[::1]" -> default port.
    if text.starts_with('[') && text.ends_with(']') {
        let inner = &text[1..text.len() - 1];
        return inner
            .parse::<Ipv6Addr>()
            .ok()
            .map(|ip| SocketAddr::new(IpAddr::V6(ip), default_port));
    }
    // 3. Lenient unbracketed "IPv6:port" (e.g. "fe80::1:6000") before the bare
    //    IP parse.  A bare IPv6 whose last hextet is numeric ("::1",
    //    "2001:db8::1") has an invalid prefix before the final colon, so it
    //    falls through to step 4 and gets the default port.
    if let Some((host, port)) = text.rsplit_once(':') {
        let host = host.trim_start_matches('[').trim_end_matches(']');
        if !host.is_empty() && !port.is_empty() {
            if let (Ok(ip), Ok(port)) = (host.parse::<IpAddr>(), port.parse::<u16>()) {
                return if port == 0 {
                    None
                } else {
                    Some(SocketAddr::new(ip, port))
                };
            }
        }
    }
    // 4. Bare IPv4 / IPv6 literal -> default port.
    if let Ok(ip) = text.parse::<IpAddr>() {
        return Some(SocketAddr::new(ip, default_port));
    }
    None
}

/// Best-effort local IPv4 address for display next to the listening port.
pub(crate) fn detect_local_ip() -> String {
    if let Ok(ip) = local_ip_address::local_ip() {
        if !ip.is_loopback() && !ip.is_unspecified() {
            return ip.to_string();
        }
    }
    if let Ok(ifaces) = if_addrs::get_if_addrs() {
        let mut candidates: Vec<std::net::Ipv4Addr> = Vec::new();
        for iface in ifaces {
            if let if_addrs::IfAddr::V4(v4) = iface.addr {
                if !v4.is_loopback() && !v4.ip.is_unspecified() && !v4.ip.is_link_local() {
                    candidates.push(v4.ip);
                }
            }
        }
        // Prefer private LAN ranges, then anything else.
        candidates.sort_by_key(|ip| {
            let octets = ip.octets();
            let private = octets[0] == 10
                || (octets[0] == 172 && (16..=31).contains(&octets[1]))
                || (octets[0] == 192 && octets[1] == 168);
            if private { 0 } else { 1 }
        });
        if let Some(ip) = candidates.first() {
            return ip.to_string();
        }
    }
    "127.0.0.1".to_string()
}

/// Build a peer from a validated `FromInfo` received over a TCP connection.
/// If discovery/manual hello already knows the device we reuse its address;
/// otherwise the sender's advertised TCP port + the socket's source IP is used.
pub(crate) fn peer_from_info(
    table: &PeerTable,
    from: &super::protocol::FromInfo,
    remote: SocketAddr,
) -> Peer {
    let known = table.get(&from.device_id);
    let addr = known
        .as_ref()
        .map(|p| p.addr)
        .unwrap_or_else(|| {
            SocketAddr::new(
                remote.ip(),
                if from.tcp_port != 0 {
                    from.tcp_port
                } else {
                    remote.port()
                },
            )
        });
    Peer {
        id: from.device_id.clone(),
        name: clean_peer_name(&from.name),
        platform: from.platform,
        addr,
        sharing: known.as_ref().map(|p| p.sharing).unwrap_or(false),
    }
}

/// Peer built from a validated hello.  `addr` is computed by the caller.
pub(crate) fn peer_from_hello(
    hello: &super::protocol::Hello,
    port: u16,
    addr: SocketAddr,
    fallback_addr: SocketAddr,
) -> Peer {
    let addr = if port != 0 { addr } else { fallback_addr };
    Peer {
        id: hello.device_id.clone(),
        name: clean_peer_name(&hello.name),
        platform: hello.platform,
        addr,
        sharing: hello.sharing,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Platform;

    #[test]
    fn parse_addresses() {
        let def = 47890u16;
        assert_eq!(
            parse_peer_addr("192.168.1.5", def),
            Some("192.168.1.5:47890".parse().unwrap())
        );
        assert_eq!(
            parse_peer_addr("192.168.1.5:5000", def),
            Some("192.168.1.5:5000".parse().unwrap())
        );
        assert_eq!(
            parse_peer_addr(" 192.168.1.5:5000 ", def),
            Some("192.168.1.5:5000".parse().unwrap())
        );
        assert_eq!(
            parse_peer_addr("::1", def),
            Some("[::1]:47890".parse().unwrap())
        );
        assert_eq!(
            parse_peer_addr("[::1]", def),
            Some("[::1]:47890".parse().unwrap())
        );
        assert_eq!(
            parse_peer_addr("[::1]:6000", def),
            Some("[::1]:6000".parse().unwrap())
        );
        assert_eq!(
            parse_peer_addr("fe80::1:6000", def),
            Some("[fe80::1]:6000".parse().unwrap())
        );
        // Bare IPv6 addresses (numeric last hextet) still get the default port.
        assert_eq!(
            parse_peer_addr("2001:db8::1", def),
            Some("[2001:db8::1]:47890".parse().unwrap())
        );
        assert_eq!(
            parse_peer_addr("fe80::1", def),
            Some("[fe80::1]:47890".parse().unwrap())
        );
        // Lenient IPv6+port forms.
        assert_eq!(
            parse_peer_addr("::1:6000", def),
            Some("[::1]:6000".parse().unwrap())
        );
        assert_eq!(
            parse_peer_addr("2001:db8::1:47890", def),
            Some("[2001:db8::1]:47890".parse().unwrap())
        );
        assert_eq!(
            parse_peer_addr("[fe80::1]:6000", def),
            Some("[fe80::1]:6000".parse().unwrap())
        );
        assert_eq!(parse_peer_addr("", def), None);
        assert_eq!(parse_peer_addr("not an ip", def), None);
        assert_eq!(parse_peer_addr("example.com:80", def), None);
        assert_eq!(parse_peer_addr("192.168.1.5:0", def), None);
        assert_eq!(parse_peer_addr("192.168.1.5:99999", def), None);
    }

    #[test]
    fn clean_names() {
        assert_eq!(clean_peer_name("  Alice\n "), "Alice");
        assert_eq!(clean_peer_name("   "), "未知设备");
        assert_eq!(clean_peer_name(&"a".repeat(200)).chars().count(), 64);
        assert_eq!(clean_device_name("  Bob "), Some("Bob".into()));
        assert_eq!(clean_device_name(" \t "), None);
    }

    fn p(id: &str, name: &str, addr: &str) -> Peer {
        Peer {
            id: id.into(),
            name: name.into(),
            platform: Platform::Other,
            addr: addr.parse().unwrap(),
            sharing: false,
        }
    }

    #[test]
    fn manual_peers_never_expire_but_discovered_do() {
        let mut table = PeerTable::new();
        assert!(table.upsert_manual(p("m", "Manual", "10.0.0.2:47890")));
        assert!(table.upsert_discovered(p("d", "Discovered", "10.0.0.3:47890")));
        // Force expiry by backdating both entries.
        for entry in table.entries.values_mut() {
            entry.last_seen = Instant::now() - PEER_EXPIRE_AFTER - std::time::Duration::from_secs(1);
        }
        assert!(table.expire());
        let snap = table.snapshot();
        assert_eq!(snap.len(), 1);
        assert_eq!(snap[0].id, "m");
        assert!(table.manual_peers().iter().any(|x| x.id == "m"));
    }

    #[test]
    fn discovery_updates_discovered_addr_but_not_manual_addr() {
        let mut table = PeerTable::new();
        table.upsert_discovered(p("d", "D", "10.0.0.3:47890"));
        let mut newer = p("d", "D2", "10.0.0.9:5000");
        newer.sharing = true;
        assert!(table.upsert_discovered(newer));
        let got = table.get("d").unwrap();
        assert_eq!(got.addr.to_string(), "10.0.0.9:5000");
        assert!(got.sharing);
        assert_eq!(got.name, "D2");

        table.upsert_manual(p("m", "M", "10.0.0.2:47890"));
        let mut udp = p("m", "M2", "192.168.9.9:1111");
        udp.sharing = true;
        assert!(table.upsert_discovered(udp));
        let got = table.get("m").unwrap();
        assert_eq!(got.addr.to_string(), "10.0.0.2:47890");
        assert_eq!(got.name, "M2");
        assert!(got.sharing);
        // Same data again is not a change.
        let mut again = p("m", "M2", "192.168.9.9:1111");
        again.sharing = true;
        assert!(!table.upsert_discovered(again));
        assert!(table.manual_peers().iter().all(|x| x.id == "m"));
    }

    #[test]
    fn peer_from_info_prefers_known_addr() {
        let mut table = PeerTable::new();
        table.upsert_manual(p("known", "Known", "10.0.0.7:47890"));
        let from = super::super::protocol::FromInfo {
            device_id: "known".into(),
            name: "New Name".into(),
            platform: Platform::Macos,
            tcp_port: 1111,
        };
        let remote: SocketAddr = "10.0.0.8:50000".parse().unwrap();
        let peer = peer_from_info(&table, &from, remote);
        assert_eq!(peer.addr.to_string(), "10.0.0.7:47890");
        assert_eq!(peer.name, "New Name");
        let unknown = super::super::protocol::FromInfo {
            device_id: "unknown".into(),
            name: "".into(),
            platform: Platform::Other,
            tcp_port: 5000,
        };
        let peer = peer_from_info(&table, &unknown, remote);
        assert_eq!(peer.addr.to_string(), "10.0.0.8:5000");
        assert_eq!(peer.name, "未知设备");
    }
}
