//! The protections this recorder actually applies, from `GET /api/privacy`,
//! with the limits of each stated plainly.
use blackbox_core::PrivacyStatus;
use leptos::prelude::*;

use super::PageHeader;
use crate::{app::Icon, recorder::get};

#[component]
pub fn Privacy() -> impl IntoView {
    let reload = RwSignal::new(0u32);
    let status = LocalResource::new(move || {
        reload.track();
        async move {
            get::<PrivacyStatus>("/api/privacy")
                .await
                .map_err(|e| e.to_string())
        }
    });
    view! {
        <PageHeader title="Privacy" subtitle=Signal::derive(|| "What this recorder protects, and what it does not".to_owned())>
            <button class="button" on:click=move |_| reload.update(|n| *n += 1)><Icon name="refresh"/>"Refresh"</button>
        </PageHeader>
        {move || match status.get() {
            None => view!{<p class="quiet" role="status">"Loading…"</p>}.into_any(),
            Some(Err(e)) if e.to_string().starts_with("HTTP 404") => view!{<div class="empty"><Icon name="shield"/>
                <b>"No recording proxy"</b><small>"Privacy status comes from blackbox start."</small></div>}.into_any(),
            Some(Err(e)) => view!{<div class="banner danger" role="alert">{format!("Could not load privacy status. {e}")}</div>}.into_any(),
            Some(Ok(s)) => view!{<Status status=s/>}.into_any(),
        }}
    }
}

#[component]
fn Status(status: PrivacyStatus) -> impl IntoView {
    let s = status;
    let (listen_value, listen_detail, listen_ok) = match (&s.listen, s.loopback_only) {
        (Some(addr), Some(true)) => (
            addr.clone(),
            "Only programs on this computer can connect.",
            true,
        ),
        (Some(addr), _) => (
            addr.clone(),
            "Other computers on your network may be able to connect.",
            false,
        ),
        (None, _) => (
            "—".to_owned(),
            "This server did not report its address.",
            true,
        ),
    };
    let x = s.exclusions;
    view! {
        <div class="privacy-grid">
            <Card icon="shield" title="Access token" value="Required".to_owned() good=s.token_required>
                <p>"Every history, recovery and live-feed request needs this project's token. The dashboard link that "
                    <code>"blackbox start"</code>" prints signs this browser in with a cookie; requests from other websites are refused."</p>
                <p class="limit">"Limit: anyone who can read "<code>".blackbox/"</code>" in this project, or sees that link, can use the token."</p>
            </Card>
            <Card icon="grid" title="Listening on" value=listen_value good=listen_ok>
                <p>{listen_detail}</p>
                <p class="limit">"Limit: other programs and users on this computer can still reach the address; the token is what keeps them out."</p>
            </Card>
            <Card icon="code" title="Secret masking" value=(if s.redact { "On" } else { "Off" }).to_owned() good=s.redact>
                {if s.redact {
                    view!{<p>"Known credential formats, such as API keys and bearer tokens in headers, URLs and bodies, are stored as "
                        <code>"[REDACTED]"</code>". The originals are not kept anywhere, so Studio can never show them."</p>}.into_any()
                } else {
                    view!{<p>"Request and response bodies are stored exactly as sent, credentials included. Turn masking back on by removing "
                        <code>"--no-redact"</code>" or "<code>"redact = false"</code>"."</p>}.into_any()
                }}
                <p class="limit">"Limit: masking recognises known formats only. A password or private data typed into a prompt is stored as written."</p>
            </Card>
        </div>
        <section class="panel" aria-label="Snapshot exclusions">
            <div class="panel-head"><div class="heading"><Icon name="folder"/><h2>"Snapshot exclusions"</h2></div></div>
            <div class="pad">
                {x.error.clone().map(|e| view!{<div class="banner danger" role="alert"><b>".blackboxignore cannot be used. "</b>
                    {format!("Checkpoints fail until it is fixed. {e}")}</div>})}
                <p>"Checkpoints never read these paths, and a restore never writes or deletes them. "
                    <code>".git"</code>" and "<code>".blackbox"</code>" are always excluded."</p>
                <h3>"Built in"</h3>
                <ul class="pattern-list">{x.defaults.into_iter().map(|p| view!{<li><code>{p}</code></li>}).collect_view()}</ul>
                <h3>"This project's .blackboxignore"</h3>
                {if !x.ignore_file {
                    view!{<p class="quiet-text">"None. Add a "<code>".blackboxignore"</code>" at the project root, in .gitignore syntax, to exclude more."</p>}.into_any()
                } else if x.rules.is_empty() {
                    view!{<p class="quiet-text">"The file has no patterns."</p>}.into_any()
                } else {
                    view!{<ul class="pattern-list">{x.rules.into_iter().map(|p| view!{<li><code>{p}</code></li>}).collect_view()}</ul>}.into_any()
                }}
                <p class="limit">"Limit: exclusions match file names, not contents, so a token pasted into ordinary source is still captured. "
                    "Snapshots taken before you excluded a file still contain it until "<code>"blackbox gc --prune-older-than"</code>" removes them."</p>
            </div>
        </section>
    }
}

#[component]
fn Card(
    icon: &'static str,
    title: &'static str,
    value: String,
    good: bool,
    children: Children,
) -> impl IntoView {
    view! {
        <article class="panel privacy-card">
            <div class="panel-head"><div class="heading"><Icon name=icon/><h2>{title}</h2></div>
                <span class="tag" class:live=good class:warn=!good>{value}</span></div>
            <div class="pad">{children()}</div>
        </article>
    }
}
