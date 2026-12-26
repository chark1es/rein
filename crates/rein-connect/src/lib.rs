//! The self-hostable rein relay (ADR-018).
//!
//! `rein-connect` routes opaque Noise frames between paired devices and
//! daemons, authenticates users over OIDC, and persists accounts, pairings,
//! environment links and the synced event log in Postgres (ADR-010, ADR-012).
//!
//! The crate is split so the wire contract stays testable without a socket:
//!
//! - [`config`] loads deployment configuration from TOML and the environment;
//! - [`crypto`] owns the KEK, envelope encryption and pairing-secret hashing;
//! - [`jwt`] issues and verifies rein's EdDSA session tokens;
//! - [`dpop`] verifies the per-request proof that binds a token to a device key;
//! - [`oidc`] performs discovery, the authorization-code flow and the device grant;
//! - [`store`] is the Postgres system of record;
//! - [`pairing`] creates and claims `rein://pair?...` payloads;
//! - [`relay`] routes opaque frames and broadcasts presence;
//! - [`retention`] deletes expired sign-in state on an interval;
//! - [`api`] exposes the REST surface and serves the built web UI.

use std::net::SocketAddr;

use axum::serve::ListenerExt;

pub mod account_limits;
pub mod alerts;
pub mod api;
pub mod apns;
pub mod config;
pub mod crypto;
pub mod dpop;
pub mod error;
pub mod jwt;
pub mod mcp_sync;
pub mod oidc;
pub mod pairing;
pub mod push;
pub mod rate_limit;
pub mod relay;
pub mod retention;
pub mod store;
pub mod vault_sync;
pub mod web;

pub use api::{AppState, build_state, router};
pub use config::Config;
pub use error::{AppError, Result};

/// Default listen address for the relay.
pub fn default_addr() -> SocketAddr {
    SocketAddr::from(([0, 0, 0, 0], 8080))
}

/// Serves the relay until the process receives SIGTERM or SIGINT, then
/// shuts down gracefully (see [`serve_until`]).
pub async fn serve(addr: SocketAddr, state: AppState) -> std::io::Result<()> {
    let listener = tokio::net::TcpListener::bind(addr).await?;
    tracing::info!(%addr, "rein-connect listening");
    serve_until(listener, state, stop_signal()).await
}

/// Serves the relay on `listener` until `stop` resolves, then shuts down
/// gracefully (ADR-089):
///
/// 1. the listener stops accepting and new `/relay` upgrades are refused;
/// 2. every relay WebSocket is closed with code 1012 and reason
///    `relay_restarting`, which tells daemons and apps to reconnect within a
///    few seconds without counting a failure;
/// 3. the relay waits up to [`relay::DRAIN_TIMEOUT`], first for HTTP requests
///    in flight (an upgrade still authenticating is counted and re-checks the
///    shutdown before it upgrades), then for sockets to finish their cleanup
///    (presence rows, audit), then returns.
pub async fn serve_until(
    listener: tokio::net::TcpListener,
    state: AppState,
    stop: impl std::future::Future<Output = ()> + Send + 'static,
) -> std::io::Result<()> {
    let _sweep = retention::spawn(state.store.clone(), state.config.clone());
    let relay = state.relay.clone();
    let (accepting, mut stop_accepting) = tokio::sync::watch::channel(false);
    let app = router(state).into_make_service_with_connect_info::<SocketAddr>();
    // Nagle's algorithm would hold a small frame until the last one is acked.
    let listener = listener.tap_io(|stream| {
        let _ = stream.set_nodelay(true);
    });
    let mut server = tokio::spawn(async move {
        axum::serve(listener, app)
            .with_graceful_shutdown(async move {
                let _ = stop_accepting.wait_for(|stop| *stop).await;
            })
            .await
    });
    tokio::select! {
        result = &mut server => return flatten(result),
        () = stop => {}
    }
    tracing::info!(
        sockets = relay.open_sockets(),
        "rein-connect stopping: closing relay sockets and draining"
    );
    relay.begin_shutdown();
    let _ = accepting.send(true);
    // HTTP first: once the server has stopped admitting requests, no upgrade
    // can register a socket the drain below would miss. Then the sockets,
    // each of which closes with 1012. One deadline covers both.
    let drained = tokio::time::timeout(relay::DRAIN_TIMEOUT, async {
        let _ = (&mut server).await;
        relay.drained().await;
    })
    .await;
    if drained.is_err() {
        tracing::warn!(
            sockets = relay.open_sockets(),
            "rein-connect drain timed out; exiting anyway"
        );
        server.abort();
    } else {
        tracing::info!("rein-connect drained");
    }
    Ok(())
}

fn flatten(
    result: std::result::Result<std::io::Result<()>, tokio::task::JoinError>,
) -> std::io::Result<()> {
    result.map_err(std::io::Error::other)?
}

/// Resolves on SIGTERM (what Docker and Coolify send) or SIGINT (Ctrl-C).
pub async fn stop_signal() {
    let interrupt = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let terminate = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut signal) => {
                signal.recv().await;
            }
            Err(error) => {
                tracing::warn!(%error, "cannot listen for SIGTERM");
                std::future::pending::<()>().await;
            }
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();
    tokio::select! {
        () = interrupt => tracing::info!("SIGINT received"),
        () = terminate => tracing::info!("SIGTERM received"),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn default_address_is_the_relay_port() {
        assert_eq!(super::default_addr().port(), 8080);
    }
}
