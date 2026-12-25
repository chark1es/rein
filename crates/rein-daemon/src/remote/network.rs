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

/// The system whose interface names are being read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Os {
    Linux,
    Mac,
    Windows,
    Other,
}

/// The system this daemon runs on.
const OS: Os = if cfg!(target_os = "linux") {
    Os::Linux
} else if cfg!(target_os = "macos") {
    Os::Mac
} else if cfg!(windows) {
    Os::Windows
} else {
    Os::Other
};

/// One address the system reports, and what is known of its interface.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Interface {
    /// The interface name; on Windows the name the person sees.
    pub name: String,
    /// The hardware address, where the system reports one with the address.
    pub mac: Option<[u8; 6]>,
    /// For a Linux bridge, whether a port leads to real hardware.
    pub bridges_hardware: Option<bool>,
}

/// How likely another device can reach an interface's addresses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Reach {
    /// A network card, a VPN or anything not known to be virtual.
    Network,
    /// A bridge that may or may not lead to the LAN: tried last.
    Bridge,
    /// A container or VM network inside this computer.
    Virtual,
}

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
    ordered_addresses(OS, enumerate_interfaces(), local_ipv4())
}

/// Orders reported interfaces into the advertised list.
///
/// Split out so every system's rules are tested on every system, and so "no
/// interfaces" is testable: an empty input yields an empty list rather than an
/// error or a panic.
fn ordered_addresses(
    os: Os,
    interfaces: Vec<(Interface, IpAddr)>,
    preferred: Option<IpAddr>,
) -> Vec<IpAddr> {
    let mut network = Vec::new();
    let mut bridges = Vec::new();
    let mut virtual_ = Vec::new();
    for (interface, ip) in interfaces {
        if !is_usable(ip) {
            continue;
        }
        match reach(os, &interface) {
            Reach::Network => network.push(ip),
            Reach::Bridge => bridges.push(ip),
            Reach::Virtual => virtual_.push(ip),
        }
    }

    // Stable sorts keep IPv4 ahead of IPv6 while preserving interface order.
    network.sort_by_key(IpAddr::is_ipv6);
    bridges.sort_by_key(IpAddr::is_ipv6);
    let mut candidates = network;
    candidates.append(&mut bridges);
    // A container-heavy host may have nothing but container addresses; they
    // are still better than refusing to pair, so fall back to them.
    if candidates.is_empty() {
        virtual_.sort_by_key(IpAddr::is_ipv6);
        candidates = virtual_;
    }

    let mut out = Vec::new();
    for ip in preferred
        .into_iter()
        .filter(|ip| is_usable(*ip))
        .chain(candidates)
    {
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

/// Which interfaces another device can reach, by what the system calls them.
/// Cheap matching; an unusual hypervisor may still leak one.
fn reach(os: Os, interface: &Interface) -> Reach {
    // Docker, libvirt, the CNI plugins (Flannel, Calico), VirtualBox, LXD and
    // Incus. `kube-ipvs` carries every service address of a Kubernetes node.
    const PREFIXES: [&str; 14] = [
        "docker",
        "veth",
        "virbr",
        "cni",
        "podman",
        "lxc",
        "vmnet",
        "flannel",
        "cali",
        "tunl",
        "kube-ipvs",
        "vboxnet",
        "lxdbr",
        "incusbr",
    ];
    // systemd-nspawn's and NixOS containers' interfaces.
    const LINUX_PREFIXES: [&str; 3] = ["ve-", "vb-", "vz-"];
    // Hyper-V's own switches. Exact names: `vEthernet (External)` is the
    // person's own switch and carries the real LAN address.
    const WINDOWS_NAMES: [&str; 3] = [
        "vEthernet (Default Switch)",
        "vEthernet (WSL)",
        "vEthernet (WSL (Hyper-V firewall))",
    ];

    let name = interface.name.as_str();
    let host_only_adapter = interface.mac.is_some_and(|mac| {
        // VirtualBox and VMware.
        mac.starts_with(&[0x0a, 0x00, 0x27]) || mac.starts_with(&[0x00, 0x50, 0x56, 0xc0, 0x00])
    });
    let known = match os {
        Os::Windows => WINDOWS_NAMES.contains(&name),
        Os::Linux => LINUX_PREFIXES.iter().any(|prefix| name.starts_with(prefix)),
        // macOS numbers the bridges of VMs and Internet Sharing from 100;
        // `bridge0` joins the Thunderbolt ports.
        Os::Mac => name
            .strip_prefix("bridge")
            .and_then(|number| number.parse::<u32>().ok())
            .is_some_and(|number| number >= 100),
        Os::Other => false,
    };
    let container = os != Os::Windows && PREFIXES.iter().any(|prefix| name.starts_with(prefix));
    // Docker names a network's bridge `br-` and 12 hex digits. Any other
    // `br-*` may be the LAN itself, such as OpenWrt's `br-lan`.
    let bridge = name.strip_prefix("br-").filter(|_| os != Os::Windows);
    let docker_bridge =
        bridge.is_some_and(|id| id.len() == 12 && id.bytes().all(|byte| byte.is_ascii_hexdigit()));

    if host_only_adapter || known || container || docker_bridge {
        return Reach::Virtual;
    }
    match interface.bridges_hardware {
        Some(true) => Reach::Network,
        Some(false) => Reach::Virtual,
        None if bridge.is_some() => Reach::Bridge,
        None => Reach::Network,
    }
}

/// Whether one of a Linux bridge's ports leads to hardware (a network card,
/// also under a bond or a VLAN). `None` when `name` is not a bridge.
///
/// `sysfs` is `/sys/class/net`, where an interface the kernel found on a bus
/// has a `device` and a stacked one has a `lower_<name>` per interface below.
#[cfg(any(target_os = "linux", test))]
fn bridges_hardware(sysfs: &std::path::Path, name: &str) -> Option<bool> {
    /// How deep a port may be stacked, such as a VLAN on a bond of cards.
    const LEVELS: u8 = 3;

    fn leads_to_hardware(sysfs: &std::path::Path, name: &std::ffi::OsStr, levels: u8) -> bool {
        let interface = sysfs.join(name);
        if interface.join("device").exists() {
            return true;
        }
        let Ok(entries) = std::fs::read_dir(&interface) else {
            return false;
        };
        levels > 0
            && entries.flatten().any(|entry| {
                entry
                    .file_name()
                    .to_str()
                    .and_then(|name| name.strip_prefix("lower_"))
                    .is_some_and(|lower| leads_to_hardware(sysfs, lower.as_ref(), levels - 1))
            })
    }

    let ports = std::fs::read_dir(sysfs.join(name).join("brif")).ok()?;
    Some(
        ports
            .flatten()
            .any(|port| leads_to_hardware(sysfs, &port.file_name(), LEVELS)),
    )
}

/// Every `(interface, address)` pair the OS reports.
#[cfg(unix)]
pub(super) fn enumerate_interfaces() -> Vec<(Interface, IpAddr)> {
    use std::ffi::CStr;
    use std::net::{Ipv4Addr, Ipv6Addr};

    let mut found: Vec<(String, IpAddr)> = Vec::new();
    // SAFETY: `getifaddrs` initialises the list head and `freeifaddrs` releases
    // it once; every pointer dereference below is checked for null first.
    unsafe {
        let mut head: *mut libc::ifaddrs = std::ptr::null_mut();
        if libc::getifaddrs(&mut head) != 0 {
            return Vec::new();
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
                    found.push((
                        name,
                        IpAddr::V4(Ipv4Addr::from(addr.sin_addr.s_addr.to_ne_bytes())),
                    ));
                } else if family == libc::AF_INET6 {
                    let addr = &*(entry.ifa_addr as *const libc::sockaddr_in6);
                    found.push((name, IpAddr::V6(Ipv6Addr::from(addr.sin6_addr.s6_addr))));
                }
            }
            current = entry.ifa_next;
        }
        libc::freeifaddrs(head);
    }
    found
        .into_iter()
        .map(|(name, ip)| {
            #[cfg(target_os = "linux")]
            let bridges_hardware = bridges_hardware(std::path::Path::new("/sys/class/net"), &name);
            #[cfg(not(target_os = "linux"))]
            let bridges_hardware = None;
            let interface = Interface {
                name,
                mac: None,
                bridges_hardware,
            };
            (interface, ip)
        })
        .collect()
}

/// Every `(adapter, address)` pair Windows reports, for adapters that are up.
#[cfg(windows)]
pub(super) fn enumerate_interfaces() -> Vec<(Interface, IpAddr)> {
    use std::net::{Ipv4Addr, Ipv6Addr};

    use windows_sys::Win32::Foundation::{ERROR_BUFFER_OVERFLOW, NO_ERROR};
    use windows_sys::Win32::NetworkManagement::IpHelper::{
        GAA_FLAG_SKIP_ANYCAST, GAA_FLAG_SKIP_DNS_SERVER, GAA_FLAG_SKIP_MULTICAST,
        GetAdaptersAddresses, IF_TYPE_SOFTWARE_LOOPBACK, IP_ADAPTER_ADDRESSES_LH,
    };
    use windows_sys::Win32::NetworkManagement::Ndis::IfOperStatusUp;
    use windows_sys::Win32::Networking::WinSock::{
        AF_INET, AF_INET6, AF_UNSPEC, SOCKADDR_IN, SOCKADDR_IN6,
    };

    // The size Microsoft suggests to start with; the list may grow between
    // two calls.
    let mut size: u32 = 15 * 1024;
    let mut list: Option<Vec<u64>> = None;
    for _ in 0..8 {
        let mut buffer = vec![0u64; (size as usize).div_ceil(8)];
        // SAFETY: the buffer is `size` bytes or more and 8-byte aligned, which
        // covers the list's alignment; `size` is in and out.
        let status = unsafe {
            GetAdaptersAddresses(
                u32::from(AF_UNSPEC),
                GAA_FLAG_SKIP_ANYCAST | GAA_FLAG_SKIP_MULTICAST | GAA_FLAG_SKIP_DNS_SERVER,
                std::ptr::null(),
                buffer.as_mut_ptr().cast::<IP_ADAPTER_ADDRESSES_LH>(),
                &mut size,
            )
        };
        match status {
            NO_ERROR => {
                list = Some(buffer);
                break;
            }
            ERROR_BUFFER_OVERFLOW => continue,
            _ => break,
        }
    }
    let Some(list) = list else {
        // No adapter list (or none at all): the route probe still finds the
        // default route's address.
        return local_ipv4()
            .map(|ip| (Interface::default(), ip))
            .into_iter()
            .collect();
    };

    let mut found = Vec::new();
    // SAFETY: a successful call wrote a linked list into the buffer, which
    // outlives this loop; every pointer in it is null or points into the
    // buffer, and each socket address has the size its family says.
    unsafe {
        let mut current = list.as_ptr().cast::<IP_ADAPTER_ADDRESSES_LH>();
        while !current.is_null() {
            let adapter = &*current;
            current = adapter.Next;
            if adapter.OperStatus != IfOperStatusUp || adapter.IfType == IF_TYPE_SOFTWARE_LOOPBACK {
                continue;
            }
            let mut name = Vec::new();
            let mut unit = adapter.FriendlyName.cast_const();
            while !unit.is_null() && *unit != 0 {
                name.push(*unit);
                unit = unit.add(1);
            }
            let [a, b, c, d, e, f, ..] = adapter.PhysicalAddress;
            let interface = Interface {
                name: String::from_utf16_lossy(&name),
                mac: (adapter.PhysicalAddressLength == 6).then_some([a, b, c, d, e, f]),
                bridges_hardware: None,
            };
            let mut unicast = adapter.FirstUnicastAddress;
            while !unicast.is_null() {
                let socket = (*unicast).Address.lpSockaddr;
                unicast = (*unicast).Next;
                if socket.is_null() {
                    continue;
                }
                let ip = match (*socket).sa_family {
                    AF_INET => {
                        let address = &*socket.cast::<SOCKADDR_IN>();
                        let octets = address.sin_addr.S_un.S_addr.to_ne_bytes();
                        IpAddr::V4(Ipv4Addr::from(octets))
                    }
                    AF_INET6 => {
                        let address = &*socket.cast::<SOCKADDR_IN6>();
                        IpAddr::V6(Ipv6Addr::from(address.sin6_addr.u.Byte))
                    }
                    _ => continue,
                };
                found.push((interface.clone(), ip));
            }
        }
    }
    found
}

/// Other platforms fall back to the route probe.
#[cfg(not(any(unix, windows)))]
pub(super) fn enumerate_interfaces() -> Vec<(Interface, IpAddr)> {
    local_ipv4()
        .map(|ip| (Interface::default(), ip))
        .into_iter()
        .collect()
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
///
/// `tailnet` is the tailnet address the daemon listens on right now
/// ([`super::tailnet::TailnetListener::bound`]). A process that is not the
/// serving daemon cannot know it and passes `None`; the daemon publishes the
/// full list itself.
pub fn advertised_addresses(
    config: &Config,
    relay_url: Option<&str>,
    tailnet: Option<SocketAddr>,
) -> Vec<String> {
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
    } else if let Some(tailnet) = tailnet {
        // Tailscale keeps its own listener on the primary port even without
        // network access, because the tailnet is already authenticated.
        push(tailnet.to_string());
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
/// seconds: the interface addresses, the network-access switch, the tailnet
/// listener and the relay.
pub fn address_fingerprint(
    config: &Config,
    relay_url: Option<&str>,
    tailnet: Option<SocketAddr>,
) -> Vec<String> {
    let mut fingerprint: Vec<String> = interface_addresses()
        .into_iter()
        .map(|ip| ip.to_string())
        .collect();
    fingerprint.push(format!("network:{}", config.network_access_enabled()));
    fingerprint.push(format!("tailnet:{tailnet:?}"));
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

    fn ip(address: &str) -> IpAddr {
        address.parse().expect("an address")
    }

    fn on(name: &str, address: &str) -> (Interface, IpAddr) {
        let interface = Interface {
            name: name.to_owned(),
            ..Interface::default()
        };
        (interface, ip(address))
    }

    fn reach_of(os: Os, name: &str) -> Reach {
        reach(os, &on(name, "10.0.0.1").0)
    }

    #[test]
    fn relay_is_advertised_last_and_once() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut config = Config::with_data_dir(dir.path());
        config.bind = "127.0.0.1:47800".parse().unwrap();
        let addresses = advertised_addresses(&config, Some("https://connect.example.com/"), None);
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
        config.network_port = 47810;
        assert!(
            advertised_addresses(&config, None, None).is_empty(),
            "network access is off by default"
        );

        crate::network_access::write_enabled(dir.path(), true).expect("persist");
        for address in advertised_addresses(&config, None, None) {
            assert!(
                address.ends_with(":47810"),
                "a LAN candidate must name the network port: {address}"
            );
        }
        // The loopback port is never a LAN candidate.
        assert!(
            !advertised_addresses(&config, None, None)
                .iter()
                .any(|address| address.ends_with(":47800"))
        );
    }

    #[test]
    fn the_tailnet_is_advertised_only_while_its_listener_is_bound() {
        let dir = tempfile::tempdir().expect("tempdir");
        let config = Config::with_data_dir(dir.path());
        assert!(advertised_addresses(&config, None, None).is_empty());
        let bound: SocketAddr = "100.64.1.5:47800".parse().unwrap();
        assert_eq!(
            advertised_addresses(&config, None, Some(bound)),
            ["100.64.1.5:47800"]
        );
        // Binding it is a change to publish.
        assert_ne!(
            address_fingerprint(&config, None, None),
            address_fingerprint(&config, None, Some(bound))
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
        assert!(ordered_addresses(Os::Linux, Vec::new(), None).is_empty());
        // Loopback and link-local addresses alone are not candidates.
        let only_unusable = vec![
            on("lo", "127.0.0.1"),
            on("eth0", "169.254.10.1"),
            on("eth0", "::1"),
        ];
        assert!(ordered_addresses(Os::Linux, only_unusable, None).is_empty());
    }

    #[test]
    fn the_routing_preference_leads_but_never_replaces_collected_addresses() {
        let interfaces = vec![
            on("eth0", "10.0.0.5"),
            on("wlan0", "192.168.1.20"),
            on("tailscale0", "100.64.1.5"),
            on("fe80::1", "fe80::1"),
            on("docker0", "172.17.0.1"),
        ];
        assert_eq!(
            ordered_addresses(Os::Linux, interfaces.clone(), Some(ip("192.168.1.20"))),
            [ip("192.168.1.20"), ip("10.0.0.5"), ip("100.64.1.5")],
            "the preferred address leads, virtual and link-local stay out"
        );
        // With no default route the collected addresses still work.
        assert_eq!(
            ordered_addresses(Os::Linux, interfaces, None),
            [ip("10.0.0.5"), ip("192.168.1.20"), ip("100.64.1.5")]
        );
    }

    #[test]
    fn proxy_tun_fake_ip_addresses_are_never_advertised() {
        // Clash, Surge and sing-box in TUN mode give the computer a fake-IP
        // address on a `utun` interface and route the default route through
        // it, so the routing table "prefers" it. A phone can never reach it.
        let interfaces = vec![
            on("utun4", "198.18.0.1"),
            on("en0", "192.168.1.20"),
            on("utun4", "fdfe:dcba:9876::1"),
            on("utun5", "100.64.1.5"),
        ];
        assert_eq!(
            ordered_addresses(Os::Mac, interfaces, Some(ip("198.18.0.1"))),
            [ip("192.168.1.20"), ip("100.64.1.5")],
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
    fn windows_lists_every_network_a_phone_can_reach() {
        // A full-tunnel VPN has the default route; the phone is on the Wi-Fi.
        let vpn = vec![on("Work VPN", "10.8.0.2"), on("Wi-Fi", "192.168.1.20")];
        assert_eq!(
            ordered_addresses(Os::Windows, vpn, Some(ip("10.8.0.2"))),
            [ip("10.8.0.2"), ip("192.168.1.20")]
        );
        // A TUN proxy has the default route.
        let proxy = vec![on("Meta", "198.18.0.1"), on("Ethernet", "192.168.1.20")];
        assert_eq!(
            ordered_addresses(Os::Windows, proxy, Some(ip("198.18.0.1"))),
            [ip("192.168.1.20")]
        );
        // Hyper-V's own switches stay out; an external one is the LAN.
        let switches = vec![
            on("vEthernet (Default Switch)", "172.20.0.1"),
            on("vEthernet (WSL)", "172.21.0.1"),
            on("vEthernet (WSL (Hyper-V firewall))", "172.22.0.1"),
            on("vEthernet (External)", "192.168.1.20"),
        ];
        assert_eq!(
            ordered_addresses(Os::Windows, switches, None),
            [ip("192.168.1.20")]
        );
        // The tailnet stays beside the Wi-Fi.
        let tailnet = vec![on("Tailscale", "100.64.1.5"), on("Wi-Fi", "192.168.1.20")];
        assert_eq!(
            ordered_addresses(Os::Windows, tailnet, Some(ip("192.168.1.20"))),
            [ip("192.168.1.20"), ip("100.64.1.5")]
        );
    }

    #[test]
    fn host_only_adapters_are_known_by_their_hardware_address() {
        for (mac, expected) in [
            ([0x0a, 0x00, 0x27, 0x00, 0x00, 0x05], Reach::Virtual),
            ([0x00, 0x50, 0x56, 0xc0, 0x00, 0x08], Reach::Virtual),
            // A VMware guest's own card.
            ([0x00, 0x50, 0x56, 0x12, 0x34, 0x56], Reach::Network),
        ] {
            let interface = Interface {
                name: "Ethernet 3".to_owned(),
                mac: Some(mac),
                bridges_hardware: None,
            };
            assert_eq!(reach(Os::Windows, &interface), expected, "{mac:x?}");
        }
    }

    #[cfg(windows)]
    #[test]
    fn windows_enumeration_reports_no_loopback() {
        for (interface, ip) in enumerate_interfaces() {
            assert!(!ip.is_loopback(), "{interface:?} {ip}");
        }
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
    fn container_and_vm_interfaces_are_recognised() {
        for name in [
            "docker0",
            "veth1a2b",
            "br-0123456789ab",
            "virbr0",
            "flannel.1",
            "cali12ab",
            "tunl0",
            "kube-ipvs0",
            "vboxnet0",
            "lxdbr0",
            "incusbr0",
        ] {
            assert_eq!(reach_of(Os::Linux, name), Reach::Virtual, "{name}");
        }
        for name in ["ve-web", "vb-web", "vz-lab"] {
            assert_eq!(reach_of(Os::Linux, name), Reach::Virtual, "{name}");
            assert_eq!(reach_of(Os::Mac, name), Reach::Network, "{name}");
        }
        for name in ["eth0", "wlan0", "tailscale0", "br0"] {
            assert_eq!(reach_of(Os::Linux, name), Reach::Network, "{name}");
        }
        // `bridge0` joins a Mac's Thunderbolt ports; VMs start at 100.
        assert_eq!(reach_of(Os::Mac, "bridge0"), Reach::Network);
        assert_eq!(reach_of(Os::Mac, "bridge100"), Reach::Virtual);
        assert_eq!(reach_of(Os::Mac, "en0"), Reach::Network);
        assert_eq!(reach_of(Os::Linux, "bridge100"), Reach::Network);
    }

    #[test]
    fn a_named_bridge_is_kept_but_tried_last() {
        let interfaces = vec![
            on("br-lan", "192.168.1.1"),
            on("br-0123456789ab", "172.18.0.1"),
            on("eth0", "10.0.0.5"),
            on("eth0", "2001:db8::5"),
        ];
        assert_eq!(
            ordered_addresses(Os::Linux, interfaces, None),
            [ip("10.0.0.5"), ip("2001:db8::5"), ip("192.168.1.1")]
        );
    }

    #[test]
    fn a_linux_bridge_counts_when_a_port_leads_to_hardware() {
        let sysfs = tempfile::tempdir().expect("tempdir");
        let make = |path: &str| std::fs::create_dir_all(sysfs.path().join(path)).expect("sysfs");
        // br0 over a VLAN on a bond of two cards.
        make("br0/brif/bond0.7");
        make("bond0.7/lower_bond0");
        make("bond0/lower_eth0");
        make("bond0/lower_eth1");
        make("eth0");
        make("eth1/device");
        // OpenWrt's LAN, a VM network with no way out, and no port at all.
        make("br-lan/brif/lan1");
        make("lan1/device");
        make("br1/brif/tap0");
        make("tap0");
        make("br2/brif");
        for (name, expected) in [
            ("br0", Some(true)),
            ("br-lan", Some(true)),
            ("br1", Some(false)),
            ("br2", Some(false)),
            ("eth1", None),
            ("missing", None),
        ] {
            assert_eq!(bridges_hardware(sysfs.path(), name), expected, "{name}");
        }

        let bridge = |bridges_hardware| Interface {
            name: "br-lan".to_owned(),
            mac: None,
            bridges_hardware,
        };
        assert_eq!(reach(Os::Linux, &bridge(Some(true))), Reach::Network);
        assert_eq!(reach(Os::Linux, &bridge(Some(false))), Reach::Virtual);
        assert_eq!(reach(Os::Linux, &bridge(None)), Reach::Bridge);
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
        // full list is not rebuilt per tick.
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
