mod commands;
mod dispatch;
mod evolution;
mod governance;
mod http;
mod ideas;
mod patches;
mod store;
mod sync;

pub use commands::*;
pub use dispatch::{capture_tributary_patch, capture_workspace_tree, RemoteDispatchInput};
pub use evolution::{build_evolution_snapshot, SubagentEvolutionNode, SubagentEvolutionSnapshot};
pub(crate) use governance::build_group_shared_context;
pub use governance::GroupSharedDoc;
pub use ideas::{parse_idea_blocks, GroupIdea, IdeaBlockAction};
pub use patches::{
    apply_patch_stream, check_patch_stream, list_patch_streams, reject_patch_stream,
    validate_patch_safety, RelayPatchStream,
};
pub use store::{normalize_server_url, RelayAccountView, SharedGroupStatus};
pub use sync::RelaySyncSummary;

use commands::envelope_list_with;
use dispatch::{claim_and_validate_envelopes_with, complete_claimed_envelope_with};
use http::RelayTransport;
use serde_json::Value;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use store::{
    append_group_assistant_reply, ensure_relay_worker_session, is_globally_paused,
    list_active_shared_groups, read_relay_worker_reply, recover_local_claims,
    resolve_local_worker_model, upsert_inbound_subagent_run,
};
use sync::sync_group_once;
use tauri::Manager;

static TICK_ACTIVE: AtomicBool = AtomicBool::new(false);

struct TickResetGuard;

impl Drop for TickResetGuard {
    fn drop(&mut self) {
        TICK_ACTIVE.store(false, Ordering::SeqCst);
    }
}

#[derive(Debug, Clone)]
struct InFlightRelayClaim {
    group_id: String,
    envelope: crate::relay_protocol::RelayEnvelope,
    worker_cid: String,
    workspace_root: String,
    before_tree: Option<String>,
}

fn in_flight_claims() -> &'static Mutex<HashMap<String, InFlightRelayClaim>> {
    static CLAIMS: OnceLock<Mutex<HashMap<String, InFlightRelayClaim>>> = OnceLock::new();
    CLAIMS.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Marks unfinished local relay claims interrupted on cold start without replaying side effects.
pub fn recover(store: &crate::storage::Store) -> Result<(), String> {
    recover_local_claims(store)?;
    governance::recover_governance_runs(store)
}

/// Non-blocking background relay synchronizer and remote task executor invoked by the scheduler.
pub fn tick(app: &tauri::AppHandle) {
    if app
        .state::<crate::lifecycle::Lifecycle>()
        .exiting
        .load(Ordering::SeqCst)
    {
        return;
    }
    if TICK_ACTIVE
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        return;
    }
    let handle = app.clone();
    tauri::async_runtime::spawn(async move {
        let _guard = TickResetGuard;
        let Ok(transport) = RelayTransport::production() else {
            return;
        };
        tick_async(&handle, &transport).await;
    });
}

async fn tick_async(app: &tauri::AppHandle, transport: &RelayTransport) {
    let store = app.state::<crate::storage::Store>();
    poll_in_flight_claims(app, &store, transport).await;
    let paused = is_globally_paused(&store);
    let groups = list_active_shared_groups(&store).unwrap_or_default();
    for group_id in groups {
        let _ = sync_group_once(&store, transport, &group_id).await;
        let _ = envelope_list_with(&store, transport, &group_id).await;
        if paused {
            continue;
        }
        let Ok(claimed) = claim_and_validate_envelopes_with(&store, transport, &group_id).await
        else {
            continue;
        };
        for env in claimed {
            launch_claimed_envelope(app, &store, transport, &group_id, env).await;
        }
    }
}

async fn poll_in_flight_claims(
    app: &tauri::AppHandle,
    store: &crate::storage::Store,
    transport: &RelayTransport,
) {
    let snapshot: Vec<(String, InFlightRelayClaim)> = in_flight_claims()
        .lock()
        .map(|m| m.iter().map(|(k, v)| (k.clone(), v.clone())).collect())
        .unwrap_or_default();
    for (env_id, item) in snapshot {
        let Ok(kind) = crate::agents::provider(store, &item.envelope.to_agent) else {
            continue;
        };
        let Ok(adapter) = crate::providers::resolve(&kind) else {
            continue;
        };
        let Ok(sess) = adapter.session(app, store, &item.worker_cid) else {
            continue;
        };
        let status = sess["status"].as_str().unwrap_or("");
        if crate::codex::active(status) {
            continue;
        }
        if let Ok(mut map) = in_flight_claims().lock() {
            map.remove(&env_id);
        }
        if status == "completed" {
            let reply = read_relay_worker_reply(store, &item.worker_cid)
                .unwrap_or_else(|| "远端任务已完成。".to_owned());
            let patch_res = match item.before_tree.as_deref() {
                Some(before) if item.envelope.mode == "write" => {
                    capture_workspace_tree(&item.workspace_root).and_then(|after| {
                        capture_tributary_patch(&item.workspace_root, before, &after)
                    })
                }
                _ => Ok(None),
            };
            match patch_res {
                Ok(patch) => {
                    let _ = append_group_assistant_reply(
                        store,
                        &item.group_id,
                        &item.envelope.id,
                        &item.envelope.to_agent,
                        &reply,
                    );
                    let _ = complete_claimed_envelope_with(
                        store,
                        transport,
                        &item.group_id,
                        &item.envelope,
                        "completed",
                        &reply,
                        patch,
                    )
                    .await;
                    let _ = sync_group_once(store, transport, &item.group_id).await;
                }
                Err(err) => {
                    let _ = complete_claimed_envelope_with(
                        store,
                        transport,
                        &item.group_id,
                        &item.envelope,
                        "failed",
                        &err,
                        None,
                    )
                    .await;
                }
            }
        } else {
            let err = sess["error"]
                .as_str()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or("远端委派执行未正常完成。");
            let _ = complete_claimed_envelope_with(
                store,
                transport,
                &item.group_id,
                &item.envelope,
                "failed",
                err,
                None,
            )
            .await;
        }
        crate::events::emit_conversation_sync(&item.group_id);
    }
}

async fn launch_claimed_envelope(
    app: &tauri::AppHandle,
    store: &crate::storage::Store,
    transport: &RelayTransport,
    group_id: &str,
    env: crate::relay_protocol::RelayEnvelope,
) {
    let worker_cid = format!("delegate-relay-{}", env.id);
    let step = (|| -> Result<(String, String, Option<String>), String> {
        let kind = crate::agents::ensure_enabled(store, &env.to_agent)?;
        let model = resolve_local_worker_model(app, store, &env.to_agent)?;
        let root = ensure_relay_worker_session(store, group_id, &env.to_agent, &worker_cid)?;
        let before = if env.mode == "write" {
            capture_workspace_tree(&root).ok()
        } else {
            None
        };
        let prompt = build_relay_worker_prompt(&env);
        let adapter = crate::providers::resolve(&kind)?;
        adapter.send_with_context(app, store, &worker_cid, &model, &prompt, "user", None)?;
        Ok((root, model, before))
    })();
    match step {
        Ok((workspace_root, _model, before_tree)) => {
            let _ = upsert_inbound_subagent_run(store, group_id, &env, "running", None, None);
            if let Ok(mut map) = in_flight_claims().lock() {
                map.insert(
                    env.id.clone(),
                    InFlightRelayClaim {
                        group_id: group_id.to_owned(),
                        envelope: env,
                        worker_cid,
                        workspace_root,
                        before_tree,
                    },
                );
            }
        }
        Err(err) => {
            let _ = complete_claimed_envelope_with(
                store, transport, group_id, &env, "failed", &err, None,
            )
            .await;
        }
    }
}

fn build_relay_worker_prompt(env: &crate::relay_protocol::RelayEnvelope) -> String {
    let instruction = env
        .context_slice
        .get("instruction")
        .and_then(Value::as_str)
        .unwrap_or(&env.title);
    let docs = env
        .context_slice
        .get("shared_records")
        .and_then(Value::as_array)
        .filter(|a| !a.is_empty())
        .map(|arr| serde_json::to_string_pretty(arr).unwrap_or_default())
        .unwrap_or_else(|| "（无附加公共文档摘要）".into());
    let mode_rule = if env.mode == "write" {
        "允许在本机工作区修改代码，完成后总结关键修改与验证结果。"
    } else {
        "本次为只读分析/评审任务，请勿修改任何本地文件。"
    };
    format!(
        "来自共享协作群成员 @{} 的远端切片任务《{}》。\n\
         执行约束：{mode_rule}不要再次对外委派，回复控制在 1500 字以内。\n\n\
         公共文档摘要：\n{docs}\n\n\
         本次指令：\n{instruction}",
        env.from_handle, env.title
    )
}

#[cfg(test)]
mod tests;
