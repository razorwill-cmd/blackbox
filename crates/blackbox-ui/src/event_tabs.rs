//! The inspector's tabs: overview, request, response, the whole record as a
//! JSON tree, usage and metadata. Every recorded value is shown as text.
use std::sync::Arc;

use blackbox_core::{Event, EventKind};
use leptos::{ev, prelude::*};
use serde_json::Value;

use crate::{
    app::{CopyButton, Icon, count, date_time, dollars},
    filter,
    jsonview::{self, MASK},
    recorder::Recorder,
};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    Overview,
    Request,
    Response,
    Json,
    Usage,
    Metadata,
}

const TABS: [(Tab, &str); 6] = [
    (Tab::Overview, "Overview"),
    (Tab::Request, "Request"),
    (Tab::Response, "Response"),
    (Tab::Json, "JSON"),
    (Tab::Usage, "Usage"),
    (Tab::Metadata, "Metadata"),
];

/// Children shown before "Show more" in one object or array.
const PAGE: usize = 200;
/// Characters of a string shown before "Show all".
const CLIP: usize = 600;

#[component]
pub fn Tabs(recorder: Recorder) -> impl IntoView {
    // The tab stays put while stepping through events.
    let tab = RwSignal::new(Tab::Overview);
    let keydown = move |ev: ev::KeyboardEvent| {
        let i = TABS
            .iter()
            .position(|t| t.0 == tab.get_untracked())
            .unwrap_or(0);
        let next = match ev.key().as_str() {
            "ArrowRight" => (i + 1) % TABS.len(),
            "ArrowLeft" => (i + TABS.len() - 1) % TABS.len(),
            "Home" => 0,
            "End" => TABS.len() - 1,
            _ => return,
        };
        ev.prevent_default();
        tab.set(TABS[next].0);
        if let Ok(Some(el)) = document().query_selector(&format!("#inspector-tab-{next}")) {
            use leptos::wasm_bindgen::JsCast;
            if let Ok(el) = el.dyn_into::<web_sys::HtmlElement>() {
                let _ = el.focus();
            }
        }
    };
    view! {
        <div class="tabs" role="tablist" aria-label="Event details" on:keydown=keydown>
            {TABS.iter().enumerate().map(|(i, (t, label))| {
                let t = *t;
                view!{<button role="tab" id=format!("inspector-tab-{i}") aria-controls="inspector-panel"
                    aria-selected=move || (tab.get() == t).to_string() tabindex=move || if tab.get() == t { "0" } else { "-1" }
                    class:chosen=move || tab.get() == t on:click=move |_| tab.set(t)>{*label}</button>}
            }).collect_view()}
        </div>
        <div class="inspector-body" role="tabpanel" id="inspector-panel"
            aria-labelledby=move || format!("inspector-tab-{}", TABS.iter().position(|x| x.0 == tab.get()).unwrap_or(0))>
            {move || {
                let Some(e) = recorder.active.get() else { return ().into_any() };
                match tab.get() {
                    Tab::Overview => overview(recorder, &e).into_any(),
                    Tab::Request => match request_of(recorder, &e) {
                        Some(r) => view!{<Body event=r.id body=body_of(&r) name="request"/>}.into_any(),
                        None => quiet("This event has no recorded request.").into_any(),
                    },
                    Tab::Response => match response_of(recorder, &e) {
                        Some(r) => view!{<Body event=r.id body=body_of(&r) name="response"/>}.into_any(),
                        None if matches!(e.kind, EventKind::Snapshot) => quiet("Checkpoints have no response.").into_any(),
                        None if matches!(e.kind, EventKind::Activity { .. }) => quiet("Activity hooks do not record model responses.").into_any(),
                        None => quiet("No response was recorded for this request. The connection may have failed, or it is still open.").into_any(),
                    },
                    Tab::Json => {
                        let record = Arc::new(serde_json::to_value(e.as_ref()).unwrap_or(Value::Null));
                        view!{<Body event=e.id body=record name="record"/>}.into_any()
                    }
                    Tab::Usage => usage(recorder, &e).into_any(),
                    Tab::Metadata => metadata(recorder, &e).into_any(),
                }
            }}
        </div>
    }
}

fn quiet(text: &'static str) -> impl IntoView {
    view! {<p class="quiet">{text}</p>}
}

fn body_of(e: &Event) -> Arc<Value> {
    Arc::new(match &e.kind {
        EventKind::Request { body, .. } | EventKind::Response { body, .. } => body.clone(),
        EventKind::Snapshot | EventKind::Activity { .. } => Value::Null,
    })
}

fn request_of(recorder: Recorder, e: &Arc<Event>) -> Option<Arc<Event>> {
    match &e.kind {
        EventKind::Request { .. } => Some(e.clone()),
        EventKind::Response { request_id, .. } => {
            recorder.events.with(|map| map.get(request_id).cloned())
        }
        EventKind::Snapshot | EventKind::Activity { .. } => None,
    }
}

fn response_of(recorder: Recorder, e: &Arc<Event>) -> Option<Arc<Event>> {
    match &e.kind {
        EventKind::Response { .. } => Some(e.clone()),
        EventKind::Request { .. } => recorder.events.with(|map| {
            map.range(e.id..)
                .map(|(_, r)| r)
                .find(|r| matches!(r.kind, EventKind::Response { request_id, .. } if request_id == e.id))
                .cloned()
        }),
        EventKind::Snapshot | EventKind::Activity { .. } => None,
    }
}

fn branch_name(recorder: Recorder, id: i64) -> String {
    recorder.branches.with(|b| {
        b.get(&id)
            .map_or_else(|| format!("#{id}"), |b| b.name.clone())
    })
}

fn overview(recorder: Recorder, e: &Arc<Event>) -> impl IntoView {
    let source = match &e.kind {
        EventKind::Request { provider, .. } => provider.clone(),
        EventKind::Response {
            status, request_id, ..
        } => format!("HTTP {status} · request #{request_id}"),
        EventKind::Snapshot => "Workspace snapshot".into(),
        EventKind::Activity {
            app, event, tool, ..
        } => match tool {
            Some(tool) => format!("{app} · {event} · {tool}"),
            None => format!("{app} · {event}"),
        },
    };
    let model = recorder
        .events
        .with(|map| filter::model(e, map).map(str::to_owned));
    let body = body_of(e);
    let omitted = jsonview::omitted(&body).map(|(reason, bytes)| (reason.to_owned(), bytes));
    let masked = jsonview::redactions(&body);
    view! {
        <dl>
            <dt>"Source"</dt><dd>{source}</dd>
            {model.map(|m| view!{<dt>"Model"</dt><dd><code>{m}</code></dd>})}
            <dt>"Branch"</dt><dd>{branch_name(recorder, e.branch_id)}</dd>
            {e.http.as_ref().map(|h| view!{<dt>"Endpoint"</dt><dd><code>{format!("{} {}", h.method, h.path_and_query)}</code></dd>})}
            {e.snapshot_id.as_ref().map(|id| view!{<dt>"Snapshot"</dt><dd><code title=id.clone()>{id.chars().take(12).collect::<String>()}</code></dd>})}
        </dl>
        <div class="badges">
            {usage_badges(e)}
            {e.http.as_ref().filter(|h| !h.complete).map(|_| view!{<span class="tag warn">"Incomplete capture"</span>})}
            {omitted.map(|(reason, _)| view!{<span class="tag warn" title=reason>"Body omitted"</span>})}
            {(masked > 0).then(|| view!{<span class="tag" title="Known credential formats were masked before storage">{format!("{masked} masked")}</span>})}
        </div>
    }
}

fn usage_badges(e: &Event) -> Option<impl IntoView + use<>> {
    let EventKind::Response { usage, .. } = &e.kind else {
        return None;
    };
    let tokens = usage
        .as_ref()
        .map(|u| {
            format!(
                "{} in · {} out",
                count(u.input_tokens),
                count(u.output_tokens)
            )
        })
        .unwrap_or_else(|| "Tokens unreported".into());
    let cost = usage
        .as_ref()
        .and_then(|u| u.cost_usd_micros)
        .map(|micros| format!("≈ {} est.", dollars(micros)))
        .unwrap_or_else(|| "Cost unknown".into());
    Some(view! {<span>{tokens}</span><span>{cost}</span>})
}

fn usage(recorder: Recorder, e: &Arc<Event>) -> impl IntoView {
    let Some(response) = response_of(recorder, e) else {
        return quiet("Usage is reported on responses. This event has none.").into_any();
    };
    let EventKind::Response { usage, .. } = &response.kind else {
        return ().into_any();
    };
    let expected = crate::comparison::expects_usage(&response);
    match usage {
        Some(u) => view! {
            <dl>
                <dt>"Response"</dt><dd><code>{format!("#{}", response.id)}</code></dd>
                <dt>"Input tokens"</dt><dd class="mono">{count(u.input_tokens)}</dd>
                <dt>"Output tokens"</dt><dd class="mono">{count(u.output_tokens)}</dd>
                <dt>"Total"</dt><dd class="mono">{count(u.input_tokens.saturating_add(u.output_tokens))}</dd>
                <dt>"Estimated cost"</dt><dd class="mono">{u.cost_usd_micros.map_or_else(
                    || "Unknown: no list price for this model".to_owned(), |m| format!("{} at list prices", dollars(m)))}</dd>
            </dl>
            <p class="quiet">"Token counts are what the provider reported. Cost is an estimate, not an invoice."</p>
        }.into_any(),
        None if expected => view! {
            <p class="quiet">"The provider reported no token usage for this response, so it is unknown, not zero. Totals that include it are shown as lower bounds (≥)."</p>
        }.into_any(),
        None => view! {<p class="quiet">"This endpoint does not report token usage."</p>}.into_any(),
    }
}

fn metadata(recorder: Recorder, e: &Arc<Event>) -> impl IntoView {
    let kind = match &e.kind {
        EventKind::Request { .. } => "request",
        EventKind::Response { .. } => "response",
        EventKind::Snapshot => "snapshot",
        EventKind::Activity { .. } => "activity",
    };
    let snapshot = e.snapshot_id.clone();
    view! {
        <dl class="metadata">
            <dt>"Event"</dt><dd class="mono">{format!("#{} ({kind})", e.id)}</dd>
            <dt>"Session"</dt><dd class="mono">{format!("#{}", e.session_id)}</dd>
            <dt>"Branch"</dt><dd>{format!("{} (#{})", branch_name(recorder, e.branch_id), e.branch_id)}</dd>
            <dt>"Recorded"</dt><dd class="mono">{format!("{} {} · {} ms", date_time(e.created_at_ms), crate::format::zone(), e.created_at_ms)}</dd>
            {match &e.kind {
                EventKind::Response { request_id, status, .. } => Some(view!{
                    <dt>"Request"</dt><dd class="mono">{format!("#{request_id}")}</dd>
                    <dt>"Status"</dt><dd class="mono">{status.to_string()}</dd>
                }),
                _ => None,
            }}
            {e.http.as_ref().map(|h| view!{
                <dt>"Method"</dt><dd class="mono">{h.method.clone()}</dd>
                <dt>"Path"</dt><dd class="mono">{h.path_and_query.clone()}</dd>
                <dt>"Content type"</dt><dd class="mono">{h.content_type.clone().unwrap_or_else(|| "—".into())}</dd>
                <dt>"Content encoding"</dt><dd class="mono">{h.content_encoding.clone().unwrap_or_else(|| "none".into())}</dd>
                <dt>"Capture"</dt><dd>{if h.complete { "Complete" } else { "Incomplete: the body ended early" }}</dd>
            })}
            <dt>"Snapshot"</dt><dd class="mono">{snapshot.clone().unwrap_or_else(|| "None".into())}</dd>
        </dl>
        {snapshot.map(|id| view!{<CopyButton label="Copy snapshot ID" text=Callback::new(move |()| id.clone())/>})}
    }
}

/// A stored body with a tree or raw view, search and copy.
#[component]
fn Body(event: i64, body: Arc<Value>, name: &'static str) -> impl IntoView {
    let raw = RwSignal::new(false);
    let query = RwSignal::new(String::new());
    let needle = Memo::new(move |_| query.with(|q| q.trim().to_lowercase()));
    let omitted = jsonview::omitted(&body).map(|(reason, bytes)| (reason.to_owned(), bytes));
    let binary = jsonview::binary(&body);
    let masked = jsonview::redactions(&body);
    let pretty = Arc::new(serde_json::to_string_pretty(body.as_ref()).unwrap_or_default());
    let size = pretty.len();
    let copy_text = pretty.clone();
    let found = {
        let body = body.clone();
        Memo::new(move |_| needle.with(|n| n.is_empty() || jsonview::contains(&body, n)))
    };
    view! {
        {omitted.map(|(reason, bytes)| view!{<div class="banner"><b>"Body not stored."</b>
            {format!("{reason}{}", bytes.map(|b| format!(" ({} bytes).", count(b))).unwrap_or_default())}</div>})}
        {binary.map(|bytes| view!{<div class="banner">{format!("Binary body, about {} bytes, stored as base64.", count(bytes as u64))}</div>})}
        {(masked > 0).then(|| view!{<div class="banner"><b>{format!("{masked} {} masked.", if masked == 1 { "value" } else { "values" })}</b>
            {format!("Known credential formats were replaced with {MASK} before storage. Copying gives the stored, masked text.")}</div>})}
        <div class="body-tools">
            <div class="switch" role="group" aria-label="Body view">
                <button class:chosen=move || !raw.get() aria-pressed=move || !raw.get() on:click=move |_| raw.set(false)>"Tree"</button>
                <button class:chosen=move || raw.get() aria-pressed=move || raw.get() on:click=move |_| raw.set(true)>"Raw"</button>
            </div>
            <label class="field search-field"><Icon name="search"/>
                <input type="search" placeholder="Search keys and values" aria-label=format!("Search the {name}")
                    prop:value=move || query.get() on:input=move |ev| query.set(event_target_value(&ev))/></label>
            <small class="mono">{format!("{} bytes", count(size as u64))}</small>
            <CopyButton label="Copy JSON" text=Callback::new(move |()| copy_text.as_ref().clone())/>
        </div>
        <Show when=move || !found.get()><p class="quiet" role="status">"No key or value matches."</p></Show>
        {move || {
            let n = needle.get();
            if raw.get() {
                view!{<pre class="json raw" aria-label=format!("Raw {name}")>{marked(&pretty, &n)}</pre>}.into_any()
            } else {
                view!{<div class="json tree" role="tree" aria-label=format!("{name} of event #{event}")>
                    <Node root=body.clone() path=String::new() key=None depth=0 needle=n/></div>}.into_any()
            }
        }}
    }
}

fn marked(text: &str, needle: &str) -> impl IntoView + use<> {
    jsonview::segments(text, needle)
        .into_iter()
        .map(|(part, hit)| {
            if hit {
                view! {<mark>{part}</mark>}.into_any()
            } else {
                part.into_any()
            }
        })
        .collect_view()
}

/// One value of the tree, found by JSON Pointer from the root so that large
/// bodies are not copied per node. Children render only when expanded.
#[component]
fn Node(
    root: Arc<Value>,
    path: String,
    key: Option<String>,
    depth: usize,
    needle: String,
) -> impl IntoView {
    let Some(value) = root.pointer(&path) else {
        return ().into_any();
    };
    let label = key.map(
        |k| view! {<span class="key">{marked(&k, &needle)}</span><span class="punct">": "</span>},
    );
    match value {
        Value::Object(_) | Value::Array(_) => {
            let hit = !needle.is_empty() && jsonview::contains(value, &needle);
            let open = RwSignal::new(depth < 2 || hit);
            let shown = RwSignal::new(PAGE);
            let summary = jsonview::scalar(value);
            let len = match value {
                Value::Object(o) => o.len(),
                Value::Array(a) => a.len(),
                _ => 0,
            };
            let needle_children = needle.clone();
            let children = move || {
                let Some(value) = root.pointer(&path) else {
                    return Vec::new();
                };
                let keys: Vec<(String, Option<String>)> = match value {
                    Value::Object(o) => o
                        .keys()
                        .map(|k| (jsonview::pointer_token(k), Some(k.clone())))
                        .collect(),
                    Value::Array(a) => (0..a.len())
                        .map(|i| (i.to_string(), Some(i.to_string())))
                        .collect(),
                    _ => Vec::new(),
                };
                keys.into_iter().take(shown.get()).map(|(token, key)| {
                    view!{<Node root=root.clone() path=format!("{path}/{token}") key depth=depth + 1 needle=needle_children.clone()/>}
                }).collect::<Vec<_>>()
            };
            view! {
                <div class="node branch" role="treeitem" aria-expanded=move || open.get().to_string()>
                    <button class="toggle" on:click=move |_| open.update(|o| *o = !*o)>
                        <Icon name="chevron"/>{label}<span class="summary">{summary}</span></button>
                    <Show when=move || open.get()>
                        <div class="children" role="group">
                            {children.clone()}
                            <Show when={move || shown.get() < len}>
                                <button class="button ghost more" on:click=move |_| shown.update(|n| *n += PAGE)>
                                    {move || format!("Show {} more of {len}", (len - shown.get()).min(PAGE))}</button>
                            </Show>
                        </div>
                    </Show>
                </div>
            }.into_any()
        }
        scalar => {
            let text = jsonview::scalar(scalar);
            let class = match scalar {
                Value::String(s) if s.contains(MASK) => "value string redacted",
                Value::String(_) => "value string",
                Value::Number(_) => "value number",
                Value::Bool(_) => "value bool",
                _ => "value null",
            };
            let long = text.chars().count() > CLIP;
            let full = RwSignal::new(false);
            let shown = move || {
                if long && !full.get() {
                    format!("{}…", text.chars().take(CLIP).collect::<String>())
                } else {
                    text.clone()
                }
            };
            view! {
                <div class="node leaf" role="treeitem">{label}
                    <span class=class>{move || marked(&shown(), &needle)}</span>
                    {long.then(|| view!{<button class="button ghost more" on:click=move |_| full.update(|f| *f = !*f)>
                        {move || if full.get() { "Show less" } else { "Show all" }}</button>})}
                </div>
            }.into_any()
        }
    }
}
