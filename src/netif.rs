//! Network adapters the server can listen on.

use std::net::Ipv4Addr;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Adapter {
    /// What Windows calls the adapter, e.g. "Ethernet" or "Wi-Fi".
    pub name: String,
    pub ip: Ipv4Addr,
    pub up: bool,
}

impl Adapter {
    pub fn label(&self) -> String {
        if self.ip.is_unspecified() {
            "All network adapters".into()
        } else if self.up {
            format!("{}  ({})", self.name, self.ip)
        } else {
            format!("{}  ({}, disconnected)", self.name, self.ip)
        }
    }
}

/// The "every adapter" choice, listening on 0.0.0.0.
pub fn all_adapters() -> Adapter {
    Adapter { name: "All network adapters".into(), ip: Ipv4Addr::UNSPECIFIED, up: true }
}

/// Lists IPv4 adapters, with "all adapters" first and loopback last.
pub fn list() -> Vec<Adapter> {
    let mut found: Vec<Adapter> = if_addrs::get_if_addrs()
        .unwrap_or_default()
        .into_iter()
        .filter_map(|i| match i.addr {
            if_addrs::IfAddr::V4(v4) => Some(Adapter {
                name: i.name.clone(),
                ip: v4.ip,
                up: !matches!(i.oper_status, if_addrs::IfOperStatus::Down),
            }),
            _ => None,
        })
        .collect();
    found.sort_by_key(|a| (a.ip.is_loopback(), !a.up, a.ip.is_link_local(), a.name.to_lowercase()));
    found.dedup_by(|a, b| a.ip == b.ip);
    let mut out = vec![all_adapters()];
    out.extend(found);
    out
}

/// The addresses people can actually type to reach the server.
pub fn reachable_addresses(bind_ip: Ipv4Addr) -> Vec<Ipv4Addr> {
    if !bind_ip.is_unspecified() {
        return vec![bind_ip];
    }
    let mut ips: Vec<Ipv4Addr> = list()
        .into_iter()
        .filter(|a| !a.ip.is_unspecified() && a.up && !a.ip.is_loopback() && !a.ip.is_link_local())
        .map(|a| a.ip)
        .collect();
    if ips.is_empty() {
        ips.push(Ipv4Addr::LOCALHOST);
    }
    ips
}

#[cfg(test)]
mod tests {
    #[test]
    fn lists_all_first() {
        let l = super::list();
        assert!(l[0].ip.is_unspecified());
        assert!(l.iter().any(|a| a.ip.is_loopback()));
    }
}
