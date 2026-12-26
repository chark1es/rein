//! The listener on this computer's tailnet address.
//!
//! Tailscale often starts after rein (rein opens at login, a service starts at
//! boot, or the person signs in to Tailscale later) and can go away again. A
//! small supervisor follows the address: it binds the listener when the
//! address appears, moves it when the address changes and drops it when the
//! address is gone. The address is advertised only while something listens on
//! it ([`TailnetListener::bound`]), so a client never keeps dialling a dead
//! route. It runs signed in or not: a directly paired device uses the tailnet
//! without an account.

use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex, PoisonError};

use axum::Router;
use tokio::net::TcpListener;
use tokio::time::Instant;

use super::network::{ADDRESS_CHECK_INTERVAL, ADDRESS_REFRESH_INTERVAL};
use crate::network_access::{Running, spawn_listener};

/// Where the supervisor reads this computer's addresses from.
#[async_trait::async_trait]
pub(crate) trait TailnetSource: Send + Sync {
    /// Every usable address now; cheap enough to read every few seconds. Asks
    /// the system, which can block: call it off the runtime.
    fn addresses(&self) -> Vec<IpAddr>;
    /// The tailnet address, when Tailscale is up. May run the tailscale CLI.
    async fn tailnet(&self) -> Option<IpAddr>;
}

/// The real interfaces and Tailscale.
pub(crate) struct SystemTailnet;

#[async_trait::async_trait]
impl TailnetSource for SystemTailnet {
    fn addresses(&self) -> Vec<IpAddr> {
        super::network::interface_addresses()
    }

    async fn tailnet(&self) -> Option<IpAddr> {
        super::tailscale::tailnet_ip_async().await
    }
}

/// The tailnet address the daemon answers on, shared with the publisher.
#[derive(Default)]
pub struct TailnetListener {
    bound: Mutex<Option<SocketAddr>>,
}

impl TailnetListener {
    /// The tailnet address the daemon listens on right now.
    pub fn bound(&self) -> Option<SocketAddr> {
        *self.bound.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn set_bound(&self, addr: Option<SocketAddr>) {
        *self.bound.lock().unwrap_or_else(PoisonError::into_inner) = addr;
    }

    /// Follows the tailnet address until the task is aborted, which also stops
    /// the listener.
    ///
    /// `served` are the daemon's other sockets: one that already answers on
    /// the tailnet address (a wildcard bind) needs no second listener.
    pub(crate) async fn run(
        self: Arc<Self>,
        source: Arc<dyn TailnetSource>,
        app: Router,
        port: u16,
        served: Vec<SocketAddr>,
    ) {
        let mut ticker = tokio::time::interval(ADDRESS_CHECK_INTERVAL);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut seen: Vec<IpAddr> = Vec::new();
        let mut looked_at: Option<Instant> = None;
        let mut wanted: Option<SocketAddr> = None;
        let mut running: Option<Running> = None;
        let mut warned: Option<SocketAddr> = None;
        loop {
            ticker.tick().await;
            // The system answers in its own time, and nothing else the daemon
            // serves may wait for it.
            let asked = Arc::clone(&source);
            let Ok(addresses) = tokio::task::spawn_blocking(move || asked.addresses()).await else {
                continue;
            };
            if wanted.is_some_and(|addr| !addresses.contains(&addr.ip())) {
                wanted = None;
                self.set_bound(None);
                if let Some(running) = running.take() {
                    running.stop().await;
                    tracing::info!("the tailnet address is gone; stopped listening on it");
                }
            }
            // Only a change can bring Tailscale up. The slower look covers a
            // CLI that was not ready when its address appeared.
            let due = looked_at.is_none_or(|at| at.elapsed() >= ADDRESS_REFRESH_INTERVAL);
            if wanted.is_none() && (due || addresses != seen) {
                wanted = source
                    .tailnet()
                    .await
                    .filter(|ip| !ip.is_loopback())
                    .map(|ip| SocketAddr::new(ip, port));
                looked_at = Some(Instant::now());
            }
            seen = addresses;

            let Some(addr) = wanted.filter(|_| self.bound().is_none()) else {
                continue;
            };
            if served.iter().any(|other| answers_on(*other, addr)) {
                self.set_bound(Some(addr));
                continue;
            }
            // A failed bind is tried again at the next check.
            match TcpListener::bind(addr).await {
                Ok(listener) => {
                    running = Some(spawn_listener(listener, app.clone()));
                    self.set_bound(Some(addr));
                    tracing::info!(%addr, "listening on the tailnet address");
                }
                // A dual-stack `[::]` bind also holds the IPv4 port.
                Err(error)
                    if error.kind() == std::io::ErrorKind::AddrInUse
                        && served
                            .iter()
                            .any(|other| other.ip().is_unspecified() && other.port() == port) =>
                {
                    self.set_bound(Some(addr));
                }
                Err(error) if warned == Some(addr) => {
                    tracing::debug!(%addr, %error, "still cannot bind the tailnet address");
                }
                Err(error) => {
                    warned = Some(addr);
                    tracing::warn!(
                        %addr,
                        %error,
                        "could not bind the tailnet address; relay and LAN remain available"
                    );
                }
            }
        }
    }
}

/// Whether the socket bound at `served` already accepts connections to `addr`.
fn answers_on(served: SocketAddr, addr: SocketAddr) -> bool {
    served == addr
        || (served.port() == addr.port()
            && served.ip().is_unspecified()
            && served.is_ipv4() == addr.is_ipv4())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Interfaces and Tailscale as a table the test changes.
    #[derive(Default)]
    struct Table {
        addresses: Mutex<Vec<IpAddr>>,
        tailnet: Mutex<Option<IpAddr>>,
    }

    impl Table {
        fn set(&self, addresses: &[&str], tailnet: Option<&str>) {
            *self.addresses.lock().unwrap() = addresses
                .iter()
                .map(|address| address.parse().unwrap())
                .collect();
            *self.tailnet.lock().unwrap() = tailnet.map(|address| address.parse().unwrap());
        }
    }

    #[async_trait::async_trait]
    impl TailnetSource for Table {
        fn addresses(&self) -> Vec<IpAddr> {
            self.addresses.lock().unwrap().clone()
        }

        async fn tailnet(&self) -> Option<IpAddr> {
            *self.tailnet.lock().unwrap()
        }
    }

    /// An address this computer has for sure, standing in for a tailnet one.
    /// The supervisor refuses loopback, so the test needs a real interface;
    /// `None` on a host without one.
    fn own_address() -> Option<IpAddr> {
        super::super::network::interface_addresses()
            .into_iter()
            .find(IpAddr::is_ipv4)
    }

    async fn until(what: &str, check: impl Fn() -> bool) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        while !check() {
            assert!(std::time::Instant::now() < deadline, "never: {what}");
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    }

    #[tokio::test(start_paused = true)]
    async fn the_listener_follows_the_tailnet_address() {
        let Some(own) = own_address() else {
            return;
        };
        let own = own.to_string();
        // A free port, released again for the supervisor.
        let port = TcpListener::bind((own.as_str(), 0))
            .await
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let table = Arc::new(Table::default());
        let tailnet = Arc::new(TailnetListener::default());
        let source: Arc<dyn TailnetSource> = table.clone();
        let task = tokio::spawn(Arc::clone(&tailnet).run(source, Router::new(), port, Vec::new()));
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        assert_eq!(tailnet.bound(), None, "nothing to listen on yet");

        // Tailscale comes up while the daemon runs.
        table.set(&[&own], Some(&own));
        until("bound", || tailnet.bound().is_some()).await;
        let addr = tailnet.bound().unwrap();
        assert_eq!(addr, SocketAddr::new(own.parse().unwrap(), port));
        tokio::net::TcpStream::connect(addr).await.expect("answers");

        // It goes away: no longer advertised, and the socket is closed.
        table.set(&[], None);
        until("released", || tailnet.bound().is_none()).await;
        until("closed", || std::net::TcpListener::bind(addr).is_ok()).await;

        // It comes back; stopping the daemon ends the listener with the task.
        table.set(&[&own], Some(&own));
        until("bound again", || tailnet.bound().is_some()).await;
        task.abort();
        until("stopped", || std::net::TcpListener::bind(addr).is_ok()).await;
    }

    #[tokio::test(start_paused = true)]
    async fn an_address_that_cannot_be_bound_is_not_advertised() {
        let table = Arc::new(Table::default());
        // TEST-NET-1: no computer has it, so binding it fails.
        table.set(&["192.0.2.1"], Some("192.0.2.1"));
        let tailnet = Arc::new(TailnetListener::default());
        let source: Arc<dyn TailnetSource> = table.clone();
        let task = tokio::spawn(Arc::clone(&tailnet).run(source, Router::new(), 1, Vec::new()));
        tokio::time::sleep(ADDRESS_CHECK_INTERVAL * 3).await;
        assert_eq!(tailnet.bound(), None);
        assert!(!task.is_finished(), "it keeps trying");
        task.abort();
    }

    /// A system that is slow to list its interfaces.
    struct Slow {
        asked: tokio::sync::Notify,
        answer: Mutex<std::sync::mpsc::Receiver<()>>,
    }

    #[async_trait::async_trait]
    impl TailnetSource for Slow {
        fn addresses(&self) -> Vec<IpAddr> {
            self.asked.notify_one();
            // Until the test drops the sender.
            let _ = self.answer.lock().unwrap().recv();
            Vec::new()
        }

        async fn tailnet(&self) -> Option<IpAddr> {
            None
        }
    }

    /// The first look runs while clients connect: a daemon that waited for it
    /// on its runtime answered nobody meanwhile.
    #[test]
    fn a_slow_interface_list_does_not_hold_up_the_daemon() {
        let (answer, answered) = std::sync::mpsc::channel();
        let (done, finished) = std::sync::mpsc::channel();
        let daemon = std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            runtime.block_on(async {
                let source = Arc::new(Slow {
                    asked: tokio::sync::Notify::new(),
                    answer: Mutex::new(answered),
                });
                let tailnet = Arc::new(TailnetListener::default());
                let run = tailnet.run(source.clone(), Router::new(), 1, Vec::new());
                let task = tokio::spawn(run);
                source.asked.notified().await;
                // This runtime still runs its other tasks.
                let _ = done.send(());
                task.abort();
            });
        });
        let served = finished.recv_timeout(std::time::Duration::from_secs(10));
        drop(answer);
        daemon.join().unwrap();
        assert!(served.is_ok(), "the runtime waited for the interface list");
    }

    #[test]
    fn a_wildcard_bind_already_answers_on_the_tailnet() {
        let tailnet: SocketAddr = "100.64.1.5:47800".parse().unwrap();
        for (served, expected) in [
            ("100.64.1.5:47800", true),
            ("0.0.0.0:47800", true),
            ("0.0.0.0:47801", false),
            ("127.0.0.1:47800", false),
            ("[::]:47800", false),
        ] {
            assert_eq!(answers_on(served.parse().unwrap(), tailnet), expected);
        }
    }
}
