//! Estimated cost from Anthropic first-party list prices.
//!
//! Providers never report cost, so the proxy estimates it from the token
//! breakdown in the response. Rates are USD per million tokens. Cache writes
//! cost 1.25x base input for the 5-minute TTL and 2x for the 1-hour TTL.
//! Bedrock and Vertex bill at their own rates; these are API list prices.

/// (model id prefix, input, output, cache read) in USD per million tokens.
const PRICES: &[(&str, f64, f64, f64)] = &[
    ("claude-fable-5-2", 8.0, 40.0, 0.20),
    ("claude-mythos-5-2", 8.0, 40.0, 0.20),
    ("claude-fable-5-1", 10.0, 50.0, 0.25),
    ("claude-mythos-5-1", 10.0, 50.0, 0.25),
    ("claude-fable-5", 10.0, 50.0, 1.00),
    ("claude-mythos-5", 10.0, 50.0, 1.00),
    ("claude-opus-5-5", 4.0, 20.0, 0.20),
    ("claude-opus-5", 5.0, 25.0, 0.50),
    ("claude-opus-4-8", 5.0, 25.0, 0.50),
    ("claude-opus-4-7", 5.0, 25.0, 0.50),
    ("claude-opus-4-6", 5.0, 25.0, 0.50),
    ("claude-sonnet-5-5", 2.0, 10.0, 0.10),
    ("claude-sonnet-5", 2.0, 10.0, 0.20),
    ("claude-sonnet-4-6", 3.0, 15.0, 0.30),
    ("claude-haiku-5-5", 0.10, 0.50, 0.01),
    ("claude-haiku-4-5", 1.0, 5.0, 0.10),
];

/// Claude Haiku 5.5 charges 5x when the prompt exceeds this many tokens.
const HAIKU_5_5_LONG_PROMPT: u64 = 100_000;

/// Models whose fast mode is billed at 2x standard rates.
const FAST_DOUBLES: &[&str] = &[
    "claude-fable-5-2",
    "claude-mythos-5-2",
    "claude-opus-5-5",
    "claude-opus-5",
];

#[derive(Debug, Default)]
pub(crate) struct Tokens {
    pub uncached_input: u64,
    pub cache_read: u64,
    pub cache_write_5m: u64,
    pub cache_write_1h: u64,
    pub output: u64,
}

/// Estimated cost in micro-dollars, or None for a model with no known price.
pub(crate) fn estimate(model: &str, fast: bool, t: &Tokens) -> Option<u64> {
    let id = normalize(model);
    let (key, input, output, read) = PRICES
        .iter()
        .filter(|(prefix, ..)| matches_prefix(&id, prefix))
        .max_by_key(|(prefix, ..)| prefix.len())
        .copied()?;
    let mut scale = 1.0;
    if fast {
        if !FAST_DOUBLES.contains(&key) {
            return None;
        }
        scale *= 2.0;
    }
    let prompt = t.uncached_input + t.cache_read + t.cache_write_5m + t.cache_write_1h;
    if key == "claude-haiku-5-5" && prompt > HAIKU_5_5_LONG_PROMPT {
        scale *= 5.0;
    }
    let dollars = (t.uncached_input as f64 * input
        + t.cache_read as f64 * read
        + t.cache_write_5m as f64 * input * 1.25
        + t.cache_write_1h as f64 * input * 2.0
        + t.output as f64 * output)
        * scale
        / 1_000_000.0;
    Some((dollars * 1_000_000.0).round() as u64)
}

/// Strip platform prefixes and context suffixes: "us.anthropic.claude-x[1m]".
fn normalize(model: &str) -> String {
    let model = model.trim().to_ascii_lowercase();
    let model = model.split('[').next().unwrap_or_default();
    let model = model.rsplit('/').next().unwrap_or_default();
    match model.find("claude-") {
        Some(at) => model[at..].replace('@', "-"),
        None => model.to_owned(),
    }
}

/// "claude-opus-5" covers "claude-opus-5" and dated "claude-opus-5-20260101",
/// but not "claude-opus-5-5"; longest-prefix wins handles the rest.
fn matches_prefix(id: &str, prefix: &str) -> bool {
    match id.strip_prefix(prefix) {
        Some("") => true,
        Some(rest) => rest
            .strip_prefix('-')
            .is_some_and(|r| r.len() >= 6 && r.bytes().take(8).all(|b| b.is_ascii_digit())),
        None => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tokens(uncached: u64, read: u64, w5: u64, w1: u64, out: u64) -> Tokens {
        Tokens {
            uncached_input: uncached,
            cache_read: read,
            cache_write_5m: w5,
            cache_write_1h: w1,
            output: out,
        }
    }

    #[test]
    fn prices_each_token_kind_at_its_own_rate() {
        // Opus 5.5: 1M uncached $4 + 1M read $0.20 + 1M 5m write $5 + 1M 1h write $8 + 1M out $20.
        let t = tokens(1_000_000, 1_000_000, 1_000_000, 1_000_000, 1_000_000);
        assert_eq!(estimate("claude-opus-5-5", false, &t), Some(37_200_000));
        assert_eq!(estimate("claude-opus-5-5", true, &t), Some(74_400_000));
    }

    #[test]
    fn resolves_versions_dates_and_platform_prefixes() {
        let t = tokens(1_000_000, 0, 0, 0, 0);
        assert_eq!(estimate("claude-opus-5", false, &t), Some(5_000_000));
        assert_eq!(estimate("claude-opus-5-5", false, &t), Some(4_000_000));
        assert_eq!(
            estimate("claude-haiku-4-5-20251001", false, &t),
            Some(1_000_000)
        );
        assert_eq!(
            estimate("us.anthropic.claude-sonnet-4-6", false, &t),
            Some(3_000_000)
        );
        assert_eq!(estimate("claude-opus-5-5[1m]", false, &t), Some(4_000_000));
        assert_eq!(estimate("claude-sonnet-4-5", false, &t), None);
        assert_eq!(estimate("gpt-5", false, &t), None);
        assert_eq!(estimate("claude-sonnet-4-6", true, &t), None);
    }

    #[test]
    fn haiku_5_5_long_prompts_cost_five_times_more() {
        let short = tokens(50_000, 50_000, 0, 0, 1_000);
        let long = tokens(50_000, 50_001, 0, 0, 1_000);
        // 50k*$0.10 + 50k*$0.01 + 1k*$0.50 = $0.0060
        assert_eq!(estimate("claude-haiku-5-5", false, &short), Some(6_000));
        assert_eq!(estimate("claude-haiku-5-5", false, &long), Some(30_000));
    }
}
