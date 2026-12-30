//! Opens the relay's TCP connection without waiting on a dead address
//! (ADR-292).
//!
//! `TcpStream::connect` tries a name's addresses one after another, each until
//! the system gives up. On a network whose IPv6 goes nowhere, that used the
//! whole dial deadline before IPv4 was tried, on every attempt.

use std::collections::VecDeque;
use std::io;
use std::net::SocketAddr;
use std::time::Duration;

use tokio::net::TcpStream;
use tokio::task::JoinSet;

/// How long one address has before the next is tried beside it (RFC 8305).
const NEXT_ADDRESS_AFTER: Duration = Duration::from_millis(250);

/// Connects to whichever address of `host` answers first.
pub(super) async fn connect(host: &str, port: u16) -> io::Result<TcpStream> {
    let addresses = tokio::net::lookup_host((host, port)).await?;
    race(alternate_families(addresses.collect())).await
}

/// Keeps the resolver's order within each family and its first choice, and
/// alternates the two, so the second attempt uses the other family.
fn alternate_families(addresses: Vec<SocketAddr>) -> VecDeque<SocketAddr> {
    let first_is_ipv6 = addresses.first().is_some_and(SocketAddr::is_ipv6);
    let (preferred, other): (Vec<_>, Vec<_>) = addresses
        .into_iter()
        .partition(|address| address.is_ipv6() == first_is_ipv6);
    let mut other = other.into_iter();
    let mut ordered = VecDeque::new();
    for address in preferred {
        ordered.push_back(address);
        ordered.extend(other.next());
    }
    ordered.extend(other);
    ordered
}

/// The first connection to succeed. The losers are dropped with the set.
async fn race(mut addresses: VecDeque<SocketAddr>) -> io::Result<TcpStream> {
    let mut attempts = JoinSet::new();
    let mut last_error = None;
    loop {
        if let Some(address) = addresses.pop_front() {
            attempts.spawn(TcpStream::connect(address));
        }
        // Until this attempt fails, or has had its head start.
        let finished = if addresses.is_empty() {
            attempts.join_next().await
        } else {
            match tokio::time::timeout(NEXT_ADDRESS_AFTER, attempts.join_next()).await {
                Ok(finished) => finished,
                Err(_) => continue,
            }
        };
        match finished {
            Some(Ok(Ok(stream))) => return Ok(stream),
            Some(Ok(Err(error))) => last_error = Some(error),
            Some(Err(error)) => last_error = Some(io::Error::other(error)),
            None => {
                return Err(last_error.unwrap_or_else(|| {
                    io::Error::new(io::ErrorKind::NotFound, "the relay has no address")
                }));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn address(text: &str) -> SocketAddr {
        text.parse().expect("address")
    }

    #[test]
    fn the_second_attempt_uses_the_other_family() {
        let ordered = alternate_families(vec![
            address("[2001:db8::1]:443"),
            address("[2001:db8::2]:443"),
            address("192.0.2.1:443"),
        ]);
        assert_eq!(
            Vec::from(ordered),
            vec![
                address("[2001:db8::1]:443"),
                address("192.0.2.1:443"),
                address("[2001:db8::2]:443"),
            ]
        );
    }

    #[tokio::test]
    async fn a_refused_address_does_not_stop_the_next() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let live = listener.local_addr().expect("address");
        // Bound second, so its freed port cannot be the live one.
        let refused = {
            let closed = tokio::net::TcpListener::bind("127.0.0.1:0")
                .await
                .expect("bind");
            closed.local_addr().expect("address")
        };
        let stream = race(VecDeque::from([refused, live]))
            .await
            .expect("connect");
        assert_eq!(stream.peer_addr().expect("peer"), live);
    }

    #[tokio::test]
    async fn no_address_is_an_error() {
        assert!(race(VecDeque::new()).await.is_err());
    }
}
