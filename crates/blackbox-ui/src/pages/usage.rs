//! Tokens, cost and traffic by provider, model and time, from
//! `GET /api/stats/usage`. Nothing here is estimated beyond list-price cost.
use blackbox_core::{UsageGroup, UsageStats, UsageTotals};
use leptos::prelude::*;

use super::PageHeader;
use crate::{
    analytics::{self, Bin, NOT_IDENTIFIED},
    app::{Icon, bounded, count, dollars},
    charts::{CostLine, Series, StackedBars},
    recorder::{Recorder, get},
};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Scope {
    Session,
    All,
}

static TOKENS: [Series; 2] = [
    Series {
        label: "Input",
        class: "series-1",
        value: |b: &Bin| b.input_tokens,
    },
    Series {
        label: "Output",
        class: "series-4",
        value: |b: &Bin| b.output_tokens,
    },
];
static TRAFFIC: [Series; 2] = [
    Series {
        label: "Succeeded",
        class: "series-2",
        value: |b: &Bin| b.responses.saturating_sub(b.failed),
    },
    Series {
        label: "Failed",
        class: "series-danger",
        value: |b: &Bin| b.failed,
    },
];

#[component]
pub fn Usage(recorder: Recorder) -> impl IntoView {
    let scope = RwSignal::new(Scope::Session);
    let reload = RwSignal::new(0u32);
    // New traffic in the open session refreshes the figures.
    Effect::new(move |_| {
        recorder.events.with(|e| e.len());
        reload.update(|n| *n += 1);
    });
    let key = Memo::new(move |_| match scope.get() {
        Scope::Session => recorder.session.get().map(Some),
        Scope::All => Some(None),
    });
    let data = LocalResource::new(move || {
        let key = key.get();
        reload.track();
        async move {
            let key = key?;
            let path = match key {
                Some(id) => format!("/api/stats/usage?session={id}"),
                None => "/api/stats/usage".into(),
            };
            Some((
                key,
                get::<UsageStats>(&path).await.map_err(|e| e.to_string()),
            ))
        }
    });
    // Only the answer for the current scope counts, so a slow request for an
    // earlier choice never replaces a newer one.
    let current = Memo::new(move |_| {
        let key = key.get()?;
        data.with(|d| {
            d.as_ref()
                .and_then(Option::as_ref)
                .filter(|(k, _)| *k == key)
                .map(|(_, r)| r.clone())
        })
    });
    let stats = Memo::new(move |_| current.get().and_then(Result::ok));
    let bins = Signal::derive(move || {
        stats.with(|s| {
            s.as_ref()
                .map(|s| {
                    s.buckets
                        .iter()
                        .map(|b| analytics::from_bucket(b, s.bucket_ms))
                        .collect()
                })
                .unwrap_or_default()
        })
    });
    let expected =
        Signal::derive(move || stats.with(|s| s.as_ref().map_or(0, |s| s.total.usage_expected)));
    let subtitle = Signal::derive(move || match scope.get() {
        Scope::All => "All sessions in this project".to_owned(),
        Scope::Session => recorder.session.get().map_or_else(
            || "No session selected".into(),
            |id| format!("Session #{id}"),
        ),
    });
    view! {
        <PageHeader title="Tokens & cost" subtitle>
            <div class="switch" role="group" aria-label="Scope">
                <button class:chosen=move || scope.get() == Scope::Session aria-pressed=move || (scope.get() == Scope::Session).to_string()
                    on:click=move |_| scope.set(Scope::Session)>"This session"</button>
                <button class:chosen=move || scope.get() == Scope::All aria-pressed=move || (scope.get() == Scope::All).to_string()
                    on:click=move |_| scope.set(Scope::All)>"All sessions"</button>
            </div>
        </PageHeader>
        <p class="note">"Token counts are what providers reported. Cost is estimated from list prices and is not an invoice. "
            <b>"≥"</b>" marks a total that leaves out responses with no reported usage or price; "<b>"—"</b>" means nothing was reported."</p>
        {move || match current.get() {
            None if key.with(Option::is_none) => view!{<div class="empty"><Icon name="chart"/><b>"No session selected"</b></div>}.into_any(),
            None => view!{<p class="quiet" role="status">"Loading usage…"</p>}.into_any(),
            Some(Err(e)) => view!{<div class="banner danger" role="alert">{format!("Could not load usage. {e}")}
                <button class="button" on:click=move |_| reload.update(|n| *n += 1)>"Retry"</button></div>}.into_any(),
            Some(Ok(stats)) => view!{<Totals totals=stats.total.clone()/>}.into_any(),
        }}
        <div class="chart-grid">
            <section class="panel chart-panel" aria-label="Tokens over time"><div class="panel-head"><div class="heading"><Icon name="chart"/><h2>"Reported tokens over time"</h2></div></div>
                <div class="chart-body"><StackedBars bins series=&TOKENS unit="tokens" empty="No response reported token usage."/></div></section>
            <section class="panel chart-panel" aria-label="Estimated cost over time"><div class="panel-head"><div class="heading"><Icon name="chart"/><h2>"Estimated cost over time"</h2></div></div>
                <div class="chart-body"><CostLine bins expected/></div></section>
            <section class="panel chart-panel" aria-label="Responses over time"><div class="panel-head"><div class="heading"><Icon name="chart"/><h2>"Responses over time"</h2></div></div>
                <div class="chart-body"><StackedBars bins series=&TRAFFIC unit="responses" empty="No responses recorded."/></div></section>
        </div>
        {move || stats.get().map(|s| view!{<Breakdown groups=s.groups/>})}
    }
}

/// "≥ x" when part is unknown, "—" when all is: never a made-up zero.
fn tokens(t: &UsageTotals, value: u64) -> String {
    bounded(t.usage_reported, t.usage_expected, count(value))
}

fn cache(t: &UsageTotals, value: u64) -> String {
    if t.cache_reported == 0 {
        "—".into()
    } else {
        bounded(t.cache_reported, t.usage_reported, count(value))
    }
}

fn cost(t: &UsageTotals) -> String {
    bounded(t.priced, t.usage_expected, dollars(t.cost_usd_micros))
}

fn coverage(known: u64, expected: u64) -> String {
    if expected == 0 {
        "—".into()
    } else {
        format!("{known} of {expected}")
    }
}

#[component]
fn Totals(totals: UsageTotals) -> impl IntoView {
    let t = totals;
    let cards = [
        (
            "Requests",
            count(t.requests),
            format!("{} responses", count(t.responses)),
            "Requests sent through the proxy.",
        ),
        (
            "Failed responses",
            count(t.failed),
            format!("of {}", count(t.responses)),
            "Responses with an HTTP status of 400 or more.",
        ),
        (
            "Reported tokens",
            tokens(&t, t.input_tokens.saturating_add(t.output_tokens)),
            format!(
                "{} input · {} output",
                tokens(&t, t.input_tokens),
                tokens(&t, t.output_tokens)
            ),
            "Input includes tokens read from or written to the prompt cache.",
        ),
        (
            "Cache reads",
            cache(&t, t.cache_read_tokens),
            format!("{} written", cache(&t, t.cache_write_tokens)),
            "Prompt-cache tokens, from responses that reported them. Part of the input total.",
        ),
        (
            "Estimated cost",
            cost(&t),
            format!("{} responses priced", coverage(t.priced, t.usage_expected)),
            "Estimated from list prices, not your invoice.",
        ),
        (
            "Usage reported",
            coverage(t.usage_reported, t.usage_expected),
            "inference responses".to_owned(),
            "Successful inference responses that reported token usage.",
        ),
        (
            "Interrupted",
            count(t.interrupted),
            "bodies that ended early".to_owned(),
            "Requests or responses whose connection closed before the body finished.",
        ),
        (
            "Omitted",
            count(t.omitted),
            "size placeholders".to_owned(),
            "Bodies stored only by size: too large, or the recorder was short of memory.",
        ),
    ];
    view! {
        <section class="metrics wide" aria-label="Usage totals">
            {cards.into_iter().map(|(label, value, detail, help)| view!{
                <article class="metric" title=help>
                    <div class="metric-label">{label}</div>
                    <strong class="metric-value">{value}</strong>
                    <small class="metric-detail">{detail}</small>
                </article>
            }).collect_view()}
        </section>
    }
}

#[component]
fn Breakdown(groups: Vec<UsageGroup>) -> impl IntoView {
    view! {
        <section class="panel table-panel" aria-label="By provider and model">
            <div class="panel-head"><div class="heading"><Icon name="list"/><h2>"By provider and model"</h2></div></div>
            {if groups.is_empty() {
                view!{<div class="empty"><Icon name="chart"/><b>"No requests recorded"</b></div>}.into_any()
            } else {
                view!{<table class="data-table">
                    <caption class="sr-only">"Requests, failures, captures, tokens and cost by provider route and model"</caption>
                    <thead><tr>
                        <th scope="col"><span class="th">"Provider"</span></th><th scope="col"><span class="th">"Model"</span></th>
                        {["Requests", "Failed", "Interrupted", "Omitted", "Input tokens", "Output tokens", "Cache read", "Cache write", "Est. cost", "Usage reported"]
                            .into_iter().map(|h| view!{<th scope="col" class="num"><span class="th">{h}</span></th>}).collect_view()}
                    </tr></thead>
                    <tbody>{groups.into_iter().map(|g| { let t = g.totals; view!{<tr>
                        <td class="mono">{g.provider}</td>
                        <td class="mono">{g.model.unwrap_or_else(|| NOT_IDENTIFIED.into())}</td>
                        <td class="num mono">{count(t.requests)}</td>
                        <td class="num mono">{count(t.failed)}</td>
                        <td class="num mono">{count(t.interrupted)}</td>
                        <td class="num mono">{count(t.omitted)}</td>
                        <td class="num mono">{tokens(&t, t.input_tokens)}</td>
                        <td class="num mono">{tokens(&t, t.output_tokens)}</td>
                        <td class="num mono">{cache(&t, t.cache_read_tokens)}</td>
                        <td class="num mono">{cache(&t, t.cache_write_tokens)}</td>
                        <td class="num mono">{cost(&t)}</td>
                        <td class="num mono">{coverage(t.usage_reported, t.usage_expected)}</td>
                    </tr>}}).collect_view()}</tbody>
                </table>}.into_any()
            }}
        </section>
    }
}
