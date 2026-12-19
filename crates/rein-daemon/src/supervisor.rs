//! Graceful shutdown signals for the daemon.
//!
//! The daemon installs a `SIGTERM`/`SIGINT` handler so `systemctl stop`
//! drains sessions rather than orphaning them. Agent processes themselves are
//! supervised where they start (`rein_harness::agent_process`): a liveness
//! watcher in each agent's group and the agent ledger (`agent_ledger`) end
//! them when the daemon dies without that chance (ADR-021, ADR-202).

/// `SIGTERM` and `SIGINT` (Ctrl-C) listeners on Unix, Ctrl-C elsewhere.
///
/// On Unix both are installed when this is made, not when it is first
/// awaited: from then on a signal is caught and waits here, instead of
/// ending the process with the default action. So a daemon that says it is
/// ready after making this can be stopped gracefully from that moment on.
pub struct ShutdownSignal {
    #[cfg(unix)]
    term: Option<tokio::signal::unix::Signal>,
    #[cfg(unix)]
    interrupt: Option<tokio::signal::unix::Signal>,
}

impl ShutdownSignal {
    /// Installs the listeners now.
    pub fn install() -> Self {
        #[cfg(unix)]
        {
            use tokio::signal::unix::{SignalKind, signal};
            let term = signal(SignalKind::terminate())
                .inspect_err(|error| {
                    tracing::warn!(%error, "could not listen for SIGTERM; Ctrl-C still works");
                })
                .ok();
            let interrupt = signal(SignalKind::interrupt()).ok();
            Self { term, interrupt }
        }
        #[cfg(not(unix))]
        {
            Self {}
        }
    }

    /// Waits for the first signal.
    pub async fn recv(self) {
        #[cfg(unix)]
        {
            async fn next(signal: Option<tokio::signal::unix::Signal>) {
                match signal {
                    Some(mut signal) => {
                        signal.recv().await;
                    }
                    None => std::future::pending().await,
                }
            }
            tokio::select! {
                () = next(self.term) => tracing::info!("received SIGTERM, shutting down"),
                () = next(self.interrupt) => tracing::info!("received SIGINT, shutting down"),
            }
        }

        #[cfg(not(unix))]
        {
            let _ = tokio::signal::ctrl_c().await;
            tracing::info!("received Ctrl-C, shutting down");
        }
    }
}
