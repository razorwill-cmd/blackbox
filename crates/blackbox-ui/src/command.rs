//! The command palette (Ctrl+K or Cmd+K), the keyboard shortcut sheet (?),
//! and the global shortcuts. No command or shortcut restores, deletes or
//! changes recorded data; the only write is taking a checkpoint.
use leptos::{ev, prelude::*, task::spawn_local, wasm_bindgen::JsCast};

use crate::{
    app::{Icon, Toasts, event_type, summary, take_checkpoint, time},
    palette::{self, GO_KEYS, SHORTCUTS},
    prefs::{Accent, Clock, Density, Preferences, TextSize, Theme},
    recorder::Recorder,
    route::{NAVIGATION, Page},
    shell::Router,
};

/// Ask the palette to open, from a button.
#[derive(Clone, Copy)]
pub struct OpenPalette(pub RwSignal<u32>);

#[derive(Clone, Debug, PartialEq)]
enum Command {
    Go(Page),
    Session(i64),
    Event(i64),
    Checkpoint,
    Follow,
    Sidebar,
    Shortcuts,
    Refresh,
    Theme(Theme),
    Accent(Accent),
    Density(Density),
    Text(TextSize),
    Clock(Clock),
}

#[derive(Clone, PartialEq)]
struct Item {
    group: &'static str,
    label: String,
    command: Command,
}

/// Events offered in the palette, newest first.
const EVENT_LIMIT: usize = 200;
/// Results shown at once.
const SHOWN: usize = 50;

fn items(recorder: Recorder) -> Vec<Item> {
    let item = |group, label: String, command| Item {
        group,
        label,
        command,
    };
    let mut items = Vec::new();
    for page in NAVIGATION.iter().flat_map(|s| s.pages) {
        items.push(item(
            "Page",
            format!("Go to {}", page.title()),
            Command::Go(*page),
        ));
    }
    items.push(item(
        "Action",
        "Take a checkpoint".into(),
        Command::Checkpoint,
    ));
    items.push(item(
        "Action",
        "Follow the latest event".into(),
        Command::Follow,
    ));
    items.push(item(
        "Action",
        "Collapse or expand the sidebar".into(),
        Command::Sidebar,
    ));
    items.push(item(
        "Action",
        "Show keyboard shortcuts".into(),
        Command::Shortcuts,
    ));
    items.push(item("Action", "Reload sessions".into(), Command::Refresh));
    recorder.sessions.with_untracked(|sessions| {
        for s in sessions.values().rev() {
            items.push(item(
                "Session",
                format!("Open session {} · #{}", s.name, s.id),
                Command::Session(s.id),
            ));
        }
    });
    recorder.events.with_untracked(|events| {
        let recent = events.values().rev().take(EVENT_LIMIT);
        for e in recent {
            let label = if e.snapshot_id.is_some()
                && matches!(e.kind, blackbox_core::EventKind::Snapshot)
            {
                format!("Checkpoint #{} · {}", e.id, time(e.created_at_ms))
            } else {
                format!(
                    "{} #{} · {} · {}",
                    event_type(e),
                    e.id,
                    summary(e),
                    time(e.created_at_ms)
                )
            };
            let group = if e.snapshot_id.is_some() {
                "Checkpoint"
            } else {
                "Event"
            };
            items.push(item(group, label, Command::Event(e.id)));
        }
    });
    for t in Theme::ALL {
        items.push(item(
            "Setting",
            format!("Theme: {}", t.label()),
            Command::Theme(t),
        ));
    }
    for a in Accent::ALL {
        items.push(item(
            "Setting",
            format!("Accent: {}", a.label()),
            Command::Accent(*a),
        ));
    }
    for d in Density::ALL {
        items.push(item(
            "Setting",
            format!("Density: {}", d.label()),
            Command::Density(*d),
        ));
    }
    for t in TextSize::ALL {
        items.push(item(
            "Setting",
            format!("Text size: {}", t.label()),
            Command::Text(*t),
        ));
    }
    for c in Clock::ALL {
        items.push(item(
            "Setting",
            format!("Times: {}", c.label()),
            Command::Clock(*c),
        ));
    }
    items
}

/// Whether a key press is typing into a field, which shortcuts must not take.
fn typing(event: &ev::KeyboardEvent) -> bool {
    event
        .target()
        .and_then(|t| t.dyn_into::<web_sys::HtmlElement>().ok())
        .is_some_and(|el| {
            matches!(el.tag_name().as_str(), "INPUT" | "TEXTAREA" | "SELECT")
                || el.is_content_editable()
        })
}

#[component]
pub fn Commands(recorder: Recorder) -> impl IntoView {
    let router = expect_context::<Router>();
    let prefs = expect_context::<Preferences>();
    let toasts = expect_context::<Toasts>();
    let open = RwSignal::new(false);
    let sheet = RwSignal::new(false);
    let query = RwSignal::new(String::new());
    let chosen = RwSignal::new(0usize);
    let list = RwSignal::new(Vec::<Item>::new());
    // The element focused before a dialog opened, focused again when it closes.
    let previous = StoredValue::new_local(None::<web_sys::HtmlElement>);
    let input = NodeRef::<leptos::html::Input>::new();
    let remember = move || {
        let active = document()
            .active_element()
            .and_then(|e| e.dyn_into::<web_sys::HtmlElement>().ok());
        previous.set_value(active);
    };
    let restore_focus = move || {
        if let Some(el) = previous.get_value() {
            let _ = el.focus();
        }
    };
    let show = move || {
        if open.get_untracked() {
            return;
        }
        remember();
        sheet.set(false);
        list.set(items(recorder));
        query.set(String::new());
        chosen.set(0);
        open.set(true);
    };
    let close = move || {
        open.set(false);
        restore_focus();
    };
    let request = expect_context::<OpenPalette>();
    Effect::new(move |seen: Option<u32>| {
        let now = request.0.get();
        if seen.is_some_and(|s| s != now) {
            show();
        }
        now
    });
    Effect::new(move |_| {
        if open.get()
            && let Some(input) = input.get()
        {
            let _ = input.focus();
        }
    });
    let results = Memo::new(move |_| {
        let q = query.get();
        list.with(|items| {
            palette::rank(
                &q,
                items
                    .iter()
                    .map(|i| format!("{} {}", i.label, i.group))
                    .collect::<Vec<_>>()
                    .iter()
                    .map(String::as_str),
                SHOWN,
            )
            .into_iter()
            .map(|i| items[i].clone())
            .collect::<Vec<_>>()
        })
    });
    let run = move |command: Command| {
        close();
        match command {
            Command::Go(page) => router.go(page),
            Command::Session(id) => recorder.select_session(id),
            Command::Event(id) => {
                recorder.cursor.set(Some(id));
                router.go(Page::Timeline);
            }
            Command::Checkpoint => spawn_local(async move {
                match take_checkpoint(recorder).await {
                    Ok(e) => toasts.show(format!("Checkpoint #{} taken", e.id), false),
                    Err(e) => toasts.show(format!("Checkpoint failed. {e}"), true),
                }
            }),
            Command::Follow => {
                recorder.cursor.set(None);
                router.go(Page::Timeline);
            }
            Command::Sidebar => prefs.sidebar_collapsed.update(|c| *c = !*c),
            Command::Shortcuts => {
                remember();
                sheet.set(true);
            }
            Command::Refresh => {
                recorder.refresh();
                toasts.show("Reloading sessions".into(), false);
            }
            Command::Theme(t) => prefs.theme.set(t),
            Command::Accent(a) => prefs.accent.set(a),
            Command::Density(d) => prefs.density.set(d),
            Command::Text(t) => prefs.text_size.set(t),
            Command::Clock(c) => prefs.clock.set(c),
        }
    };
    let on_key = move |event: ev::KeyboardEvent| {
        let count = results.with_untracked(Vec::len);
        match event.key().as_str() {
            "ArrowDown" if count > 0 => {
                event.prevent_default();
                chosen.update(|c| *c = (*c + 1) % count);
            }
            "ArrowUp" if count > 0 => {
                event.prevent_default();
                chosen.update(|c| *c = (*c + count - 1) % count);
            }
            "Enter" => {
                event.prevent_default();
                if let Some(item) =
                    results.with_untracked(|r| r.get(chosen.get_untracked()).cloned())
                {
                    run(item.command);
                }
            }
            "Escape" => {
                event.prevent_default();
                close();
            }
            "Tab" => event.prevent_default(),
            _ => {}
        }
    };
    // `g` waits briefly for a page key.
    let pending_go = StoredValue::new(false);
    let _ = window_event_listener(ev::keydown, move |event| {
        let key = event.key();
        if (event.ctrl_key() || event.meta_key()) && key.eq_ignore_ascii_case("k") {
            event.prevent_default();
            if open.get_untracked() {
                close()
            } else {
                show()
            }
            return;
        }
        if open.get_untracked()
            || event.ctrl_key()
            || event.meta_key()
            || event.alt_key()
            || typing(&event)
        {
            return;
        }
        if sheet.get_untracked() {
            if key == "Escape" || key == "?" {
                event.prevent_default();
                sheet.set(false);
                restore_focus();
            }
            return;
        }
        if pending_go.get_value() {
            pending_go.set_value(false);
            if let Some(page) = palette::go_key(&key) {
                event.prevent_default();
                router.go(page);
            }
            return;
        }
        match key.as_str() {
            "?" => {
                event.prevent_default();
                remember();
                sheet.set(true);
            }
            "[" => prefs.sidebar_collapsed.update(|c| *c = !*c),
            "g" => {
                pending_go.set_value(true);
                spawn_local(async move {
                    gloo_timers::future::TimeoutFuture::new(1500).await;
                    pending_go.set_value(false);
                });
            }
            _ => {}
        }
    });
    view! {
        <Show when=move || open.get()>
            <div class="overlay" on:click=move |_| close()>
                <div class="palette" role="dialog" aria-modal="true" aria-label="Command palette" on:click=|e| e.stop_propagation()>
                    <label class="palette-input"><Icon name="search"/><span class="sr-only">"Search commands"</span>
                        <input node_ref=input type="text" role="combobox" aria-expanded="true" aria-controls="palette-list" aria-autocomplete="list"
                            aria-activedescendant=move || format!("palette-option-{}", chosen.get())
                            placeholder="Go to a page, session, checkpoint or event, or change a setting"
                            prop:value=move || query.get() on:input=move |ev| { query.set(event_target_value(&ev)); chosen.set(0); }
                            on:keydown=on_key/>
                        <kbd>"Esc"</kbd></label>
                    <ul id="palette-list" role="listbox" aria-label="Commands">
                        {move || {
                            let items = results.get();
                            if items.is_empty() {
                                return view!{<li class="quiet" role="presentation">"Nothing matches"</li>}.into_any();
                            }
                            items.into_iter().enumerate().map(|(i, item)| {
                                let command = item.command.clone();
                                view!{<li id=format!("palette-option-{i}") role="option" aria-selected=move || (chosen.get() == i).to_string()
                                    class:chosen=move || chosen.get() == i
                                    on:mousemove=move |_| chosen.set(i) on:click=move |_| run(command.clone())>
                                    <span class="palette-label">{item.label}</span><span class="palette-group">{item.group}</span></li>}
                            }).collect_view().into_any()
                        }}
                    </ul>
                    <div class="palette-foot"><span><kbd>"↑"</kbd><kbd>"↓"</kbd>" to choose"</span><span><kbd>"Enter"</kbd>" to run"</span>
                        <span>"Nothing here restores or deletes"</span></div>
                </div>
            </div>
        </Show>
        <Show when=move || sheet.get()>
            <div class="overlay" on:click=move |_| { sheet.set(false); restore_focus(); }>
                <div class="palette sheet" role="dialog" aria-modal="true" aria-labelledby="shortcuts-title" on:click=|e| e.stop_propagation()>
                    <div class="panel-head"><div class="heading"><Icon name="keyboard"/><h2 id="shortcuts-title">"Keyboard shortcuts"</h2></div>
                        <button class="icon-button" aria-label="Close" autofocus on:click=move |_| { sheet.set(false); restore_focus(); }><Icon name="close"/></button></div>
                    <dl class="shortcuts">
                        {SHORTCUTS.iter().map(|(keys, what)| view!{<dt><kbd>{*keys}</kbd></dt><dd>{*what}</dd>}).collect_view()}
                        {GO_KEYS.iter().map(|(key, page)| view!{<dt><kbd>"g"</kbd>" "<kbd>{*key}</kbd></dt><dd>{format!("Go to {}", page.title())}</dd>}).collect_view()}
                    </dl>
                    <p class="note pad">"Shortcuts are off while you type in a field. None of them restores, deletes or changes recorded data."</p>
                </div>
            </div>
        </Show>
    }
}
