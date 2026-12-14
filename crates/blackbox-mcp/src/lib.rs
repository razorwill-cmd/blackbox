//! The five Blackbox tools served over MCP. Each connection owns its recording cursor.
use std::path::{Path, PathBuf};

use blackbox_core::{Branch, PRE_REWIND_SAFETY, SnapshotManifest};
use blackbox_store::{Result as StoreResult, Store};
pub use rmcp as sdk;
use rmcp::{
    ServerHandler,
    handler::server::{router::tool::ToolRouter, wrapper::Parameters},
    model::{
        CallToolResult, ContentBlock, Implementation, IntoContents, ServerCapabilities,
        ServerConfig,
    },
    tool, tool_handler, tool_router,
};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::json;
use tokio::sync::Mutex;

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Checkpoint {
    /// Name for this capture in the project history. Defaults to "checkpoint".
    label: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Rewind {
    /// Content hash, or a unique prefix of at least 4 characters, from checkpoint, rewind (safety_snapshot_id), or status.
    snapshot_id: String,
    /// Project-relative paths. A directory selects its subtree. Omit to restore the entire workspace.
    only_files: Option<Vec<PathBuf>>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Diff {
    /// Content hash (or unique prefix of at least 4 characters) of the baseline snapshot.
    from_snapshot_id: String,
    /// Content hash (or unique prefix) of the snapshot to compare against the baseline.
    to_snapshot_id: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Fork {
    /// Unique branch name within this connection's recording session.
    name: String,
    /// Event in this session to fork from. Defaults to the current branch tip.
    from_event_id: Option<i64>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Search {
    /// Keywords to search across recorded prompts, responses, tool calls, and checkpoints.
    query: String,
    /// Optional session ID to narrow the search.
    session_id: Option<i64>,
    /// Maximum number of matches to return (1..=50, default 20).
    limit: Option<u32>,
}

struct Cursor {
    branch: Branch,
    tip: Option<i64>,
}

pub struct Blackbox {
    store: Store,
    cursor: Mutex<Option<Cursor>>,
    tool_router: ToolRouter<Self>,
}

impl Blackbox {
    pub async fn open(project: impl AsRef<Path>) -> StoreResult<Self> {
        Ok(Self {
            store: Store::open(project).await?,
            cursor: Mutex::new(None),
            tool_router: Self::tool_router(),
        })
    }

    async fn recording<'a>(&self, slot: &'a mut Option<Cursor>) -> StoreResult<&'a mut Cursor> {
        match slot {
            Some(cursor) => Ok(cursor),
            None => {
                let (_, branch) = self.store.create_session("MCP").await?;
                Ok(slot.insert(Cursor { branch, tip: None }))
            }
        }
    }

    /// Resolve a full hash or unique prefix and load its manifest.
    async fn manifest(&self, id: &str) -> Result<(String, SnapshotManifest), ToolError> {
        let id = self.store.resolve_snapshot(id).await.map_err(|e| match e {
            blackbox_store::Error::UnknownSnapshot(_) => ToolError::Input(format!(
                "unknown snapshot '{id}'. Use blackbox_status to find recent snapshot IDs."
            )),
            blackbox_store::Error::Invalid(_) => ToolError::Input(format!(
                "unknown snapshot '{id}': IDs are 4 to 64 hex characters. Use blackbox_status to find recent snapshot IDs."
            )),
            e @ blackbox_store::Error::AmbiguousSnapshot(_) => ToolError::Input(e.to_string()),
            e => e.into(),
        })?;
        let manifest = self.store.load_snapshot(&id).await?;
        Ok((id, manifest))
    }
}

#[derive(Debug, thiserror::Error)]
enum ToolError {
    #[error(transparent)]
    Store(#[from] blackbox_store::Error),
    #[error("{0}")]
    Input(String),
}

// rmcp maps the Err variant containing tool content to an isError tool result.
impl IntoContents for ToolError {
    fn into_contents(self) -> Vec<ContentBlock> {
        vec![ContentBlock::text(self.to_string())]
    }
}

#[tool_router]
impl Blackbox {
    #[tool(
        description = "Capture a labelled workspace checkpoint on the active branch. Returns its snapshot ID and event ID.",
        annotations(destructive_hint = false, open_world_hint = false)
    )]
    async fn blackbox_checkpoint(
        &self,
        Parameters(input): Parameters<Checkpoint>,
    ) -> Result<CallToolResult, ToolError> {
        let label = input.label.as_deref().unwrap_or("checkpoint").trim();
        if label.is_empty() || label == PRE_REWIND_SAFETY {
            return Err(ToolError::Input(
                "choose a nonempty checkpoint label other than pre_rewind_safety".into(),
            ));
        }
        let mut slot = self.cursor.lock().await;
        let cursor = self.recording(&mut slot).await?;
        let (record, event) = self
            .store
            .checkpoint(cursor.branch.session_id, cursor.branch.id, label)
            .await?;
        cursor.tip = Some(event.id);
        Ok(CallToolResult::structured(json!({
            "snapshot_id": record.snapshot_id,
            "label": record.label,
            "event_id": event.id,
            "branch_id": event.branch_id,
            "session_id": event.session_id,
        })))
    }

    #[tool(
        description = "Restore workspace files from a snapshot. Saves the full pre-rewind state first and returns its safety_snapshot_id for recovery.",
        annotations(destructive_hint = true, open_world_hint = false)
    )]
    async fn blackbox_rewind(
        &self,
        Parameters(input): Parameters<Rewind>,
    ) -> Result<CallToolResult, ToolError> {
        let (snapshot_id, manifest) = self.manifest(&input.snapshot_id).await?;
        let safety = self
            .store
            .restore_workspace(&manifest, input.only_files.as_deref())
            .await?;
        Ok(CallToolResult::structured(json!({
            "snapshot_id": snapshot_id,
            "only_files": input.only_files,
            "safety_snapshot_id": safety.snapshot_id,
        })))
    }

    #[tool(
        description = "Compare two stored snapshots and return per-file changes with unified patches for text files.",
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn blackbox_diff(
        &self,
        Parameters(input): Parameters<Diff>,
    ) -> Result<CallToolResult, ToolError> {
        let (from_id, from) = self.manifest(&input.from_snapshot_id).await?;
        let (to_id, to) = self.manifest(&input.to_snapshot_id).await?;
        let changes = self.store.diff_snapshots(&from, &to).await?;
        Ok(CallToolResult::structured(json!({
            "from_snapshot_id": from_id,
            "to_snapshot_id": to_id,
            "changes": changes,
        })))
    }

    #[tool(
        description = "Fork recording history at a session event. Subsequent checkpoints use the new branch.",
        annotations(destructive_hint = false, open_world_hint = false)
    )]
    async fn blackbox_branch(
        &self,
        Parameters(input): Parameters<Fork>,
    ) -> Result<CallToolResult, ToolError> {
        let name = input.name.trim();
        if name.is_empty() {
            return Err(ToolError::Input("branch name must be nonempty".into()));
        }
        let mut slot = self.cursor.lock().await;
        let cursor = self.recording(&mut slot).await?;
        let session_id = cursor.branch.session_id;
        let fork = input.from_event_id.or(cursor.tip);
        if let Some(id) = input.from_event_id {
            self.store
                .event_snapshot_id(session_id, id)
                .await
                .map_err(|e| {
                    if e.is_not_found() {
                        ToolError::Input(format!(
                            "event {id} does not exist in session {session_id}"
                        ))
                    } else {
                        e.into()
                    }
                })?;
        }
        let branch = self.store.create_branch(session_id, name, fork).await?;
        let response = json!({"branch":branch});
        *cursor = Cursor { branch, tip: fork };
        Ok(CallToolResult::structured(response))
    }

    #[tool(
        description = "Show this connection's active session, branch and tip, and the project's 20 latest captures including pre-rewind safety snapshots.",
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn blackbox_status(&self) -> Result<CallToolResult, ToolError> {
        let slot = self.cursor.lock().await;
        let active = slot.as_ref().map(|cursor| {
            json!({
                "session_id": cursor.branch.session_id,
                "branch": cursor.branch,
                "tip_event_id": cursor.tip,
            })
        });
        let recent = self.store.recent_captures(20).await?;
        Ok(CallToolResult::structured(json!({
            "project": self.store.project_root(),
            "active": active,
            "recent_captures": recent,
        })))
    }

    #[tool(
        description = "Full-text search across recorded prompts, responses, tool calls, and checkpoints in this project.",
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn blackbox_search(
        &self,
        Parameters(input): Parameters<Search>,
    ) -> Result<CallToolResult, ToolError> {
        let query = input.query.trim();
        if query.is_empty() {
            return Err(ToolError::Input("search query must be nonempty".into()));
        }
        let limit = input.limit.unwrap_or(20).clamp(1, 50);
        let hits = self
            .store
            .search_events(query, input.session_id, limit)
            .await?;
        Ok(CallToolResult::structured(json!({
            "query": query,
            "count": hits.len(),
            "hits": hits,
        })))
    }
}

#[tool_handler(router = self.tool_router)]
impl ServerHandler for Blackbox {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new("blackbox", env!("CARGO_PKG_VERSION")))
            .with_instructions("Checkpoint before editing. Use the returned snapshot IDs to diff or rewind. Rewind returns a safety snapshot ID to undo the restore.")
    }
}
