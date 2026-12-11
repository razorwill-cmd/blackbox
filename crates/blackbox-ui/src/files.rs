//! Changed files between two workspace snapshots: a directory tree with
//! search, an extension filter and unified or side-by-side patches.
use std::{collections::BTreeSet, sync::Arc};

use blackbox_core::{ChangeKind, EventKind, FileDiff, SnapshotDiff, SnapshotEntry};
use leptos::prelude::*;

use crate::{
    app::{CopyButton, Icon, time},
    patch::{self, Kind, Line},
    recorder::{Recorder, get},
};

/// Patch lines rendered before "Show all".
const LINES: usize = 1500;

#[derive(Clone, PartialEq, Eq)]
enum Base {
    /// The checkpoint before the selected one on its branch or its ancestors.
    Previous,
    /// Every file, as if added to an empty workspace.
    Empty,
    Snapshot(String),
}

#[component]
pub fn Files(recorder: Recorder) -> impl IntoView {
    let choice = RwSignal::new(Base::Previous);
    let split = RwSignal::new(false);
    let query = RwSignal::new(String::new());
    let extension = RwSignal::new(String::new());
    let opened = RwSignal::new(BTreeSet::<String>::new());
    let closed_dirs = RwSignal::new(BTreeSet::<String>::new());
    let target = Memo::new(move |_| {
        let event = recorder.active.get()?;
        recorder.events.with(|events| {
            recorder
                .branches
                .with(|branches| crate::comparison::manifests(&event, events, branches))
        })
    });
    // A new selection starts from its own previous checkpoint.
    Effect::new(move |_| {
        target.with(|t| t.as_ref().map(|t| t.0.clone()));
        choice.set(Base::Previous);
    });
    let key = Memo::new(move |_| {
        let (snapshot, previous) = target.get()?;
        let base = match choice.get() {
            Base::Previous => previous,
            Base::Empty => None,
            Base::Snapshot(id) => Some(id),
        };
        Some((snapshot, base))
    });
    let retry = RwSignal::new(0u32);
    let data = LocalResource::new(move || {
        let key = key.get();
        retry.track();
        async move {
            let key = key?;
            let path = format!(
                "/api/snapshots/{}/diff?base={}",
                key.0,
                key.1.as_deref().unwrap_or("")
            );
            let result = get::<SnapshotDiff>(&path)
                .await
                .map(Arc::new)
                .map_err(|e| e.to_string());
            Some((key, result))
        }
    });
    // Only a response for the current comparison is shown, so a slow earlier
    // request can never replace a newer selection.
    let current = Memo::new(move |_| {
        let key = key.get()?;
        data.with(|loaded| {
            loaded
                .as_ref()
                .and_then(Option::as_ref)
                .filter(|(k, _)| *k == key)
                .map(|(_, r)| r.clone())
        })
    });
    let diff = Memo::new(move |_| current.get().and_then(Result::ok));
    // Open the first file of each new comparison.
    Effect::new(move |_| {
        let first = diff.with(|d| {
            d.as_ref()
                .and_then(|d| d.changes.first().map(|c| c.path.clone()))
        });
        opened.set(first.into_iter().collect());
    });
    let extensions = Memo::new(move |_| {
        diff.with(|d| {
            d.as_ref()
                .map(|d| {
                    d.changes
                        .iter()
                        .filter_map(|c| patch::extension(&c.path))
                        .collect::<BTreeSet<_>>()
                })
                .unwrap_or_default()
        })
    });
    let filtered = Memo::new(move |_| {
        let q = query.with(|q| q.trim().to_lowercase());
        let ext = extension.get();
        diff.with(|d| {
            d.as_ref()
                .map(|d| {
                    d.changes
                        .iter()
                        .filter(|c| q.is_empty() || c.path.to_lowercase().contains(&q))
                        .filter(|c| {
                            ext.is_empty()
                                || patch::extension(&c.path).as_deref() == Some(ext.as_str())
                        })
                        .cloned()
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default()
        })
    });
    let checkpoints = Memo::new(move |_| {
        let own = target.with(|t| t.as_ref().map(|t| t.0.clone()));
        let mut seen = BTreeSet::new();
        recorder.events.with(|events| {
            events
                .values()
                .rev()
                .filter(|e| matches!(e.kind, EventKind::Snapshot))
                .filter_map(|e| e.snapshot_id.clone().map(|id| (e.id, e.created_at_ms, id)))
                .filter(|(_, _, id)| Some(id) != own.as_ref() && seen.insert(id.clone()))
                .take(50)
                .collect::<Vec<_>>()
        })
    });
    let patch_text = move || {
        filtered.with(|files| {
            files
                .iter()
                .filter_map(|f| {
                    f.patch
                        .as_ref()
                        .map(|p| format!("--- a/{0}\n+++ b/{0}\n{p}", f.path))
                })
                .collect::<Vec<_>>()
                .join("\n")
        })
    };
    view! {
        <section class="panel diff" aria-label="File changes">
            <div class="panel-head"><div class="heading"><Icon name="diff"/><h2>"File changes"</h2></div>
                <div class="switch" role="group" aria-label="Diff layout">
                    <button class:chosen=move || !split.get() aria-pressed=move || !split.get() on:click=move |_| split.set(false)>"Unified"</button>
                    <button class:chosen=move || split.get() aria-pressed=move || split.get() on:click=move |_| split.set(true)>"Side by side"</button>
                </div></div>
            {move || target.with(Option::is_none).then(|| view!{<div class="empty"><Icon name="diff"/><b>"No snapshot selected"</b>
                <small>"File changes appear for checkpoints and for requests that carry one."</small></div>})}
            <Show when=move || target.with(Option::is_some)>
                <div class="diff-tools">
                    <label class="field compare"><span class="sr-only">"Compare with"</span>
                        <select aria-label="Compare with" on:change=move |ev| {
                            let v = event_target_value(&ev);
                            choice.set(match v.as_str() { "previous" => Base::Previous, "empty" => Base::Empty, _ => Base::Snapshot(v) });
                        } prop:value=move || match choice.get() { Base::Previous => "previous".into(), Base::Empty => "empty".into(), Base::Snapshot(id) => id }>
                            <option value="previous">"Compare with previous checkpoint"</option>
                            <option value="empty">"Compare with empty workspace"</option>
                            <For each=move || checkpoints.get() key=|c| c.2.clone() children=|(id, at, snapshot)| view!{
                                <option value=snapshot.clone()>{format!("Compare with #{id} · {} · {}", time(at), snapshot.chars().take(8).collect::<String>())}</option>}/>
                        </select></label>
                    <label class="field search-field"><Icon name="search"/>
                        <input type="search" placeholder="Filter paths" aria-label="Filter changed files"
                            prop:value=move || query.get() on:input=move |ev| query.set(event_target_value(&ev))/></label>
                    <label class="field"><span class="sr-only">"File type"</span>
                        <select aria-label="File type" prop:value=move || extension.get() on:change=move |ev| extension.set(event_target_value(&ev))>
                            <option value="">"All types"</option>
                            <For each=move || extensions.get() key=|e| e.clone() children=|e| view!{<option value=e.clone()>{format!(".{e}")}</option>}/>
                        </select></label>
                    <button class="button ghost" on:click=move |_| { closed_dirs.set(BTreeSet::new()); opened.set(filtered.with(|f| f.iter().map(|c| c.path.clone()).collect())); }>"Expand all"</button>
                    <button class="button ghost" on:click=move |_| opened.set(BTreeSet::new())>"Collapse all"</button>
                    <CopyButton label="Copy patch" text=Callback::new(move |()| patch_text())/>
                </div>
                {move || match current.get() {
                    None => view!{<p class="quiet" role="status">"Loading file changes…"</p>}.into_any(),
                    Some(Err(e)) => view!{<div class="problem" role="alert">{format!("Could not load the file changes. {e}")}
                        <button on:click=move |_| retry.update(|n| *n += 1)>"Retry"</button></div>}.into_any(),
                    Some(Ok(d)) => { let all = d.changes.len(); view!{
                        <div class="panel-label">
                            <span>{move || {
                                let shown = filtered.with(Vec::len);
                                if shown == all { format!("{all} changed {}", if all == 1 { "file" } else { "files" }) } else { format!("{shown} of {all} changed files") }
                            }}</span>
                            <code>{format!("{} → {}", d.base_id.as_deref().map(|b| b.chars().take(12).collect::<String>()).unwrap_or_else(|| "empty".into()),
                                d.snapshot_id.chars().take(12).collect::<String>())}</code>
                        </div>
                        <Tree files=filtered opened closed_dirs split/>
                    }.into_any() }
                }}
            </Show>
        </section>
    }
}

#[component]
fn Tree(
    files: Memo<Vec<FileDiff>>,
    opened: RwSignal<BTreeSet<String>>,
    closed_dirs: RwSignal<BTreeSet<String>>,
    split: RwSignal<bool>,
) -> impl IntoView {
    view! {
        <div class="file-tree" role="tree" aria-label="Changed files">
            {move || {
                let files = files.get();
                if files.is_empty() {
                    return view!{<p class="quiet">"No changed file matches."</p>}.into_any();
                }
                let groups = patch::by_directory(files.iter().map(|f| f.path.as_str()));
                groups.into_iter().map(|(dir, names)| {
                    let folded = { let dir = dir.clone(); move || closed_dirs.with(|c| c.contains(&dir)) };
                    let toggle_dir = dir.clone();
                    let entries = names.into_iter().filter_map(|name| {
                        let path = if dir.is_empty() { name.clone() } else { format!("{dir}/{name}") };
                        files.iter().find(|f| f.path == path).cloned().map(|f| view!{<File file=f opened split/>})
                    }).collect_view();
                    let folded2 = folded.clone();
                    view!{<div class="dir" role="treeitem" aria-expanded=move || (!folded()).to_string()>
                        {(!dir.is_empty()).then(|| view!{<button class="dir-head" on:click=move |_| closed_dirs.update(|c| if !c.remove(&toggle_dir) { c.insert(toggle_dir.clone()); })>
                            <Icon name="chevron"/><Icon name="file"/><span>{format!("{dir}/")}</span></button>})}
                        <div class="dir-files" role="group" class:hidden=folded2>{entries}</div>
                    </div>}
                }).collect_view().into_any()
            }}
        </div>
    }
}

#[component]
fn File(
    file: FileDiff,
    opened: RwSignal<BTreeSet<String>>,
    split: RwSignal<bool>,
) -> impl IntoView {
    let path = file.path.clone();
    let name = path.rsplit('/').next().unwrap_or(&path).to_owned();
    let is_open = {
        let path = path.clone();
        Memo::new(move |_| opened.with(|o| o.contains(&path)))
    };
    let label = match file.change {
        ChangeKind::Added => "Added",
        ChangeKind::Deleted => "Deleted",
        ChangeKind::Modified => "Modified",
    };
    let lines = Arc::new(file.patch.as_deref().map(patch::lines).unwrap_or_default());
    let (added, removed) = patch::stats(&lines);
    let all = RwSignal::new(false);
    let toggle = {
        let path = path.clone();
        move |_| {
            opened.update(|o| {
                if !o.remove(&path) {
                    o.insert(path.clone());
                }
            })
        }
    };
    let copy = file.patch.clone().map(|p| {
        let path = path.clone();
        move |()| format!("--- a/{path}\n+++ b/{path}\n{p}")
    });
    let summary = format!("{} → {}", describe(&file.before), describe(&file.after));
    view! {
        <div class="file" role="treeitem" aria-expanded=move || is_open.get().to_string()>
            <div class="file-head">
                <button class="file-toggle" on:click=toggle title=path.clone()>
                    <Icon name="chevron"/><span class="change" data-change=label>{label}</span>
                    <span class="file-name">{name}</span>
                    {file.patch.is_some().then(|| view!{<span class="counts"><b class="plus">{format!("+{added}")}</b><b class="minus">{format!("−{removed}")}</b></span>})}
                </button>
                {copy.map(|c| view!{<CopyButton label="Copy" text=Callback::new(c)/>})}
            </div>
            <Show when=move || is_open.get()>
                {
                    let lines = lines.clone();
                    let summary = summary.clone();
                    move || {
                        if lines.is_empty() {
                            return view!{<p class="quiet">{format!("No inline patch (binary, large or metadata-only change): {summary}")}</p>}.into_any();
                        }
                        let limit = if all.get() { usize::MAX } else { LINES };
                        let more = lines.len() > limit;
                        let body = if split.get() { side_by_side(&lines, limit).into_any() } else { unified(&lines, limit).into_any() };
                        view!{{body}{more.then(|| view!{<button class="button ghost more" on:click=move |_| all.set(true)>
                            {format!("Show all {} lines", lines.len())}</button>})}}.into_any()
                    }
                }
            </Show>
        </div>
    }
}

fn class(kind: Kind) -> &'static str {
    match kind {
        Kind::Added => "plus",
        Kind::Removed => "minus",
        Kind::Hunk => "hunk",
        Kind::Note => "note",
        Kind::Context => "",
    }
}

fn number(n: Option<u32>) -> String {
    n.map(|n| n.to_string()).unwrap_or_default()
}

fn unified(lines: &[Line], limit: usize) -> impl IntoView + use<> {
    let rows = lines.iter().take(limit).map(|l| {
        let sign = match l.kind { Kind::Added => "+", Kind::Removed => "-", _ => " " };
        view!{<div class=format!("row {}", class(l.kind))>
            <span class="ln">{number(l.old)}</span><span class="ln">{number(l.new)}</span>
            <code>{if matches!(l.kind, Kind::Hunk | Kind::Note) { l.text.clone() } else { format!("{sign}{}", l.text) }}</code>
        </div>}
    }).collect_view();
    view! {<div class="patch unified" role="table" aria-label="Unified diff">{rows}</div>}
}

fn side_by_side(lines: &[Line], limit: usize) -> impl IntoView + use<> {
    let pairs = patch::pairs(&lines[..limit.min(lines.len())]);
    let cell = |line: Option<Line>, new: bool| {
        match line {
        Some(l) if matches!(l.kind, Kind::Hunk | Kind::Note) => view!{<span class="ln"></span><code class=class(l.kind)>{l.text}</code>}.into_any(),
        Some(l) => view!{<span class="ln">{number(if new { l.new } else { l.old })}</span><code class=class(l.kind)>{l.text}</code>}.into_any(),
        None => view!{<span class="ln"></span><code class="blank"></code>}.into_any(),
    }
    };
    let rows = pairs
        .into_iter()
        .map(|p| view! {<div class="row">{cell(p.left, false)}{cell(p.right, true)}</div>})
        .collect_view();
    view! {<div class="patch split-view" role="table" aria-label="Side-by-side diff">{rows}</div>}
}

fn describe(entry: &Option<SnapshotEntry>) -> String {
    match entry {
        Some(SnapshotEntry::Directory) => "directory".into(),
        Some(SnapshotEntry::Symlink { target }) => format!("link → {target}"),
        Some(SnapshotEntry::File { hash, size, mode }) => {
            let mode = mode.map(|m| format!(" · {m:o}")).unwrap_or_default();
            format!(
                "{size} bytes · {}{mode}",
                hash.chars().take(10).collect::<String>()
            )
        }
        None => "absent".into(),
    }
}
