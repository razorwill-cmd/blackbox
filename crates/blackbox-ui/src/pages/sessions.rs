//! Every recording session with its totals, from `GET /api/stats/sessions`.
use std::collections::BTreeMap;

use blackbox_core::{Session, SessionStats};
use gloo_net::http::Request;
use leptos::{prelude::*, task::spawn_local};

use super::PageHeader;
use crate::{
    app::{Icon, Toasts, bounded, count, date_time, dollars},
    recorder::{ApiError, Recorder, decode, get},
    route::Page,
    shell::Router,
};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Column {
    Name,
    Id,
    Created,
    Events,
    Checkpoints,
    Branches,
    Tokens,
    Cost,
    Last,
}

impl Column {
    const ALL: [(Column, &'static str); 9] = [
        (Column::Name, "Session"),
        (Column::Id, "ID"),
        (Column::Created, "Created"),
        (Column::Events, "Events"),
        (Column::Checkpoints, "Checkpoints"),
        (Column::Branches, "Branches"),
        (Column::Tokens, "Reported tokens"),
        (Column::Cost, "Est. cost"),
        (Column::Last, "Last activity"),
    ];

    fn numeric(self) -> bool {
        !matches!(self, Column::Name | Column::Created | Column::Last)
    }
}

#[derive(Clone, PartialEq)]
struct Row {
    session: Session,
    stats: Option<SessionStats>,
}

impl Row {
    fn key(&self, column: Column) -> (i64, String) {
        let s = self.stats.as_ref();
        let n = |f: fn(&SessionStats) -> u64| s.map_or(-1, |s| f(s) as i64);
        match column {
            Column::Name => (0, self.session.name.to_lowercase()),
            Column::Id => (self.session.id, String::new()),
            Column::Created => (self.session.created_at_ms, String::new()),
            Column::Events => (n(|s| s.events), String::new()),
            Column::Checkpoints => (n(|s| s.checkpoints), String::new()),
            Column::Branches => (n(|s| s.branches), String::new()),
            Column::Tokens => (n(|s| s.input_tokens + s.output_tokens), String::new()),
            Column::Cost => (n(|s| s.cost_usd_micros), String::new()),
            Column::Last => (s.and_then(|s| s.last_event_ms).unwrap_or(-1), String::new()),
        }
    }
}

#[derive(serde::Deserialize)]
struct Pruned {
    deleted: u64,
}

#[component]
pub fn Sessions(recorder: Recorder) -> impl IntoView {
    let router = expect_context::<Router>();
    let toasts = expect_context::<Toasts>();
    let reload = RwSignal::new(0u32);
    let pruning = RwSignal::new(false);
    let editing_id = RwSignal::new(None::<i64>);
    let editing_name = RwSignal::new(String::new());
    let confirm_delete = RwSignal::new(None::<i64>);
    let busy_id = RwSignal::new(None::<i64>);
    // Refresh when sessions appear or the open session records something.
    Effect::new(move |_| {
        recorder.sessions.with(|s| s.len());
        recorder.events.with(|e| e.len());
        reload.update(|n| *n += 1);
    });
    let stats = LocalResource::new(move || {
        reload.get();
        async move {
            get::<Vec<SessionStats>>("/api/stats/sessions")
                .await
                .map_err(|e| e.to_string())
        }
    });
    let query = RwSignal::new(String::new());
    let sort = RwSignal::new((Column::Id, true));
    let rows = Memo::new(move |_| {
        let stats: BTreeMap<i64, SessionStats> = stats
            .get()
            .and_then(Result::ok)
            .map(|list| list.into_iter().map(|s| (s.session_id, s)).collect())
            .unwrap_or_default();
        let needle = query.get().trim().to_lowercase();
        let (column, descending) = sort.get();
        let mut rows: Vec<Row> = recorder.sessions.with(|sessions| {
            sessions
                .values()
                .filter(|s| {
                    needle.is_empty()
                        || s.name.to_lowercase().contains(&needle)
                        || s.id.to_string() == needle.trim_start_matches('#')
                })
                .map(|s| Row {
                    session: s.clone(),
                    stats: stats.get(&s.id).cloned(),
                })
                .collect()
        });
        rows.sort_by(|a, b| {
            a.key(column)
                .cmp(&b.key(column))
                .then(a.session.id.cmp(&b.session.id))
        });
        if descending {
            rows.reverse();
        }
        rows
    });
    let open = move |id: i64| {
        recorder.select_session(id);
        router.go(Page::Overview);
    };
    let empty_count = Memo::new(move |_| {
        let recording_id = recorder.recording.get();
        rows.with(|list| {
            list.iter()
                .filter(|r| {
                    Some(r.session.id) != recording_id
                        && r.stats.as_ref().is_some_and(|s| s.events == 0)
                })
                .count()
        })
    });
    let prune_empty = move |_| {
        if pruning.get_untracked() {
            return;
        }
        pruning.set(true);
        let keep = recorder.recording.get_untracked();
        spawn_local(async move {
            let result: Result<Pruned, ApiError> = async {
                decode(
                    Request::post("/api/sessions/prune-empty")
                        .json(&serde_json::json!({ "keep_session_id": keep }))?
                        .send()
                        .await?,
                )
                .await
            }
            .await;
            match result {
                Ok(Pruned { deleted }) => {
                    recorder.refresh();
                    reload.update(|n| *n += 1);
                    toasts.show(
                        if deleted == 0 {
                            "No empty sessions to remove.".to_owned()
                        } else {
                            format!(
                                "Removed {deleted} empty {}.",
                                if deleted == 1 { "session" } else { "sessions" }
                            )
                        },
                        false,
                    );
                }
                Err(e) => toasts.show(format!("Could not clean up sessions: {e}"), true),
            }
            pruning.set(false);
        });
    };
    let save_rename = move |id: i64| {
        let next = editing_name.get_untracked().trim().to_owned();
        if next.is_empty() || busy_id.get_untracked().is_some() {
            return;
        }
        busy_id.set(Some(id));
        spawn_local(async move {
            let result: Result<Session, ApiError> = async {
                decode(
                    Request::patch(&format!("/api/sessions/{id}"))
                        .json(&serde_json::json!({ "name": next }))?
                        .send()
                        .await?,
                )
                .await
            }
            .await;
            match result {
                Ok(updated) => {
                    recorder.sessions.update(|map| {
                        map.insert(updated.id, updated);
                    });
                    editing_id.set(None);
                    toasts.show("Session renamed.".to_owned(), false);
                }
                Err(e) => toasts.show(format!("Could not rename session: {e}"), true),
            }
            busy_id.set(None);
        });
    };
    let do_delete = move |id: i64| {
        if busy_id.get_untracked().is_some() {
            return;
        }
        busy_id.set(Some(id));
        spawn_local(async move {
            let result: Result<(), ApiError> = async {
                let response = Request::delete(&format!("/api/sessions/{id}"))
                    .send()
                    .await?;
                if response.ok() {
                    Ok(())
                } else {
                    Err(ApiError::Http(response.status(), response.status_text()))
                }
            }
            .await;
            match result {
                Ok(()) => {
                    confirm_delete.set(None);
                    recorder.sessions.update(|map| {
                        map.remove(&id);
                    });
                    if recorder.session.get_untracked() == Some(id) {
                        let fallback = recorder.recording.get_untracked().or_else(|| {
                            recorder
                                .sessions
                                .with_untracked(|m| m.keys().next_back().copied())
                        });
                        if let Some(next_id) = fallback {
                            recorder.select_session(next_id);
                        }
                    }
                    reload.update(|n| *n += 1);
                    toasts.show(format!("Deleted session #{id}."), false);
                }
                Err(e) => toasts.show(format!("Could not delete session: {e}"), true),
            }
            busy_id.set(None);
        });
    };
    let subtitle = Signal::derive(move || {
        let n = recorder.sessions.with(|s| s.len());
        format!(
            "{n} {} · each AI app shares one continuous timeline",
            if n == 1 { "session" } else { "sessions" }
        )
    });
    view! {
        <PageHeader title="Sessions & Reports" subtitle>
            <label class="field search-field"><Icon name="search"/><span class="sr-only">"Search sessions"</span>
                <input type="search" placeholder="Search by name or #id" aria-label="Search sessions"
                    prop:value=move || query.get() on:input=move |ev| query.set(event_target_value(&ev))/></label>
            <Show when=move || empty_count.get() != 0>
                <button class="button" on:click=prune_empty disabled=move || pruning.get()>
                    {move || if pruning.get() {
                        "Cleaning…".to_owned()
                    } else {
                        format!("Clean up {} empty", empty_count.get())
                    }}
                </button>
            </Show>
            <button class="button" on:click=move |_| { recorder.refresh(); reload.update(|n| *n += 1); }><Icon name="refresh"/>"Refresh"</button>
        </PageHeader>
        <NewSession recorder/>
        {move || stats.get().and_then(Result::err).map(|e| view!{
            <div class="banner danger" role="alert">{format!("Could not load session totals. {e}")}
                <button class="button" on:click=move |_| reload.update(|n| *n += 1)>"Retry"</button></div>
        })}
        <div class="panel table-panel">
            <table class="data-table">
                <caption class="sr-only">"Recording sessions. Select a column header to sort."</caption>
                <thead><tr>
                    {Column::ALL.into_iter().map(|(column, label)| {
                        let state = move || match sort.get() {
                            (c, true) if c == column => "descending",
                            (c, false) if c == column => "ascending",
                            _ => "none",
                        };
                        view!{<th scope="col" class:num=column.numeric() aria-sort=state>
                            <button class="sort" on:click=move |_| sort.update(|(c, d)| {
                                if *c == column { *d = !*d } else { *c = column; *d = column.numeric() || column == Column::Last || column == Column::Created }
                            })>{label}{matches!(column, Column::Created | Column::Last).then(|| format!(" ({})", crate::format::zone()))}<span class="sort-mark" aria-hidden="true">{move || match state() { "descending" => "↓", "ascending" => "↑", _ => "" }}</span></button>
                        </th>}
                    }).collect_view()}
                    <th scope="col">"Actions"</th>
                </tr></thead>
                <tbody>
                    <For each=move || rows.get() key=|row| (row.session.id, row.session.name.clone(), row.stats.clone()) children=move |row| {
                        let id = row.session.id;
                        let name_for_edit = row.session.name.clone();
                        let s = row.stats.clone();
                        let num = move |f: fn(&SessionStats) -> String| s.as_ref().map(f).unwrap_or_else(|| "…".into());
                        view!{<tr class:current=move || recorder.session.get() == Some(id)>
                            <td>
                                {move || if editing_id.get() == Some(id) {
                                    view! {
                                        <form class="inline-form" on:submit=move |ev| { ev.prevent_default(); save_rename(id); }>
                                            <input type="text" maxlength="200" prop:value=move || editing_name.get()
                                                on:input=move |ev| editing_name.set(event_target_value(&ev))/>
                                            <button class="action" type="submit" disabled=move || busy_id.get() == Some(id)>"Save"</button>
                                            <button class="button ghost" type="button" on:click=move |_| editing_id.set(None)>"Cancel"</button>
                                        </form>
                                    }.into_any()
                                } else {
                                    let display_name = name_for_edit.clone();
                                    view! {
                                        <button class="link-button" on:click=move |_| open(id)
                                            aria-current=move || (recorder.session.get() == Some(id)).then_some("true")>{display_name}</button>
                                        {move || (recorder.recording.get() == Some(id)).then(|| view!{<span class="tag live" title="The proxy is recording into this session">"Live"</span>})}
                                    }.into_any()
                                }}
                            </td>
                            <td class="num mono">{format!("#{id}")}</td>
                            <td class="mono">{date_time(row.session.created_at_ms)}</td>
                            <td class="num mono">{num(|s| count(s.events))}</td>
                            <td class="num mono">{num(|s| count(s.checkpoints))}</td>
                            <td class="num mono">{num(|s| count(s.branches))}</td>
                            <td class="num mono" title="Input plus output tokens the provider reported. ≥ means some responses reported no usage.">
                                {num(|s| bounded(s.usage_reported, s.usage_expected, count(s.input_tokens + s.output_tokens)))}</td>
                            <td class="num mono" title="Estimated from list prices, not an invoice. ≥ means some responses could not be priced.">
                                {num(|s| bounded(s.priced, s.usage_expected, dollars(s.cost_usd_micros)))}</td>
                            <td class="mono">{num(|s| s.last_event_ms.map(date_time).unwrap_or_else(|| "—".into()))}</td>
                            <td class="mono">
                                {move || {
                                    let edit_label = row.session.name.clone();
                                    let is_live = recorder.recording.get() == Some(id);
                                    if confirm_delete.get() == Some(id) {
                                        view! {
                                            <button class="button danger-text" disabled=move || busy_id.get() == Some(id)
                                                on:click=move |_| do_delete(id)>"Confirm delete"</button>
                                            " "
                                            <button class="button ghost" on:click=move |_| confirm_delete.set(None)>"Cancel"</button>
                                        }.into_any()
                                    } else {
                                        view! {
                                            <button class="button ghost" on:click=move |_| {
                                                editing_name.set(edit_label.clone());
                                                editing_id.set(Some(id));
                                            }>"Rename"</button>
                                            " "
                                            <a class="button ghost" href=format!("/api/sessions/{id}/export?format=md") download=format!("blackbox-session-{id}.md")>"MD"</a>
                                            " "
                                            <a class="button ghost" href=format!("/api/sessions/{id}/export?format=json") download=format!("blackbox-session-{id}.json")>"JSON"</a>
                                            " "
                                            <button class="button ghost danger-text" disabled=is_live
                                                title=if is_live { "Currently recording session cannot be deleted" } else { "Delete this session" }
                                                on:click=move |_| confirm_delete.set(Some(id))>"Delete"</button>
                                        }.into_any()
                                    }
                                }}
                            </td>
                        </tr>}
                    }/>
                </tbody>
            </table>
            {move || rows.with(Vec::is_empty).then(|| view!{<div class="empty"><Icon name="sessions"/>
                <b>{move || if query.with(String::is_empty) { "No sessions yet" } else { "No session matches" }}</b>
                <small>"Each run of blackbox start records a new session."</small></div>})}
        </div>
    }
}

#[derive(serde::Deserialize)]
struct Created {
    session: Session,
}

/// Create a session through the authenticated API.
#[component]
fn NewSession(recorder: Recorder) -> impl IntoView {
    let name = RwSignal::new(String::new());
    let busy = RwSignal::new(false);
    let error = RwSignal::new(None::<String>);
    let submit = move |ev: leptos::ev::SubmitEvent| {
        ev.prevent_default();
        let title = name.get_untracked().trim().to_owned();
        if title.is_empty() || busy.get_untracked() {
            return;
        }
        busy.set(true);
        error.set(None);
        spawn_local(async move {
            let result: Result<Created, ApiError> = async {
                decode(
                    Request::post("/api/sessions")
                        .json(&serde_json::json!({ "name": title }))?
                        .send()
                        .await?,
                )
                .await
            }
            .await;
            match result {
                Ok(Created { session }) => {
                    name.set(String::new());
                    recorder.sessions.update(|map| {
                        map.insert(session.id, session);
                    });
                }
                Err(e) => error.set(Some(format!("Could not create the session. {e}"))),
            }
            busy.set(false);
        });
    };
    view! {
        <form class="inline-form" on:submit=submit>
            <label class="field"><span class="sr-only">"New session name"</span>
                <input type="text" maxlength="200" placeholder="New session name" aria-label="New session name"
                    prop:value=move || name.get() on:input=move |ev| name.set(event_target_value(&ev))/></label>
            <button class="button" type="submit" disabled=move || busy.get() || name.with(|n| n.trim().is_empty())>
                <Icon name="plus"/>{move || if busy.get() { "Creating…" } else { "New session" }}</button>
            <small class="hint">"New sessions are for organizing history; the proxy keeps recording into the session it started with."</small>
            {move || error.get().map(|e| view!{<span class="form-error" role="alert">{e}</span>})}
        </form>
    }
}
