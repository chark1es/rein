//! Durable append-only token and cost ledger (ADR-024).
//!
//! The ledger owns one row per harness turn, keyed by thread, run, harness,
//! model and credential, and stores the raw usage payload alongside the
//! normalized numbers. Counter-style upstreams are enrichment, never truth.
//!
//! The crate is deliberately transport-free: [`TurnMeter`] is pure arithmetic,
//! [`PriceTable`] is a deterministic estimate, [`report`] aggregates rows and
//! [`schedule`] decides when an auto-resume fires. [`MeterStore`] persists them
//! in SQLite and [`MeterHub`] is the daemon-facing façade that also broadcasts
//! the ephemeral ticks.

#![deny(missing_docs)]

mod hub;
mod ledger;
mod limits;
mod math;
mod price;
mod report;
mod schedule;

pub use hub::{
    HiddenSave, MAX_PRICE_MODEL_LEN, MAX_PRICE_PER_MILLION, MergeDelta, MeterHub, PriceError,
    SeenRows, TurnContext, check_plan_moves_only_named, check_seen_rows, effective_merges,
};
pub use ledger::{MeterStore, StoreError, UsageFilter, UsageRow};
pub use limits::{LimitHit, LimitRecord};
pub use math::{LiveSnapshot, MeteredTurn, TurnMeter};
pub use price::{CUSTOM_PRICE_TABLE, CostEstimate, ModelPrice, PROXY_INPUT_PER_OUTPUT, PriceTable};
pub use report::{ModelMerges, ReportQuery, build_merged_report, build_report, counted_rows};
pub use schedule::{SchedulePlan, is_due, plan_resume};

/// Crate name, used by skeleton tests and startup diagnostics.
pub const CRATE_NAME: &str = "rein-meter";

#[cfg(test)]
mod tests {
    #[test]
    fn crate_is_wired() {
        assert_eq!(super::CRATE_NAME, "rein-meter");
    }
}
