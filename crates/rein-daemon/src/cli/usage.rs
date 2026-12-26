//! `reind usage limits|totals`.
//!
//! Account labels are usually email addresses, so they are shortened unless
//! the person asks to see them.

use std::path::PathBuf;

use anyhow::{Result, bail};
use chrono::{DateTime, Duration, Local, NaiveDate, NaiveTime, TimeZone as _, Utc};
use clap::{Subcommand, ValueEnum};
use rein_protocol::{
    AccountLimit, AccountLimitSourceState, AccountLimitState, AccountLimitsReport, ClientRequest,
    LimitWindow, ResponseBody, UsageGroupBy, UsageRange, UsageReport, UsageScope, UsageTotals,
};
use serde_json::Value;

use super::client::{Client, unexpected};
use super::output::{self, count};
use crate::config::Config;

/// Usage subcommands.
#[derive(Clone, Debug, Subcommand)]
pub enum UsageCommand {
    /// Show how much is left on each account.
    Limits {
        /// Ask the providers again instead of showing the last answer.
        #[arg(long)]
        refresh: bool,
        /// Show whole account names and email addresses.
        #[arg(long)]
        show_accounts: bool,
    },
    /// Show token totals and estimated cost on this computer.
    Totals {
        /// From this time: 24h, 7d, 2w, 2026-12-01 or a full RFC 3339 time
        /// (default: everything).
        #[arg(long, value_name = "WHEN", value_parser = parse_when)]
        since: Option<DateTime<Utc>>,
        /// Up to this time, written the same way.
        #[arg(long, value_name = "WHEN", value_parser = parse_when)]
        until: Option<DateTime<Utc>>,
        /// Break the totals down.
        #[arg(long, value_enum)]
        by: Option<By>,
        /// Only this thread and its subagents.
        #[arg(long, value_name = "THREAD", conflicts_with = "project")]
        thread: Option<String>,
        /// Only turns that ran in exactly this folder.
        #[arg(long, value_name = "PATH")]
        project: Option<PathBuf>,
    },
}

/// How `totals` is broken down.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum By {
    /// One row per provider.
    Provider,
    /// One row per model.
    Model,
    /// One row per folder.
    Project,
    /// One row per thread.
    Thread,
}

/// A point in time: a length of time ago, a local day or a full time.
fn parse_when(value: &str) -> Result<DateTime<Utc>, String> {
    let wrong =
        || format!("`{value}` is not a time; use 24h, 7d, 2w, 2026-12-01 or 2026-12-01T09:00:00Z");
    let value = value.trim();
    if let Ok(at) = DateTime::parse_from_rfc3339(value) {
        return Ok(at.with_timezone(&Utc));
    }
    if let Ok(day) = value.parse::<NaiveDate>() {
        return Local
            .from_local_datetime(&day.and_time(NaiveTime::MIN))
            .earliest()
            .map(|at| at.with_timezone(&Utc))
            .ok_or_else(wrong);
    }
    let unit = value.chars().last().ok_or_else(wrong)?;
    let amount: i64 = value[..value.len() - unit.len_utf8()]
        .parse()
        .ok()
        .filter(|amount| *amount >= 0)
        .ok_or_else(wrong)?;
    let ago = match unit {
        'h' => Duration::try_hours(amount),
        'd' => Duration::try_days(amount),
        'w' => Duration::try_weeks(amount),
        _ => None,
    };
    ago.and_then(|ago| Utc::now().checked_sub_signed(ago))
        .ok_or_else(wrong)
}

/// Micro-dollars as dollars.
pub(super) fn money(micros: u64) -> String {
    match micros {
        0 => "$0.00".into(),
        1..=9_999 => "under $0.01".into(),
        _ => {
            let cents = (micros + 5_000) / 10_000;
            format!("${}.{:02}", count(cents / 100), cents % 100)
        }
    }
}

fn totals_line(totals: &UsageTotals) -> String {
    format!(
        "{} turns · {} in · {} out · {} cache read · {} cache write · {}",
        count(totals.turns),
        count(totals.input_tokens),
        count(totals.output_tokens),
        count(totals.cached_input_tokens),
        count(totals.cached_creation_tokens),
        money(totals.cost_micros)
    )
}

fn totals_text(report: &UsageReport) -> String {
    let mut out = vec![format!("Total  {}", totals_line(&report.totals))];
    let mut groups: Vec<_> = report.groups.iter().collect();
    groups.sort_by_key(|group| std::cmp::Reverse((group.totals.cost_micros, group.totals.turns)));
    for group in groups {
        out.push(format!(
            "\n{}\n    {}",
            output::line(&group.key, 300),
            totals_line(&group.totals)
        ));
    }
    out.push("\nCosts are estimates; a subscription is not billed by them.".into());
    out.join("\n")
}

fn window(window: &LimitWindow) -> String {
    let name = match &window.label {
        Some(label) => output::line(label, 80),
        None => output::word(&window.kind),
    };
    let mut text = format!("    {name}");
    if let Some(used) = window.used_percent {
        text.push_str(&format!(" · {used:.0}% used"));
    } else if let Some(used) = window.used {
        text.push_str(&format!(" · {used:.2}"));
        if let Some(limit) = window.limit {
            text.push_str(&format!(" of {limit:.2}"));
        }
        if let Some(unit) = &window.unit {
            text.push_str(&format!(" {}", output::line(unit, 20)));
        }
        text.push_str(" used");
    }
    if let Some(at) = window.resets_at {
        text.push_str(&format!(" · resets {}", output::when(at)));
    }
    text
}

fn account(limit: &AccountLimit) -> String {
    let mut head = output::line(&limit.provider, 80);
    if let Some(label) = &limit.label {
        head.push_str(&format!(" · {}", output::line(label, 120)));
    }
    if let Some(plan) = &limit.plan {
        head.push_str(&format!(" · {}", output::line(plan, 60)));
    }
    if limit.state != AccountLimitState::Ok {
        head.push_str(&format!(" · {}", output::word(&limit.state)));
    }
    if limit.stale {
        head.push_str(&format!(" · last read {}", output::when(limit.checked_at)));
    }
    let mut out = vec![head];
    if let Some(detail) = &limit.detail {
        out.push(format!("    {}", output::line(detail, 300)));
    }
    if let Some(at) = limit.cooling_until {
        out.push(format!("    paused until {}", output::when(at)));
    }
    out.extend(limit.windows.iter().map(window));
    out.join("\n")
}

fn limits_text(report: &AccountLimitsReport) -> String {
    let mut out = Vec::new();
    for source in &report.sources {
        if source.state != AccountLimitSourceState::Ok {
            let mut line = format!(
                "{} · {}",
                output::line(&source.label, 120),
                output::word(&source.state)
            );
            if let Some(detail) = &source.detail {
                line.push_str(&format!("\n    {}", output::line(detail, 300)));
            }
            out.push(line);
        }
        out.extend(source.accounts.iter().map(account));
    }
    if out.is_empty() {
        "No accounts found.".into()
    } else {
        out.join("\n\n")
    }
}

/// Shortens every email address in a report.
fn mask(value: &mut Value) {
    match value {
        Value::String(text) => *text = output::mask_emails(text),
        Value::Array(items) => items.iter_mut().for_each(mask),
        Value::Object(map) => map.values_mut().for_each(mask),
        _ => {}
    }
}

/// Runs one usage subcommand and returns what to print.
pub(super) async fn run(config: &Config, command: UsageCommand, json: bool) -> Result<String> {
    match command {
        UsageCommand::Limits {
            refresh,
            show_accounts,
        } => {
            let mut client = Client::connect(config).await?;
            if !client.account_limits {
                bail!("the running reind is too old for this command. Update rein and try again.");
            }
            let answer = client
                .request(ClientRequest::GetAccountLimits { refresh })
                .await?;
            client.close().await;
            let ResponseBody::AccountLimits { report } = answer else {
                return Err(unexpected());
            };
            let report = if show_accounts {
                report
            } else {
                let mut value = serde_json::to_value(&report)?;
                mask(&mut value);
                serde_json::from_value(value)?
            };
            if json {
                output::json(&report)
            } else {
                Ok(limits_text(&report))
            }
        }
        UsageCommand::Totals {
            since,
            until,
            by,
            thread,
            project,
        } => {
            let (scope, scope_id) = match (thread, project) {
                (Some(thread), _) => (UsageScope::Thread, Some(thread)),
                // A folder that is gone still has its usage, by its old path.
                (None, Some(path)) => (
                    UsageScope::Workspace,
                    Some(
                        super::threads::folder(&path)
                            .unwrap_or_else(|_| path.to_string_lossy().into_owned()),
                    ),
                ),
                (None, None) => (UsageScope::Machine, None),
            };
            let mut client = Client::connect(config).await?;
            let answer = client
                .request(ClientRequest::GetUsage {
                    scope,
                    scope_id,
                    range: UsageRange { since, until },
                    group_by: match by {
                        None => UsageGroupBy::None,
                        Some(By::Provider) => UsageGroupBy::Harness,
                        Some(By::Model) => UsageGroupBy::Model,
                        Some(By::Project) => UsageGroupBy::Workspace,
                        Some(By::Thread) => UsageGroupBy::Thread,
                    },
                    bucket: None,
                    series_group_by: None,
                    include_children: scope == UsageScope::Thread,
                    merge_models: false,
                })
                .await?;
            client.close().await;
            let ResponseBody::UsageReport { mut report } = answer else {
                return Err(unexpected());
            };
            if by.is_none() {
                report.groups.clear();
            }
            if json {
                output::json(&report)
            } else {
                Ok(totals_text(&report))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_parse_as_an_age_a_day_or_a_time() {
        assert_eq!(
            parse_when("2026-12-01T09:00:00+02:00").unwrap(),
            "2026-12-01T07:00:00Z".parse::<DateTime<Utc>>().unwrap()
        );
        let day = parse_when("2026-12-01").unwrap().with_timezone(&Local);
        assert_eq!(day.format("%Y-%m-%d").to_string(), "2026-12-01");
        let before = Utc::now();
        let parsed = parse_when("7d").unwrap() + Duration::days(7);
        assert!((before..=Utc::now()).contains(&parsed));
        for bad in ["", "7", "d", "-7d", "7é", "99999999999999d", "yesterday"] {
            assert!(parse_when(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn costs_are_never_rounded_to_nothing() {
        assert_eq!(money(0), "$0.00");
        assert_eq!(money(4_000), "under $0.01");
        assert_eq!(money(1_239_999), "$1.24");
        assert_eq!(money(1_234_000_000), "$1,234.00");
    }

    #[test]
    fn a_masked_report_still_reads_and_names_no_one() {
        let report = AccountLimitsReport {
            sources: vec![rein_protocol::AccountLimitSource {
                accounts: vec![AccountLimit {
                    provider: "codex".into(),
                    label: Some("sam@example.com".into()),
                    detail: Some("sam@example.com is signed out".into()),
                    ..AccountLimit::default()
                }],
                ..rein_protocol::AccountLimitSource::default()
            }],
            ..AccountLimitsReport::default()
        };
        let mut value = serde_json::to_value(&report).unwrap();
        mask(&mut value);
        assert!(!value.to_string().contains("sam@"));
        let text = limits_text(&serde_json::from_value(value).unwrap());
        assert!(text.contains("codex · s…@example.com"), "{text}");
    }
}
