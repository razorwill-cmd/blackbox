use leptos::prelude::*;

use super::PageHeader;
use crate::app::Icon;

const REPOSITORY: &str = env!("CARGO_PKG_REPOSITORY");

#[component]
pub fn About() -> impl IntoView {
    view! {
        <PageHeader title="About Blackbox"/>
        <div class="prose panel">
            <p class="lead">"Blackbox Studio · Record. Inspect. Recover."</p>
            <p>"Blackbox sits between your coding agent and its model provider. It records every request and response, "
               "takes a checkpoint of your project before each turn that can use tools, and lets you rewind the workspace "
               "to any checkpoint. A rewind always saves your current files first, so it can be undone."</p>
            <p>"Everything stays on this computer: recordings live in "<code>".blackbox"</code>" inside the project, the "
               "dashboard is served by the "<code>"blackbox"</code>" executable on a loopback address, and nothing is sent "
               "anywhere else."</p>
            <dl class="facts">
                <dt>"Version"</dt><dd><code>{env!("CARGO_PKG_VERSION")}</code></dd>
                <dt>"License"</dt><dd>"MIT or Apache-2.0"</dd>
                <dt>"Source"</dt><dd><a href=REPOSITORY target="_blank" rel="noopener noreferrer">{REPOSITORY}<Icon name="external"/></a></dd>
            </dl>
        </div>
    }
}
