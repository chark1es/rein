//! The steps of adding a computer over SSH, and the life of its forward,
//! as pure state machines (ADR-142). `runner.rs` and `mod.rs` do the work;
//! these rules say which step may follow which, so a step that reports out
//! of order is a bug the tests catch, not a progress bar that jumps back.

use std::time::Duration;

use serde::Serialize;

use super::errors::FailureKind;

/// Where adding a computer is. The app shows one line per stage.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Stage {
    /// Signing in over SSH and reading the host.
    Checking,
    /// Downloading and verifying reind on this computer.
    Fetching,
    /// Copying it to the host.
    Uploading,
    /// Starting reind on the host, or finding it running.
    Starting,
    /// Minting the pairing on the host.
    Pairing,
    /// Opening the forward to it; the app pairs over it next.
    Forwarding,
    /// Done: the app has what it needs to connect.
    Ready,
    /// Stopped with a reason.
    Failed(FailureKind),
}

/// What a step reported.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    /// The host was read and is supported.
    Checked {
        /// Whether a reind already there is kept.
        reuse: bool,
    },
    /// The release was verified here.
    Fetched,
    /// It is on the host and its checksum matched.
    Uploaded,
    /// reind answers on the host.
    Started,
    /// The pairing was minted.
    Minted,
    /// The forward reaches the daemon.
    Forwarded,
    /// The step failed.
    Failed(FailureKind),
}

/// A step that may not follow the current one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OutOfOrder {
    /// Where the flow was.
    pub from: Stage,
    /// What arrived.
    pub event: Event,
}

/// The next stage, or why the event cannot happen now. A failure ends any
/// stage that is still running; a finished flow takes nothing more.
pub fn advance(from: Stage, event: Event) -> Result<Stage, OutOfOrder> {
    use Event as E;
    use Stage as S;
    let next = match (from, event) {
        (S::Ready | S::Failed(_), _) => None,
        (_, E::Failed(kind)) => Some(S::Failed(kind)),
        (S::Checking, E::Checked { reuse: true }) => Some(S::Starting),
        (S::Checking, E::Checked { reuse: false }) => Some(S::Fetching),
        (S::Fetching, E::Fetched) => Some(S::Uploading),
        (S::Uploading, E::Uploaded) => Some(S::Starting),
        (S::Starting, E::Started) => Some(S::Pairing),
        (S::Pairing, E::Minted) => Some(S::Forwarding),
        (S::Forwarding, E::Forwarded) => Some(S::Ready),
        _ => None,
    };
    next.ok_or(OutOfOrder { from, event })
}

/// A forward's state, as Settings → Hosts shows it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ForwardState {
    /// `ssh -N` is starting, or has not reached the daemon yet.
    Connecting,
    /// The forward reaches the daemon.
    Up,
    /// It ended; the next dial is after `retry_in_ms`.
    Waiting {
        /// How long until the next dial, or zero while waiting for sign-in.
        retry_in_ms: u64,
        /// What ended it the last time.
        reason: FailureKind,
    },
    /// Stopped for good: the computer was removed, or the app quits.
    Stopped,
}

/// The first wait after a forward ends.
pub const RETRY_FIRST: Duration = Duration::from_secs(1);

/// The longest wait between dials. A laptop that wakes or changes network
/// is back within this, or sooner when the app asks (`ssh_reconnect`).
pub const RETRY_MAX: Duration = Duration::from_secs(30);

/// How long a forward must stay up for the next failure to start the
/// back-off from the beginning again.
pub const HEALTHY_AFTER: Duration = Duration::from_secs(60);

/// The wait before dial number `failures` (1 for the first failure):
/// doubling from [`RETRY_FIRST`] up to [`RETRY_MAX`].
pub fn retry_delay(failures: u32) -> Duration {
    let exponent = failures.saturating_sub(1).min(16);
    RETRY_FIRST.saturating_mul(1u32 << exponent).min(RETRY_MAX)
}

/// Failures to count after a forward that ran for `uptime` ended: a forward
/// that was healthy long enough starts over.
pub fn failures_after(previous: u32, uptime: Duration) -> u32 {
    if uptime >= HEALTHY_AFTER {
        1
    } else {
        previous.saturating_add(1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_fresh_install_walks_every_step_in_order() {
        let mut stage = Stage::Checking;
        for event in [
            Event::Checked { reuse: false },
            Event::Fetched,
            Event::Uploaded,
            Event::Started,
            Event::Minted,
            Event::Forwarded,
        ] {
            stage = advance(stage, event).unwrap();
        }
        assert_eq!(stage, Stage::Ready);
    }

    #[test]
    fn a_kept_reind_skips_fetching_and_uploading() {
        let stage = advance(Stage::Checking, Event::Checked { reuse: true }).unwrap();
        assert_eq!(stage, Stage::Starting);
        assert!(advance(stage, Event::Fetched).is_err());
    }

    #[test]
    fn steps_out_of_order_are_refused() {
        assert_eq!(
            advance(Stage::Checking, Event::Minted),
            Err(OutOfOrder {
                from: Stage::Checking,
                event: Event::Minted
            })
        );
        assert!(advance(Stage::Fetching, Event::Started).is_err());
        assert!(advance(Stage::Forwarding, Event::Uploaded).is_err());
    }

    #[test]
    fn a_failure_ends_any_running_step_and_nothing_follows_the_end() {
        for stage in [
            Stage::Checking,
            Stage::Fetching,
            Stage::Uploading,
            Stage::Starting,
            Stage::Pairing,
            Stage::Forwarding,
        ] {
            assert_eq!(
                advance(stage, Event::Failed(FailureKind::Unreachable)),
                Ok(Stage::Failed(FailureKind::Unreachable))
            );
        }
        let failed = Stage::Failed(FailureKind::AuthNeeded);
        assert!(advance(failed, Event::Checked { reuse: true }).is_err());
        assert!(advance(Stage::Ready, Event::Failed(FailureKind::Other)).is_err());
    }

    #[test]
    fn a_dropped_forward_backs_off_and_a_healthy_one_starts_over() {
        assert_eq!(retry_delay(1), Duration::from_secs(1));
        assert_eq!(retry_delay(2), Duration::from_secs(2));
        assert_eq!(retry_delay(5), Duration::from_secs(16));
        assert_eq!(retry_delay(6), RETRY_MAX);
        assert_eq!(retry_delay(400), RETRY_MAX);
        assert_eq!(failures_after(4, Duration::from_secs(3)), 5);
        assert_eq!(failures_after(4, HEALTHY_AFTER), 1);
        assert_eq!(failures_after(u32::MAX, Duration::ZERO), u32::MAX);
    }
}
