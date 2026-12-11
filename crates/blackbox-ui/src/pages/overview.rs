use blackbox_core::EventKind;
use leptos::prelude::*;

use super::PageHeader;
use crate::{
    app::{Icon, count, dollars, event_type, summary, time},
    recorder::Recorder,
    route::Page,
    shell::Router,
};

/// How many of the newest events the overview lists.
const RECENT: usize = 8;

#[component]
pub fn Overview(recorder: Recorder) -> impl IntoView {
    let subtitle = Signal::derive(move || {
        let id = recorder.session.get();
        recorder
            .sessions
            .with(|sessions| match id.and_then(|id| sessions.get(&id)) {
                Some(session) => format!("{} · session #{}", session.name, session.id),
                None if recorder.loading.get() => "Loading…".into(),
                None => "No recording session yet".into(),
            })
    });
    view! {
        <PageHeader title="Overview" subtitle/>
        {move || recorder.sessions_error.get().or_else(|| recorder.history_error.get())
            .filter(|_| !recorder.signed_out.get())
            .map(|msg| view!{
                <div class="banner danger" role="alert">{msg}<button class="button" on:click=move |_| recorder.refresh()>"Retry"</button></div>
            })}
        <Metrics recorder/>
        <Recent recorder/>
    }
}

#[component]
fn Metrics(recorder: Recorder) -> impl IntoView {
    let metrics = Memo::new(move |_| {
        recorder.events.with(|rows| {
            let (mut req, mut res, mut snap) = (0, 0, 0);
            let (mut input, mut output, mut micros) = (0_u64, 0_u64, 0_u64);
            let (mut measured, mut priced, mut billable) = (0, 0, 0);
            for e in rows.values() {
                match &e.kind {
                    EventKind::Request { .. } => req += 1,
                    EventKind::Snapshot => snap += 1,
                    EventKind::Response { usage, .. } => {
                        res += 1;
                        if crate::comparison::expects_usage(e) {
                            billable += 1;
                        }
                        if let Some(u) = usage {
                            measured += 1;
                            input = input.saturating_add(u.input_tokens);
                            output = output.saturating_add(u.output_tokens);
                            if let Some(cost) = u.cost_usd_micros {
                                priced += 1;
                                micros = micros.saturating_add(cost);
                            }
                        }
                    }
                }
            }
            // Unknown is not zero, and a partial total is only a lower bound.
            let reported = |known, value: String| {
                if known == 0 {
                    "—".to_string()
                } else if known < billable {
                    format!("≥ {value}")
                } else {
                    value
                }
            };
            let branches = recorder.branches.with(|b| b.len());
            [
                (
                    count(rows.len() as u64),
                    format!("{req} requests · {res} responses"),
                ),
                (
                    count(snap),
                    format!(
                        "{branches} recording {}",
                        if branches == 1 { "branch" } else { "branches" }
                    ),
                ),
                (
                    reported(measured, count(input.saturating_add(output))),
                    if measured == 0 {
                        "No usage reported".into()
                    } else {
                        format!("{} input · {} output", count(input), count(output))
                    },
                ),
                (
                    reported(priced, dollars(micros)),
                    if priced == 0 {
                        "No priced model in this session".into()
                    } else {
                        format!("From list prices · {priced} of {billable} responses priced")
                    },
                ),
            ]
        })
    });
    const CARDS: [(&str, &str, &str); 4] = [
        (
            "Total events",
            "events",
            "Every request, response and checkpoint recorded in this session.",
        ),
        (
            "Checkpoints",
            "checkpoint",
            "Workspace snapshots: one before each turn that can use tools, plus manual ones.",
        ),
        (
            "Reported tokens",
            "tokens",
            "Input plus output tokens the provider reported. ≥ means some responses reported no usage; — means none did.",
        ),
        (
            "Estimated cost",
            "cost",
            "Estimated from list prices, not your invoice. ≥ means some responses could not be priced; — means none could.",
        ),
    ];
    view! {<section class="metrics" aria-label="Session metrics">
        {CARDS.into_iter().enumerate().map(|(i, (label, icon, help))| view!{
            <article class="metric" title=help>
                <div class="metric-label">{label}<Icon name=icon/></div>
                <strong class="metric-value">{move || metrics.with(|m| m[i].0.clone())}</strong>
                <small class="metric-detail">{move || metrics.with(|m| m[i].1.clone())}</small>
            </article>
        }).collect_view()}
    </section>}
}

#[component]
fn Recent(recorder: Recorder) -> impl IntoView {
    let router = expect_context::<Router>();
    let rows = Memo::new(move |_| {
        recorder.events.with(|events| {
            events
                .values()
                .rev()
                .take(RECENT)
                .cloned()
                .collect::<Vec<_>>()
        })
    });
    view! {
        <section class="panel recent" aria-labelledby="recent-title">
            <div class="panel-head"><div class="heading"><Icon name="events"/><h2 id="recent-title">"Recent activity"</h2></div>
                <a class="button ghost" href=Page::Timeline.hash() on:click=move |ev| { ev.prevent_default(); router.go(Page::Timeline); }>
                    "Open timeline"<Icon name="next"/></a></div>
            {move || if rows.with(Vec::is_empty) {
                view!{<div class="empty"><Icon name="events"/>
                    <b>{move || if recorder.loading.get() { "Loading…" } else { "Nothing recorded yet" }}</b>
                    <small>"Point your agent at the proxy, or press Checkpoint to capture the workspace now."</small></div>}.into_any()
            } else {
                view!{<ol class="activity">
                    <For each=move || rows.get() key=|e| e.id children=move |e| {
                        let id = e.id;
                        let kind = event_type(&e);
                        view!{<li><button class="activity-row" on:click=move |_| { recorder.cursor.set(Some(id)); router.go(Page::Timeline); }>
                            <span class="kind" data-kind=kind>{kind}</span>
                            <code class="activity-id">{format!("#{id}")}</code>
                            <span class="activity-summary">{summary(&e)}</span>
                            <time>{format!("{} UTC", time(e.created_at_ms))}</time>
                        </button></li>}
                    }/>
                </ol>}.into_any()
            }}
        </section>
    }
}
