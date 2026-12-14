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
        EventKind::Activity { .. } => "Activity",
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
        "plug" => "M9 3v5 M15 3v5 M6 8h12v4a6 6 0 0 1-12 0Z M12 18v3",
        "gear" => {
            "M12 15a3 3 0 1 0 0-6 3 3 0 0 0 0 6Z M19.4 15a1.7 1.7 0 0 0 .3 1.8l.1.1a2 2 0 1 1-2.8 2.8l-.1-.1a1.7 1.7 0 0 0-1.8-.3 1.7 1.7 0 0 0-1 1.5V21a2 2 0 1 1-4 0v-.1a1.7 1.7 0 0 0-1.1-1.5 1.7 1.7 0 0 0-1.8.3l-.1.1a2 2 0 1 1-2.8-2.8l.1-.1a1.7 1.7 0 0 0 .3-1.8 1.7 1.7 0 0 0-1.5-1H3a2 2 0 1 1 0-4h.1a1.7 1.7 0 0 0 1.5-1.1 1.7 1.7 0 0 0-.3-1.8l-.1-.1a2 2 0 1 1 2.8-2.8l.1.1a1.7 1.7 0 0 0 1.8.3H9a1.7 1.7 0 0 0 1-1.5V3a2 2 0 1 1 4 0v.1a1.7 1.7 0 0 0 1 1.5 1.7 1.7 0 0 0 1.8-.3l.1-.1a2 2 0 1 1 2.8 2.8l-.1.1a1.7 1.7 0 0 0-.3 1.8V9a1.7 1.7 0 0 0 1.5 1H21a2 2 0 1 1 0 4h-.1a1.7 1.7 0 0 0-1.5 1Z"
        }
        "keyboard" => "M3 6h18v12H3Z M7 10h.01 M11 10h.01 M15 10h.01 M7 14h10",
        "check" => "M5 12l5 5 9-10",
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

/// One plain-English line describing what an event is, for lists and tooltips.
pub fn summary(event: &Event) -> String {
    match &event.kind {
        EventKind::Request { provider, .. } => {
            let nice = match provider.as_str() {
                "anthropic" => "Claude (Anthropic)",
                "openai" => "OpenAI",
                "codex" | "codex-api" => "Codex",
                "gemini" | "gemini-code-assist" => "Gemini",
                "llama" => "Local Model (llama.cpp)",
                other => other,
            };
            match &event.http {
                Some(http) => format!(
                    "Sent request to {nice} ({} {})",
                    http.method, http.path_and_query
                ),
                None => format!("Sent request to {nice}"),
            }
        }
        EventKind::Response {
            status,
            request_id,
            usage,
            ..
        } => {
            let tokens = usage
                .as_ref()
                .map(|u| u.input_tokens.saturating_add(u.output_tokens))
                .filter(|&t| t > 0)
                .map(|t| format!(" · {} tokens", count(t)))
                .unwrap_or_default();
            if *status >= 400 {
                format!("Error HTTP {status} (reply to #{request_id}{tokens})")
            } else {
                format!("AI replied (HTTP {status}{tokens})")
            }
        }
        EventKind::Snapshot => "Saved a workspace restore point".into(),
        EventKind::Activity {
            app, event, tool, ..
        } => match (event.as_str(), tool.as_deref()) {
            ("SessionStart", _) => format!("{app} started a new session"),
            ("SessionEnd", _) => format!("{app} ended the session"),
            ("BeforeAgent" | "UserPromptSubmit", _) => format!("{app} started working on a prompt"),
            ("AfterAgent" | "Stop", _) => format!("{app} finished its turn"),
            ("AfterTool" | "PostToolUse", Some(t)) => format!("{app} used tool: {t}"),
            ("PostToolUseFailure", Some(t)) => format!("{app} tool failed: {t}"),
            ("QuickCheck", Some(t)) => format!("{app}: {t}"),
            (_, Some(t)) => format!("{app} · {event} · {t}"),
            (_, None) => format!("{app} · {event}"),
        },
    }
}

/// Turn raw internal session names (which often contain long UUIDs) into clean labels.
pub fn friendly_session_name(name: &str, id: i64, is_recording: bool) -> String {
    let base = if let Some(rest) = name.strip_prefix("Run · ") {
        rest.split(" · ").next().unwrap_or(rest)
    } else if name == "Proxy" {
        "Live Session"
    } else {
        name
    };
    if is_recording {
        format!("{base} · #{id} (Live)")
    } else {
        format!("{base} · #{id}")
    }
}

#[component]
pub fn App() -> impl IntoView {
    let recorder = Recorder::new();
    recorder.refresh();
    spawn_local_scoped_with_cancellation(recorder.listen());
    view! {<Shell recorder/>}
}

/// The branch a new checkpoint goes on: the selected one, else main.
fn checkpoint_branch(recorder: Recorder) -> Option<i64> {
    recorder.branch.get().or_else(|| {
        recorder.branches.with(|b| {
            b.values()
                .find(|b| b.name == "main")
                .or_else(|| b.values().next())
                .map(|b| b.id)
        })
    })
}

/// Take a checkpoint of the project on the open session's branch and add it
/// to the timeline. Never restores or deletes anything.
pub async fn take_checkpoint(recorder: Recorder) -> Result<Event, String> {
    let (Some(session), Some(branch)) = (
        recorder.session.get_untracked(),
        leptos::prelude::untrack(|| checkpoint_branch(recorder)),
    ) else {
        return Err("No session is open.".into());
    };
    let result: Result<Event, ApiError> = async {
        let req = Request::post(&format!("/api/sessions/{session}/events"))
            .json(&serde_json::json!({"branch_id":branch}))?;
        decode(req.send().await?).await
    }
    .await;
    let event = result.map_err(|e| e.to_string())?;
    if recorder.session.get_untracked() == Some(session) {
        recorder.insert(event.clone());
    }
    Ok(event)
}

#[component]
pub fn Capture(recorder: Recorder) -> impl IntoView {
    let busy = RwSignal::new(false);
    let toasts = expect_context::<Toasts>();
    let capture = move |_| {
        if busy.get_untracked() {
            return;
        }
        busy.set(true);
        spawn_local(async move {
            match take_checkpoint(recorder).await {
                Ok(e) => toasts.show(format!("Checkpoint #{} taken", e.id), false),
                Err(e) => toasts.show(format!("Checkpoint failed. {e}"), true),
            }
            busy.set(false);
        });
    };
    view! {<div class="capture-control"><button class="action" disabled=move || busy.get() || checkpoint_branch(recorder).is_none()
    on:click=capture title="Take a checkpoint of the project now"><Icon name="plus"/>{move || if busy.get() {"Capturing…"}else{"Checkpoint"}}</button></div>}
}

/// Says when only the newest part of a session is loaded, what that limits
/// on this page, and loads the next older page on request.
#[component]
pub fn OlderHistory(recorder: Recorder, what: &'static str) -> impl IntoView {
    view! {
        <Show when=move || recorder.older.get()>
            <div class="banner" role="status">
                <span>{move || format!(
                    "Showing the newest {} events of this session. {what}",
                    crate::format::count(recorder.events.with(|e| e.len()) as u64)
                )}</span>
                <button class="button" disabled=move || recorder.older_busy.get() on:click=move |_| recorder.load_older()>
                    {move || if recorder.older_busy.get() { "Loading…".to_owned() } else {
                        format!("Load {} older", crate::format::count(crate::recorder::HISTORY_PAGE as u64))
                    }}</button>
            </div>
        </Show>
    }
}

/// Short confirmations and errors, announced to screen readers.
#[derive(Clone, Copy)]
pub struct Toasts {
    list: RwSignal<Vec<(u64, String, bool)>>,
    next: StoredValue<u64>,
}

impl Toasts {
    pub fn new() -> Self {
        Self {
            list: RwSignal::new(Vec::new()),
            next: StoredValue::new(0),
        }
    }

    /// Show `message` for a few seconds. Errors stay twice as long.
    pub fn show(self, message: String, error: bool) {
        let id = self.next.get_value();
        self.next.set_value(id + 1);
        self.list.update(|l| {
            l.push((id, message, error));
            // Only the newest few stay on screen.
            if l.len() > 4 {
                l.remove(0);
            }
        });
        spawn_local(async move {
            gloo_timers::future::TimeoutFuture::new(if error { 8000 } else { 4000 }).await;
            self.list.update(|l| l.retain(|(i, _, _)| *i != id));
        });
    }
}

#[component]
pub fn ToastRegion() -> impl IntoView {
    let toasts = expect_context::<Toasts>();
    view! {
        <div class="toasts" role="status" aria-live="polite">
            <For each=move || toasts.list.get() key=|(id, _, _)| *id let:t>
                <div class="toast" class:error=t.2>
                    <Icon name=if t.2 { "info" } else { "check" }/><span>{t.1.clone()}</span>
                    <button class="icon-button" aria-label="Dismiss" on:click=move |_| toasts.list.update(|l| l.retain(|(i, _, _)| *i != t.0))>
                        <Icon name="close"/></button>
                </div>
            </For>
        </div>
    }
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
