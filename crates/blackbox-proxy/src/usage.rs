use blackbox_core::TokenUsage;
use serde_json::Value;

use crate::Provider;

#[derive(Default)]
struct Counts {
    input: Option<u64>,
    output: Option<u64>,
    cache_read: u64,
    cache_creation: u64,
}

impl Counts {
    fn observe(&mut self, provider: Provider, event: &Value) {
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
            self.cache_creation =
                count("cache_creation_input_tokens").unwrap_or(self.cache_creation);
            self.cache_read = count("cache_read_input_tokens").unwrap_or(self.cache_read);
        }
    }

    fn finish(self) -> Option<TokenUsage> {
        Some(TokenUsage {
            input_tokens: self
                .input?
                .checked_add(self.cache_read)?
                .checked_add(self.cache_creation)?,
            output_tokens: self.output?,
            cost_usd_micros: None,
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
                cost_usd_micros: None,
            })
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
