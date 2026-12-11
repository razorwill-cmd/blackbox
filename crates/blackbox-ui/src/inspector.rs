use crate::{
    app::{Icon, count, dollars, event_type, time},
    recorder::{ApiError, Recorder, decode, get},
};
use blackbox_core::{ChangeKind, Event, EventKind, FileDiff, SnapshotDiff, SnapshotEntry};
use gloo_net::http::Request;
use leptos::{prelude::*, task::spawn_local};
use serde::Deserialize;
use std::sync::Arc;

#[derive(Deserialize)]
struct Receipt {
    safety_snapshot_id: String,
}

#[component]
pub fn Inspector(recorder: Recorder) -> impl IntoView {
    let json = RwSignal::new(false);
    let confirming = RwSignal::new(None::<(i64, i64)>);
    let busy = RwSignal::new(false);
    let notice = RwSignal::new(None::<((i64, i64), String)>);
    let target = move || {
        recorder.active.with(|e| {
            e.as_ref()
                .filter(|e| e.snapshot_id.is_some())
                .map(|e| (e.session_id, e.id))
        })
    };
    Effect::new(move |_| {
        let selected = target();
        if confirming
            .get_untracked()
            .is_some_and(|pending| Some(pending) != selected)
        {
            confirming.set(None);
        }
    });
    let rewind = move |_| {
        let Some((session, event)) = confirming.get_untracked() else {
            return;
        };
        if busy.get_untracked() || target() != Some((session, event)) {
            return;
        }
        busy.set(true);
        confirming.set(None);
        notice.set(None);
        spawn_local(async move {
            let result: Result<Receipt, ApiError> = async {
                decode(
                    Request::post(&format!("/api/sessions/{session}/rewind/{event}"))
                        .send()
                        .await?,
                )
                .await
            }
            .await;
            let message = match result {
                Ok(receipt) => format!(
                    "Restored event #{event}. Safety snapshot {}",
                    receipt.safety_snapshot_id
                ),
                Err(error) => format!("Rewind failed for event #{event}. {error}"),
            };
            notice.set(Some(((session, event), message)));
            busy.set(false);
        });
    };
    view! {<div class="split">
        <section class="panel inspector" aria-label="Event inspector">
            <div class="panel-head"><div class="heading"><Icon name="code"/><h2>"Event inspector"</h2></div>
                <div class="switch" role="group" aria-label="Inspector view">
                    <button class:chosen=move||!json.get() aria-pressed=move||!json.get() on:click=move |_|json.set(false)>"Details"</button>
                    <button class:chosen=move||json.get() aria-pressed=move||json.get() on:click=move |_|json.set(true)>"JSON"</button>
                </div>
            </div>
            <div class="inspector-body">{move ||{
                let Some(e)=recorder.active.get() else{return view!{<div class="empty"><Icon name="code"/><b>"No event selected"</b><small>"Select an event on the timeline to inspect it."</small></div>}.into_any()};
                let kind=event_type(&e);
                let detail=match &e.kind {EventKind::Request{provider,..}=>provider.clone(),
                    EventKind::Response{status,request_id,..}=>format!("HTTP {status} · request #{request_id}"),EventKind::Snapshot=>"Workspace snapshot".into()};
                let branch=recorder.branches.with(|map|map.get(&e.branch_id).map(|b|b.name.clone()).unwrap_or_else(||e.branch_id.to_string()));
                view!{<div class="event-line"><span class="kind" data-kind=kind>{kind}</span><code>{format!("#{}",e.id)}</code><time>{format!("{} UTC",time(e.created_at_ms))}</time></div>
                    {if json.get(){
                        let value=match &e.kind {EventKind::Request{body,..}|EventKind::Response{body,..}=>serde_json::to_string_pretty(body),
                            EventKind::Snapshot=>serde_json::to_string_pretty(e.as_ref())};
                        view!{<pre class="json">{value.unwrap_or_default()}</pre>}.into_any()
                    }else{
                        view!{<dl><dt>"Source"</dt><dd>{detail}</dd><dt>"Branch"</dt><dd>{branch}</dd>
                            {e.http.as_ref().map(|h|view!{<dt>"Endpoint"</dt><dd><code>{format!("{} {}",h.method,h.path_and_query)}</code></dd>
                                {(!h.complete).then(||view!{<dt>"Capture"</dt><dd>"Incomplete"</dd>})}})}
                            {e.snapshot_id.as_ref().map(|id|view!{<dt>"Snapshot"</dt><dd><code title=id.clone()>{short_hash(id)}</code></dd>})}
                        </dl>{badges(&e)} }.into_any()
                    }}
                }.into_any()
            }}</div>
            <div class="restore">
                <Show when=move ||target().is_some() && confirming.get()==target() fallback=move||view!{
                    <button class="rewind" disabled=move||busy.get() || target().is_none()
                        on:click=move |_|{notice.set(None);recorder.cursor.set(target().map(|(_,id)|id));confirming.set(target());}>
                        <Icon name="rewind"/>{move||if busy.get() {"Restoring…"}else{"Rewind workspace"}}</button>
                }>
                    <p>{move ||target().map(|(_,id)|format!("Restore event #{id}? Current edits will be saved in a safety snapshot."))}</p>
                    <button class="rewind" on:click=rewind>"Confirm rewind"</button>
                    <button class="cancel" on:click=move |_|confirming.set(None)>"Cancel"</button>
                </Show>
                {move||notice.get().filter(|(key,_)|Some(*key)==target()).map(|(_,m)|view!{<p role="status">{m}</p>})}
            </div>
        </section>
        <section class="panel diff" aria-label="File diff"><div class="panel-head"><div class="heading"><Icon name="diff"/><h2>"File diff"</h2></div>
            <span class="format">"Unified"</span></div>
            <Diff recorder/>
        </section>
    </div>}
}

fn short_hash(id: &str) -> String {
    id.chars().take(12).collect()
}
fn badges(e: &Event) -> impl IntoView {
    if let EventKind::Response { usage, .. } = &e.kind {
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
        Some(view! {<div class="badges"><span>{tokens}</span><span>{cost}</span></div>})
    } else {
        None
    }
}

#[component]
fn Diff(recorder: Recorder) -> impl IntoView {
    let snapshot = Memo::new(move |_| {
        let event = recorder.active.get()?;
        recorder.events.with(|events| {
            recorder
                .branches
                .with(|branches| crate::comparison::manifests(&event, events, branches))
        })
    });
    let retry = RwSignal::new(0u32);
    let data = LocalResource::new(move || {
        let id = snapshot.get();
        retry.track();
        async move {
            let id = id?;
            let (target, base) = &id;
            let path = format!(
                "/api/snapshots/{target}/diff?base={}",
                base.as_deref().unwrap_or("")
            );
            let result = get::<SnapshotDiff>(&path)
                .await
                .map(Arc::new)
                .map_err(|e| e.to_string());
            Some((id, result))
        }
    });
    view! {
        {move || {
            let Some(id) = snapshot.get() else {return view!{<div class="empty"><Icon name="diff"/><b>"No snapshot selected"</b><small>"File changes appear for events with a checkpoint."</small></div>}.into_any()};
            data.with(|loaded| match loaded.as_ref().and_then(Option::as_ref).filter(|(key,_)| key==&id).map(|(_,v)|v) {
                Some(Ok(diff)) => view!{
                    <div class="diff-files"><div class="panel-label">{format!("{} changed {}",diff.changes.len(),if diff.changes.len()==1 {"file"}else{"files"})} <code>{format!("{} → {}",diff.base_id.as_deref().map(short_hash).unwrap_or_else(||"∅".into()),short_hash(&diff.snapshot_id))}</code></div>
                        {diff.changes.iter().enumerate().map(|(i,c)|file_view(c,i==0)).collect_view()}
                    </div>
                }.into_any(),
                Some(Err(e)) => view!{<div class="problem" role="alert">{format!("Could not load diff. {e}")} <button on:click=move |_| retry.update(|n|*n+=1)>"Retry"</button></div>}.into_any(),
                None => view!{<p class="quiet">"Loading file changes…"</p>}.into_any(),
            })
        }}
    }
}

fn describe(entry: &Option<SnapshotEntry>) -> String {
    match entry {
        Some(SnapshotEntry::Directory) => "directory".into(),
        Some(SnapshotEntry::Symlink { target }) => format!("link → {target}"),
        Some(SnapshotEntry::File { hash, size, mode }) => {
            let mode = mode.map(|m| format!(" · {m:o}")).unwrap_or_default();
            format!(
                "{} bytes · {}{mode}",
                size,
                hash.chars().take(10).collect::<String>()
            )
        }
        None => "absent".into(),
    }
}

fn file_view(change: &FileDiff, open: bool) -> impl IntoView {
    let label = match change.change {
        ChangeKind::Added => "Added",
        ChangeKind::Deleted => "Deleted",
        ChangeKind::Modified => "Modified",
    };
    let body = match &change.patch {
        Some(patch) => view!{<pre class="patch">{patch.lines().map(|line| {
            let style = match line.as_bytes().first() {Some(b'+')=>"plus",Some(b'-')=>"minus",Some(b'@')=>"hunk",_=>""};
            view!{<span class=style>{line.to_owned()}</span>}
        }).collect_view()}</pre>}.into_any(),
        None => view!{<p class="quiet">{format!("{} → {}",describe(&change.before),describe(&change.after))}</p>}.into_any(),
    };
    view! {<details class="file" open=open><summary><span data-change=label>{label}</span>{change.path.clone()}</summary>{body}</details>}
}
