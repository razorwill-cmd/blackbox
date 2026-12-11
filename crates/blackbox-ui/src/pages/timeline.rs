use leptos::prelude::*;

use super::PageHeader;
use crate::{inspector::Inspector, recorder::Recorder, timeline::Timeline};

#[component]
pub fn TimelinePage(recorder: Recorder) -> impl IntoView {
    let subtitle = Signal::derive(move || {
        let n = recorder.visible.with(Vec::len);
        format!(
            "{n} {} shown · newest on the right",
            if n == 1 { "event" } else { "events" }
        )
    });
    view! {
        <PageHeader title="Timeline" subtitle/>
        <crate::app::OlderHistory recorder what="Filters and steps cover the loaded events."/>
        <Timeline recorder/>
        <Inspector recorder/>
    }
}
