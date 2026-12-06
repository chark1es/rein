//! Token estimates and tier packing.
//!
//! The estimate is deliberately conservative: four bytes of UTF-8 per token
//! rounded up, which over-counts English and CJK alike, so a packed tier never
//! costs more than its budget says.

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
    fn budgets_clamp_to_five_percent_of_the_window() {
        assert_eq!(clamp_to_window(1500, Some(200_000)), 1500);
        assert_eq!(clamp_to_window(1500, Some(8_000)), 400);
        assert_eq!(clamp_to_window(1500, None), 1500);
    }
}
