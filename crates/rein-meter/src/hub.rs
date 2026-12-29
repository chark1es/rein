//! Daemon-facing metering façade.
//!
//! Owns the ledger, the price table, the auto-resume policy and the ephemeral
//! event broadcast. The thread manager never calculates tokens itself; it
//! observes a turn, asks a [`TurnMeter`](crate::TurnMeter) to finish it and
//! hands the record here.

use std::sync::{Arc, RwLock};

use chrono::{DateTime, Utc};
use std::collections::BTreeMap;

use rein_protocol::{
    AutoResumePolicy, HarnessKind, LimitSource, LimitsReport, ModelMergeChange, ModelPriceOverride,
    Resets, ResumeFailover, ResumeSchedule, ResumeState, RuntimeMode, ThreadId, UsageGroupBy,
    UsagePriceModel, UsagePrices, UsageProvenance, UsageReport, UsageScope, UsageStreamEvent,
};
use tokio::sync::broadcast;

use crate::ledger::{MeterStore, StoreError, UsageFilter, UsageRow};
use crate::limits::{LimitHit, LimitRecord};
use crate::math::{LiveSnapshot, MeteredTurn};
use crate::price::PriceTable;
use crate::report::{ModelMerges, ReportQuery, build_merged_report};
use crate::schedule::plan_resume;

const EVENT_CAPACITY: usize = 256;

/// Everything the ledger needs to attribute one turn.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TurnContext {
    /// Thread id.
    pub thread_id: Option<String>,
    /// Parent thread when this turn belongs to a subagent child.
    pub parent_thread_id: Option<String>,
    /// Run id (the turn).
    pub run_id: Option<String>,
    /// Workspace path.
    pub workspace: Option<String>,
    /// Machine or host label.
    pub machine: Option<String>,
    /// Provider/account label.
    pub account: Option<String>,
    /// Harness slug.
    pub harness: Option<String>,
    /// Model id.
    pub model: Option<String>,
    /// Provider name.
    pub provider: Option<String>,
    /// Credential identity.
    pub credential: Option<String>,
}

/// The metering hub shared by the daemon.
#[derive(Clone)]
pub struct MeterHub {
    inner: Arc<Inner>,
}

/// The longest model id a custom price may name.
pub const MAX_PRICE_MODEL_LEN: usize = 256;

/// The highest rate a custom price may set: $100,000 per million tokens, in
/// millionths of a dollar. Far above any real price, and low enough that a
/// turn's cost cannot overflow.
pub const MAX_PRICE_PER_MILLION: u64 = 100_000_000_000;

/// Why a set of custom prices was refused.
#[derive(Debug, thiserror::Error)]
pub enum PriceError {
    /// A model id or a rate was out of range; nothing was saved.
    #[error("{0}")]
    Invalid(String),
    /// The ledger could not save them.
    #[error(transparent)]
    Store(#[from] StoreError),
    /// A row the change was built from changed since it was shown; nothing
    /// was saved.
    #[error("{0}")]
    Changed(String),
}

/// Rows a merge change was built from: each row's name to the members the
/// sender saw in it (empty: no such row).
pub type SeenRows = BTreeMap<String, Vec<String>>;

/// What [`MeterHub::set_hidden_models`] saved.
#[derive(Debug, Clone)]
pub struct HiddenSave {
    /// The settings as saved.
    pub prices: UsagePrices,
    /// The models whose setting the change actually changed.
    pub changed: std::collections::BTreeSet<String>,
    /// The hide's mark, which an Undo names (`None`: nothing was hidden).
    pub mark: Option<String>,
}

/// A model id as a price or a hidden model names it: trimmed, not blank and
/// not longer than [`MAX_PRICE_MODEL_LEN`].
fn check_model_id(model: &str) -> Result<String, PriceError> {
    let model = model.trim();
    if model.is_empty() {
        return Err(PriceError::Invalid(
            "a model setting needs a model id".into(),
        ));
    }
    if model.chars().count() > MAX_PRICE_MODEL_LEN {
        return Err(PriceError::Invalid(format!(
            "a model id can be at most {MAX_PRICE_MODEL_LEN} characters"
        )));
    }
    Ok(model.to_owned())
}

/// The row key for turns with no model; it is never merged.
const UNKNOWN_MODEL: &str = "unknown";

/// The merges after `changes`, checked against the saved ones.
///
/// `Some(name)` puts a model in the row called `name`, `None` takes it out.
/// Every id and name is trimmed and checked like a price's model id. Then:
///
/// - `unknown` (turns with no model) is neither merged nor a row's name;
/// - no chains: a row may not be named after a model that is a member of a
///   different row;
/// - a model that ran here (`models`) whose id is a row's name and is in no
///   other row joins that row, since its turns land there by name anyway;
/// - a row left with fewer than two members is dissolved.
pub fn plan_model_merges(
    current: &ModelMerges,
    changes: BTreeMap<String, Option<String>>,
    models: &std::collections::BTreeSet<String>,
) -> Result<ModelMerges, PriceError> {
    let refuse_unknown = |id: &str| {
        if id == UNKNOWN_MODEL {
            Err(PriceError::Invalid(
                "turns with no model cannot be merged".into(),
            ))
        } else {
            Ok(())
        }
    };
    let mut next = current.clone();
    for (model, row) in changes {
        let model = check_model_id(&model)?;
        refuse_unknown(&model)?;
        match row {
            Some(row) => {
                let row = check_model_id(&row)?;
                refuse_unknown(&row)?;
                next.insert(model, row);
            }
            None => {
                next.remove(&model);
            }
        }
    }
    let names: std::collections::BTreeSet<String> = next.values().cloned().collect();
    for name in &names {
        match next.get(name) {
            Some(row) if row != name => {
                return Err(PriceError::Invalid(format!(
                    "{name} is already merged into {row}; take it out of that row first"
                )));
            }
            Some(_) => {}
            None if models.contains(name) => {
                next.insert(name.clone(), name.clone());
            }
            None => {}
        }
    }
    let mut sizes: BTreeMap<&str, usize> = BTreeMap::new();
    for row in next.values() {
        *sizes.entry(row.as_str()).or_default() += 1;
    }
    let dissolved: std::collections::BTreeSet<String> = sizes
        .into_iter()
        .filter(|(_, size)| *size < 2)
        .map(|(row, _)| row.to_owned())
        .collect();
    next.retain(|_, row| !dissolved.contains(row));
    Ok(next)
}

/// The merges as every reader sees them: the saved ones, plus each model that
/// ran here (`models`, trimmed) whose id is a row's name and that is in no
/// other row. Its turns land in that row by name, so it is a member: counted,
/// listed, hidden and priced with the row, even when it first ran after the
/// row was named.
pub fn effective_merges(
    saved: &ModelMerges,
    models: &std::collections::BTreeSet<String>,
) -> ModelMerges {
    let mut merges = saved.clone();
    let names: std::collections::BTreeSet<&String> = saved.values().collect();
    for name in names {
        if !saved.contains_key(name) && models.contains(name) {
            merges.insert(name.clone(), name.clone());
        }
    }
    merges
}

/// What a merge change did to each model whose row it changed.
pub type MergeDelta = BTreeMap<String, ModelMergeChange>;

/// The members of `row` in `merges`, sorted.
fn row_members(merges: &ModelMerges, row: &str) -> Vec<String> {
    merges
        .iter()
        .filter(|(_, name)| name.as_str() == row)
        .map(|(model, _)| model.clone())
        .collect()
}

/// Why a change built from rows that changed since it was shown is refused.
fn changed_since(row: &str) -> PriceError {
    PriceError::Changed(format!(
        "the row {row} changed since it was shown; nothing was changed"
    ))
}

/// Refuses a change built from rows that changed since they were shown,
/// before the change itself is checked, so a stale view is told so rather
/// than given a rule error about rows it never saw:
///
/// - every row in `seen` must hold exactly the members the sender saw (an
///   empty list: no such row);
/// - every named model now in a row must be in one of those rows, so a model
///   the sender saw on its own has not been merged elsewhere meanwhile.
pub fn check_seen_rows(
    current: &ModelMerges,
    named: &std::collections::BTreeSet<String>,
    seen: &SeenRows,
) -> Result<(), PriceError> {
    for (row, members) in seen {
        let row = row.trim();
        let mut members: Vec<String> = members
            .iter()
            .map(|model| model.trim().to_owned())
            .collect();
        members.sort();
        members.dedup();
        if row_members(current, row) != members {
            return Err(changed_since(row));
        }
    }
    let rows: std::collections::BTreeSet<&str> = seen.keys().map(|row| row.trim()).collect();
    for model in named {
        if let Some(row) = current.get(model)
            && !rows.contains(row.as_str())
        {
            return Err(changed_since(row));
        }
    }
    Ok(())
}

/// Refuses a conditional change whose plan would move a model it does not
/// name, so it does exactly what was asked (an Undo exactly its inverse).
/// The one exception is a row's namesake leaving because its row dissolves;
/// a namesake that would join (it started running since) is refused, and a
/// change that means it to join names it.
pub fn check_plan_moves_only_named(
    current: &ModelMerges,
    next: &ModelMerges,
    named: &std::collections::BTreeSet<String>,
) -> Result<(), PriceError> {
    for (model, change) in merge_delta(current, next) {
        if named.contains(&model) {
            continue;
        }
        let dissolving_namesake =
            change.before.as_deref() == Some(model.as_str()) && change.after.is_none();
        if !dissolving_namesake {
            let row = change.before.or(change.after).unwrap_or(model);
            return Err(changed_since(&row));
        }
    }
    Ok(())
}

/// Every model whose row differs between `before` and `after`.
fn merge_delta(before: &ModelMerges, after: &ModelMerges) -> MergeDelta {
    let mut delta = MergeDelta::new();
    for model in before.keys().chain(after.keys()) {
        let was = before.get(model);
        let now = after.get(model);
        if was != now {
            delta.insert(
                model.clone(),
                ModelMergeChange {
                    before: was.cloned(),
                    after: now.cloned(),
                },
            );
        }
    }
    delta
}

struct Inner {
    store: MeterStore,
    /// The built-in table with the person's prices on top.
    prices: RwLock<PriceTable>,
    /// Serializes saves, so the table in memory is always the one last stored.
    saving: tokio::sync::Mutex<()>,
    /// Held by a caller across a save and the work that follows it (the
    /// daemon's thread-cost update), so two such operations never interleave.
    repricing: tokio::sync::Mutex<()>,
    policy: RwLock<AutoResumePolicy>,
    events: broadcast::Sender<UsageStreamEvent>,
}

impl MeterHub {
    /// Opens a ledger file.
    pub async fn open(path: impl AsRef<std::path::Path>) -> Result<Self, StoreError> {
        Self::with_store(MeterStore::connect(path).await?).await
    }

    /// An in-memory hub for tests.
    pub async fn in_memory() -> Result<Self, StoreError> {
        Self::with_store(MeterStore::in_memory().await?).await
    }

    /// Wraps an existing store.
    pub async fn with_store(store: MeterStore) -> Result<Self, StoreError> {
        // The schema is made by `connect`; nothing here needs the usage rows,
        // which grow with every turn ever metered.
        let overrides = store.price_overrides().await?;
        let (events, _) = broadcast::channel(EVENT_CAPACITY);
        Ok(Self {
            inner: Arc::new(Inner {
                store,
                prices: RwLock::new(PriceTable::builtin().with_custom(&overrides)),
                saving: tokio::sync::Mutex::new(()),
                repricing: tokio::sync::Mutex::new(()),
                policy: RwLock::new(AutoResumePolicy::default()),
                events,
            }),
        })
    }

    /// The underlying ledger.
    pub fn store(&self) -> &MeterStore {
        &self.inner.store
    }

    /// The price table in force, the person's prices included.
    pub fn prices(&self) -> PriceTable {
        self.inner
            .prices
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    /// The person's prices and the models they can set one for.
    pub async fn usage_prices(&self, editable: bool) -> Result<UsagePrices, StoreError> {
        let overrides = self.inner.store.price_overrides().await?;
        let hidden = self.inner.store.hidden_models().await?;
        let ran = self.ran_models().await?;
        let merged = effective_merges(&self.inner.store.model_merges().await?, &ran);
        let prices = self.prices();
        let now = Utc::now();
        let mut models: Vec<String> = self.inner.store.models().await?;
        models.extend(overrides.keys().cloned());
        models.extend(hidden.iter().cloned());
        models.extend(merged.keys().cloned());
        models.sort();
        models.dedup();
        Ok(UsagePrices {
            models: models
                .into_iter()
                .map(|model| UsagePriceModel {
                    builtin: prices
                        .builtin_price(&model, now)
                        .map(|price| price.to_override()),
                    ran: ran.contains(model.trim()),
                    model,
                })
                .collect(),
            overrides,
            editable,
            hidden,
            merged,
        })
    }

    /// Merges models into one row of the Usage page's "By model" list, or
    /// takes them out (`None`); models not named keep their row. The whole
    /// set is checked against the saved merges (see [`plan_model_merges`])
    /// before anything is saved. Totals and prices are not affected.
    ///
    /// `seen` makes the change conditional on the rows it was built from
    /// (see [`check_seen_rows`]) and on doing exactly what it names (see
    /// [`check_plan_moves_only_named`]); otherwise it saves nothing. Returns the saved settings and what
    /// changed for each model, rows dissolved or joined by the rules
    /// included, both read under the same lock as the save, so the change
    /// can be undone exactly.
    pub async fn set_model_merges(
        &self,
        changes: BTreeMap<String, Option<String>>,
        seen: Option<SeenRows>,
    ) -> Result<(UsagePrices, MergeDelta), PriceError> {
        let saving = self.inner.saving.lock().await;
        let ran = self.ran_models().await?;
        let current = effective_merges(&self.inner.store.model_merges().await?, &ran);
        let named: std::collections::BTreeSet<String> = changes
            .keys()
            .map(|model| model.trim().to_owned())
            .collect();
        // A stale view is told so before any rule is checked.
        if let Some(seen) = &seen {
            check_seen_rows(&current, &named, seen)?;
        }
        let next = plan_model_merges(&current, changes, &ran)?;
        if seen.is_some() {
            check_plan_moves_only_named(&current, &next, &named)?;
        }
        self.inner.store.replace_model_merges(&next).await?;
        let delta = merge_delta(&current, &next);
        let prices = self.usage_prices(true).await?;
        drop(saving);
        Ok((prices, delta))
    }

    /// Every model id that ran here, trimmed, as the merge rules match them.
    async fn ran_models(&self) -> Result<std::collections::BTreeSet<String>, StoreError> {
        Ok(self
            .inner
            .store
            .models()
            .await?
            .into_iter()
            .map(|model| model.trim().to_owned())
            .filter(|model| !model.is_empty())
            .collect())
    }

    /// Hides models from the Usage page's model lists or shows them again;
    /// models not named keep their setting. Totals are not affected.
    ///
    /// Two conditions, each checked under the save lock before anything is
    /// saved, make a stale change save nothing ([`PriceError::Changed`]):
    ///
    /// - `hidden_by` (an Undo): every model is shown, and each one is still
    ///   hidden by the hide whose mark this is, not shown or hidden again
    ///   since by any device;
    /// - `seen` (hiding a merged row): the rows it was chosen from hold what
    ///   was seen (see [`check_seen_rows`]).
    ///
    /// Returns the saved settings, the models whose setting actually changed
    /// (one already hidden is not), read under the save lock, so an Undo
    /// shows only what this change hid, and this hide's mark.
    pub async fn set_hidden_models(
        &self,
        changes: BTreeMap<String, bool>,
        hidden_by: Option<String>,
        seen: Option<SeenRows>,
    ) -> Result<HiddenSave, PriceError> {
        let mut clean = BTreeMap::new();
        for (model, hidden) in changes {
            clean.insert(check_model_id(&model)?, hidden);
        }
        if hidden_by.is_some() && clean.values().any(|hidden| *hidden) {
            return Err(PriceError::Invalid(
                "an Undo of a hide only shows models".to_owned(),
            ));
        }
        let saving = self.inner.saving.lock().await;
        if let Some(seen) = &seen {
            let ran = self.ran_models().await?;
            let current = effective_merges(&self.inner.store.model_merges().await?, &ran);
            let named: std::collections::BTreeSet<String> = clean.keys().cloned().collect();
            check_seen_rows(&current, &named, seen)?;
        }
        if let Some(hidden_by) = &hidden_by {
            let marks = self.inner.store.hidden_marks(clean.keys()).await?;
            if let Some((model, _)) = marks
                .iter()
                .find(|(_, mark)| mark.as_deref() != Some(hidden_by.as_str()))
            {
                return Err(PriceError::Changed(format!(
                    "{model} was shown or hidden again since it was hidden; nothing was changed"
                )));
            }
        }
        let mark = format!("hide_{}", uuid::Uuid::now_v7());
        let changed = self.inner.store.set_hidden_models(&clean, &mark).await?;
        let prices = self.usage_prices(true).await?;
        drop(saving);
        let hid = clean.values().any(|hidden| *hidden);
        Ok(HiddenSave {
            prices,
            changed,
            mark: hid.then_some(mark),
        })
    }

    /// Sets or clears custom prices; models not named keep theirs.
    ///
    /// The whole set is checked before anything is saved, and the new prices
    /// apply to the next turn and to every report from now on.
    pub async fn set_usage_prices(
        &self,
        changes: BTreeMap<String, Option<ModelPriceOverride>>,
    ) -> Result<UsagePrices, PriceError> {
        let mut clean = BTreeMap::new();
        for (model, price) in changes {
            let model = check_model_id(&model)?;
            if let Some(price) = &price {
                let rates = [
                    Some(price.input_per_million),
                    Some(price.output_per_million),
                    price.cache_read_per_million,
                    price.cache_write_per_million,
                ];
                if rates
                    .into_iter()
                    .flatten()
                    .any(|rate| rate > MAX_PRICE_PER_MILLION)
                {
                    return Err(PriceError::Invalid(format!(
                        "the price for {model} is more than $100,000 per million tokens"
                    )));
                }
            }
            clean.insert(model, price);
        }
        let saving = self.inner.saving.lock().await;
        self.inner.store.set_price_overrides(&clean).await?;
        let overrides = self.inner.store.price_overrides().await?;
        *self
            .inner
            .prices
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) =
            PriceTable::builtin().with_custom(&overrides);
        let prices = self.usage_prices(true).await?;
        drop(saving);
        Ok(prices)
    }

    /// The policy currently in force.
    pub fn policy(&self) -> AutoResumePolicy {
        self.inner
            .policy
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    /// Replaces the policy.
    pub fn set_policy(&self, policy: AutoResumePolicy) {
        *self
            .inner
            .policy
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = policy;
    }

    /// Subscribes to ephemeral metering frames.
    pub fn subscribe(&self) -> broadcast::Receiver<UsageStreamEvent> {
        self.inner.events.subscribe()
    }

    /// Broadcasts one ephemeral frame.
    pub fn emit(&self, event: UsageStreamEvent) {
        let _ = self.inner.events.send(event);
    }

    /// Emits a live tick for a running turn, with how full the thread's
    /// context is (`context` is the used tokens and the window, when known).
    pub fn tick(
        &self,
        thread_id: &ThreadId,
        run_id: Option<String>,
        live: LiveSnapshot,
        context: (Option<u64>, Option<u64>),
        at: DateTime<Utc>,
    ) {
        self.emit(UsageStreamEvent::UsageTick {
            thread_id: thread_id.clone(),
            run_id,
            usage: live.usage,
            ttft_ms: live.ttft_ms,
            tps: live.tps,
            estimated_tokens: live.estimated_tokens,
            context_tokens: context.0,
            context_window: context.1,
            elapsed_ms: live.elapsed_ms,
            tool_ms: live.tool_ms,
            at,
        });
    }

    /// Persists a finished self-metered turn.
    pub async fn record_turn(
        &self,
        context: TurnContext,
        turn: &MeteredTurn,
    ) -> Result<UsageRow, StoreError> {
        let row = UsageRow {
            row_id: format!("usage_{}", uuid::Uuid::now_v7()),
            thread_id: context.thread_id,
            parent_thread_id: context.parent_thread_id,
            run_id: context.run_id.clone(),
            workspace: context.workspace,
            machine: context.machine,
            account: context.account,
            harness: context.harness,
            model: context.model,
            provider: context.provider,
            credential: context.credential,
            source: UsageProvenance::SelfMetered,
            correlation_id: context.run_id,
            tokens_in: turn.usage.input_tokens,
            tokens_out: turn.usage.output_tokens,
            tokens_cached_read: turn.usage.cached_input_tokens,
            tokens_cached_creation: turn.cached_creation_tokens,
            // The baseline, not a custom price: reports apply the person's
            // current prices when they are read (see `reprice`).
            cost_micros: turn.baseline.cost_micros,
            cost_source: turn.baseline.source,
            price_table: turn.baseline.price_table.clone(),
            ttft_ms: turn.ttft_ms,
            tps: turn.tps,
            generation_ms: turn.generation_ms,
            wall_ms: turn.wall_ms,
            started_at: turn.started_at,
            completed_at: turn.completed_at,
            ts: turn.completed_at,
            raw: Some(serde_json::json!({
                "status": turn.status,
                "usage": turn.usage,
                "tool_ms": turn.tool_ms,
                "generation_ms": turn.generation_ms,
            })),
            deduped: false,
            synced: false,
        };
        self.inner.store.insert_row(&row).await?;
        Ok(row)
    }

    /// Stores an enrichment row reported by CLIProxyAPI.
    pub async fn record_proxy_row(&self, row: UsageRow) -> Result<bool, StoreError> {
        self.inner.store.insert_row(&row).await
    }

    /// Persists a limit observation and broadcasts it.
    pub async fn record_limit(&self, hit: LimitHit) -> Result<LimitRecord, StoreError> {
        let record = hit.into_record(Utc::now());
        self.inner.store.insert_limit(&record).await?;
        self.emit(UsageStreamEvent::LimitStatus {
            status: record.to_status(),
        });
        Ok(record)
    }

    /// Arms or replaces the schedule for one thread.
    ///
    /// `grant` is the outside grant that asked for the paused turn. It is
    /// stored on the schedule itself, in the same write that arms it, so the
    /// resume that fires can re-check that its token family is still live.
    // Named arguments rather than a builder: every caller is one place and the
    // list is the whole durable row this write produces.
    #[allow(clippy::too_many_arguments)]
    pub async fn arm_schedule(
        &self,
        thread_id: &ThreadId,
        reset_at: Option<DateTime<Utc>>,
        prompt: String,
        failover: Option<ResumeFailover>,
        now: DateTime<Utc>,
        mode_ceiling: Option<RuntimeMode>,
        grant: Option<rein_protocol::WorkGrant>,
    ) -> Result<ResumeSchedule, StoreError> {
        let policy = self.policy();
        let attempt = self
            .inner
            .store
            .schedules()
            .await?
            .into_iter()
            .find(|schedule| &schedule.thread_id == thread_id)
            .map(|schedule| schedule.attempt.saturating_add(1))
            .unwrap_or(0);
        let plan = plan_resume(thread_id, now, reset_at, attempt, &policy);
        let schedule = ResumeSchedule {
            schedule_id: format!("sched_{}", uuid::Uuid::now_v7()),
            thread_id: thread_id.clone(),
            scheduled_at: now,
            resume_at: plan.resume_at,
            attempt,
            state: plan.state,
            reason: plan.reason,
            prompt,
            mode_ceiling,
            grant,
            failover,
            last_error: None,
        };
        self.inner.store.upsert_schedule(&schedule).await?;
        self.emit(UsageStreamEvent::ScheduleChanged {
            schedule: Some(schedule.clone()),
        });
        Ok(schedule)
    }

    /// Cancels a schedule and broadcasts the cleared state.
    ///
    /// Only an attempt that has not fired can be cancelled. When the resume
    /// already claimed the attempt, this returns `None` and leaves the fired
    /// row in place, so a cancellation racing the resume cannot report a state
    /// the ledger does not have.
    pub async fn cancel_schedule(
        &self,
        thread_id: &ThreadId,
    ) -> Result<Option<ResumeSchedule>, StoreError> {
        let schedule = self.inner.store.cancel_schedule(thread_id).await?;
        if schedule.is_some() {
            self.emit(UsageStreamEvent::ScheduleChanged { schedule: None });
        }
        Ok(schedule)
    }

    /// Claims one due attempt for firing, under the thread record lock.
    ///
    /// `false` means the attempt was cancelled or replaced before this caller
    /// reached the claim, and the caller must not start a turn.
    pub async fn claim_schedule(&self, schedule: &ResumeSchedule) -> Result<bool, StoreError> {
        self.inner
            .store
            .claim_schedule(&schedule.schedule_id, schedule.attempt)
            .await
    }

    /// Marks a schedule fired (or failed) and broadcasts it.
    ///
    /// A cancelled or superseded attempt is refused: the fire that lost the
    /// race must not overwrite the cancellation or a newer attempt.
    pub async fn finish_schedule(
        &self,
        schedule: ResumeSchedule,
        state: ResumeState,
        error: Option<String>,
    ) -> Result<Option<ResumeSchedule>, StoreError> {
        let Some(schedule) = self
            .inner
            .store
            .finish_schedule(&schedule, state, error.as_deref())
            .await?
        else {
            return Ok(None);
        };
        self.emit(UsageStreamEvent::ScheduleChanged {
            schedule: Some(schedule.clone()),
        });
        Ok(Some(schedule))
    }

    /// Rows rein-connect has not accepted yet.
    pub async fn unsynced(&self, limit: u32) -> Result<Vec<UsageRow>, StoreError> {
        self.inner.store.unsynced(limit).await
    }

    /// Marks rows accepted by connect.
    pub async fn mark_synced(&self, row_ids: &[String]) -> Result<(), StoreError> {
        self.inner.store.mark_synced(row_ids).await
    }

    /// Schedules due at `now`.
    pub async fn due_schedules(
        &self,
        now: DateTime<Utc>,
    ) -> Result<Vec<ResumeSchedule>, StoreError> {
        self.inner.store.due_schedules(now).await
    }

    /// Scheduled and waiting resumes to reattach at startup. Includes
    /// resets in the future so a parked prompt keeps its delivery owner.
    pub async fn live_schedules(&self) -> Result<Vec<ResumeSchedule>, StoreError> {
        self.inner.store.live_schedules().await
    }

    /// Every persisted schedule.
    pub async fn schedules(&self) -> Result<Vec<ResumeSchedule>, StoreError> {
        self.inner.store.schedules().await
    }

    /// One persisted schedule by its ledger id, if it still exists.
    pub async fn schedule(&self, schedule_id: &str) -> Result<Option<ResumeSchedule>, StoreError> {
        self.inner.store.schedule(schedule_id).await
    }

    /// Limits and the current policy.
    pub async fn limits_report(&self) -> Result<LimitsReport, StoreError> {
        Ok(LimitsReport {
            limits: self
                .inner
                .store
                .limits(200)
                .await?
                .into_iter()
                .map(|record| record.to_status())
                .collect(),
            policy: self.policy(),
        })
    }

    /// Schedules and limit history.
    pub async fn resets(&self) -> Result<Resets, StoreError> {
        Ok(Resets {
            schedules: self.schedules().await?,
            history: self
                .inner
                .store
                .limits(200)
                .await?
                .into_iter()
                .map(|record| record.to_status())
                .collect(),
        })
    }

    /// Waits for, then holds, the price-change lock: a save and the work
    /// that follows it run under one guard. [`Self::set_usage_prices`] does
    /// not take it, so a caller may hold it across the save.
    pub async fn repricing(&self) -> tokio::sync::MutexGuard<'_, ()> {
        self.inner.repricing.lock().await
    }

    /// Models whose price changed and whose threads still show the old cost.
    pub async fn pending_reprice(&self) -> Result<std::collections::BTreeSet<String>, StoreError> {
        self.inner.store.pending_reprice().await
    }

    /// Marks these models' threads as showing the new cost.
    pub async fn clear_pending_reprice(
        &self,
        models: &std::collections::BTreeSet<String>,
    ) -> Result<(), StoreError> {
        self.inner.store.clear_pending_reprice(models).await
    }

    /// Threads whose cost a change to these models' prices moves.
    pub async fn threads_using_models(
        &self,
        models: &std::collections::BTreeSet<String>,
    ) -> Result<Vec<String>, StoreError> {
        self.inner.store.threads_using_models(models).await
    }

    /// What one thread's own turns cost at today's prices (its subagents'
    /// turns are theirs), the same figure a thread-scoped report shows.
    pub async fn thread_cost(&self, thread_id: &str) -> Result<u64, StoreError> {
        let filter = UsageFilter {
            thread_id: Some(thread_id.to_owned()),
            ..UsageFilter::default()
        };
        let mut rows = self.inner.store.rows(&filter).await?;
        reprice(&mut rows, &self.prices());
        Ok(crate::report::counted_rows(&rows)
            .iter()
            .fold(0_u64, |sum, row| sum.saturating_add(row.cost_micros)))
    }

    /// Input plus output tokens of one thread's own counted turns, the
    /// same figure a thread-scoped report's totals give, summed in SQLite.
    pub async fn thread_tokens(&self, thread_id: &str) -> Result<u64, StoreError> {
        self.inner.store.thread_tokens(thread_id).await
    }

    /// Builds a usage report from the local ledger.
    pub async fn report(&self, query: ReportQuery) -> Result<UsageReport, StoreError> {
        let filter = UsageFilter {
            since: query.range.since,
            until: query.range.until,
            thread_id: matches!(query.scope, UsageScope::Thread)
                .then(|| query.scope_id.clone())
                .flatten(),
            include_children: query.include_children,
            workspace: matches!(query.scope, UsageScope::Workspace)
                .then(|| query.scope_id.clone())
                .flatten(),
            machine: matches!(query.scope, UsageScope::Machine)
                .then(|| query.scope_id.clone())
                .flatten(),
        };
        let mut rows = self.inner.store.rows(&filter).await?;
        reprice(&mut rows, &self.prices());
        let merges = if query.merge_models {
            effective_merges(
                &self.inner.store.model_merges().await?,
                &self.ran_models().await?,
            )
        } else {
            ModelMerges::new()
        };
        Ok(build_merged_report(&rows, &query, &merges))
    }

    /// Convenience for the global dashboard query.
    pub async fn global_report(&self, group_by: UsageGroupBy) -> Result<UsageReport, StoreError> {
        self.report(ReportQuery {
            scope: UsageScope::Global,
            scope_id: None,
            range: Default::default(),
            group_by,
            bucket: None,
            series_group_by: None,
            merge_models: false,
            include_children: false,
        })
        .await
    }

    /// A limit with no reset time still gets a visible record.
    pub fn harness_limit(
        thread_id: ThreadId,
        harness: HarnessKind,
        reset_at: Option<DateTime<Utc>>,
        message: Option<String>,
    ) -> LimitHit {
        LimitHit {
            thread_id: Some(thread_id),
            harness: Some(harness),
            account: None,
            provider: None,
            model: None,
            reset_at,
            message,
            consumed: None,
            limit: None,
            source: LimitSource::Harness,
        }
    }
}

/// Prices every row of a model that has a custom price at that price.
///
/// The ledger keeps what each turn cost without custom prices (the harness's
/// figure or the built-in table); a price set later still answers "what did
/// this cost me", so reports apply it to past turns too. Rows of other models
/// keep their stored cost.
fn reprice(rows: &mut [UsageRow], prices: &PriceTable) {
    let builtin = prices.without_custom();
    for row in rows {
        let Some(model) = row.model.as_deref() else {
            continue;
        };
        let custom = prices.custom_price(model).is_some();
        // A row an earlier build stored at a custom price that has since been
        // taken away goes back to the built-in price.
        let stale = !custom && row.price_table.as_deref() == Some(crate::CUSTOM_PRICE_TABLE);
        if !custom && !stale {
            continue;
        }
        // A proxy call's report names only its output; price it on the same
        // input estimate it was stored with.
        let input = if row.source == UsageProvenance::ProxyReported && row.tokens_in == 0 {
            row.tokens_out.saturating_mul(crate::PROXY_INPUT_PER_OUTPUT)
        } else {
            row.tokens_in
        };
        let table = if custom { prices } else { &builtin };
        let estimate = table.estimate(
            model,
            row.completed_at,
            input,
            row.tokens_out,
            row.tokens_cached_read,
            row.tokens_cached_creation,
        );
        row.cost_micros = estimate.cost_micros;
        row.cost_source = estimate.source;
        row.price_table = estimate.price_table;
    }
}

#[cfg(test)]
mod tests {
    use chrono::{Duration, TimeZone as _};

    use super::*;
    use crate::math::TurnMeter;
    use rein_protocol::Usage;

    fn at(seconds: i64) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 11, 13, 12, 0, 0).unwrap() + Duration::seconds(seconds)
    }

    #[tokio::test]
    async fn opening_reads_no_usage_rows_and_thread_tokens_match_the_report() {
        let store = MeterStore::in_memory().await.expect("store");
        let row = |row_id: &str, source: UsageProvenance, at_seconds: i64| UsageRow {
            row_id: row_id.into(),
            thread_id: Some("th_budget".into()),
            parent_thread_id: None,
            run_id: Some(format!("run_{row_id}")),
            workspace: None,
            machine: None,
            account: None,
            harness: None,
            model: Some("claude-sonnet-4-5".into()),
            provider: Some("anthropic".into()),
            credential: None,
            source,
            correlation_id: None,
            tokens_in: 100,
            tokens_out: 7,
            tokens_cached_read: 0,
            tokens_cached_creation: 0,
            cost_micros: 1,
            cost_source: rein_protocol::CostSource::PriceTable,
            price_table: None,
            ttft_ms: None,
            tps: None,
            generation_ms: 0,
            wall_ms: 0,
            started_at: at(at_seconds),
            completed_at: at(at_seconds),
            ts: at(at_seconds),
            raw: Some(serde_json::json!({ "big": "payload" })),
            deduped: false,
            synced: false,
        };
        store
            .insert_row(&row("self", UsageProvenance::SelfMetered, 0))
            .await
            .expect("self row");
        // Covered by the self-metered turn: deduped, not counted.
        store
            .insert_row(&row("proxy_dup", UsageProvenance::ProxyReported, 30))
            .await
            .expect("deduped proxy row");
        // Hours later: a turn of its own, counted.
        store
            .insert_row(&row("proxy_own", UsageProvenance::ProxyReported, 4 * 3600))
            .await
            .expect("proxy row");
        let mut other = row("other", UsageProvenance::SelfMetered, 60);
        other.thread_id = Some("th_other".into());
        store.insert_row(&other).await.expect("other thread");

        let before = store.usage_rows_read_for_tests();
        let hub = MeterHub::with_store(store.clone()).await.expect("hub");
        assert_eq!(
            store.usage_rows_read_for_tests(),
            before,
            "opening the hub reads no usage rows"
        );

        let report = hub
            .report(ReportQuery {
                scope: UsageScope::Thread,
                scope_id: Some("th_budget".into()),
                range: Default::default(),
                group_by: UsageGroupBy::None,
                bucket: None,
                series_group_by: None,
                merge_models: false,
                include_children: false,
            })
            .await
            .expect("report");
        let from_report = report
            .totals
            .input_tokens
            .saturating_add(report.totals.output_tokens);
        assert_eq!(from_report, 2 * 107, "the deduped proxy row is not counted");
        let before = store.usage_rows_read_for_tests();
        assert_eq!(
            hub.thread_tokens("th_budget").await.expect("tokens"),
            from_report
        );
        assert_eq!(
            store.usage_rows_read_for_tests(),
            before,
            "the token sum reads no rows"
        );
        assert_eq!(hub.thread_tokens("th_none").await.expect("tokens"), 0);
    }

    #[tokio::test]
    async fn a_schedule_survives_a_daemon_restart_and_can_be_cancelled() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("meter.db");
        let thread_id = ThreadId::new("th_restart");
        let reset_at = at(300);

        {
            let hub = MeterHub::open(&path).await.expect("hub");
            hub.set_policy(AutoResumePolicy {
                jitter_ms: 0,
                ..AutoResumePolicy::default()
            });
            let schedule = hub
                .arm_schedule(
                    &thread_id,
                    Some(reset_at),
                    "continue".into(),
                    None,
                    at(0),
                    None,
                    None,
                )
                .await
                .expect("arm");
            assert_eq!(schedule.resume_at, reset_at);
            assert_eq!(schedule.state, ResumeState::Scheduled);
        }

        let hub = MeterHub::open(&path).await.expect("reopen");
        let schedules = hub.schedules().await.expect("schedules");
        assert_eq!(schedules.len(), 1);
        assert_eq!(schedules[0].thread_id, thread_id);
        assert_eq!(schedules[0].resume_at, reset_at);
        assert!(hub.due_schedules(at(299)).await.unwrap().is_empty());
        assert_eq!(hub.due_schedules(at(301)).await.unwrap().len(), 1);

        hub.cancel_schedule(&thread_id).await.expect("cancel");
        let cancelled = hub.schedules().await.expect("schedules");
        assert_eq!(cancelled[0].state, ResumeState::Cancelled);
        assert!(hub.due_schedules(at(400)).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn rearming_increments_the_attempt_and_keeps_the_failover_choice() {
        let hub = MeterHub::in_memory().await.expect("hub");
        hub.set_policy(AutoResumePolicy {
            jitter_ms: 0,
            ..AutoResumePolicy::default()
        });
        let thread_id = ThreadId::new("th_failover");
        let failover = ResumeFailover {
            model: "claude-opus-5".into(),
            account: Some("acct-a".into()),
            account_label: Some("acct-a".into()),
            reason: "same family".into(),
        };
        hub.arm_schedule(
            &thread_id,
            None,
            "continue".into(),
            Some(failover.clone()),
            at(0),
            None,
            None,
        )
        .await
        .expect("arm");
        let second = hub
            .arm_schedule(
                &thread_id,
                None,
                "continue".into(),
                Some(failover.clone()),
                at(1),
                None,
                None,
            )
            .await
            .expect("rearm");
        assert_eq!(second.attempt, 1);
        assert_eq!(second.failover, Some(failover));
        assert_eq!(second.resume_at, at(1) + Duration::seconds(60));
    }

    #[tokio::test]
    async fn a_cancelled_or_superseded_attempt_cannot_claim_or_finish() {
        let hub = MeterHub::in_memory().await.expect("hub");
        hub.set_policy(AutoResumePolicy {
            jitter_ms: 0,
            ..AutoResumePolicy::default()
        });
        let thread_id = ThreadId::new("th_cancel");
        let first = hub
            .arm_schedule(&thread_id, None, "continue".into(), None, at(0), None, None)
            .await
            .expect("arm");

        // Cancelling wins the attempt; the old fire can neither claim it nor
        // write a Fired row over the cancellation.
        assert!(
            hub.cancel_schedule(&thread_id)
                .await
                .expect("cancel")
                .is_some()
        );
        assert!(!hub.claim_schedule(&first).await.expect("claim cancelled"));
        assert!(
            hub.finish_schedule(first.clone(), ResumeState::Fired, None)
                .await
                .expect("finish cancelled")
                .is_none()
        );
        assert_eq!(
            hub.schedules().await.expect("schedules")[0].state,
            ResumeState::Cancelled
        );

        // A newer attempt replaces the row; the old fire is stale for both
        // operations and the new attempt is claimable.
        let second = hub
            .arm_schedule(&thread_id, None, "continue".into(), None, at(1), None, None)
            .await
            .expect("rearm");
        assert_ne!(second.schedule_id, first.schedule_id);
        assert!(!hub.claim_schedule(&first).await.expect("stale claim"));
        assert!(
            hub.finish_schedule(first, ResumeState::Fired, None)
                .await
                .expect("stale finish")
                .is_none()
        );
        assert!(hub.claim_schedule(&second).await.expect("claim newer"));
    }

    #[tokio::test]
    async fn ledger_rows_and_their_report_survive_a_restart() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("meter.db");
        let thread_id = ThreadId::new("th_usage");
        let context = TurnContext {
            thread_id: Some(thread_id.as_str().to_owned()),
            run_id: Some("run_1".into()),
            workspace: Some("/repo".into()),
            machine: Some("host".into()),
            harness: Some("claude-code".into()),
            model: Some("claude-sonnet-5".into()),
            provider: Some("anthropic".into()),
            ..TurnContext::default()
        };

        {
            let hub = MeterHub::open(&path).await.expect("hub");
            for (index, start) in [0i64, 60].into_iter().enumerate() {
                let mut meter = TurnMeter::new(at(start));
                meter.first_token(at(start + 1));
                meter.add_usage(&Usage {
                    input_tokens: 100,
                    output_tokens: 200,
                    ..Usage::default()
                });
                let turn = meter.finish(
                    at(start + 10),
                    rein_protocol::TurnStatus::Completed,
                    &hub.prices(),
                    "claude-sonnet-5",
                );
                let mut context = context.clone();
                context.run_id = Some(format!("run_{index}"));
                hub.record_turn(context, &turn).await.expect("record");
            }
        }

        let hub = MeterHub::open(&path).await.expect("reopen");
        let report = hub
            .report(ReportQuery {
                scope: UsageScope::Thread,
                scope_id: Some(thread_id.as_str().to_owned()),
                include_children: false,
                range: Default::default(),
                group_by: UsageGroupBy::None,
                bucket: None,
                series_group_by: None,
                merge_models: false,
            })
            .await
            .expect("report");
        assert_eq!(report.totals.turns, 2);
        assert_eq!(report.totals.input_tokens, 200);
        assert_eq!(report.totals.output_tokens, 400);
        assert_eq!(report.totals.active_ms, 20_000);
        assert_eq!(report.totals.runtime_ms, 70_000);
        assert_eq!(report.totals.idle_ms, 50_000);
        assert!(report.totals.cost_micros > 0);
    }

    #[tokio::test]
    async fn limit_history_and_policy_are_reported() {
        let hub = MeterHub::in_memory().await.expect("hub");
        let thread_id = ThreadId::new("th_limit");
        let hit = MeterHub::harness_limit(
            thread_id.clone(),
            HarnessKind::ClaudeCode,
            Some(at(900)),
            Some("weekly limit".into()),
        );
        hub.record_limit(hit).await.expect("record limit");
        let limits = hub.limits_report().await.expect("limits");
        assert_eq!(limits.limits.len(), 1);
        assert_eq!(limits.limits[0].message.as_deref(), Some("weekly limit"));
        assert_eq!(limits.policy, AutoResumePolicy::default());
        let resets = hub.resets().await.expect("resets");
        assert_eq!(resets.history.len(), 1);
    }

    #[tokio::test]
    async fn a_custom_price_reprices_past_rows_and_survives_a_restart() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("meter.db");
        let hub = MeterHub::open(&path).await.expect("hub");
        let mut meter = crate::TurnMeter::new(at(0));
        meter.add_usage(&rein_protocol::Usage {
            input_tokens: 1_000_000,
            output_tokens: 100_000,
            cached_input_tokens: 400_000,
            // The harness reported its own cost.
            cost_micros: 9_000_000,
            ..rein_protocol::Usage::default()
        });
        let turn = meter.finish(
            at(10),
            rein_protocol::TurnStatus::Completed,
            &hub.prices(),
            "claude-sonnet-5-5",
        );
        hub.record_turn(
            TurnContext {
                model: Some("claude-sonnet-5-5".into()),
                harness: Some("claude-code".into()),
                ..TurnContext::default()
            },
            &turn,
        )
        .await
        .expect("record");
        let before = hub
            .global_report(UsageGroupBy::Model)
            .await
            .expect("report");
        assert_eq!(
            before.totals.cost_micros, 9_000_000,
            "the reported cost first"
        );

        let mut changes = BTreeMap::new();
        changes.insert(
            " claude-sonnet-5-5 ".to_owned(),
            Some(ModelPriceOverride {
                input_per_million: 2_000_000,
                output_per_million: 10_000_000,
                cache_read_per_million: Some(500_000),
                cache_write_per_million: None,
            }),
        );
        let saved = hub.set_usage_prices(changes).await.expect("save");
        assert!(
            saved.overrides.contains_key("claude-sonnet-5-5"),
            "the id is trimmed"
        );
        assert!(
            saved
                .models
                .iter()
                .any(|model| model.model == "claude-sonnet-5-5" && model.builtin.is_some()),
            "the editor sees the built-in price as a hint"
        );
        // 600k plain * $2/M + 100k out * $10/M + 400k read * $0.50/M = 1.2 + 1 + 0.2.
        let after = hub
            .global_report(UsageGroupBy::Model)
            .await
            .expect("report");
        assert_eq!(after.totals.cost_micros, 2_400_000, "the custom price wins");

        let reopened = MeterHub::open(&path).await.expect("reopen");
        assert!(
            reopened
                .prices()
                .custom_price("claude-sonnet-5-5")
                .is_some()
        );
        let mut clear = BTreeMap::new();
        clear.insert("claude-sonnet-5-5".to_owned(), None);
        let cleared = reopened.set_usage_prices(clear).await.expect("clear");
        assert!(cleared.overrides.is_empty());
        let restored = reopened
            .global_report(UsageGroupBy::Model)
            .await
            .expect("report");
        assert_eq!(
            restored.totals.cost_micros, 9_000_000,
            "the stored cost again"
        );
    }

    #[tokio::test]
    async fn hidden_models_survive_a_restart_and_still_count_in_totals() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("meter.db");
        let hub = MeterHub::open(&path).await.expect("hub");
        let mut meter = crate::TurnMeter::new(at(0));
        meter.add_usage(&rein_protocol::Usage {
            input_tokens: 1_000,
            output_tokens: 100,
            cost_micros: 5_000,
            ..rein_protocol::Usage::default()
        });
        let turn = meter.finish(
            at(10),
            rein_protocol::TurnStatus::Completed,
            &hub.prices(),
            "team/model-x",
        );
        hub.record_turn(
            TurnContext {
                model: Some("team/model-x".into()),
                harness: Some("claude-code".into()),
                ..TurnContext::default()
            },
            &turn,
        )
        .await
        .expect("record");

        let mut hide = BTreeMap::new();
        hide.insert(" team/model-x ".to_owned(), true);
        hide.insert("never-ran".to_owned(), true);
        let HiddenSave {
            prices: saved,
            changed,
            ..
        } = hub.set_hidden_models(hide, None, None).await.expect("hide");
        assert_eq!(changed.len(), 2, "both were hidden by this change");
        assert_eq!(
            saved.hidden.iter().map(String::as_str).collect::<Vec<_>>(),
            ["never-ran", "team/model-x"],
            "ids are trimmed and sorted"
        );
        assert!(
            saved.models.iter().any(|model| model.model == "never-ran"),
            "a hidden model is listed so it can be shown again"
        );
        let report = hub
            .global_report(UsageGroupBy::Model)
            .await
            .expect("report");
        assert_eq!(report.totals.cost_micros, 5_000, "hiding is only a view");
        assert_eq!(report.groups.len(), 1);

        let reopened = MeterHub::open(&path).await.expect("reopen");
        let mut show = BTreeMap::new();
        show.insert("team/model-x".to_owned(), false);
        let shown = reopened
            .set_hidden_models(show, None, None)
            .await
            .expect("show")
            .prices;
        assert_eq!(
            shown.hidden.into_iter().collect::<Vec<_>>(),
            ["never-ran"],
            "the other model stays hidden across a restart"
        );

        let mut blank = BTreeMap::new();
        blank.insert("  ".to_owned(), true);
        assert!(matches!(
            reopened.set_hidden_models(blank, None, None).await,
            Err(PriceError::Invalid(_))
        ));
    }

    #[tokio::test]
    async fn the_model_list_says_which_models_ran() {
        let hub = MeterHub::in_memory().await.expect("hub");
        record_model(&hub, "r1", "ran", 1.0).await;
        hub.set_hidden_models(
            BTreeMap::from([("only-hidden".to_owned(), true)]),
            None,
            None,
        )
        .await
        .expect("hide");
        let prices = hub.usage_prices(true).await.expect("prices");
        let ran: Vec<(&str, bool)> = prices
            .models
            .iter()
            .map(|model| (model.model.as_str(), model.ran))
            .collect();
        assert_eq!(ran, [("only-hidden", false), ("ran", true)]);
    }

    #[tokio::test]
    async fn a_hide_says_which_models_it_actually_hid() {
        let hub = MeterHub::in_memory().await.expect("hub");
        // Another device already hid `a`.
        hub.set_hidden_models(BTreeMap::from([("a".to_owned(), true)]), None, None)
            .await
            .expect("hide a");
        let HiddenSave {
            prices, changed, ..
        } = hub
            .set_hidden_models(
                BTreeMap::from([("a".to_owned(), true), ("b".to_owned(), true)]),
                None,
                None,
            )
            .await
            .expect("hide the row");
        assert_eq!(changed.into_iter().collect::<Vec<_>>(), ["b"]);
        assert_eq!(prices.hidden.len(), 2);
    }

    fn shows(models: &[&str]) -> BTreeMap<String, bool> {
        models
            .iter()
            .map(|model| ((*model).to_owned(), false))
            .collect()
    }

    fn hides(models: &[&str]) -> BTreeMap<String, bool> {
        models
            .iter()
            .map(|model| ((*model).to_owned(), true))
            .collect()
    }

    #[tokio::test]
    async fn an_undo_of_a_hide_shows_only_what_that_hide_still_hides() {
        let hub = MeterHub::in_memory().await.expect("hub");
        let first = hub
            .set_hidden_models(hides(&["a", "b"]), None, None)
            .await
            .expect("hide");
        let mark = first.mark.expect("a hide has a mark");
        assert!(
            hub.set_hidden_models(shows(&[]), None, None)
                .await
                .expect("nothing")
                .mark
                .is_none(),
            "a change that hides nothing has no mark"
        );

        // Another device hides `a` again: its hide is now the last word on
        // `a`, so the first hide's Undo saves nothing, `b` included.
        let again = hub
            .set_hidden_models(hides(&["a"]), None, None)
            .await
            .expect("hide again");
        assert!(again.changed.is_empty(), "a was already hidden");
        let stale = hub
            .set_hidden_models(shows(&["a", "b"]), Some(mark.clone()), None)
            .await;
        assert!(matches!(stale, Err(PriceError::Changed(_))), "{stale:?}");
        assert_eq!(
            hub.usage_prices(true).await.expect("prices").hidden.len(),
            2,
            "nothing was shown"
        );

        // `b` alone is still the first hide's, so its Undo applies.
        let undone = hub
            .set_hidden_models(shows(&["b"]), Some(mark.clone()), None)
            .await
            .expect("undo b");
        assert_eq!(undone.changed.into_iter().collect::<Vec<_>>(), ["b"]);

        // Shown since: the Undo is refused, not repeated.
        let shown = hub
            .set_hidden_models(shows(&["b"]), Some(mark.clone()), None)
            .await;
        assert!(matches!(shown, Err(PriceError::Changed(_))));

        // The later hide's own Undo applies.
        hub.set_hidden_models(shows(&["a"]), again.mark, None)
            .await
            .expect("undo the later hide");

        // An Undo only shows.
        assert!(matches!(
            hub.set_hidden_models(hides(&["c"]), Some(mark), None).await,
            Err(PriceError::Invalid(_))
        ));
    }

    #[tokio::test]
    async fn a_hide_mark_survives_a_restart_and_an_unmarked_hide_has_none() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("meter.db");
        let hub = MeterHub::open(&path).await.expect("hub");
        let mark = hub
            .set_hidden_models(hides(&["a"]), None, None)
            .await
            .expect("hide")
            .mark;
        drop(hub);
        // A model hidden by a build that kept no mark.
        let pool = sqlx::SqlitePool::connect(&format!("sqlite://{}", path.display()))
            .await
            .expect("pool");
        sqlx::query("INSERT INTO meter_hidden_models (model, hidden_at) VALUES ('old', 'x')")
            .execute(&pool)
            .await
            .expect("insert");
        pool.close().await;
        let reopened = MeterHub::open(&path).await.expect("reopen");
        assert!(matches!(
            reopened
                .set_hidden_models(shows(&["old"]), mark.clone(), None)
                .await,
            Err(PriceError::Changed(_))
        ));
        reopened
            .set_hidden_models(shows(&["a"]), mark, None)
            .await
            .expect("the mark outlives the restart");
    }

    #[tokio::test]
    async fn hiding_a_merged_row_saves_nothing_once_its_members_changed() {
        let hub = MeterHub::in_memory().await.expect("hub");
        for model in ["x", "y", "z"] {
            record_model(&hub, model, model, 1.0).await;
        }
        hub.set_model_merges(merge(&[("x", Some("row")), ("y", Some("row"))]), None)
            .await
            .expect("merge");
        let seen = SeenRows::from([("row".to_owned(), vec!["x".to_owned(), "y".to_owned()])]);
        // Another device adds `z` before this one's hide lands.
        hub.set_model_merges(merge(&[("z", Some("row"))]), None)
            .await
            .expect("join");
        let stale = hub
            .set_hidden_models(hides(&["x", "y"]), None, Some(seen.clone()))
            .await;
        assert!(matches!(stale, Err(PriceError::Changed(_))), "{stale:?}");
        assert!(
            hub.usage_prices(true)
                .await
                .expect("prices")
                .hidden
                .is_empty(),
            "nothing was hidden"
        );

        let fresh = SeenRows::from([(
            " row ".to_owned(),
            vec!["z".to_owned(), " x".to_owned(), "y".to_owned()],
        )]);
        let saved = hub
            .set_hidden_models(hides(&["x", "y", "z"]), None, Some(fresh))
            .await
            .expect("hide the row as it is");
        assert_eq!(saved.changed.len(), 3);
        // A model seen on its own row that is in a merged row now is refused.
        hub.set_hidden_models(shows(&["x"]), None, None)
            .await
            .expect("show x");
        assert!(matches!(
            hub.set_hidden_models(hides(&["x"]), None, Some(SeenRows::new()))
                .await,
            Err(PriceError::Changed(_))
        ));
    }

    fn merge(pairs: &[(&str, Option<&str>)]) -> BTreeMap<String, Option<String>> {
        pairs
            .iter()
            .map(|(model, row)| ((*model).to_owned(), row.map(str::to_owned)))
            .collect()
    }

    fn ran(models: &[&str]) -> std::collections::BTreeSet<String> {
        models.iter().map(|model| (*model).to_owned()).collect()
    }

    #[test]
    fn a_row_needs_two_models_and_dissolves_below_that() {
        let none = ModelMerges::new();
        let one =
            plan_model_merges(&none, merge(&[("a", Some("Group"))]), &ran(&[])).expect("plan");
        assert!(one.is_empty(), "a row of one is not a row");

        let two = plan_model_merges(
            &none,
            merge(&[(" a ", Some(" Group ")), ("b", Some("Group"))]),
            &ran(&[]),
        )
        .expect("plan");
        assert_eq!(
            two,
            ModelMerges::from([
                ("a".to_owned(), "Group".to_owned()),
                ("b".to_owned(), "Group".to_owned()),
            ]),
            "ids and names are trimmed"
        );
        let left = plan_model_merges(&two, merge(&[("b", None)]), &ran(&[])).expect("plan");
        assert!(left.is_empty(), "taking one of two out dissolves the row");
    }

    #[test]
    fn a_model_named_like_a_row_joins_it() {
        let none = ModelMerges::new();
        let joined = plan_model_merges(
            &none,
            merge(&[("cliproxy/opus", Some("opus"))]),
            &ran(&["opus", "cliproxy/opus"]),
        )
        .expect("plan");
        assert_eq!(
            joined.get("opus").map(String::as_str),
            Some("opus"),
            "its turns would land in the row by name, so it is a member"
        );
        assert_eq!(joined.len(), 2);

        // A name no model ran under gains no member.
        let custom = plan_model_merges(
            &none,
            merge(&[("a", Some("Opus")), ("b", Some("Opus"))]),
            &ran(&["a", "b"]),
        )
        .expect("plan");
        assert_eq!(custom.len(), 2);
        assert!(!custom.contains_key("Opus"));

        // Renaming a row sets every member to the new name.
        let renamed = plan_model_merges(
            &joined,
            merge(&[
                ("opus", Some("Opus 5.5")),
                ("cliproxy/opus", Some("Opus 5.5")),
            ]),
            &ran(&["opus", "cliproxy/opus"]),
        )
        .expect("rename");
        assert!(renamed.values().all(|row| row == "Opus 5.5"));
        assert_eq!(renamed.len(), 2);
    }

    #[test]
    fn rows_do_not_chain_and_unknown_is_never_merged() {
        let current = ModelMerges::from([
            ("a".to_owned(), "Group".to_owned()),
            ("b".to_owned(), "Group".to_owned()),
        ]);
        let chained = plan_model_merges(
            &current,
            merge(&[("c", Some("a")), ("d", Some("a"))]),
            &ran(&["a", "b", "c", "d"]),
        );
        assert!(
            matches!(chained, Err(PriceError::Invalid(_))),
            "a row may not be named after a member of another row"
        );
        // A row named after its own member is fine.
        let own = plan_model_merges(
            &current,
            merge(&[("a", Some("a")), ("b", Some("a")), ("c", Some("a"))]),
            &ran(&["a", "b", "c"]),
        )
        .expect("plan");
        assert!(own.values().all(|row| row == "a"));

        for changes in [
            merge(&[("unknown", Some("Group"))]),
            merge(&[("c", Some("unknown")), ("d", Some("unknown"))]),
            merge(&[("  ", Some("Group"))]),
            merge(&[("c", Some(" "))]),
        ] {
            assert!(matches!(
                plan_model_merges(&current, changes, &ran(&[])),
                Err(PriceError::Invalid(_))
            ));
        }
    }

    /// Records one finished turn on `model`.
    async fn record_model(hub: &MeterHub, run: &str, model: &str, tps: f64) {
        let mut meter = crate::TurnMeter::new(at(0));
        meter.add_usage(&rein_protocol::Usage {
            input_tokens: 1_000,
            output_tokens: 100,
            cost_micros: 5_000,
            ..rein_protocol::Usage::default()
        });
        let mut turn = meter.finish(
            at(10),
            rein_protocol::TurnStatus::Completed,
            &hub.prices(),
            model,
        );
        turn.tps = Some(tps);
        hub.record_turn(
            TurnContext {
                run_id: Some(run.to_owned()),
                model: Some(model.into()),
                harness: Some("claude-code".into()),
                ..TurnContext::default()
            },
            &turn,
        )
        .await
        .expect("record");
    }

    fn change(before: Option<&str>, after: Option<&str>) -> ModelMergeChange {
        ModelMergeChange {
            before: before.map(str::to_owned),
            after: after.map(str::to_owned),
        }
    }

    /// The Undo of a change, as the page builds it: every model back to its
    /// old row, on condition every row it touches still holds what the
    /// change left in it.
    fn undo_of(
        delta: &MergeDelta,
        after: &ModelMerges,
    ) -> (BTreeMap<String, Option<String>>, Option<SeenRows>) {
        let changes = delta
            .iter()
            .map(|(model, change)| (model.clone(), change.before.clone()))
            .collect();
        let seen = delta
            .values()
            .flat_map(|change| [change.before.clone(), change.after.clone()])
            .flatten()
            .map(|row| {
                let members = row_members(after, &row);
                (row, members)
            })
            .collect();
        (changes, Some(seen))
    }

    fn seen(rows: &[(&str, &[&str])]) -> Option<SeenRows> {
        Some(
            rows.iter()
                .map(|(row, members)| {
                    (
                        (*row).to_owned(),
                        members.iter().map(|model| (*model).to_owned()).collect(),
                    )
                })
                .collect(),
        )
    }

    #[tokio::test]
    async fn a_change_reports_exactly_what_it_did_and_its_undo_leaves_other_rows() {
        let hub = MeterHub::in_memory().await.expect("hub");
        record_model(&hub, "r1", "a", 1.0).await;
        // Another device's row, which this change must not touch.
        hub.set_model_merges(merge(&[("c", Some("C")), ("d", Some("C"))]), None)
            .await
            .expect("other row");
        let (after, delta) = hub
            // A conditional change names the namesake it means to join.
            .set_model_merges(
                merge(&[("a", Some("a")), ("b", Some("a"))]),
                seen(&[("a", &[])]),
            )
            .await
            .expect("merge");
        // The namesake joined by the rules is part of what changed.
        assert_eq!(
            delta,
            MergeDelta::from([
                ("a".to_owned(), change(None, Some("a"))),
                ("b".to_owned(), change(None, Some("a"))),
            ])
        );
        let (undo, condition) = undo_of(&delta, &after.merged);
        let (undone, _) = hub.set_model_merges(undo, condition).await.expect("undo");
        assert_eq!(
            undone.merged,
            ModelMerges::from([
                ("c".to_owned(), "C".to_owned()),
                ("d".to_owned(), "C".to_owned()),
            ]),
            "only what the change did is undone"
        );
    }

    #[tokio::test]
    async fn an_undo_never_drops_a_member_another_device_added() {
        let hub = MeterHub::in_memory().await.expect("hub");
        let (after, delta) = hub
            .set_model_merges(
                merge(&[("a", Some("X")), ("b", Some("X"))]),
                seen(&[("X", &[])]),
            )
            .await
            .expect("A merges a and b");
        let (undo, condition) = undo_of(&delta, &after.merged);
        // B adds c to the row while A's Undo is on offer.
        hub.set_model_merges(merge(&[("c", Some("X"))]), seen(&[("X", &["a", "b"])]))
            .await
            .expect("B adds c");
        assert!(matches!(
            hub.set_model_merges(undo, condition).await,
            Err(PriceError::Changed(_))
        ));
        let prices = hub.usage_prices(true).await.expect("prices");
        assert_eq!(
            prices.merged.len(),
            3,
            "c stays in the row; nothing was saved"
        );
    }

    #[tokio::test]
    async fn an_undo_does_exactly_its_inverse_even_when_a_namesake_starts_running() {
        let hub = MeterHub::in_memory().await.expect("hub");
        hub.set_model_merges(merge(&[("a", Some("X")), ("b", Some("X"))]), None)
            .await
            .expect("row X, named after no model");
        let (after, delta) = hub
            .set_model_merges(
                merge(&[("a", None), ("b", None)]),
                seen(&[("X", &["a", "b"])]),
            )
            .await
            .expect("unmerge");
        let (undo, condition) = undo_of(&delta, &after.merged);
        // A model called X runs for the first time before the Undo.
        record_model(&hub, "r1", "X", 1.0).await;
        assert!(matches!(
            hub.set_model_merges(undo, condition).await,
            Err(PriceError::Changed(_))
        ));
        assert!(
            hub.usage_prices(true)
                .await
                .expect("prices")
                .merged
                .is_empty(),
            "the Undo did not merge X in"
        );
        // Unconditional, the rules still put a namesake in its row.
        let (joined, _) = hub
            .set_model_merges(merge(&[("a", Some("X")), ("b", Some("X"))]), None)
            .await
            .expect("plain merge");
        assert_eq!(joined.merged.len(), 3);
    }

    #[tokio::test]
    async fn a_stale_view_is_told_so_before_any_rule() {
        let hub = MeterHub::in_memory().await.expect("hub");
        // Another device made row b of b and c.
        hub.set_model_merges(merge(&[("b", Some("b")), ("c", Some("b"))]), None)
            .await
            .expect("other row");
        // This page saw a and b on their own; the plan would also break the
        // chain rule (b is a row's name), but the stale view comes first.
        let stale = hub
            .set_model_merges(
                merge(&[("a", Some("X")), ("b", Some("X"))]),
                seen(&[("X", &[])]),
            )
            .await;
        assert!(matches!(stale, Err(PriceError::Changed(_))), "{stale:?}");
    }

    #[tokio::test]
    async fn a_change_built_from_rows_that_changed_saves_nothing() {
        let hub = MeterHub::in_memory().await.expect("hub");
        hub.set_model_merges(merge(&[("a", Some("X")), ("b", Some("X"))]), None)
            .await
            .expect("row");
        hub.set_model_merges(merge(&[("c", Some("X"))]), None)
            .await
            .expect("another device adds c");

        // A rename built from the two members the sender saw.
        let stale = hub
            .set_model_merges(
                merge(&[("a", Some("Y")), ("b", Some("Y"))]),
                seen(&[("X", &["a", "b"]), ("Y", &[])]),
            )
            .await;
        assert!(matches!(stale, Err(PriceError::Changed(_))));

        // A model the sender saw on its own was merged elsewhere meanwhile.
        hub.set_model_merges(merge(&[("d", Some("Z")), ("e", Some("Z"))]), None)
            .await
            .expect("other row");
        let moved = hub
            .set_model_merges(
                merge(&[("d", Some("W")), ("f", Some("W"))]),
                seen(&[("W", &[])]),
            )
            .await;
        assert!(matches!(moved, Err(PriceError::Changed(_))));

        // Built from what is there, the same rename goes through.
        let (renamed, _) = hub
            .set_model_merges(
                merge(&[("a", Some("Y")), ("b", Some("Y")), ("c", Some("Y"))]),
                seen(&[("X", &["a", "b", "c"]), ("Y", &[])]),
            )
            .await
            .expect("rename");
        assert_eq!(renamed.merged.get("c").map(String::as_str), Some("Y"));

        // A change that would empty a row through a member it did not name
        // is refused too: removing a and b from Y would dissolve c's row.
        hub.set_model_merges(merge(&[("a", None)]), None)
            .await
            .expect("a leaves");
        let dissolve = hub
            .set_model_merges(merge(&[("b", None)]), seen(&[("Y", &["b", "c"])]))
            .await;
        assert!(matches!(dissolve, Err(PriceError::Changed(_))));
    }

    #[tokio::test]
    async fn a_model_that_first_runs_under_a_rows_name_is_a_member() {
        let hub = MeterHub::in_memory().await.expect("hub");
        record_model(&hub, "r1", "cliproxy/opus", 10.0).await;
        record_model(&hub, "r2", "opencode/opus", 20.0).await;
        hub.set_model_merges(
            merge(&[
                ("cliproxy/opus", Some("opus")),
                ("opencode/opus", Some("opus")),
            ]),
            None,
        )
        .await
        .expect("merge");
        // `opus` itself runs only now.
        record_model(&hub, "r3", "opus", 30.0).await;

        let prices = hub.usage_prices(true).await.expect("prices");
        assert_eq!(prices.merged.get("opus").map(String::as_str), Some("opus"));
        assert_eq!(prices.merged.len(), 3);
        let report = hub
            .report(ReportQuery {
                scope: UsageScope::Global,
                scope_id: None,
                range: Default::default(),
                group_by: UsageGroupBy::Model,
                bucket: None,
                series_group_by: None,
                include_children: false,
                merge_models: true,
            })
            .await
            .expect("report");
        assert_eq!(report.groups.len(), 1);
        assert_eq!(report.groups[0].totals.turns, 3);
        assert_eq!(report.merged, prices.merged, "the report lists it too");

        // Taking the other two out leaves `opus` on its own.
        let (left, _) = hub
            .set_model_merges(
                merge(&[("cliproxy/opus", None), ("opencode/opus", None)]),
                None,
            )
            .await
            .expect("unmerge");
        assert!(left.merged.is_empty());
    }

    #[tokio::test]
    async fn merges_survive_a_restart_and_only_the_usage_report_merges() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("meter.db");
        let hub = MeterHub::open(&path).await.expect("hub");
        for (index, (model, tps)) in [("opus", 10.0), ("cliproxy/opus", 30.0), ("gpt", 5.0)]
            .into_iter()
            .enumerate()
        {
            record_model(&hub, &format!("run_{index}"), model, tps).await;
        }

        let (saved, _) = hub
            .set_model_merges(merge(&[("cliproxy/opus", Some("opus"))]), None)
            .await
            .expect("merge");
        assert_eq!(
            saved.merged,
            ModelMerges::from([
                ("cliproxy/opus".to_owned(), "opus".to_owned()),
                ("opus".to_owned(), "opus".to_owned()),
            ])
        );

        let mut query = ReportQuery {
            scope: UsageScope::Global,
            scope_id: None,
            range: Default::default(),
            group_by: UsageGroupBy::Model,
            bucket: None,
            series_group_by: None,
            include_children: false,
            merge_models: true,
        };
        let merged = hub.report(query.clone()).await.expect("report");
        let keys: Vec<&str> = merged
            .groups
            .iter()
            .map(|group| group.key.as_str())
            .collect();
        assert_eq!(keys, ["gpt", "opus"]);
        assert_eq!(merged.groups[1].totals.turns, 2);
        assert_eq!(merged.groups[1].totals.tps, 20.0);
        assert_eq!(merged.totals.cost_micros, 15_000, "merging is only a view");
        query.merge_models = false;
        let plain = hub.report(query).await.expect("report");
        assert_eq!(plain.groups.len(), 3, "other reports keep exact ids");
        assert_eq!(plain.totals, merged.totals);
        assert_eq!(
            hub.global_report(UsageGroupBy::Model)
                .await
                .expect("report")
                .groups
                .len(),
            3
        );

        let reopened = MeterHub::open(&path).await.expect("reopen");
        let prices = reopened.usage_prices(true).await.expect("prices");
        assert_eq!(prices.merged.len(), 2, "merges are kept across a restart");
        let (unmerged, _) = reopened
            .set_model_merges(merge(&[("cliproxy/opus", None)]), None)
            .await
            .expect("unmerge");
        assert!(
            unmerged.merged.is_empty(),
            "the row left with one model is dissolved"
        );
    }

    #[tokio::test]
    async fn a_price_out_of_range_saves_nothing() {
        let hub = MeterHub::in_memory().await.expect("hub");
        let mut changes = BTreeMap::new();
        changes.insert(
            "a".to_owned(),
            Some(ModelPriceOverride {
                input_per_million: 1,
                output_per_million: 1,
                ..ModelPriceOverride::default()
            }),
        );
        changes.insert(
            "b".to_owned(),
            Some(ModelPriceOverride {
                input_per_million: MAX_PRICE_PER_MILLION + 1,
                output_per_million: 1,
                ..ModelPriceOverride::default()
            }),
        );
        assert!(matches!(
            hub.set_usage_prices(changes).await,
            Err(PriceError::Invalid(_))
        ));
        let mut blank = BTreeMap::new();
        blank.insert("  ".to_owned(), None);
        assert!(matches!(
            hub.set_usage_prices(blank).await,
            Err(PriceError::Invalid(_))
        ));
        assert!(
            hub.usage_prices(true)
                .await
                .expect("prices")
                .overrides
                .is_empty()
        );
    }

    #[tokio::test]
    async fn a_turn_recorded_under_a_custom_price_gets_its_own_cost_back_on_reset() {
        let hub = MeterHub::in_memory().await.expect("hub");
        let mut free = BTreeMap::new();
        free.insert(
            "claude-sonnet-5-5".to_owned(),
            Some(ModelPriceOverride::default()),
        );
        hub.set_usage_prices(free).await.expect("save");
        let mut meter = crate::TurnMeter::new(at(0));
        meter.add_usage(&rein_protocol::Usage {
            input_tokens: 1_000,
            output_tokens: 100,
            cost_micros: 7_000,
            ..rein_protocol::Usage::default()
        });
        let turn = meter.finish(
            at(10),
            rein_protocol::TurnStatus::Completed,
            &hub.prices(),
            "claude-sonnet-5-5",
        );
        assert_eq!(
            turn.cost_micros, 0,
            "the custom price is what the thread shows"
        );
        assert_eq!(
            turn.baseline.cost_micros, 7_000,
            "the harness's figure is kept"
        );
        hub.record_turn(
            TurnContext {
                model: Some("claude-sonnet-5-5".into()),
                ..TurnContext::default()
            },
            &turn,
        )
        .await
        .expect("record");
        let priced = hub
            .global_report(UsageGroupBy::Model)
            .await
            .expect("report");
        assert_eq!(priced.totals.cost_micros, 0);

        let mut reset = BTreeMap::new();
        reset.insert("claude-sonnet-5-5".to_owned(), None);
        hub.set_usage_prices(reset).await.expect("reset");
        let restored = hub
            .global_report(UsageGroupBy::Model)
            .await
            .expect("report");
        assert_eq!(restored.totals.cost_micros, 7_000);
    }

    fn sample_proxy_row() -> UsageRow {
        UsageRow {
            row_id: "proxy_sample".into(),
            thread_id: None,
            parent_thread_id: None,
            run_id: None,
            workspace: None,
            machine: Some("atlas".into()),
            account: None,
            harness: None,
            model: None,
            provider: None,
            credential: None,
            source: UsageProvenance::ProxyReported,
            correlation_id: Some("call_1".into()),
            tokens_in: 0,
            tokens_out: 0,
            tokens_cached_read: 0,
            tokens_cached_creation: 0,
            cost_micros: 0,
            cost_source: rein_protocol::CostSource::Unknown,
            price_table: None,
            ttft_ms: None,
            tps: None,
            generation_ms: 0,
            wall_ms: 0,
            started_at: at(0),
            completed_at: at(1),
            ts: at(1),
            raw: None,
            deduped: false,
            synced: false,
        }
    }

    #[tokio::test]
    async fn a_proxy_row_is_repriced_on_the_input_it_was_stored_with() {
        let hub = MeterHub::in_memory().await.expect("hub");
        let mut row = sample_proxy_row();
        row.model = Some("team/model-x".into());
        row.tokens_in = 0;
        row.tokens_out = 1_000_000;
        hub.record_proxy_row(row).await.expect("row");
        let mut changes = BTreeMap::new();
        changes.insert(
            "team/model-x".to_owned(),
            Some(ModelPriceOverride {
                input_per_million: 1_000_000,
                output_per_million: 0,
                cache_read_per_million: None,
                cache_write_per_million: None,
            }),
        );
        hub.set_usage_prices(changes).await.expect("save");
        let report = hub
            .global_report(UsageGroupBy::Model)
            .await
            .expect("report");
        // Three input tokens per output token, at $1 per million input.
        assert_eq!(report.totals.cost_micros, 3_000_000);
        assert_eq!(report.totals.input_tokens, 0, "the estimate is not a count");
    }

    #[test]
    fn cache_writes_a_harness_reports_are_priced_at_the_write_rate() {
        let mut overrides = BTreeMap::new();
        overrides.insert(
            "m".to_owned(),
            ModelPriceOverride {
                input_per_million: 1_000_000,
                output_per_million: 0,
                cache_read_per_million: None,
                cache_write_per_million: Some(0),
            },
        );
        let prices = PriceTable::builtin().with_custom(&overrides);
        let mut meter = crate::TurnMeter::new(at(0));
        meter.add_usage(&rein_protocol::Usage {
            input_tokens: 10_000,
            cache_write_tokens: 4_000,
            ..rein_protocol::Usage::default()
        });
        let turn = meter.finish(at(1), rein_protocol::TurnStatus::Completed, &prices, "m");
        assert_eq!(turn.cached_creation_tokens, 4_000);
        // Only the 6,000 uncached input tokens cost anything.
        assert_eq!(turn.cost_micros, 6_000);
    }
}
