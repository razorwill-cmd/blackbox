//! Display preferences, kept in this browser, and the recorder's settings,
//! kept in `.blackbox/config.toml` and applied at the next `blackbox start`.
use blackbox_core::{ConfigFile, ConfigUpstreams, RecorderConfig, RecorderSettings};
use gloo_net::http::Request;
use leptos::{prelude::*, task::spawn_local};

use super::PageHeader;
use crate::{
    app::Icon,
    prefs::{Accent, Clock, Density, Motion, Preferences, TextSize, Theme, TimelineView},
    recorder::{ApiError, decode, get},
    route::{NAVIGATION, Page},
};

#[component]
pub fn Settings() -> impl IntoView {
    view! {
        <PageHeader title="Settings" subtitle=Signal::derive(|| "Display choices are saved in this browser; recorder settings in the project".to_owned())/>
        <Appearance/>
        <Workspace/>
        <Recorder/>
    }
}

/// One labelled select over a fixed set of choices.
#[component]
fn Choice<T: Copy + PartialEq + Send + Sync + 'static>(
    label: &'static str,
    help: &'static str,
    all: &'static [T],
    value: RwSignal<T>,
    slug: fn(T) -> &'static str,
    name: fn(T) -> &'static str,
) -> impl IntoView {
    let id = format!("setting-{}", label.to_lowercase().replace(' ', "-"));
    view! {
        <div class="setting">
            <label for=id.clone()><b>{label}</b><small>{help}</small></label>
            <span class="field"><select id=id on:change=move |ev| {
                let v = event_target_value(&ev);
                if let Some(choice) = all.iter().copied().find(|c| slug(*c) == v) { value.set(choice); }
            }>
                {all.iter().copied().map(|c| view!{<option value=slug(c) selected=move || value.get() == c>{name(c)}</option>}).collect_view()}
            </select></span>
        </div>
    }
}

#[component]
fn Appearance() -> impl IntoView {
    let prefs = expect_context::<Preferences>();
    view! {
        <section class="panel" aria-label="Appearance">
            <div class="panel-head"><div class="heading"><Icon name="theme"/><h2>"Appearance"</h2></div></div>
            <div class="settings">
                <Choice label="Theme" help="System follows your computer's light or dark setting." all=&Theme::ALL value=prefs.theme slug=Theme::slug name=Theme::label/>
                <Choice label="Accent" help="Colour of links, selection and the main chart series." all=Accent::ALL value=prefs.accent slug=Accent::slug name=Accent::label/>
                <Choice label="Density" help="Compact fits more rows on screen." all=Density::ALL value=prefs.density slug=Density::slug name=Density::label/>
                <Choice label="Text size" help="Applies to the whole dashboard." all=TextSize::ALL value=prefs.text_size slug=TextSize::slug name=TextSize::label/>
                <Choice label="Motion" help="Reduce turns off transitions even if your system allows them." all=Motion::ALL value=prefs.motion slug=Motion::slug name=Motion::label/>
            </div>
        </section>
    }
}

#[component]
fn Workspace() -> impl IntoView {
    let prefs = expect_context::<Preferences>();
    let pages: Vec<Page> = NAVIGATION.iter().flat_map(|s| s.pages).copied().collect();
    view! {
        <section class="panel" aria-label="Workspace defaults">
            <div class="panel-head"><div class="heading"><Icon name="grid"/><h2>"Workspace"</h2></div></div>
            <div class="settings">
                <div class="setting">
                    <label for="setting-landing"><b>"Open on"</b><small>"The page Studio shows when you open it without a page address."</small></label>
                    <span class="field"><select id="setting-landing" on:change=move |ev| {
                        let v = event_target_value(&ev);
                        prefs.landing.set(pages.iter().copied().find(|p| p.slug() == v));
                    }>
                        <option value="" selected=move || prefs.landing.get().is_none()>"The last page I used"</option>
                        {NAVIGATION.iter().flat_map(|s| s.pages).copied().map(|p| view!{
                            <option value=p.slug() selected=move || prefs.landing.get() == Some(p)>{p.title()}</option>}).collect_view()}
                    </select></span>
                </div>
                <Choice label="Timeline view" help="How the timeline opens." all=TimelineView::ALL value=prefs.timeline_view slug=TimelineView::slug name=TimelineView::label/>
                <div class="setting">
                    <label for="setting-follow"><b>"Follow latest"</b><small>"Select each new event as it arrives when the timeline opens."</small></label>
                    <input id="setting-follow" type="checkbox" class="toggle" prop:checked=move || prefs.follow_latest.get()
                        on:change=move |ev| prefs.follow_latest.set(event_target_checked(&ev))/>
                </div>
                <Choice label="Times" help="Recorded times are stored in UTC either way." all=Clock::ALL value=prefs.clock slug=Clock::slug name=Clock::label/>
            </div>
        </section>
    }
}

/// The editable form of the config file: empty text means "not set".
#[derive(Clone, Copy)]
struct Form {
    port: RwSignal<String>,
    budget: RwSignal<String>,
    quota: RwSignal<String>,
    /// "", "on" or "off".
    redact: RwSignal<String>,
    openai: RwSignal<String>,
    anthropic: RwSignal<String>,
    llama: RwSignal<String>,
}

impl Form {
    fn new() -> Self {
        Self {
            port: RwSignal::new(String::new()),
            budget: RwSignal::new(String::new()),
            quota: RwSignal::new(String::new()),
            redact: RwSignal::new(String::new()),
            openai: RwSignal::new(String::new()),
            anthropic: RwSignal::new(String::new()),
            llama: RwSignal::new(String::new()),
        }
    }

    fn fill(&self, file: &ConfigFile) {
        let text = |v: Option<String>| v.unwrap_or_default();
        self.port.set(text(file.port.map(|p| p.to_string())));
        self.budget
            .set(text(file.memory_budget_mib.map(|b| b.to_string())));
        self.quota
            .set(text(file.storage_quota_mib.map(|q| q.to_string())));
        self.redact.set(match file.redact {
            None => String::new(),
            Some(true) => "on".into(),
            Some(false) => "off".into(),
        });
        self.openai.set(text(file.upstreams.openai.clone()));
        self.anthropic.set(text(file.upstreams.anthropic.clone()));
        self.llama.set(text(file.upstreams.llama.clone()));
    }

    /// The file to save, or what is wrong with the form.
    fn file(&self) -> Result<ConfigFile, String> {
        let text = |s: RwSignal<String>| {
            Some(s.get_untracked().trim().to_owned()).filter(|t| !t.is_empty())
        };
        let port = text(self.port)
            .map(|p| {
                p.parse::<u16>()
                    .map_err(|_| "Port must be a whole number from 1 to 65535.".to_owned())
            })
            .transpose()?;
        let memory_budget_mib = text(self.budget)
            .map(|b| {
                b.parse::<u64>()
                    .map_err(|_| "Memory budget must be a whole number of MiB.".to_owned())
            })
            .transpose()?;
        let storage_quota_mib = text(self.quota)
            .map(|q| {
                q.parse::<u64>()
                    .map_err(|_| "Storage quota must be a whole number of MiB.".to_owned())
            })
            .transpose()?;
        let redact = match self.redact.get_untracked().as_str() {
            "on" => Some(true),
            "off" => Some(false),
            _ => None,
        };
        Ok(ConfigFile {
            port,
            memory_budget_mib,
            redact,
            storage_quota_mib,
            upstreams: ConfigUpstreams {
                openai: text(self.openai),
                anthropic: text(self.anthropic),
                llama: text(self.llama),
            },
            guardrails: Default::default(),
        })
    }
}

#[component]
fn Recorder() -> impl IntoView {
    let form = Form::new();
    let config = RwSignal::new(None::<Result<RecorderConfig, String>>);
    let busy = RwSignal::new(false);
    let saved = RwSignal::new(false);
    let error = RwSignal::new(None::<String>);
    let unmasked_ok = RwSignal::new(false);
    // Set when a save was refused because the file changed since it was read.
    let stale = RwSignal::new(false);
    let load = move || {
        spawn_local(async move {
            let result = get::<RecorderConfig>("/api/config")
                .await
                .map_err(|e| e.to_string());
            if let Ok(c) = &result {
                form.fill(&c.file);
            }
            stale.set(false);
            error.set(None);
            config.set(Some(result));
        })
    };
    load();
    let save = move |ev: leptos::ev::SubmitEvent| {
        ev.prevent_default();
        if busy.get_untracked() {
            return;
        }
        let file = match form.file() {
            Ok(file) => file,
            Err(e) => return error.set(Some(e)),
        };
        if file.redact == Some(false) && !unmasked_ok.get_untracked() {
            return error.set(Some(
                "Confirm that bodies may be stored with credentials before turning masking off."
                    .into(),
            ));
        }
        // The revision this form was filled from; the server refuses the save
        // if the file has changed since.
        let Some(revision) = config.with_untracked(|c| {
            c.as_ref()
                .and_then(|c| c.as_ref().ok())
                .map(|c| c.revision.clone())
        }) else {
            return;
        };
        busy.set(true);
        error.set(None);
        saved.set(false);
        spawn_local(async move {
            let result: Result<RecorderConfig, ApiError> = async {
                let request = Request::put("/api/config")
                    .header("If-Match", &format!("\"{revision}\""))
                    .json(&file)?;
                decode(request.send().await?).await
            }
            .await;
            match result {
                Ok(c) => {
                    form.fill(&c.file);
                    config.set(Some(Ok(c)));
                    saved.set(true);
                }
                Err(e) => {
                    stale.set(e.to_string().starts_with("HTTP 412"));
                    error.set(Some(format!("Not saved. {e}")));
                }
            }
            busy.set(false);
        });
    };
    view! {
        <section class="panel" aria-label="Recorder settings">
            <div class="panel-head"><div class="heading"><Icon name="gauge"/><h2>"Recorder"</h2></div>
                <code class="quiet-text">".blackbox/config.toml"</code></div>
            {move || match config.get() {
                None => view!{<p class="quiet" role="status">"Loading…"</p>}.into_any(),
                Some(Err(e)) if e.starts_with("HTTP 404") => view!{<p class="quiet">"Recorder settings are available while "<code>"blackbox start"</code>" is running."</p>}.into_any(),
                Some(Err(e)) => view!{<div class="banner danger" role="alert">{format!("Could not read the settings file. {e}")}</div>}.into_any(),
                Some(Ok(c)) => view!{<RecorderForm config=c form save busy saved error unmasked_ok stale reload=Callback::new(move |_| load())/>}.into_any(),
            }}
        </section>
    }
}

#[component]
fn RecorderForm(
    config: RecorderConfig,
    form: Form,
    save: impl Fn(leptos::ev::SubmitEvent) + 'static,
    busy: RwSignal<bool>,
    saved: RwSignal<bool>,
    error: RwSignal<Option<String>>,
    unmasked_ok: RwSignal<bool>,
    stale: RwSignal<bool>,
    reload: Callback<()>,
) -> impl IntoView {
    let c = config;
    let restart = c.next != c.running;
    let row = |key: &'static str,
               label: &'static str,
               help: &'static str,
               value: RwSignal<String>,
               kind: &'static str,
               running: String,
               default: String,
               next: String| {
        let flag = c.flags.iter().any(|f| f == key);
        let id = format!("config-{}", key.replace('.', "-"));
        let changed = running != next;
        view! {
            <div class="setting">
                <label for=id.clone()><b>{label}</b><small>{help}</small>
                    <small class="running">{format!("Running with {running}")}
                        {flag.then(|| view!{<span class="tag warn" title="A command-line flag sets this, and flags override the file">"set by a flag"</span>})}
                        {changed.then(|| view!{<span class="tag warn">{format!("{next} after restart")}</span>})}
                    </small></label>
                <span class="field wide"><input id=id type=kind placeholder=format!("Default: {default}")
                    prop:value=move || value.get() on:input=move |ev| value.set(event_target_value(&ev))/></span>
            </div>
        }
    };
    let (r, d, n) = (&c.running, &c.defaults, &c.next);
    let masking = |s: &RecorderSettings| {
        if s.redact {
            "masking on".to_owned()
        } else {
            "masking off".to_owned()
        }
    };
    view! {
        <form class="settings" on:submit=save>
            <p class="note">"Saved here, used at the next "<code>"blackbox start"</code>". Command-line flags still win over the file. "
                "Saving rewrites the file, so comments in it are not kept. Leave a field empty to use the default."</p>
            {restart.then(|| view!{<div class="banner warn" role="status">"Saved settings differ from what is running. Restart "<code>"blackbox start"</code>" to apply them."</div>})}
            {row("port", "Port", "Where the proxy and Studio listen, on this computer only.", form.port, "number",
                r.port.to_string(), d.port.to_string(), n.port.to_string())}
            {row("memory_budget_mib", "Memory budget (MiB)", "How much body data recording may hold in memory, from 128.", form.budget, "number",
                r.memory_budget_mib.to_string(), d.memory_budget_mib.to_string(), n.memory_budget_mib.to_string())}
            {
                let quota = |s: &RecorderSettings| s.storage_quota_mib.map_or_else(|| "no quota".to_owned(), |q| format!("{q} MiB"));
                row("storage_quota_mib", "Storage quota (MiB)",
                    "Past this much stored history, request and response bodies are stored as placeholders. Checkpoints and token usage are still recorded. From 64; empty for no quota.",
                    form.quota, "number", quota(r), "none".to_owned(), quota(n))
            }
            <div class="setting">
                <label for="config-redact"><b>"Secret masking"</b><small>"Store known credentials as [REDACTED]."</small>
                    <small class="running">{format!("Running with {}", masking(r))}
                        {c.flags.iter().any(|f| f == "redact").then(|| view!{<span class="tag warn">"set by a flag"</span>})}
                        {(r.redact != n.redact).then(|| view!{<span class="tag warn">{format!("{} after restart", masking(n))}</span>})}
                    </small></label>
                <span class="field"><select id="config-redact" on:change=move |ev| { form.redact.set(event_target_value(&ev)); unmasked_ok.set(false); }>
                    <option value="" selected=move || form.redact.get().is_empty()>"Default (on)"</option>
                    <option value="on" selected=move || form.redact.get() == "on">"On"</option>
                    <option value="off" selected=move || form.redact.get() == "off">"Off"</option>
                </select></span>
            </div>
            {move || (form.redact.get() == "off").then(|| view!{<label class="check danger-text">
                <input type="checkbox" prop:checked=move || unmasked_ok.get() on:change=move |ev| unmasked_ok.set(event_target_checked(&ev))/>
                "I understand that request and response bodies will be stored with any credentials they contain."</label>})}
            {row("upstreams.openai", "OpenAI upstream", "Where /openai requests go.", form.openai, "url",
                r.upstreams.openai.clone(), d.upstreams.openai.clone(), n.upstreams.openai.clone())}
            {row("upstreams.anthropic", "Anthropic upstream", "Where /anthropic requests go.", form.anthropic, "url",
                r.upstreams.anthropic.clone(), d.upstreams.anthropic.clone(), n.upstreams.anthropic.clone())}
            {row("upstreams.llama", "llama.cpp upstream", "Where /llama requests go.", form.llama, "url",
                r.upstreams.llama.clone(), d.upstreams.llama.clone(), n.upstreams.llama.clone())}
            <div class="form-actions">
                <button class="action" type="submit" disabled=move || busy.get()><Icon name="check"/>{move || if busy.get() { "Saving…" } else { "Save to config.toml" }}</button>
                {move || saved.get().then(|| view!{<span role="status" class="quiet-text">"Saved. Restart blackbox start to apply."</span>})}
            </div>
            {move || error.get().map(|e| view!{<div class="banner danger" role="alert">{e}
                {stale.get().then(|| view!{<span>" Your edits here are not saved. Reloading replaces them with the file's current settings."</span>
                    <button class="button" type="button" on:click=move |_| reload.run(())>"Reload settings"</button>})}</div>})}
        </form>
    }
}
