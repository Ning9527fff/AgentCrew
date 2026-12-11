use super::http::RelayTransport;
pub use super::store::capture_workspace_tree;
use super::store::{
    load_group_status, load_shared_doc_summaries, record_outbound_subagent_run,
    require_active_account, run_relay_git, upsert_inbound_subagent_run, verify_local_exposure,
};
use crate::relay_protocol::{
    validate_handle, CodePatchPayload, CompleteEnvelopeRequest, RelayEnvelope, SendEnvelopeRequest,
    MAX_PATCH_TEXT_BYTES,
};
use crate::storage::Store;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::path::{Path, PathBuf};

/// Request payload for dispatching a clean context-sliced task to `@to_handle/to_agent`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RemoteDispatchInput {
    pub group_id: String,
    pub to_handle: String,
    pub to_agent: String,
    pub kind: String,
    pub mode: String,
    pub title: String,
    pub instruction: String,
    #[serde(default)]
    pub from_agent: Option<String>,
    #[serde(default)]
    pub reply_to_envelope_id: Option<String>,
}

/// Assembles a clean context slice (instruction + shared docs summary, excluding group
/// chat noise), posts a `TaskEnvelope` to Relay, and tracks it in `subagent_runs`.
pub(super) async fn dispatch_remote_envelope_with(
    store: &Store,
    transport: &RelayTransport,
    req: RemoteDispatchInput,
) -> Result<RelayEnvelope, String> {
    let group_id = store.parent_group_id(req.group_id.trim())?;
    let binding = load_group_status(store, &group_id)?
        .ok_or_else(|| "该群聊尚未绑定共享协作房间。".to_owned())?;
    let (_, token) = require_active_account(store, &binding.server_url)?;
    let to_handle = validate_handle(&req.to_handle)?;
    let to_agent = req.to_agent.trim();
    let title = req.title.trim();
    let instruction = req.instruction.trim();
    if to_agent.is_empty() || title.is_empty() || instruction.is_empty() {
        return Err("远端派发的目标 Agent、标题与任务指令均不能为空。".into());
    }
    let kind = if req.kind.trim().is_empty() {
        "task"
    } else {
        req.kind.trim()
    };
    let mode = if req.mode.trim().is_empty() {
        "discuss"
    } else {
        req.mode.trim()
    };
    let shared_records = load_shared_doc_summaries(store, &group_id)?;
    let context_slice = json!({
        "instruction": instruction,
        "shared_records": shared_records,
        "room_name": binding.room_name,
    });
    let envelope = transport
        .send_envelope(
            &binding.server_url,
            &token,
            &binding.room_id,
            &SendEnvelopeRequest {
                from_agent: req.from_agent,
                to_handle,
                to_agent: to_agent.to_owned(),
                kind: kind.to_owned(),
                mode: mode.to_owned(),
                title: title.to_owned(),
                context_slice,
                reply_to_envelope_id: req.reply_to_envelope_id,
                patch: None,
            },
        )
        .await?;
    let preview: String = instruction.chars().take(200).collect();
    record_outbound_subagent_run(store, &group_id, &envelope, &preview)?;
    crate::events::emit_conversation_sync(&group_id);
    Ok(envelope)
}

/// Claims pending envelopes addressed to this account and re-validates local room
/// exposure and capability boundaries before allowing local execution (ADR 0012).
pub(super) async fn claim_and_validate_envelopes_with(
    store: &Store,
    transport: &RelayTransport,
    raw_group_id: &str,
) -> Result<Vec<RelayEnvelope>, String> {
    let group_id = store.parent_group_id(raw_group_id.trim())?;
    let binding = load_group_status(store, &group_id)?
        .ok_or_else(|| "该群聊尚未绑定共享协作房间。".to_owned())?;
    let (_, token) = require_active_account(store, &binding.server_url)?;
    let claimed = transport
        .claim_envelopes(&binding.server_url, &token, &binding.room_id)
        .await?;
    let mut accepted = Vec::new();
    for env in claimed {
        match verify_local_exposure(store, &binding.exposed_agents, &env) {
            Ok(()) => {
                upsert_inbound_subagent_run(store, &group_id, &env, "queued", None, None)?;
                accepted.push(env);
            }
            Err(reason) => {
                let _ = transport
                    .complete_envelope(
                        &binding.server_url,
                        &token,
                        &binding.room_id,
                        &env.id,
                        &CompleteEnvelopeRequest {
                            status: "failed".into(),
                            result_summary: reason.clone(),
                            patch: None,
                        },
                    )
                    .await;
                upsert_inbound_subagent_run(store, &group_id, &env, "failed", None, Some(&reason))?;
            }
        }
    }
    Ok(accepted)
}

pub(super) async fn complete_claimed_envelope_with(
    store: &Store,
    transport: &RelayTransport,
    raw_group_id: &str,
    envelope: &RelayEnvelope,
    status: &str,
    result_summary: &str,
    patch: Option<CodePatchPayload>,
) -> Result<RelayEnvelope, String> {
    let group_id = store.parent_group_id(raw_group_id.trim())?;
    let binding = load_group_status(store, &group_id)?
        .ok_or_else(|| "该群聊尚未绑定共享协作房间。".to_owned())?;
    let (_, token) = require_active_account(store, &binding.server_url)?;
    let completed = transport
        .complete_envelope(
            &binding.server_url,
            &token,
            &binding.room_id,
            &envelope.id,
            &CompleteEnvelopeRequest {
                status: status.to_owned(),
                result_summary: result_summary.to_owned(),
                patch,
            },
        )
        .await?;
    let (run_status, sum, err) = if status == "completed" {
        ("completed", Some(result_summary), None)
    } else {
        ("failed", None, Some(result_summary))
    };
    upsert_inbound_subagent_run(store, &group_id, envelope, run_status, sum, err)?;
    Ok(completed)
}

/// Extracts a unified Git patch (`<= 1 MB`) between `before_tree` and `after_tree` (ADR 0014).
pub fn capture_tributary_patch(
    workspace_root: &str,
    before_tree: &str,
    after_tree: &str,
) -> Result<Option<CodePatchPayload>, String> {
    let before = before_tree.trim();
    let after = after_tree.trim();
    if before.is_empty()
        || after.is_empty()
        || !before.bytes().all(|b| b.is_ascii_hexdigit())
        || !after.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return Err("无效的快照树哈希。".into());
    }
    if before == after {
        return Ok(None);
    }
    let top = run_relay_git(
        Path::new(workspace_root.trim()),
        None,
        &["rev-parse", "--show-toplevel"],
    )?;
    let repo_root = PathBuf::from(top.trim());
    let names = run_relay_git(
        &repo_root,
        None,
        &["diff", "--name-only", "--no-renames", before, after],
    )?;
    let mut files: Vec<String> = names
        .lines()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect();
    files.sort_unstable();
    files.dedup();
    if files.is_empty() {
        return Ok(None);
    }
    let patch_text = run_relay_git(
        &repo_root,
        None,
        &["diff", "--no-ext-diff", "--binary", before, after],
    )?;
    if patch_text.trim().is_empty() {
        return Ok(None);
    }
    if patch_text.len() > MAX_PATCH_TEXT_BYTES {
        return Err("支流代码补丁体积超过 1 MB 上限，请改走常规远端分支协作。".into());
    }
    let base_head = run_relay_git(&repo_root, None, &["rev-parse", "HEAD"])
        .map(|s| s.trim().to_owned())
        .unwrap_or_default();
    Ok(Some(CodePatchPayload {
        base_head,
        files,
        patch_text,
    }))
}
