use crate::{
    app::{Capture, Icon, event_type, time},
    recorder::{Filter, Recorder},
};
use leptos::prelude::*;
use std::collections::BTreeMap;

#[component]
pub fn Timeline(recorder: Recorder) -> impl IntoView {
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
    view! {
        <div class="tools"><div class="pills" role="group" aria-label="Filter events">
            {[(Filter::All,"All events"),(Filter::Requests,"Requests"),(Filter::Responses,"Responses"),(Filter::Checkpoints,"Checkpoints")].into_iter().map(|(filter,label)|view!{
                <button class:chosen=move || recorder.filter.get()==filter aria-pressed=move || recorder.filter.get()==filter
                    on:click=move |_|{recorder.filter.set(filter); recorder.cursor.set(None);}>{label}</button>
            }).collect_view()}
        </div><Capture recorder/></div>
        <section class="panel timeline" aria-label="Branch timeline">
            <div class="panel-head"><div class="heading"><Icon name="branch"/><h2>"Branch timeline"</h2></div>
                <button class="follow" class:enabled=move || recorder.cursor.get().is_none()
                    aria-pressed=move || recorder.cursor.get().is_none() on:click=move |_|{
                        recorder.cursor.set(if recorder.cursor.get_untracked().is_none(){recorder.active.with_untracked(|e|e.as_ref().map(|e|e.id))}else{None});
                    }><Icon name="follow"/>"Follow latest"</button></div>
            <Chart recorder/>
            <div class="scrub">
                <button class="step" aria-label="Previous event" disabled=move || index.get()==0 on:click=move |_|select(index.get_untracked().saturating_sub(1))><Icon name="prev"/></button>
                <input type="range" aria-label="Event scrubber" min="0" step="1" max=move ||recorder.visible.with(|e|e.len().saturating_sub(1))
                    disabled=move ||recorder.visible.with(|e|e.len()<2) prop:value=move ||index.get().to_string()
                    on:input=move |ev|if let Ok(i)=event_target_value(&ev).parse(){select(i)}/>
                <button class="step" aria-label="Next event" disabled=at_end
                    on:click=move |_|select(index.get_untracked()+1)><Icon name="next"/></button>
                <span class="position">{move ||recorder.visible.with(|e|format!("{} / {}",if e.is_empty(){0}else{index.get()+1},e.len()))}</span>
            </div>
        </section>
    }
}

#[component]
fn Chart(recorder: Recorder) -> impl IntoView {
    let viewport = NodeRef::<leptos::html::Div>::new();
    Effect::new(move |_| {
        let Some(id) = recorder.active.with(|e| e.as_ref().map(|e| e.id)) else {
            return;
        };
        // Scroll only the plot, keeping the inspector and page position stable.
        request_animation_frame(move || {
            let Some(el) = viewport.get_untracked() else {
                return;
            };
            let Ok(Some(node)) = el.query_selector(&format!("[data-event='{id}']")) else {
                return;
            };
            let rect = node.get_bounding_client_rect();
            let bounds = el.get_bounding_client_rect();
            if rect.right() > bounds.right() - 5. || rect.left() < bounds.left() + 5. {
                el.set_scroll_left(
                    el.scroll_left() + (rect.x() - bounds.x() - bounds.width() / 2.) as i32,
                );
            }
        });
    });
    view! {<div class="graph">
        <div class="lane-labels"><span class="axis-label">"BRANCH"</span>
            <For each=move||recorder.branches.with(|bs|bs.values().cloned().collect::<Vec<_>>()) key=|b|b.id children=move|b|{
                let id=b.id;
                view!{<button class="lane-name" class:focused=move||recorder.branch.get()==Some(id)
                    aria-pressed=move||recorder.branch.get()==Some(id) title=format!("Filter branch {}",b.name)
                    on:click=move |_|{recorder.branch.update(|v|*v=if *v==Some(id){None}else{Some(id)});recorder.cursor.set(None);}>
                    <Icon name="branch"/><span>{b.name.clone()}</span></button>}
            }/>
        </div>
        <div class="plot-scroll" node_ref=viewport>
            {move || {
                let branches=recorder.branches.get();
                let events=recorder.events.with(|map|map.values().cloned().collect::<Vec<_>>());
                let n=events.len().max(1);
                let width=(n*90).max(320);
                let height=branches.len().max(1)*52;
                let y=|row:usize|row*52+26;
                let x=|col:usize| (col as f64+0.5)*width as f64/n as f64;
                let positions:BTreeMap<_,_>=events.iter().enumerate().map(|(i,e)|(e.id,(i,e.branch_id))).collect();
                let lanes:BTreeMap<_,_>=branches.keys().enumerate().map(|(i,id)|(*id,i)).collect();
                let tracks=branches.values().enumerate().map(|(row,b)|{
                    let start=b.fork_event_id.and_then(|id|positions.get(&id)).and_then(|(i,id)|lanes.get(id).map(|r|(x(*i),y(*r))));
                    let end=y(row);
                    let path=match start {
                        Some((start, origin))=>format!("M {start} {origin} C {} {origin}, {} {end}, {} {end} H {width}",start+20.,start+12.,start+38.),
                        None=>format!("M 0 {end} H {width}"),
                    };
                    view!{<path class="branch-line" class:forked=start.is_some() d=path fill="none" vector-effect="non-scaling-stroke"/>}
                }).collect_view();
                let ticks=events.iter().enumerate().map(|(i,e)|view!{
                    <time class="tick" style:left=format!("{}%",100.*x(i)/width as f64)>{time(e.created_at_ms)}</time>
                }).collect_view();
                let nodes=events.iter().enumerate().filter_map(|(i,e)|{
                    let row=lanes.get(&e.branch_id)?;
                    let id=e.id; let branch=e.branch_id; let kind=event_type(e);
                    let label=format!("{kind} #{id} · {} UTC",time(e.created_at_ms));
                    let filter=recorder.filter.get();
                    if !filter.matches(e) || recorder.branch.get().is_some_and(|b|b!=branch){return None}
                    Some(view!{<button class="point" data-event=id data-kind=kind class:active=move || recorder.active.with(|e|e.as_ref().is_some_and(|e|e.id==id))
                        aria-label=label.clone() title=label style:left=format!("{}%",100.*x(i)/width as f64) style:top=format!("{}px",y(*row))
                        on:click=move |_|recorder.cursor.set(Some(id))><i></i><span>{format!("#{id}")}</span></button>})
                }).collect_view();
                view!{<div class="plot" style:min-width=format!("{width}px")>
                    <div class="ruler">{ticks}</div>
                    <div class="tracks" style:height=format!("{height}px")>
                        <svg viewBox=format!("0 0 {width} {height}") preserveAspectRatio="none" aria-hidden="true">
                            <defs><pattern id="grid" width="30" height="52" patternUnits="userSpaceOnUse"><path d="M0 0V52" stroke="#212125" stroke-width="1" vector-effect="non-scaling-stroke"/></pattern></defs>
                            <rect width="100%" height="100%" fill="url(#grid)"/>{tracks}
                        </svg>{nodes}
                    </div>
                </div>}
            }}
        </div>
    </div>
    <div class="legend"><span><i class="req"></i>"Request"</span><span><i class="res"></i>"Response"</span><span><i class="snap"></i>"Checkpoint"</span>
        <small>{move ||if recorder.visible.with(Vec::is_empty) {if recorder.loading.get() {"Loading…"}else{"No matching events"}} else {"UTC"}}</small>
    </div>}
}
