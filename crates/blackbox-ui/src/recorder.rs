use std::{collections::BTreeMap, pin::Pin, sync::Arc};

use blackbox_core::{Branch, Event, Session, WsMessage};
use futures_util::{Sink, StreamExt, future::poll_fn};
use gloo_net::{
    http::{Request, Response},
    websocket::{Message, State, futures::WebSocket},
};
use gloo_timers::future::TimeoutFuture;
use leptos::{prelude::*, task::spawn_local};
use serde::de::DeserializeOwned;

#[derive(Debug, thiserror::Error)]
pub enum ApiError {
    #[error("{0}")]
    Network(#[from] gloo_net::Error),
    #[error("HTTP {0} · {1}")]
    Http(u16, String),
}

pub async fn decode<T: DeserializeOwned>(response: Response) -> Result<T, ApiError> {
    if !response.ok() {
        let message = response
            .json::<serde_json::Value>()
            .await
            .ok()
            .and_then(|body| body.get("error")?.as_str().map(str::to_owned))
            .unwrap_or_else(|| response.status_text());
        return Err(ApiError::Http(response.status(), message));
    }
    Ok(response.json().await?)
}

pub async fn get<T: DeserializeOwned>(path: &str) -> Result<T, ApiError> {
    decode(Request::get(path).send().await?).await
}

pub use crate::filter::{Criteria, Kind as Filter};

#[derive(Clone, Copy)]
pub struct Recorder {
    pub sessions: RwSignal<BTreeMap<i64, Session>>,
    pub branches: RwSignal<BTreeMap<i64, Branch>>,
    pub events: RwSignal<BTreeMap<i64, Arc<Event>>>,
    pub session: RwSignal<Option<i64>>,
    pub branch: RwSignal<Option<i64>>,
    pub filter: RwSignal<Filter>,
    /// Search, provider, status, snapshot and time filters.
    pub criteria: RwSignal<Criteria>,
    /// None follows the newest visible event. Explicit selections stay pinned.
    pub cursor: RwSignal<Option<i64>>,
    pub connection: RwSignal<&'static str>,
    /// The API refused our credentials: the browser has no valid sign-in cookie.
    pub signed_out: RwSignal<bool>,
    pub sessions_error: RwSignal<Option<String>>,
    pub history_error: RwSignal<Option<String>>,
    pub loading: RwSignal<bool>,
    /// The session has events older than the oldest one loaded. Totals built
    /// from `events` then cover only part of it.
    pub older: RwSignal<bool>,
    pub older_busy: RwSignal<bool>,
    /// The session the proxy is recording into, once `/api/recorder` answers.
    pub recording: RwSignal<Option<i64>>,
    revision: RwSignal<u64>,
    pub visible: Memo<Vec<Arc<Event>>>,
    pub active: Memo<Option<Arc<Event>>>,
}

/// Events loaded at a time. Older ones load on request.
pub const HISTORY_PAGE: usize = 2000;

impl Recorder {
    pub fn new() -> Self {
        let events = RwSignal::new(BTreeMap::<i64, Arc<Event>>::new());
        let branch = RwSignal::new(None);
        let cursor = RwSignal::new(None);
        let filter = RwSignal::new(Filter::All);
        let criteria = RwSignal::new(Criteria::default());
        let visible = Memo::new(move |_| {
            let selected = branch.get();
            let kind = filter.get();
            criteria.with(|criteria| {
                events.with(|map| {
                    map.values()
                        .filter(|e| {
                            selected.is_none_or(|b| e.branch_id == b)
                                && kind.matches(e)
                                && criteria.matches(e, map)
                        })
                        .cloned()
                        .collect::<Vec<_>>()
                })
            })
        });
        let active = Memo::new(move |_| {
            let id = cursor.get();
            visible.with(|rows| {
                rows.iter()
                    .find(|e| Some(e.id) == id)
                    .or_else(|| rows.last())
                    .cloned()
            })
        });
        Self {
            sessions: RwSignal::new(BTreeMap::new()),
            branches: RwSignal::new(BTreeMap::new()),
            events,
            session: RwSignal::new(None),
            branch,
            cursor,
            filter,
            criteria,
            visible,
            active,
            connection: RwSignal::new("Connecting"),
            signed_out: RwSignal::new(false),
            sessions_error: RwSignal::new(None),
            history_error: RwSignal::new(None),
            loading: RwSignal::new(true),
            older: RwSignal::new(false),
            older_busy: RwSignal::new(false),
            recording: RwSignal::new(None),
            revision: RwSignal::new(0),
        }
    }

    pub fn refresh(self) {
        if let Some(id) = self.session.get_untracked() {
            self.load_history(id);
        }
        spawn_local(async move {
            // Open the session being recorded, not merely the newest one. The
            // MCP-only server has no recorder, so fall back to the newest.
            if let Ok(status) = get::<blackbox_core::RecorderStatus>("/api/recorder").await {
                self.recording.set(Some(status.session_id));
            }
            match get::<Vec<Session>>("/api/sessions").await {
                Ok(sessions) => {
                    self.sessions_error.set(None);
                    self.signed_out.set(false);
                    // REST and WebSocket overlap. Merge their append-only rows by ID.
                    self.sessions
                        .update(|map| map.extend(sessions.into_iter().map(|s| (s.id, s))));
                    if self.session.get_untracked().is_none() {
                        let recording = self
                            .recording
                            .get_untracked()
                            .filter(|id| self.sessions.with_untracked(|map| map.contains_key(id)));
                        if let Some(id) = recording.or_else(|| {
                            self.sessions
                                .with_untracked(|map| map.keys().next_back().copied())
                        }) {
                            self.select_session(id);
                        } else {
                            self.loading.set(false);
                        }
                    }
                }
                Err(e) => {
                    self.signed_out.set(matches!(e, ApiError::Http(401, _)));
                    self.sessions_error
                        .set(Some(format!("Could not load sessions. {e}")));
                    if self.session.get_untracked().is_none() {
                        self.loading.set(false);
                    }
                }
            }
        });
    }

    pub fn select_session(self, id: i64) {
        if self.session.get_untracked() == Some(id) {
            return;
        }
        self.session.set(Some(id));
        self.filter.set(Filter::All);
        self.criteria.set(Criteria::default());
        self.branch.set(None);
        self.cursor.set(None);
        self.events.update(BTreeMap::clear);
        self.branches.update(BTreeMap::clear);
        self.older.set(false);
        self.load_history(id);
    }

    /// Load the page of events before the oldest one loaded.
    pub fn load_older(self) {
        let (Some(session), Some(before)) = (
            self.session.get_untracked(),
            self.events.with_untracked(|e| e.keys().next().copied()),
        ) else {
            return;
        };
        if self.older_busy.get_untracked() {
            return;
        }
        self.older_busy.set(true);
        let revision = self.revision.get_untracked();
        spawn_local(async move {
            let page = get::<Vec<Event>>(&format!(
                "/api/sessions/{session}/events?limit={HISTORY_PAGE}&before={before}"
            ))
            .await;
            // A session switch or reload since makes this page irrelevant.
            if revision == self.revision.get_untracked() {
                match page {
                    Ok(page) => {
                        self.older.set(page.len() == HISTORY_PAGE);
                        self.events.update(|map| {
                            map.extend(page.into_iter().map(|e| (e.id, Arc::new(e))))
                        });
                    }
                    Err(e) => self
                        .history_error
                        .set(Some(format!("Could not load older events. {e}"))),
                }
            }
            self.older_busy.set(false);
        });
    }

    fn load_history(self, session: i64) {
        self.revision.update(|n| *n += 1);
        let revision = self.revision.get_untracked();
        self.loading.set(true);
        self.history_error.set(None);
        spawn_local(async move {
            let base = format!("/api/sessions/{session}");
            let branches_url = format!("{base}/branches");
            let events_url = format!("{base}/events?limit={HISTORY_PAGE}");
            let result = futures_util::try_join!(
                get::<Vec<Branch>>(&branches_url),
                get::<Vec<Event>>(&events_url)
            );
            if revision != self.revision.get_untracked() {
                return;
            }
            match result {
                Ok((branches, events)) => {
                    // A full page may have older events before it. Ones loaded
                    // earlier with "load older" keep their own answer.
                    let first = events.first().map(|e| e.id);
                    let kept_older = self.events.with_untracked(|map| {
                        first.is_some_and(|f| map.keys().next().is_some_and(|&k| k < f))
                    });
                    if !kept_older {
                        self.older.set(events.len() == HISTORY_PAGE);
                    }
                    self.branches
                        .update(|map| map.extend(branches.into_iter().map(|b| (b.id, b))));
                    self.events
                        .update(|map| map.extend(events.into_iter().map(|e| (e.id, Arc::new(e)))));
                }
                Err(e) => self
                    .history_error
                    .set(Some(format!("Could not load recording. {e}"))),
            }
            self.loading.set(false);
        });
    }

    fn receive(self, message: WsMessage) {
        match message {
            WsMessage::SessionCreated(s) => {
                let id = s.id;
                // A new agent run is a new flow, even when this dashboard
                // is serving a different recorder session for the project.
                let follow_run = s.name.starts_with("Run · ");
                self.sessions.update(|map| {
                    map.insert(id, s);
                });
                if self.session.get_untracked().is_none() || follow_run {
                    self.select_session(id);
                }
            }
            WsMessage::BranchCreated(b) if Some(b.session_id) == self.session.get_untracked() => {
                let id = b.id;
                self.branches.update(|map| {
                    map.insert(id, b);
                });
            }
            WsMessage::EventLogged(e) => {
                // A resumed agent conversation is also a new active
                // flow, even if its session existed before this dashboard.
                if matches!(&e.kind, blackbox_core::EventKind::Activity { event, .. }
                    if matches!(event.as_str(), "PreInvocation" | "SessionStart" | "UserPromptSubmit" | "BeforeAgent"))
                    && Some(e.session_id) != self.session.get_untracked()
                {
                    self.select_session(e.session_id);
                }
                self.insert(e);
            }
            _ => {}
        }
    }

    pub fn insert(self, e: Event) {
        if Some(e.session_id) == self.session.get_untracked() {
            self.events.update(|map| {
                map.entry(e.id).or_insert_with(|| Arc::new(e));
            });
        }
    }

    pub async fn listen(self) {
        let location = window().location();
        let scheme = if location.protocol().as_deref() == Ok("https:") {
            "wss"
        } else {
            "ws"
        };
        let url = format!("{scheme}://{}/ws", location.host().unwrap_or_default());
        let mut delay = 500;
        loop {
            if let Ok(mut socket) = WebSocket::open(&url) {
                let ready = poll_fn(|cx| Pin::new(&mut socket).poll_ready(cx)).await;
                if ready.is_ok() && matches!(socket.state(), State::Open) {
                    delay = 500;
                    self.connection.set("Live");
                    self.refresh(); // Repair any gap between connections.
                    while let Some(Ok(Message::Text(text))) = socket.next().await {
                        match serde_json::from_str(&text) {
                            Ok(message) => self.receive(message),
                            Err(_) => break, // Reconnect and reconcile from REST.
                        }
                    }
                }
            }
            self.connection.set("Reconnecting");
            TimeoutFuture::new(delay).await;
            delay = (delay * 2).min(8000);
        }
    }
}
