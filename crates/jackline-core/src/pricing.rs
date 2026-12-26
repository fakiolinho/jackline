//! Model prices, so the kernel (not the host) turns token counts into money (spec G2).
//!
//! Prices are in micro-dollars per million tokens, so $4.00/MTok is 4_000_000.
//! The built-in table is versioned and recorded in every run's journal.
//! Runs can override or add prices (for other providers, or when list prices
//! change); overrides are recorded too.
//!
//! Source: Anthropic list prices as of the version date. Verify against the
//! live pricing page before relying on them for billing.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

pub const PRICE_TABLE_VERSION: &str = "anthropic-2026-11-03";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Price {
    pub input: u64,
    pub output: u64,
    /// Cache writes with the default 5-minute TTL.
    pub cache_write: u64,
    /// Cache writes with the 1-hour TTL. Defaults to 2x the input price for
    /// older journal entries that did not record it.
    #[serde(default)]
    pub cache_write_1h: Option<u64>,
    pub cache_read: u64,
    /// Above this many input tokens, the whole request is billed at the long-context rates.
    pub long_context: Option<LongContext>,
}

impl Price {
    pub fn cache_write_1h(&self) -> u64 {
        self.cache_write_1h
            .unwrap_or_else(|| self.input.saturating_mul(2))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LongContext {
    pub above_input_tokens: u64,
    pub input: u64,
    pub output: u64,
}

const M: u64 = 1_000_000;

/// A price with the usual cache rates: writes at 1.25x input (5-minute cache),
/// reads at 0.1x input, unless the list price says otherwise.
const fn std_price(input: u64, output: u64, cache_read: Option<u64>) -> Price {
    Price {
        input,
        output,
        cache_write: input / 4 * 5,
        cache_write_1h: Some(input.saturating_mul(2)),
        cache_read: match cache_read {
            Some(r) => r,
            None => input / 10,
        },
        long_context: None,
    }
}

/// Built-in list prices (USD micro-dollars per MTok).
pub fn builtin(model: &str) -> Option<Price> {
    Some(match model {
        "claude-fable-5-2" | "claude-mythos-5-2" => std_price(8 * M, 40 * M, Some(200_000)),
        "claude-fable-5-1" | "claude-mythos-5-1" | "claude-fable-5" => {
            std_price(10 * M, 50 * M, None)
        }
        "claude-opus-5-5" => std_price(4 * M, 20 * M, Some(200_000)),
        "claude-opus-5" | "claude-opus-4-8" | "claude-opus-4-7" | "claude-opus-4-6" => {
            std_price(5 * M, 25 * M, None)
        }
        "claude-sonnet-5-5" => std_price(2 * M, 10 * M, Some(100_000)),
        "claude-sonnet-5" => std_price(2 * M, 10 * M, None),
        "claude-sonnet-4-6" => std_price(3 * M, 15 * M, None),
        "claude-haiku-5-5" => Price {
            long_context: Some(LongContext {
                above_input_tokens: 100_000,
                input: 500_000,
                output: 2_500_000,
            }),
            ..std_price(100_000, 500_000, None)
        },
        "claude-haiku-4-5" => std_price(M, 5 * M, None),
        _ => return None,
    })
}

/// The most expensive model a server-side fallback might route to. With
/// `fallbacks="default"` the API picks the fallback, so the kernel reserves at
/// least this rate (spec G2: reserve at the most expensive model in the chain).
pub fn fallback_ceiling() -> Price {
    std_price(5 * M, 25 * M, None)
}

fn max_price(a: Price, b: Price) -> Price {
    Price {
        input: a.input.max(b.input),
        output: a.output.max(b.output),
        cache_write: a.cache_write.max(b.cache_write),
        cache_write_1h: Some(a.cache_write_1h().max(b.cache_write_1h())),
        cache_read: a.cache_read.max(b.cache_read),
        long_context: a.long_context.or(b.long_context),
    }
}

/// `sum(tokens * per_mtok) / 1M`, rounded up once at the end, without
/// overflow. Rounding each part separately would let the sum of a split
/// actual cost exceed an unsplit bound.
fn cost(parts: &[(u64, u64)]) -> u64 {
    let total: u128 = parts
        .iter()
        .map(|&(tokens, rate)| tokens as u128 * rate as u128)
        .sum();
    total.div_ceil(M as u128).min(u64::MAX as u128) as u64
}

/// Prices for one run: the built-in table plus any overrides.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PriceBook {
    pub overrides: BTreeMap<String, Price>,
}

impl PriceBook {
    pub fn price(&self, model: &str) -> Option<Price> {
        self.overrides
            .get(model)
            .copied()
            .or_else(|| builtin(model))
    }

    /// Worst-case cost in micro-dollars: every input token at the cache-write
    /// rate (the most expensive way input can be billed) and every output
    /// token at the output rate, at the long-context rate if it could apply,
    /// and at the fallback ceiling if fallbacks are on.
    pub fn bound(
        &self,
        model: &str,
        input_tokens: u64,
        output_tokens: u64,
        fallback: bool,
    ) -> Option<u64> {
        let mut p = self.price(model)?;
        if fallback {
            p = max_price(p, fallback_ceiling());
        }
        let (input_rate, output_rate) = match p.long_context {
            Some(lc) if input_tokens > lc.above_input_tokens => (
                lc.input.max(p.cache_write).max(p.cache_write_1h()),
                lc.output,
            ),
            _ => (p.cache_write.max(p.cache_write_1h()).max(p.input), p.output),
        };
        Some(cost(&[
            (input_tokens, input_rate),
            (output_tokens, output_rate),
        ]))
    }

    /// Actual cost in micro-dollars from reported usage.
    pub fn actual(&self, model: &str, usage: &Usage) -> Option<u64> {
        let p = self.price(model)?;
        let total_input = usage.total_input();
        let (input_rate, output_rate) = match p.long_context {
            Some(lc) if total_input > lc.above_input_tokens => (lc.input, lc.output),
            _ => (p.input, p.output),
        };
        Some(cost(&[
            (usage.input_tokens, input_rate),
            (usage.cache_write_tokens, p.cache_write),
            (usage.cache_write_1h_tokens, p.cache_write_1h()),
            (usage.cache_read_tokens, p.cache_read),
            (usage.output_tokens, output_rate),
        ]))
    }
}

/// Token usage as reported by a provider.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Usage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    #[serde(default)]
    pub cache_write_tokens: u64,
    #[serde(default)]
    pub cache_write_1h_tokens: u64,
    #[serde(default)]
    pub cache_read_tokens: u64,
}

impl Usage {
    pub fn total_input(&self) -> u64 {
        self.input_tokens
            .saturating_add(self.cache_write_tokens)
            .saturating_add(self.cache_write_1h_tokens)
            .saturating_add(self.cache_read_tokens)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opus_5_5_costs() {
        let book = PriceBook::default();
        // 1M input + 1M output at $4/$20 = $24.
        let usage = Usage {
            input_tokens: M,
            output_tokens: M,
            ..Default::default()
        };
        assert_eq!(book.actual("claude-opus-5-5", &usage), Some(24 * M));
        // Bound prices input at the most expensive cache-write rate: $8 (1h) = $28.
        assert_eq!(book.bound("claude-opus-5-5", M, M, false), Some(28 * M));
        // With fallbacks the ceiling is $5/$25 per MTok: input at the $10 (1h) cache rate, output $25.
        assert_eq!(
            book.bound("claude-opus-5-5", M, M, true),
            Some(10 * M + 25 * M)
        );
    }

    #[test]
    fn bounds_are_never_below_actuals() {
        let book = PriceBook::default();
        for model in [
            "claude-opus-5-5",
            "claude-sonnet-5-5",
            "claude-haiku-5-5",
            "claude-fable-5-2",
        ] {
            for (i, o) in [(10, 10), (99_999, 500), (150_000, 4_000)] {
                let usage = Usage {
                    input_tokens: i / 2,
                    cache_write_tokens: i / 8,
                    cache_write_1h_tokens: i / 8,
                    cache_read_tokens: i / 4,
                    output_tokens: o,
                };
                let bound = book.bound(model, i, o, false).unwrap();
                assert!(
                    book.actual(model, &usage).unwrap() <= bound,
                    "{model} {i} {o}"
                );
            }
        }
    }

    #[test]
    fn haiku_long_context_rates_apply_above_100k() {
        let book = PriceBook::default();
        let small = Usage {
            input_tokens: 100_000,
            output_tokens: 0,
            ..Default::default()
        };
        let large = Usage {
            input_tokens: 100_001,
            output_tokens: 0,
            ..Default::default()
        };
        assert_eq!(book.actual("claude-haiku-5-5", &small), Some(10_000)); // $0.01
        assert_eq!(book.actual("claude-haiku-5-5", &large), Some(50_001)); // ~$0.05
    }

    #[test]
    fn cache_writes_use_their_ttl_rates() {
        let book = PriceBook::default();
        let usage = Usage {
            input_tokens: M,
            cache_write_tokens: M,
            cache_write_1h_tokens: M,
            cache_read_tokens: M,
            output_tokens: 0,
        };
        // opus 5.5: input $4, 5m write $5, 1h write $8, read $0.20.
        assert_eq!(book.actual("claude-opus-5-5", &usage), Some(17_200_000));
        assert!(
            book.actual("claude-opus-5-5", &usage).unwrap()
                <= book.bound("claude-opus-5-5", 4 * M, 0, false).unwrap()
        );
        // Older journal entries without cache_write_1h default to 2x input ($8).
        let mut old = std_price(4 * M, 20 * M, None);
        old.cache_write_1h = None;
        assert_eq!(old.cache_write_1h(), 8 * M);
    }

    #[test]
    fn small_amounts_round_up_to_a_micro_dollar() {
        let book = PriceBook::default();
        let usage = Usage {
            input_tokens: 1,
            ..Default::default()
        };
        assert_eq!(book.actual("claude-haiku-5-5", &usage), Some(1));
    }

    #[test]
    fn overrides_take_precedence() {
        let mut book = PriceBook::default();
        book.overrides
            .insert("gpt-x".into(), std_price(M, 2 * M, None));
        assert_eq!(
            book.actual(
                "gpt-x",
                &Usage {
                    input_tokens: M,
                    output_tokens: M,
                    ..Default::default()
                }
            ),
            Some(3 * M)
        );
        assert_eq!(book.price("unknown-model"), None);
    }
}
