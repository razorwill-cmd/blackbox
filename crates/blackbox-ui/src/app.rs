use blackbox_core::{Event, EventKind};
use gloo_net::http::Request;
use leptos::{
    prelude::*,
    task::{spawn_local, spawn_local_scoped_with_cancellation},
};

use crate::{
    inspector::Inspector,
    recorder::{ApiError, Recorder, decode},
    timeline::Timeline,
};

pub fn event_type(event: &Event) -> &'static str {
    match event.kind {
        EventKind::Request { .. } => "Request",
        EventKind::Response { .. } => "Response",
        EventKind::Snapshot => "Checkpoint",
    }
}

pub fn time(ms: i64) -> String {
    let sec = ms.div_euclid(1000).rem_euclid(86400);
    format!("{:02}:{:02}:{:02}", sec / 3600, sec / 60 % 60, sec % 60)
}

pub fn dollars(micros: u64) -> String {
    let amount = format!("${}.{:06}", micros / 1_000_000, micros % 1_000_000);
    let len = amount.trim_end_matches('0').len().max(amount.len() - 4);
    amount[..len].to_owned()
}

pub fn count(value: u64) -> String {
    let digits = value.to_string();
    let mut result = String::new();
    for (i, c) in digits.char_indices() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            result.push(',');
        }
        result.push(c);
    }
    result
}

// Small, single-stroke interface symbols share the same 24-unit view box.
#[component]
pub fn Icon(name: &'static str) -> impl IntoView {
    let path = match name {
        "events" => "M2 12h5l3-8 4 16 3-8h5",
        "checkpoint" => "M12 3 21 12 12 21 3 12Z M12 9v6 M9 12h6",
        "tokens" => "M12 3 21 8 12 13 3 8Z M3 12l9 5 9-5 M3 16l9 5 9-5",
        "cost" => "M19 7H5a1 1 0 0 1 0-2l12-2v4 M4 6v13h16V8H5 M20 11h-6v5h6",
        "branch" => {
            "M6 3v15 M6 14c0-7 12-2 12-10 M4 20a2 2 0 1 0 4 0 2 2 0 1 0-4 0 M16 4a2 2 0 1 0 4 0 2 2 0 1 0-4 0"
        }
        "code" => "M8 6 2 12l6 6 M16 6l6 6-6 6 M14 4l-4 16",
        "diff" => "M6 3h9l4 4v14H6Z M14 3v5h5 M8 12h5 M10.5 9.5v5 M9 17h6",
        "rewind" => "M4 7v5h5 M4 12a8 8 0 1 1 2 5",
        "folder" => "M3 6h6l2 2h10v12H3Z",
        "follow" => "M5 5l10 7-10 7z M18 5v14",
        "prev" => "M15 5l-7 7 7 7",
        "next" => "m9 5 7 7-7 7",
        _ => "M12 5v14 M5 12h14",
    };
    view! {<svg class="icon" viewBox="0 0 24 24" aria-hidden="true" fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round"><path d=path/></svg>}
}

#[component]
pub fn App() -> impl IntoView {
    let recorder = Recorder::new();
    recorder.refresh();
    spawn_local_scoped_with_cancellation(recorder.listen());
    view! {
        <header class="mast"><div class="mast-inner">
            <div class="brand"><span class="mark" aria-hidden="true"><i></i><i></i><i></i></span>"Blackbox"</div>
            <span class="product">"Flight recorder"</span>
            <div class="connection" class:online=move || recorder.connection.get()=="Live" role="status"><i></i>{move || recorder.connection.get()}</div>
        </div></header>
        <main>
            <div class="overview"><h1>"Session overview"</h1>
                <label class="session-select"><Icon name="folder"/><span class="sr-only">"Recording session"</span>
                    <select aria-label="Recording session" on:change=move |ev| if let Ok(id)=event_target_value(&ev).parse() {recorder.select_session(id);}>
                        {move || recorder.sessions.with(|sessions| sessions.values().rev().map(|session| {
                            let id=session.id;
                            view!{<option value=id selected=move || recorder.session.get()==Some(id)>{format!("{} · #{id}",session.name)}</option>}
                        }).collect_view())}
                    </select>
                </label>
            </div>
            {move || recorder.sessions_error.get().or_else(||recorder.history_error.get()).map(|msg|view!{
                <div class="alert" role="alert">{msg} <button on:click=move |_|recorder.refresh()>"Retry"</button></div>
            })}
            <Metrics recorder/>
            <Timeline recorder/>
            <Inspector recorder/>
        </main>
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
    view! {<section class="metrics" aria-label="Session metrics">
        {["Total events","Checkpoints","Reported tokens","Estimated cost"].into_iter().enumerate().map(|(i,label)|{
            let icon=["events","checkpoint","tokens","cost"][i];
            view!{<article class="kpi"><div class="kpi-label">{label}<Icon name=icon/></div>
                <strong>{move || metrics.with(|m|m[i].0.clone())}</strong><small>{move || metrics.with(|m|m[i].1.clone())}</small></article>}
        }).collect_view()}
    </section>}
}

#[component]
pub fn Capture(recorder: Recorder) -> impl IntoView {
    let busy = RwSignal::new(false);
    let error = RwSignal::new(None::<String>);
    let target = move || {
        recorder.branch.get().or_else(|| {
            recorder.branches.with(|b| {
                b.values()
                    .find(|b| b.name == "main")
                    .or_else(|| b.values().next())
                    .map(|b| b.id)
            })
        })
    };
    let capture = move |_| {
        let (Some(session), Some(branch)) = (recorder.session.get_untracked(), target()) else {
            return;
        };
        if busy.get_untracked() {
            return;
        }
        busy.set(true);
        error.set(None);
        spawn_local(async move {
            let result: Result<Event, ApiError> = async {
                let req = Request::post(&format!("/api/sessions/{session}/events"))
                    .json(&serde_json::json!({"branch_id":branch}))?;
                decode(req.send().await?).await
            }
            .await;
            match result {
                Ok(e) if recorder.session.get_untracked() == Some(session) => {
                    recorder.insert(e);
                }
                Err(e) => error.set(Some(e.to_string())),
                _ => (),
            }
            busy.set(false);
        });
    };
    view! {<div class="capture-control"><button class="action" disabled=move || busy.get() || target().is_none() on:click=capture><Icon name="plus"/>{move || if busy.get() {"Capturing…"}else{"Checkpoint"}}</button>
    {move || error.get().map(|msg|view!{<small role="alert">{msg}</small>})}</div>}
}
