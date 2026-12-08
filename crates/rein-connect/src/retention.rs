//! The retention sweep (ADR-070).
//!
//! Expired sign-in state has no use once it has expired, yet nothing removed
//! it: login flows, device grants (each holding a sealed refresh token), dead
//! pairing codes and refresh sessions (with the IP address and user agent of
//! their last renewal) stayed in Postgres for good. A background task now
//! deletes them on an interval, together with account-limit snapshots older
//! than their 24-hour window. Audit and usage rows stay while the account
//! exists unless the operator sets a retention window for them.

use std::time::Duration;

use chrono::{DateTime, Utc};

use crate::config::Config;
use crate::error::Result;
use crate::store::{Store, SweepCounts};

/// How long expired rows are kept before the sweep deletes them. A day leaves
/// room to read a failed sign-in's rows while debugging it.
pub const EXPIRED_GRACE: chrono::Duration = chrono::Duration::days(1);

/// The cut-off times one sweep deletes before.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cutoffs {
    pub expired_before: DateTime<Utc>,
    pub limits_before: DateTime<Utc>,
    pub audit_before: Option<DateTime<Utc>>,
    pub usage_before: Option<DateTime<Utc>>,
}

impl Cutoffs {
    /// The cut-offs for a sweep at `now` under `config`. A retention of zero
    /// days keeps those rows while the account exists.
    pub fn at(now: DateTime<Utc>, config: &Config) -> Self {
        let window =
            |days: u64| (days > 0).then(|| now - chrono::Duration::days(days.min(36_500) as i64));
        Self {
            expired_before: now - EXPIRED_GRACE,
            limits_before: now - crate::account_limits::retention(),
            audit_before: window(config.audit_retention_days),
            usage_before: window(config.usage_retention_days),
        }
    }
}

/// Runs one sweep now.
pub async fn sweep(store: &Store, config: &Config, now: DateTime<Utc>) -> Result<SweepCounts> {
    let cut = Cutoffs::at(now, config);
    // A device nobody approved in time is removed (ADR-117). It was never
    // linked to a computer, so no daemon has anything to drop.
    let lapsed = store.remove_lapsed_approvals().await?;
    if !lapsed.is_empty() {
        tracing::info!(
            count = lapsed.len(),
            "removed devices nobody approved in time"
        );
    }
    store
        .sweep_expired(
            cut.expired_before,
            cut.limits_before,
            cut.audit_before,
            cut.usage_before,
        )
        .await
}

/// Starts the sweep on [`Config::retention_sweep_secs`], first a minute after
/// start-up. Zero turns it off. A failed sweep is logged and retried on the
/// next tick; it never stops the relay.
pub fn spawn(store: Store, config: std::sync::Arc<Config>) -> Option<tokio::task::JoinHandle<()>> {
    if config.retention_sweep_secs == 0 {
        tracing::info!("retention sweep is off");
        return None;
    }
    let every = Duration::from_secs(config.retention_sweep_secs);
    Some(tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(60).min(every)).await;
        let mut ticker = tokio::time::interval(every);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            ticker.tick().await;
            match sweep(&store, &config, Utc::now()).await {
                Ok(counts) if counts.total() > 0 => {
                    tracing::info!(?counts, "retention sweep deleted expired rows")
                }
                Ok(_) => tracing::debug!("retention sweep found nothing to delete"),
                Err(error) => tracing::warn!(%error, "retention sweep failed"),
            }
        }
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(audit: u64, usage: u64) -> Config {
        Config {
            audit_retention_days: audit,
            usage_retention_days: usage,
            ..Config::default()
        }
    }

    #[test]
    fn expired_rows_get_a_day_of_grace() {
        let now = Utc::now();
        let cut = Cutoffs::at(now, &config(0, 0));
        assert_eq!(cut.expired_before, now - chrono::Duration::days(1));
        assert_eq!(cut.limits_before, now - chrono::Duration::hours(24));
    }

    #[test]
    fn audit_and_usage_are_kept_unless_a_window_is_set() {
        let now = Utc::now();
        let kept = Cutoffs::at(now, &config(0, 0));
        assert_eq!(kept.audit_before, None);
        assert_eq!(kept.usage_before, None);

        let windowed = Cutoffs::at(now, &config(90, 400));
        assert_eq!(
            windowed.audit_before,
            Some(now - chrono::Duration::days(90))
        );
        assert_eq!(
            windowed.usage_before,
            Some(now - chrono::Duration::days(400))
        );
    }

    #[test]
    fn the_sweep_runs_hourly_by_default() {
        assert_eq!(Config::default().retention_sweep_secs, 3600);
    }
}
