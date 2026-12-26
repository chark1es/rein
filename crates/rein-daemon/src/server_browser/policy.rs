//! Where a tab of the computer's own browser may go (ADR-283).
//!
//! The browser runs on the computer, so `localhost` and the local network
//! there are the computer's. An agent's tab reaches `localhost` only on the
//! ports its thread's server list names, and no private address. The rule is
//! asked for every request the browser announces: pages, frames, redirects,
//! images and scripts. A name that resolves to a private address, a WebSocket
//! and a page's service worker are not announced, so they are not covered.

use std::net::{Ipv4Addr, Ipv6Addr};

use async_trait::async_trait;
use rein_protocol::ThreadId;
use url::Url;

/// Longest address taken.
const MAX_URL: usize = 8_192;

/// Which ports a thread's own servers listen on.
#[async_trait]
pub trait ThreadPorts: Send + Sync {
    /// Whether `thread` has a server on `port` now.
    async fn listed(&self, thread: &ThreadId, port: u16) -> bool;
}

#[async_trait]
impl ThreadPorts for crate::local_servers::LocalServerService {
    async fn listed(&self, thread: &ThreadId, port: u16) -> bool {
        self.verified_endpoints(thread, port)
            .await
            .is_some_and(|endpoints| !endpoints.is_empty())
    }
}

/// What an address is to the computer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Place {
    /// The computer itself, on this port.
    Loopback(u16),
    /// Its local network.
    Private,
    /// Link-local, where cloud computers keep their credentials.
    LinkLocal,
    /// Anywhere else.
    Public,
}

/// Why an address is refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// Not an address.
    Invalid,
    /// Not `http` or `https`.
    Scheme,
    /// It names a user or a password.
    Credentials,
    /// `localhost` on a port the thread's list does not name.
    NotListed(u16),
    /// A private address, from an agent's tab, or a link-local one.
    Private,
}

impl Refusal {
    /// The words an agent or the tab gets.
    pub fn words(self) -> String {
        match self {
            Self::Invalid => "that is not an address".into(),
            Self::Scheme => "a tab opens http and https addresses only".into(),
            Self::Credentials => {
                "an address with a user name or password in it is not opened".into()
            }
            Self::NotListed(port) => format!(
                "localhost:{port} is not one of this thread's servers, and an agent's tab reaches only those"
            ),
            Self::Private => "that address is on this computer's own network".into(),
        }
    }
}

fn v4(ip: Ipv4Addr, port: u16) -> Place {
    if ip.is_loopback() || ip.is_unspecified() {
        Place::Loopback(port)
    } else if ip.is_link_local() {
        Place::LinkLocal
    } else if ip.is_private()
        || ip.is_broadcast()
        // 100.64.0.0/10: carrier-grade NAT and Tailscale.
        || (ip.octets()[0] == 100 && ip.octets()[1] & 0xc0 == 64)
    {
        Place::Private
    } else {
        Place::Public
    }
}

fn v6(ip: Ipv6Addr, port: u16) -> Place {
    if ip.is_loopback() || ip.is_unspecified() {
        return Place::Loopback(port);
    }
    if let Some(mapped) = ip.to_ipv4_mapped() {
        return v4(mapped, port);
    }
    let first = ip.segments()[0];
    if first & 0xffc0 == 0xfe80 {
        Place::LinkLocal
    } else if first & 0xfe00 == 0xfc00 {
        Place::Private
    } else {
        Place::Public
    }
}

/// What `url`'s host is to the computer.
pub fn place(url: &Url) -> Place {
    let port = url.port_or_known_default().unwrap_or(0);
    match url.host() {
        Some(url::Host::Ipv4(ip)) => v4(ip, port),
        Some(url::Host::Ipv6(ip)) => v6(ip, port),
        Some(url::Host::Domain(name)) => {
            let name = name.trim_end_matches('.').to_ascii_lowercase();
            if name == "localhost" || name.ends_with(".localhost") {
                Place::Loopback(port)
            } else if name == "metadata.google.internal" {
                Place::LinkLocal
            } else {
                Place::Public
            }
        }
        None => Place::Public,
    }
}

/// An address typed by a person or an agent.
pub fn read(raw: &str) -> Result<Url, Refusal> {
    let raw = raw.trim();
    if raw.is_empty() || raw.len() > MAX_URL {
        return Err(Refusal::Invalid);
    }
    let url = Url::parse(raw).map_err(|_| Refusal::Invalid)?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err(Refusal::Scheme);
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(Refusal::Credentials);
    }
    Ok(url)
}

/// What the address alone says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// It may load.
    Yes,
    /// It may not.
    No(Refusal),
    /// Only if the thread lists this port.
    IfListed(u16),
}

/// Whether a tab, an `agent`'s or the person's, may ask for `url`.
pub fn verdict(url: &Url, agent: bool) -> Verdict {
    match place(url) {
        Place::LinkLocal => Verdict::No(Refusal::Private),
        Place::Private if agent => Verdict::No(Refusal::Private),
        Place::Loopback(port) if agent => Verdict::IfListed(port),
        Place::Public | Place::Private | Place::Loopback(_) => Verdict::Yes,
    }
}

/// [`verdict`], with `thread`'s ports looked up. Without a list no port is
/// listed.
pub async fn allows(
    url: &Url,
    agent: bool,
    thread: &ThreadId,
    ports: Option<&dyn ThreadPorts>,
) -> Result<(), Refusal> {
    match verdict(url, agent) {
        Verdict::Yes => Ok(()),
        Verdict::No(refusal) => Err(refusal),
        Verdict::IfListed(port) => match ports {
            Some(ports) if ports.listed(thread, port).await => Ok(()),
            _ => Err(Refusal::NotListed(port)),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Only(u16);

    #[async_trait]
    impl ThreadPorts for Only {
        async fn listed(&self, _thread: &ThreadId, port: u16) -> bool {
            port == self.0
        }
    }

    #[test]
    fn only_plain_web_addresses_are_read() {
        assert!(read(" https://example.com/a ").is_ok());
        for (raw, refusal) in [
            ("", Refusal::Invalid),
            ("example.com", Refusal::Invalid),
            ("file:///etc/passwd", Refusal::Scheme),
            ("chrome://settings", Refusal::Scheme),
            ("javascript:alert(1)", Refusal::Scheme),
            ("data:text/html,x", Refusal::Scheme),
            ("https://ann:pw@example.com/", Refusal::Credentials),
        ] {
            assert_eq!(read(raw), Err(refusal), "{raw}");
        }
    }

    #[test]
    fn every_spelling_of_this_computer_is_this_computer() {
        for raw in [
            "http://localhost:5173/",
            "http://app.localhost:5173/",
            "http://LOCALHOST.:5173/",
            "http://127.1.2.3:5173/",
            "http://2130706433:5173/",
            "http://0.0.0.0:5173/",
            "http://[::1]:5173/",
            "http://[::ffff:127.0.0.1]:5173/",
        ] {
            assert_eq!(place(&read(raw).unwrap()), Place::Loopback(5173), "{raw}");
        }
        assert_eq!(
            place(&read("http://169.254.169.254/latest").unwrap()),
            Place::LinkLocal
        );
        assert_eq!(place(&read("http://100.101.1.1/").unwrap()), Place::Private);
        assert_eq!(
            place(&read("https://localhost/").unwrap()),
            Place::Loopback(443)
        );
    }

    #[tokio::test]
    async fn an_agent_s_tab_reaches_only_its_thread_s_servers() {
        let thread = ThreadId::from("t1".to_owned());
        let ports = Only(5173);
        let listed = Some(&ports as &dyn ThreadPorts);
        for (raw, agent, ports, answer) in [
            ("http://localhost:5173/", true, listed, Ok(())),
            (
                "http://localhost:22/",
                true,
                listed,
                Err(Refusal::NotListed(22)),
            ),
            ("http://192.168.1.1/", true, listed, Err(Refusal::Private)),
            ("https://example.com/", true, listed, Ok(())),
            // Before the server list is there, no port is.
            (
                "http://localhost:5173/",
                true,
                None,
                Err(Refusal::NotListed(5173)),
            ),
            // The person's own tab: their computer, but never its credentials.
            ("http://192.168.1.1/", false, listed, Ok(())),
            ("http://localhost:22/", false, listed, Ok(())),
            (
                "http://169.254.169.254/",
                false,
                listed,
                Err(Refusal::Private),
            ),
        ] {
            let url = read(raw).unwrap();
            assert_eq!(
                allows(&url, agent, &thread, ports).await,
                answer,
                "{raw} {agent}"
            );
        }
    }
}
