//! Every recording session with its totals, from `GET /api/stats/sessions`.
use std::collections::BTreeMap;

use blackbox_core::{Session, SessionStats};
use gloo_net::http::Request;
use leptos::{prelude::*, task::spawn_local};

use super::PageHeader;
use crate::{
    app::{Icon, bounded, count, date_time, dollars},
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

#[component]
pub fn Sessions(recorder: Recorder) -> impl IntoView {
    let router = expect_context::<Router>();
    let reload = RwSignal::new(0u32);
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
    let subtitle = Signal::derive(move || {
        let n = recorder.sessions.with(|s| s.len());
        format!(
            "{n} recording {} in this project",
            if n == 1 { "session" } else { "sessions" }
        )
    });
    view! {
        <PageHeader title="Sessions" subtitle>
            <label class="field search-field"><Icon name="search"/><span class="sr-only">"Search sessions"</span>
                <input type="search" placeholder="Search by name or #id" aria-label="Search sessions"
                    prop:value=move || query.get() on:input=move |ev| query.set(event_target_value(&ev))/></label>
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
                    <th scope="col">"Export"</th>
                </tr></thead>
                <tbody>
                    <For each=move || rows.get() key=|row| (row.session.id, row.stats.clone()) children=move |row| {
                        let id = row.session.id;
                        let s = row.stats.clone();
                        let num = move |f: fn(&SessionStats) -> String| s.as_ref().map(f).unwrap_or_else(|| "…".into());
                        view!{<tr class:current=move || recorder.session.get() == Some(id)>
                            <td><button class="link-button" on:click=move |_| open(id)
                                aria-current=move || (recorder.session.get() == Some(id)).then_some("true")>{row.session.name.clone()}</button>
                                {move || (recorder.recording.get() == Some(id)).then(|| view!{<span class="tag live" title="The proxy is recording into this session">"Recording"</span>})}</td>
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
                                <a class="button ghost" href=format!("/api/sessions/{id}/export?format=md") download=format!("blackbox-session-{id}.md")>"MD"</a>
                                " "
                                <a class="button ghost" href=format!("/api/sessions/{id}/export?format=json") download=format!("blackbox-session-{id}.json")>"JSON"</a>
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
