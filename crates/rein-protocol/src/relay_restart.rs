//! How far apart daemons come back after a relay restart.
//!
//! A relay that restarts closes every socket with
//! [`crate::RELAY_RESTART_CLOSE_CODE`]. With a handful of computers they may
//! all return within a moment; with ten thousand that is a wave its database
//! cannot take. The relay is the one that knows how many there are, so it says
//! in the close reason over how many seconds they should spread out.
//!
//! Peers have always read the code and not the words, so an older one ignores
//! the addition.

use crate::RELAY_RESTART_CLOSE_REASON;

/// The most seconds a daemon waits because a relay asked for it.
pub const RELAY_RESTART_SPREAD_MAX_SECS: u32 = 120;

/// The close reason that asks daemons to return over `spread_secs`; the plain
/// reason for 0, which leaves the wait to them.
pub fn relay_restart_reason(spread_secs: u32) -> String {
    if spread_secs == 0 {
        return RELAY_RESTART_CLOSE_REASON.to_owned();
    }
    let spread = spread_secs.min(RELAY_RESTART_SPREAD_MAX_SECS);
    format!("{RELAY_RESTART_CLOSE_REASON} spread={spread}")
}

/// The seconds a close reason asks for, within
/// [`RELAY_RESTART_SPREAD_MAX_SECS`]. `None` when it names none.
pub fn relay_restart_spread(reason: &str) -> Option<u32> {
    let spread = reason
        .strip_prefix(RELAY_RESTART_CLOSE_REASON)?
        .strip_prefix(" spread=")?
        .parse::<u32>()
        .ok()?;
    (spread > 0).then(|| spread.min(RELAY_RESTART_SPREAD_MAX_SECS))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reason_says_the_spread_it_was_made_with() {
        assert_eq!(relay_restart_reason(0), "relay_restarting");
        assert_eq!(relay_restart_spread("relay_restarting"), None);
        assert_eq!(relay_restart_reason(50), "relay_restarting spread=50");
        assert_eq!(relay_restart_spread(&relay_restart_reason(50)), Some(50));
        // A close reason holds at most 123 bytes.
        assert!(relay_restart_reason(u32::MAX).len() <= 123);
    }

    #[test]
    fn a_strange_reason_never_makes_a_daemon_wait_long() {
        assert_eq!(
            relay_restart_spread("relay_restarting spread=999999"),
            Some(RELAY_RESTART_SPREAD_MAX_SECS)
        );
        for reason in [
            "",
            "bye",
            "relay_restarting spread=",
            "relay_restarting spread=-1",
            "relay_restarting spread=0",
            "relay_restarting spread=99999999999",
        ] {
            assert_eq!(relay_restart_spread(reason), None, "{reason:?}");
        }
    }
}
