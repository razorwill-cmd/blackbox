//! The application frame: toolbar, sidebar, page workspace and status bar.
use leptos::{ev, prelude::*};

use crate::{
    app::{Capture, Icon, friendly_session_name, time},
    pages,
    prefs::{Preferences, Theme},
    recorder::Recorder,
    route::Page,
};

/// Where the dashboard is, kept in the location hash.
#[derive(Clone, Copy)]
pub struct Router {
    pub page: RwSignal<Page>,
}

impl Router {
    pub fn go(self, page: Page) {
        // Setting the hash fires `hashchange`, which updates `page`.
        let _ = window().location().set_hash(&page.hash());
        self.page.set(page);
    }
}

fn current_hash() -> String {
    window().location().hash().unwrap_or_default()
}

#[component]
pub fn Shell(recorder: Recorder) -> impl IntoView {
    let prefs = Preferences::load();
    let initial = Page::from_hash(&current_hash()).unwrap_or_else(|| {
        prefs
            .landing
            .get_untracked()
            .unwrap_or(prefs.page.get_untracked())
    });
    let router = Router {
        page: RwSignal::new(initial),
    };
    let _ = window().location().replace(&initial.hash());
    let _ = window_event_listener(ev::hashchange, move |_| {
        if let Some(page) = Page::from_hash(&current_hash()) {
            router.page.set(page);
        }
    });
    // The narrow-screen navigation drawer.
    let drawer = RwSignal::new(false);
    Effect::new(move |_| {
        let page = router.page.get();
        prefs.page.set(page);
        drawer.set(false);
        document().set_title(&format!("{} · Blackbox Studio", page.title()));
    });
    let _ = window_event_listener(ev::keydown, move |event| {
        if event.key() == "Escape" && drawer.get_untracked() {
            drawer.set(false);
        }
    });
    provide_context(router);
    provide_context(prefs);
    provide_context(crate::app::Toasts::new());
    provide_context(crate::command::OpenPalette(RwSignal::new(0)));
    let main = NodeRef::<leptos::html::Main>::new();
    view! {
        <div class="app" class:collapsed=move || prefs.sidebar_collapsed.get() class:drawer-open=move || drawer.get()>
            <button class="skip" on:click=move |_| {
                if let Some(main) = main.get_untracked() { let _ = main.focus(); }
            }>"Skip to content"</button>
            <Toolbar recorder drawer/>
            <div class="scrim" aria-hidden="true" on:click=move |_| drawer.set(false)></div>
            <Sidebar router prefs recorder/>
            <main class="workspace" id="main" tabindex="-1" node_ref=main>
                <SignedOut recorder/>
                // Changing the clock redraws the page, so every time is shown in the new zone.
                {move || { prefs.clock.track(); match router.page.get() {
                    Page::Overview => view!{<pages::Overview recorder/>}.into_any(),
                    Page::Sessions => view!{<pages::Sessions recorder/>}.into_any(),
                    Page::Timeline => view!{<pages::TimelinePage recorder/>}.into_any(),
                    Page::Usage => view!{<pages::Usage recorder/>}.into_any(),
                    Page::Recorder => view!{<pages::RecorderHealth recorder/>}.into_any(),
                    Page::Checkpoints => view!{<pages::Checkpoints recorder/>}.into_any(),
                    Page::Privacy => view!{<pages::Privacy/>}.into_any(),
                    Page::Storage => view!{<pages::Storage/>}.into_any(),
                    Page::Integrations => view!{<pages::Integrations recorder/>}.into_any(),
                    Page::Settings => view!{<pages::Settings/>}.into_any(),
                    Page::About => view!{<pages::About/>}.into_any(),
                }}}
            </main>
            {move || { prefs.clock.track(); view!{<StatusBar recorder/>} }}
            <crate::command::Commands recorder/>
            <crate::app::ToastRegion/>
        </div>
    }
}

/// Connection to the recorder's live feed, separate from whether anything is
/// being recorded right now.
fn connection_state(recorder: Recorder) -> (&'static str, &'static str) {
    if recorder.signed_out.get() {
        ("signed-out", "Signed out")
    } else {
        match recorder.connection.get() {
            "Live" => ("live", "Live"),
            "Reconnecting" => ("reconnecting", "Reconnecting"),
            _ => ("connecting", "Connecting"),
        }
    }
}

#[component]
fn BranchSelect(recorder: Recorder) -> impl IntoView {
    view! {
        <Show when=move || recorder.branches.with(|b| b.len() >= 2)>
            <label class="field select-field branch-field">
                <Icon name="branch"/><span class="sr-only">"Branch"</span>
                <select aria-label="Branch"
                    on:change=move |ev| {
                        recorder.branch.set(event_target_value(&ev).parse().ok());
                        recorder.cursor.set(None);
                    }>
                    <option value="" selected=move || recorder.branch.get().is_none()>"All branches"</option>
                    {move || recorder.branches.with(|branches| branches.values().map(|b| {
                        let id = b.id;
                        view!{<option value=id selected=move || recorder.branch.get() == Some(id)>{b.name.clone()}</option>}
                    }).collect_view())}
                </select>
            </label>
        </Show>
    }
}

#[component]
fn ThemeSelect() -> impl IntoView {
    let prefs = expect_context::<Preferences>();
    view! {
        <label class="field select-field theme-field">
            <Icon name="theme"/><span class="sr-only">"Theme"</span>
            <select aria-label="Theme" on:change=move |ev| {
                if let Some(theme) = Theme::from_slug(&event_target_value(&ev)) { prefs.theme.set(theme); }
            }>
                {Theme::ALL.into_iter().map(|theme| view!{
                    <option value=theme.slug() selected=move || prefs.theme.get() == theme>{theme.label()}</option>
                }).collect_view()}
            </select>
        </label>
    }
}

#[component]
fn Toolbar(recorder: Recorder, drawer: RwSignal<bool>) -> impl IntoView {
    view! {
        <header class="toolbar">
            <button class="icon-button menu-toggle" aria-label="Open navigation" aria-expanded=move || drawer.get().to_string()
                on:click=move |_| drawer.update(|open| *open = !*open)><Icon name="menu"/></button>
            <div class="brand"><span class="mark" aria-hidden="true"><i></i><i></i><i></i></span>
                <span class="brand-name">"Blackbox"</span><span class="brand-product">"Studio"</span></div>
            <div class="toolbar-context">
                <label class="field select-field">
                    <Icon name="folder"/><span class="sr-only">"Recording session"</span>
                    <select aria-label="Recording session" disabled=move || recorder.sessions.with(|s| s.is_empty())
                        on:change=move |ev| if let Ok(id) = event_target_value(&ev).parse() { recorder.select_session(id); }>
                        {move || if recorder.sessions.with(|s| s.is_empty()) {
                            view!{<option>"No sessions"</option>}.into_any()
                        } else {
                            recorder.sessions.with(|sessions| sessions.values().rev().map(|session| {
                                let id = session.id;
                                let name = session.name.clone();
                                let tooltip = name.clone();
                                view!{<option value=id title=tooltip selected=move || recorder.session.get() == Some(id)>
                                    {move || friendly_session_name(&name, id, recorder.recording.get() == Some(id))}
                                </option>}
                            }).collect_view()).into_any()
                        }}
                    </select>
                </label>
                <BranchSelect recorder/>
            </div>
            <div class="toolbar-actions">
                <button class="button palette-button" title="Command palette (Ctrl K or ⌘ K)" aria-keyshortcuts="Control+K Meta+K"
                    on:click={move |_| expect_context::<crate::command::OpenPalette>().0.update(|n| *n += 1)}>
                    <Icon name="search"/><span class="palette-hint">"Search"</span><kbd>"Ctrl K"</kbd></button>
                <div class="connection" role="status" aria-live="polite" data-state=move || connection_state(recorder).0
                    title="Connection from this page to the recorder's live event feed">
                    <i aria-hidden="true"></i><span>{move || connection_state(recorder).1}</span>
                </div>
                <Capture recorder/>
                <ThemeSelect/>
            </div>
        </header>
    }
}

#[component]
fn Sidebar(router: Router, prefs: Preferences, recorder: Recorder) -> impl IntoView {
    let show_advanced = RwSignal::new(false);
    // Automatically expand advanced tools if the user opens an advanced page directly.
    Effect::new(move |_| {
        if router.page.get().is_advanced() {
            show_advanced.set(true);
        }
    });
    let core_pages = [
        Page::Overview,
        Page::Timeline,
        Page::Checkpoints,
        Page::Integrations,
        Page::Sessions,
        Page::Usage,
    ];
    let advanced_pages = [
        Page::Recorder,
        Page::Privacy,
        Page::Storage,
        Page::Settings,
        Page::About,
    ];
    view! {
        <nav class="sidebar" aria-label="Main">
            // On narrow screens the toolbar has no room for these.
            <div class="drawer-controls"><BranchSelect recorder/><ThemeSelect/></div>
            <div class="nav-section">
                <h2 class="nav-title">"Essentials"</h2>
                <ul>{core_pages.into_iter().map(|page| view!{
                    <li><a class="nav-item" href=page.hash() title=page.hint()
                        aria-current=move || (router.page.get() == page).then_some("page")
                        on:click=move |ev| { ev.prevent_default(); router.go(page); }>
                        <Icon name=page.icon()/><span class="nav-label">{page.title()}</span></a></li>
                }).collect_view()}</ul>
            </div>
            <div class="nav-section">
                <button class="nav-item advanced-toggle" aria-expanded=move || show_advanced.get().to_string()
                    on:click=move |_| show_advanced.update(|v| *v = !*v)>
                    <Icon name="gear"/>
                    <span class="nav-label">{move || if show_advanced.get() { "Hide advanced" } else { "More tools…" }}</span>
                </button>
                <Show when=move || show_advanced.get()>
                    <ul>{advanced_pages.into_iter().map(|page| view!{
                        <li><a class="nav-item" href=page.hash() title=page.hint()
                            aria-current=move || (router.page.get() == page).then_some("page")
                            on:click=move |ev| { ev.prevent_default(); router.go(page); }>
                            <Icon name=page.icon()/><span class="nav-label">{page.title()}</span></a></li>
                    }).collect_view()}</ul>
                </Show>
            </div>
            <button class="nav-item collapse-toggle" aria-pressed=move || prefs.sidebar_collapsed.get().to_string()
                title=move || if prefs.sidebar_collapsed.get() { "Expand sidebar" } else { "Collapse sidebar" }
                on:click=move |_| prefs.sidebar_collapsed.update(|c| *c = !*c)>
                <Icon name="sidebar"/><span class="nav-label">"Collapse sidebar"</span>
            </button>
        </nav>
    }
}

#[component]
fn StatusBar(recorder: Recorder) -> impl IntoView {
    let last = Memo::new(move |_| {
        recorder
            .events
            .with(|events| events.values().next_back().map(|e| e.created_at_ms))
    });
    view! {
        <footer class="statusbar">
            <span class="status-item" data-state=move || connection_state(recorder).0><i aria-hidden="true"></i>
                {move || connection_state(recorder).1}</span>
            <span class="status-item">{move || recorder.session.get().map(|id| format!("Session #{id}")).unwrap_or_else(|| "No session".into())}</span>
            <span class="status-item">{move || {
                let n = recorder.events.with(|e| e.len());
                let unit = if n == 1 { "event" } else { "events" };
                if recorder.older.get() { format!("Newest {n} {unit} loaded") } else { format!("{n} {unit}") }
            }}</span>
            <span class="status-item wide">{move || {
                let n = recorder.branches.with(|b| b.len());
                format!("{n} {}", if n == 1 { "branch" } else { "branches" })
            }}</span>
            <span class="status-item wide" title="Time of the newest recorded event in this session">
                {move || last.get().map(|ms| format!("Last event {} {}", time(ms), crate::format::zone())).unwrap_or_else(|| "Nothing recorded yet".into())}</span>
            <span class="status-spacer"></span>
            <span class="status-item">{concat!("v", env!("CARGO_PKG_VERSION"))}</span>
        </footer>
    }
}

/// Shown when the API refuses this browser's credentials.
#[component]
fn SignedOut(recorder: Recorder) -> impl IntoView {
    view! {
        <Show when=move || recorder.signed_out.get()>
            <div class="banner danger" role="alert">
                <b>"This browser is not signed in."</b>
                " Open the "<code>"Dashboard: …/auth?token=…"</code>" link that "<code>"blackbox start"</code>
                " printed in its terminal. Restarting Blackbox keeps the same link."
                <button class="button" on:click=move |_| recorder.refresh()>"Retry"</button>
            </div>
        </Show>
    }
}
