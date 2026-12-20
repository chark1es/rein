//! Shared account limits (ADR-065): each machine's latest snapshot.
//!
//! A daemon `PUT`s its own sources after every background read; any device of
//! the same user `GET`s every machine's latest one. This module holds the
//! checks connect applies to a snapshot before it is stored, kept apart from
//! the routes so they are tested without a database.

use chrono::{DateTime, Duration, Utc};
use rein_protocol::{AccountLimitsMachineSnapshot, AccountLimitsReport};

use crate::error::AppError;

// The caps are shared with the daemon, which trims its own snapshot to them
// before pushing it, so a valid machine is never refused whole.
pub use rein_protocol::{
    ACCOUNT_LIMITS_MAX_ACCOUNTS as MAX_ACCOUNTS, ACCOUNT_LIMITS_MAX_ALIASES as MAX_ALIASES,
    ACCOUNT_LIMITS_MAX_SNAPSHOT_BYTES as MAX_SNAPSHOT_BYTES,
    ACCOUNT_LIMITS_MAX_SOURCES as MAX_SOURCES, ACCOUNT_LIMITS_MAX_TEXT as MAX_TEXT,
    ACCOUNT_LIMITS_MAX_WINDOWS as MAX_WINDOWS,
};

/// Snapshots older than this are not returned.
pub fn retention() -> Duration {
    Duration::hours(24)
}

/// Snapshots older than this are marked stale.
pub fn staleness() -> Duration {
    Duration::minutes(15)
}

/// Parses, checks and normalises one machine's snapshot, returning the JSON
/// to store.
///
/// Only a machine's own read is kept: anything a daemon merged in from
/// other machines (`machine`, `machines`, `also_in`, `read_on`,
/// `remote_state`, a source's `stale`) is cleared, so a snapshot can never
/// re-publish another machine's data. An account's own `stale` stays: in a
/// snapshot it marks that machine's last good read standing in for a failed
/// one, shared as an error row with its bars in `last_good_windows`. Unknown
/// fields are dropped by the re-encoding.
pub fn normalize_snapshot(body: &[u8]) -> Result<String, AppError> {
    if body.len() > MAX_SNAPSHOT_BYTES {
        return Err(AppError::bad_request(
            "account_limits_too_large",
            format!("an account-limits snapshot may be at most {MAX_SNAPSHOT_BYTES} bytes"),
        ));
    }
    let invalid = || {
        AppError::bad_request(
            "account_limits_invalid",
            "the body is not an account-limits report",
        )
    };
    let mut value: serde_json::Value = serde_json::from_slice(body).map_err(|_| invalid())?;
    // Cleared below anyway, so a newer daemon's value there refuses nothing.
    if let Some(object) = value.as_object_mut() {
        object.remove("remote_state");
    }
    // A daemon newer than this connect may report a harness, state or window
    // kind it does not know: store the rest rather than refuse the push.
    let (mut report, skips) =
        AccountLimitsReport::from_value_lenient(value).map_err(|_| invalid())?;
    note_skips("push", &skips);
    if report.sources.len() > MAX_SOURCES {
        return Err(too_many("sources", MAX_SOURCES));
    }
    report.remote_state = None;
    report.share_failed = false;
    for source in &mut report.sources {
        if source.accounts.len() > MAX_ACCOUNTS {
            return Err(too_many("accounts in a source", MAX_ACCOUNTS));
        }
        source.machine = None;
        source.stale = false;
        check_text(&source.id)?;
        check_text(&source.label)?;
        check_optional(source.detail.as_deref())?;
        check_optional(source.hub.as_deref())?;
        for account in &mut source.accounts {
            if account.windows.len() > MAX_WINDOWS || account.last_good_windows.len() > MAX_WINDOWS
            {
                return Err(too_many("windows in an account", MAX_WINDOWS));
            }
            if account.aliases.len() > MAX_ALIASES {
                return Err(too_many("aliases in an account", MAX_ALIASES));
            }
            account.machines.clear();
            account.also_in.clear();
            account.read_on = None;
            check_text(&account.id)?;
            for alias in &account.aliases {
                check_text(alias)?;
            }
            check_text(&account.provider)?;
            for text in [
                account.label.as_deref(),
                account.plan.as_deref(),
                account.detail.as_deref(),
                account.identity.as_deref(),
            ] {
                check_optional(text)?;
            }
            for window in account.windows.iter().chain(&account.last_good_windows) {
                check_text(&window.id)?;
                check_optional(window.label.as_deref())?;
                check_optional(window.unit.as_deref())?;
            }
        }
    }
    serde_json::to_string(&report).map_err(|_| AppError::internal("encode account limits"))
}

/// One stored row as the `GET` returns it, or `None` when the stored JSON
/// no longer reads.
pub fn snapshot_view(
    machine_id: String,
    machine_name: String,
    received_at: DateTime<Utc>,
    report: &str,
    now: DateTime<Utc>,
) -> Option<AccountLimitsMachineSnapshot> {
    let value = serde_json::from_str(report).ok()?;
    let (report, skips) = AccountLimitsReport::from_value_lenient(value).ok()?;
    note_skips("stored snapshot", &skips);
    Some(AccountLimitsMachineSnapshot {
        machine_id,
        machine_name,
        received_at,
        stale: now - received_at > staleness(),
        report,
    })
}

/// Logs how much of a snapshot this connect could not read and left out,
/// where it is left out, as counts only (never a machine name or any other
/// value from the report), and only when the counts change, so a daemon
/// pushing every few minutes does not repeat the line.
fn note_skips(what: &'static str, skips: &rein_protocol::LenientSkips) {
    static LAST: std::sync::Mutex<Vec<(&'static str, usize, usize)>> =
        std::sync::Mutex::new(Vec::new());
    let mut last = LAST
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let previous = last
        .iter()
        .find(|(name, _, _)| *name == what)
        .map_or((0, 0), |(_, machines, items)| (*machines, *items));
    if previous == (skips.machines, skips.items) {
        return;
    }
    last.retain(|(name, _, _)| *name != what);
    last.push((what, skips.machines, skips.items));
    drop(last);
    if !skips.is_empty() {
        tracing::warn!(
            what,
            machines = skips.machines,
            items = skips.items,
            "left out account-limit items this rein-connect cannot read (a daemon is newer)"
        );
    }
}

fn too_many(what: &str, limit: usize) -> AppError {
    AppError::bad_request(
        "account_limits_too_large",
        format!("an account-limits snapshot may list at most {limit} {what}"),
    )
}

fn check_text(text: &str) -> Result<(), AppError> {
    if text.chars().count() > MAX_TEXT {
        return Err(AppError::bad_request(
            "account_limits_invalid",
            format!("a field in the snapshot is longer than {MAX_TEXT} characters"),
        ));
    }
    Ok(())
}

fn check_optional(text: Option<&str>) -> Result<(), AppError> {
    text.map_or(Ok(()), check_text)
}

#[cfg(test)]
mod tests {
    use rein_protocol::{
        AccountLimit, AccountLimitMachine, AccountLimitSighting, AccountLimitSource,
        AccountLimitsRemoteState,
    };

    use super::*;

    fn report() -> AccountLimitsReport {
        AccountLimitsReport {
            sources: vec![AccountLimitSource {
                id: "local".into(),
                machine: Some(AccountLimitMachine::default()),
                stale: true,
                accounts: vec![AccountLimit {
                    id: "codex".into(),
                    provider: "codex".into(),
                    identity: Some("openai:email:abc".into()),
                    machines: vec![AccountLimitMachine::default()],
                    also_in: vec![AccountLimitSighting::default()],
                    ..AccountLimit::default()
                }],
                ..AccountLimitSource::default()
            }],
            remote_state: Some(AccountLimitsRemoteState::Ok),
            ..AccountLimitsReport::default()
        }
    }

    /// A daemon newer than this connect reports a window kind, an account
    /// state and a remote state connect does not know: the push is stored
    /// without what it cannot read, not refused (it used to answer "the body
    /// is not an account-limits report"). A window of an unknown kind is
    /// kept as `other`, under its label.
    #[test]
    fn a_newer_daemons_snapshot_is_stored_without_what_connect_cannot_read() {
        let body = serde_json::to_vec(&serde_json::json!({
            "remote_state": "something_new",
            "sources": [{"id": "local", "accounts": [
                {"id": "codex", "windows": [
                    {"id": "five_hour", "kind": "session", "used_percent": 10.0},
                    {"id": "fortnight", "kind": "fortnight", "label": "Fortnight"}
                ]},
                {"id": "claude_code", "state": "paused"}
            ]}]
        }))
        .unwrap();
        let stored = normalize_snapshot(&body).expect("stored");
        let stored: AccountLimitsReport = serde_json::from_str(&stored).expect("decode");
        assert_eq!(stored.remote_state, None);
        let source = &stored.sources[0];
        assert_eq!(source.accounts.len(), 1);
        assert!(source.partial, "an account was left out");
        let windows = &source.accounts[0].windows;
        assert_eq!(windows.len(), 2);
        assert_eq!(windows[1].kind, rein_protocol::LimitWindowKind::Other);
        assert_eq!(windows[1].label.as_deref(), Some("Fortnight"));
    }

    /// A machine's last good read standing in for a failed one keeps its own
    /// staleness and its bars through connect, round trip.
    #[test]
    fn a_shared_stand_in_keeps_its_staleness_and_bars() {
        let mut stand_in = report();
        let account = &mut stand_in.sources[0].accounts[0];
        account.state = rein_protocol::AccountLimitState::Error;
        account.stale = true;
        account.detail = Some("the CLI did not report its limits".into());
        account.last_good_windows = vec![rein_protocol::LimitWindow {
            id: "five_hour".into(),
            used_percent: Some(40.0),
            ..rein_protocol::LimitWindow::default()
        }];
        let stored = normalize_snapshot(&serde_json::to_vec(&stand_in).unwrap()).expect("valid");
        let view = snapshot_view("m".into(), "orion".into(), Utc::now(), &stored, Utc::now())
            .expect("view");
        let account = &view.report.sources[0].accounts[0];
        assert!(account.stale, "the account's own staleness is kept");
        assert_eq!(account.state, rein_protocol::AccountLimitState::Error);
        assert_eq!(account.last_good_windows[0].used_percent, Some(40.0));
        assert!(
            !view.report.sources[0].stale,
            "a source's staleness is connect's"
        );

        let mut too_many = stand_in;
        too_many.sources[0].accounts[0].last_good_windows =
            vec![rein_protocol::LimitWindow::default(); MAX_WINDOWS + 1];
        assert_eq!(
            normalize_snapshot(&serde_json::to_vec(&too_many).unwrap())
                .map(|_| String::new())
                .unwrap_or_else(|error| error.body().code),
            "account_limits_too_large"
        );
    }

    #[test]
    fn a_snapshot_keeps_only_the_machines_own_read() {
        let body = serde_json::to_vec(&report()).expect("encode");
        let stored = normalize_snapshot(&body).expect("valid");
        let stored: AccountLimitsReport = serde_json::from_str(&stored).expect("decode");
        assert_eq!(stored.remote_state, None);
        let source = &stored.sources[0];
        assert_eq!(source.machine, None);
        assert!(!source.stale);
        let account = &source.accounts[0];
        assert!(account.machines.is_empty() && account.also_in.is_empty());
        assert_eq!(account.identity.as_deref(), Some("openai:email:abc"));
        assert!(!source.partial);
    }

    #[test]
    fn a_snapshot_cut_by_its_daemon_stays_marked_partial() {
        let mut cut = report();
        cut.sources[0].partial = true;
        let body = serde_json::to_vec(&cut).expect("encode");
        let stored = normalize_snapshot(&body).expect("valid");
        let stored: AccountLimitsReport = serde_json::from_str(&stored).expect("decode");
        assert!(stored.sources[0].partial);
        let view = snapshot_view(
            "m".into(),
            "orion".into(),
            Utc::now(),
            &serde_json::to_string(&stored).expect("encode"),
            Utc::now(),
        )
        .expect("view");
        assert!(view.report.sources[0].partial);
    }

    #[test]
    fn a_bad_or_oversized_snapshot_is_refused() {
        let code = |body: &[u8]| {
            normalize_snapshot(body)
                .map(|_| String::new())
                .unwrap_or_else(|error| error.body().code)
        };
        assert_eq!(code(b"not json"), "account_limits_invalid");
        assert_eq!(code(br#"{"sources": 5}"#), "account_limits_invalid");
        assert_eq!(
            code(&vec![b' '; MAX_SNAPSHOT_BYTES + 1]),
            "account_limits_too_large"
        );

        let mut many = report();
        many.sources = vec![AccountLimitSource::default(); MAX_SOURCES + 1];
        assert_eq!(
            code(&serde_json::to_vec(&many).expect("encode")),
            "account_limits_too_large"
        );
        let mut long = report();
        long.sources[0].accounts[0].label = Some("x".repeat(MAX_TEXT + 1));
        assert_eq!(
            code(&serde_json::to_vec(&long).expect("encode")),
            "account_limits_invalid"
        );
        // An older daemon's minimal report is fine.
        assert_eq!(code(br#"{"sources":[]}"#), "");

        // Exactly at the caps a daemon trims to: stored.
        let mut at_cap = report();
        at_cap.sources[0].accounts = vec![at_cap.sources[0].accounts[0].clone(); MAX_ACCOUNTS];
        at_cap.sources[0].accounts[0].aliases = vec!["a".into(); MAX_ALIASES];
        at_cap.sources[0].accounts[0].label = Some("x".repeat(MAX_TEXT));
        assert_eq!(code(&serde_json::to_vec(&at_cap).expect("encode")), "");
        at_cap.sources[0].accounts.push(AccountLimit::default());
        assert_eq!(
            code(&serde_json::to_vec(&at_cap).expect("encode")),
            "account_limits_too_large"
        );
    }

    #[test]
    fn a_snapshot_older_than_fifteen_minutes_is_stale() {
        let now = Utc::now();
        let stored = serde_json::to_string(&report()).expect("encode");
        let fresh = snapshot_view("m".into(), "orion".into(), now, &stored, now).expect("view");
        assert!(!fresh.stale);
        let old = snapshot_view(
            "m".into(),
            "orion".into(),
            now - Duration::minutes(16),
            &stored,
            now,
        )
        .expect("view");
        assert!(old.stale);
        assert!(snapshot_view("m".into(), "orion".into(), now, "{", now).is_none());
    }
}
