//! Beginner-friendly 1-click AI app setup + optional manual proxy commands.
use blackbox_core::{AgentIntegrationStatus, RecorderConfig, RecorderStatus};
use gloo_net::http::Request;
use leptos::{prelude::*, task::spawn_local};

use super::PageHeader;
use crate::{
    app::{CopyButton, Icon, Toasts},
    recorder::{ApiError, Recorder, decode, get},
    route::Page,
    setup,
    shell::Router,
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
    let router = expect_context::<Router>();
    let toasts = expect_context::<Toasts>();
    let origin = window().location().origin().unwrap_or_default();
    let status = LocalResource::new(|| async {
        get::<RecorderStatus>("/api/recorder")
            .await
            .map_err(|e| e.to_string())
    });
    let config = LocalResource::new(|| async { get::<RecorderConfig>("/api/config").await.ok() });

    let agents = RwSignal::new(Vec::<AgentIntegrationStatus>::new());
    let agents_loading = RwSignal::new(true);
    let connecting = RwSignal::new(false);
    let testing = RwSignal::new(false);
    let action_error = RwSignal::new(None::<String>);

    Effect::new(move |_| {
        spawn_local(async move {
            match get::<Vec<AgentIntegrationStatus>>("/api/integrations/status").await {
                Ok(list) => agents.set(list),
                Err(e) => {
                    action_error.set(Some(format!("Could not check AI app connections: {e}")))
                }
            }
            agents_loading.set(false);
        });
    });

    let connect_all = move |_| {
        if connecting.get_untracked() {
            return;
        }
        connecting.set(true);
        action_error.set(None);
        spawn_local(async move {
            let result: Result<Vec<AgentIntegrationStatus>, ApiError> = async {
                decode(
                    Request::post("/api/integrations/connect-all")
                        .send()
                        .await?,
                )
                .await
            }
            .await;
            match result {
                Ok(list) => {
                    let count = list.iter().filter(|a| a.connected).count();
                    let total = list.len();
                    agents.set(list);
                    toasts.show(
                        format!("Connected {count} of {total} AI apps automatically!"),
                        false,
                    );
                }
                Err(e) => action_error.set(Some(format!("Could not connect AI apps: {e}"))),
            }
            connecting.set(false);
        });
    };

    let send_test = move |_| {
        if testing.get_untracked() {
            return;
        }
        testing.set(true);
        action_error.set(None);
        spawn_local(async move {
            let result: Result<(), ApiError> = async {
                let response = Request::post("/api/integrations/test-event").send().await?;
                if response.ok() {
                    Ok(())
                } else {
                    Err(ApiError::Http(response.status(), response.status_text()))
                }
            }
            .await;
            match result {
                Ok(()) => {
                    recorder.refresh();
                    toasts.show(
                        "Test event recorded! Open Timeline to see it live.".to_owned(),
                        false,
                    );
                }
                Err(e) => action_error.set(Some(format!("Could not send test event: {e}"))),
            }
            testing.set(false);
        });
    };

    let connected_count =
        Memo::new(move |_| agents.with(|list| list.iter().filter(|a| a.connected).count()));
    let total_count = Memo::new(move |_| agents.with(Vec::len));
    let o = origin.clone();

    view! {
        <PageHeader
            title="Connect AI Apps"
            subtitle=Signal::derive(move || format!("Automatic 1-click setup for your AI coding tools · listening locally at {o}"))
        >
            <button class="action" on:click=connect_all disabled=move || connecting.get()>
                <Icon name="plug"/>
                {move || if connecting.get() { "Connecting…" } else { "Connect All AI Apps (1-Click)" }}
            </button>
            <button class="button" on:click=send_test disabled=move || testing.get()>
                <Icon name="check"/>
                {move || if testing.get() { "Sending…" } else { "Send Test Event" }}
            </button>
        </PageHeader>

        {move || action_error.get().map(|err| view! {
            <div class="banner danger" role="alert">{err}</div>
        })}

        <section class="panel easy-connect-panel" aria-labelledby="easy-connect-title">
            <div class="panel-head">
                <div class="heading">
                    <Icon name="plug"/>
                    <h2 id="easy-connect-title">"1-Click Automatic Connection"</h2>
                </div>
                <span class="status-pill" data-ok=move || (total_count.get() > 0 && connected_count.get() == total_count.get()).to_string()>
                    {move || if agents_loading.get() {
                        "Checking…".to_owned()
                    } else {
                        format!("{} of {} connected", connected_count.get(), total_count.get())
                    }}
                </span>
            </div>
            <div class="pad">
                <p class="note">
                    "Click "<strong>"Connect All AI Apps (1-Click)"</strong>" above and Blackbox automatically hooks into your installed AI assistants. "
                    "Your API keys and code never leave this computer. Restart an open AI app once after connecting."
                </p>
                <div class="agent-grid">
                    {move || agents.get().into_iter().map(|agent| {
                        let connected = agent.connected;
                        view! {
                            <div class="agent-card" class:connected=connected>
                                <div class="agent-card-top">
                                    <strong>{agent.name}</strong>
                                    <span class="status-pill" data-ok=connected.to_string()>
                                        {if connected { "Connected ✓" } else { "Not connected" }}
                                    </span>
                                </div>
                                <p class="agent-desc">{agent.description}</p>
                                {agent.note.map(|n| view! { <small class="agent-note">{n}</small> })}
                            </div>
                        }
                    }).collect_view()}
                </div>
                <div class="easy-footer">
                    <small>"Want to verify recording works right now? Press "<strong>"Send Test Event"</strong>" and check the live feed."</small>
                    <a class="button ghost" href=Page::Timeline.hash() on:click=move |ev| { ev.prevent_default(); router.go(Page::Timeline); }>
                        "Open Activity Timeline"<Icon name="next"/>
                    </a>
                </div>
            </div>
        </section>

        <div class="section-divider">
            <h2>"Advanced: Full Traffic Proxy & Manual Setup (Optional)"</h2>
            <p class="note">
                "Automatic hooks above record sessions and tool activity with zero effort. "
                "Use the optional commands below only if you also want full token counts, USD cost tracking, and raw prompt/response recording."
            </p>
        </div>

        <div class="integrations">
            <section class="panel" aria-label="Claude Code">
                <div class="panel-head"><div class="heading"><Icon name="code"/><h2>"Claude Code (Full Traffic & Checkpoints)"</h2></div></div>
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
                <div class="panel-head"><div class="heading"><Icon name="code"/><h2>"llama.cpp (Local Models)"</h2></div></div>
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
