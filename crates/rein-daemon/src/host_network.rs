//! Notices when agents' idle connections to their providers have died with the
//! network they were opened on (ADR-251, t3code #62515).
//!
//! An agent process keeps its connection to the provider open between turns.
//! When a VPN comes up or goes down, the computer joins another Wi-Fi, or it
//! sleeps, nothing tells the process: the next message is written into the dead
//! connection and waits minutes for the system to give up on it. The idle
//! reaper asks here on its looks and ends idle sessions instead, so the next
//! message resumes the conversation on a new connection.

use std::collections::HashSet;
use std::net::{IpAddr, Ipv4Addr, UdpSocket};
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};

/// How much further the wall clock must have moved than the monotonic one,
/// which stands still while Linux and macOS sleep, to count as a sleep that
/// ended connections. A shorter nap or a small clock correction does not.
const SLEEP_ENDS_CONNECTIONS: Duration = Duration::from_secs(60);

/// What the idle reaper reads about this computer's network.
pub(crate) trait HostNetwork: Send + Sync {
    /// The local address a new internet connection would use now; `None` while
    /// offline or when it cannot be told.
    fn internet_address(&self) -> Option<Ipv4Addr>;

    /// The addresses of the network cards that are up, tunnels left out;
    /// `None` when they cannot be read.
    fn card_addresses(&self) -> Option<HashSet<Ipv4Addr>>;
}

/// The last readings, to tell a sleep and a network change from the next ones.
#[derive(Debug, Default)]
pub(crate) struct ConnectionWatch {
    looked: Option<(Instant, DateTime<Utc>)>,
    address: Option<Ipv4Addr>,
}

impl ConnectionWatch {
    /// Whether the computer slept since the last call.
    pub(crate) fn slept(&mut self, now: Instant, wall: DateTime<Utc>) -> bool {
        self.looked.replace((now, wall)).is_some_and(|(mono, at)| {
            let awake = now.saturating_duration_since(mono);
            let passed = (wall - at).to_std().unwrap_or_default();
            passed.saturating_sub(awake) >= SLEEP_ENDS_CONNECTIONS
        })
    }

    /// Whether the network changed since the last call in a way that ends open
    /// connections: the address they were opened from is gone, or a tunnel took
    /// over or ended. Between two cards that are both up they live on. While
    /// offline the old address is remembered, so coming back is compared with
    /// the network before.
    pub(crate) fn network_changed(&mut self, network: &dyn HostNetwork) -> bool {
        let Some(now) = network.internet_address() else {
            return false;
        };
        let Some(before) = self.address.replace(now) else {
            return false;
        };
        before != now
            && network
                .card_addresses()
                .is_some_and(|cards| !cards.contains(&before) || !cards.contains(&now))
    }
}

/// The real network.
pub(crate) struct SystemNetwork;

impl HostNetwork for SystemNetwork {
    fn internet_address(&self) -> Option<Ipv4Addr> {
        // Not tried on Windows: binding a socket may make its firewall ask.
        if cfg!(windows) {
            return None;
        }
        // Connecting a UDP socket only asks the system for its route and sends
        // nothing. The target is a documentation address, because a real one
        // (a DNS server, say) can have a route of its own past a VPN.
        let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).ok()?;
        socket.connect((Ipv4Addr::new(192, 0, 2, 1), 443)).ok()?;
        match socket.local_addr().ok()?.ip() {
            IpAddr::V4(address) if !address.is_unspecified() => Some(address),
            IpAddr::V4(_) | IpAddr::V6(_) => None,
        }
    }

    #[cfg(unix)]
    fn card_addresses(&self) -> Option<HashSet<Ipv4Addr>> {
        let mut list: *mut libc::ifaddrs = std::ptr::null_mut();
        // SAFETY: `list` is a valid out pointer; the list is freed below.
        if unsafe { libc::getifaddrs(&mut list) } != 0 {
            return None;
        }
        let mut cards = HashSet::new();
        let mut next = list;
        // SAFETY: every node stays valid until `freeifaddrs`, and the last
        // one's `ifa_next` is null.
        while let Some(entry) = unsafe { next.as_ref() } {
            next = entry.ifa_next;
            let flags = entry.ifa_flags as libc::c_int;
            // A VPN's interface is a point-to-point link.
            let card = flags & libc::IFF_UP != 0
                && flags & (libc::IFF_POINTOPOINT | libc::IFF_LOOPBACK) == 0;
            if !card || entry.ifa_addr.is_null() {
                continue;
            }
            // SAFETY: `ifa_addr` is not null and holds at least a `sockaddr`.
            let family = unsafe { (*entry.ifa_addr).sa_family };
            if libc::c_int::from(family) != libc::AF_INET {
                continue;
            }
            // SAFETY: an `AF_INET` address is a `sockaddr_in`.
            let address =
                unsafe { std::ptr::read_unaligned(entry.ifa_addr.cast::<libc::sockaddr_in>()) };
            cards.insert(Ipv4Addr::from(u32::from_be(address.sin_addr.s_addr)));
        }
        // SAFETY: `list` came from `getifaddrs` and is not used again.
        unsafe { libc::freeifaddrs(list) };
        Some(cards)
    }

    #[cfg(not(unix))]
    fn card_addresses(&self) -> Option<HashSet<Ipv4Addr>> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const WIFI: Ipv4Addr = Ipv4Addr::new(10, 0, 1, 2);
    const CABLE: Ipv4Addr = Ipv4Addr::new(10, 0, 1, 3);
    const CAFE: Ipv4Addr = Ipv4Addr::new(192, 168, 7, 5);
    const VPN: Ipv4Addr = Ipv4Addr::new(10, 9, 0, 2);

    struct Fixed {
        address: Option<Ipv4Addr>,
        cards: Option<Vec<Ipv4Addr>>,
    }

    impl HostNetwork for Fixed {
        fn internet_address(&self) -> Option<Ipv4Addr> {
            self.address
        }

        fn card_addresses(&self) -> Option<HashSet<Ipv4Addr>> {
            self.cards
                .as_ref()
                .map(|cards| cards.iter().copied().collect())
        }
    }

    fn changed(watch: &mut ConnectionWatch, address: Option<Ipv4Addr>, cards: &[Ipv4Addr]) -> bool {
        watch.network_changed(&Fixed {
            address,
            cards: Some(cards.to_vec()),
        })
    }

    #[test]
    fn a_tunnel_or_a_lost_network_ends_connections() {
        let mut watch = ConnectionWatch::default();
        assert!(
            !changed(&mut watch, Some(WIFI), &[WIFI]),
            "the first look has nothing to compare with"
        );
        assert!(!changed(&mut watch, Some(WIFI), &[WIFI]));
        assert!(changed(&mut watch, Some(VPN), &[WIFI]), "a VPN came up");
        assert!(changed(&mut watch, Some(WIFI), &[WIFI]), "it went down");
        assert!(changed(&mut watch, Some(CAFE), &[CAFE]), "another Wi-Fi");
    }

    #[test]
    fn a_second_card_leaves_connections_alone() {
        let mut watch = ConnectionWatch::default();
        assert!(!changed(&mut watch, Some(WIFI), &[WIFI]));
        assert!(!changed(&mut watch, Some(CABLE), &[WIFI, CABLE]));
    }

    #[test]
    fn coming_back_online_is_compared_with_the_network_before() {
        let mut watch = ConnectionWatch::default();
        assert!(!changed(&mut watch, Some(WIFI), &[WIFI]));
        assert!(!changed(&mut watch, None, &[]));
        assert!(
            !changed(&mut watch, Some(WIFI), &[WIFI]),
            "back on the same address"
        );
        assert!(!changed(&mut watch, None, &[]));
        assert!(changed(&mut watch, Some(CAFE), &[CAFE]));
    }

    #[test]
    fn unreadable_cards_count_as_no_change() {
        let mut watch = ConnectionWatch::default();
        assert!(!changed(&mut watch, Some(WIFI), &[WIFI]));
        assert!(!watch.network_changed(&Fixed {
            address: Some(CAFE),
            cards: None,
        }));
    }

    #[test]
    fn only_a_wall_clock_that_ran_ahead_is_a_sleep() {
        let mut watch = ConnectionWatch::default();
        let start = Instant::now();
        let wall = Utc::now();
        assert!(!watch.slept(start, wall), "the first look");
        let hour = Duration::from_secs(3600);
        assert!(
            !watch.slept(start + hour, wall + chrono::TimeDelta::hours(1)),
            "both clocks moved: the daemon was only slow to look"
        );
        assert!(
            watch.slept(start + hour, wall + chrono::TimeDelta::hours(2)),
            "the computer slept for an hour"
        );
        assert!(
            !watch.slept(start + hour, wall),
            "a clock set back is not a sleep"
        );
    }
}
