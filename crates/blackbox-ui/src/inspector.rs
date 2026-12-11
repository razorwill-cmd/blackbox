use crate::{
    app::{Icon, event_type, time},
    event_tabs::Tabs,
    files::Files,
    recorder::{ApiError, Recorder, decode},
};
use gloo_net::http::Request;
use leptos::{prelude::*, task::spawn_local};
use serde::Deserialize;

#[derive(Deserialize)]
struct Receipt {
    safety_snapshot_id: String,
}

#[component]
pub fn Inspector(recorder: Recorder) -> impl IntoView {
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
                {move || recorder.active.get().map(|e| {
                    let kind = event_type(&e);
                    view!{<div class="event-line"><span class="kind" data-kind=kind>{kind}</span><code>{format!("#{}", e.id)}</code>
                        <time>{format!("{} {}", time(e.created_at_ms), crate::format::zone())}</time></div>}
                })}
            </div>
            {move || match recorder.active.get() {
                None => view!{<div class="empty"><Icon name="code"/><b>"No event selected"</b>
                    <small>"Select an event on the timeline to inspect it."</small></div>}.into_any(),
                Some(_) => view!{<Tabs recorder/>}.into_any(),
            }}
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
        <Files recorder/>
    </div>}
}
