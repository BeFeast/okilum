use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, ToSocketAddrs};

fn is_disallowed_ipv4(ip: Ipv4Addr, allow_loopback: bool) -> bool {
    if ip.is_loopback() {
        return !allow_loopback;
    }
    let [a, b, ..] = ip.octets();
    ip.is_private()
        || ip.is_link_local()
        || ip.is_unspecified()
        || ip.is_broadcast()
        || ip.is_multicast()
        || ip.is_documentation()
        || (a == 0)
        || (a == 100 && (64..128).contains(&b))
        || (a == 192 && b == 0)
        || (a == 198 && (b == 18 || b == 19))
        || (a >= 240)
}

fn is_disallowed_ipv6(ip: Ipv6Addr, allow_loopback: bool) -> bool {
    if ip.is_loopback() {
        return !allow_loopback;
    }
    if let Some(v4) = ip.to_ipv4_mapped() {
        return is_disallowed_ipv4(v4, allow_loopback);
    }
    let first = ip.segments()[0];
    ip.is_unspecified()
        || ip.is_multicast()
        || (first & 0xfe00) == 0xfc00
        || (first & 0xffc0) == 0xfe80
}

fn is_disallowed_ip(ip: IpAddr, allow_loopback: bool) -> bool {
    match ip {
        IpAddr::V4(v4) => is_disallowed_ipv4(v4, allow_loopback),
        IpAddr::V6(v6) => is_disallowed_ipv6(v6, allow_loopback),
    }
}

pub(super) fn resolve_public_host(
    url: &url::Url,
    allow_loopback: bool,
) -> anyhow::Result<Vec<SocketAddr>> {
    anyhow::ensure!(
        matches!(url.scheme(), "http" | "https"),
        "Unsupported URL scheme"
    );
    let port = url
        .port_or_known_default()
        .ok_or_else(|| anyhow::anyhow!("Missing port"))?;
    match url.host() {
        Some(url::Host::Ipv4(ip)) => {
            anyhow::ensure!(
                !is_disallowed_ipv4(ip, allow_loopback),
                "Blocked non-public IP address"
            );
            Ok(vec![SocketAddr::new(IpAddr::V4(ip), port)])
        }
        Some(url::Host::Ipv6(ip)) => {
            anyhow::ensure!(
                !is_disallowed_ipv6(ip, allow_loopback),
                "Blocked non-public IP address"
            );
            Ok(vec![SocketAddr::new(IpAddr::V6(ip), port)])
        }
        Some(url::Host::Domain(domain)) => {
            let lower = domain.trim_end_matches('.').to_ascii_lowercase();
            let is_localhost = lower == "localhost" || lower.ends_with(".localhost");
            if is_localhost && !allow_loopback {
                anyhow::bail!("Blocked localhost host");
            }
            if lower.ends_with(".local") || lower.ends_with(".internal") {
                anyhow::bail!("Blocked local network host");
            }
            let addrs: Vec<SocketAddr> = (domain, port)
                .to_socket_addrs()
                .map_err(|e| anyhow::anyhow!("DNS resolution failed: {e}"))?
                .collect();
            anyhow::ensure!(!addrs.is_empty(), "No addresses resolved for host");
            for addr in &addrs {
                anyhow::ensure!(
                    !is_disallowed_ip(addr.ip(), allow_loopback),
                    "Blocked non-public resolved address"
                );
            }
            Ok(addrs)
        }
        None => anyhow::bail!("URL has no host"),
    }
}
