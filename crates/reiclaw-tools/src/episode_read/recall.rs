//! Child-visible archive evidence comes only from typed host fields. Episode
//! summaries, IDs, and even decision strings can contain verbatim dialogue.
use super::EpisodeReadTool;
use anyhow::{Error, Result, ensure};
use reiclaw_api::{
    delegation_request::{
        DELEGATION_ORIGIN_CONTEXT, DelegationOrigin, DelegationOriginResolver,
        DelegationOriginScope,
    },
    memory_traits::MemoryReadPolicy,
    sleep_records::{EpisodeSourceKind, complete_batch_episode_watermark},
    tool::{Tool, ToolResult},
};
use reiclaw_infra::session_sqlite::SqliteSessionBackend;
use serde::{Deserialize, Serialize};
use std::sync::{Arc, OnceLock};

const WINDOW_LIMIT: u8 = 8;

#[derive(Clone)]
pub struct RecallScope {
    alias: String,
    origin: DelegationOrigin,
    resolver: DelegationOriginResolver,
    memory_sessions: Vec<String>,
}

impl RecallScope {
    /// Only a live, paired operator turn can grant its exact history scope.
    /// The Gateway resolver also rejects voice, device, invalidated and intimate turns.
    pub fn from_parent(alias: &str) -> Option<Self> {
        let memory_sessions = reiclaw_api::TOOL_LOOP_MEMORY_SESSIONS
            .try_with(Clone::clone)
            .ok()?;
        let resolver = DELEGATION_ORIGIN_CONTEXT.try_with(Arc::clone).ok()?;
        let origin = resolver(alias)?;
        if !matches!(origin.scope, DelegationOriginScope::SessionFacts { .. })
            || reiclaw_api::TOOL_LOOP_MEMORY_READ_POLICY
                .try_with(|p| *p)
                .ok()
                != Some(MemoryReadPolicy::SessionScoped)
            || !reiclaw_api::TOOL_LOOP_SESSION_KEY
                .try_with(|key| key.as_deref() == Some(origin.session_key.as_str()))
                .unwrap_or(false)
        {
            return None;
        }
        Some(Self {
            alias: alias.to_owned(),
            origin,
            resolver,
            memory_sessions,
        })
    }

    /// Revalidate pairing and the exact source session before using any evidence.
    pub fn is_current(&self) -> bool {
        if !reiclaw_api::TOOL_LOOP_SESSION_KEY
            .try_with(|key| key.as_deref() == Some(self.origin.session_key.as_str()))
            .unwrap_or(false)
        {
            return false;
        }
        // The child itself has Disabled memory policy. Reconstruct the trusted
        // parent's inputs only for the synchronous host authorization callback.
        reiclaw_api::TOOL_LOOP_MEMORY_READ_POLICY.sync_scope(
            MemoryReadPolicy::SessionScoped,
            || {
                reiclaw_api::TOOL_LOOP_MEMORY_SESSIONS
                    .sync_scope(self.memory_sessions.clone(), || {
                        (self.resolver)(&self.alias).as_ref() == Some(&self.origin)
                    })
            },
        )
    }

    /// Preserve the parent registry's wrappers and discard their arbitrary
    /// output. Only the concrete Episode reader can fill this private slot.
    pub async fn read(&self, tool: &dyn Tool, args: serde_json::Value) -> Result<ToolResult> {
        let window: RequestedWindow = serde_json::from_value(args)?;
        let since = window
            .since
            .as_deref()
            .map(reiclaw_api::time::parse_rfc3339)
            .transpose()?;
        let until = window
            .until
            .as_deref()
            .map(reiclaw_api::time::parse_rfc3339)
            .transpose()?;
        ensure!(
            !matches!((since,until), (Some(s),Some(e)) if s>e),
            "invalid Recall window"
        );
        ensure!(self.is_current(), "parent session grant expired");
        let capture = Arc::new(RecallRead {
            scope: self.clone(),
            since,
            until,
            result: OnceLock::new(),
        });
        let args = serde_json::json!({"session_id":self.origin.session_key, "limit": WINDOW_LIMIT, "since":window.since, "until":window.until});
        let result = RECALL_READ
            .scope(Arc::clone(&capture), tool.execute(args))
            .await?;
        ensure!(
            result.success && self.is_current(),
            "Recall projection unavailable"
        );
        let projection = capture
            .result
            .get()
            .ok_or_else(|| Error::msg("reader did not provide a Recall projection"))?;
        Ok(ToolResult::ok(serde_json::to_value(projection)?))
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RequestedWindow {
    since: Option<String>,
    until: Option<String>,
}

#[derive(Serialize)]
struct ArchiveEvidence {
    /// A complete assistant turn covered by a host-compacted history batch.
    dialogue_archived_through: Vec<jiff::Timestamp>,
    /// A verified completed or partial result had a local Episode at this time.
    delegated_results_archived_at: Vec<jiff::Timestamp>,
}

struct RecallRead {
    scope: RecallScope,
    since: Option<jiff::Timestamp>,
    until: Option<jiff::Timestamp>,
    result: OnceLock<ArchiveEvidence>,
}
tokio::task_local! { static RECALL_READ: Arc<RecallRead>; }

pub(super) async fn project_if_requested(tool: &EpisodeReadTool) -> Result<Option<ToolResult>> {
    let Ok(read) = RECALL_READ.try_with(Arc::clone) else {
        return Ok(None);
    };
    ensure!(
        tool.agent_alias == read.scope.alias && read.scope.is_current(),
        "invalid parent scope"
    );
    let path = tool
        .data_dir
        .clone()
        .ok_or_else(|| Error::msg("missing session evidence owner"))?;
    let alias = tool.agent_alias.clone();
    let origin = read.scope.origin.clone();
    let (backend, requests) = tokio::task::spawn_blocking(move || -> Result<_> {
        let backend = SqliteSessionBackend::open_existing(&path)?;
        let requests = backend.recall_archived_requests(&alias, &origin, WINDOW_LIMIT)?;
        Ok((backend, requests))
    })
    .await??;
    let session = &read.scope.origin.session_key;
    let since = read.since.map(reiclaw_api::time::format_rfc3339);
    let until = read.until.map(reiclaw_api::time::format_rfc3339);
    let rows = tool
        .memory
        .read_episodes_in_window(
            &tool.agent_alias,
            since.as_deref(),
            until.as_deref(),
            Some(session),
            usize::from(WINDOW_LIMIT),
        )
        .await?;
    let watermarks: Vec<_> = rows
        .iter()
        .take(usize::from(WINDOW_LIMIT))
        .filter(|ep| {
            ep.agent_id == tool.agent_alias
                && ep.session_key == *session
                && ep.source_kind != EpisodeSourceKind::DelegationDigest
        })
        .filter_map(complete_batch_episode_watermark)
        .collect();
    let in_window = |ts: &jiff::Timestamp| {
        read.since.is_none_or(|s| *ts >= s) && read.until.is_none_or(|u| *ts <= u)
    };
    let mut archives = Vec::new();
    for request in &requests {
        let rows = tool
            .memory
            .read_episodes_in_window(
                &tool.agent_alias,
                since.as_deref(),
                until.as_deref(),
                Some(request),
                1,
            )
            .await?;
        if let Some(ep) = rows.first()
            && ep.agent_id == tool.agent_alias
            && ep.session_key == *request
            && ep.episode_id == format!("delegation:{request}")
            && ep.source_kind == EpisodeSourceKind::DelegationDigest
            && let Ok(ts) = reiclaw_api::time::parse_rfc3339(&ep.ended_at)
            && in_window(&ts)
        {
            archives.push((request.clone(), ts));
        }
    }
    let alias = tool.agent_alias.clone();
    let origin = read.scope.origin.clone();
    let (mut times, live_requests) = tokio::task::spawn_blocking(move || -> Result<_> {
        Ok((
            backend.recall_completed_windows(&alias, &origin.session_key, &watermarks)?,
            backend.recall_archived_requests(&alias, &origin, WINDOW_LIMIT)?,
        ))
    })
    .await??;
    times.retain(in_window);
    ensure!(read.scope.is_current(), "parent session grant expired");
    let delegated_results_archived_at = archives
        .into_iter()
        .filter(|(id, _)| live_requests.contains(id))
        .map(|(_, ts)| ts)
        .collect();
    read.result
        .set(ArchiveEvidence {
            dialogue_archived_through: times,
            delegated_results_archived_at,
        })
        .map_err(|_| Error::msg("duplicate Recall projection"))?;
    Ok(Some(ToolResult::ok(serde_json::Value::Null)))
}
