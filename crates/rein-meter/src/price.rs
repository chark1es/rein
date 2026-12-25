//! Deterministic price estimates with provenance.
//!
//! A harness that reports a cost wins; otherwise rein multiplies tokens by a
//! versioned per-model table. An unknown model is **unpriced** (zero, with
//! [`CostSource::Unknown`]), never silently treated as free.

use std::collections::BTreeMap;

use rein_protocol::CostSource;

/// Per-million-token prices in millionths of a US dollar.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ModelPrice {
    /// Prompt tokens, including cached input.
    pub input_per_million: u64,
    /// Completion tokens.
    pub output_per_million: u64,
    /// Cached read input tokens.
    pub cached_read_per_million: u64,
    /// Cached creation (write) input tokens.
    pub cached_creation_per_million: u64,
}

/// Version recorded on a row priced from a custom price.
pub const CUSTOM_PRICE_TABLE: &str = "custom";

/// Input tokens assumed per output token for a proxy call, whose performance
/// report names only the output. Used when the row is stored and again when a
/// custom price reprices it, so both price the same request.
pub const PROXY_INPUT_PER_OUTPUT: u64 = 3;

impl ModelPrice {
    /// The rate a person set, with an unset cache rate at the input rate.
    pub fn from_override(price: &rein_protocol::ModelPriceOverride) -> Self {
        Self {
            input_per_million: price.input_per_million,
            output_per_million: price.output_per_million,
            cached_read_per_million: price
                .cache_read_per_million
                .unwrap_or(price.input_per_million),
            cached_creation_per_million: price
                .cache_write_per_million
                .unwrap_or(price.input_per_million),
        }
    }

    /// The same rates as the wire shape the price editor shows.
    pub fn to_override(&self) -> rein_protocol::ModelPriceOverride {
        rein_protocol::ModelPriceOverride {
            input_per_million: self.input_per_million,
            output_per_million: self.output_per_million,
            cache_read_per_million: Some(self.cached_read_per_million),
            cache_write_per_million: Some(self.cached_creation_per_million),
        }
    }
}

/// Version recorded on a row priced from [`LIST_PRICES`].
const LIST_VERSION: &str = "rein-list-2026-12";

/// Standard-tier list prices, read on 2026-12-25 from the makers' own pages:
///
/// - Anthropic: <https://platform.claude.com/docs/en/about-claude/pricing>
/// - OpenAI: <https://developers.openai.com/api/docs/pricing>
/// - Google: <https://ai.google.dev/gemini-api/docs/pricing>
///
/// Columns: model id, input, output, cached read, cached write, in millionths
/// of a US dollar per million tokens. Only models those pages price are
/// listed; never add one from another model's price.
///
/// A turn's counters add up many requests, so a rate that depends on the size
/// of one request cannot be applied: models with a long-context rate carry
/// their short-context one. Cached writes are the shortest cache lifetime's
/// (5 minutes at Anthropic, 30 minutes at OpenAI), or the input rate where the
/// page has no separate write price.
#[rustfmt::skip]
const LIST_PRICES: &[(&str, u64, u64, u64, u64)] = &[
    // Anthropic.
    ("claude-fable-5-2", 8_000_000, 40_000_000, 200_000, 10_000_000),
    ("claude-mythos-5-2", 8_000_000, 40_000_000, 200_000, 10_000_000),
    ("claude-fable-5-1", 10_000_000, 50_000_000, 250_000, 12_500_000),
    ("claude-mythos-5-1", 10_000_000, 50_000_000, 250_000, 12_500_000),
    ("claude-fable-5", 10_000_000, 50_000_000, 1_000_000, 12_500_000),
    ("claude-mythos-5", 10_000_000, 50_000_000, 1_000_000, 12_500_000),
    ("claude-opus-5-6", 4_000_000, 20_000_000, 200_000, 5_000_000),
    ("claude-opus-5-5", 4_000_000, 20_000_000, 200_000, 5_000_000),
    ("claude-opus-5", 5_000_000, 25_000_000, 500_000, 6_250_000),
    ("claude-opus-4-8", 5_000_000, 25_000_000, 500_000, 6_250_000),
    ("claude-opus-4-7", 5_000_000, 25_000_000, 500_000, 6_250_000),
    ("claude-opus-4-6", 5_000_000, 25_000_000, 500_000, 6_250_000),
    ("claude-opus-4-5", 5_000_000, 25_000_000, 500_000, 6_250_000),
    ("claude-opus-4-1", 15_000_000, 75_000_000, 1_500_000, 18_750_000),
    ("claude-opus-4", 15_000_000, 75_000_000, 1_500_000, 18_750_000),
    ("claude-sonnet-5-6", 2_000_000, 10_000_000, 100_000, 2_500_000),
    ("claude-sonnet-5-5", 2_000_000, 10_000_000, 100_000, 2_500_000),
    ("claude-sonnet-5", 2_000_000, 10_000_000, 200_000, 2_500_000),
    ("claude-sonnet-4-6", 3_000_000, 15_000_000, 300_000, 3_750_000),
    ("claude-sonnet-4-5", 3_000_000, 15_000_000, 300_000, 3_750_000),
    ("claude-sonnet-4", 3_000_000, 15_000_000, 300_000, 3_750_000),
    // Prompts up to 100,000 tokens.
    ("claude-haiku-5-5", 100_000, 500_000, 10_000, 125_000),
    ("claude-haiku-4-5", 1_000_000, 5_000_000, 100_000, 1_250_000),
    // OpenAI. Requests up to 272,000 input tokens where the page has two rates.
    ("gpt-6.3-astra", 8_000_000, 40_000_000, 400_000, 10_000_000),
    ("gpt-6.2-astra", 8_000_000, 40_000_000, 400_000, 10_000_000),
    ("gpt-6.2-sol", 2_000_000, 10_000_000, 100_000, 2_500_000),
    ("gpt-6.1-sol", 2_000_000, 10_000_000, 100_000, 2_500_000),
    ("gpt-6.1-terra", 1_000_000, 5_000_000, 50_000, 1_250_000),
    ("gpt-6-astra", 10_000_000, 50_000_000, 1_000_000, 12_500_000),
    ("gpt-6-sol", 2_000_000, 10_000_000, 200_000, 2_500_000),
    ("gpt-6-luna", 100_000, 500_000, 10_000, 125_000),
    ("gpt-5.6-sol", 5_000_000, 30_000_000, 500_000, 6_250_000),
    ("gpt-5.6-terra", 2_000_000, 12_000_000, 200_000, 2_500_000),
    ("gpt-5.6-luna", 200_000, 1_200_000, 20_000, 250_000),
    ("gpt-5.5", 5_000_000, 30_000_000, 500_000, 5_000_000),
    ("gpt-5.4", 2_500_000, 15_000_000, 250_000, 2_500_000),
    ("gpt-5.4-mini", 750_000, 4_500_000, 75_000, 750_000),
    ("gpt-5.4-nano", 200_000, 1_250_000, 20_000, 200_000),
    ("gpt-5.3-codex", 1_750_000, 14_000_000, 175_000, 1_750_000),
    ("gpt-5.2", 1_750_000, 14_000_000, 175_000, 1_750_000),
    ("gpt-5.1", 1_250_000, 10_000_000, 125_000, 1_250_000),
    ("gpt-4.1", 2_000_000, 8_000_000, 500_000, 2_000_000),
    ("gpt-4.1-mini", 400_000, 1_600_000, 100_000, 400_000),
    ("gpt-4o", 2_500_000, 10_000_000, 1_250_000, 2_500_000),
    ("gpt-4o-mini", 150_000, 600_000, 75_000, 150_000),
    // Google. Gemini 4 cache writes cost 1.25x input from 2027-01-12.
    ("gemini-4-carbon", 4_000_000, 20_000_000, 200_000, 4_000_000),
    ("gemini-4-neon", 3_000_000, 15_000_000, 150_000, 3_000_000),
    ("gemini-4-hydrogen", 1_500_000, 7_500_000, 75_000, 1_500_000),
    ("gemini-helium", 1_500_000, 7_500_000, 75_000, 1_500_000),
    // The price from 2027-01-01; half of it until then.
    ("gemini-3.8-flash", 1_500_000, 7_500_000, 150_000, 1_500_000),
    ("gemini-3.6-flash", 1_500_000, 7_500_000, 150_000, 1_500_000),
    ("gemini-3.5-flash-lite", 300_000, 2_500_000, 30_000, 300_000),
    ("gemini-3.1-flash-lite", 250_000, 1_500_000, 25_000, 250_000),
    // Prompts up to 200,000 tokens.
    ("gemini-3.1-pro-preview", 2_000_000, 12_000_000, 200_000, 2_000_000),
];

/// `model` without the parts of an id that never change its price: Claude
/// Code's `[1m]` context marker, the effort Antigravity puts at the end of a
/// Gemini id, and a snapshot date.
fn listed_id(model: &str) -> &str {
    let model = model.strip_suffix("[1m]").unwrap_or(model);
    if model.starts_with("gemini-")
        && let Some((base, "low" | "medium" | "high")) = model.rsplit_once('-')
    {
        return base;
    }
    for date in ["-dddddddd", "-dddd-dd-dd"] {
        if let Some(at) = model.len().checked_sub(date.len())
            && model.as_bytes()[at..]
                .iter()
                .zip(date.bytes())
                .all(|(byte, shape)| match shape {
                    b'd' => byte.is_ascii_digit(),
                    _ => *byte == shape,
                })
        {
            return &model[..at];
        }
    }
    model
}

/// A versioned price table.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PriceTable {
    version: String,
    entries: BTreeMap<String, ModelPrice>,
    /// Prices the person set, by exact model id. They beat every other entry
    /// and a harness-reported cost.
    custom: BTreeMap<String, ModelPrice>,
}

impl Default for PriceTable {
    fn default() -> Self {
        Self::builtin()
    }
}

impl PriceTable {
    /// An empty table. Every estimate is [`CostSource::Unknown`].
    pub fn empty(version: impl Into<String>) -> Self {
        Self {
            version: version.into(),
            entries: BTreeMap::new(),
            custom: BTreeMap::new(),
        }
    }

    /// This table with the person's prices on top, replacing any set before.
    pub fn with_custom(
        &self,
        overrides: &BTreeMap<String, rein_protocol::ModelPriceOverride>,
    ) -> Self {
        let mut table = self.clone();
        table.custom = overrides
            .iter()
            .map(|(model, price)| (model.trim().to_owned(), ModelPrice::from_override(price)))
            .collect();
        table
    }

    /// This table without the person's prices.
    pub fn without_custom(&self) -> Self {
        Self {
            custom: BTreeMap::new(),
            ..self.clone()
        }
    }

    /// The person's price for `model`, when they set one.
    pub fn custom_price(&self, model: &str) -> Option<&ModelPrice> {
        self.custom.get(model.trim())
    }

    /// What the table charges for `model` without the person's prices: its
    /// exact id, else the listed model it is a snapshot or variant of.
    pub fn builtin_price(&self, model: &str) -> Option<&ModelPrice> {
        self.entries
            .get(model)
            .or_else(|| self.entries.get(listed_id(model)))
    }

    /// The table rein ships: `LIST_PRICES`.
    ///
    /// A model the makers' pages do not price is unknown, not priced like its
    /// relatives: list prices within one family differ by up to ten times.
    /// These are estimates for the user's own dashboard; the harness-reported
    /// cost is the system of record when it exists.
    pub fn builtin() -> Self {
        let mut table = Self::empty(LIST_VERSION);
        for &(model, input, output, cached_read, cached_creation) in LIST_PRICES {
            table.insert(
                model,
                ModelPrice {
                    input_per_million: input,
                    output_per_million: output,
                    cached_read_per_million: cached_read,
                    cached_creation_per_million: cached_creation,
                },
            );
        }
        table
    }

    /// Table version recorded on every estimated row.
    pub fn version(&self) -> &str {
        &self.version
    }

    /// The person's price, then the table's (see [`Self::builtin_price`]).
    pub fn price_for(&self, model: &str) -> Option<&ModelPrice> {
        self.custom_price(model)
            .or_else(|| self.builtin_price(model))
    }

    /// Adds an exact model entry.
    pub fn insert(&mut self, model: impl Into<String>, price: ModelPrice) {
        self.entries.insert(model.into(), price);
    }

    /// Estimates a turn's cost from its normalized counters.
    pub fn estimate(
        &self,
        model: &str,
        input_tokens: u64,
        output_tokens: u64,
        cached_read_tokens: u64,
        cached_creation_tokens: u64,
    ) -> CostEstimate {
        let custom = self.custom_price(model).is_some();
        let Some(price) = self.price_for(model) else {
            return CostEstimate {
                cost_micros: 0,
                source: CostSource::Unknown,
                price_table: None,
            };
        };
        // `input_tokens` includes cached input. Price the non-cached remainder
        // at the input rate and the cached parts at their own rates.
        let plain_input = input_tokens
            .saturating_sub(cached_read_tokens)
            .saturating_sub(cached_creation_tokens);
        let cost = tokens_at(plain_input, price.input_per_million)
            .saturating_add(tokens_at(output_tokens, price.output_per_million))
            .saturating_add(tokens_at(cached_read_tokens, price.cached_read_per_million))
            .saturating_add(tokens_at(
                cached_creation_tokens,
                price.cached_creation_per_million,
            ));
        CostEstimate {
            cost_micros: cost,
            source: CostSource::PriceTable,
            price_table: Some(if custom {
                CUSTOM_PRICE_TABLE.to_owned()
            } else {
                self.version.clone()
            }),
        }
    }
}

fn tokens_at(tokens: u64, micros_per_million: u64) -> u64 {
    // tokens * micros / 1_000_000, rounded down. u128 avoids overflow on large
    // cached-context turns while staying exact.
    ((u128::from(tokens) * u128::from(micros_per_million)) / 1_000_000) as u64
}

/// A cost number and where it came from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CostEstimate {
    /// Cost in millionths of a US dollar.
    pub cost_micros: u64,
    /// Provenance.
    pub source: CostSource,
    /// Price-table version for [`CostSource::PriceTable`].
    pub price_table: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn listed_models_are_priced_once_each() {
        let table = PriceTable::builtin();
        for model in [
            "claude-opus-5-6",
            "claude-sonnet-5-5",
            "gpt-6.3-astra",
            "gpt-6.2-sol",
            "gpt-6.1-terra",
            "gpt-6-luna",
            "gemini-4-hydrogen",
        ] {
            assert!(table.price_for(model).is_some(), "{model}");
        }
        assert_eq!(table.entries.len(), LIST_PRICES.len(), "a model twice");
    }

    #[test]
    fn a_codex_turn_on_gpt_6_has_a_cost() {
        let table = PriceTable::builtin();
        let estimate = table.estimate("gpt-6.3-astra", 1_000_000, 100_000, 400_000, 0);
        // 600k plain * $8/M + 100k out * $40/M + 400k read * $0.40/M
        // = 4.8 + 4 + 0.16 = 8.96 USD.
        assert_eq!(estimate.cost_micros, 8_960_000);
        assert_eq!(estimate.source, CostSource::PriceTable);
    }

    #[test]
    fn a_snapshot_or_variant_costs_what_its_model_does() {
        let table = PriceTable::builtin();
        for (variant, model) in [
            ("claude-opus-5-5[1m]", "claude-opus-5-5"),
            ("claude-haiku-4-5-20251001", "claude-haiku-4-5"),
            ("claude-sonnet-4-5-20250929[1m]", "claude-sonnet-4-5"),
            ("gpt-5.1-2025-11-13", "gpt-5.1"),
            ("gemini-4-hydrogen-high", "gemini-4-hydrogen"),
        ] {
            let price = table.price_for(variant);
            assert!(price.is_some(), "{variant}");
            assert_eq!(price, table.price_for(model), "{variant}");
        }
    }

    #[test]
    fn a_model_the_makers_do_not_price_is_never_priced_like_a_relative() {
        let table = PriceTable::builtin();
        for model in [
            "claude-opus",
            "claude-opus-5-9",
            "gpt-6",
            "gpt-6.3-sol",
            "gpt-5.5-pro",
            "gpt-5.1-codex",
            "gemini-4-argon-medium",
            "é",
            "",
        ] {
            assert!(table.price_for(model).is_none(), "{model}");
        }
    }

    #[test]
    fn estimates_price_cached_and_plain_input_separately() {
        let table = PriceTable::builtin();
        let estimate = table.estimate("claude-sonnet-4-6", 1_000_000, 100_000, 400_000, 100_000);
        // 500k plain * $3/M + 100k out * $15/M + 400k read * $0.30/M
        // + 100k creation * $3.75/M = 1.5 + 1.5 + 0.12 + 0.375 = 3.495 USD.
        assert_eq!(estimate.cost_micros, 3_495_000);
        assert_eq!(estimate.source, CostSource::PriceTable);
        assert_eq!(estimate.price_table.as_deref(), Some(table.version()));
    }

    #[test]
    fn a_custom_price_beats_the_builtin_table_and_blank_cache_rates_cost_input() {
        let mut overrides = BTreeMap::new();
        overrides.insert(
            "claude-sonnet-5-5".to_owned(),
            rein_protocol::ModelPriceOverride {
                input_per_million: 2_000_000,
                output_per_million: 10_000_000,
                cache_read_per_million: Some(0),
                cache_write_per_million: None,
            },
        );
        let table = PriceTable::builtin().with_custom(&overrides);
        // 500k plain * $2/M + 100k out * $10/M + 400k read free
        // + 100k creation at the input rate ($2/M) = 1 + 1 + 0 + 0.2 = 2.2 USD.
        let estimate = table.estimate("claude-sonnet-5-5", 1_000_000, 100_000, 400_000, 100_000);
        assert_eq!(estimate.cost_micros, 2_200_000);
        assert_eq!(estimate.price_table.as_deref(), Some(CUSTOM_PRICE_TABLE));
        // Another model of the same family keeps its built-in price.
        let other = table.estimate("claude-sonnet-4", 1_000_000, 100_000, 400_000, 100_000);
        assert_eq!(other.cost_micros, 3_495_000);
        assert_eq!(other.price_table.as_deref(), Some(table.version()));
    }

    #[test]
    fn a_custom_price_prices_a_model_the_table_does_not_know() {
        let mut overrides = BTreeMap::new();
        overrides.insert(
            "opencode-go/deepseek-v4.1-flash".to_owned(),
            rein_protocol::ModelPriceOverride {
                input_per_million: 300_000,
                output_per_million: 1_200_000,
                cache_read_per_million: None,
                cache_write_per_million: None,
            },
        );
        let table = PriceTable::builtin().with_custom(&overrides);
        let estimate = table.estimate(
            "opencode-go/deepseek-v4.1-flash",
            1_000_000,
            1_000_000,
            0,
            0,
        );
        assert_eq!(estimate.cost_micros, 1_500_000);
        assert_eq!(estimate.source, CostSource::PriceTable);
    }

    #[test]
    fn an_unknown_model_is_unpriced_not_free() {
        let estimate = PriceTable::builtin().estimate("mystery", 10, 10, 0, 0);
        assert_eq!(estimate.cost_micros, 0);
        assert_eq!(estimate.source, CostSource::Unknown);
    }
}
