//! Pure per-turn metering arithmetic.
//!
//! The meter observes timestamps, not payloads. Tool time is subtracted from
//! generation time so a turn that spends forty seconds in a build does not
//! depress its tokens-per-second number.

use chrono::{DateTime, Utc};
use rein_protocol::{CostSource, TurnStatus, Usage};

use crate::price::PriceTable;

/// A live snapshot of a running turn.
#[derive(Clone, Debug, PartialEq)]
pub struct LiveSnapshot {
    /// Counters observed so far.
    pub usage: Usage,
    /// First-token latency once text arrived.
    pub ttft_ms: Option<u64>,
    /// Output tokens per generation second, excluding tool time.
    pub tps: Option<f64>,
    /// Wall-clock milliseconds since the turn started.
    pub elapsed_ms: u64,
    /// Time spent inside tool calls so far.
    pub tool_ms: u64,
    /// Output tokens in `usage` estimated from streamed text the harness has
    /// not reported yet.
    pub estimated_tokens: u64,
}

/// Bytes of streamed text per estimated output token. Four is the usual
/// figure for English; UTF-8 spends three bytes on a CJK character, which
/// is close to one token, so counting bytes keeps other languages near too.
const BYTES_PER_TOKEN: u64 = 4;

/// A finished turn as the ledger sees it.
#[derive(Clone, Debug, PartialEq)]
pub struct MeteredTurn {
    /// Turn start.
    pub started_at: DateTime<Utc>,
    /// Turn end.
    pub completed_at: DateTime<Utc>,
    /// How the turn ended.
    pub status: TurnStatus,
    /// Normalized counters.
    pub usage: Usage,
    /// Input tokens written to the provider's cache.
    pub cached_creation_tokens: u64,
    /// Time to first token, when text arrived.
    pub ttft_ms: Option<u64>,
    /// Output tokens per generation second.
    pub tps: Option<f64>,
    /// Full wall-clock time.
    pub wall_ms: u64,
    /// Generation time, excluding tool time.
    pub generation_ms: u64,
    /// Time spent inside tools.
    pub tool_ms: u64,
    /// Cost in millionths of a US dollar, the person's custom price included.
    pub cost_micros: u64,
    /// Where the cost came from.
    pub cost_source: CostSource,
    /// Price-table version when estimated.
    pub price_table: Option<String>,
    /// What the turn cost without the person's custom price: the harness's
    /// own figure, else the built-in table. The ledger keeps this one, so a
    /// custom price set or taken away later reprices the turn either way.
    pub baseline: crate::price::CostEstimate,
}

impl MeteredTurn {
    /// What this turn costs under `prices`: the person's custom price for
    /// `model` when there is one, else the baseline it was recorded with.
    pub fn cost_under(&self, prices: &PriceTable, model: &str) -> u64 {
        if prices.custom_price(model).is_none() {
            return self.baseline.cost_micros;
        }
        prices
            .estimate(
                model,
                self.usage.input_tokens,
                self.usage.output_tokens,
                self.usage.cached_input_tokens,
                self.cached_creation_tokens,
            )
            .cost_micros
    }
}

/// One turn's clock and counters.
#[derive(Clone, Debug)]
pub struct TurnMeter {
    started_at: DateTime<Utc>,
    first_token_at: Option<DateTime<Utc>>,
    tools_running: u32,
    tool_started_at: Option<DateTime<Utc>>,
    tool_ms: u64,
    usage: Usage,
    cached_creation_tokens: u64,
    reported_cost_micros: Option<u64>,
    /// Text streamed since the harness last reported output tokens.
    unreported_text_bytes: u64,
}

impl TurnMeter {
    /// Starts a meter at `at`.
    pub fn new(at: DateTime<Utc>) -> Self {
        Self {
            started_at: at,
            first_token_at: None,
            tools_running: 0,
            tool_started_at: None,
            tool_ms: 0,
            usage: Usage::default(),
            cached_creation_tokens: 0,
            reported_cost_micros: None,
            unreported_text_bytes: 0,
        }
    }

    /// Turn start.
    pub fn started_at(&self) -> DateTime<Utc> {
        self.started_at
    }

    /// Time to first token, once text arrived.
    pub fn ttft_ms(&self) -> Option<u64> {
        self.first_token_at
            .map(|first| millis_between(self.started_at, first))
    }

    /// Records the first streamed text token.
    ///
    /// Later calls are ignored: TTFT is the first token of the turn.
    pub fn first_token(&mut self, at: DateTime<Utc>) {
        if self.first_token_at.is_none() {
            self.first_token_at = Some(at);
        }
    }

    /// Marks a tool call as running.
    pub fn tool_started(&mut self, at: DateTime<Utc>) {
        if self.tools_running == 0 {
            self.tool_started_at = Some(at);
        }
        self.tools_running = self.tools_running.saturating_add(1);
    }

    /// Marks a tool call as finished.
    ///
    /// Overlapping tools are tracked by count, so two tools that run together
    /// contribute their union of time, not twice their duration.
    pub fn tool_finished(&mut self, at: DateTime<Utc>) {
        if self.tools_running == 0 {
            return;
        }
        self.tools_running -= 1;
        if self.tools_running == 0
            && let Some(started) = self.tool_started_at.take()
        {
            self.tool_ms = self.tool_ms.saturating_add(millis_between(started, at));
        }
    }

    /// Notes streamed text, which stands in for output tokens until the
    /// harness reports them (Claude Code counts a request only when it ends,
    /// Antigravity only when the turn does).
    pub fn note_text(&mut self, bytes: usize) {
        self.unreported_text_bytes = self
            .unreported_text_bytes
            .saturating_add(u64::try_from(bytes).unwrap_or(u64::MAX));
    }

    /// Merges counters reported by the harness.
    pub fn add_usage(&mut self, usage: &Usage) {
        self.usage.merge(usage);
        // Reported output covers the text streamed before it.
        if usage.output_tokens > 0 {
            self.unreported_text_bytes = 0;
        }
        if usage.cost_micros > 0 {
            self.reported_cost_micros = Some(
                self.reported_cost_micros
                    .unwrap_or(0)
                    .saturating_add(usage.cost_micros),
            );
        }
    }

    /// Records the cache-creation tokens the adapter parsed from its raw report.
    pub fn set_cached_creation_tokens(&mut self, tokens: u64) {
        self.cached_creation_tokens = tokens;
    }

    /// Replaces the harness-reported cost, when the adapter reports it later.
    pub fn set_reported_cost_micros(&mut self, cost_micros: u64) {
        if cost_micros > 0 {
            self.reported_cost_micros = Some(cost_micros);
        }
    }

    /// Replaces the counters with the turn's authoritative final usage.
    ///
    /// Adapters usually stream incremental `Usage` events and then repeat the
    /// turn total on `TurnCompleted`; replacing avoids counting the same tokens
    /// twice while still catching an adapter that reports only once.
    pub fn set_final_usage(&mut self, usage: &Usage) {
        self.usage = usage.clone();
        self.unreported_text_bytes = 0;
        if usage.cost_micros > 0 {
            self.reported_cost_micros = Some(usage.cost_micros);
        }
    }

    /// A live snapshot for `UsageTick`.
    ///
    /// The counters are the harness's own plus an estimate for text it has
    /// streamed but not counted yet. The cost is the harness's running figure
    /// when it reports one, else the counters priced at `prices` for `model`
    /// (a custom price always wins, as it does when the turn is recorded).
    pub fn live(&self, now: DateTime<Utc>, prices: &PriceTable, model: &str) -> LiveSnapshot {
        let elapsed_ms = millis_between(self.started_at, now);
        let tool_ms = self.tool_ms + self.open_tool_ms(now);
        let generation_ms = self
            .generation_ms(now)
            .min(elapsed_ms)
            .saturating_sub(tool_ms);
        let mut usage = self.usage.clone();
        let unreported = self.unreported_text_bytes.div_ceil(BYTES_PER_TOKEN);
        usage.output_tokens = usage.output_tokens.saturating_add(unreported);
        let reported_cost = self.reported_cost_micros.filter(|cost| *cost > 0);
        if prices.custom_price(model).is_some() || reported_cost.is_none() || unreported > 0 {
            let priced = prices
                .estimate(
                    model,
                    usage.input_tokens,
                    usage.output_tokens,
                    usage.cached_input_tokens,
                    self.cached_creation_tokens.max(usage.cache_write_tokens),
                )
                .cost_micros;
            // A harness figure that covers more than the table finds (a
            // model the table does not know) is kept.
            usage.cost_micros = match reported_cost {
                Some(cost) if prices.custom_price(model).is_none() => cost.max(priced),
                _ => priced,
            };
        }
        LiveSnapshot {
            ttft_ms: self
                .first_token_at
                .map(|first| millis_between(self.started_at, first)),
            tps: tps(usage.output_tokens, generation_ms),
            usage,
            elapsed_ms,
            tool_ms,
            estimated_tokens: unreported,
        }
    }

    /// Closes the meter and prices the turn.
    pub fn finish(
        &mut self,
        at: DateTime<Utc>,
        status: TurnStatus,
        prices: &PriceTable,
        model: &str,
    ) -> MeteredTurn {
        // A tool still running when the turn ended contributes through `at`.
        let tool_ms = self.tool_ms + self.open_tool_ms(at);
        let wall_ms = millis_between(self.started_at, at);
        let generation_ms = self.generation_ms(at).min(wall_ms).saturating_sub(tool_ms);
        // Cache writes are counted in input; a harness that reports them on
        // their own (Claude, ACP) says how many.
        let cache_write = self
            .cached_creation_tokens
            .max(self.usage.cache_write_tokens);
        let estimate_with = |prices: &PriceTable| {
            prices.estimate(
                model,
                self.usage.input_tokens,
                self.usage.output_tokens,
                self.usage.cached_input_tokens,
                cache_write,
            )
        };
        let baseline = match self.reported_cost_micros {
            Some(cost) if cost > 0 => crate::price::CostEstimate {
                cost_micros: cost,
                source: CostSource::HarnessReported,
                price_table: None,
            },
            _ => estimate_with(&prices.without_custom()),
        };
        // A price the person set for this model is what they want to see,
        // even over the harness's own figure (T3 Code works the same way).
        let estimate = if prices.custom_price(model).is_some() {
            estimate_with(prices)
        } else {
            baseline.clone()
        };
        MeteredTurn {
            started_at: self.started_at,
            completed_at: at,
            status,
            usage: self.usage.clone(),
            cached_creation_tokens: cache_write,
            ttft_ms: self
                .first_token_at
                .map(|first| millis_between(self.started_at, first)),
            tps: tps(self.usage.output_tokens, generation_ms),
            wall_ms,
            generation_ms,
            tool_ms,
            cost_micros: estimate.cost_micros,
            cost_source: estimate.source,
            price_table: estimate.price_table,
            baseline,
        }
    }

    fn generation_ms(&self, now: DateTime<Utc>) -> u64 {
        let start = self.first_token_at.unwrap_or(self.started_at);
        millis_between(start, now)
    }

    fn open_tool_ms(&self, now: DateTime<Utc>) -> u64 {
        self.tool_started_at
            .map(|started| millis_between(started, now))
            .unwrap_or(0)
    }
}

fn millis_between(start: DateTime<Utc>, end: DateTime<Utc>) -> u64 {
    (end - start).num_milliseconds().max(0) as u64
}

fn tps(output_tokens: u64, generation_ms: u64) -> Option<f64> {
    (generation_ms > 0 && output_tokens > 0)
        .then(|| output_tokens as f64 * 1000.0 / generation_ms as f64)
}

#[cfg(test)]
mod tests {
    use chrono::TimeZone as _;

    use super::*;

    fn at(ms: i64) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 11, 13, 12, 0, 0).unwrap() + chrono::Duration::milliseconds(ms)
    }

    #[test]
    fn ttft_is_the_first_token_and_tps_excludes_tool_time() {
        let mut meter = TurnMeter::new(at(0));
        meter.first_token(at(1_000));
        meter.add_usage(&Usage {
            input_tokens: 100,
            output_tokens: 200,
            ..Usage::default()
        });
        meter.tool_started(at(2_000));
        meter.tool_finished(at(7_000));
        let turn = meter.finish(
            at(11_000),
            TurnStatus::Completed,
            &PriceTable::builtin(),
            "x",
        );

        assert_eq!(turn.ttft_ms, Some(1_000));
        assert_eq!(turn.wall_ms, 11_000);
        assert_eq!(turn.tool_ms, 5_000);
        // Generation window is first token..end (10s) minus 5s of tools.
        assert_eq!(turn.generation_ms, 5_000);
        assert_eq!(turn.tps, Some(40.0));
    }

    #[test]
    fn overlapping_tools_count_their_union() {
        let mut meter = TurnMeter::new(at(0));
        meter.tool_started(at(1_000));
        meter.tool_started(at(2_000));
        meter.tool_finished(at(4_000));
        meter.tool_finished(at(6_000));
        let turn = meter.finish(
            at(10_000),
            TurnStatus::Completed,
            &PriceTable::builtin(),
            "x",
        );
        assert_eq!(turn.tool_ms, 5_000);
    }

    #[test]
    fn a_running_tool_at_completion_still_contributes() {
        let mut meter = TurnMeter::new(at(0));
        meter.tool_started(at(1_000));
        let turn = meter.finish(at(5_000), TurnStatus::Failed, &PriceTable::builtin(), "x");
        assert_eq!(turn.tool_ms, 4_000);
    }

    #[test]
    fn harness_cost_wins_over_the_price_table() {
        let mut meter = TurnMeter::new(at(0));
        meter.add_usage(&Usage {
            input_tokens: 1_000_000,
            output_tokens: 1_000_000,
            cost_micros: 42,
            ..Usage::default()
        });
        let turn = meter.finish(
            at(10),
            TurnStatus::Completed,
            &PriceTable::builtin(),
            "claude-opus",
        );
        assert_eq!(turn.cost_micros, 42);
        assert_eq!(turn.cost_source, CostSource::HarnessReported);
        assert_eq!(turn.price_table, None);
    }

    #[test]
    fn live_snapshot_is_bounded_by_now() {
        let mut meter = TurnMeter::new(at(0));
        meter.first_token(at(500));
        meter.add_usage(&Usage {
            output_tokens: 10,
            ..Usage::default()
        });
        meter.tool_started(at(1_000));
        let live = meter.live(at(2_000), &PriceTable::builtin(), "x");
        assert_eq!(live.ttft_ms, Some(500));
        assert_eq!(live.elapsed_ms, 2_000);
        assert_eq!(live.tool_ms, 1_000);
        assert_eq!(live.estimated_tokens, 0);
    }

    #[test]
    fn streamed_text_counts_until_the_harness_reports_it() {
        let prices = PriceTable::builtin();
        let mut meter = TurnMeter::new(at(0));
        meter.first_token(at(1_000));
        // 400 bytes of text before any counters: about 100 tokens.
        meter.note_text(400);
        let live = meter.live(at(3_000), &prices, "claude-sonnet-5-5");
        assert_eq!(live.usage.output_tokens, 100);
        assert_eq!(live.estimated_tokens, 100);
        assert_eq!(live.tps, Some(50.0));

        // The harness's count replaces the estimate for that text.
        meter.add_usage(&Usage {
            input_tokens: 1_000,
            output_tokens: 90,
            ..Usage::default()
        });
        let live = meter.live(at(3_000), &prices, "claude-sonnet-5-5");
        assert_eq!(live.usage.output_tokens, 90);

        // Text after the report is estimated on top of it.
        meter.note_text(40);
        let live = meter.live(at(3_000), &prices, "claude-sonnet-5-5");
        assert_eq!(live.usage.output_tokens, 100);
        assert_eq!(live.estimated_tokens, 10);

        meter.set_final_usage(&Usage {
            input_tokens: 1_000,
            output_tokens: 101,
            ..Usage::default()
        });
        let live = meter.live(at(3_000), &prices, "claude-sonnet-5-5");
        assert_eq!(live.usage.output_tokens, 101);
    }

    #[test]
    fn a_running_turn_is_priced_before_the_harness_reports_a_cost() {
        let prices = PriceTable::builtin();
        let mut meter = TurnMeter::new(at(0));
        meter.add_usage(&Usage {
            input_tokens: 1_000_000,
            output_tokens: 1_000,
            ..Usage::default()
        });
        let live = meter.live(at(1_000), &prices, "claude-sonnet-5-5");
        let table = prices.estimate("claude-sonnet-5-5", 1_000_000, 1_000, 0, 0);
        assert!(
            table.cost_micros > 0,
            "the built-in table prices this model"
        );
        assert_eq!(live.usage.cost_micros, table.cost_micros);

        // A harness's own running figure is shown as it is.
        let mut reported = TurnMeter::new(at(0));
        reported.add_usage(&Usage {
            input_tokens: 10,
            output_tokens: 10,
            cost_micros: 42_000,
            ..Usage::default()
        });
        let live = reported.live(at(1_000), &prices, "unknown-model");
        assert_eq!(live.usage.cost_micros, 42_000);
    }
}
