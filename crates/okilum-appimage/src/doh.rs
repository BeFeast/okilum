//! DNS-over-HTTPS fallback for resolving `updates.befeast.com` when the system
//! resolver fails or stalls (#3472).
//!
//! Fallback endpoints are contacted by pinned IP address (no system DNS lookup)
//! with full TLS certificate verification. Resolved addresses are fed to a
//! per-check reqwest client. HTTPS requests still use the update hostname for
//! SNI and certificate verification.
use anyhow::{bail, ensure, Context, Result};
use serde::Deserialize;
use std::{
    io::Read,
    net::{IpAddr, Ipv4Addr, SocketAddr, ToSocketAddrs},
    sync::{mpsc, LazyLock},
    time::{Duration, Instant},
};

pub(super) const UPDATE_HOST: &str = "updates.befeast.com";
const UPDATE_PORT: u16 = 443;

/// Maximum time to wait on system DNS before falling back to DoH when fallback
/// is enabled. Keeps enough headroom inside the 10 s metadata / 12 s check
/// deadline for DoH + HTTPS metadata fetch + signature verification.
const SYSTEM_DNS_FALLBACK_BUDGET: Duration = Duration::from_secs(3);
const DOH_ENDPOINT_BUDGET: Duration = Duration::from_secs(2);
const MAX_DOH_RESPONSE_BYTES: u64 = 64 * 1024;

#[derive(Debug)]
pub(super) struct HostResolution {
    pub(super) used_fallback_dns: bool,
    pub(super) addrs: Vec<SocketAddr>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct DohEndpoint {
    pub name: &'static str,
    pub host: &'static str,
    pub ip: IpAddr,
    pub path: &'static str,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RecordType {
    A,
    Aaaa,
}

impl RecordType {
    fn query_value(self) -> &'static str {
        match self {
            Self::A => "A",
            Self::Aaaa => "AAAA",
        }
    }

    fn code(self) -> u16 {
        match self {
            Self::A => 1,
            Self::Aaaa => 28,
        }
    }

    fn matches(self, ip: IpAddr) -> bool {
        match self {
            Self::A => ip.is_ipv4(),
            Self::Aaaa => ip.is_ipv6(),
        }
    }
}

const DOH_ENDPOINTS: [DohEndpoint; 2] = [
    DohEndpoint {
        name: "Cloudflare",
        host: "cloudflare-dns.com",
        ip: IpAddr::V4(Ipv4Addr::new(1, 1, 1, 1)),
        path: "/dns-query",
    },
    DohEndpoint {
        name: "Google",
        host: "dns.google",
        ip: IpAddr::V4(Ipv4Addr::new(8, 8, 8, 8)),
        path: "/resolve",
    },
];

#[derive(Deserialize)]
struct DohResponse {
    #[serde(rename = "Status")]
    status: u16,
    #[serde(rename = "Answer", default)]
    answer: Vec<DohAnswer>,
}

#[derive(Deserialize)]
struct DohAnswer {
    #[serde(rename = "type")]
    record_type: u16,
    data: String,
}

// Keep the DoH runtime alive across requests so dropping the last blocking
// client cannot extend the check's deadline.
static DOH_CLIENT: LazyLock<Result<reqwest::blocking::Client>> = LazyLock::new(|| {
    let mut builder = super::client_builder().no_proxy();
    for endpoint in DOH_ENDPOINTS {
        builder = builder.resolve(endpoint.host, SocketAddr::new(endpoint.ip, 443));
    }
    Ok(builder.build()?)
});

fn uses_https_proxy() -> bool {
    // Proxies normally resolve the update host themselves. Honor NO_PROXY
    // before deciding whether this request is direct.
    // reqwest gives an explicitly empty NO_PROXY precedence over no_proxy.
    let no_proxy = std::env::var("NO_PROXY")
        .or_else(|_| std::env::var("no_proxy"))
        .unwrap_or_default();
    !bypasses_proxy(&no_proxy)
        && ["HTTPS_PROXY", "https_proxy", "ALL_PROXY", "all_proxy"]
            .into_iter()
            .any(|key| std::env::var_os(key).is_some_and(|value| !value.is_empty()))
}

fn bypasses_proxy(no_proxy: &str) -> bool {
    no_proxy.split(',').any(|entry| {
        // Match reqwest's automatic proxy rules. A port suffix or a partial
        // wildcard is a literal entry there, so never bypass a proxy for one.
        let entry = entry.trim().to_ascii_lowercase();
        let domain = entry.strip_prefix('.').unwrap_or(&entry);
        entry == "*"
            || UPDATE_HOST == domain
            || UPDATE_HOST
                .strip_suffix(domain)
                .is_some_and(|prefix| prefix.ends_with('.'))
    })
}

/// Resolve `updates.befeast.com` once via system DNS, falling back to
/// DNS-over-HTTPS (Cloudflare 1.1.1.1, then Google dns.google 8.8.8.8) when
/// system DNS fails or stalls and `allow_doh` is enabled.
pub(super) fn resolve_update_host(
    allow_doh: bool,
    deadline: Instant,
) -> Result<Option<HostResolution>> {
    if uses_https_proxy() {
        return Ok(None);
    }
    resolve_host_with(
        allow_doh,
        deadline,
        SYSTEM_DNS_FALLBACK_BUDGET,
        system_lookup,
        live_doh_query,
    )
}

fn system_lookup(host: &str, port: u16) -> Result<Vec<SocketAddr>> {
    Ok((host, port).to_socket_addrs()?.collect())
}

fn live_doh_query(
    endpoint: DohEndpoint,
    host: &str,
    record_type: RecordType,
    timeout: Duration,
) -> Result<String> {
    let client = DOH_CLIENT
        .as_ref()
        .map_err(|error| anyhow::anyhow!("Could not create DoH client: {error}"))?;
    let url = format!(
        "https://{}{}?name={host}&type={}",
        endpoint.host,
        endpoint.path,
        record_type.query_value()
    );
    let response = client
        .get(url)
        .header("Accept", "application/dns-json")
        .timeout(timeout)
        .send()?
        .error_for_status()?;
    let mut bytes = Vec::new();
    response
        .take(MAX_DOH_RESPONSE_BYTES + 1)
        .read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() as u64 <= MAX_DOH_RESPONSE_BYTES,
        "DoH response exceeds size limit"
    );
    String::from_utf8(bytes).context("DoH response is not valid UTF-8")
}

fn is_public_doh_address(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => {
            let [first, second, third, _] = ip.octets();
            !ip.is_private()
                && !ip.is_loopback()
                && !ip.is_link_local()
                && !ip.is_documentation()
                && !matches!(
                    (first, second, third),
                    (0 | 224..=255, _, _) // This network, multicast, reserved, broadcast
                        | (100, 64..=127, _) // Shared address space
                        | (192, 0, 0) | (192, 88, 99) // Protocol assignments and 6to4 relay
                        | (198, 18..=19, _) // Benchmarking
                )
        }
        IpAddr::V6(ip) => {
            let [first, second, ..] = ip.segments();
            // Require native global unicast (2000::/3). In particular, exclude
            // IPv4-mapped and IPv4-compatible addresses and well-known NAT64.
            (0x2000..=0x3fff).contains(&first)
                && !matches!(
                    (first, second),
                    (0x2001, 0..=0x01ff) // IETF protocol assignments (including Teredo)
                        | (0x2001, 0x0db8) | (0x3fff, 0..=0x0fff) // Documentation
                        | (0x2002, _) // 6to4
                )
        }
    }
}

fn parse_doh_json(body: &str, record_type: RecordType, port: u16) -> Result<Vec<SocketAddr>> {
    let parsed: DohResponse = serde_json::from_str(body).context("Invalid DoH JSON response")?;
    ensure!(
        parsed.status == 0,
        "DoH resolver returned DNS status {}",
        parsed.status
    );
    let mut addrs = Vec::new();
    for answer in parsed.answer {
        if answer.record_type != record_type.code() {
            continue;
        }
        if let Ok(ip) = answer.data.trim().parse::<IpAddr>() {
            let addr = SocketAddr::new(ip, port);
            if record_type.matches(ip) && is_public_doh_address(ip) && !addrs.contains(&addr) {
                addrs.push(addr);
            }
        }
    }
    Ok(addrs)
}

fn lookup_with_timeout(
    budget: Duration,
    lookup: impl FnOnce(&str, u16) -> Result<Vec<SocketAddr>> + Send + 'static,
) -> Result<Vec<SocketAddr>> {
    let (tx, rx) = mpsc::sync_channel(1);
    std::thread::Builder::new().spawn(move || {
        let _ = tx.send(lookup(UPDATE_HOST, UPDATE_PORT));
    })?;
    let addrs = rx
        .recv_timeout(budget)
        .context("system DNS did not complete")??;
    ensure!(!addrs.is_empty(), "system DNS returned no addresses");
    Ok(addrs)
}

fn resolve_host_with<S, D>(
    allow_doh: bool,
    deadline: Instant,
    system_budget: Duration,
    system: S,
    mut doh: D,
) -> Result<Option<HostResolution>>
where
    S: FnOnce(&str, u16) -> Result<Vec<SocketAddr>> + Send + 'static,
    D: FnMut(DohEndpoint, &str, RecordType, Duration) -> Result<String>,
{
    let host = UPDATE_HOST;
    let port = UPDATE_PORT;
    let remaining = deadline.saturating_duration_since(Instant::now());
    ensure!(!remaining.is_zero(), "The update check timed out");

    if !allow_doh {
        return Ok(None);
    }
    let system_error = match lookup_with_timeout(remaining.min(system_budget), system) {
        Ok(addrs) => {
            return Ok(Some(HostResolution {
                used_fallback_dns: false,
                addrs,
            }));
        }
        Err(error) => error,
    };

    let mut last_error: Option<anyhow::Error> = None;
    for endpoint in DOH_ENDPOINTS {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            bail!("The update check timed out");
        }
        let endpoint_budget = remaining.min(DOH_ENDPOINT_BUDGET);

        match query_endpoint(&mut doh, endpoint, host, port, endpoint_budget) {
            Ok(addrs) if !addrs.is_empty() => {
                ensure!(Instant::now() < deadline, "The update check timed out");
                return Ok(Some(HostResolution {
                    used_fallback_dns: true,
                    addrs,
                }));
            }
            Ok(_) => {
                last_error = Some(anyhow::anyhow!(
                    "{} DoH returned no addresses for {host}",
                    endpoint.name
                ));
            }
            Err(error) => {
                last_error = Some(error.context(format!("{} DoH lookup failed", endpoint.name)));
            }
        }
    }

    ensure!(Instant::now() < deadline, "The update check timed out");
    match last_error {
        Some(error) => {
            bail!("Could not resolve {host} (system DNS: {system_error}; fallback DNS: {error})")
        }
        None => bail!("Could not resolve {host} ({system_error})"),
    }
}

fn query_endpoint<D>(
    doh: &mut D,
    endpoint: DohEndpoint,
    host: &str,
    port: u16,
    budget: Duration,
) -> Result<Vec<SocketAddr>>
where
    D: FnMut(DohEndpoint, &str, RecordType, Duration) -> Result<String>,
{
    let start = Instant::now();
    let body = doh(endpoint, host, RecordType::A, budget)?;
    let addrs = parse_doh_json(&body, RecordType::A, port)?;
    if !addrs.is_empty() {
        return Ok(addrs);
    }
    let remaining = budget.saturating_sub(start.elapsed());
    if remaining.is_zero() {
        return Ok(Vec::new());
    }
    let body = doh(endpoint, host, RecordType::Aaaa, remaining)?;
    parse_doh_json(&body, RecordType::Aaaa, port)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::net::{Ipv6Addr, TcpListener};

    #[test]
    fn no_proxy_requires_a_match_supported_by_reqwest() {
        for entry in [
            "*",
            "beFeast.com",
            " , .befeast.com",
            ".updates.befeast.com",
        ] {
            assert!(bypasses_proxy(entry), "{entry:?}");
        }
        for entry in [
            "",
            "feast.com",
            "updates.befeast.com:443",
            "*.befeast.com",
            "..befeast.com",
            "befeast.com.evil.example",
            ".*",
        ] {
            assert!(!bypasses_proxy(entry), "{entry:?}");
        }
    }

    #[test]
    fn stalled_system_dns_falls_back_to_doh_within_deadline() {
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut queried = Vec::new();
        let (release, stall) = mpsc::channel::<()>();
        let resolved = resolve_host_with(
            true,
            deadline,
            Duration::from_millis(50),
            move |_, _| {
                // The resolver is blocked until the caller has returned.
                let _ = stall.recv();
                bail!("test resolver released")
            },
            |endpoint, host, rtype, _timeout| {
                queried.push((endpoint.name, host.to_string(), rtype));
                Ok(r#"{"Status":0,"Answer":[{"name":"updates.befeast.com.","type":1,"TTL":60,"data":"104.21.39.247"}]}"#.into())
            },
        )
        .unwrap()
        .unwrap();

        drop(release);
        assert!(resolved.used_fallback_dns);
        assert_eq!(
            resolved.addrs,
            vec![SocketAddr::new(
                IpAddr::V4(Ipv4Addr::new(104, 21, 39, 247)),
                443
            )]
        );
        assert_eq!(
            queried,
            vec![("Cloudflare", UPDATE_HOST.into(), RecordType::A)]
        );
        assert!(Instant::now() < deadline);
    }

    #[test]
    fn failed_system_dns_tries_cloudflare_then_google_doh() {
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut endpoints = Vec::new();
        let resolved = resolve_host_with(
            true,
            deadline,
            Duration::from_secs(2),
            |_, _| bail!("EAI_AGAIN"),
            |endpoint, _host, rtype, _timeout| {
                endpoints.push((endpoint.name, rtype));
                if endpoint.name == "Cloudflare" {
                    bail!("connection refused");
                }
                if rtype == RecordType::A {
                    return Ok(r#"{"Status":0,"Answer":[]}"#.into());
                }
                Ok(r#"{"Status":0,"Answer":[{"name":"updates.befeast.com.","type":28,"TTL":60,"data":"2606:4700::42"}]}"#.into())
            },
        )
        .unwrap()
        .unwrap();

        assert!(resolved.used_fallback_dns);
        assert_eq!(
            resolved.addrs,
            vec![SocketAddr::new(
                IpAddr::V6("2606:4700::42".parse::<Ipv6Addr>().unwrap()),
                443
            )]
        );
        assert_eq!(
            endpoints,
            vec![
                ("Cloudflare", RecordType::A),
                ("Google", RecordType::A),
                ("Google", RecordType::Aaaa),
            ]
        );
    }

    fn dns_response(record_type: RecordType, addresses: &[&str]) -> String {
        let answers: Vec<_> = addresses
            .iter()
            .map(|address| serde_json::json!({ "type": record_type.code(), "data": address }))
            .collect();
        serde_json::json!({ "Status": 0, "Answer": answers }).to_string()
    }

    fn assert_only_public_answer(record_type: RecordType, excluded: &[&str], public: &str) {
        let mut addresses = excluded.to_vec();
        addresses.push(public);
        let body = dns_response(record_type, &addresses);
        assert_eq!(
            parse_doh_json(&body, record_type, UPDATE_PORT).unwrap(),
            [SocketAddr::new(public.parse().unwrap(), UPDATE_PORT)]
        );
    }

    #[test]
    fn review_3500_filters_nonpublic_ipv4() {
        assert_only_public_answer(
            RecordType::A,
            &[
                "0.0.0.0",
                "0.1.2.3",
                "127.9.8.7",
                "10.2.3.4",
                "172.31.2.3",
                "192.168.1.2",
                "169.254.169.254",
                "100.64.0.1",
                "100.127.255.254",
                "224.0.0.1",
                "239.255.255.250",
                "255.255.255.255",
                "192.0.2.1",
                "198.51.100.2",
                "203.0.113.3",
                "198.19.0.1",
                "240.0.0.1",
            ],
            "104.21.39.247",
        );
    }

    #[test]
    fn review_3500_filters_nonpublic_ipv6() {
        assert_only_public_answer(
            RecordType::Aaaa,
            &[
                "::",
                "::1",
                "fc00::1",
                "fd00::1",
                "fe80::1",
                "febf::1",
                "ff02::1",
                "2001:db8::1",
                "3fff:fff::1",
            ],
            "2606:4700::1234",
        );
    }

    #[test]
    fn review_3500_filters_embedded_nonpublic_ipv4() {
        assert_only_public_answer(
            RecordType::Aaaa,
            &[
                "::ffff:127.0.0.1",
                "::127.0.0.1",
                "::ffff:0.0.0.0",
                "::ffff:192.168.0.1",
                "::169.254.169.254",
                "::ffff:100.64.0.1",
                "::ffff:224.0.0.1",
                "::255.255.255.255",
                "::ffff:192.0.2.1",
            ],
            "2606:4700::1234",
        );
    }

    #[test]
    fn review_3500_sinkhole_answer_fails_over_to_second_provider() {
        let mut queries = Vec::new();
        let resolution = resolve_host_with(
            true,
            Instant::now() + Duration::from_secs(5),
            Duration::from_secs(1),
            |_, _| bail!("system resolver unreachable"),
            |endpoint, _, record, _| {
                queries.push((endpoint.name, record));
                let addresses: &[_] = match (endpoint.name, record) {
                    ("Cloudflare", RecordType::A) => &["0.0.0.0", "127.0.0.1"],
                    ("Cloudflare", RecordType::Aaaa) => &["::1", "::ffff:169.254.169.254"],
                    ("Google", RecordType::A) => &["104.21.39.247"],
                    _ => panic!("unexpected DoH query"),
                };
                Ok(dns_response(record, addresses))
            },
        )
        .unwrap()
        .unwrap();

        assert!(resolution.used_fallback_dns);
        assert_eq!(resolution.addrs, ["104.21.39.247:443".parse().unwrap()]);
        assert_eq!(
            queries,
            [
                ("Cloudflare", RecordType::A),
                ("Cloudflare", RecordType::Aaaa),
                ("Google", RecordType::A),
            ]
        );
    }

    #[test]
    fn doh_failure_returns_visible_error_for_retry() {
        let deadline = Instant::now() + Duration::from_secs(5);
        let error = resolve_host_with(
            true,
            deadline,
            Duration::from_millis(50),
            |_, _| bail!("system resolver unreachable"),
            |endpoint, _, _, _| bail!("{} blocked", endpoint.name),
        )
        .unwrap_err();

        let message = error.to_string();
        assert!(message.contains("system DNS"), "{message}");
        assert!(message.contains("fallback DNS"), "{message}");
    }

    #[test]
    fn opt_out_leaves_resolution_to_the_normal_http_client() {
        let resolution = resolve_host_with(
            false,
            Instant::now() + Duration::from_secs(1),
            Duration::from_millis(20),
            |_, _| panic!("the normal HTTP client owns system DNS when opted out"),
            |_, _, _, _| panic!("DoH must not be contacted when opted out"),
        )
        .unwrap();
        assert!(resolution.is_none());
    }

    #[test]
    fn parse_doh_json_filters_records_and_rejects_errors() {
        let body = r#"{
            "Status": 0,
            "Answer": [
                {"name": "updates.befeast.com.", "type": 5, "TTL": 60, "data": "cdn.example.net."},
                {"name": "cdn.example.net.", "type": 1, "TTL": 60, "data": "104.21.39.247"},
                {"name": "cdn.example.net.", "type": 1, "TTL": 60, "data": "104.21.39.247"},
                {"name": "cdn.example.net.", "type": 1, "TTL": 60, "data": "not-an-ip"},
                {"name": "cdn.example.net.", "type": 1, "TTL": 60, "data": "172.67.149.95"}
            ]
        }"#;
        let addrs = parse_doh_json(body, RecordType::A, 443).unwrap();
        assert_eq!(
            addrs,
            vec![
                SocketAddr::new(IpAddr::V4(Ipv4Addr::new(104, 21, 39, 247)), 443),
                SocketAddr::new(IpAddr::V4(Ipv4Addr::new(172, 67, 149, 95)), 443),
            ]
        );
        assert!(parse_doh_json(r#"{"Status":3}"#, RecordType::A, 443).is_err());
    }

    #[test]
    fn fallback_address_is_used_for_update_tls_with_the_original_hostname() {
        // Bind a local listener that replies with plain HTTP instead of a valid
        // TLS certificate for updates.befeast.com. Inject loopback at the HTTPS
        // client boundary to check the address override and TLS handshake.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let client = super::super::resolved_client(&[addr]).unwrap();
        let server = std::thread::spawn(move || {
            listener.set_nonblocking(true).unwrap();
            let deadline = Instant::now() + Duration::from_secs(3);
            loop {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        // Read the TLS ClientHello and send an invalid response.
                        stream
                            .set_read_timeout(Some(Duration::from_secs(1)))
                            .unwrap();
                        let mut header = [0; 5];
                        stream.read_exact(&mut header).unwrap();
                        assert_eq!(header[0], 22, "expected a TLS handshake");
                        let mut hello =
                            vec![0; u16::from_be_bytes([header[3], header[4]]) as usize];
                        stream.read_exact(&mut hello).unwrap();
                        stream.write_all(b"HTTP/1.1 200 OK\r\n\r\n").unwrap();
                        return hello;
                    }
                    Err(error)
                        if error.kind() == std::io::ErrorKind::WouldBlock
                            && Instant::now() < deadline =>
                    {
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    Err(error) => {
                        panic!("HTTPS request did not reach the resolved address: {error}")
                    }
                }
            }
        });

        let err = client
            .get(format!(
                "https://{UPDATE_HOST}:{}/okilum/linux/beta/latest.json",
                addr.port()
            ))
            .timeout(Duration::from_secs(3))
            .send()
            .unwrap_err();
        let hello = server.join().unwrap();
        assert!(hello
            .windows(UPDATE_HOST.len())
            .any(|bytes| bytes == UPDATE_HOST.as_bytes()));
        assert!(
            err.is_connect() || err.is_request(),
            "expected TLS handshake error, got: {err}"
        );
    }
}
