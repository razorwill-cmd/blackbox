//! Chart data derived from recorded events. Pure functions, tested natively.
//! Only reported usage is summed; nothing is estimated or filled in.
#![cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
use std::collections::BTreeMap;

use blackbox_core::{Event, EventKind};

/// One time bucket of activity.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Bin {
    pub start_ms: i64,
    pub end_ms: i64,
    pub requests: u64,
    pub responses: u64,
    pub checkpoints: u64,
    /// Responses with an HTTP status of 400 or more.
    pub failed: u64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    /// Responses in this bucket that reported usage.
    pub reported: u64,
    pub cost_usd_micros: u64,
    pub priced: u64,
}

#[cfg(test)]
impl Bin {
    pub fn events(&self) -> u64 {
        self.requests + self.responses + self.checkpoints
    }
}

/// Split the events' time span into at most `max` equal buckets of at least
/// one second. Events must be in time order; an empty slice gives no buckets.
pub fn bins<'a>(events: impl IntoIterator<Item = &'a Event>, max: usize) -> Vec<Bin> {
    let events: Vec<&Event> = events.into_iter().collect();
    let (Some(first), Some(last)) = (events.first(), events.last()) else {
        return Vec::new();
    };
    let start = first.created_at_ms;
    let span = (last.created_at_ms - start).max(0);
    let width = (span / max.max(1) as i64 + 1).max(1000);
    let count = (span / width + 1) as usize;
    let mut out: Vec<Bin> = (0..count)
        .map(|i| Bin {
            start_ms: start + i as i64 * width,
            end_ms: start + (i as i64 + 1) * width,
            ..Default::default()
        })
        .collect();
    for event in events {
        let index = (((event.created_at_ms - start).max(0)) / width) as usize;
        let bin = &mut out[index.min(count - 1)];
        match &event.kind {
            EventKind::Request { .. } => bin.requests += 1,
            EventKind::Snapshot => bin.checkpoints += 1,
            EventKind::Activity { .. } => {}
            EventKind::Response { usage, status, .. } => {
                bin.responses += 1;
                bin.failed += u64::from(*status >= 400);
                if let Some(usage) = usage {
                    bin.reported += 1;
                    bin.input_tokens = bin.input_tokens.saturating_add(usage.input_tokens);
                    bin.output_tokens = bin.output_tokens.saturating_add(usage.output_tokens);
                    if let Some(cost) = usage.cost_usd_micros {
                        bin.priced += 1;
                        bin.cost_usd_micros = bin.cost_usd_micros.saturating_add(cost);
                    }
                }
            }
        }
    }
    out
}

/// A server-side usage bucket as a chart bin.
pub fn from_bucket(bucket: &blackbox_core::UsageBucket, width_ms: i64) -> Bin {
    let t = &bucket.totals;
    Bin {
        start_ms: bucket.start_ms,
        end_ms: bucket.start_ms + width_ms,
        requests: t.requests,
        responses: t.responses,
        checkpoints: 0,
        failed: t.failed,
        input_tokens: t.input_tokens,
        output_tokens: t.output_tokens,
        reported: t.usage_reported,
        cost_usd_micros: t.cost_usd_micros,
        priced: t.priced,
    }
}

/// Requests per provider, most first.
pub fn providers<'a>(events: impl IntoIterator<Item = &'a Event>) -> Vec<(String, u64)> {
    ranked(events.into_iter().filter_map(|e| match &e.kind {
        EventKind::Request { provider, .. } => Some(provider.clone()),
        _ => None,
    }))
}

/// Requests per model named in the request body, most first. Requests with
/// no model field (or an omitted body) are counted as "Not identified".
pub fn models<'a>(events: impl IntoIterator<Item = &'a Event>) -> Vec<(String, u64)> {
    ranked(events.into_iter().filter_map(|e| {
        match &e.kind {
            EventKind::Request { body, .. } => Some(
                body.get("model")
                    .and_then(|m| m.as_str())
                    .filter(|m| !m.is_empty() && m.len() <= 120)
                    .map(str::to_owned)
                    .unwrap_or_else(|| NOT_IDENTIFIED.into()),
            ),
            _ => None,
        }
    }))
}

pub const NOT_IDENTIFIED: &str = "Not identified";

fn ranked(names: impl Iterator<Item = String>) -> Vec<(String, u64)> {
    let mut counts: BTreeMap<String, u64> = BTreeMap::new();
    for name in names {
        *counts.entry(name).or_default() += 1;
    }
    let mut list: Vec<_> = counts.into_iter().collect();
    list.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    list
}

#[cfg(test)]
mod tests {
    use super::*;
    use blackbox_core::TokenUsage;
    use serde_json::json;

    fn event(id: i64, at: i64, kind: EventKind) -> Event {
        Event {
            id,
            session_id: 1,
            branch_id: 1,
            created_at_ms: at,
            kind,
            snapshot_id: None,
            http: None,
        }
    }

    fn request(model: Option<&str>, provider: &str) -> EventKind {
        EventKind::Request {
            provider: provider.into(),
            body: model.map_or(json!({}), |m| json!({ "model": m })),
        }
    }

    fn response(usage: Option<(u64, u64, Option<u64>)>) -> EventKind {
        EventKind::Response {
            request_id: 0,
            status: 200,
            body: json!({}),
            usage: usage.map(
                |(input_tokens, output_tokens, cost_usd_micros)| TokenUsage {
                    input_tokens,
                    output_tokens,
                    cost_usd_micros,
                    ..Default::default()
                },
            ),
        }
    }

    #[test]
    fn events_fall_into_equal_buckets_with_only_reported_usage() {
        let events = [
            event(1, 0, EventKind::Snapshot),
            event(2, 500, request(Some("a"), "anthropic")),
            event(3, 900, response(Some((10, 2, Some(7))))),
            event(4, 60_000, request(Some("a"), "anthropic")),
            event(5, 60_100, response(None)),
            event(6, 120_000, response(Some((5, 1, None)))),
        ];
        let bins = bins(&events, 4);
        assert_eq!(bins.len(), 4);
        assert_eq!(bins[0].start_ms, 0);
        assert!(bins.windows(2).all(|w| w[0].end_ms == w[1].start_ms));
        assert_eq!(
            (bins[0].checkpoints, bins[0].requests, bins[0].responses),
            (1, 1, 1)
        );
        assert_eq!(
            (
                bins[0].input_tokens,
                bins[0].cost_usd_micros,
                bins[0].priced
            ),
            (10, 7, 1)
        );
        let total: u64 = bins.iter().map(Bin::events).sum();
        assert_eq!(total, 6);
        // The unreported response adds no tokens and counts as unreported.
        assert_eq!(bins.iter().map(|b| b.reported).sum::<u64>(), 2);
        assert_eq!(bins.iter().map(|b| b.priced).sum::<u64>(), 1);
        assert_eq!(bins.last().unwrap().output_tokens, 1);
    }

    #[test]
    fn short_or_empty_histories() {
        assert!(bins(&[], 24).is_empty());
        let one = [
            event(1, 5, EventKind::Snapshot),
            event(2, 5, EventKind::Snapshot),
        ];
        let bins = bins(&one, 24);
        assert_eq!(bins.len(), 1);
        assert_eq!(bins[0].checkpoints, 2);
    }

    #[test]
    fn providers_and_models_rank_by_requests() {
        let events = [
            event(1, 0, request(Some("claude-opus-5-5"), "anthropic")),
            event(2, 1, request(Some("claude-opus-5-5"), "anthropic")),
            event(3, 2, request(Some("gpt-x"), "openai")),
            event(4, 3, request(None, "llama")),
            event(5, 4, response(None)),
        ];
        assert_eq!(
            providers(&events),
            [
                ("anthropic".into(), 2),
                ("llama".into(), 1),
                ("openai".into(), 1)
            ]
        );
        assert_eq!(
            models(&events),
            [
                ("claude-opus-5-5".into(), 2),
                (NOT_IDENTIFIED.into(), 1),
                ("gpt-x".into(), 1)
            ]
        );
    }
}
