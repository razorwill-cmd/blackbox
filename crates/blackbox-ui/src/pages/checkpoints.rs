//! Every checkpoint in the open session, comparison between any two, and the
//! recovery flow: preview what a restore changes, confirm, then undo it from
//! the safety snapshot the restore saved.
use blackbox_core::{ChangeKind, PRE_REWIND_SAFETY, RestorePreview, SnapshotDiff, SnapshotRecord};
use gloo_net::http::Request;
use leptos::{prelude::*, task::spawn_local};
use serde::Deserialize;

use super::PageHeader;
use crate::{
    app::{Icon, date_time, short},
    patch,
    recorder::{ApiError, Recorder, decode, get},
    recovery::{self, Checkpoint},
};

/// What the user picked to restore: a checkpoint or a safety snapshot.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Target {
    snapshot: String,
    title: String,
}

#[derive(Clone, Deserialize)]
struct Restored {
    safety_snapshot_id: String,
}

/// The last restore, kept so it can be undone.
#[derive(Clone)]
struct Receipt {
    title: String,
    safety: String,
}

/// Paths listed in a preview before "and N more".
const SHOWN: usize = 200;

#[component]
pub fn Checkpoints(recorder: Recorder) -> impl IntoView {
    let query = RwSignal::new(String::new());
    let target = RwSignal::new(None::<Target>);
    let receipt = RwSignal::new(None::<Receipt>);
    let reload = RwSignal::new(0u32);
    let rows = Memo::new(move |_| {
        let branch = recorder.branch.get();
        recorder.events.with(|events| {
            recovery::checkpoints(
                events
                    .values()
                    .map(|e| e.as_ref())
                    .filter(|e| branch.is_none_or(|b| e.branch_id == b)),
            )
        })
    });
    let branch_name = move |id: i64| {
        recorder.branches.with(|b| {
            b.get(&id)
                .map_or_else(|| format!("#{id}"), |b| b.name.clone())
        })
    };
    let shown = Memo::new(move |_| {
        let q = query.get();
        rows.get()
            .into_iter()
            .filter(|r| recovery::matches(r, &branch_name(r.branch_id), &q))
            .collect::<Vec<_>>()
    });
    // A new session starts a new selection.
    Effect::new(move |_| {
        recorder.session.track();
        target.set(None);
    });
    let safety = LocalResource::new(move || {
        reload.track();
        async move {
            get::<Vec<SnapshotRecord>>(&format!(
                "/api/snapshots?label={PRE_REWIND_SAFETY}&limit={SAFETY_PAGE}"
            ))
            .await
            .map_err(|e| e.to_string())
        }
    });
    // Older pages, appended by "Show older". Reloading starts over; the
    // generation keeps a page that arrives after a reload from being added.
    let older = RwSignal::new(Vec::<SnapshotRecord>::new());
    let older_done = RwSignal::new(false);
    let older_busy = RwSignal::new(false);
    let older_error = RwSignal::new(None::<String>);
    let generation = RwSignal::new(0u32);
    Effect::new(move |_| {
        reload.track();
        generation.update(|g| *g += 1);
        older.set(Vec::new());
        older_done.set(false);
        older_error.set(None);
    });
    let show_older = move |_| {
        let last = older
            .with_untracked(|o| o.last().map(|r| r.id))
            .or_else(|| {
                safety.with_untracked(|s| {
                    s.as_ref()
                        .and_then(|s| s.as_ref().ok())
                        .and_then(|s| s.last().map(|r| r.id))
                })
            });
        let Some(before) = last else { return };
        let mine = generation.get_untracked();
        older_busy.set(true);
        spawn_local(async move {
            let page = get::<Vec<SnapshotRecord>>(&format!(
                "/api/snapshots?label={PRE_REWIND_SAFETY}&limit={SAFETY_PAGE}&before={before}"
            ))
            .await;
            if generation.get_untracked() == mine {
                match page {
                    Ok(page) => {
                        older_done.set(page.len() < SAFETY_PAGE);
                        older.update(|o| o.extend(page));
                        older_error.set(None);
                    }
                    Err(e) => older_error.set(Some(format!("Could not load older snapshots. {e}"))),
                }
            }
            older_busy.set(false);
        });
    };
    let subtitle = Signal::derive(move || {
        let n = rows.with(Vec::len);
        match recorder.session.get() {
            None => "No session selected".to_owned(),
            Some(id) => format!(
                "Session #{id} · {n} {}",
                if n == 1 { "checkpoint" } else { "checkpoints" }
            ),
        }
    });
    let pick = move |row: &Checkpoint| Target {
        snapshot: row.snapshot_id.clone(),
        title: format!("checkpoint #{}", row.event_id),
    };
    view! {
        <PageHeader title="Checkpoints" subtitle>
            <label class="field search-field"><Icon name="search"/><span class="sr-only">"Search checkpoints"</span>
                <input type="search" placeholder="Search #id, hash, branch, reason" aria-label="Search checkpoints"
                    prop:value=move || query.get() on:input=move |ev| query.set(event_target_value(&ev))/></label>
        </PageHeader>
        <p class="note">"A checkpoint is a snapshot of your project's files. Restoring one saves your current files first as a "
            <b>"safety snapshot"</b>", so every restore can be undone. Checkpoints with identical files share one stored snapshot."</p>
        <crate::app::OlderHistory recorder what="Older checkpoints appear here once loaded."/>
        <ReceiptBanner receipt target/>
        <div class="split recovery">
            <section class="panel table-panel" aria-label="Checkpoints">
                <div class="panel-head"><div class="heading"><Icon name="checkpoint"/><h2>"Checkpoints"</h2></div></div>
                {move || if shown.with(Vec::is_empty) {
                    view!{<div class="empty"><Icon name="checkpoint"/>
                        <b>{move || if rows.with(Vec::is_empty) { "No checkpoints in this session" } else { "No checkpoint matches" }}</b>
                        <small>"Checkpoints are taken before each request that can use tools, and when you press Checkpoint in the toolbar."</small></div>}.into_any()
                } else {
                    view!{<table class="data-table">
                        <caption class="sr-only">"Checkpoints, newest first. Choose one to preview restoring it."</caption>
                        <thead><tr>{["Event".to_owned(), format!("Time ({})", crate::format::zone()), "Branch".into(), "Reason".into(), "Snapshot".into(), String::new()].into_iter()
                            .map(|h| view!{<th scope="col"><span class="th">{h}</span></th>}).collect_view()}</tr></thead>
                        <tbody>
                            <For each=move || shown.get() key=|r| r.event_id let:row>
                                {
                                    let chosen = pick(&row);
                                    let mine = chosen.clone();
                                    let id = row.event_id;
                                    view!{<tr class:current=move || target.with(|t| t.as_ref() == Some(&mine))>
                                        <td class="mono">{format!("#{id}")}</td>
                                        <td class="mono">{date_time(row.created_at_ms)}</td>
                                        <td>{branch_name(row.branch_id)}</td>
                                        <td>{row.reason}</td>
                                        <td class="mono" title=row.snapshot_id.clone()>{short(&row.snapshot_id).to_owned()}
                                            {row.same_as.map(|first| view!{<span class="tag" title="Same files as an earlier checkpoint; stored once">{format!("same as #{first}")}</span>})}</td>
                                        <td><button class="button" on:click=move |_| target.set(Some(chosen.clone()))
                                            aria-label=format!("Preview restoring checkpoint #{id}")>"Preview restore"</button></td>
                                    </tr>}
                                }
                            </For>
                        </tbody>
                    </table>}.into_any()
                }}
            </section>
            <RestorePanel target receipt reload/>
        </div>
        <Compare rows/>
        <section class="panel table-panel" aria-label="Safety snapshots">
            <div class="panel-head"><div class="heading"><Icon name="undo"/><h2>"Safety snapshots"</h2></div></div>
            <p class="note pad">"Saved automatically before every restore, in every session. Restore one to undo that restore."</p>
            {move || match safety.get() {
                None => view!{<p class="quiet" role="status">"Loading…"</p>}.into_any(),
                Some(Err(e)) => view!{<div class="banner danger" role="alert">{format!("Could not load snapshots. {e}")}</div>}.into_any(),
                Some(Ok(first)) => {
                    let first_full = first.len() == SAFETY_PAGE;
                    let mut list = first;
                    list.extend(older.get());
                    let more = first_full && !older_done.get();
                    if list.is_empty() {
                        view!{<div class="empty"><Icon name="undo"/><b>"No restores yet"</b></div>}.into_any()
                    } else {
                        view!{<table class="data-table">
                            <caption class="sr-only">"Safety snapshots, newest first"</caption>
                            <thead><tr>{[format!("Saved ({})", crate::format::zone()), "Snapshot".into(), String::new()].into_iter()
                                .map(|h| view!{<th scope="col"><span class="th">{h}</span></th>}).collect_view()}</tr></thead>
                            <tbody>{list.into_iter().map(|r| {
                                let when = date_time(r.created_at_ms);
                                let chosen = Target { snapshot: r.snapshot_id.clone(), title: format!("the safety snapshot from {when} {}", crate::format::zone()) };
                                let mine = chosen.clone();
                                view!{<tr class:current=move || target.with(|t| t.as_ref() == Some(&mine))>
                                    <td class="mono">{when}</td>
                                    <td class="mono" title=r.snapshot_id.clone()>{short(&r.snapshot_id).to_owned()}</td>
                                    <td><button class="button" on:click=move |_| target.set(Some(chosen.clone()))>"Preview restore"</button></td>
                                </tr>}
                            }).collect_view()}</tbody>
                        </table>
                        {more.then(|| view!{<div class="pad"><button class="button" disabled=move || older_busy.get() on:click=show_older>
                            {move || if older_busy.get() { "Loading…" } else { "Show older safety snapshots" }}</button></div>})}
                        {move || older_error.get().map(|e| view!{<div class="banner danger" role="alert">{e}</div>})}
                        }.into_any()
                    }
                }
            }}
        </section>
    }
}

/// The result of the last restore. Undo previews the safety snapshot like any
/// other restore, so what it would change is shown before it runs.
#[component]
fn ReceiptBanner(
    receipt: RwSignal<Option<Receipt>>,
    target: RwSignal<Option<Target>>,
) -> impl IntoView {
    move || {
        receipt.get().map(|r| {
        let undo = Target {
            snapshot: r.safety.clone(),
            title: format!("your files from before restoring {}", r.title),
        };
        view! {
            <div class="banner success" role="status">
                <span>{format!("Restored {}. ", r.title)}"Your previous files are saved as safety snapshot "
                    <code title=r.safety.clone()>{short(&r.safety).to_owned()}</code>"."</span>
                <button class="button" on:click=move |_| {
                    target.set(Some(undo.clone()));
                    if let Ok(Some(panel)) = document().query_selector(".restore-panel") {
                        panel.scroll_into_view();
                    }
                }>
                    <Icon name="undo"/>"Undo restore…"</button>
            </div>
        }
    })
    }
}

/// Safety snapshots fetched at a time.
const SAFETY_PAGE: usize = 50;

/// Preview, confirm and run a restore of the chosen snapshot.
#[component]
fn RestorePanel(
    target: RwSignal<Option<Target>>,
    receipt: RwSignal<Option<Receipt>>,
    reload: RwSignal<u32>,
) -> impl IntoView {
    let refresh = RwSignal::new(0u32);
    let confirming = RwSignal::new(false);
    let busy = RwSignal::new(false);
    let error = RwSignal::new(None::<String>);
    let preview = LocalResource::new(move || {
        let snapshot = target.with(|t| t.as_ref().map(|t| t.snapshot.clone()));
        refresh.track();
        async move {
            let snapshot = snapshot?;
            let result =
                get::<RestorePreview>(&format!("/api/snapshots/{snapshot}/restore-preview"))
                    .await
                    .map_err(|e| e.to_string());
            Some((snapshot, result))
        }
    });
    // Only the preview of the current choice counts.
    let current = Memo::new(move |_| {
        let snapshot = target.with(|t| t.as_ref().map(|t| t.snapshot.clone()))?;
        preview.with(|p| {
            p.as_ref()
                .and_then(Option::as_ref)
                .filter(|(k, _)| *k == snapshot)
                .map(|(_, r)| r.clone())
        })
    });
    Effect::new(move |_| {
        target.track();
        confirming.set(false);
        error.set(None);
    });
    let restore = move |_| {
        let Some(t) = target.get_untracked() else {
            return;
        };
        if busy.get_untracked() {
            return;
        }
        // The state the shown preview compared against. The server refuses
        // the restore if the project has changed since.
        let Some(Ok(shown)) = current.get_untracked() else {
            return;
        };
        busy.set(true);
        confirming.set(false);
        error.set(None);
        spawn_local(async move {
            let result: Result<Restored, ApiError> = async {
                decode(
                    Request::post(&format!(
                        "/api/snapshots/{}/restore?workspace={}",
                        t.snapshot, shown.workspace
                    ))
                    .send()
                    .await?,
                )
                .await
            }
            .await;
            match result {
                Ok(done) => receipt.set(Some(Receipt {
                    title: t.title.clone(),
                    safety: done.safety_snapshot_id,
                })),
                Err(e) if e.to_string().starts_with("HTTP 409") => error.set(Some(
                    "Nothing was restored: your files changed after this preview. \
                     Check the updated preview below, then confirm again."
                        .to_owned(),
                )),
                Err(e) => error.set(Some(format!(
                    "Restore failed; the workspace was rolled back. {e}"
                ))),
            }
            busy.set(false);
            refresh.update(|n| *n += 1);
            reload.update(|n| *n += 1);
        });
    };
    view! {
        <section class="panel restore-panel" aria-label="Restore">
            <div class="panel-head"><div class="heading"><Icon name="rewind"/><h2>"Restore"</h2></div>
                {move || target.get().is_some().then(|| view!{
                    <button class="button ghost" on:click=move |_| refresh.update(|n| *n += 1)><Icon name="refresh"/>"Preview again"</button>})}
            </div>
            {move || match (target.get(), current.get()) {
                (None, _) => view!{<div class="empty"><Icon name="rewind"/><b>"Nothing chosen"</b>
                    <small>"Choose Preview restore on a checkpoint to see what restoring it would change. Previewing changes nothing."</small></div>}.into_any(),
                (Some(_), None) => view!{<p class="quiet" role="status">"Comparing with your files…"</p>}.into_any(),
                (Some(_), Some(Err(e))) => view!{<div class="banner danger" role="alert">{format!("Could not preview. {e}")}</div>}.into_any(),
                (Some(t), Some(Ok(p))) => {
                    let (added, modified, deleted) = recovery::summary(&p);
                    let total = p.changes.len();
                    let hidden = total.saturating_sub(SHOWN);
                    let protected = p.protected.clone();
                    view!{<div class="restore-body">
                        <p><b>{format!("Restoring {} ", t.title)}</b>{if total == 0 {
                            "would change nothing: your files already match it.".to_owned()
                        } else {
                            format!("would {}. {} already match.", recovery::describe(added, modified, deleted),
                                recovery::paths(p.unchanged as usize))
                        }}</p>
                        {(!protected.is_empty()).then(|| view!{<div class="banner">
                            <span><b>{format!("Protected: {}. ", recovery::paths(protected.len()))}</b>
                            "Exclusions cover these, now or when the snapshot was taken, so the restore leaves them exactly as they are: "
                            <code>{protected.iter().take(20).cloned().collect::<Vec<_>>().join(", ")}</code>
                            {(protected.len() > 20).then(|| format!(" and {} more", protected.len() - 20))}</span></div>})}
                        {(total > 0).then(|| view!{<ul class="change-list">
                            {p.changes.into_iter().take(SHOWN).map(|c| {
                                let kind = format!("{:?}", c.change);
                                let (mark, label) = match c.change {
                                    ChangeKind::Added => ("A", "added back"),
                                    ChangeKind::Modified => ("M", "changed"),
                                    ChangeKind::Deleted => ("D", "deleted"),
                                };
                                view!{<li><span class="change" data-change=kind title=label>{mark}</span><code>{c.path}</code></li>}
                            }).collect_view()}
                            {(hidden > 0).then(|| view!{<li class="quiet">{format!("and {hidden} more")}</li>})}
                        </ul>})}
                        {(total > 0).then(|| view!{
                            <div class="banner warn" role="note">"Stop other editors, agents and build tools first. Blackbox locks the project "
                                "against other Blackbox processes only, so a program writing during the restore can leave files mixed."</div>
                            <div class="restore">
                                <Show when=move || confirming.get() fallback=move || view!{
                                    <button class="rewind" disabled=move || busy.get() on:click=move |_| confirming.set(true)>
                                        <Icon name="rewind"/>{move || if busy.get() { "Restoring…" } else { "Restore workspace" }}</button>}>
                                    <p>{format!("Change {} to match {}? Your current files are saved first.", recovery::paths(total), t.title)}</p>
                                    <button class="rewind confirm" on:click=restore>"Confirm restore"</button>
                                    <button class="cancel" on:click=move |_| confirming.set(false)>"Cancel"</button>
                                </Show>
                            </div>
                        })}
                    </div>}.into_any()
                }
            }}
            {move || error.get().map(|e| view!{<div class="banner danger" role="alert">{e}</div>})}
        </section>
    }
}

/// Compare any two checkpoints without touching the workspace.
#[component]
fn Compare(rows: Memo<Vec<Checkpoint>>) -> impl IntoView {
    let from = RwSignal::new(String::new());
    let to = RwSignal::new(String::new());
    let key = Memo::new(move |_| {
        let (a, b) = (from.get(), to.get());
        (!a.is_empty() && !b.is_empty() && a != b).then_some((a, b))
    });
    let diff = LocalResource::new(move || {
        let key = key.get();
        async move {
            let (a, b) = key?;
            let result = get::<SnapshotDiff>(&format!("/api/snapshots/{b}/diff?base={a}"))
                .await
                .map_err(|e| e.to_string());
            Some(((a, b), result))
        }
    });
    let current = Memo::new(move |_| {
        let key = key.get()?;
        diff.with(|d| {
            d.as_ref()
                .and_then(Option::as_ref)
                .filter(|(k, _)| *k == key)
                .map(|(_, r)| r.clone())
        })
    });
    let options = move || {
        rows.get()
            .into_iter()
            .map(|r| {
                (
                    r.snapshot_id.clone(),
                    format!(
                        "#{} · {} · {}",
                        r.event_id,
                        date_time(r.created_at_ms),
                        short(&r.snapshot_id)
                    ),
                )
            })
            .collect::<Vec<_>>()
    };
    view! {
        <section class="panel" aria-label="Compare checkpoints">
            <div class="panel-head"><div class="heading"><Icon name="diff"/><h2>"Compare checkpoints"</h2></div></div>
            <div class="compare-pick">
                <label class="field"><span class="sr-only">"From"</span>
                    <select aria-label="From checkpoint" on:change=move |ev| from.set(event_target_value(&ev)) prop:value=move || from.get()>
                        <option value="">"From…"</option>
                        {move || options().into_iter().map(|(v, l)| view!{<option value=v>{l}</option>}).collect_view()}
                    </select></label>
                <span aria-hidden="true">"→"</span>
                <label class="field"><span class="sr-only">"To"</span>
                    <select aria-label="To checkpoint" on:change=move |ev| to.set(event_target_value(&ev)) prop:value=move || to.get()>
                        <option value="">"To…"</option>
                        {move || options().into_iter().map(|(v, l)| view!{<option value=v>{l}</option>}).collect_view()}
                    </select></label>
            </div>
            {move || match (key.get(), current.get()) {
                (None, _) if !from.get().is_empty() && from.get() == to.get() =>
                    view!{<p class="quiet">"Those checkpoints have identical files."</p>}.into_any(),
                (None, _) => view!{<p class="quiet">"Pick two checkpoints to list the files that differ. Comparing reads stored snapshots only."</p>}.into_any(),
                (Some(_), None) => view!{<p class="quiet" role="status">"Comparing…"</p>}.into_any(),
                (Some(_), Some(Err(e))) => view!{<div class="banner danger" role="alert">{format!("Could not compare. {e}")}</div>}.into_any(),
                (Some(_), Some(Ok(d))) if d.changes.is_empty() => view!{<p class="quiet">"No files differ."</p>}.into_any(),
                (Some(_), Some(Ok(d))) => view!{<ul class="change-list">
                    {d.changes.into_iter().map(|c| {
                        let kind = format!("{:?}", c.change);
                                let (mark, label) = match c.change {
                            ChangeKind::Added => ("A", "added"),
                            ChangeKind::Modified => ("M", "modified"),
                            ChangeKind::Deleted => ("D", "deleted"),
                        };
                        let stats = c.patch.as_deref().map(|p| patch::stats(&patch::lines(p)));
                        view!{<li><span class="change" data-change=kind title=label>{mark}</span><code>{c.path}</code>
                            {match stats {
                                Some((add, del)) => view!{<span class="counts"><span class="plus">{format!("+{add}")}</span>" "<span class="minus">{format!("−{del}")}</span></span>}.into_any(),
                                None => view!{<span class="counts quiet-text">"binary or metadata"</span>}.into_any(),
                            }}</li>}
                    }).collect_view()}
                </ul>}.into_any(),
            }}
        </section>
    }
}
