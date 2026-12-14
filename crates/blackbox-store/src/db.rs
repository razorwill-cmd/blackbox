use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    time::Duration,
};
use tokio::sync::broadcast;

use blackbox_core::{
    Branch, Event, EventKind, HttpMetadata, PRE_REWIND_SAFETY, RecorderMode, RunCapabilities,
    RunOutcome, RunRecord, Session, SessionStats, SnapshotManifest, SnapshotRecord, StorageStats,
    UsageBucket, UsageGroup, UsageStats, UsageTotals, WsMessage, bucket_size, expects_usage,
};
use sqlx::{
    Row, SqlitePool,
    sqlite::{SqliteConnectOptions, SqliteJournalMode, SqliteRow, SqliteSynchronous},
    types::Json,
};

use crate::{Error, Result, checked_dir, exclusive_lock, state_dir};

/// Lightweight post-commit notifications shared by all clones of this store.
#[derive(Clone, Debug)]
pub enum StoreChange {
    SessionCreated(Session),
    BranchCreated(Branch),
    EventLogged { session_id: i64, event_id: i64 },
}

#[derive(Clone)]
pub struct Store {
    pool: SqlitePool,
    root: PathBuf,
    changes: broadcast::Sender<StoreChange>,
}

impl Store {
    pub async fn open(root: impl AsRef<Path>) -> Result<Self> {
        Self::connect(root.as_ref().to_owned(), true).await
    }

    /// Open a recording without creating a project store or an empty database.
    pub async fn open_existing(root: impl AsRef<Path>) -> Result<Self> {
        Self::connect(root.as_ref().to_owned(), false).await
    }

    async fn connect(root: PathBuf, create: bool) -> Result<Self> {
        let dir = tokio::task::spawn_blocking(move || {
            if create {
                state_dir(&root)
            } else {
                checked_dir(root.canonicalize()?.join(".blackbox"))
            }
        })
        .await??;
        // SQLite's SQLx migration lock is a no-op. Serialize startup across processes.
        let _schema_lock = exclusive_lock(dir.join("schema.lock")).await?;
        let options = SqliteConnectOptions::new()
            .filename(dir.join("history.sqlite3"))
            .create_if_missing(create)
            .foreign_keys(true)
            .journal_mode(SqliteJournalMode::Wal)
            .synchronous(SqliteSynchronous::Full)
            .busy_timeout(Duration::from_secs(10));
        let pool = SqlitePool::connect_with(options).await?;
        sqlx::migrate!("../../migrations").run(&pool).await?;
        Ok(Self {
            pool,
            root: dir
                .parent()
                .expect("state directory has a project parent")
                .into(),
            changes: broadcast::Sender::new(256),
        })
    }

    pub fn project_root(&self) -> &Path {
        &self.root
    }

    pub fn subscribe(&self) -> broadcast::Receiver<StoreChange> {
        self.changes.subscribe()
    }

    pub async fn live_cursor(&self) -> Result<i64> {
        Ok(
            sqlx::query_scalar("SELECT COALESCE(MAX(sequence), 0) FROM live_changes")
                .fetch_one(&self.pool)
                .await?,
        )
    }

    /// Fetch one committed change from any writer, without copying event bodies into the journal.
    pub async fn next_live_change(&self, after: i64) -> Result<Option<(i64, WsMessage)>> {
        Ok(sqlx::query(
            "SELECT l.sequence, l.session, l.branch,
                    COALESCE(s.id, b.id, e.id) AS id, COALESCE(s.name, b.name) AS name,
                    COALESCE(s.created_at_ms, e.created_at_ms) AS created_at_ms,
                    COALESCE(b.session_id, e.session_id) AS session_id, b.fork_event_id,
                    e.branch_id, e.kind, e.snapshot_id, e.http
             FROM live_changes l
             LEFT JOIN sessions s ON s.id = l.session
             LEFT JOIN branches b ON b.id = l.branch
             LEFT JOIN events e ON e.id = l.event
             WHERE l.sequence > ? ORDER BY l.sequence LIMIT 1",
        )
        .bind(after)
        .try_map(|row: SqliteRow| {
            let seq = row.try_get("sequence")?;
            let message = if row.try_get::<Option<i64>, _>("session")?.is_some() {
                WsMessage::SessionCreated(session_row(row)?)
            } else if row.try_get::<Option<i64>, _>("branch")?.is_some() {
                WsMessage::BranchCreated(branch_row(row)?)
            } else {
                WsMessage::EventLogged(event_row(row)?)
            };
            Ok((seq, message))
        })
        .fetch_optional(&self.pool)
        .await?)
    }

    pub async fn session(&self, id: i64) -> Result<Session> {
        Ok(sqlx::query("SELECT * FROM sessions WHERE id = ?")
            .bind(id)
            .try_map(session_row)
            .fetch_one(&self.pool)
            .await?)
    }

    pub async fn event(&self, session_id: i64, event_id: i64) -> Result<Event> {
        Ok(
            sqlx::query("SELECT * FROM events WHERE session_id = ? AND id = ?")
                .bind(session_id)
                .bind(event_id)
                .try_map(event_row)
                .fetch_one(&self.pool)
                .await?,
        )
    }

    pub async fn event_snapshot_id(
        &self,
        session_id: i64,
        event_id: i64,
    ) -> Result<Option<String>> {
        Ok(
            sqlx::query_scalar("SELECT snapshot_id FROM events WHERE session_id = ? AND id = ?")
                .bind(session_id)
                .bind(event_id)
                .fetch_one(&self.pool)
                .await?,
        )
    }

    /// Restore the snapshot linked to this event in this project's history.
    pub async fn rewind(&self, session_id: i64, event_id: i64) -> Result<String> {
        Ok(self.rewind_with_safety(session_id, event_id).await?.0)
    }

    pub async fn rewind_with_safety(
        &self,
        session_id: i64,
        event_id: i64,
    ) -> Result<(String, SnapshotRecord)> {
        let id = self
            .event_snapshot_id(session_id, event_id)
            .await?
            .ok_or(Error::NoSnapshot {
                session_id,
                event_id,
            })?;
        let manifest = self.load_snapshot(&id).await?;
        let safety = self.restore_workspace(&manifest, None).await?;
        Ok((id, safety))
    }

    /// The baseline for a content address is its first recorded occurrence's
    /// preceding snapshot on that branch, or its fork point on a new branch.
    pub async fn previous_snapshot(&self, id: &str) -> Result<Option<String>> {
        Ok(sqlx::query_scalar(
            "WITH target AS (SELECT id, branch_id FROM events WHERE snapshot_id = ? ORDER BY id LIMIT 1)
             SELECT snapshot_id FROM events, target
             WHERE events.snapshot_id IS NOT NULL AND
               ((events.branch_id = target.branch_id AND events.id < target.id) OR
                 events.id = (SELECT fork_event_id FROM branches WHERE id = target.branch_id))
             ORDER BY events.id DESC LIMIT 1"
        ).bind(id).fetch_optional(&self.pool).await?)
    }

    /// A new session and its main branch become visible together.
    pub async fn create_session(&self, name: &str) -> Result<(Session, Branch)> {
        let mut tx = self.pool.begin().await?;
        let session = sqlx::query("INSERT INTO sessions(name) VALUES (?) RETURNING *")
            .bind(name)
            .try_map(session_row)
            .fetch_one(&mut *tx)
            .await?;
        let branch =
            sqlx::query("INSERT INTO branches(session_id, name) VALUES (?, 'main') RETURNING *")
                .bind(session.id)
                .try_map(branch_row)
                .fetch_one(&mut *tx)
                .await?;
        tx.commit().await?;
        let _ = self
            .changes
            .send(StoreChange::SessionCreated(session.clone()));
        let _ = self
            .changes
            .send(StoreChange::BranchCreated(branch.clone()));
        Ok((session, branch))
    }

    pub async fn sessions(&self) -> Result<Vec<Session>> {
        Ok(sqlx::query("SELECT * FROM sessions ORDER BY id")
            .try_map(session_row)
            .fetch_all(&self.pool)
            .await?)
    }

    pub async fn branches(&self, session_id: i64) -> Result<Vec<Branch>> {
        Ok(
            sqlx::query("SELECT * FROM branches WHERE session_id = ? ORDER BY id")
                .bind(session_id)
                .try_map(branch_row)
                .fetch_all(&self.pool)
                .await?,
        )
    }

    pub async fn rename_session(&self, id: i64, name: &str) -> Result<Session> {
        Ok(
            sqlx::query("UPDATE sessions SET name = ? WHERE id = ? RETURNING *")
                .bind(name)
                .bind(id)
                .try_map(session_row)
                .fetch_one(&self.pool)
                .await?,
        )
    }

    pub async fn delete_session(&self, id: i64) -> Result<()> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        sqlx::query("UPDATE branches SET fork_event_id = NULL WHERE session_id = ?")
            .bind(id)
            .execute(&mut *tx)
            .await?;
        sqlx::query("DELETE FROM events WHERE session_id = ?")
            .bind(id)
            .execute(&mut *tx)
            .await?;
        sqlx::query("DELETE FROM branches WHERE session_id = ?")
            .bind(id)
            .execute(&mut *tx)
            .await?;
        sqlx::query("DELETE FROM sessions WHERE id = ? RETURNING id")
            .bind(id)
            .fetch_one(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(())
    }

    pub async fn create_branch(
        &self,
        session_id: i64,
        name: &str,
        fork_event_id: Option<i64>,
    ) -> Result<Branch> {
        let branch = sqlx::query(
            "INSERT INTO branches(session_id,name,fork_event_id) VALUES (?,?,?) RETURNING *",
        )
        .bind(session_id)
        .bind(name)
        .bind(fork_event_id)
        .try_map(branch_row)
        .fetch_one(&self.pool)
        .await?;
        let _ = self
            .changes
            .send(StoreChange::BranchCreated(branch.clone()));
        Ok(branch)
    }

    pub async fn branch(&self, session_id: i64, id: i64) -> Result<Branch> {
        Ok(
            sqlx::query("SELECT * FROM branches WHERE session_id = ? AND id = ?")
                .bind(session_id)
                .bind(id)
                .try_map(branch_row)
                .fetch_one(&self.pool)
                .await?,
        )
    }

    pub async fn rename_branch(&self, session_id: i64, id: i64, name: &str) -> Result<Branch> {
        Ok(
            sqlx::query("UPDATE branches SET name = ? WHERE session_id = ? AND id = ? RETURNING *")
                .bind(name)
                .bind(session_id)
                .bind(id)
                .try_map(branch_row)
                .fetch_one(&self.pool)
                .await?,
        )
    }

    /// Remove the branch and its events atomically. Foreign keys protect fork points still in use.
    pub async fn delete_branch(&self, session_id: i64, id: i64) -> Result<()> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        sqlx::query("DELETE FROM events WHERE session_id = ? AND branch_id = ?")
            .bind(session_id)
            .bind(id)
            .execute(&mut *tx)
            .await?;
        sqlx::query("DELETE FROM branches WHERE session_id = ? AND id = ? RETURNING id")
            .bind(session_id)
            .bind(id)
            .fetch_one(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(())
    }

    pub async fn update_event(
        &self,
        session_id: i64,
        id: i64,
        kind: EventKind,
        snapshot_id: Option<&str>,
    ) -> Result<Event> {
        Ok(sqlx::query("UPDATE events SET kind = ?, snapshot_id = ? WHERE session_id = ? AND id = ? RETURNING *")
            .bind(Json(kind)).bind(snapshot_id).bind(session_id).bind(id).try_map(event_row).fetch_one(&self.pool).await?)
    }

    pub async fn delete_event(&self, session_id: i64, id: i64) -> Result<()> {
        sqlx::query("DELETE FROM events WHERE session_id = ? AND id = ? RETURNING id")
            .bind(session_id)
            .bind(id)
            .fetch_one(&self.pool)
            .await?;
        Ok(())
    }

    pub async fn log_event(
        &self,
        session_id: i64,
        branch_id: i64,
        kind: EventKind,
        snapshot_id: Option<&str>,
    ) -> Result<Event> {
        let event = sqlx::query("INSERT INTO events(session_id, branch_id, kind, snapshot_id) VALUES (?, ?, ?, ?) RETURNING *")
            .bind(session_id).bind(branch_id).bind(Json(kind)).bind(snapshot_id)
            .try_map(event_row).fetch_one(&self.pool).await?;
        let _ = self.changes.send(StoreChange::EventLogged {
            session_id,
            event_id: event.id,
        });
        Ok(event)
    }

    /// Append a completed HTTP capture. Large bodies are serialized off the
    /// async executor and only the new row ID is read back from SQLite.
    pub async fn log_http_event(
        &self,
        session_id: i64,
        branch_id: i64,
        kind: EventKind,
        http: HttpMetadata,
    ) -> Result<i64> {
        self.log_http_event_with_snapshot(session_id, branch_id, kind, http, None)
            .await
    }

    pub async fn log_http_event_with_snapshot(
        &self,
        session_id: i64,
        branch_id: i64,
        kind: EventKind,
        http: HttpMetadata,
        snapshot_id: Option<&str>,
    ) -> Result<i64> {
        let encoded = tokio::task::spawn_blocking(move || serde_json::to_string(&kind)).await??;
        let id = sqlx::query_scalar("INSERT INTO events(session_id, branch_id, kind, http, snapshot_id) VALUES (?, ?, ?, ?, ?) RETURNING id")
            .bind(session_id).bind(branch_id).bind(encoded).bind(Json(http)).bind(snapshot_id)
            .fetch_one(&self.pool).await?;
        let _ = self.changes.send(StoreChange::EventLogged {
            session_id,
            event_id: id,
        });
        Ok(id)
    }

    /// Per-session totals. Only small fields are extracted in SQL, so no
    /// request or response body leaves the database.
    /// Request and response totals by provider, model and time for one
    /// session, or all sessions when `session` is None. Reads no bodies.
    pub async fn usage_stats(&self, session: Option<i64>) -> Result<UsageStats> {
        let rows = sqlx::query(
            "SELECT id, created_at_ms,
                    json_extract(kind, '$.type') AS kind,
                    json_extract(kind, '$.provider') AS provider,
                    CASE WHEN json_type(kind, '$.body.model') = 'text'
                         THEN json_extract(kind, '$.body.model') END AS model,
                    json_extract(kind, '$.request_id') AS request_id,
                    json_extract(kind, '$.status') AS status,
                    json_type(kind, '$.usage') = 'object' AS has_usage,
                    json_extract(kind, '$.usage.input_tokens') AS input_tokens,
                    json_extract(kind, '$.usage.output_tokens') AS output_tokens,
                    json_extract(kind, '$.usage.cost_usd_micros') AS cost,
                    json_extract(kind, '$.usage.cache_read_tokens') AS cache_read,
                    json_extract(kind, '$.usage.cache_write_tokens') AS cache_write,
                    json_type(kind, '$.body.omitted') = 'text' AS omitted,
                    json_extract(http, '$.method') AS method,
                    json_extract(http, '$.path_and_query') AS path,
                    json_extract(http, '$.complete') AS complete
             FROM events
             WHERE json_extract(kind, '$.type') IN ('request', 'response')
               AND (?1 IS NULL OR session_id = ?1)
             ORDER BY id",
        )
        .bind(session)
        .fetch_all(&self.pool)
        .await?;
        // A response belongs to its request's provider and model.
        let mut origins: BTreeMap<i64, (String, Option<String>)> = BTreeMap::new();
        let mut parsed = Vec::with_capacity(rows.len());
        for row in &rows {
            let id: i64 = row.try_get("id")?;
            let at: i64 = row.try_get("created_at_ms")?;
            let kind: Option<String> = row.try_get("kind")?;
            let is_request = kind.as_deref() == Some("request");
            let key = if is_request {
                let provider: Option<String> = row.try_get("provider")?;
                let model: Option<String> = row.try_get("model")?;
                let path: Option<String> = row.try_get("path")?;
                let model = model.or_else(|| {
                    if provider.as_deref() != Some("gemini") {
                        return None;
                    }
                    let path = path.as_deref()?.split('?').next()?;
                    let name = path.split("/models/").nth(1)?.split(':').next()?;
                    (!name.is_empty()).then(|| name.to_owned())
                });
                let key = (
                    provider.unwrap_or_else(|| "unknown".into()),
                    model.filter(|m| !m.is_empty() && m.chars().count() <= 200),
                );
                origins.insert(id, key.clone());
                key
            } else {
                let request: Option<i64> = row.try_get("request_id")?;
                request
                    .and_then(|r| origins.get(&r).cloned())
                    .unwrap_or_else(|| ("unknown".into(), None))
            };
            let count = |name: &str| -> sqlx::Result<Option<u64>> {
                Ok(row
                    .try_get::<Option<i64>, _>(name)?
                    .map(|v| v.max(0) as u64))
            };
            let mut delta = UsageTotals::default();
            let complete: Option<i64> = row.try_get("complete")?;
            let omitted: Option<i64> = row.try_get("omitted")?;
            delta.interrupted = u64::from(complete == Some(0));
            delta.omitted = u64::from(omitted == Some(1));
            if is_request {
                delta.requests = 1;
            } else {
                delta.responses = 1;
                let status = count("status")?
                    .and_then(|s| u16::try_from(s).ok())
                    .unwrap_or(0);
                delta.failed = u64::from(status >= 400);
                let method: Option<String> = row.try_get("method")?;
                let path: Option<String> = row.try_get("path")?;
                if let (Some(method), Some(path)) = (method, path) {
                    delta.usage_expected = u64::from(expects_usage(&method, &path, status));
                }
                if row.try_get::<Option<i64>, _>("has_usage")? == Some(1) {
                    delta.usage_reported = 1;
                    delta.input_tokens = count("input_tokens")?.unwrap_or(0);
                    delta.output_tokens = count("output_tokens")?.unwrap_or(0);
                    let (read, write) = (count("cache_read")?, count("cache_write")?);
                    if read.is_some() || write.is_some() {
                        delta.cache_reported = 1;
                        delta.cache_read_tokens = read.unwrap_or(0);
                        delta.cache_write_tokens = write.unwrap_or(0);
                    }
                    if let Some(cost) = count("cost")? {
                        delta.priced = 1;
                        delta.cost_usd_micros = cost;
                    }
                }
            }
            parsed.push((at, key, delta));
        }
        let mut stats = UsageStats {
            session_id: session,
            ..Default::default()
        };
        let mut groups: BTreeMap<(String, Option<String>), UsageTotals> = BTreeMap::new();
        let (first, last) = (
            parsed.iter().map(|p| p.0).min(),
            parsed.iter().map(|p| p.0).max(),
        );
        let (start, width) = match (first, last) {
            (Some(first), Some(last)) => {
                let width = bucket_size(last.saturating_sub(first));
                (first.div_euclid(width) * width, width)
            }
            _ => (0, bucket_size(0)),
        };
        stats.bucket_ms = width;
        if let Some(last) = last {
            let count = (last.div_euclid(width) * width - start) / width + 1;
            stats.buckets = (0..count)
                .map(|i| UsageBucket {
                    start_ms: start + i * width,
                    totals: UsageTotals::default(),
                })
                .collect();
        }
        for (at, key, delta) in parsed {
            add(&mut stats.total, &delta);
            add(groups.entry(key).or_default(), &delta);
            let index = ((at - start) / width) as usize;
            if let Some(bucket) = stats.buckets.get_mut(index) {
                add(&mut bucket.totals, &delta);
            }
        }
        stats.groups = groups
            .into_iter()
            .map(|((provider, model), totals)| UsageGroup {
                provider,
                model,
                totals,
            })
            .collect();
        // Busiest first, then by name, for a stable order.
        stats.groups.sort_by(|a, b| {
            (b.totals.requests + b.totals.responses)
                .cmp(&(a.totals.requests + a.totals.responses))
                .then_with(|| (&a.provider, &a.model).cmp(&(&b.provider, &b.model)))
        });
        Ok(stats)
    }

    pub async fn session_stats(&self) -> Result<Vec<SessionStats>> {
        let mut stats: BTreeMap<i64, SessionStats> = sqlx::query(
            "SELECT s.id, (SELECT COUNT(*) FROM branches b WHERE b.session_id = s.id) AS branches
             FROM sessions s ORDER BY s.id",
        )
        .try_map(|row: SqliteRow| {
            let id: i64 = row.try_get("id")?;
            let branches: i64 = row.try_get("branches")?;
            Ok((
                id,
                SessionStats {
                    session_id: id,
                    branches: branches as u64,
                    ..Default::default()
                },
            ))
        })
        .fetch_all(&self.pool)
        .await?
        .into_iter()
        .collect();
        let rows = sqlx::query(
            "SELECT session_id, created_at_ms,
                    json_extract(kind, '$.type') AS kind,
                    json_extract(kind, '$.status') AS status,
                    json_extract(kind, '$.usage.input_tokens') AS input_tokens,
                    json_extract(kind, '$.usage.output_tokens') AS output_tokens,
                    json_extract(kind, '$.usage.cost_usd_micros') AS cost,
                    json_type(kind, '$.usage') = 'object' AS has_usage,
                    json_type(kind, '$.body.omitted') IS NOT NULL AS omitted,
                    json_extract(http, '$.method') AS method,
                    json_extract(http, '$.path_and_query') AS path,
                    json_extract(http, '$.complete') AS complete
             FROM events ORDER BY id",
        )
        .fetch_all(&self.pool)
        .await?;
        for row in rows {
            let session: i64 = row.try_get("session_id")?;
            let Some(entry) = stats.get_mut(&session) else {
                continue;
            };
            entry.events += 1;
            let at: i64 = row.try_get("created_at_ms")?;
            entry.last_event_ms = Some(entry.last_event_ms.map_or(at, |last| last.max(at)));
            let complete: Option<i64> = row.try_get("complete")?;
            let omitted: Option<i64> = row.try_get("omitted")?;
            if complete == Some(0) || omitted == Some(1) {
                entry.incomplete += 1;
            }
            let kind: Option<String> = row.try_get("kind")?;
            match kind.as_deref() {
                Some("request") => entry.requests += 1,
                Some("snapshot") => entry.checkpoints += 1,
                Some("response") => {
                    entry.responses += 1;
                    let status: Option<i64> = row.try_get("status")?;
                    let status = status.and_then(|s| u16::try_from(s).ok()).unwrap_or(0);
                    if status >= 400 {
                        entry.failed_responses += 1;
                    }
                    let method: Option<String> = row.try_get("method")?;
                    let path: Option<String> = row.try_get("path")?;
                    if let (Some(method), Some(path)) = (method, path)
                        && expects_usage(&method, &path, status)
                    {
                        entry.usage_expected += 1;
                    }
                    let has_usage: Option<i64> = row.try_get("has_usage")?;
                    if has_usage == Some(1) {
                        entry.usage_reported += 1;
                        let count = |name: &str| -> sqlx::Result<u64> {
                            Ok(row.try_get::<Option<i64>, _>(name)?.unwrap_or(0).max(0) as u64)
                        };
                        entry.input_tokens =
                            entry.input_tokens.saturating_add(count("input_tokens")?);
                        entry.output_tokens =
                            entry.output_tokens.saturating_add(count("output_tokens")?);
                        if let Some(cost) = row.try_get::<Option<i64>, _>("cost")? {
                            entry.priced += 1;
                            entry.cost_usd_micros =
                                entry.cost_usd_micros.saturating_add(cost.max(0) as u64);
                        }
                    }
                }
                _ => {}
            }
        }
        Ok(stats.into_values().collect())
    }

    pub async fn events(&self, session_id: i64) -> Result<Vec<Event>> {
        Ok(
            sqlx::query("SELECT * FROM events WHERE session_id = ? ORDER BY id")
                .bind(session_id)
                .try_map(event_row)
                .fetch_all(&self.pool)
                .await?,
        )
    }

    /// At most `limit` of the session's events, oldest first: the newest
    /// ones, or with `before` the newest ones older than event `before`.
    pub async fn events_page(
        &self,
        session_id: i64,
        before: Option<i64>,
        limit: u32,
    ) -> Result<Vec<Event>> {
        let mut page = sqlx::query(
            "SELECT * FROM events WHERE session_id = ?1 AND (?2 IS NULL OR id < ?2) \
             ORDER BY id DESC LIMIT ?3",
        )
        .bind(session_id)
        .bind(before)
        .bind(limit)
        .try_map(event_row)
        .fetch_all(&self.pool)
        .await?;
        page.reverse();
        Ok(page)
    }

    pub async fn save_snapshot(&self, manifest: &SnapshotManifest) -> Result<String> {
        Ok(self
            .record_capture(manifest, "checkpoint")
            .await?
            .snapshot_id)
    }

    pub(crate) async fn record_capture(
        &self,
        manifest: &SnapshotManifest,
        label: &str,
    ) -> Result<SnapshotRecord> {
        let mut tx = self.pool.begin().await?;
        let record = insert_capture(&mut tx, manifest, label).await?;
        tx.commit().await?;
        Ok(record)
    }

    pub(crate) async fn record_checkpoint(
        &self,
        manifest: &SnapshotManifest,
        session_id: i64,
        branch_id: i64,
        label: &str,
    ) -> Result<(SnapshotRecord, Event)> {
        let mut tx = self.pool.begin().await?;
        let record = insert_capture(&mut tx, manifest, label).await?;
        let event = sqlx::query("INSERT INTO events(session_id, branch_id, kind, snapshot_id) VALUES (?, ?, ?, ?) RETURNING *")
            .bind(session_id).bind(branch_id).bind(Json(EventKind::Snapshot)).bind(&record.snapshot_id)
            .try_map(event_row).fetch_one(&mut *tx).await?;
        tx.commit().await?;
        let _ = self.changes.send(StoreChange::EventLogged {
            session_id,
            event_id: event.id,
        });
        Ok((record, event))
    }

    /// Capture counts for [`Store::storage_stats`]; file sizes are filled in there.
    pub(crate) async fn capture_counts(&self) -> Result<StorageStats> {
        let (snapshots, captures, safety, timeline, oldest): (i64, i64, i64, i64, Option<i64>) =
            sqlx::query_as(
                "SELECT (SELECT COUNT(*) FROM snapshots),
                        (SELECT COUNT(*) FROM snapshot_history),
                        (SELECT COUNT(*) FROM snapshot_history WHERE label = ?),
                        (SELECT COUNT(DISTINCT snapshot_id) FROM events WHERE snapshot_id IS NOT NULL),
                        (SELECT MIN(created_at_ms) FROM snapshot_history)",
            )
            .bind(PRE_REWIND_SAFETY)
            .fetch_one(&self.pool)
            .await?;
        Ok(StorageStats {
            snapshots: snapshots as u64,
            captures: captures as u64,
            safety_captures: safety as u64,
            timeline_snapshots: timeline as u64,
            oldest_capture_ms: oldest,
            ..StorageStats::default()
        })
    }

    /// The snapshot exclusions in effect for this project.
    pub async fn exclusion_status(&self) -> Result<blackbox_core::ExclusionStatus> {
        let root = self.project_root().to_owned();
        Ok(tokio::task::spawn_blocking(move || crate::exclude::status(&root)).await?)
    }

    pub async fn recent_captures(&self, limit: u32) -> Result<Vec<SnapshotRecord>> {
        self.captures_page(None, None, limit).await
    }

    /// Captures newest first, at most `limit`: only those with `label` when
    /// given, and only those older than capture `before` when given, so a
    /// caller can page back through the whole history.
    pub async fn captures_page(
        &self,
        label: Option<&str>,
        before: Option<i64>,
        limit: u32,
    ) -> Result<Vec<SnapshotRecord>> {
        Ok(sqlx::query(
            "SELECT * FROM snapshot_history WHERE (?1 IS NULL OR label = ?1) \
             AND (?2 IS NULL OR id < ?2) ORDER BY id DESC LIMIT ?3",
        )
        .bind(label)
        .bind(before)
        .bind(limit)
        .try_map(record_row)
        .fetch_all(&self.pool)
        .await?)
    }

    pub async fn snapshot_history(&self) -> Result<Vec<SnapshotRecord>> {
        Ok(sqlx::query("SELECT * FROM snapshot_history ORDER BY id")
            .try_map(record_row)
            .fetch_all(&self.pool)
            .await?)
    }

    /// Forget captures recorded before `cutoff_ms` that no timeline event uses, then
    /// drop manifests nothing references. Returns the removal counts and every blob
    /// hash the remaining manifests need. A dry run rolls the deletions back.
    pub(crate) async fn prune_snapshots(
        &self,
        cutoff_ms: Option<i64>,
        dry_run: bool,
    ) -> Result<(u64, u64, std::collections::HashSet<String>)> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let captures = match cutoff_ms {
            Some(cutoff) => sqlx::query(
                "DELETE FROM snapshot_history WHERE created_at_ms < ? AND snapshot_id NOT IN
                   (SELECT snapshot_id FROM events WHERE snapshot_id IS NOT NULL)",
            )
            .bind(cutoff)
            .execute(&mut *tx)
            .await?
            .rows_affected(),
            None => 0,
        };
        let snapshots = sqlx::query(
            "DELETE FROM snapshots WHERE
               id NOT IN (SELECT snapshot_id FROM events WHERE snapshot_id IS NOT NULL) AND
               id NOT IN (SELECT snapshot_id FROM snapshot_history)",
        )
        .execute(&mut *tx)
        .await?
        .rows_affected();
        let manifests: Vec<Json<SnapshotManifest>> =
            sqlx::query_scalar("SELECT manifest FROM snapshots")
                .fetch_all(&mut *tx)
                .await?;
        let reachable = manifests
            .into_iter()
            .flat_map(|Json(m)| m.entries.into_values())
            .filter_map(|entry| match entry {
                blackbox_core::SnapshotEntry::File { hash, .. } => Some(hash),
                _ => None,
            })
            .collect();
        if dry_run {
            tx.rollback().await?;
        } else {
            tx.commit().await?;
        }
        Ok((captures, snapshots, reachable))
    }

    /// Resolve a full snapshot hash or a unique prefix of at least 4 hex characters.
    pub async fn resolve_snapshot(&self, id: &str) -> Result<String> {
        let prefix = id.trim().to_ascii_lowercase();
        if !(4..=64).contains(&prefix.len()) || !prefix.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(Error::Invalid(format!(
                "snapshot ID must be 4 to 64 hex characters: {id:?}"
            )));
        }
        // Hashes are lowercase hex, so every match sorts below the prefix followed by 'g'.
        let ids: Vec<String> = sqlx::query_scalar(
            "SELECT id FROM snapshots WHERE id >= ?1 AND id < ?1 || 'g' ORDER BY id LIMIT 2",
        )
        .bind(&prefix)
        .fetch_all(&self.pool)
        .await?;
        match <[String; 1]>::try_from(ids) {
            Ok([id]) => Ok(id),
            Err(ids) if ids.is_empty() => Err(Error::UnknownSnapshot(prefix)),
            Err(_) => Err(Error::AmbiguousSnapshot(prefix)),
        }
    }

    pub async fn load_snapshot(&self, id: &str) -> Result<SnapshotManifest> {
        let Json(manifest) = sqlx::query_scalar("SELECT manifest FROM snapshots WHERE id = ?")
            .bind(id)
            .fetch_one(&self.pool)
            .await?;
        Ok(manifest)
    }
}

async fn insert_capture(
    conn: &mut sqlx::SqliteConnection,
    manifest: &SnapshotManifest,
    label: &str,
) -> Result<SnapshotRecord> {
    let encoded = serde_json::to_string(manifest)?;
    let id = blake3::hash(encoded.as_bytes()).to_hex().to_string();
    sqlx::query("INSERT INTO snapshots(id, manifest) VALUES (?, ?) ON CONFLICT(id) DO NOTHING")
        .bind(&id)
        .bind(encoded)
        .execute(&mut *conn)
        .await?;
    let record =
        sqlx::query("INSERT INTO snapshot_history(snapshot_id,label) VALUES (?,?) RETURNING *")
            .bind(id)
            .bind(label)
            .try_map(record_row)
            .fetch_one(&mut *conn)
            .await?;
    Ok(record)
}

/// What `blackbox run` knows before it launches the agent.
#[derive(Clone, Debug)]
pub struct NewRun<'a> {
    pub uid: &'a str,
    pub session_id: i64,
    pub recorder: RecorderMode,
    pub adapter: &'a str,
    pub program: &'a str,
    pub argument_count: u32,
    pub capabilities: &'a RunCapabilities,
    pub checkpoint_event_id: Option<i64>,
}

impl Store {
    pub async fn insert_run(&self, run: NewRun<'_>) -> Result<RunRecord> {
        let recorder = match run.recorder {
            RecorderMode::Owned => "owned",
            RecorderMode::Attached => "attached",
        };
        Ok(sqlx::query(
            "INSERT INTO runs(uid, session_id, recorder, adapter, program, argument_count, \
             capabilities, checkpoint_event_id) VALUES (?, ?, ?, ?, ?, ?, ?, ?) RETURNING *",
        )
        .bind(run.uid)
        .bind(run.session_id)
        .bind(recorder)
        .bind(run.adapter)
        .bind(run.program)
        .bind(run.argument_count)
        .bind(Json(run.capabilities))
        .bind(run.checkpoint_event_id)
        .try_map(run_row)
        .fetch_one(&self.pool)
        .await?)
    }

    pub async fn set_run_pid(&self, id: i64, pid: u32) -> Result<()> {
        sqlx::query("UPDATE runs SET pid = ? WHERE id = ?")
            .bind(pid)
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// Record how the run ended. Only the first end is kept.
    pub async fn finish_run(
        &self,
        id: i64,
        outcome: RunOutcome,
        exit_code: Option<i32>,
        signal: Option<i32>,
    ) -> Result<RunRecord> {
        let outcome = match outcome {
            RunOutcome::Exited => "exited",
            RunOutcome::Signaled => "signaled",
            RunOutcome::FailedToStart => "failed_to_start",
        };
        sqlx::query(
            "UPDATE runs SET ended_at_ms = CAST(unixepoch('subsec') * 1000 AS INTEGER), \
             outcome = ?, exit_code = ?, signal = ? WHERE id = ? AND ended_at_ms IS NULL",
        )
        .bind(outcome)
        .bind(exit_code)
        .bind(signal)
        .bind(id)
        .execute(&self.pool)
        .await?;
        self.run(id).await
    }

    pub async fn run(&self, id: i64) -> Result<RunRecord> {
        Ok(sqlx::query("SELECT * FROM runs WHERE id = ?")
            .bind(id)
            .try_map(run_row)
            .fetch_one(&self.pool)
            .await?)
    }

    /// Runs newest first, `limit` at a time, starting below `before`.
    pub async fn runs_page(&self, before: Option<i64>, limit: u32) -> Result<Vec<RunRecord>> {
        Ok(sqlx::query(
            "SELECT * FROM runs WHERE (?1 IS NULL OR id < ?1) ORDER BY id DESC LIMIT ?2",
        )
        .bind(before)
        .bind(limit)
        .try_map(run_row)
        .fetch_all(&self.pool)
        .await?)
    }

    /// Return the newest session with `name` (and its `main` branch), or create it.
    pub async fn find_or_create_session(&self, name: &str) -> Result<(Session, Branch)> {
        let existing: Option<Session> =
            sqlx::query("SELECT * FROM sessions WHERE name = ? ORDER BY id DESC LIMIT 1")
                .bind(name)
                .try_map(session_row)
                .fetch_optional(&self.pool)
                .await?;
        if let Some(session) = existing {
            let branch: Option<Branch> = sqlx::query(
                "SELECT * FROM branches WHERE session_id = ? ORDER BY (name = 'main') DESC, id ASC LIMIT 1",
            )
            .bind(session.id)
            .try_map(branch_row)
            .fetch_optional(&self.pool)
            .await?;
            if let Some(branch) = branch {
                return Ok((session, branch));
            }
            let branch = self.create_branch(session.id, "main", None).await?;
            return Ok((session, branch));
        }
        self.create_session(name).await
    }

    /// Delete all sessions with 0 events, optionally keeping `keep_session_id`.
    pub async fn prune_empty_sessions(&self, keep_session_id: Option<i64>) -> Result<u64> {
        let ids: Vec<i64> = sqlx::query_scalar(
            "SELECT s.id FROM sessions s \
             LEFT JOIN events e ON e.session_id = s.id \
             WHERE (?1 IS NULL OR s.id != ?1) \
             GROUP BY s.id HAVING COUNT(e.id) = 0",
        )
        .bind(keep_session_id)
        .fetch_all(&self.pool)
        .await?;
        let mut count = 0u64;
        for id in ids {
            if self.delete_session(id).await.is_ok() {
                count += 1;
            }
        }
        Ok(count)
    }

    /// Full-text search across recorded events using the FTS5 index.
    pub async fn search_events(
        &self,
        query: &str,
        session_id: Option<i64>,
        limit: u32,
    ) -> Result<Vec<blackbox_core::SearchHit>> {
        let trimmed = query.trim();
        if trimmed.is_empty() {
            return Ok(Vec::new());
        }
        // Quote each whitespace-separated term so punctuation never breaks FTS5 syntax.
        let fts_query = trimmed
            .split_whitespace()
            .map(|term| format!("\"{}\"", term.replace('"', "\"\"")))
            .collect::<Vec<_>>()
            .join(" ");
        let limit = limit.clamp(1, 200);
        Ok(sqlx::query(
            "SELECT event_id, session_id, branch_id, created_at_ms, kind_type, \
             snippet(events_fts, 5, '[', ']', '…', 20) AS snippet \
             FROM events_fts \
             WHERE events_fts MATCH ?1 AND (?2 IS NULL OR session_id = ?2) \
             ORDER BY created_at_ms DESC LIMIT ?3",
        )
        .bind(fts_query)
        .bind(session_id)
        .bind(limit)
        .try_map(|row: SqliteRow| {
            Ok(blackbox_core::SearchHit {
                event_id: row.try_get("event_id")?,
                session_id: row.try_get("session_id")?,
                branch_id: row.try_get("branch_id")?,
                created_at_ms: row.try_get("created_at_ms")?,
                kind: row.try_get("kind_type")?,
                snippet: row.try_get("snippet")?,
            })
        })
        .fetch_all(&self.pool)
        .await?)
    }

    /// Count trailing consecutive HTTP >=400 response events (for runaway-loop detection).
    pub async fn consecutive_http_errors(&self, session_id: Option<i64>) -> Result<u32> {
        let statuses: Vec<i64> = sqlx::query_scalar(
            "SELECT CAST(json_extract(kind, '$.status') AS INTEGER) \
             FROM events \
             WHERE json_extract(kind, '$.type') = 'response' \
               AND (?1 IS NULL OR session_id = ?1) \
             ORDER BY id DESC LIMIT 50",
        )
        .bind(session_id)
        .fetch_all(&self.pool)
        .await?;
        let mut streak = 0u32;
        for status in statuses {
            if status >= 400 {
                streak += 1;
            } else {
                break;
            }
        }
        Ok(streak)
    }

    /// Total estimated USD microdollars spent since `since_ms` (optionally scoped to one session).
    pub async fn cost_micros_since(&self, since_ms: i64, session_id: Option<i64>) -> Result<u64> {
        let total: Option<i64> = sqlx::query_scalar(
            "SELECT SUM(CAST(json_extract(kind, '$.usage.cost_usd_micros') AS INTEGER)) \
             FROM events \
             WHERE json_extract(kind, '$.type') = 'response' \
               AND created_at_ms >= ?1 \
               AND (?2 IS NULL OR session_id = ?2)",
        )
        .bind(since_ms)
        .bind(session_id)
        .fetch_one(&self.pool)
        .await?;
        Ok(total.unwrap_or(0).max(0) as u64)
    }

    /// Render a session's timeline, token/cost totals, and snapshots as a portable Markdown report.
    pub async fn export_session_markdown(&self, session_id: i64) -> Result<String> {
        let sessions = self.sessions().await?;
        let session = sessions
            .into_iter()
            .find(|s| s.id == session_id)
            .ok_or(sqlx::Error::RowNotFound)?;
        let events = self.events(session_id).await?;
        let usage = self.usage_stats(Some(session_id)).await?;

        let mut out = String::new();
        out.push_str(&format!(
            "# Blackbox Session #{}: {}\n\n",
            session.id, session.name
        ));
        out.push_str(&format!(
            "- **Created (epoch ms)**: `{}`\n",
            session.created_at_ms
        ));
        out.push_str(&format!("- **Events**: {}\n", events.len()));
        out.push_str(&format!(
            "- **Requests / Responses**: {} / {} (failed: {})\n",
            usage.total.requests, usage.total.responses, usage.total.failed
        ));
        out.push_str(&format!(
            "- **Tokens**: {} input · {} output\n",
            usage.total.input_tokens, usage.total.output_tokens
        ));
        out.push_str(&format!(
            "- **Estimated Cost**: `${:.4}`\n\n",
            usage.total.cost_usd_micros as f64 / 1_000_000.0
        ));
        out.push_str("## Timeline\n\n| Event | Type | Summary | Snapshot |\n|---:|---|---|---|\n");
        for e in &events {
            let (kind_label, summary) = match &e.kind {
                EventKind::Request { provider, .. } => {
                    let path = e
                        .http
                        .as_ref()
                        .map(|h| format!("{} {}", h.method, h.path_and_query))
                        .unwrap_or_default();
                    ("Request", format!("{provider} {path}").trim().to_owned())
                }
                EventKind::Response {
                    status,
                    request_id,
                    usage,
                    ..
                } => {
                    let cost = usage
                        .as_ref()
                        .and_then(|u| u.cost_usd_micros)
                        .map(|c| format!(" · ${:.4}", c as f64 / 1_000_000.0))
                        .unwrap_or_default();
                    (
                        "Response",
                        format!("HTTP {status} (answers #{request_id}{cost})"),
                    )
                }
                EventKind::Snapshot => ("Checkpoint", "Workspace snapshot".into()),
                EventKind::Activity {
                    app, event, tool, ..
                } => (
                    "Activity",
                    match tool {
                        Some(t) => format!("{app} · {event} · {t}"),
                        None => format!("{app} · {event}"),
                    },
                ),
            };
            let snap = e
                .snapshot_id
                .as_deref()
                .map(|s| format!("`{}`", &s[..s.len().min(12)]))
                .unwrap_or_else(|| "—".into());
            let clean = summary.replace('|', "\\|");
            out.push_str(&format!(
                "| #{} | {kind_label} | {clean} | {snap} |\n",
                e.id
            ));
        }
        Ok(out)
    }
}

fn run_row(row: SqliteRow) -> sqlx::Result<RunRecord> {
    let recorder = match row.try_get::<&str, _>("recorder")? {
        "attached" => RecorderMode::Attached,
        _ => RecorderMode::Owned,
    };
    let outcome = match row.try_get::<Option<&str>, _>("outcome")? {
        Some("exited") => Some(RunOutcome::Exited),
        Some("signaled") => Some(RunOutcome::Signaled),
        Some("failed_to_start") => Some(RunOutcome::FailedToStart),
        _ => None,
    };
    Ok(RunRecord {
        id: row.try_get("id")?,
        uid: row.try_get("uid")?,
        session_id: row.try_get("session_id")?,
        recorder,
        adapter: row.try_get("adapter")?,
        program: row.try_get("program")?,
        argument_count: row.try_get("argument_count")?,
        capabilities: row.try_get::<Json<RunCapabilities>, _>("capabilities")?.0,
        checkpoint_event_id: row.try_get("checkpoint_event_id")?,
        pid: row.try_get("pid")?,
        started_at_ms: row.try_get("started_at_ms")?,
        ended_at_ms: row.try_get("ended_at_ms")?,
        outcome,
        exit_code: row.try_get("exit_code")?,
        signal: row.try_get("signal")?,
    })
}

fn session_row(row: SqliteRow) -> sqlx::Result<Session> {
    Ok(Session {
        id: row.try_get("id")?,
        name: row.try_get("name")?,
        created_at_ms: row.try_get("created_at_ms")?,
    })
}

fn branch_row(row: SqliteRow) -> sqlx::Result<Branch> {
    Ok(Branch {
        id: row.try_get("id")?,
        session_id: row.try_get("session_id")?,
        name: row.try_get("name")?,
        fork_event_id: row.try_get("fork_event_id")?,
    })
}

fn event_row(row: SqliteRow) -> sqlx::Result<Event> {
    let Json(kind) = row.try_get("kind")?;
    Ok(Event {
        id: row.try_get("id")?,
        session_id: row.try_get("session_id")?,
        branch_id: row.try_get("branch_id")?,
        created_at_ms: row.try_get("created_at_ms")?,
        kind,
        snapshot_id: row.try_get("snapshot_id")?,
        http: row
            .try_get::<Option<Json<HttpMetadata>>, _>("http")?
            .map(|value| value.0),
    })
}

fn record_row(row: SqliteRow) -> sqlx::Result<SnapshotRecord> {
    Ok(SnapshotRecord {
        id: row.try_get("id")?,
        snapshot_id: row.try_get("snapshot_id")?,
        label: row.try_get("label")?,
        created_at_ms: row.try_get("created_at_ms")?,
    })
}

fn add(total: &mut UsageTotals, delta: &UsageTotals) {
    let pairs = [
        (&mut total.requests, delta.requests),
        (&mut total.responses, delta.responses),
        (&mut total.failed, delta.failed),
        (&mut total.interrupted, delta.interrupted),
        (&mut total.omitted, delta.omitted),
        (&mut total.usage_expected, delta.usage_expected),
        (&mut total.usage_reported, delta.usage_reported),
        (&mut total.input_tokens, delta.input_tokens),
        (&mut total.output_tokens, delta.output_tokens),
        (&mut total.cache_reported, delta.cache_reported),
        (&mut total.cache_read_tokens, delta.cache_read_tokens),
        (&mut total.cache_write_tokens, delta.cache_write_tokens),
        (&mut total.priced, delta.priced),
        (&mut total.cost_usd_micros, delta.cost_usd_micros),
    ];
    for (sum, value) in pairs {
        *sum = sum.saturating_add(value);
    }
}
