use blackbox_core::TokenUsage;
use serde_json::Value;

use crate::Provider;
use crate::pricing::{self, Tokens};

#[derive(Default)]
struct Counts {
    provider: Option<Provider>,
    input: Option<u64>,
    output: Option<u64>,
    /// Cache fields are None until the provider reports them, so an absent
    /// count is never shown as zero.
    cache_read: Option<u64>,
    cache_creation: Option<u64>,
    cache_creation_1h: u64,
    model: Option<String>,
    fast: bool,
}

impl Counts {
    fn observe(&mut self, provider: Provider, event: &Value) {
        self.provider = Some(provider);
        if let Some(model) = event
            .get("model")
            .or_else(|| event.pointer("/message/model"))
            .and_then(Value::as_str)
        {
            self.model = Some(model.to_owned());
        }
        let usage = match provider {
            Provider::Llama => {
                self.input = event
                    .get("tokens_evaluated")
                    .and_then(Value::as_u64)
                    .or(self.input);
                self.output = event
                    .get("tokens_predicted")
                    .and_then(Value::as_u64)
                    .or(self.output);
                event
                    .pointer("/message/usage")
                    .or_else(|| event.pointer("/response/usage"))
                    .or_else(|| event.get("usage"))
            }
            Provider::OpenAi => event
                .pointer("/response/usage")
                .or_else(|| event.get("usage")),
            Provider::Anthropic => event
                .pointer("/message/usage")
                .or_else(|| event.get("usage")),
        };
        let Some(usage) = usage else { return };
        let count = |name: &str| usage.get(name).and_then(Value::as_u64);
        // Anthropic's message_delta fields are cumulative and may omit input.
        self.input = count("input_tokens")
            .or_else(|| count("prompt_tokens"))
            .or(self.input);
        self.output = count("output_tokens")
            .or_else(|| count("completion_tokens"))
            .or(self.output);
        if matches!(provider, Provider::Anthropic | Provider::Llama) {
            self.cache_creation = count("cache_creation_input_tokens").or(self.cache_creation);
            self.cache_read = count("cache_read_input_tokens").or(self.cache_read);
            if let Some(split) = usage.get("cache_creation") {
                self.cache_creation_1h = split
                    .get("ephemeral_1h_input_tokens")
                    .and_then(Value::as_u64)
                    .unwrap_or(self.cache_creation_1h);
            }
            if let Some(speed) = usage.get("speed").and_then(Value::as_str) {
                self.fast = speed == "fast";
            }
        } else if let Some(cached) = usage
            .pointer("/prompt_tokens_details/cached_tokens")
            .or_else(|| usage.pointer("/input_tokens_details/cached_tokens"))
            .and_then(Value::as_u64)
        {
            // OpenAI counts cached tokens inside the input total already.
            self.cache_read = Some(cached);
        }
    }

    fn cost(&self, input: u64, output: u64) -> Option<u64> {
        match self.provider? {
            // Local inference has no API bill.
            Provider::Llama => Some(0),
            // OpenAI-compatible upstreams have no price table here.
            Provider::OpenAi => None,
            Provider::Anthropic => {
                let creation = self.cache_creation.unwrap_or(0);
                let write_1h = self.cache_creation_1h.min(creation);
                pricing::estimate(
                    self.model.as_deref()?,
                    self.fast,
                    &Tokens {
                        uncached_input: input,
                        cache_read: self.cache_read.unwrap_or(0),
                        cache_write_5m: creation - write_1h,
                        cache_write_1h: write_1h,
                        output,
                    },
                )
            }
        }
    }

    fn finish(self) -> Option<TokenUsage> {
        let (input, output) = (self.input?, self.output?);
        // OpenAI's cached tokens are already inside its input count.
        let separate = !matches!(self.provider, Some(Provider::OpenAi));
        let extra = if separate {
            self.cache_read
                .unwrap_or(0)
                .checked_add(self.cache_creation.unwrap_or(0))?
        } else {
            0
        };
        Some(TokenUsage {
            input_tokens: input.checked_add(extra)?,
            output_tokens: output,
            cost_usd_micros: self.cost(input, output),
            cache_read_tokens: self.cache_read,
            cache_write_tokens: self.cache_creation,
        })
    }
}

pub(crate) fn from_json(provider: Provider, value: &Value) -> Option<TokenUsage> {
    let mut counts = Counts::default();
    counts.observe(provider, value);
    counts.finish()
}

pub(crate) fn from_sse(provider: Provider, text: &str) -> Option<TokenUsage> {
    let mut counts = Counts::default();
    let mut data = String::new();
    // This runs on the capture copy after EOF, independently of transport chunks.
    let normalized;
    let text = text.trim_start_matches('\u{feff}');
    let text = if text.contains('\r') {
        normalized = text.replace("\r\n", "\n").replace('\r', "\n");
        &normalized
    } else {
        text
    };
    for line in text.split('\n').chain(std::iter::once("")) {
        if line.is_empty() {
            if let Ok(value) = serde_json::from_str(&data) {
                counts.observe(provider, &value);
            }
            data.clear();
        } else if let Some(value) = line.strip_prefix("data:") {
            data.push_str(value.strip_prefix(' ').unwrap_or(value));
            data.push('\n');
        }
    }
    counts.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn responses_completed_carries_nested_usage() {
        let text = "event: response.completed\ndata: {\"response\":{\"usage\":{\"input_tokens\":27,\"output_tokens\":8}}}\n\n";
        assert_eq!(
            from_sse(Provider::OpenAi, text),
            Some(TokenUsage {
                input_tokens: 27,
                output_tokens: 8,
                ..Default::default()
            })
        );
    }

    #[test]
    fn anthropic_stream_is_priced_from_model_and_cache_breakdown() {
        let text = concat!(
            "event: message_start\n",
            "data: {\"type\":\"message_start\",\"message\":{\"model\":\"claude-opus-5-5\",",
            "\"usage\":{\"input_tokens\":1000,\"cache_read_input_tokens\":100000,",
            "\"cache_creation_input_tokens\":3000,\"cache_creation\":{\"ephemeral_5m_input_tokens\":2000,",
            "\"ephemeral_1h_input_tokens\":1000},\"output_tokens\":1}}}\n\n",
            "event: message_delta\n",
            "data: {\"type\":\"message_delta\",\"usage\":{\"output_tokens\":500}}\n\n",
        );
        // 1000*$4 + 100000*$0.20 + 2000*$5 + 1000*$8 + 500*$20, per million.
        assert_eq!(
            from_sse(Provider::Anthropic, text),
            Some(TokenUsage {
                input_tokens: 104_000,
                output_tokens: 500,
                cost_usd_micros: Some(52_000),
                cache_read_tokens: Some(100_000),
                cache_write_tokens: Some(3000),
            })
        );
    }

    #[test]
    fn unknown_models_stay_unpriced_and_local_models_are_free() {
        let body = serde_json::json!({"model":"claude-3-opus","usage":{"input_tokens":5,"output_tokens":2}});
        assert_eq!(
            from_json(Provider::Anthropic, &body)
                .unwrap()
                .cost_usd_micros,
            None
        );
        let body =
            serde_json::json!({"model":"gpt-5","usage":{"prompt_tokens":5,"completion_tokens":2}});
        assert_eq!(
            from_json(Provider::OpenAi, &body).unwrap().cost_usd_micros,
            None
        );
        let body = serde_json::json!({"tokens_evaluated":5,"tokens_predicted":2});
        assert_eq!(
            from_json(Provider::Llama, &body).unwrap().cost_usd_micros,
            Some(0)
        );
    }

    #[test]
    fn cache_counts_are_unknown_unless_reported() {
        let body = serde_json::json!({"model":"claude-opus-5-5","usage":{"input_tokens":5,"output_tokens":2}});
        let usage = from_json(Provider::Anthropic, &body).unwrap();
        assert_eq!(
            (usage.cache_read_tokens, usage.cache_write_tokens),
            (None, None)
        );
        let body = serde_json::json!({"model":"claude-opus-5-5","usage":{"input_tokens":5,"output_tokens":2,
            "cache_read_input_tokens":0,"cache_creation_input_tokens":0}});
        let usage = from_json(Provider::Anthropic, &body).unwrap();
        assert_eq!(
            (usage.cache_read_tokens, usage.cache_write_tokens),
            (Some(0), Some(0))
        );
        // OpenAI's cached tokens are reported inside the prompt count.
        let body = serde_json::json!({"usage":{"prompt_tokens":50,"completion_tokens":2,
            "prompt_tokens_details":{"cached_tokens":40}}});
        let usage = from_json(Provider::OpenAi, &body).unwrap();
        assert_eq!(
            (
                usage.input_tokens,
                usage.cache_read_tokens,
                usage.cache_write_tokens
            ),
            (50, Some(40), None)
        );
        let body = serde_json::json!({"response":{"usage":{"input_tokens":30,"output_tokens":2,
            "input_tokens_details":{"cached_tokens":10}}}});
        assert_eq!(
            from_json(Provider::OpenAi, &body)
                .unwrap()
                .cache_read_tokens,
            Some(10)
        );
    }

    #[test]
    fn stream_without_reported_usage_has_unknown_counts() {
        assert_eq!(
            from_sse(
                Provider::OpenAi,
                "data: {\"usage\":null}\n\ndata: [DONE]\n\n"
            ),
            None
        );
    }
}
