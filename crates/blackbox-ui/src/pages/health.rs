//! The live recorder: where it writes, its memory accounting and what it had
//! to drop, polled from `GET /api/recorder`.
use std::{
    collections::VecDeque,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use blackbox_core::RecorderStatus;
use gloo_timers::future::TimeoutFuture;
use leptos::{prelude::*, task::spawn_local};

use super::PageHeader;
use crate::{
    app::{Icon, count, date_time},
    recorder::{ApiError, Recorder, get},
    route::Page,
    shell::Router,
};

/// Samples kept for the chart: ten minutes at the normal interval.
const HISTORY: usize = 120;
const INTERVAL_MS: u32 = 5_000;
const MAX_BACKOFF_MS: u32 = 60_000;

#[derive(Clone, PartialEq)]
struct Sample {
    at_ms: i64,
    reserved: u64,
}

#[derive(Clone, PartialEq)]
enum Poll {
    Waiting,
    Ok,
    /// The server has no recording proxy (for example `blackbox mcp`).
    Absent,
    Failed(String, u32),
}

fn now_ms() -> i64 {
    js_sys::Date::now() as i64
}

fn mib(bytes: u64) -> String {
    crate::format::bytes(bytes)
}

fn duration(ms: i64) -> String {
    let s = ms.max(0) / 1000;
    match s {
        0..60 => format!("{s}s"),
        60..3600 => format!("{}m {}s", s / 60, s % 60),
        3600..86_400 => format!("{}h {}m", s / 3600, s / 60 % 60),
        _ => format!("{}d {}h", s / 86_400, s / 3600 % 24),
    }
}

#[component]
pub fn RecorderHealth(recorder: Recorder) -> impl IntoView {
    let router = expect_context::<Router>();
    let status = RwSignal::new(None::<RecorderStatus>);
    let samples = RwSignal::new(VecDeque::<Sample>::new());
    let poll = RwSignal::new(Poll::Waiting);
    let now = RwSignal::new(now_ms());
    let alive = Arc::new(AtomicBool::new(true));
    // Set by "Retry now" to cut a backoff wait short.
    let nudge = Arc::new(AtomicBool::new(false));
    let retry = {
        let nudge = nudge.clone();
        move |_| nudge.store(true, Ordering::Relaxed)
    };
    {
        let alive = alive.clone();
        on_cleanup(move || alive.store(false, Ordering::Relaxed));
    }
    spawn_local(async move {
        let mut wait = INTERVAL_MS;
        while alive.load(Ordering::Relaxed) {
            // Pause while the tab is hidden; check again shortly.
            if document().hidden() {
                TimeoutFuture::new(1_000).await;
                continue;
            }
            match get::<RecorderStatus>("/api/recorder").await {
                Ok(s) => {
                    if !alive.load(Ordering::Relaxed) {
                        break;
                    }
                    let at = now_ms();
                    samples.update(|q| {
                        q.push_back(Sample {
                            at_ms: at,
                            reserved: s.reserved_bytes,
                        });
                        while q.len() > HISTORY {
                            q.pop_front();
                        }
                    });
                    recorder.recording.set(Some(s.session_id));
                    status.set(Some(s));
                    poll.set(Poll::Ok);
                    now.set(at);
                    wait = INTERVAL_MS;
                }
                Err(ApiError::Http(404, _)) => {
                    if alive.load(Ordering::Relaxed) {
                        poll.set(Poll::Absent);
                    }
                    break;
                }
                Err(e) => {
                    if !alive.load(Ordering::Relaxed) {
                        break;
                    }
                    wait = (wait * 2).min(MAX_BACKOFF_MS);
                    poll.set(Poll::Failed(e.to_string(), wait / 1000));
                }
            }
            // Sleep in short slices so "Retry now" and leaving the page act quickly.
            let mut slept = 0;
            while slept < wait
                && alive.load(Ordering::Relaxed)
                && !nudge.swap(false, Ordering::Relaxed)
            {
                TimeoutFuture::new(250).await;
                slept += 250;
            }
        }
    });
    let subtitle = Signal::derive(move || match poll.get() {
        Poll::Waiting => "Connecting…".to_owned(),
        Poll::Ok => "Live · updates every 5 seconds while this tab is visible".to_owned(),
        Poll::Absent => "No recording proxy".to_owned(),
        Poll::Failed(_, s) => format!("Not responding · retrying in {s}s"),
    });
    view! {
        <PageHeader title="Recorder health" subtitle/>
        {move || match poll.get() {
            Poll::Absent => Some(view!{<div class="banner">"This server does not run the recording proxy, so there is nothing to monitor. Start it with "<code>"blackbox start"</code>"."</div>}.into_any()),
            Poll::Failed(e, s) => Some(view!{<div class="banner danger" role="alert">{format!("Could not reach the recorder. {e} Retrying in {s} seconds. ")}
                {if e.contains("401") { "Open the Dashboard link that blackbox start prints to sign in again." } else { "Check that blackbox start is still running." }}
                <button class="button" on:click=retry.clone()>"Retry now"</button></div>}.into_any()),
            _ => None,
        }}
        {move || status.get().map(|s| {
            let used = if s.budget_bytes == 0 { 0.0 } else { s.reserved_bytes as f64 / s.budget_bytes as f64 * 100.0 };
            let peak = if s.budget_bytes == 0 { 0.0 } else { s.high_water_bytes as f64 / s.budget_bytes as f64 * 100.0 };
            let dropped = s.omitted_for_budget + s.omitted_for_queue + s.rejected_uploads + s.omitted_for_quota;
            let session = s.session_id;
            view!{
                <section class="metrics" aria-label="Recorder">
                    <article class="metric"><div class="metric-label">"Recording into"</div>
                        <strong class="metric-value"><button class="link-button" on:click=move |_| { recorder.select_session(session); router.go(Page::Timeline); }>{format!("Session #{session}")}</button></strong>
                        <small class="metric-detail">{format!("Branch #{}", s.branch_id)}</small></article>
                    <article class="metric"><div class="metric-label">"Uptime"</div>
                        <strong class="metric-value">{move || duration(now.get() - s.started_at_ms)}</strong>
                        <small class="metric-detail">{format!("since {} {}", date_time(s.started_at_ms), crate::format::zone())}</small></article>
                    <article class="metric" title="Credential formats such as API keys are masked before bodies are stored."><div class="metric-label">"Secret masking"</div>
                        <strong class="metric-value">{if s.redact { "On" } else { "Off" }}</strong>
                        <small class="metric-detail">{if s.redact { "Known credentials stored as [REDACTED]" } else { "Bodies stored exactly as sent" }}</small></article>
                    <article class="metric" class:alert={dropped > 0} title="Bodies stored only by size, and uploads refused, because memory or the storage quota ran short."><div class="metric-label">"Dropped captures"</div>
                        <strong class="metric-value">{count(dropped)}</strong>
                        <small class="metric-detail">{format!("{} budget · {} queue · {} refused{}", s.omitted_for_budget, s.omitted_for_queue, s.rejected_uploads,
                            if s.storage_quota_bytes.is_some() { format!(" · {} quota", s.omitted_for_quota) } else { String::new() })}</small></article>
                </section>
                <section class="panel" aria-label="Memory budget">
                    <div class="panel-head"><div class="heading"><Icon name="gauge"/><h2>"Memory budget"</h2></div>
                        <small>{format!("{} of {} reserved", mib(s.reserved_bytes), mib(s.budget_bytes))}</small></div>
                    <div class="budget">
                        <div class="meter" role="meter" aria-label="Reserved memory" aria-valuemin="0" aria-valuemax=s.budget_bytes aria-valuenow=s.reserved_bytes
                            aria-valuetext=format!("{} of {} reserved, peak {}", mib(s.reserved_bytes), mib(s.budget_bytes), mib(s.high_water_bytes))>
                            <i style:width=format!("{used:.1}%")></i>
                            <b class="peak" style:left=format!("{peak:.1}%") title=format!("Peak {}", mib(s.high_water_bytes))></b>
                        </div>
                        <div class="meter-legend"><span>{format!("Now {}", mib(s.reserved_bytes))}</span><span>{format!("Peak {}", mib(s.high_water_bytes))}</span><span>{format!("Budget {}", mib(s.budget_bytes))}</span></div>
                        <ReservedChart samples budget=s.budget_bytes/>
                        <p class="note">"These figures are the recorder's own accounting of memory held for bodies, not the process's total memory. HTTP buffers and allocator overhead come on top."</p>
                    </div>
                </section>
                {s.storage_quota_bytes.map(|quota| {
                    let stored = s.stored_bytes;
                    let over = stored.is_some_and(|b| b >= quota);
                    let pct = stored.map_or(0.0, |b| (b as f64 / quota as f64 * 100.0).min(100.0));
                    view!{<section class="panel" aria-label="Storage quota">
                        <div class="panel-head"><div class="heading"><Icon name="disk"/><h2>"Storage quota"</h2></div>
                            <small>{match stored { Some(b) => format!("{} of {} stored", mib(b), mib(quota)), None => format!("— of {} stored (measuring)", mib(quota)) }}</small></div>
                        <div class="budget">
                            {over.then(|| view!{<div class="banner warn" role="status">"Over the quota: new request and response bodies are stored as placeholders. Checkpoints and token usage are still recorded. Free space on the "<a href=Page::Storage.hash()>"Storage"</a>" page, or raise the quota under "<a href=Page::Settings.hash()>"Settings"</a>"."</div>})}
                            <div class="meter" role="meter" aria-label="Stored history against the quota" aria-valuemin="0" aria-valuemax=quota aria-valuenow=stored.unwrap_or(0)
                                aria-valuetext=stored.map_or_else(|| "Not measured yet".to_owned(), |b| format!("{} of {}", mib(b), mib(quota)))>
                                <i style:width=format!("{pct:.1}%")></i></div>
                            <p class="note">"Measured every 10 seconds: the database and stored file contents in "<code>".blackbox"</code>"."</p>
                        </div>
                    </section>}
                })}
                {(dropped > 0).then(|| view!{<section class="panel" aria-label="Troubleshooting"><div class="panel-head"><div class="heading"><Icon name="info"/><h2>"Why captures were dropped"</h2></div></div>
                    <ul class="tips">
                        {(s.omitted_for_budget > 0).then(|| view!{<li>"The memory budget filled up, so some bodies were stored only by size. Traffic was not slowed. Raise the budget with "<code>"blackbox start --memory-budget <MiB>"</code>" or "<code>"memory_budget_mib"</code>" in "<code>".blackbox/config.toml"</code>"."</li>})}
                        {(s.omitted_for_queue > 0).then(|| view!{<li>"A stream outpaced the recorder by more than 16 MiB, so its copy was dropped while forwarding continued. This usually means the disk is slow or busy."</li>})}
                        {(s.rejected_uploads > 0).then(|| view!{<li>"Some inference uploads got 503 because no budget freed up in time. Agents normally retry; a larger budget avoids it."</li>})}
                        {(s.omitted_for_quota > 0).then(|| view!{<li>"The stored history reached its storage quota, so some bodies were stored only by size. Their token usage was still recorded. Run garbage collection on the Storage page or raise "<code>"storage_quota_mib"</code>"."</li>})}
                    </ul></section>})}
            }
        })}
    }
}

/// Reserved bytes over the polled samples, scaled to the budget.
#[component]
fn ReservedChart(samples: RwSignal<VecDeque<Sample>>, budget: u64) -> impl IntoView {
    const W: f64 = 600.0;
    const H: f64 = 100.0;
    view! {
        <figure class="chart">
            {move || samples.with(|q| {
                if q.len() < 2 {
                    return view!{<div class="chart-empty small">"Collecting samples…"</div>}.into_any();
                }
                let max = budget.max(1) as f64;
                let n = (q.len() - 1) as f64;
                let points = q.iter().enumerate()
                    .map(|(i, s)| format!("{:.1},{:.1}", i as f64 / n * W, H - s.reserved as f64 / max * H))
                    .collect::<Vec<_>>().join(" ");
                let span = q.back().map(|b| b.at_ms).unwrap_or(0) - q.front().map(|f| f.at_ms).unwrap_or(0);
                view!{
                    <div class="chart-plot short"><svg viewBox=format!("0 0 {W} {H}") preserveAspectRatio="none" aria-hidden="true">
                        <line class="chart-axis" x1="0" y1=H x2=W y2=H/>
                        <polygon class="series-area" points=format!("0,{H} {points} {W},{H}")/>
                        <polyline class="series-line" points=points fill="none" vector-effect="non-scaling-stroke"/>
                    </svg></div>
                    <figcaption class="chart-legend"><span>{format!("Reserved memory over the last {}", duration(span))}</span>
                        <span>"Kept in this tab only"</span></figcaption>
                }.into_any()
            })}
        </figure>
    }
}
