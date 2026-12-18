//! LAN address discovery and the machine address list advertised to connect.
//!
//! The daemon cannot discover every NAT mapping, so it advertises the addresses
//! it can prove it is bound to: the network listener's interface addresses
//! (LAN and tailnet), and the relay. A client probes them in order and falls
//! back to the relay, which is always advertised while the daemon is signed in.
//!
//! Discovery never needs a default route: it enumerates the host's interfaces,
//! so an isolated LAN still yields the address a phone must dial. The
//! `8.8.8.8` route probe is kept only to *order* the list (the routing table's
//! preferred address first), never to find addresses in the first place.

use std::net::{IpAddr, SocketAddr, UdpSocket};

use crate::config::Config;
use crate::remote::TailscaleMode;

/// The host's primary non-loopback IPv4 address, as the routing table would
/// use it for outbound traffic.
///
/// This sends no traffic (a UDP `connect` only consults the routing table) and
/// returns `None` on a host with no default route. It is a hint for ordering,
/// not the discovery mechanism: see [`interface_addresses`].
pub fn local_ipv4() -> Option<IpAddr> {
    for probe in ["8.8.8.8:80", "1.1.1.1:80"] {
        let socket = UdpSocket::bind("0.0.0.0:0").ok()?;
        if socket.connect(probe).is_err() {
            continue;
        }
        let Ok(local) = socket.local_addr() else {
            continue;
        };
        if let IpAddr::V4(ip) = local.ip()
            && !ip.is_loopback()
            && !ip.is_unspecified()
        {
            return Some(IpAddr::V4(ip));
        }
    }
    None
}

/// Every usable non-loopback address on this host, most preferred first.
///
/// IPv4 comes before IPv6 unless the routing table prefers an IPv4 address, in
/// which case that address leads. Link-local addresses (IPv4 `169.254/16` and
/// IPv6 `fe80::/10`), proxy TUN fake-IP addresses (`198.18.0.0/15`),
/// loopback interfaces and obvious container/bridge interfaces are skipped;
/// tailnet addresses (`tailscale0`, `utun*`) are kept.
///
/// An empty result is normal on a host with only loopback, so callers must
/// treat "no address" as a state rather than an error.
pub fn interface_addresses() -> Vec<IpAddr> {
    ordered_addresses(enumerate_interfaces(), local_ipv4())
}

/// Orders reported interfaces into the advertised list.
///
/// Split out so "no interfaces" is testable: an empty input yields an empty
/// list rather than an error or a panic.
fn ordered_addresses(interfaces: Vec<(String, IpAddr)>, preferred: Option<IpAddr>) -> Vec<IpAddr> {
    let mut physical = Vec::new();
    let mut virtual_ = Vec::new();
    for (name, ip) in interfaces {
        if !is_usable(ip) {
            continue;
        }
        let bucket = if is_virtual_interface(&name) {
            &mut virtual_
        } else {
            &mut physical
        };
        if !bucket.contains(&ip) {
            bucket.push(ip);
        }
    }

    // A container-heavy host may have nothing but bridge addresses; they are
    // still better than refusing to pair, so fall back to them.
    let mut candidates = physical;
    if candidates.is_empty() {
        candidates = virtual_;
    }
    // Stable split keeps IPv4 ahead of IPv6 while preserving interface order.
    candidates.sort_by_key(|ip| match ip {
        IpAddr::V4(_) => 0,
        IpAddr::V6(_) => 1,
    });

    let mut out = Vec::new();
    if let Some(ip) = preferred
        && is_usable(ip)
        && !out.contains(&ip)
    {
        out.push(ip);
    }
    for ip in candidates {
        if !out.contains(&ip) {
            out.push(ip);
        }
    }
    out
}

/// The dial candidates a device should try for a listener on `port`.
///
/// IPv6 addresses render as `[addr]:port`, which is what `SocketAddr`'s
/// `Display` produces and what the pairing payload expects.
pub fn addresses_for_port(port: u16) -> Vec<String> {
    interface_addresses()
        .into_iter()
        .map(|ip| SocketAddr::new(ip, port).to_string())
        .collect()
}

/// Whether `ip` is a proxy's TUN fake-IP address.
///
/// Clash, Surge, sing-box and mihomo in TUN mode give the computer an
/// address from the RFC 2544 benchmarking range `198.18.0.0/15` (and, for
/// IPv6, `fdfe:dcba:9876::/48`) on a virtual interface, and route the default
/// route through it. Nothing else can reach that address, so a phone that
/// dials it waits for a timeout before it tries the real one.
fn is_proxy_fake_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => {
            let [first, second, ..] = ip.octets();
            first == 198 && second & 0xfe == 18
        }
        IpAddr::V6(ip) => {
            let segments = ip.segments();
            segments[0] == 0xfdfe && segments[1] == 0xdcba && segments[2] == 0x9876
        }
    }
}

/// Whether an address is worth advertising.
fn is_usable(ip: IpAddr) -> bool {
    if is_proxy_fake_ip(ip) {
        return false;
    }
    match ip {
        IpAddr::V4(ip) => {
            !ip.is_loopback() && !ip.is_unspecified() && !ip.is_link_local() && !ip.is_broadcast()
        }
        IpAddr::V6(ip) => {
            !ip.is_loopback()
                && !ip.is_unspecified()
                // fe80::/10 link-local
                && (ip.segments()[0] & 0xffc0) != 0xfe80
                // ff00::/8 multicast
                && (ip.segments()[0] & 0xff00) != 0xff00
                // IPv4-mapped addresses belong on the IPv4 list.
                && !matches!(ip.to_ipv4_mapped(), Some(mapped) if !is_usable(IpAddr::V4(mapped)))
        }
    }
}

/// Container and bridge interfaces that are not reachable from another
/// device. Cheap name matching; an unusual hypervisor may still leak one.
fn is_virtual_interface(name: &str) -> bool {
    const PREFIXES: [&str; 8] = [
        "docker", "veth", "virbr", "br-", "cni", "podman", "lxc", "vmnet",
    ];
    PREFIXES.iter().any(|prefix| name.starts_with(prefix))
}

/// Every `(interface name, address)` pair the OS reports.
#[cfg(unix)]
fn enumerate_interfaces() -> Vec<(String, IpAddr)> {
    use std::ffi::CStr;
    use std::net::{Ipv4Addr, Ipv6Addr};

    let mut out = Vec::new();
    // SAFETY: `getifaddrs` initialises the list head and `freeifaddrs` releases
    // it once; every pointer dereference below is checked for null first.
    unsafe {
        let mut head: *mut libc::ifaddrs = std::ptr::null_mut();
        if libc::getifaddrs(&mut head) != 0 {
            return out;
        }
        let mut current = head;
        while !current.is_null() {
            let entry = &*current;
            let name = if entry.ifa_name.is_null() {
                String::new()
            } else {
                CStr::from_ptr(entry.ifa_name)
                    .to_string_lossy()
                    .into_owned()
            };
            let loopback = entry.ifa_flags & libc::IFF_LOOPBACK as u32 != 0;
            let up = entry.ifa_flags & libc::IFF_UP as u32 != 0;
            if !entry.ifa_addr.is_null() && up && !loopback {
                let family = (*entry.ifa_addr).sa_family as i32;
                if family == libc::AF_INET {
                    let addr = &*(entry.ifa_addr as *const libc::sockaddr_in);
                    out.push((
                        name,
                        IpAddr::V4(Ipv4Addr::from(addr.sin_addr.s_addr.to_ne_bytes())),
                    ));
                } else if family == libc::AF_INET6 {
                    let addr = &*(entry.ifa_addr as *const libc::sockaddr_in6);
                    out.push((name, IpAddr::V6(Ipv6Addr::from(addr.sin6_addr.s6_addr))));
                }
            }
            current = entry.ifa_next;
        }
        libc::freeifaddrs(head);
    }
    out
}

/// Platforms without `getifaddrs` fall back to the route probe.
#[cfg(not(unix))]
fn enumerate_interfaces() -> Vec<(String, IpAddr)> {
    match local_ipv4() {
        Some(ip) => vec![(String::new(), ip)],
        None => Vec::new(),
    }
}

/// Every candidate a client should try, most preferred first.
///
/// `relay_url` is the connect base URL; it is rendered as `relay:<url>` so a
/// client knows to open an authenticated relay session rather than dial a
/// WebSocket at that path.
///
/// LAN candidates are advertised only while network access is on, and always on
/// the network listener's port: an address on the loopback port would be a
/// dead end. An explicit `--extra-bind` is advertised as given, and the relay
/// entry is unchanged.
pub fn advertised_addresses(config: &Config, relay_url: Option<&str>) -> Vec<String> {
    let mut out = Vec::new();
    let mut push = |address: String| {
        if !address.is_empty() && !out.contains(&address) {
            out.push(address);
        }
    };

    if let Some(extra) = config.extra_bind
        && !extra.ip().is_loopback()
    {
        push(extra.to_string());
    }
    if config.network_access_enabled() {
        if config.network_port != 0 {
            for address in addresses_for_port(config.network_port) {
                push(address);
            }
        }
    } else if config.tailscale == TailscaleMode::Auto
        && let Some(ip) = super::tailscale::tailnet_ip()
    {
        // Tailscale keeps its own listener on the primary port even without
        // network access, because the tailnet is already authenticated.
        push(SocketAddr::new(ip, config.bind.port()).to_string());
    }
    if let Some(url) = relay_url {
        push(format!("relay:{}", url.trim_end_matches('/')));
    }
    out
}

/// How often the address publisher compares what the list depends on.
///
/// The comparison is cheap (an interface listing and a settings file), so a
/// changed Wi-Fi network or a tailnet coming up reaches connect within
/// seconds instead of at the next minute.
pub const ADDRESS_CHECK_INTERVAL: std::time::Duration = std::time::Duration::from_secs(5);

/// How often the list is published even when nothing changed, as before.
pub const ADDRESS_REFRESH_INTERVAL: std::time::Duration = std::time::Duration::from_secs(60);

/// What the advertised list depends on, cheap enough to read every few
/// seconds: the interface addresses, the network-access switch and the relay.
///
/// The full list may run the tailscale CLI, so it is only rebuilt when this
/// changes or the refresh is due.
pub fn address_fingerprint(config: &Config, relay_url: Option<&str>) -> Vec<String> {
    let mut fingerprint: Vec<String> = interface_addresses()
        .into_iter()
        .map(|ip| ip.to_string())
        .collect();
    fingerprint.push(format!("network:{}", config.network_access_enabled()));
    fingerprint.push(format!("relay:{}", relay_url.unwrap_or_default()));
    fingerprint
}

/// Where the address publisher reads from and publishes to. The daemon wires
/// the real interfaces and connect; tests use a table.
#[async_trait::async_trait]
pub trait AddressPort: Send + Sync {
    /// Whether there is a session to publish with.
    fn signed_in(&self) -> bool;
    /// See [`address_fingerprint`].
    fn fingerprint(&self) -> Vec<String>;
    /// The full advertised list.
    async fn addresses(&self) -> Vec<String>;
    /// Publishes the list to connect.
    async fn publish(&self, addresses: Vec<String>) -> anyhow::Result<()>;
}

/// The longest wait between attempts to publish a list connect refused.
pub const ADDRESS_RETRY_MAX: std::time::Duration = std::time::Duration::from_secs(60);

/// Keeps connect's address list for this machine current.
///
/// Every [`ADDRESS_CHECK_INTERVAL`] it compares the fingerprint; a change, a
/// relay reconnect or the [`ADDRESS_REFRESH_INTERVAL`] rebuilds the list, and
/// a list that differs from the last published one (or a due refresh) is
/// published. A list connect did not take stays pending and is retried after
/// [`ADDRESS_CHECK_INTERVAL`], doubling up to [`ADDRESS_RETRY_MAX`], so a
/// dead address is not left advertised until the next refresh and a connect
/// that is down is not asked every few seconds.
pub async fn republish_addresses(
    port: std::sync::Arc<dyn AddressPort>,
    mut reconnects: tokio::sync::watch::Receiver<u64>,
) {
    let mut ticker = tokio::time::interval(ADDRESS_CHECK_INTERVAL);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut fingerprint: Option<Vec<String>> = None;
    let mut published: Option<Vec<String>> = None;
    let mut refreshed: Option<tokio::time::Instant> = None;
    // A list waiting to be published, and when to try next.
    let mut pending: Option<Vec<String>> = None;
    let mut retry_at = tokio::time::Instant::now();
    let mut failures: u32 = 0;
    let mut watching = true;
    loop {
        let reconnected = tokio::select! {
            _ = ticker.tick() => false,
            changed = reconnects.changed(), if watching => {
                // A dialer that is gone leaves only the timer.
                watching = changed.is_ok();
                watching
            }
        };
        if !port.signed_in() {
            // Signing in again publishes at once.
            fingerprint = None;
            published = None;
            refreshed = None;
            pending = None;
            failures = 0;
            continue;
        }
        let now = tokio::time::Instant::now();
        let current = port.fingerprint();
        let due = refreshed.is_none_or(|at| now.duration_since(at) >= ADDRESS_REFRESH_INTERVAL);
        let changed = fingerprint.as_ref() != Some(&current);
        if changed || due || reconnected {
            fingerprint = Some(current);
            let addresses = port.addresses().await;
            let new = published.as_ref() != Some(&addresses);
            if new || due || reconnected {
                if new || reconnected {
                    // Something to say now: skip any wait left from a failure.
                    retry_at = now;
                }
                pending = Some(addresses);
                // The refresh is due again a minute from now, success or not.
                refreshed = Some(now);
            }
        }
        let Some(addresses) = pending.clone() else {
            continue;
        };
        if now < retry_at {
            continue;
        }
        match port.publish(addresses.clone()).await {
            Ok(()) => {
                published = Some(addresses);
                pending = None;
                failures = 0;
            }
            Err(error) => {
                failures = failures.saturating_add(1);
                let wait = ADDRESS_CHECK_INTERVAL
                    .saturating_mul(1u32 << (failures - 1).min(8))
                    .min(ADDRESS_RETRY_MAX);
                retry_at = now + wait;
                tracing::debug!(%error, ?wait, "could not publish addresses to connect");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relay_is_advertised_last_and_once() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut config = Config::with_data_dir(dir.path());
        config.bind = "127.0.0.1:47800".parse().unwrap();
        config.tailscale = TailscaleMode::Off;
        let addresses = advertised_addresses(&config, Some("https://connect.example.com/"));
        assert_eq!(
            addresses.last().map(String::as_str),
            Some("relay:https://connect.example.com")
        );
        assert_eq!(
            addresses
                .iter()
                .filter(|address| address.starts_with("relay:"))
                .count(),
            1
        );
    }

    #[test]
    fn the_network_port_is_advertised_only_when_access_is_on() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut config = Config::with_data_dir(dir.path());
        config.tailscale = TailscaleMode::Off;
        config.network_port = 47810;
        assert!(
            advertised_addresses(&config, None).is_empty(),
            "network access is off by default"
        );

        crate::network_access::write_enabled(dir.path(), true).expect("persist");
        for address in advertised_addresses(&config, None) {
            assert!(
                address.ends_with(":47810"),
                "a LAN candidate must name the network port: {address}"
            );
        }
        // The loopback port is never a LAN candidate.
        assert!(
            !advertised_addresses(&config, None)
                .iter()
                .any(|address| address.ends_with(":47800"))
        );
    }

    #[test]
    fn interface_discovery_does_not_panic_and_skips_link_local() {
        for ip in interface_addresses() {
            assert!(is_usable(ip), "{ip} must not be advertised");
            match ip {
                IpAddr::V4(ip) => assert!(!ip.is_loopback() && !ip.is_link_local()),
                IpAddr::V6(ip) => assert!(!ip.is_loopback()),
            }
        }
    }

    #[test]
    fn a_host_with_no_interfaces_yields_an_empty_list() {
        assert!(ordered_addresses(Vec::new(), None).is_empty());
        // Loopback and link-local addresses alone are not candidates.
        let only_unusable = vec![
            ("lo".to_owned(), "127.0.0.1".parse().unwrap()),
            ("eth0".to_owned(), "169.254.10.1".parse().unwrap()),
            ("eth0".to_owned(), "::1".parse().unwrap()),
        ];
        assert!(ordered_addresses(only_unusable, None).is_empty());
    }

    #[test]
    fn the_routing_preference_leads_but_never_replaces_collected_addresses() {
        let interfaces = vec![
            ("eth0".to_owned(), "10.0.0.5".parse().unwrap()),
            ("wlan0".to_owned(), "192.168.1.20".parse().unwrap()),
            ("tailscale0".to_owned(), "100.64.1.5".parse().unwrap()),
            ("fe80::1".to_owned(), "fe80::1".parse().unwrap()),
            ("docker0".to_owned(), "172.17.0.1".parse().unwrap()),
        ];
        let preferred: IpAddr = "192.168.1.20".parse().unwrap();
        assert_eq!(
            ordered_addresses(interfaces.clone(), Some(preferred)),
            vec![
                preferred,
                "10.0.0.5".parse().unwrap(),
                "100.64.1.5".parse().unwrap(),
            ],
            "the preferred address leads, virtual and link-local stay out"
        );
        // With no default route the collected addresses still work.
        assert_eq!(
            ordered_addresses(interfaces, None),
            vec![
                "10.0.0.5".parse::<IpAddr>().unwrap(),
                "192.168.1.20".parse::<IpAddr>().unwrap(),
                "100.64.1.5".parse::<IpAddr>().unwrap(),
            ]
        );
    }

    #[test]
    fn proxy_tun_fake_ip_addresses_are_never_advertised() {
        // Clash, Surge and sing-box in TUN mode give the computer a fake-IP
        // address on a `utun` interface and route the default route through
        // it, so the routing table "prefers" it. A phone can never reach it.
        let tun: IpAddr = "198.18.0.1".parse().unwrap();
        let lan: IpAddr = "192.168.1.20".parse().unwrap();
        let interfaces = vec![
            ("utun4".to_owned(), tun),
            ("en0".to_owned(), lan),
            ("utun4".to_owned(), "fdfe:dcba:9876::1".parse().unwrap()),
            ("utun5".to_owned(), "100.64.1.5".parse().unwrap()),
        ];
        assert_eq!(
            ordered_addresses(interfaces, Some(tun)),
            vec![lan, "100.64.1.5".parse().unwrap()],
            "the LAN address leads and the tailnet stays"
        );
        // The whole 198.18.0.0/15 benchmarking range, and nothing beside it.
        assert!(!is_usable("198.19.255.254".parse().unwrap()));
        assert!(is_usable("198.17.255.254".parse().unwrap()));
        assert!(is_usable("198.20.0.1".parse().unwrap()));
        // Tailscale's own IPv6 range stays.
        assert!(is_usable("fd7a:115c:a1e0::1".parse().unwrap()));
    }

    #[test]
    fn addresses_for_port_renders_dialable_sockets() {
        for address in addresses_for_port(47810) {
            let parsed: SocketAddr = address.parse().expect("a dialable socket address");
            assert_eq!(parsed.port(), 47810);
            assert!(!parsed.ip().is_loopback());
        }
    }

    #[test]
    fn virtual_interfaces_are_recognised() {
        assert!(is_virtual_interface("docker0"));
        assert!(is_virtual_interface("veth1a2b"));
        assert!(is_virtual_interface("br-9f8e"));
        assert!(is_virtual_interface("virbr0"));
        assert!(!is_virtual_interface("eth0"));
        assert!(!is_virtual_interface("tailscale0"));
        assert!(!is_virtual_interface("wlan0"));
    }

    /// Interfaces and connect as a table the test changes.
    struct TableAddresses {
        signed_in: std::sync::atomic::AtomicBool,
        current: std::sync::Mutex<Vec<String>>,
        builds: std::sync::atomic::AtomicUsize,
        published: std::sync::Mutex<Vec<(tokio::time::Instant, Vec<String>)>>,
        /// Publishes to refuse before accepting again.
        refuse: std::sync::atomic::AtomicUsize,
        attempts: std::sync::atomic::AtomicUsize,
    }

    impl TableAddresses {
        fn new(addresses: &[&str]) -> std::sync::Arc<Self> {
            std::sync::Arc::new(Self {
                signed_in: std::sync::atomic::AtomicBool::new(true),
                current: std::sync::Mutex::new(addresses.iter().map(|a| (*a).to_owned()).collect()),
                builds: std::sync::atomic::AtomicUsize::new(0),
                published: std::sync::Mutex::new(Vec::new()),
                refuse: std::sync::atomic::AtomicUsize::new(0),
                attempts: std::sync::atomic::AtomicUsize::new(0),
            })
        }

        fn set(&self, addresses: &[&str]) {
            *self.current.lock().unwrap() = addresses.iter().map(|a| (*a).to_owned()).collect();
        }

        fn published(&self) -> Vec<(tokio::time::Instant, Vec<String>)> {
            self.published.lock().unwrap().clone()
        }
    }

    #[async_trait::async_trait]
    impl AddressPort for TableAddresses {
        fn signed_in(&self) -> bool {
            self.signed_in.load(std::sync::atomic::Ordering::SeqCst)
        }

        fn fingerprint(&self) -> Vec<String> {
            self.current.lock().unwrap().clone()
        }

        async fn addresses(&self) -> Vec<String> {
            self.builds
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let mut list = self.current.lock().unwrap().clone();
            list.push("relay:https://connect.invalid".to_owned());
            list
        }

        async fn publish(&self, addresses: Vec<String>) -> anyhow::Result<()> {
            self.attempts
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let left = self.refuse.load(std::sync::atomic::Ordering::SeqCst);
            if left > 0 {
                self.refuse
                    .store(left - 1, std::sync::atomic::Ordering::SeqCst);
                anyhow::bail!("connect is down");
            }
            self.published
                .lock()
                .unwrap()
                .push((tokio::time::Instant::now(), addresses));
            Ok(())
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_changed_address_is_republished_within_seconds() {
        let table = TableAddresses::new(&["192.168.1.20:47810"]);
        let (reconnects, watch) = tokio::sync::watch::channel(0u64);
        let task = tokio::spawn(republish_addresses(table.clone(), watch));
        tokio::time::sleep(std::time::Duration::from_millis(1)).await;
        assert_eq!(table.published().len(), 1, "published at start");

        // Nothing changed: the minute refresh is the only publish, and the
        // full list (which may run the tailscale CLI) is not rebuilt per tick.
        tokio::time::sleep(std::time::Duration::from_secs(30)).await;
        assert_eq!(table.published().len(), 1);
        assert_eq!(table.builds.load(std::sync::atomic::Ordering::SeqCst), 1);

        // A new Wi-Fi network: published at the next check.
        table.set(&["10.0.0.7:47810"]);
        let changed = tokio::time::Instant::now();
        tokio::time::sleep(ADDRESS_CHECK_INTERVAL + std::time::Duration::from_millis(1)).await;
        let published = table.published();
        assert_eq!(published.len(), 2);
        assert!(published[1].0.duration_since(changed) <= ADDRESS_CHECK_INTERVAL);
        assert_eq!(published[1].1[0], "10.0.0.7:47810");

        // A relay reconnect republishes at once.
        reconnects.send_replace(1);
        tokio::time::sleep(std::time::Duration::from_millis(1)).await;
        assert_eq!(table.published().len(), 3);
        task.abort();
    }

    #[tokio::test(start_paused = true)]
    async fn nothing_is_published_while_signed_out_and_signing_in_publishes_at_once() {
        let table = TableAddresses::new(&["192.168.1.20:47810"]);
        table
            .signed_in
            .store(false, std::sync::atomic::Ordering::SeqCst);
        let (_reconnects, watch) = tokio::sync::watch::channel(0u64);
        let task = tokio::spawn(republish_addresses(table.clone(), watch));
        tokio::time::sleep(std::time::Duration::from_secs(120)).await;
        assert!(table.published().is_empty());
        table
            .signed_in
            .store(true, std::sync::atomic::Ordering::SeqCst);
        tokio::time::sleep(ADDRESS_CHECK_INTERVAL + std::time::Duration::from_millis(1)).await;
        assert_eq!(table.published().len(), 1);
        task.abort();
    }

    #[tokio::test(start_paused = true)]
    async fn a_refused_change_is_retried_with_backoff_until_it_lands() {
        let table = TableAddresses::new(&["192.168.1.20:47810"]);
        let (_reconnects, watch) = tokio::sync::watch::channel(0u64);
        let task = tokio::spawn(republish_addresses(table.clone(), watch));
        tokio::time::sleep(std::time::Duration::from_millis(1)).await;
        assert_eq!(table.published().len(), 1);

        // The network changes while connect refuses three uploads.
        table.refuse.store(3, std::sync::atomic::Ordering::SeqCst);
        table.set(&["10.0.0.7:47810"]);
        let changed = tokio::time::Instant::now();
        // Tries at +5 s (refused), +10 s (refused), +20 s (refused), +40 s.
        tokio::time::sleep(std::time::Duration::from_secs(41)).await;
        let published = table.published();
        assert_eq!(
            published.len(),
            2,
            "the change landed without waiting for a refresh"
        );
        assert_eq!(published[1].1[0], "10.0.0.7:47810");
        let landed = published[1].0.duration_since(changed);
        assert!(landed < ADDRESS_REFRESH_INTERVAL, "landed after {landed:?}");
        assert_eq!(
            table.attempts.load(std::sync::atomic::Ordering::SeqCst),
            5,
            "the first publish, three refusals with backoff, then success"
        );
        task.abort();
    }
}
