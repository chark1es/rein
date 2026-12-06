//! Pure aggregation over ledger rows.
//!
//! Keeping the math out of SQL makes the dedupe rule, the TPS mean and the
//! active/idle split testable without a database. The store filters by range
//! and scope prefix; this module produces the exact report the wire carries.

use std::collections::BTreeMap;

use chrono::{DateTime, Duration, Timelike, Utc};
use rein_protocol::{
    UsageBucket, UsageBucketPoint, UsageGroup, UsageGroupBy, UsageRange, UsageReport, UsageScope,
    UsageSeries, UsageTotals,
};

use crate::ledger::UsageRow;

/// A usage query as the reporter sees it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReportQuery {
    /// What to aggregate over.
    pub scope: UsageScope,
    /// Thread id or workspace path for those scopes.
    pub scope_id: Option<String>,
    /// Roll subagent children up into a thread-scoped report.
    pub include_children: bool,
    /// Half-open time range.
    pub range: UsageRange,
    /// Breakdown.
    pub group_by: UsageGroupBy,
    /// Optional series.
    pub bucket: Option<UsageBucket>,
    /// Optional grouping for the stacked series.
    pub series_group_by: Option<UsageGroupBy>,
    /// Count each merged model in its merged row (model groups and series).
    /// Only the Usage page asks; the hub reads the merges from the ledger.
    pub merge_models: bool,
}

/// Merged models: each member model id to the name of its row.
pub type ModelMerges = BTreeMap<String, String>;

/// Rows that are allowed to contribute to totals.
///
/// Self-metered rows always count. A proxy row counts only when it was not
/// matched to a self-metered row with the same `(thread_id, run_id)` or
/// correlation id (or the same provider/model inside the dedupe window).
pub fn counted_rows(rows: &[UsageRow]) -> Vec<&UsageRow> {
    rows.iter()
        .filter(|row| match row.source {
            rein_protocol::UsageProvenance::SelfMetered => true,
            rein_protocol::UsageProvenance::ProxyReported => !row.deduped,
        })
        .collect()
}

/// Builds a report from already-range-filtered rows, every model by its own id.
pub fn build_report(rows: &[UsageRow], query: &ReportQuery) -> UsageReport {
    build_merged_report(rows, query, &ModelMerges::new())
}

/// Builds a report from already-range-filtered rows; when the query asks for
/// `merge_models`, a model in `merges` is counted in its merged row.
///
/// Merging happens on the rows, before any sum, so a merged row's means
/// (`tps`, `ttft_ms`) are over every member's turns, exactly as if the turns
/// had one model id. Totals never change.
pub fn build_merged_report(
    rows: &[UsageRow],
    query: &ReportQuery,
    merges: &ModelMerges,
) -> UsageReport {
    let empty = ModelMerges::new();
    let merges = if query.merge_models { merges } else { &empty };
    let rows: Vec<&UsageRow> = rows
        .iter()
        .filter(|row| in_scope(row, query))
        .filter(|row| in_range(row, &query.range))
        .collect();
    let counted: Vec<&UsageRow> = rows
        .iter()
        .copied()
        .filter(|row| match row.source {
            rein_protocol::UsageProvenance::SelfMetered => true,
            rein_protocol::UsageProvenance::ProxyReported => !row.deduped,
        })
        .collect();

    let report_totals = totals(&counted);
    let groups = match query.group_by {
        UsageGroupBy::None => Vec::new(),
        group_by => {
            let mut buckets: BTreeMap<String, Vec<&UsageRow>> = BTreeMap::new();
            for row in &counted {
                buckets
                    .entry(group_key(row, group_by, merges))
                    .or_default()
                    .push(row);
            }
            buckets
                .into_iter()
                .map(|(key, rows)| UsageGroup {
                    key,
                    totals: totals(&rows),
                })
                .collect()
        }
    };
    let buckets = query
        .bucket
        .map(|width| buckets(&counted, query, width))
        .unwrap_or_default();
    let series = match (query.bucket, query.series_group_by) {
        (Some(width), Some(group_by)) => build_series(&counted, query, width, group_by, merges),
        _ => Vec::new(),
    };

    UsageReport {
        scope: query.scope,
        scope_id: query.scope_id.clone(),
        range: query.range.clone(),
        group_by: query.group_by,
        bucket: query.bucket,
        series_group_by: query.series_group_by,
        totals: report_totals,
        buckets,
        series,
        groups,
        merged: merges.clone(),
    }
}

fn in_scope(row: &UsageRow, query: &ReportQuery) -> bool {
    match query.scope {
        UsageScope::Thread => match &query.scope_id {
            Some(thread) => {
                row.thread_id.as_deref() == Some(thread.as_str())
                    || (query.include_children
                        && row.parent_thread_id.as_deref() == Some(thread.as_str()))
            }
            None => true,
        },
        UsageScope::Workspace => match &query.scope_id {
            Some(workspace) => row.workspace.as_deref() == Some(workspace.as_str()),
            None => true,
        },
        UsageScope::Machine => match &query.scope_id {
            Some(machine) => row.machine.as_deref() == Some(machine.as_str()),
            None => true,
        },
        UsageScope::Global => true,
    }
}

fn in_range(row: &UsageRow, range: &UsageRange) -> bool {
    if let Some(since) = range.since
        && row.started_at < since
    {
        return false;
    }
    if let Some(until) = range.until
        && row.started_at >= until
    {
        return false;
    }
    true
}

fn group_key(row: &UsageRow, group_by: UsageGroupBy, merges: &ModelMerges) -> String {
    match group_by {
        UsageGroupBy::None => String::new(),
        UsageGroupBy::Thread => row.thread_id.clone().unwrap_or_else(|| "unscoped".into()),
        UsageGroupBy::Workspace => row.workspace.clone().unwrap_or_else(|| "unscoped".into()),
        UsageGroupBy::Machine => row.machine.clone().unwrap_or_else(|| "unscoped".into()),
        UsageGroupBy::Harness => row.harness.clone().unwrap_or_else(|| "unknown".into()),
        UsageGroupBy::Model => match &row.model {
            // Matched trimmed, as the merges are saved.
            Some(model) => merges
                .get(model.trim())
                .cloned()
                .unwrap_or_else(|| model.clone()),
            None => "unknown".into(),
        },
    }
}

fn totals(rows: &[&UsageRow]) -> UsageTotals {
    let mut totals = UsageTotals::default();
    let mut ttft_sum = 0u64;
    let mut ttft_count = 0u64;
    let mut tps_sum = 0.0f64;
    let mut tps_count = 0u64;
    let mut threads: BTreeMap<String, (DateTime<Utc>, DateTime<Utc>, u64)> = BTreeMap::new();

    for row in rows {
        totals.input_tokens = totals.input_tokens.saturating_add(row.tokens_in);
        totals.output_tokens = totals.output_tokens.saturating_add(row.tokens_out);
        totals.cached_input_tokens = totals
            .cached_input_tokens
            .saturating_add(row.tokens_cached_read);
        totals.cached_creation_tokens = totals
            .cached_creation_tokens
            .saturating_add(row.tokens_cached_creation);
        totals.cost_micros = totals.cost_micros.saturating_add(row.cost_micros);
        totals.wall_ms = totals.wall_ms.saturating_add(row.wall_ms);
        totals.generation_ms = totals.generation_ms.saturating_add(row.generation_ms);
        totals.turns = totals.turns.saturating_add(1);
        if let Some(ttft) = row.ttft_ms {
            ttft_sum = ttft_sum.saturating_add(ttft);
            ttft_count = ttft_count.saturating_add(1);
        }
        if let Some(tps) = row.tps {
            tps_sum += tps;
            tps_count += 1;
        }
        let key = row
            .thread_id
            .clone()
            .unwrap_or_else(|| format!("row:{}", row.row_id));
        threads
            .entry(key)
            .and_modify(|entry| {
                entry.0 = entry.0.min(row.started_at);
                entry.1 = entry.1.max(row.completed_at);
                entry.2 = entry.2.saturating_add(row.wall_ms);
            })
            .or_insert((row.started_at, row.completed_at, row.wall_ms));
    }

    totals.ttft_ms = ttft_sum.checked_div(ttft_count).unwrap_or(0);
    totals.tps = if tps_count == 0 {
        0.0
    } else {
        tps_sum / tps_count as f64
    };
    totals.active_ms = totals.wall_ms;
    for (start, end, active) in threads.values() {
        let runtime = (*end - *start).num_milliseconds().max(0) as u64;
        totals.runtime_ms = totals.runtime_ms.saturating_add(runtime);
        totals.idle_ms = totals
            .idle_ms
            .saturating_add(runtime.saturating_sub(*active));
    }
    totals
}

/// The aligned, floored time axis for a set of rows.
fn axis(
    rows: &[&UsageRow],
    query: &ReportQuery,
    width: UsageBucket,
) -> Option<(DateTime<Utc>, DateTime<Utc>)> {
    let (first, last) = rows
        .iter()
        .map(|row| (row.started_at, row.completed_at))
        .fold(
            None,
            |acc: Option<(DateTime<Utc>, DateTime<Utc>)>, (start, end)| {
                Some(match acc {
                    Some((first, last)) => (first.min(start), last.max(end)),
                    None => (start, end),
                })
            },
        )?;
    let first = floor(first, width).max(
        query
            .range
            .since
            .map(|value| floor(value, width))
            .unwrap_or_else(|| floor(first, width)),
    );
    let last = query
        .range
        .until
        .map(|value| floor(value, width))
        .unwrap_or_else(|| floor(last, width));
    Some((first, last))
}

fn buckets(rows: &[&UsageRow], query: &ReportQuery, width: UsageBucket) -> Vec<UsageBucketPoint> {
    let Some((first, last)) = axis(rows, query, width) else {
        return Vec::new();
    };
    points(rows, first, last, width)
}

fn points(
    rows: &[&UsageRow],
    first: DateTime<Utc>,
    last: DateTime<Utc>,
    width: UsageBucket,
) -> Vec<UsageBucketPoint> {
    let mut grouped: BTreeMap<DateTime<Utc>, Vec<&UsageRow>> = BTreeMap::new();
    for row in rows {
        grouped
            .entry(floor(row.started_at, width))
            .or_default()
            .push(row);
    }

    let mut points = Vec::new();
    let mut cursor = first;
    let mut guard = 0;
    while cursor <= last && guard < 1_000 {
        let next = advance(cursor, width);
        let totals = grouped
            .get(&cursor)
            .map(|rows| totals(rows))
            .unwrap_or_default();
        points.push(UsageBucketPoint {
            start: cursor,
            end: next,
            totals,
        });
        cursor = next;
        guard += 1;
    }
    points
}

/// Builds one stacked series per group over the report's shared time axis.
fn build_series(
    rows: &[&UsageRow],
    query: &ReportQuery,
    width: UsageBucket,
    group_by: UsageGroupBy,
    merges: &ModelMerges,
) -> Vec<UsageSeries> {
    let Some((first, last)) = axis(rows, query, width) else {
        return Vec::new();
    };
    let mut grouped: BTreeMap<String, Vec<&UsageRow>> = BTreeMap::new();
    for row in rows {
        let key = match group_by {
            UsageGroupBy::None => "total".to_owned(),
            other => group_key(row, other, merges),
        };
        grouped.entry(key).or_default().push(row);
    }
    grouped
        .into_iter()
        .map(|(key, rows)| UsageSeries {
            key,
            points: points(&rows, first, last, width),
        })
        .collect()
}

fn floor(value: DateTime<Utc>, width: UsageBucket) -> DateTime<Utc> {
    match width {
        UsageBucket::Hour => value
            .with_minute(0)
            .and_then(|value| value.with_second(0))
            .and_then(|value| value.with_nanosecond(0))
            .unwrap_or(value),
        UsageBucket::Day => value
            .date_naive()
            .and_hms_opt(0, 0, 0)
            .map(|value| value.and_utc())
            .unwrap_or(value),
    }
}

fn advance(value: DateTime<Utc>, width: UsageBucket) -> DateTime<Utc> {
    value
        + match width {
            UsageBucket::Hour => Duration::hours(1),
            UsageBucket::Day => Duration::days(1),
        }
}

#[cfg(test)]
mod tests {
    use chrono::TimeZone as _;
    use rein_protocol::{CostSource, UsageProvenance};

    use super::*;

    fn row(
        id: &str,
        thread: &str,
        start_ms: i64,
        wall_ms: u64,
        output: u64,
        source: UsageProvenance,
        deduped: bool,
    ) -> UsageRow {
        let start = Utc.with_ymd_and_hms(2026, 11, 13, 12, 0, 0).unwrap()
            + Duration::milliseconds(start_ms);
        UsageRow {
            row_id: id.into(),
            thread_id: Some(thread.into()),
            parent_thread_id: None,
            run_id: Some(format!("run_{id}")),
            workspace: Some("/repo".into()),
            machine: Some("host".into()),
            account: None,
            harness: Some("claude-code".into()),
            model: Some("model".into()),
            provider: Some("anthropic".into()),
            credential: None,
            source,
            correlation_id: None,
            tokens_in: 1,
            tokens_out: output,
            tokens_cached_read: 0,
            tokens_cached_creation: 0,
            cost_micros: 1,
            cost_source: CostSource::PriceTable,
            price_table: Some("test".into()),
            ttft_ms: Some(100),
            tps: Some(10.0),
            generation_ms: wall_ms,
            wall_ms,
            started_at: start,
            completed_at: start + Duration::milliseconds(wall_ms as i64),
            ts: start,
            raw: None,
            deduped,
            synced: false,
        }
    }

    fn query(scope: UsageScope, group_by: UsageGroupBy) -> ReportQuery {
        ReportQuery {
            scope,
            scope_id: None,
            include_children: false,
            range: UsageRange::default(),
            group_by,
            bucket: None,
            series_group_by: None,
            merge_models: false,
        }
    }

    #[test]
    fn proxy_rows_that_were_deduped_do_not_count() {
        let rows = vec![
            row("a", "t1", 0, 1_000, 2, UsageProvenance::SelfMetered, false),
            row("b", "t1", 0, 1_000, 2, UsageProvenance::ProxyReported, true),
        ];
        let report = build_report(&rows, &query(UsageScope::Global, UsageGroupBy::None));
        assert_eq!(report.totals.turns, 1);
        assert_eq!(report.totals.output_tokens, 2);
    }

    #[test]
    fn active_and_idle_span_turns_and_restarts() {
        // Two turns on one thread, ten seconds apart, one second each.
        let rows = vec![
            row("a", "t1", 0, 1_000, 1, UsageProvenance::SelfMetered, false),
            row(
                "b",
                "t1",
                10_000,
                1_000,
                1,
                UsageProvenance::SelfMetered,
                false,
            ),
        ];
        let report = build_report(&rows, &query(UsageScope::Thread, UsageGroupBy::None));
        assert_eq!(report.totals.runtime_ms, 11_000);
        assert_eq!(report.totals.active_ms, 2_000);
        assert_eq!(report.totals.idle_ms, 9_000);
    }

    #[test]
    fn thread_scope_rolls_children_up_only_when_asked() {
        let parent = row(
            "p",
            "t_parent",
            0,
            1_000,
            2,
            UsageProvenance::SelfMetered,
            false,
        );
        let mut child = row(
            "c",
            "t_child",
            0,
            1_000,
            7,
            UsageProvenance::SelfMetered,
            false,
        );
        child.parent_thread_id = Some("t_parent".into());
        let rows = vec![parent, child];

        let mut query = query(UsageScope::Thread, UsageGroupBy::None);
        query.scope_id = Some("t_parent".into());
        let own = build_report(&rows, &query);
        assert_eq!(own.totals.turns, 1);
        assert_eq!(own.totals.output_tokens, 2);

        query.include_children = true;
        let rolled = build_report(&rows, &query);
        assert_eq!(rolled.totals.turns, 2);
        assert_eq!(rolled.totals.output_tokens, 9);
    }

    #[test]
    fn groups_and_hour_buckets_are_sorted() {
        let rows = vec![
            row("a", "t1", 0, 1_000, 1, UsageProvenance::SelfMetered, false),
            row(
                "b",
                "t2",
                3_600_000,
                1_000,
                3,
                UsageProvenance::SelfMetered,
                false,
            ),
        ];
        let mut query = query(UsageScope::Global, UsageGroupBy::Thread);
        query.bucket = Some(UsageBucket::Hour);
        let report = build_report(&rows, &query);
        assert_eq!(report.groups.len(), 2);
        assert_eq!(report.groups[0].key, "t1");
        assert_eq!(report.buckets.len(), 2);
        assert_eq!(report.buckets[0].totals.output_tokens, 1);
        assert_eq!(report.buckets[1].totals.output_tokens, 3);
    }

    #[test]
    fn stacked_series_share_one_aligned_axis() {
        let mut first = row("a", "t1", 0, 1_000, 1, UsageProvenance::SelfMetered, false);
        first.harness = Some("claude-code".into());
        let mut second = row(
            "b",
            "t2",
            3_600_000,
            1_000,
            3,
            UsageProvenance::SelfMetered,
            false,
        );
        second.harness = Some("codex".into());
        let mut query = query(UsageScope::Global, UsageGroupBy::Harness);
        query.bucket = Some(UsageBucket::Hour);
        query.series_group_by = Some(UsageGroupBy::Harness);
        let report = build_report(&[first, second], &query);

        assert_eq!(report.series_group_by, Some(UsageGroupBy::Harness));
        assert_eq!(report.series.len(), 2);
        assert_eq!(report.series[0].key, "claude-code");
        assert_eq!(report.series[1].key, "codex");
        // Both keys carry every bucket, so the chart can stack them.
        assert_eq!(report.series[0].points.len(), report.buckets.len());
        assert_eq!(report.series[1].points.len(), report.buckets.len());
        assert_eq!(report.series[0].points[0].totals.output_tokens, 1);
        assert_eq!(report.series[0].points[1].totals.output_tokens, 0);
        assert_eq!(report.series[1].points[1].totals.output_tokens, 3);
    }

    #[test]
    fn tps_and_ttft_are_means_of_metered_rows() {
        let mut first = row("a", "t1", 0, 1_000, 10, UsageProvenance::SelfMetered, false);
        first.ttft_ms = Some(100);
        first.tps = Some(10.0);
        let mut second = row("b", "t1", 0, 1_000, 10, UsageProvenance::SelfMetered, false);
        second.ttft_ms = Some(300);
        second.tps = Some(30.0);
        let report = build_report(
            &[first, second],
            &query(UsageScope::Global, UsageGroupBy::None),
        );
        assert_eq!(report.totals.ttft_ms, 200);
        assert_eq!(report.totals.tps, 20.0);
    }

    /// Three rows for two ids that merge into one row, and one that does not.
    fn merge_rows() -> Vec<UsageRow> {
        let mut first = row("a", "t1", 0, 1_000, 10, UsageProvenance::SelfMetered, false);
        first.model = Some("claude-opus-5-5".into());
        first.ttft_ms = Some(100);
        first.tps = Some(10.0);
        let mut second = row("b", "t1", 0, 1_000, 20, UsageProvenance::SelfMetered, false);
        second.model = Some("cliproxy/claude-opus-5-5".into());
        second.ttft_ms = Some(400);
        second.tps = Some(40.0);
        let mut third = row("c", "t2", 0, 1_000, 30, UsageProvenance::SelfMetered, false);
        third.model = Some("cliproxy/claude-opus-5-5".into());
        third.ttft_ms = None;
        third.tps = Some(70.0);
        let mut other = row("d", "t2", 0, 1_000, 5, UsageProvenance::SelfMetered, false);
        other.model = Some("gpt-6".into());
        other.ttft_ms = Some(900);
        other.tps = Some(1.0);
        vec![first, second, third, other]
    }

    fn opus_merges() -> ModelMerges {
        ModelMerges::from([
            ("claude-opus-5-5".to_owned(), "Opus".to_owned()),
            ("cliproxy/claude-opus-5-5".to_owned(), "Opus".to_owned()),
        ])
    }

    #[test]
    fn a_merged_row_holds_exact_means_over_every_member_turn() {
        let rows = merge_rows();
        let mut query = query(UsageScope::Global, UsageGroupBy::Model);
        query.bucket = Some(UsageBucket::Hour);
        query.series_group_by = Some(UsageGroupBy::Model);
        query.merge_models = true;
        let report = build_merged_report(&rows, &query, &opus_merges());

        let keys: Vec<&str> = report
            .groups
            .iter()
            .map(|group| group.key.as_str())
            .collect();
        assert_eq!(keys, ["Opus", "gpt-6"]);
        let opus = &report.groups[0].totals;
        assert_eq!(opus.turns, 3);
        assert_eq!(opus.output_tokens, 60);
        // Means over the member turns, not a mean of the members' means
        // ((10 + 40 + 70) / 3 = 40, not (10 + 55) / 2 = 32.5), and the turn
        // without a first-token time stays out of that mean.
        assert_eq!(opus.tps, 40.0);
        assert_eq!(opus.ttft_ms, 250);
        let series: Vec<&str> = report
            .series
            .iter()
            .map(|series| series.key.as_str())
            .collect();
        assert_eq!(series, ["Opus", "gpt-6"], "series merge like the groups");
        assert_eq!(report.series[0].points[0].totals.tps, 40.0);
        assert_eq!(
            report.merged,
            opus_merges(),
            "the report says what it merged"
        );

        // Totals are the same merged or not.
        let mut plain = query.clone();
        plain.merge_models = false;
        let unmerged = build_merged_report(&rows, &plain, &opus_merges());
        assert_eq!(unmerged.totals, report.totals);
        assert_eq!(unmerged.groups.len(), 3);
        assert!(
            unmerged.merged.is_empty(),
            "a report that did not ask merges nothing"
        );
    }

    #[test]
    fn merging_only_touches_model_groups() {
        let rows = merge_rows();
        let mut query = query(UsageScope::Global, UsageGroupBy::Harness);
        query.merge_models = true;
        let report = build_merged_report(&rows, &query, &opus_merges());
        assert_eq!(report.groups.len(), 1);
        assert_eq!(report.groups[0].key, "claude-code");
        assert_eq!(report.groups[0].totals.turns, 4);
    }
}
