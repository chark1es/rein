//! Token estimates and tier packing.
//!
//! The estimate is deliberately conservative: four bytes of UTF-8 per token
//! rounded up, which over-counts English and CJK alike, so a packed tier never
//! costs more than its budget says.

/// Most items the relevant tier sends with one prompt (ADR-241).
pub const RELEVANT_MAX_ITEMS: usize = 5;
/// Most tokens the relevant tier sends with one prompt, before the 5 %
/// window clamp (ADR-241).
pub const RELEVANT_MAX_TOKENS: u32 = 1_000;
/// Most notes in the title index (DL-24).
pub const INDEX_MAX_ITEMS: usize = 20;
/// Most tokens the title index costs (DL-24).
pub const INDEX_MAX_TOKENS: u32 = 300;
/// The project share of the core budget, in percent; global notes get the
/// rest, and either share's unused part spills over to the other.
pub const CORE_PROJECT_SHARE_PERCENT: u32 = 55;

/// Estimated tokens in `text`.
pub fn estimate_tokens(text: &str) -> u32 {
    let bytes = text.len();
    u32::try_from(bytes.div_ceil(4)).unwrap_or(u32::MAX)
}

/// Clamps a tier budget to 5% of the model's context window when the harness
/// reported one; whichever is lower wins.
pub fn clamp_to_window(budget: u32, window: Option<u64>) -> u32 {
    match window {
        Some(window) if window > 0 => {
            let cap = u32::try_from(window / 20).unwrap_or(u32::MAX);
            budget.min(cap)
        }
        _ => budget,
    }
}

/// Takes items in order while they fit in `budget` tokens.
///
/// An item that does not fit is skipped, not truncated, and a later smaller
/// item may still fit: a note cut in half could say the opposite of itself.
pub fn pack<T>(items: Vec<T>, budget: u32, cost: impl Fn(&T) -> u32) -> Vec<T> {
    let mut used: u32 = 0;
    let mut packed = Vec::new();
    for item in items {
        let tokens = cost(&item);
        if used.saturating_add(tokens) <= budget {
            used += tokens;
            packed.push(item);
        }
    }
    packed
}

/// Packs the core tier: project notes into their 55 % share, global notes
/// into theirs, then what either left unused goes to the other's remaining
/// notes. The packed items keep their input order (pinned first, then
/// project before global, then recency).
pub fn pack_core<T>(
    items: Vec<T>,
    budget: u32,
    cost: impl Fn(&T) -> u32,
    is_project: impl Fn(&T) -> bool,
) -> Vec<T> {
    let project_share =
        u32::try_from(u64::from(budget) * u64::from(CORE_PROJECT_SHARE_PERCENT) / 100)
            .unwrap_or(budget);
    let global_share = budget - project_share;
    let mut used = [0u32; 2];
    let shares = [project_share, global_share];
    let mut taken = vec![false; items.len()];
    // First pass: each note inside its own scope's share.
    for (index, item) in items.iter().enumerate() {
        let side = usize::from(!is_project(item));
        let tokens = cost(item);
        if used[side].saturating_add(tokens) <= shares[side] {
            used[side] += tokens;
            taken[index] = true;
        }
    }
    // Second pass: what is left over, in order, from either share.
    let mut spare = budget.saturating_sub(used[0] + used[1]);
    for (index, item) in items.iter().enumerate() {
        if taken[index] {
            continue;
        }
        let tokens = cost(item);
        if tokens <= spare {
            spare -= tokens;
            taken[index] = true;
        }
    }
    items
        .into_iter()
        .zip(taken)
        .filter_map(|(item, taken)| taken.then_some(item))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn estimates_round_up_on_bytes() {
        assert_eq!(estimate_tokens(""), 0);
        assert_eq!(estimate_tokens("abc"), 1);
        assert_eq!(estimate_tokens("abcde"), 2);
        // Three bytes per CJK character: never under-counted.
        assert_eq!(estimate_tokens("配置"), 2);
    }

    #[test]
    fn packing_skips_what_does_not_fit_without_truncating() {
        let packed = pack(vec![60, 50, 30, 10], 100, |cost| *cost);
        assert_eq!(packed, vec![60, 30, 10]);
        assert!(pack(vec![200], 100, |cost| *cost).is_empty());
    }

    #[test]
    fn core_splits_project_and_global_and_spills_what_is_unused() {
        // (is_project, cost)
        let items = vec![(true, 300), (false, 300), (true, 300), (false, 300)];
        // 1000 → project 550, global 450: one of each fits its share, the
        // 400 left over takes the next one in order.
        let packed = pack_core(items.clone(), 1000, |item| item.1, |item| item.0);
        assert_eq!(packed, vec![(true, 300), (false, 300), (true, 300)]);
        // Only global notes: the project share spills to them.
        let global = vec![(false, 400), (false, 400)];
        assert_eq!(
            pack_core(global.clone(), 800, |item| item.1, |item| item.0),
            global
        );
        // A crowd of project notes cannot take the global share first.
        let crowd = vec![(true, 500), (true, 500), (false, 400)];
        assert_eq!(
            pack_core(crowd, 1000, |item| item.1, |item| item.0),
            vec![(true, 500), (false, 400)]
        );
    }

    #[test]
    fn budgets_clamp_to_five_percent_of_the_window() {
        assert_eq!(clamp_to_window(1500, Some(200_000)), 1500);
        assert_eq!(clamp_to_window(1500, Some(8_000)), 400);
        assert_eq!(clamp_to_window(1500, None), 1500);
    }
}
