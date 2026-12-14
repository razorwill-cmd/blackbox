//! The branch timeline: a zoomable graph of every event by branch, or a
//! windowed list of the events that pass the filters.
//!
//! Following (no cursor) keeps the newest event in view. Selecting an event,
//! or scrolling away from the newest one, pins the view so new events never
//! pull the reader away from the history they are looking at.
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

use blackbox_core::Event;
use leptos::{ev, prelude::*};

use crate::{
    app::{Icon, event_type, summary, time},
    filter::{self, Criteria, Status},
    recorder::{Filter, Recorder},
};

const LANE: f64 = 52.0;
const LANE_COLLAPSED: f64 = 22.0;
const MIN_ZOOM: f64 = 8.0;
const MAX_ZOOM: f64 = 240.0;
const DEFAULT_ZOOM: f64 = 90.0;
/// Columns rendered beyond each edge of the visible part of the graph.
const OVERSCAN: usize = 12;
const ROW: f64 = 36.0;
const LIST_HEIGHT: f64 = 360.0;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Graph,
    List,
}

/// Relative time windows, measured back from the newest recorded event.
const WINDOWS: [(&str, &str, Option<i64>); 4] = [
    ("all", "All time", None),
    ("5m", "Last 5 minutes", Some(5 * 60_000)),
    ("15m", "Last 15 minutes", Some(15 * 60_000)),
    ("1h", "Last hour", Some(60 * 60_000)),
];

#[component]
pub fn Timeline(recorder: Recorder) -> impl IntoView {
    let prefs = expect_context::<crate::prefs::Preferences>();
    let mode = RwSignal::new(match prefs.timeline_view.get_untracked() {
        crate::prefs::TimelineView::Graph => Mode::Graph,
        crate::prefs::TimelineView::List => Mode::List,
    });
    // Without "follow latest", pin the newest event once it loads, so new
    // traffic does not move the selection.
    if !prefs.follow_latest.get_untracked() {
        Effect::new(move |pinned: Option<bool>| {
            if pinned == Some(true) || recorder.cursor.get_untracked().is_some() {
                return true;
            }
            match recorder.active.with(|e| e.as_ref().map(|e| e.id)) {
                Some(id) => {
                    recorder.cursor.set(Some(id));
                    true
                }
                None => false,
            }
        });
    }
    let zoom = RwSignal::new(DEFAULT_ZOOM);
    let fullscreen = RwSignal::new(false);
    let index = Memo::new(move |_| {
        let id = recorder.active.with(|e| e.as_ref().map(|e| e.id));
        recorder
            .visible
            .with(|events| events.iter().position(|e| Some(e.id) == id).unwrap_or(0))
    });
    let select = move |i: usize| {
        recorder.cursor.set(
            recorder
                .visible
                .with_untracked(|events| events.get(i).map(|e| e.id)),
        );
    };
    let at_end = move || index.get() + 1 >= recorder.visible.with(Vec::len);
    let keydown = move |ev: ev::KeyboardEvent| {
        // Leave keys alone in the scrubber and other controls that use them.
        let tag = event_target::<web_sys::Element>(&ev).tag_name();
        if matches!(tag.as_str(), "INPUT" | "SELECT" | "TEXTAREA") {
            return;
        }
        let last = recorder.visible.with_untracked(Vec::len).saturating_sub(1);
        let i = index.get_untracked();
        match ev.key().as_str() {
            "ArrowLeft" | "ArrowUp" => select(i.saturating_sub(1)),
            "ArrowRight" | "ArrowDown" => select((i + 1).min(last)),
            "Home" => select(0),
            "End" => recorder.cursor.set(None),
            "Escape" if fullscreen.get_untracked() => fullscreen.set(false),
            _ => return,
        }
        ev.prevent_default();
    };
    view! {
        <Filters recorder/>
        <section class="panel timeline" class:fullscreen=move || fullscreen.get() aria-label="Branch timeline"
            tabindex="0" aria-keyshortcuts="ArrowLeft ArrowRight Home End" on:keydown=keydown>
            <div class="panel-head"><div class="heading"><Icon name="branch"/><h2>"Branch timeline"</h2></div>
                <div class="timeline-actions">
                    <div class="switch" role="group" aria-label="Timeline view">
                        <button class:chosen=move || mode.get() == Mode::Graph aria-pressed=move || mode.get() == Mode::Graph
                            on:click=move |_| mode.set(Mode::Graph)><Icon name="branch"/>"Graph"</button>
                        <button class:chosen=move || mode.get() == Mode::List aria-pressed=move || mode.get() == Mode::List
                            on:click=move |_| mode.set(Mode::List)><Icon name="list"/>"List"</button>
                    </div>
                    <Show when=move || mode.get() == Mode::Graph>
                        <div class="zoom" role="group" aria-label="Zoom">
                            <button class="icon-button" aria-label="Zoom out" title="Zoom out" disabled={move || zoom.get() <= MIN_ZOOM}
                                on:click=move |_| zoom.update(|z| *z = (*z / 1.5).max(MIN_ZOOM))><Icon name="zoom-out"/></button>
                            <button class="icon-button" aria-label="Zoom in" title="Zoom in" disabled={move || zoom.get() >= MAX_ZOOM}
                                on:click=move |_| zoom.update(|z| *z = (*z * 1.5).min(MAX_ZOOM))><Icon name="zoom-in"/></button>
                            <button class="icon-button" aria-label="Fit all events" title="Fit all events"
                                on:click=move |_| zoom.set(-1.0)><Icon name="fit"/></button>
                        </div>
                    </Show>
                    <button class="follow" class:enabled=move || recorder.cursor.get().is_none()
                        aria-pressed=move || recorder.cursor.get().is_none() title="Keep the newest event selected (End)"
                        on:click=move |_| recorder.cursor.set(if recorder.cursor.get_untracked().is_none() {
                            recorder.active.with_untracked(|e| e.as_ref().map(|e| e.id))
                        } else { None })><Icon name="follow"/>"Follow latest"</button>
                    <button class="icon-button" aria-pressed=move || fullscreen.get()
                        aria-label=move || if fullscreen.get() { "Exit full screen" } else { "Full screen" }
                        title=move || if fullscreen.get() { "Exit full screen (Escape)" } else { "Full screen" }
                        on:click=move |_| fullscreen.update(|f| *f = !*f)><Icon name="expand"/></button>
                </div></div>
            {move || match mode.get() {
                Mode::Graph => view!{<Graph recorder zoom/>}.into_any(),
                Mode::List => view!{<List recorder fullscreen/>}.into_any(),
            }}
            <div class="scrub">
                <button class="step" aria-label="Previous event" disabled=move || index.get() == 0
                    on:click=move |_| select(index.get_untracked().saturating_sub(1))><Icon name="prev"/></button>
                <input type="range" aria-label="Event scrubber" min="0" step="1" max=move || recorder.visible.with(|e| e.len().saturating_sub(1))
                    disabled={move || recorder.visible.with(|e| e.len() < 2)} prop:value=move || index.get().to_string()
                    on:input=move |ev| if let Ok(i) = event_target_value(&ev).parse() { select(i) }/>
                <button class="step" aria-label="Next event" disabled=at_end
                    on:click=move |_| select(index.get_untracked() + 1)><Icon name="next"/></button>
                <button class="step" aria-label="Jump to latest" title="Jump to latest (End)" disabled=move || recorder.cursor.get().is_none()
                    on:click=move |_| recorder.cursor.set(None)><Icon name="last"/></button>
                <span class="position">{move || recorder.visible.with(|e| format!("{} / {}", if e.is_empty() { 0 } else { index.get() + 1 }, e.len()))}</span>
            </div>
        </section>
    }
}

/// Kind, search, provider, status, snapshot and time filters.
#[component]
fn Filters(recorder: Recorder) -> impl IntoView {
    let window = RwSignal::new(None::<i64>);
    // The window moves with the newest event, so a live session stays current.
    Effect::new(move |_| {
        let since = window.get().and_then(|w| {
            recorder
                .events
                .with(|map| map.values().next_back().map(|e| e.created_at_ms - w))
        });
        if recorder.criteria.with_untracked(|c| c.since_ms) != since {
            recorder.criteria.update(|c| c.since_ms = since);
        }
    });
    // Reset the window control when another session clears the criteria.
    Effect::new(move |_| {
        if recorder.criteria.with(Criteria::is_default) {
            window.set(None);
        }
    });
    let providers = Memo::new(move |_| {
        recorder.events.with(|map| {
            map.values()
                .filter_map(|e| filter::provider(e, map).map(str::to_owned))
                .collect::<BTreeSet<_>>()
        })
    });
    let set = move |f: fn(&mut Criteria, String), value: String| {
        recorder.criteria.update(|c| f(c, value))
    };
    let filtered = move || {
        recorder.filter.get() != Filter::All || !recorder.criteria.with(Criteria::is_default)
    };
    view! {
        <div class="tools" role="search" aria-label="Filter events">
            <div class="pills" role="group" aria-label="Event kind">
                {[(Filter::All, "All"), (Filter::Requests, "Requests"), (Filter::Responses, "Responses"), (Filter::Checkpoints, "Checkpoints")]
                    .into_iter().map(|(filter, label)| view!{
                    <button class:chosen=move || recorder.filter.get() == filter aria-pressed=move || recorder.filter.get() == filter
                        on:click=move |_| recorder.filter.set(filter)>{label}</button>
                }).collect_view()}
            </div>
            <label class="field search-field"><Icon name="search"/>
                <input type="search" placeholder="Search ID, endpoint, model, status" aria-label="Search events"
                    prop:value=move || recorder.criteria.with(|c| c.query.clone())
                    on:input=move |ev| set(|c, v| c.query = v, event_target_value(&ev))/></label>
            <label class="field"><span class="sr-only">"Provider"</span>
                <select aria-label="Provider" on:change=move |ev| set(|c, v| c.provider = (!v.is_empty()).then_some(v), event_target_value(&ev))
                    prop:value=move || recorder.criteria.with(|c| c.provider.clone().unwrap_or_default())>
                    <option value="">"All providers"</option>
                    <For each=move || providers.get() key=|p| p.clone() children=|p| view!{<option value=p.clone()>{p.clone()}</option>}/>
                </select></label>
            <label class="field"><span class="sr-only">"Status"</span>
                <select aria-label="Status" prop:value=move || recorder.criteria.with(|c| Status::ALL.iter().find(|s| s.0 == c.status).map_or("any", |s| s.1))
                    on:change=move |ev| {
                        let slug = event_target_value(&ev);
                        let status = Status::ALL.iter().find(|s| s.1 == slug).map_or(Status::Any, |s| s.0);
                        recorder.criteria.update(|c| c.status = status);
                    }>
                    {Status::ALL.iter().map(|(_, slug, label)| view!{<option value=*slug>{*label}</option>}).collect_view()}
                </select></label>
            <label class="field"><span class="sr-only">"Time range"</span>
                <select aria-label="Time range" title="Measured back from the newest recorded event"
                    prop:value=move || WINDOWS.iter().find(|w| w.2 == window.get()).map_or("all", |w| w.0)
                    on:change=move |ev| {
                        let slug = event_target_value(&ev);
                        window.set(WINDOWS.iter().find(|w| w.0 == slug).and_then(|w| w.2));
                    }>
                    {WINDOWS.iter().map(|(slug, label, _)| view!{<option value=*slug>{*label}</option>}).collect_view()}
                </select></label>
            <label class="check" title="Only events that carry a workspace snapshot you can rewind to">
                <input type="checkbox" prop:checked=move || recorder.criteria.with(|c| c.snapshots_only)
                    on:change=move |ev| { let on = event_target_checked(&ev); recorder.criteria.update(|c| c.snapshots_only = on); }/>
                "With snapshot"</label>
            <Show when=filtered>
                <button class="button ghost" on:click=move |_| {
                    recorder.filter.set(Filter::All);
                    recorder.criteria.set(Criteria::default());
                    window.set(None);
                }>"Clear filters"</button>
            </Show>
        </div>
    }
}

/// Lane offsets and heights, top to bottom, by branch ID.
fn lanes(branches: &[i64], collapsed: &BTreeSet<i64>) -> (BTreeMap<i64, (f64, f64)>, f64) {
    let mut y = 0.0;
    let mut out = BTreeMap::new();
    for id in branches {
        let h = if collapsed.contains(id) {
            LANE_COLLAPSED
        } else {
            LANE
        };
        out.insert(*id, (y, h));
        y += h;
    }
    (out, y.max(LANE))
}

#[component]
fn Graph(recorder: Recorder, zoom: RwSignal<f64>) -> impl IntoView {
    let viewport = NodeRef::<leptos::html::Div>::new();
    let collapsed = RwSignal::new(BTreeSet::<i64>::new());
    // Scroll offset and visible width of the plot, for windowing.
    let scroll = RwSignal::new((0.0f64, 1200.0f64));
    let programmatic = StoredValue::new(false);
    let all = Memo::new(move |_| {
        recorder
            .events
            .with(|map| map.values().cloned().collect::<Vec<Arc<Event>>>())
    });
    let shown = Memo::new(move |_| {
        recorder
            .visible
            .with(|rows| rows.iter().map(|e| e.id).collect::<BTreeSet<_>>())
    });
    let columns = Memo::new(move |_| all.with(|e| e.len().max(1)));
    // Fit: a negative zoom asks for every column to fit the visible width.
    Effect::new(move |_| {
        if zoom.get() < 0.0 {
            let width = viewport
                .get_untracked()
                .map_or(scroll.get_untracked().1, |el| f64::from(el.client_width()));
            zoom.set((width / columns.get_untracked() as f64).clamp(MIN_ZOOM, MAX_ZOOM));
        }
    });
    let step = Memo::new(move |_| zoom.get().max(MIN_ZOOM));
    let width = Memo::new(move |_| (columns.get() as f64 * step.get()).max(320.0));
    let x = move |col: usize| (col as f64 + 0.5) * width.get() / columns.get() as f64;
    let range = Memo::new(move |_| {
        let (left, visible) = scroll.get();
        let per = width.get() / columns.get() as f64;
        let first = (left / per) as usize;
        let count = (visible / per).ceil() as usize;
        // Snap to blocks so small scrolls do not re-render the nodes.
        let lo = first.saturating_sub(OVERSCAN) / OVERSCAN * OVERSCAN;
        let hi = (first + count + 2 * OVERSCAN) / OVERSCAN * OVERSCAN;
        (lo, hi.min(columns.get()))
    });
    let measure = move || {
        if let Some(el) = viewport.get_untracked() {
            scroll.set((f64::from(el.scroll_left()), f64::from(el.client_width())));
        }
    };
    let resize = window_event_listener(ev::resize, move |_| measure());
    on_cleanup(move || resize.remove());
    // Keep the selected event in view; following keeps the newest in view.
    Effect::new(move |_| {
        let id = recorder.active.with(|e| e.as_ref().map(|e| e.id));
        let Some(col) = id.and_then(|id| all.with(|e| e.iter().position(|e| e.id == id))) else {
            return;
        };
        let target = x(col);
        request_animation_frame(move || {
            let Some(el) = viewport.get_untracked() else {
                return;
            };
            let left = f64::from(el.scroll_left());
            let visible = f64::from(el.client_width());
            if target < left + 20.0 || target > left + visible - 20.0 {
                let next = (target - visible / 2.0).max(0.0) as i32;
                if next != el.scroll_left() {
                    programmatic.set_value(true);
                    el.set_scroll_left(next);
                }
            }
            scroll.set((f64::from(el.scroll_left()), visible));
        });
    });
    let on_scroll = move |_| {
        let Some(el) = viewport.get_untracked() else {
            return;
        };
        if programmatic.get_value() {
            programmatic.set_value(false);
        } else if recorder.cursor.get_untracked().is_none()
            && f64::from(el.scroll_left() + el.client_width()) < f64::from(el.scroll_width()) - 40.0
        {
            // The reader scrolled back while following: stop following.
            recorder
                .cursor
                .set(recorder.active.with_untracked(|e| e.as_ref().map(|e| e.id)));
        }
        measure();
    };
    let branch_ids = Memo::new(move |_| {
        recorder
            .branches
            .with(|b| b.keys().copied().collect::<Vec<_>>())
    });
    let layout = Memo::new(move |_| collapsed.with(|c| branch_ids.with(|ids| lanes(ids, c))));
    view! {<div class="graph">
        <div class="lane-labels"><span class="axis-label">"BRANCH"</span>
            <For each=move || recorder.branches.with(|bs| bs.values().cloned().collect::<Vec<_>>()) key=|b| b.id children=move |b| {
                let id = b.id;
                let folded = move || collapsed.with(|c| c.contains(&id));
                view!{<div class="lane" class:collapsed=folded>
                    <button class="lane-fold" aria-expanded=move || (!folded()).to_string()
                        aria-label=format!("Collapse branch {}", b.name) title=move || if folded() { "Expand lane" } else { "Collapse lane" }
                        on:click=move |_| collapsed.update(|c| if !c.remove(&id) { c.insert(id); })><Icon name="chevron"/></button>
                    <button class="lane-name" class:focused=move || recorder.branch.get() == Some(id)
                        aria-pressed=move || recorder.branch.get() == Some(id) title=format!("Show only branch {}", b.name)
                        on:click=move |_| { recorder.branch.update(|v| *v = if *v == Some(id) { None } else { Some(id) }); recorder.cursor.set(None); }>
                        <Icon name="branch"/><span>{b.name.clone()}</span></button>
                </div>}
            }/>
        </div>
        <div class="plot-scroll" node_ref=viewport on:scroll=on_scroll>
            <div class="plot" style:width=move || format!("{}px", width.get())>
                <div class="ruler">{move || {
                    let (lo, hi) = range.get();
                    let every = (70.0 / step.get()).ceil().max(1.0) as usize;
                    all.with(|events| (lo..hi).filter(|i| i % every == 0).filter_map(|i| events.get(i).map(|e| (i, e.created_at_ms))).collect::<Vec<_>>())
                        .into_iter().map(|(i, at)| view!{<time class="tick" style:left=format!("{}px", x(i))>{time(at)}</time>}).collect_view()
                }}</div>
                <div class="tracks" style:height=move || format!("{}px", layout.with(|l| l.1))>
                    {move || {
                        let w = width.get();
                        let (lanes, height) = layout.get();
                        let positions: BTreeMap<i64, (usize, i64)> = all.with(|e| e.iter().enumerate().map(|(i, e)| (e.id, (i, e.branch_id))).collect());
                        let paths = recorder.branches.with(|bs| bs.values().filter_map(|b| {
                            let (top, h) = *lanes.get(&b.id)?;
                            let end = top + h / 2.0;
                            let start = b.fork_event_id.and_then(|id| positions.get(&id))
                                .and_then(|(i, from)| lanes.get(from).map(|(t, h)| (x(*i), t + h / 2.0)));
                            let path = match start {
                                Some((sx, origin)) => format!("M {sx} {origin} C {} {origin}, {} {end}, {} {end} H {w}", sx + 20., sx + 12., sx + 38.),
                                None => format!("M 0 {end} H {w}"),
                            };
                            Some(view!{<path class="branch-line" class:forked=start.is_some() d=path fill="none" vector-effect="non-scaling-stroke"/>})
                        }).collect_view());
                        view!{<svg viewBox=format!("0 0 {w} {height}") preserveAspectRatio="none" aria-hidden="true">
                            <defs><pattern id="grid" width="30" height="52" patternUnits="userSpaceOnUse"><path class="grid-line" d="M0 0V52" stroke-width="1" vector-effect="non-scaling-stroke"/></pattern></defs>
                            <rect width="100%" height="100%" fill="url(#grid)"/>{paths}
                        </svg>}
                    }}
                    {move || {
                        let (lo, hi) = range.get();
                        let lanes = layout.with(|l| l.0.clone());
                        let folded = collapsed.get();
                        let dense = step.get() < 28.0;
                        let shown = shown.get();
                        all.with(|events| events.iter().enumerate().skip(lo).take(hi.saturating_sub(lo)).filter(|(_, e)| shown.contains(&e.id)).filter_map(|(i, e)| {
                            let (top, h) = *lanes.get(&e.branch_id)?;
                            let id = e.id;
                            let kind = event_type(e);
                            let label = format!("{kind} #{id} · {} {}", time(e.created_at_ms), crate::format::zone());
                            Some(view!{<button class="point" class:mini=dense || folded.contains(&e.branch_id) data-event=id data-kind=kind
                                class:active=move || recorder.active.with(|e| e.as_ref().is_some_and(|e| e.id == id))
                                aria-label=label.clone() title=label style:left=format!("{}px", x(i)) style:top=format!("{}px", top + h / 2.0)
                                on:click=move |_| recorder.cursor.set(Some(id))><i></i><span>{format!("#{id}")}</span></button>})
                        }).collect::<Vec<_>>())
                    }}
                </div>
            </div>
        </div>
    </div>
    <div class="legend"><span><i class="req"></i>"Request"</span><span><i class="res"></i>"Response"</span><span><i class="snap"></i>"Checkpoint"</span><span><i class="agent"></i>"Agent activity"</span>
        <small>{move || if recorder.visible.with(Vec::is_empty) { if recorder.loading.get() { "Loading…".to_owned() } else { "No matching events".to_owned() } } else { format!("{} · ← → to step", crate::format::zone()) }}</small>
    </div>}
}

/// The filtered events as rows. Only the rows in view are in the document.
#[component]
fn List(recorder: Recorder, fullscreen: RwSignal<bool>) -> impl IntoView {
    let viewport = NodeRef::<leptos::html::Div>::new();
    let scroll = RwSignal::new((0.0f64, LIST_HEIGHT));
    let measure = move || {
        if let Some(el) = viewport.get_untracked() {
            scroll.set((f64::from(el.scroll_top()), f64::from(el.client_height())));
        }
    };
    Effect::new(move |_| {
        fullscreen.track();
        request_animation_frame(measure);
    });
    let total = Memo::new(move |_| recorder.visible.with(Vec::len));
    let range = Memo::new(move |_| {
        let (top, height) = scroll.get();
        let first = (top / ROW) as usize;
        let lo = first.saturating_sub(OVERSCAN) / OVERSCAN * OVERSCAN;
        let hi = (first + (height / ROW).ceil() as usize + 2 * OVERSCAN) / OVERSCAN * OVERSCAN;
        (lo, hi.min(total.get()))
    });
    Effect::new(move |_| {
        let id = recorder.active.with(|e| e.as_ref().map(|e| e.id));
        let Some(row) = id.and_then(|id| {
            recorder
                .visible
                .with(|rows| rows.iter().position(|e| e.id == id))
        }) else {
            return;
        };
        request_animation_frame(move || {
            let Some(el) = viewport.get_untracked() else {
                return;
            };
            let top = row as f64 * ROW;
            let view_top = f64::from(el.scroll_top());
            let height = f64::from(el.client_height());
            if top < view_top || top + ROW > view_top + height {
                el.set_scroll_top((top - height / 2.0 + ROW / 2.0).max(0.0) as i32);
            }
            measure();
        });
    });
    let branch_name = move |id: i64| {
        recorder.branches.with(|b| {
            b.get(&id)
                .map_or_else(|| format!("branch {id}"), |b| b.name.clone())
        })
    };
    view! {
        <div class="event-list" node_ref=viewport on:scroll=move |_| measure()>
            {move || (total.get() == 0).then(|| view!{<div class="empty"><Icon name="list"/>
                <b>{move || if recorder.loading.get() { "Loading…" } else { "No matching events" }}</b></div>})}
            <ol class="event-rows" style:height=move || format!("{}px", total.get() as f64 * ROW) aria-label="Events">
                {move || {
                    let (lo, hi) = range.get();
                    let size = total.get();
                    recorder.visible.with(|rows| rows[lo.min(rows.len())..hi.min(rows.len())].iter().enumerate().map(|(n, e)| {
                        let i = lo + n;
                        let id = e.id;
                        let kind = event_type(e);
                        view!{<li style:top=format!("{}px", i as f64 * ROW) aria-setsize=size aria-posinset=i + 1>
                            <button class="event-row" class:active=move || recorder.active.with(|e| e.as_ref().is_some_and(|e| e.id == id))
                                aria-current=move || recorder.active.with(|e| e.as_ref().is_some_and(|e| e.id == id)).then_some("true")
                                on:click=move |_| recorder.cursor.set(Some(id))>
                                <span class="kind" data-kind=kind>{kind}</span>
                                <code class="activity-id">{format!("#{id}")}</code>
                                <span class="activity-summary">{summary(e)}</span>
                                {filter::incomplete(e).then(|| view!{<span class="tag warn" title="Body ended early or was stored as a size placeholder">"incomplete"</span>})}
                                <span class="event-branch">{branch_name(e.branch_id)}</span>
                                <time>{time(e.created_at_ms)}</time>
                            </button>
                        </li>}
                    }).collect::<Vec<_>>())
                }}
            </ol>
        </div>
        <div class="legend"><small>{move || format!("{} events · {} · ↑ ↓ to step", total.get(), crate::format::zone())}</small></div>
    }
}
