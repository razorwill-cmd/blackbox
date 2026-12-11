//! Copyable setup for the clients Blackbox records, built from the address
//! this page was served from and the project and executable the recorder
//! reports. Commands are POSIX shell.
use blackbox_core::{RecorderConfig, RecorderStatus};
use leptos::prelude::*;

use super::PageHeader;
use crate::{
    app::{CopyButton, Icon},
    recorder::{Recorder, get},
    setup,
};

/// A command or value with a copy button.
#[component]
fn Snippet(label: &'static str, text: String) -> impl IntoView {
    let copy = text.clone();
    view! {
        <div class="snippet">
            <div class="snippet-head"><span>{label}</span>
                <CopyButton label="Copy" text=Callback::new(move |_| copy.clone())/></div>
            <pre><code>{text}</code></pre>
        </div>
    }
}

#[component]
pub fn Integrations(recorder: Recorder) -> impl IntoView {
    let _ = recorder;
    let origin = window().location().origin().unwrap_or_default();
    let status = LocalResource::new(|| async {
        get::<RecorderStatus>("/api/recorder")
            .await
            .map_err(|e| e.to_string())
    });
    let config = LocalResource::new(|| async { get::<RecorderConfig>("/api/config").await.ok() });
    let o = origin.clone();
    view! {
        <PageHeader title="Integrations" subtitle=Signal::derive(move || format!("This recorder listens at {o}"))/>
        <p class="note">"Agents keep their usual provider credentials: Blackbox passes them through and records the traffic. "
            "Commands below are for a POSIX shell (macOS, Linux, WSL) and use this recorder's real address."</p>
        <div class="integrations">
            <section class="panel" aria-label="Claude Code">
                <div class="panel-head"><div class="heading"><Icon name="code"/><h2>"Claude Code"</h2></div></div>
                <div class="pad">
                    <h3>"Record its API traffic"</h3>
                    <p>"Start Claude Code with its Anthropic API requests sent through this recorder."</p>
                    <Snippet label="Shell" text=setup::claude_proxy(&origin)/>
                    <h3>"Checkpoints and rewind"</h3>
                    <p>"Register Blackbox's MCP server for this project, so Claude Code can take checkpoints, compare them and rewind. "
                        "Claude Code starts the server itself; it records into the same project history."</p>
                    {move || match status.get() {
                        None => view!{<p class="quiet" role="status">"Loading…"</p>}.into_any(),
                        Some(Err(e)) => view!{<div class="banner danger" role="alert">{format!("Could not read the recorder's project. {e}")}</div>}.into_any(),
                        Some(Ok(s)) => match s.executable {
                            Some(exe) => view!{
                                <Snippet label="Shell" text=setup::claude_mcp(&exe, &s.project)/>
                                <Snippet label="Check it" text="claude mcp get blackbox".to_owned()/>
                            }.into_any(),
                            None => view!{<p class="quiet">"This recorder did not report its executable. Run "
                                <code>"claude mcp add --scope local --transport stdio blackbox -- /path/to/blackbox mcp --project ."</code>" from the project."</p>}.into_any(),
                        },
                    }}
                </div>
            </section>
            <section class="panel" aria-label="OpenAI-compatible clients">
                <div class="panel-head"><div class="heading"><Icon name="code"/><h2>"OpenAI-compatible clients"</h2></div></div>
                <div class="pad">
                    <p>"Use this base URL in any client that speaks the OpenAI API. Official OpenAI SDKs also read "<code>"OPENAI_BASE_URL"</code>"."</p>
                    <Snippet label="Base URL" text=setup::openai_base(&origin)/>
                    <Snippet label="Shell" text=format!("export OPENAI_BASE_URL={}", setup::openai_base(&origin))/>
                    <Snippet label="Python" text=format!("from openai import OpenAI\nclient = OpenAI(base_url=\"{}\")", setup::openai_base(&origin))/>
                    <p class="limit">{move || config.get().flatten().map(|c| format!("Forwards to {}.", c.running.upstreams.openai))}</p>
                </div>
            </section>
            <section class="panel" aria-label="llama.cpp">
                <div class="panel-head"><div class="heading"><Icon name="code"/><h2>"llama.cpp"</h2></div></div>
                <div class="pad">
                    <p>"Point an OpenAI-compatible client at this base URL. Native llama.cpp paths such as "<code>"/llama/completion"</code>" are forwarded too."</p>
                    <Snippet label="Base URL" text=setup::llama_base(&origin)/>
                    <Snippet label="Check it" text=format!("curl {}/models", setup::llama_base(&origin))/>
                    <p class="limit">{move || config.get().flatten().map(|c| format!(
                        "Forwards to {}, so llama-server must be listening there. Change it under Settings.", c.running.upstreams.llama))}</p>
                </div>
            </section>
        </div>
    }
}
