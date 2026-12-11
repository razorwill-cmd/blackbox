//! What the project's history occupies, and garbage collection with a preview
//! and a confirmation before anything is deleted.
use blackbox_core::{GcResult, StorageStats};
use gloo_net::http::Request;
use leptos::{prelude::*, task::spawn_local};

use super::PageHeader;
use crate::{
    app::{Icon, bytes, count, date_time},
    recorder::{ApiError, decode, get},
};

#[component]
pub fn Storage() -> impl IntoView {
    let reload = RwSignal::new(0u32);
    let stats = LocalResource::new(move || {
        reload.track();
        async move {
            get::<StorageStats>("/api/storage")
                .await
                .map_err(|e| e.to_string())
        }
    });
    view! {
        <PageHeader title="Storage" subtitle=Signal::derive(|| "This project's .blackbox folder".to_owned())>
            <button class="button" on:click=move |_| reload.update(|n| *n += 1)><Icon name="refresh"/>"Refresh"</button>
        </PageHeader>
        {move || match stats.get() {
            None => view!{<p class="quiet" role="status">"Loading…"</p>}.into_any(),
            Some(Err(e)) => view!{<div class="banner danger" role="alert">{format!("Could not load storage figures. {e}")}</div>}.into_any(),
            Some(Ok(s)) => view!{<Figures stats=s/>}.into_any(),
        }}
        <Collect reload/>
    }
}

#[component]
fn Figures(stats: StorageStats) -> impl IntoView {
    let s = stats;
    let repeats = s.captures.saturating_sub(s.snapshots);
    let cards = [
        (
            "Database",
            bytes(s.database_bytes),
            "history.sqlite3 with its write-ahead log".to_owned(),
            "Sessions, events, request and response bodies, and snapshot manifests.",
        ),
        (
            "Stored file contents",
            bytes(s.object_bytes),
            format!("{} compressed objects", count(s.objects)),
            "Each distinct file version is stored once, compressed, and shared by every snapshot that has it.",
        ),
        (
            "Snapshots",
            count(s.snapshots),
            format!("from {} captures", count(s.captures)),
            "Captures with identical files share one snapshot.",
        ),
        (
            "Repeated captures",
            count(repeats),
            "matched an earlier snapshot".to_owned(),
            "A checkpoint taken when nothing changed costs almost no space.",
        ),
        (
            "On the timeline",
            count(s.timeline_snapshots),
            "snapshots, always kept".to_owned(),
            "Snapshots a timeline event uses are never removed by garbage collection.",
        ),
        (
            "Safety snapshots",
            count(s.safety_captures),
            "saved before restores".to_owned(),
            "Pruning by age can remove old ones; their restores can then no longer be undone.",
        ),
        (
            "Oldest capture",
            s.oldest_capture_ms
                .map_or_else(|| "—".to_owned(), date_time),
            crate::format::zone().to_owned(),
            "When the earliest capture still stored was taken.",
        ),
    ];
    view! {
        <section class="metrics wide" aria-label="Storage figures">
            {cards.into_iter().map(|(label, value, detail, help)| view!{
                <article class="metric" title=help>
                    <div class="metric-label">{label}</div>
                    <strong class="metric-value">{value}</strong>
                    <small class="metric-detail">{detail}</small>
                </article>
            }).collect_view()}
        </section>
    }
}

/// "1 capture" or "3 captures".
fn many(n: u64, noun: &str) -> String {
    format!("{} {noun}{}", count(n), if n == 1 { "" } else { "s" })
}

/// The garbage-collection options a preview was made for.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Options {
    prune_days: Option<u32>,
}

#[component]
fn Collect(reload: RwSignal<u32>) -> impl IntoView {
    let prune = RwSignal::new(false);
    let days = RwSignal::new(30u32);
    let options = Memo::new(move |_| Options {
        prune_days: prune.get().then(|| days.get()),
    });
    let preview = RwSignal::new(None::<(Options, GcResult)>);
    let done = RwSignal::new(None::<GcResult>);
    let busy = RwSignal::new(false);
    let confirming = RwSignal::new(false);
    let error = RwSignal::new(None::<String>);
    // A preview only stands for the options it was made with.
    Effect::new(move |_| {
        options.track();
        confirming.set(false);
    });
    let query = |o: Options| {
        o.prune_days
            .map_or_else(String::new, |d| format!("?prune_older_than_days={d}"))
    };
    let run_preview = move |_| {
        let o = options.get_untracked();
        busy.set(true);
        error.set(None);
        done.set(None);
        spawn_local(async move {
            match get::<GcResult>(&format!("/api/gc{}", query(o))).await {
                Ok(r) => preview.set(Some((o, r))),
                Err(e) => error.set(Some(format!("Could not preview. {e}"))),
            }
            busy.set(false);
        });
    };
    let delete = move |_| {
        let o = options.get_untracked();
        if busy.get_untracked()
            || preview.with_untracked(|p| p.as_ref().map(|(k, _)| *k)) != Some(o)
        {
            return;
        }
        busy.set(true);
        confirming.set(false);
        error.set(None);
        spawn_local(async move {
            let result: Result<GcResult, ApiError> = async {
                let body =
                    serde_json::json!({"confirm": true, "prune_older_than_days": o.prune_days});
                decode(Request::post("/api/gc").json(&body)?.send().await?).await
            }
            .await;
            match result {
                Ok(r) => {
                    done.set(Some(r));
                    preview.set(None);
                }
                Err(e) => error.set(Some(format!("Deleting failed. {e}"))),
            }
            busy.set(false);
            reload.update(|n| *n += 1);
        });
    };
    let valid = move || !prune.get() || (1..=36_500).contains(&days.get());
    let current = move || {
        preview
            .get()
            .filter(|(k, _)| *k == options.get())
            .map(|(_, r)| r)
    };
    view! {
        <section class="panel" aria-label="Free up space">
            <div class="panel-head"><div class="heading"><Icon name="disk"/><h2>"Free up space"</h2></div></div>
            <div class="pad gc">
                <p>"Garbage collection deletes stored file contents that no snapshot uses, such as pieces left by an interrupted capture. "
                    "It never makes a checkpoint on the timeline unrestorable."</p>
                <label class="check"><input type="checkbox" prop:checked=move || prune.get() on:change=move |ev| prune.set(event_target_checked(&ev))/>
                    "Also forget captures older than"</label>
                <label class="field days"><span class="sr-only">"Days"</span>
                    <input type="number" min="1" max="36500" disabled=move || !prune.get() prop:value=move || days.get().to_string()
                        on:input=move |ev| days.set(event_target_value(&ev).parse().unwrap_or(0))/></label>
                <span>"days that no timeline event uses"</span>
                {move || prune.get().then(|| view!{<p class="limit">"This includes old safety snapshots: restores they saved can then no longer be undone."</p>})}
                {move || (!valid()).then(|| view!{<p class="limit" role="alert">"Enter a number of days from 1 to 36500."</p>})}
                <div class="gc-actions">
                    <button class="button" disabled=move || busy.get() || !valid() on:click=run_preview><Icon name="search"/>"Preview"</button>
                </div>
                {move || current().map(|r| {
                    let nothing = r.objects_removed == 0 && r.captures_removed == 0 && r.snapshots_removed == 0;
                    view!{<div class="banner" role="status">
                        {if nothing { "Nothing to delete.".to_owned() } else { format!(
                            "Would forget {} and {}, and delete {}, freeing {}.",
                            many(r.captures_removed, "capture"), many(r.snapshots_removed, "snapshot"),
                            many(r.objects_removed, "stored file"), bytes(r.bytes_freed)) }}
                    </div>
                    {(!nothing).then(|| view!{<div class="restore">
                        <Show when=move || confirming.get() fallback=move || view!{
                            <button class="rewind" disabled=move || busy.get() on:click=move |_| confirming.set(true)>"Delete…"</button>}>
                            <p>"Delete these permanently? This cannot be undone."</p>
                            <button class="rewind confirm" on:click=delete>"Confirm delete"</button>
                            <button class="cancel" on:click=move |_| confirming.set(false)>"Cancel"</button>
                        </Show>
                    </div>})}}
                })}
                {move || done.get().map(|r| view!{<div class="banner success" role="status">{format!(
                    "Done. Forgot {} and {}, deleted {} and freed {}.",
                    many(r.captures_removed, "capture"), many(r.snapshots_removed, "snapshot"),
                    many(r.objects_removed, "stored file"), bytes(r.bytes_freed))}</div>})}
                {move || error.get().map(|e| view!{<div class="banner danger" role="alert">{e}</div>})}
            </div>
        </section>
    }
}
