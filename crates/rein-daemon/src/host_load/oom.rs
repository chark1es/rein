//! Who the Linux OOM killer picks first (ADR-140).
//!
//! When memory runs out, the kernel kills the process with the highest
//! `oom_score`, which grows with memory use and `oom_score_adj`. The daemon
//! should be the last to go: it holds every thread, and an agent it loses
//! comes back on the next message.
//!
//! - The daemon lowers its own adjustment to [`DAEMON_SCORE_ADJ`]. The kernel
//!   allows that only with `CAP_SYS_RESOURCE` (a root or system service, or
//!   a unit with `OOMScoreAdjust=`); an ordinary user's daemon cannot, and
//!   keeps the score it has.
//! - Every agent's harness is raised to [`AGENT_SCORE_ADJ`] as it starts.
//!   Raising needs no privilege, so this works for every daemon, and with
//!   the daemon's own score unchanged it is what makes an agent go first.
//!   Processes the harness starts afterwards inherit it.

// Only Linux has an OOM score to change; elsewhere this is all unused.
#![cfg_attr(not(target_os = "linux"), allow(dead_code))]

/// The daemon's own adjustment, where the kernel lets it lower one.
pub(crate) const DAEMON_SCORE_ADJ: i32 = -500;
/// An agent's adjustment: well above an ordinary process's 0.
pub(crate) const AGENT_SCORE_ADJ: i32 = 300;

/// What the daemon could do about its own score.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DaemonProtection {
    /// Lowered (or already at least that low).
    Lowered,
    /// The kernel refused: the daemon has no `CAP_SYS_RESOURCE`. Agents are
    /// still raised.
    NotAllowed,
    /// Not Linux, or `/proc` is not there.
    Unavailable,
}

/// The adjustment to write for an agent now at `current`; `None` when it is
/// already at least as likely to be picked.
pub(crate) fn agent_adjustment(current: i32) -> Option<i32> {
    (current < AGENT_SCORE_ADJ).then_some(AGENT_SCORE_ADJ)
}

/// Lowers the daemon's own adjustment, where allowed.
#[cfg(target_os = "linux")]
pub(crate) fn protect_daemon() -> DaemonProtection {
    const PATH: &str = "/proc/self/oom_score_adj";
    let Some(current) = read_adjustment(PATH) else {
        return DaemonProtection::Unavailable;
    };
    if current <= DAEMON_SCORE_ADJ {
        return DaemonProtection::Lowered;
    }
    match std::fs::write(PATH, DAEMON_SCORE_ADJ.to_string()) {
        Ok(()) => DaemonProtection::Lowered,
        Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => {
            DaemonProtection::NotAllowed
        }
        Err(_) => DaemonProtection::Unavailable,
    }
}

#[cfg(not(target_os = "linux"))]
pub(crate) fn protect_daemon() -> DaemonProtection {
    DaemonProtection::Unavailable
}

/// Raises one agent harness's adjustment; returns whether it was written.
#[cfg(target_os = "linux")]
pub(crate) fn expose_agent(pid: u32) -> bool {
    let path = format!("/proc/{pid}/oom_score_adj");
    let Some(next) = read_adjustment(&path).and_then(agent_adjustment) else {
        return false;
    };
    std::fs::write(&path, next.to_string()).is_ok()
}

#[cfg(not(target_os = "linux"))]
pub(crate) fn expose_agent(_pid: u32) -> bool {
    false
}

#[cfg(target_os = "linux")]
fn read_adjustment(path: &str) -> Option<i32> {
    std::fs::read_to_string(path).ok()?.trim().parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_agent_is_raised_but_never_lowered() {
        assert_eq!(agent_adjustment(0), Some(AGENT_SCORE_ADJ));
        // Inherited from a daemon that lowered itself.
        assert_eq!(agent_adjustment(DAEMON_SCORE_ADJ), Some(AGENT_SCORE_ADJ));
        assert_eq!(agent_adjustment(AGENT_SCORE_ADJ), None);
        assert_eq!(agent_adjustment(1000), None);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_child_is_raised_without_privilege() {
        let mut child = std::process::Command::new("sleep")
            .arg("30")
            .spawn()
            .expect("sleep");
        let pid = child.id();
        let before = read_adjustment(&format!("/proc/{pid}/oom_score_adj")).expect("readable");
        let written = expose_agent(pid);
        let after = read_adjustment(&format!("/proc/{pid}/oom_score_adj")).expect("readable");
        let _ = child.kill();
        let _ = child.wait();
        if before < AGENT_SCORE_ADJ {
            assert!(written);
            assert_eq!(after, AGENT_SCORE_ADJ);
        } else {
            assert!(!written);
            assert_eq!(after, before);
        }
    }
}
