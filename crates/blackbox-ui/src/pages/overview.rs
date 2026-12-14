use blackbox_core::{EventKind, GuardrailStatus, ProjectEntry, SearchHit, SessionStats};
use leptos::prelude::*;

use super::PageHeader;
use crate::{
    analytics::{self, Bin},
    app::{Icon, bounded, count, dollars, event_type, summary, time},
    charts::{CostLine, Ranking, Series, StackedBars},
    prefs::Preferences,
    recorder::{Recorder, get},
    route::Page,
    shell::Router,
};

/// How many of the newest events the overview lists.
const RECENT: usize = 8;
/// Time buckets in the activity charts.
const BUCKETS: usize = 24;

/// Everything the overview can show, in order: (ID, title, explanation).
const ITEMS: [(&str, &str, &str); 12] = [
    (
        "events",
        "Total events",
        "Every request, response and checkpoint recorded in this session.",
    ),
    (
        "checkpoints",
        "Checkpoints",
        "Workspace snapshots: one before each turn that can use tools, plus manual ones.",
    ),
    (
        "tokens",
        "Reported tokens",
        "Input plus output tokens the provider reported. ≥ means some responses reported no usage; — means none did.",
    ),
    (
        "cost",
        "Estimated cost",
        "Estimated from list prices, not your invoice. ≥ means some responses could not be priced; — means none could.",
    ),
    (
        "failed",
        "Failed responses",
        "Responses with an HTTP status of 400 or more, such as rate limits and overloads.",
    ),
    (
        "incomplete",
        "Incomplete recordings",
        "Bodies that ended early (a dropped connection) or were stored only as a size placeholder because they were too large or memory was short.",
    ),
    (
        "activity",
        "Activity over time",
        "Requests, responses and checkpoints per time slice.",
    ),
    (
        "token-chart",
        "Tokens over time",
        "Reported input and output tokens per time slice. Responses without reported usage add nothing.",
    ),
    (
        "cost-chart",
        "Estimated cost over time",
        "Running total of the estimated cost.",
    ),
    (
        "providers",
        "Providers",
        "Requests sent to each provider route.",
    ),
    (
        "models",
        "Models",
        "Requests per model named in the request body.",
    ),
    (
        "recent",
        "Recent activity",
        "The newest events. Select one to open it on the timeline.",
    ),
];

fn info(id: &str) -> (&'static str, &'static str) {
    ITEMS
        .iter()
        .find(|item| item.0 == id)
        .map(|item| (item.1, item.2))
        .unwrap_or(("", ""))
}

#[derive(Clone, PartialEq, Default)]
struct Totals {
    events: u64,
    requests: u64,
    responses: u64,
    checkpoints: u64,
    failed: u64,
    incomplete: u64,
    expected: u64,
    reported: u64,
    priced: u64,
    input: u64,
    output: u64,
    micros: u64,
}

#[component]
pub fn Overview(recorder: Recorder) -> impl IntoView {
    let prefs = expect_context::<Preferences>();
    let customizing = RwSignal::new(false);
    let shown = move |id: &'static str| prefs.hidden.with(|hidden| !hidden.iter().any(|h| h == id));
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
    // With older history not loaded, the session's totals come from the
    // server, which counts every event. Refetched as new events arrive.
    let server = LocalResource::new(move || {
        let session = recorder.session.get();
        let older = recorder.older.get();
        recorder.events.with(|e| e.len());
        async move {
            let id = session.filter(|_| older)?;
            let all = get::<Vec<SessionStats>>("/api/stats/sessions").await.ok()?;
            all.into_iter().find(|s| s.session_id == id)
        }
    });
    let complete = Memo::new(move |_| {
        if !recorder.older.get() {
            return None;
        }
        let id = recorder.session.get()?;
        server
            .get()
            .flatten()
            .filter(|s| s.session_id == id)
            .map(|s| Totals {
                events: s.events,
                requests: s.requests,
                responses: s.responses,
                checkpoints: s.checkpoints,
                failed: s.failed_responses,
                incomplete: s.incomplete,
                expected: s.usage_expected,
                reported: s.usage_reported,
                priced: s.priced,
                input: s.input_tokens,
                output: s.output_tokens,
                micros: s.cost_usd_micros,
            })
    });
    // Counted from loaded events while the server's totals are not in yet.
    let partial = Signal::derive(move || recorder.older.get() && complete.with(Option::is_none));
    let totals = Memo::new(move |_| {
        if let Some(t) = complete.get() {
            return t;
        }
        recorder.events.with(|rows| {
            let mut t = Totals::default();
            for e in rows.values() {
                t.events += 1;
                if e.http.as_ref().is_some_and(|h| !h.complete) || body_omitted(&e.kind) {
                    t.incomplete += 1;
                }
                match &e.kind {
                    EventKind::Request { .. } => t.requests += 1,
                    EventKind::Snapshot => t.checkpoints += 1,
                    EventKind::Activity { .. } => {}
                    EventKind::Response { usage, status, .. } => {
                        t.responses += 1;
                        if *status >= 400 {
                            t.failed += 1;
                        }
                        if crate::comparison::expects_usage(e) {
                            t.expected += 1;
                        }
                        if let Some(u) = usage {
                            t.reported += 1;
                            t.input = t.input.saturating_add(u.input_tokens);
                            t.output = t.output.saturating_add(u.output_tokens);
                            if let Some(cost) = u.cost_usd_micros {
                                t.priced += 1;
                                t.micros = t.micros.saturating_add(cost);
                            }
                        }
                    }
                }
            }
            t
        })
    });
    let bins = Signal::derive(move || {
        recorder
            .events
            .with(|map| analytics::bins(map.values().map(|e| e.as_ref()), BUCKETS))
    });
    let providers = Signal::derive(move || {
        recorder
            .events
            .with(|map| analytics::providers(map.values().map(|e| e.as_ref())))
    });
    let models = Signal::derive(move || {
        recorder
            .events
            .with(|map| analytics::models(map.values().map(|e| e.as_ref())))
    });
    let expected = Signal::derive(move || totals.with(|t| t.expected));
    let branches = move || recorder.branches.with(|b| b.len());

    let card = move |id: &'static str,
                     value: Signal<String>,
                     detail: Signal<String>,
                     icon: &'static str| {
        let (label, help) = info(id);
        view! {
            <Show when=move || shown(id)>
                <article class="metric" title=help>
                    <div class="metric-label">{label}<Icon name=icon/></div>
                    <strong class="metric-value">{move || {
                        let v = value.get();
                        if partial.get() && v != "—" && !v.starts_with('≥') { format!("≥ {v}") } else { v }
                    }}</strong>
                    <small class="metric-detail">{move || detail.get()}</small>
                </article>
            </Show>
        }
    };
    let t = move |f: fn(&Totals) -> String| Signal::derive(move || totals.with(f));
    static ACTIVITY: [Series; 3] = [
        Series {
            label: "Requests",
            class: "series-1",
            value: |b: &Bin| b.requests,
        },
        Series {
            label: "Responses",
            class: "series-2",
            value: |b: &Bin| b.responses,
        },
        Series {
            label: "Checkpoints",
            class: "series-3",
            value: |b: &Bin| b.checkpoints,
        },
    ];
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
    view! {
        <PageHeader title="Overview" subtitle>
            <button class="button" aria-expanded=move || customizing.get().to_string() aria-controls="customize"
                on:click=move |_| customizing.update(|c| *c = !*c)>"Customize"</button>
        </PageHeader>
        <Show when=move || !prefs.welcomed.get()><Welcome/></Show>
        <GuardrailBanner recorder/>
        <crate::app::OlderHistory recorder what="Charts, providers, models and recent activity cover the loaded events; the totals cover the whole session."/>
        {move || recorder.sessions_error.get().or_else(|| recorder.history_error.get())
            .filter(|_| !recorder.signed_out.get())
            .map(|msg| view!{
                <div class="banner danger" role="alert">{msg}<button class="button" on:click=move |_| recorder.refresh()>"Retry"</button></div>
            })}
        <Show when=move || customizing.get()>
            <fieldset class="panel customize" id="customize">
                <legend class="sr-only">"Choose what the overview shows"</legend>
                <div class="customize-items">
                    {ITEMS.into_iter().map(|(id, label, _)| view!{
                        <label class="check"><input type="checkbox" prop:checked=move || shown(id)
                            on:change=move |ev| {
                                let on = event_target_checked(&ev);
                                prefs.hidden.update(|hidden| {
                                    hidden.retain(|h| h != id);
                                    if !on { hidden.push(id.into()); }
                                });
                            }/>{label}</label>
                    }).collect_view()}
                </div>
                <button class="button" on:click=move |_| prefs.hidden.set(Vec::new())>"Reset to default"</button>
            </fieldset>
        </Show>
        <section class="metrics" aria-label="Session metrics">
            {card("events", t(|t| count(t.events)), t(|t| format!("{} requests · {} responses", t.requests, t.responses)), "events")}
            {card("checkpoints", t(|t| count(t.checkpoints)), Signal::derive(move || {
                let n = branches();
                format!("{n} recording {}", if n == 1 { "branch" } else { "branches" })
            }), "checkpoint")}
            {card("tokens", t(|t| bounded(t.reported, t.expected, count(t.input.saturating_add(t.output)))),
                t(|t| if t.reported == 0 { "No usage reported".into() } else { format!("{} input · {} output", count(t.input), count(t.output)) }), "tokens")}
            {card("cost", t(|t| bounded(t.priced, t.expected, dollars(t.micros))),
                t(|t| if t.priced == 0 { "No priced model in this session".into() } else { format!("List prices · {} of {} priced", t.priced, t.expected) }), "cost")}
            {card("failed", t(|t| count(t.failed)), t(|t| format!("of {} responses", t.responses)), "events")}
            {card("incomplete", t(|t| count(t.incomplete)), t(|_| "Interrupted or omitted bodies".into()), "diff")}
        </section>
        <div class="chart-grid">
            <ChartPanel id="activity"><StackedBars bins series=&ACTIVITY unit="events" empty="Nothing recorded yet."/></ChartPanel>
            <ChartPanel id="token-chart"><StackedBars bins series=&TOKENS unit="tokens" empty="No response in this session reported token usage."/></ChartPanel>
            <ChartPanel id="cost-chart"><CostLine bins expected/></ChartPanel>
            <ChartPanel id="providers"><Ranking rows=providers unit="requests" empty="No requests recorded yet."/></ChartPanel>
            <ChartPanel id="models"><Ranking rows=models unit="requests" empty="No requests recorded yet."/></ChartPanel>
        </div>
        <Show when=move || shown("recent")><Recent recorder/></Show>
        <HistorySearch recorder/>
        <RegisteredProjects/>
    }
}

/// A titled chart that the user can hide.
#[component]
fn ChartPanel(id: &'static str, children: ChildrenFn) -> impl IntoView {
    let prefs = expect_context::<Preferences>();
    let (title, help) = info(id);
    view! {
        <Show when=move || prefs.hidden.with(|hidden| !hidden.iter().any(|h| h == id))>
            <section class="panel chart-panel" aria-label=title>
                <div class="panel-head"><div class="heading"><Icon name="chart"/><h2>{title}</h2></div>
                    <span class="help" title=help aria-label=format!("About {title}: {help}") role="img">"?"</span></div>
                <div class="chart-body">{children()}</div>
            </section>
        </Show>
    }
}

fn body_omitted(kind: &EventKind) -> bool {
    match kind {
        EventKind::Request { body, .. } | EventKind::Response { body, .. } => {
            body.get("omitted").is_some_and(|v| v.is_string())
        }
        EventKind::Snapshot | EventKind::Activity { .. } => false,
    }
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
                            <time>{format!("{} {}", time(e.created_at_ms), crate::format::zone())}</time>
                        </button></li>}
                    }/>
                </ol>}.into_any()
            }}
        </section>
    }
}

/// Shown until dismissed: what Studio is for and where to start.
#[component]
fn Welcome() -> impl IntoView {
    let prefs = expect_context::<Preferences>();
    let link =
        |page: crate::route::Page, text: &'static str| view! {<a href=page.hash()>{text}</a>};
    view! {
        <section class="panel welcome" aria-labelledby="welcome-title">
            <div class="panel-head"><div class="heading"><h2 id="welcome-title">"Welcome to Blackbox Studio"</h2></div>
                <button class="button" on:click=move |_| prefs.welcomed.set(true)>"Got it"</button></div>
            <div class="pad">
                <p class="note">"Blackbox records what your coding agent sends and receives, and checkpoints the project so you can see what changed and restore an earlier state. Everything stays on this computer."</p>
                <ol>
                    <li>{link(crate::route::Page::Integrations, "Connect an agent")}" — copy the setup for Claude Code, an OpenAI-compatible client or llama.cpp."</li>
                    <li>{link(crate::route::Page::Timeline, "Watch the timeline")}" — requests, responses and checkpoints appear as they happen."</li>
                    <li>{link(crate::route::Page::Checkpoints, "Review checkpoints")}" — compare snapshots and preview a restore before confirming it."</li>
                </ol>
                <p class="note">"Press "<kbd>"Ctrl K"</kbd>" (or "<kbd>"⌘ K"</kbd>") to search pages, sessions and events, and "<kbd>"?"</kbd>" for keyboard shortcuts."</p>
            </div>
        </section>
    }
}

#[component]
fn GuardrailBanner(recorder: Recorder) -> impl IntoView {
    let status = LocalResource::new(move || {
        recorder.events.with(|e| e.len());
        async move { get::<GuardrailStatus>("/api/guardrails").await.ok() }
    });
    view! {
        {move || {
            let Some(Some(st)) = status.get() else {
                return None;
            };
            if st.alerts.is_empty() {
                return None;
            }
            Some(view! {
                <div class="banner danger" role="alert">
                    <Icon name="shield"/>
                    <div>
                        {st.alerts.into_iter().map(|a| view! { <div><strong>{a.code}": "</strong>{a.message}</div> }).collect_view()}
                    </div>
                </div>
            })
        }}
    }
}

#[component]
fn HistorySearch(recorder: Recorder) -> impl IntoView {
    let router = expect_context::<Router>();
    let input = RwSignal::new(String::new());
    let submitted = RwSignal::new(String::new());
    let results = LocalResource::new(move || {
        let q = submitted.get();
        async move {
            let trimmed = q.trim().to_owned();
            if trimmed.is_empty() {
                return Ok::<Vec<SearchHit>, String>(Vec::new());
            }
            let encoded = js_sys::encode_uri_component(&trimmed);
            get::<Vec<SearchHit>>(&format!("/api/search?q={encoded}&limit=25"))
                .await
                .map_err(|e| e.to_string())
        }
    });
    let on_submit = move |ev: leptos::ev::SubmitEvent| {
        ev.prevent_default();
        submitted.set(input.get_untracked());
    };
    view! {
        <section class="panel" aria-labelledby="search-title">
            <div class="panel-head">
                <div class="heading"><Icon name="search"/><h2 id="search-title">"Full-text history search"</h2></div>
            </div>
            <div class="pad">
                <form class="inline-form" on:submit=on_submit>
                    <label class="field">
                        <span class="sr-only">"Search recorded events"</span>
                        <input
                            type="search"
                            placeholder="Search prompts, responses, tools, snapshots across all sessions…"
                            prop:value=move || input.get()
                            on:input=move |ev| input.set(event_target_value(&ev))
                        />
                    </label>
                    <button class="button" type="submit"><Icon name="search"/>"Search"</button>
                </form>
                {move || match results.get() {
                    Some(Err(err)) => view! { <p class="form-error" role="alert">{err}</p> }.into_any(),
                    Some(Ok(hits)) if !hits.is_empty() => view! {
                        <ol class="activity">
                            {hits.into_iter().map(|hit| {
                                let sid = hit.session_id;
                                let eid = hit.event_id;
                                view! {
                                    <li>
                                        <button class="activity-row" on:click=move |_| {
                                            recorder.session.set(Some(sid));
                                            recorder.cursor.set(Some(eid));
                                            router.go(Page::Timeline);
                                        }>
                                            <span class="kind">{hit.kind}</span>
                                            <code class="activity-id">{format!("S#{sid} · #{eid}")}</code>
                                            <span class="activity-summary">{hit.snippet}</span>
                                            <time>{time(hit.created_at_ms)}</time>
                                        </button>
                                    </li>
                                }
                            }).collect_view()}
                        </ol>
                    }.into_any(),
                    Some(Ok(_)) if !submitted.with(|s| s.trim().is_empty()) => {
                        view! { <p class="note">"No matching events found."</p> }.into_any()
                    }
                    _ => view! { <span/> }.into_any(),
                }}
            </div>
        </section>
    }
}

#[component]
fn RegisteredProjects() -> impl IntoView {
    let projects = LocalResource::new(|| async move {
        get::<Vec<ProjectEntry>>("/api/projects")
            .await
            .unwrap_or_default()
    });
    view! {
        {move || {
            let list = projects.get().unwrap_or_default();
            if list.len() <= 1 {
                return None;
            }
            Some(view! {
                <section class="panel" aria-labelledby="projects-title">
                    <div class="panel-head">
                        <div class="heading"><Icon name="folder"/><h2 id="projects-title">"Registered projects"</h2></div>
                    </div>
                    <div class="pad">
                        <ol class="activity">
                            {list.into_iter().map(|p| {
                                let href = p.port.map(|port| format!("http://127.0.0.1:{port}/"));
                                view! {
                                    <li class="activity-row">
                                        <span class="kind">{if p.running { "Running" } else { "Stopped" }}</span>
                                        <strong>{p.name}</strong>
                                        <code class="activity-summary">{p.path}</code>
                                        {href.map(|u| view! {
                                            <a class="button ghost" href=u target="_blank" rel="noreferrer">"Open"<Icon name="external"/></a>
                                        })}
                                    </li>
                                }
                            }).collect_view()}
                        </ol>
                    </div>
                </section>
            })
        }}
    }
}
