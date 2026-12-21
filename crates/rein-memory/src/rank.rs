//! The ranking formula (ADR-241, DESIGN §3.5).
//!
//! Three candidate lists (anchors, words, trigrams) are fused by reciprocal
//! rank, `Σ wᵢ / (k + rankᵢ)` with k = 20. A bounded **multiplicative**
//! prior then scales the fused relevance: an additive prior lets a pinned,
//! unrelated note outrank the right answer (council B's worked example),
//! a multiplicative one only reorders notes that are about equally relevant.
//!
//! The prior reads what the person decided (pinned, accepted or written by
//! them), the scope, recency, and two cautions (an agent note nobody ever
//! used, a note written after reading outside content). Importance,
//! priority, verification and usefulness votes are frozen (ADR-240) and not
//! read. **How often a memory was injected or read never raises its rank**:
//! an irrelevant note that keeps getting injected must not feed on itself.

use chrono::{DateTime, Utc};
use rein_protocol::MemoryScopeKind;

/// Reciprocal-rank fusion constant.
pub const RRF_K: f64 = 20.0;
/// Weight of the anchor list.
pub const W_ANCHORS: f64 = 1.5;
/// Weight of the word list.
pub const W_WORDS: f64 = 1.0;
/// Weight of the trigram list.
pub const W_TRIGRAMS: f64 = 0.6;

/// Boost for a pinned memory.
pub const P_PINNED: f64 = 0.25;
/// Boost for a note the person wrote or accepted.
pub const P_PERSON: f64 = 0.15;
/// Boost for a project note.
pub const P_PROJECT: f64 = 0.15;
/// Boost for recency, at most.
pub const P_RECENCY: f64 = 0.15;
/// Recency half-life in days.
pub const RECENCY_HALF_LIFE_DAYS: f64 = 60.0;
/// Penalty for an agent note nobody accepted or used.
pub const P_UNUSED_AGENT: f64 = 0.15;
/// Penalty for a note written after the agent read outside content.
pub const P_EXTERNAL: f64 = 0.10;
/// The prior never goes below this.
pub const PRIOR_FLOOR: f64 = 0.1;

/// What the prior reads about one memory.
#[derive(Clone, Debug)]
pub struct Signals {
    /// Pinned.
    pub pinned: bool,
    /// Written by the person (`user_authored`, `user_requested`).
    pub by_person: bool,
    /// The person accepted or edited it.
    pub accepted: bool,
    /// Scope kind.
    pub scope: MemoryScopeKind,
    /// Last change.
    pub updated_at: DateTime<Utc>,
    /// Last day it was used (synced).
    pub last_used_at: Option<DateTime<Utc>>,
    /// Written in a turn that saw external content.
    pub external_ctx: bool,
    /// Injection count: carried only so a test can prove it is ignored.
    pub injected: u32,
}

/// One list's contribution for a 1-based `rank` at weight `weight`.
pub fn rrf(weight: f64, rank: usize) -> f64 {
    weight / (RRF_K + rank as f64)
}

/// Exponential recency of `at`: 1 now, 0.5 one half-life ago.
pub fn recency(at: DateTime<Utc>, now: DateTime<Utc>) -> f64 {
    let days = (now - at).num_seconds().max(0) as f64 / 86_400.0;
    0.5_f64.powf(days / RECENCY_HALF_LIFE_DAYS)
}

/// The multiplicative prior, never below [`PRIOR_FLOOR`].
pub fn prior(signals: &Signals, now: DateTime<Utc>) -> f64 {
    let flag = |value: bool| f64::from(u8::from(value));
    let latest = signals
        .last_used_at
        .map_or(signals.updated_at, |used| used.max(signals.updated_at));
    let unused_agent = !signals.by_person && !signals.accepted && signals.last_used_at.is_none();
    let value = 1.0
        + P_PINNED * flag(signals.pinned)
        + P_PERSON * flag(signals.by_person || signals.accepted)
        + P_PROJECT * flag(signals.scope == MemoryScopeKind::Project)
        + P_RECENCY * recency(latest, now)
        - P_UNUSED_AGENT * flag(unused_agent)
        - P_EXTERNAL * flag(signals.external_ctx);
    value.max(PRIOR_FLOOR)
}

/// Inverse document frequency, BM25's form: `ln(1 + (N − df + 0.5)/(df + 0.5))`.
/// Always positive, even for a term in every note.
pub fn idf(n: u32, df: u32) -> f64 {
    let n = f64::from(n);
    let df = f64::from(df.min(n as u32));
    (1.0 + (n - df + 0.5) / (df + 0.5)).ln()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base(now: DateTime<Utc>) -> Signals {
        Signals {
            pinned: false,
            by_person: false,
            accepted: false,
            scope: MemoryScopeKind::Project,
            updated_at: now,
            last_used_at: Some(now),
            external_ctx: false,
            injected: 0,
        }
    }

    #[test]
    fn a_better_rank_wins_between_equal_memories() {
        assert!(rrf(W_WORDS, 1) > rrf(W_WORDS, 2));
        assert!(rrf(W_ANCHORS, 1) > rrf(W_WORDS, 1));
    }

    #[test]
    fn the_person_pins_and_project_scope_raise_the_prior() {
        let now = Utc::now();
        let plain = prior(&base(now), now);
        let pinned = prior(
            &Signals {
                pinned: true,
                ..base(now)
            },
            now,
        );
        let accepted = prior(
            &Signals {
                accepted: true,
                ..base(now)
            },
            now,
        );
        let global = prior(
            &Signals {
                scope: MemoryScopeKind::Global,
                ..base(now)
            },
            now,
        );
        assert!(pinned > accepted && accepted > plain && plain > global);
    }

    #[test]
    fn unused_agent_notes_external_ones_and_stale_ones_rank_lower() {
        let now = Utc::now();
        let plain = prior(&base(now), now);
        let unused = prior(
            &Signals {
                last_used_at: None,
                ..base(now)
            },
            now,
        );
        let external = prior(
            &Signals {
                external_ctx: true,
                ..base(now)
            },
            now,
        );
        let old = now - chrono::TimeDelta::days(180);
        let stale = prior(
            &Signals {
                updated_at: old,
                last_used_at: Some(old),
                ..base(now)
            },
            now,
        );
        assert!(unused < plain && external < plain && stale < plain);
        // Used yesterday counts as recent even if written long ago.
        let used = prior(
            &Signals {
                updated_at: old,
                last_used_at: Some(now),
                ..base(now)
            },
            now,
        );
        assert!((used - plain).abs() < 1e-9);
    }

    #[test]
    fn injection_count_never_raises_rank() {
        let now = Utc::now();
        let quiet = prior(&base(now), now);
        let loud = prior(
            &Signals {
                injected: 10_000,
                ..base(now)
            },
            now,
        );
        assert_eq!(quiet, loud);
    }

    #[test]
    fn the_prior_is_bounded_so_a_note_in_more_lists_wins() {
        let now = Utc::now();
        let best = Signals {
            pinned: true,
            by_person: true,
            ..base(now)
        };
        let worst = Signals {
            scope: MemoryScopeKind::Global,
            last_used_at: None,
            external_ctx: true,
            updated_at: now - chrono::TimeDelta::days(400),
            ..base(now)
        };
        // A plain note hit by the anchor and word lists beats a maxed-out one
        // the word list found lower down.
        let strong = (rrf(W_ANCHORS, 1) + rrf(W_WORDS, 1)) * prior(&worst, now);
        let weak = rrf(W_WORDS, 2) * prior(&best, now);
        assert!(strong > weak, "{strong} vs {weak}");
        assert!(prior(&worst, now) >= PRIOR_FLOOR);
    }

    #[test]
    fn idf_follows_bm25() {
        // N = 5, df = 1: ln(1 + 4.5 / 1.5) = ln 4.
        assert!((idf(5, 1) - 4.0_f64.ln()).abs() < 1e-12);
        assert!(idf(5, 5) > 0.0);
        assert!(idf(100, 1) > idf(100, 10));
        assert!(idf(0, 0) >= 0.0);
    }
}
