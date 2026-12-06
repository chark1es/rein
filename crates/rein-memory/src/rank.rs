//! The one ranking formula (PLAN §1.6, without the semantic term until
//! Phase 3).
//!
//! A retrieval list (BM25 today, BM25 and cosine fused later) gives each
//! candidate a reciprocal-rank base. A bounded multiplicative prior then
//! nudges it by what the person and the evidence say about the memory.
//!
//! **How often a memory was injected or read never raises its rank**: an
//! irrelevant note that keeps getting injected must not feed on itself. Only
//! explicit usefulness feedback counts, through a Wilson lower bound so one
//! vote does not swing it.

use chrono::{DateTime, Utc};
use rein_protocol::{MemoryScopeKind, MemoryVerification};

/// Reciprocal-rank fusion constant.
pub const RRF_K: f64 = 60.0;
/// Boost for a pinned memory.
pub const W_PINNED: f64 = 0.25;
/// Per step of importance away from 3.
pub const W_IMPORTANCE: f64 = 0.10;
/// Boost for a verified or person-stated memory.
pub const W_VERIFIED: f64 = 0.15;
/// Penalty for a disputed memory.
pub const W_DISPUTED: f64 = 0.20;
/// For the person's priority, normalised to 0..1.
pub const W_PRIORITY: f64 = 0.10;
/// For a narrower scope (thread over project over global).
pub const W_SCOPE: f64 = 0.10;
/// For recency.
pub const W_RECENCY: f64 = 0.15;
/// Recency half-life in days.
pub const RECENCY_HALF_LIFE_DAYS: f64 = 45.0;
/// For usefulness feedback.
pub const W_USEFULNESS: f64 = 0.10;

/// What the prior reads about one memory.
#[derive(Clone, Debug)]
pub struct Signals {
    /// Pinned.
    pub pinned: bool,
    /// 1 to 5.
    pub importance: u8,
    /// 0 to 10.
    pub priority: u8,
    /// Verification state.
    pub verification: MemoryVerification,
    /// Scope kind.
    pub scope: MemoryScopeKind,
    /// Last change.
    pub updated_at: DateTime<Utc>,
    /// Useful votes.
    pub useful: u32,
    /// Not-useful votes.
    pub not_useful: u32,
    /// Injection count: carried only so a test can prove it is ignored.
    pub injected: u32,
}

/// The reciprocal-rank base for a 0-based position in one ranked list.
pub fn rrf(position: usize) -> f64 {
    1.0 / (RRF_K + position as f64 + 1.0)
}

/// How specific a scope is, 0..1.
pub fn scope_specificity(scope: MemoryScopeKind) -> f64 {
    match scope {
        MemoryScopeKind::Thread => 1.0,
        MemoryScopeKind::Project => 0.66,
        MemoryScopeKind::Machine => 0.5,
        MemoryScopeKind::Global => 0.0,
    }
}

/// Exponential recency, 1 for now, 0.5 one half-life ago.
pub fn recency(updated_at: DateTime<Utc>, now: DateTime<Utc>) -> f64 {
    let days = (now - updated_at).num_seconds().max(0) as f64 / 86_400.0;
    0.5_f64.powf(days / RECENCY_HALF_LIFE_DAYS)
}

/// The Wilson score lower bound of useful / (useful + not useful), z = 1.96.
pub fn usefulness(useful: u32, not_useful: u32) -> f64 {
    let n = f64::from(useful) + f64::from(not_useful);
    if n == 0.0 {
        return 0.0;
    }
    let z = 1.96_f64;
    let p = f64::from(useful) / n;
    let denominator = 1.0 + z * z / n;
    let centre = p + z * z / (2.0 * n);
    let margin = z * ((p * (1.0 - p) + z * z / (4.0 * n)) / n).sqrt();
    ((centre - margin) / denominator).max(0.0)
}

/// The multiplicative prior, `1 + Σ wᵢ·xᵢ`, never below 0.1.
pub fn prior(signals: &Signals, now: DateTime<Utc>) -> f64 {
    let verified = matches!(
        signals.verification,
        MemoryVerification::Verified | MemoryVerification::UserStated
    );
    let disputed = signals.verification == MemoryVerification::Disputed;
    let value = 1.0
        + W_PINNED * f64::from(u8::from(signals.pinned))
        + W_IMPORTANCE * (f64::from(signals.importance) - 3.0)
        + W_VERIFIED * f64::from(u8::from(verified))
        - W_DISPUTED * f64::from(u8::from(disputed))
        + W_PRIORITY * (f64::from(signals.priority.min(10)) / 10.0)
        + W_SCOPE * scope_specificity(signals.scope)
        + W_RECENCY * recency(signals.updated_at, now)
        + W_USEFULNESS * usefulness(signals.useful, signals.not_useful);
    value.max(0.1)
}

/// The final score of a candidate at `position` in the keyword list.
pub fn score(position: usize, signals: &Signals, now: DateTime<Utc>) -> f64 {
    rrf(position) * prior(signals, now)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base(now: DateTime<Utc>) -> Signals {
        Signals {
            pinned: false,
            importance: 3,
            priority: 0,
            verification: MemoryVerification::Unverified,
            scope: MemoryScopeKind::Project,
            updated_at: now,
            useful: 0,
            not_useful: 0,
            injected: 0,
        }
    }

    #[test]
    fn a_better_keyword_match_wins_between_equal_memories() {
        let now = Utc::now();
        assert!(score(0, &base(now), now) > score(1, &base(now), now));
    }

    #[test]
    fn pinned_verified_and_important_rank_higher() {
        let now = Utc::now();
        let plain = score(0, &base(now), now);
        let pinned = score(
            0,
            &Signals {
                pinned: true,
                ..base(now)
            },
            now,
        );
        let verified = score(
            0,
            &Signals {
                verification: MemoryVerification::Verified,
                ..base(now)
            },
            now,
        );
        let important = score(
            0,
            &Signals {
                importance: 5,
                ..base(now)
            },
            now,
        );
        assert!(pinned > plain && verified > plain && important > plain);
        assert!(pinned > verified, "pinning outweighs verification");
    }

    #[test]
    fn disputed_and_stale_rank_lower() {
        let now = Utc::now();
        let plain = score(0, &base(now), now);
        let disputed = score(
            0,
            &Signals {
                verification: MemoryVerification::Disputed,
                ..base(now)
            },
            now,
        );
        let stale = score(
            0,
            &Signals {
                updated_at: now - chrono::TimeDelta::days(180),
                ..base(now)
            },
            now,
        );
        assert!(disputed < plain);
        assert!(stale < plain);
    }

    #[test]
    fn injection_count_never_raises_rank() {
        let now = Utc::now();
        let quiet = score(0, &base(now), now);
        let loud = score(
            0,
            &Signals {
                injected: 10_000,
                ..base(now)
            },
            now,
        );
        assert_eq!(quiet, loud);
    }

    #[test]
    fn the_prior_is_bounded_so_a_much_better_match_still_wins() {
        let now = Utc::now();
        let best_prior = Signals {
            pinned: true,
            importance: 5,
            priority: 10,
            verification: MemoryVerification::Verified,
            scope: MemoryScopeKind::Thread,
            useful: 50,
            ..base(now)
        };
        // A maxed-out memory far down the list does not beat the top hit.
        assert!(score(0, &base(now), now) > score(60, &best_prior, now));
    }

    #[test]
    fn usefulness_needs_more_than_one_vote() {
        assert_eq!(usefulness(0, 0), 0.0);
        assert!(usefulness(1, 0) < usefulness(20, 0));
        assert!(usefulness(10, 10) < usefulness(18, 2));
    }

    #[test]
    fn narrower_scopes_rank_higher() {
        let now = Utc::now();
        let global = score(
            0,
            &Signals {
                scope: MemoryScopeKind::Global,
                ..base(now)
            },
            now,
        );
        let thread = score(
            0,
            &Signals {
                scope: MemoryScopeKind::Thread,
                ..base(now)
            },
            now,
        );
        assert!(thread > global);
    }
}
