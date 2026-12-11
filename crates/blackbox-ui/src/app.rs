use blackbox_core::{Event, EventKind};
use gloo_net::http::Request;
use leptos::{
    prelude::*,
    task::{spawn_local, spawn_local_scoped_with_cancellation},
};

use crate::{
    recorder::{ApiError, Recorder, decode},
    shell::Shell,
};

pub fn event_type(event: &Event) -> &'static str {
    match event.kind {
        EventKind::Request { .. } => "Request",
        EventKind::Response { .. } => "Response",
        EventKind::Snapshot => "Checkpoint",
    }
}

pub use crate::format::{bounded, bytes, count, date_time, dollars, short, time};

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
        "shield" => "M12 3 4 6v6c0 5 3.5 8 8 9 4.5-1 8-4 8-9V6Z M9 12l2 2 4-4",
        "disk" => {
            "M4 6c0-1.7 3.6-3 8-3s8 1.3 8 3-3.6 3-8 3-8-1.3-8-3Z M4 6v12c0 1.7 3.6 3 8 3s8-1.3 8-3V6 M4 12c0 1.7 3.6 3 8 3s8-1.3 8-3"
        }
        "undo" => "M9 14 4 9l5-5 M4 9h11a5 5 0 0 1 0 10h-3",
        "folder" => "M3 6h6l2 2h10v12H3Z",
        "follow" => "M5 5l10 7-10 7z M18 5v14",
        "prev" => "M15 5l-7 7 7 7",
        "next" => "m9 5 7 7-7 7",
        "grid" => "M4 4h7v7H4Z M13 4h7v7h-7Z M4 13h7v7H4Z M13 13h7v7h-7Z",
        "info" => "M12 21a9 9 0 1 0 0-18 9 9 0 0 0 0 18Z M12 11v6 M12 7.5v.5",
        "menu" => "M4 7h16 M4 12h16 M4 17h16",
        "close" => "M6 6l12 12 M18 6 6 18",
        "sidebar" => "M4 4h16v16H4Z M9 4v16",
        "theme" => "M12 21a9 9 0 1 0 0-18Z M12 3a9 9 0 0 1 0 18",
        "external" => "M14 4h6v6 M20 4l-9 9 M18 14v6H4V6h6",
        "sessions" => "M4 5h16v4H4Z M4 11h16v4H4Z M4 17h10",
        "search" => "M10.5 17a6.5 6.5 0 1 0 0-13 6.5 6.5 0 0 0 0 13Z M15.5 15.5 20 20",
        "refresh" => "M20 11a8 8 0 1 0-2.3 5.7 M20 4v7h-7",
        "sort" => "M8 4v16 M4 8l4-4 4 4 M16 20V4 M12 16l4 4 4-4",
        "list" => "M8 6h12 M8 12h12 M8 18h12 M4 6h.01 M4 12h.01 M4 18h.01",
        "copy" => "M8 8h12v12H8Z M4 16V4h12",
        "expand" => "M4 9V4h5 M20 9V4h-5 M4 15v5h5 M20 15v5h-5",
        "zoom-in" => {
            "M10.5 17a6.5 6.5 0 1 0 0-13 6.5 6.5 0 0 0 0 13Z M15.5 15.5 20 20 M8 10.5h5 M10.5 8v5"
        }
        "zoom-out" => "M10.5 17a6.5 6.5 0 1 0 0-13 6.5 6.5 0 0 0 0 13Z M15.5 15.5 20 20 M8 10.5h5",
        "fit" => "M4 12h16 M8 8l-4 4 4 4 M16 8l4 4-4 4",
        "last" => "m6 5 7 7-7 7 M17 5v14",
        "chevron" => "m9 6 6 6-6 6",
        "file" => "M6 3h9l4 4v14H6Z M14 3v5h5",
        "chart" => "M4 20V4 M4 20h16 M8 16v-5 M12 16V8 M16 16v-3",
        "gauge" => "M4 16a8 8 0 1 1 16 0 M12 16l4-5 M4 20h16",
        _ => "M12 5v14 M5 12h14",
    };
    view! {<svg class="icon" viewBox="0 0 24 24" aria-hidden="true" fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round"><path d=path/></svg>}
}

/// One line describing what an event is, for lists and tooltips.
pub fn summary(event: &Event) -> String {
    match &event.kind {
        EventKind::Request { provider, .. } => match &event.http {
            Some(http) => format!("{provider} · {} {}", http.method, http.path_and_query),
            None => provider.clone(),
        },
        EventKind::Response {
            status, request_id, ..
        } => {
            format!("HTTP {status} · answers #{request_id}")
        }
        EventKind::Snapshot => "Workspace checkpoint".into(),
    }
}

#[component]
pub fn App() -> impl IntoView {
    let recorder = Recorder::new();
    recorder.refresh();
    spawn_local_scoped_with_cancellation(recorder.listen());
    view! {<Shell recorder/>}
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

/// Copy text to the clipboard. The text is what is stored, never a
/// reconstruction of anything masked.
pub async fn copy_text(text: String) -> Result<(), String> {
    let clipboard = web_sys::window()
        .ok_or("no window")?
        .navigator()
        .clipboard();
    wasm_bindgen_futures::JsFuture::from(clipboard.write_text(&text))
        .await
        .map(|_| ())
        .map_err(|_| "The browser refused clipboard access.".into())
}

/// A button that copies `text()` and briefly confirms it.
#[component]
pub fn CopyButton(#[prop(into)] label: String, text: Callback<(), String>) -> impl IntoView {
    let state = RwSignal::new(None::<Result<(), String>>);
    let click = move |_| {
        let value = text.run(());
        leptos::task::spawn_local(async move {
            state.set(Some(copy_text(value).await));
            gloo_timers::future::TimeoutFuture::new(1600).await;
            state.set(None);
        });
    };
    let title = label.clone();
    view! {
        <button class="button ghost copy" on:click=click title=title>
            <Icon name="copy"/>
            {move || match state.get() {
                Some(Ok(())) => "Copied".to_owned(),
                Some(Err(_)) => "Copy failed".to_owned(),
                None => label.clone(),
            }}
        </button>
        <span class="sr-only" role="status">{move || match state.get() {
            Some(Ok(())) => "Copied to the clipboard".to_owned(),
            Some(Err(e)) => e,
            None => String::new(),
        }}</span>
    }
}
