//! Which local daemon this launch uses (ADR-099).
//!
//! T3 Code never reuses a backend it did not start: when its desktop app
//! starts, it ends any backend an earlier launch left running, then starts its
//! own from the app it ships with. rein's shell used to take whatever answered
//! on the local port. After a crash, or an update that left the old `reind`
//! running, the new app kept talking to the old daemon: the old version, with
//! no control channel, and nothing to stop it on quit.
//!
//! Now, before the first start, the shell asks the daemon that answers for its
//! version and running work (`/healthz`), and counts the processes that run
//! this install's bundled binary but were not started by this launch:
//!
//! - one of those is an earlier launch's sidecar: it is replaced by this
//!   app's own, at once when it is idle, otherwise as soon as its last turn
//!   and install finish and its last terminal closes, so a restart never ends
//!   any of them;
//! - otherwise the daemon belongs to another install (`reind` on `PATH`, a
//!   service): it stays, since something else manages it. A different version
//!   is logged.
//!
//! All of this is about a daemon of this user. One that is not (`ownership`)
//! never gets here: it is left alone and not used (ADR-261).
//!
//! Pure: the shell feeds it what it read.

/// What a daemon's `/healthz` reports.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Health {
    /// The daemon's version; `None` when it did not say.
    pub version: Option<String>,
    /// Turns running right now.
    pub active_turns: u64,
    /// Harness installs running right now; 0 from a daemon that does not say.
    pub running_installs: u64,
    /// Terminals whose shell still runs; 0 from a daemon that does not say.
    pub open_terminals: u64,
    /// Only a daemon that checked background work can authorize replacement.
    pub restart_idle: bool,
}

impl Health {
    /// A session may still be working after its turn ended (ADR-228).
    pub fn is_idle(&self) -> bool {
        self.restart_idle
            && self.active_turns == 0
            && self.running_installs == 0
            && self.open_terminals == 0
    }
}

/// What to do about the daemon that answers on the local port.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Takeover {
    /// Use it.
    Keep,
    /// Stop the leftover sidecars and start this app's own.
    Replace,
    /// The same, once it is idle ([`Health::is_idle`]); look again later.
    ReplaceWhenIdle {
        /// What it runs now; `None` when it did not answer.
        busy: Option<Health>,
    },
    /// Another install's daemon at another version: left alone.
    Foreign {
        /// Its version, when it said.
        version: Option<String>,
    },
}

/// Decides about the daemon that holds the local port, given what its
/// `/healthz` said (`None`: it did not answer in time), how many processes
/// run this install's bundled binary without this launch having started them
/// (`leftovers`), and this app's own version.
///
/// A leftover that does not answer waits like a busy one, with this silence
/// counted as its first silent poll ([`may_replace`]): a slow but live one
/// that answers later with work running keeps it, and a wedged one is
/// replaced once it stays silent, since it keeps this app's own daemon off the
/// port.
pub fn decide(health: Option<&Health>, leftovers: usize, app_version: &str) -> Takeover {
    if leftovers > 0 {
        return match health {
            Some(health) if health.is_idle() => Takeover::Replace,
            busy => Takeover::ReplaceWhenIdle {
                busy: busy.cloned(),
            },
        };
    }
    let Some(health) = health else {
        // Not this install's, and silent: nothing to compare or to stop.
        return Takeover::Keep;
    };
    match &health.version {
        Some(version) if same_version(version, app_version) => Takeover::Keep,
        version => Takeover::Foreign {
            version: version.clone(),
        },
    }
}

/// How many polls in a row a busy leftover may stay silent (while still
/// holding the port) before it is replaced anyway: it is wedged, and its
/// work can no longer be reached.
pub const SILENT_POLLS_BEFORE_REPLACE: u32 = 4;

/// Whether a replacement that waits for running work may go ahead now.
///
/// `health` is this poll's answer, `port_held` whether anything still holds
/// the port, and `silent_polls` how many polls in a row, this one included,
/// got no answer. A daemon that went away needs no wait; one that is only
/// slow to answer is not taken for idle.
pub fn may_replace(health: Option<&Health>, port_held: bool, silent_polls: u32) -> bool {
    match health {
        Some(health) => health.is_idle(),
        None => !port_held || silent_polls >= SILENT_POLLS_BEFORE_REPLACE,
    }
}

/// Versions compare as semver when both parse (so `2.3.0` and `v2.3.0` are
/// equal), else as trimmed text.
fn same_version(left: &str, right: &str) -> bool {
    let parse = |text: &str| semver::Version::parse(text.trim().trim_start_matches('v')).ok();
    match (parse(left), parse(right)) {
        (Some(left), Some(right)) => left == right,
        _ => left.trim() == right.trim(),
    }
}

/// The health report in a raw HTTP response to `GET /healthz`, or `None` when
/// it is not a successful JSON answer.
pub fn parse_health(response: &str) -> Option<Health> {
    let (head, body) = response.split_once("\r\n\r\n")?;
    let status = head.lines().next()?;
    if !(status.starts_with("HTTP/1.1 200") || status.starts_with("HTTP/1.0 200")) {
        return None;
    }
    let value: serde_json::Value = serde_json::from_str(body.trim()).ok()?;
    Some(Health {
        restart_idle: value.get("restart_idle").and_then(|v| v.as_bool()) == Some(true),
        version: value
            .get("version")
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned),
        active_turns: value
            .get("active_turns")
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(0),
        running_installs: value
            .get("running_installs")
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(0),
        open_terminals: value
            .get("open_terminals")
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(0),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn health(version: &str, active_turns: u64) -> Health {
        Health {
            version: Some(version.to_owned()),
            restart_idle: active_turns == 0,
            active_turns,
            running_installs: 0,
            open_terminals: 0,
        }
    }

    #[test]
    fn a_leftover_sidecar_is_replaced_whatever_its_version() {
        // The old version after an update, or this version after a crash:
        // either way no launch holds it, so this app runs its own.
        assert_eq!(
            decide(Some(&health("2.2.0", 0)), 1, "2.3.0"),
            Takeover::Replace
        );
        assert_eq!(
            decide(Some(&health("2.3.0", 0)), 1, "2.3.0"),
            Takeover::Replace
        );
        assert_eq!(
            decide(Some(&health("2.3.0", 0)), 2, "2.3.0"),
            Takeover::Replace
        );
    }

    #[test]
    fn a_busy_leftover_is_replaced_only_after_its_turns_finish() {
        assert_eq!(
            decide(Some(&health("2.2.0", 2)), 1, "2.3.0"),
            Takeover::ReplaceWhenIdle {
                busy: Some(health("2.2.0", 2))
            }
        );
        assert!(!may_replace(Some(&health("2.2.0", 1)), true, 0));
        assert!(may_replace(Some(&health("2.2.0", 0)), true, 0));
        assert!(
            may_replace(None, false, 1),
            "a daemon that went away needs no wait"
        );
        // A busy daemon that misses one answer is not taken for idle.
        assert!(!may_replace(None, true, 1));
        assert!(!may_replace(None, true, SILENT_POLLS_BEFORE_REPLACE - 1));
        assert!(may_replace(None, true, SILENT_POLLS_BEFORE_REPLACE));
    }

    /// The person went on working in it, so a dev server outlives the turn.
    #[test]
    fn a_leftover_with_a_terminal_or_an_install_waits_too() {
        let terminal = Health {
            open_terminals: 1,
            ..health("2.2.0", 0)
        };
        let install = Health {
            running_installs: 1,
            ..health("2.2.0", 0)
        };
        for busy in [terminal, install] {
            assert_eq!(
                decide(Some(&busy), 1, "2.3.0"),
                Takeover::ReplaceWhenIdle {
                    busy: Some(busy.clone())
                }
            );
            assert!(!may_replace(Some(&busy), true, 0));
        }
        // An older answer cannot rule out a session-bound job.
        let old = parse_health("HTTP/1.1 200 OK\r\n\r\n{\"version\":\"2.2.0\",\"active_turns\":0}")
            .expect("a health report");
        assert!(!may_replace(Some(&old), true, 0));
    }

    #[test]
    fn a_leftover_that_does_not_answer_waits_then_is_replaced() {
        // Found by its executable, not by asking it, so a silent leftover is
        // still seen. It gets the same grace as a busy one: a slow but live
        // daemon is not stopped mid-turn on one missed answer.
        assert_eq!(
            decide(None, 1, "2.3.0"),
            Takeover::ReplaceWhenIdle { busy: None }
        );
        // This silence was the first silent poll; it goes once it stays
        // silent, or at once when it answers idle or frees the port.
        assert!(!may_replace(None, true, 1));
        assert!(may_replace(None, true, SILENT_POLLS_BEFORE_REPLACE));
        assert!(may_replace(Some(&health("2.2.0", 0)), true, 0));
        assert!(may_replace(None, false, 2));
        // Another install's silent daemon is nothing this app can judge.
        assert_eq!(decide(None, 0, "2.3.0"), Takeover::Keep);
    }

    #[test]
    fn another_install_s_daemon_is_kept() {
        assert_eq!(
            decide(Some(&health("2.3.0", 0)), 0, "2.3.0"),
            Takeover::Keep
        );
        assert_eq!(
            decide(Some(&health("v2.3.0", 3)), 0, "2.3.0"),
            Takeover::Keep
        );
        assert_eq!(
            decide(Some(&health("2.1.0", 0)), 0, "2.3.0"),
            Takeover::Foreign {
                version: Some("2.1.0".into())
            }
        );
        assert_eq!(
            decide(
                Some(&Health {
                    version: None,
                    restart_idle: false,
                    active_turns: 0,
                    running_installs: 0,
                    open_terminals: 0
                }),
                0,
                "2.3.0"
            ),
            Takeover::Foreign { version: None }
        );
    }

    #[test]
    fn health_reads_the_daemon_s_answer() {
        let response = "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\n\
                        content-length: 80\r\n\r\n\
                        {\"status\":\"ok\",\"version\":\"2.3.0\",\"threads\":4,\
                        \"active_turns\":1,\"uptime_ms\":5}";
        assert_eq!(parse_health(response), Some(health("2.3.0", 1)));
        assert_eq!(
            parse_health("HTTP/1.1 503 Service Unavailable\r\n\r\n{}"),
            None
        );
        assert_eq!(parse_health("HTTP/1.1 200 OK\r\n\r\nnot json"), None);
        assert_eq!(parse_health("garbage"), None);
        assert_eq!(
            parse_health("HTTP/1.1 200 OK\r\n\r\n{\"status\":\"ok\"}"),
            Some(Health {
                version: None,
                restart_idle: false,
                active_turns: 0,
                running_installs: 0,
                open_terminals: 0
            })
        );
    }

    #[test]
    fn an_open_terminal_keeps_the_daemon_from_a_restart() {
        let health = |fields: &str| {
            parse_health(&format!(
                "HTTP/1.1 200 OK\r\n\r\n{{\"version\":\"2.3.0\",\"active_turns\":0{fields}}}"
            ))
            .expect("a health report")
        };
        assert!(!health(",\"restart_idle\":true,\"open_terminals\":1").is_idle());
        assert!(health(",\"restart_idle\":true,\"open_terminals\":0").is_idle());
        assert!(!health(",\"restart_idle\":true,\"running_installs\":1").is_idle());
        assert!(!health(",\"restart_idle\":false").is_idle());
        assert!(!health("").is_idle());
    }
}
