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
//!   and install finish and its last terminal closes. An older daemon has
//!   to stay quiet for ten minutes (ADR-304);
//! - otherwise the daemon belongs to another install (`reind` on `PATH`, a
//!   service): it stays, since something else manages it. A different version
//!   is logged.
//!
//! All of this is about a daemon of this user. One that is not (`ownership`)
//! never gets here: it is left alone and not used (ADR-261).
//!
//! Pure: the shell feeds it what it read.

use std::time::{Duration, Instant};

pub const TAKEOVER_IDLE_POLL: Duration = Duration::from_secs(15);
const LEGACY_QUIET: Duration = Duration::from_secs(10 * 60);

/// Older health reports cannot say what a session runs between turns.
/// Keep a separate observation window for each daemon, never across sleep
/// or an apparent restart. The caller clears it on busy or missing reports.
#[derive(Clone, Debug, Default)]
pub struct LegacyIdle(Option<QuietWindow>);

#[derive(Clone, Debug)]
struct QuietWindow {
    first: Instant,
    last: Instant,
    version: String,
    uptime_ms: u64,
}

impl LegacyIdle {
    pub fn observe(&mut self, now: Instant, poll: Duration, version: &str, uptime_ms: u64) -> bool {
        if let Some(w) = self.0.as_mut().filter(|w| {
            w.version == version
                && uptime_ms >= w.uptime_ms
                && now
                    .checked_duration_since(w.last)
                    .is_some_and(|gap| gap <= poll * 2)
        }) {
            w.last = now;
            w.uptime_ms = uptime_ms;
            return now.duration_since(w.first) >= LEGACY_QUIET;
        }
        self.0 = Some(QuietWindow {
            first: now,
            last: now,
            version: version.to_owned(),
            uptime_ms,
        });
        false
    }

    /// Recheck the daemon inside WSL after staging the upgrade.
    pub fn ready_for(&self, version: &str, uptime_ms: u64) -> bool {
        self.0.as_ref().is_some_and(|w| {
            w.version == version
                && uptime_ms >= w.uptime_ms
                && w.last.duration_since(w.first) >= LEGACY_QUIET
        })
    }
}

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
    /// Only an absent flag permits the older, timed fallback.
    pub restart_idle: Option<bool>,
    pub uptime_ms: u64,
}

impl Health {
    /// A session may still be working after its turn ended (ADR-228).
    pub fn is_idle(&self) -> bool {
        self.restart_idle == Some(true) && self.counts_idle()
    }

    fn counts_idle(&self) -> bool {
        self.active_turns == 0 && self.running_installs == 0 && self.open_terminals == 0
    }
}

/// What to do about the daemon that answers on the local port.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Takeover {
    /// Use it.
    Keep,
    /// Stop the leftover sidecars and start this app's own.
    Replace,
    /// Wait for confirmed idle or a quiet period on an older daemon.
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
/// counted as its first silent poll ([`Replacement::may_replace`]): a slow but live one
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

/// The polls for one leftover. An environment-only restart never uses
/// the fallback: it can wait until the next launch.
#[derive(Default)]
pub struct Replacement {
    silent_polls: u32,
    legacy: LegacyIdle,
}

impl Replacement {
    pub fn new(first: Option<&Health>, now: Instant) -> Self {
        let mut wait = Self::default();
        wait.may_replace(first, true, now);
        wait
    }

    pub fn may_replace(&mut self, health: Option<&Health>, port_held: bool, now: Instant) -> bool {
        if let Some(health) = health {
            self.silent_polls = 0;
            if health.restart_idle.is_none() && health.counts_idle() {
                return self.legacy.observe(
                    now,
                    TAKEOVER_IDLE_POLL,
                    health.version.as_deref().unwrap_or_default(),
                    health.uptime_ms,
                );
            }
            self.legacy = LegacyIdle::default();
            return health.is_idle();
        }
        self.legacy = LegacyIdle::default();
        self.silent_polls += 1;
        !port_held || self.silent_polls >= SILENT_POLLS_BEFORE_REPLACE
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
        restart_idle: if value["active_turns"].is_u64() {
            value.get("restart_idle").map(|v| v.as_bool() == Some(true))
        } else {
            Some(false)
        },
        uptime_ms: value["uptime_ms"].as_u64().unwrap_or(0),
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
            restart_idle: Some(active_turns == 0),
            uptime_ms: 0,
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
        let mut wait = Replacement::default();
        let now = Instant::now();
        assert!(!wait.may_replace(Some(&health("2.2.0", 1)), true, now));
        assert!(!wait.may_replace(None, true, now));
        assert!(wait.may_replace(Some(&health("2.2.0", 0)), true, now));
        assert!(wait.may_replace(None, false, now), "the daemon went away");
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
            assert!(!Replacement::default().may_replace(Some(&busy), true, Instant::now()));
        }
    }

    #[test]
    fn only_legacy_takeover_can_use_ten_quiet_minutes() {
        let old = parse_health("HTTP/1.1 200 OK\r\n\r\n{\"version\":\"2.2.0\",\"active_turns\":0}")
            .unwrap();
        assert!(matches!(
            decide(Some(&old), 1, "2.3.0"),
            Takeover::ReplaceWhenIdle { .. }
        ));
        let start = Instant::now();
        let mut wait = Replacement::new(Some(&old), start);
        let at = |tick| start + TAKEOVER_IDLE_POLL * tick;
        let mut report = old.clone();
        for tick in 1..=60 {
            report.open_terminals = u64::from(tick == 19);
            assert_eq!(wait.may_replace(Some(&report), true, at(tick)), tick == 60);
        }
        assert!(
            !old.is_idle(),
            "environment refresh still needs confirmation"
        );

        report.restart_idle = Some(false);
        let mut wait = Replacement::new(Some(&report), start);
        for tick in 1..=80 {
            assert!(!wait.may_replace(Some(&report), true, at(tick)));
        }
    }

    #[test]
    fn a_missed_report_or_restart_breaks_the_quiet_period() {
        let old = Health {
            restart_idle: None,
            uptime_ms: 1000,
            ..health("2.2.0", 0)
        };
        let start = Instant::now();
        let mut wait = Replacement::new(Some(&old), start);
        for tick in 1..=100 {
            let mut report = old.clone();
            if tick >= 65 {
                report.uptime_ms = 100;
            }
            let sample = (tick != 30).then_some(&report);
            assert!(!wait.may_replace(sample, true, start + TAKEOVER_IDLE_POLL * tick));
        }
        assert!(!wait.may_replace(Some(&old), true, start + LEGACY_QUIET * 4));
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
        let mut wait = Replacement::default();
        let now = Instant::now();
        for _ in 1..SILENT_POLLS_BEFORE_REPLACE {
            assert!(!wait.may_replace(None, true, now));
        }
        assert!(wait.may_replace(None, true, now));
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
                    restart_idle: Some(false),
                    uptime_ms: 0,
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
        assert_eq!(
            parse_health(response),
            Some(Health {
                restart_idle: None,
                uptime_ms: 5,
                ..health("2.3.0", 1)
            })
        );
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
                restart_idle: Some(false),
                uptime_ms: 0,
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
