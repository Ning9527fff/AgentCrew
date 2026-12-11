use super::dispatch::{dispatch_remote_envelope_with, RemoteDispatchInput};
use super::evolution::{build_evolution_snapshot, SubagentEvolutionSnapshot};
use super::governance::{
    list_shared_docs, run_creator_subagent_with, shared_doc_upsert_with, GroupSharedDoc,
};
use super::http::RelayTransport;
use super::ideas::{idea_delete_with, idea_upsert_with, list_group_ideas, GroupIdea};
use super::patches::{
    apply_patch_stream, check_patch_stream, list_patch_streams, reject_patch_stream,
    RelayPatchStream,
};
use super::store::{
    clear_account_token, ensure_local_group_for_room, list_accounts, load_group_status,
    normalize_server_url, persist_room_binding, precheck_local_group, prepare_exposed_agents,
    reconcile_completed_envelopes, refresh_cached_peers, require_active_account,
    require_active_token, save_account, update_exposed_and_peers, RelayAccountView,
    SharedGroupStatus,
};
use super::sync::{sync_group_once, RelaySyncSummary};
use crate::relay_protocol::{
    validate_handle, CreateRoomRequest, ExposedAgentSpec, JoinRoomRequest, LoginRequest,
    RegisterRequest, RelayEnvelope, UpdateRoomAgentsRequest,
};
use crate::storage::Store;
use std::path::Path;
use tauri::Manager;

pub(super) async fn register_with(
    store: &Store,
    transport: &RelayTransport,
    server_url: &str,
    handle: &str,
    display_name: &str,
    password: &str,
) -> Result<RelayAccountView, String> {
    let server_url = normalize_server_url(server_url)?;
    let handle = validate_handle(handle)?;
    let trimmed_display = display_name.trim();
    let final_display = if trimmed_display.is_empty() {
        handle.clone()
    } else {
        trimmed_display.to_owned()
    };
    let auth = transport
        .register(
            &server_url,
            &RegisterRequest {
                handle,
                display_name: final_display,
                password: password.to_owned(),
            },
        )
        .await?;
    save_account(
        store,
        &server_url,
        &auth.user_id,
        &auth.handle,
        &auth.display_name,
        &auth.auth_token,
    )
}

pub(super) async fn login_with(
    store: &Store,
    transport: &RelayTransport,
    server_url: &str,
    handle: &str,
    password: &str,
) -> Result<RelayAccountView, String> {
    let server_url = normalize_server_url(server_url)?;
    let handle = validate_handle(handle)?;
    let auth = transport
        .login(
            &server_url,
            &LoginRequest {
                handle,
                password: password.to_owned(),
            },
        )
        .await?;
    save_account(
        store,
        &server_url,
        &auth.user_id,
        &auth.handle,
        &auth.display_name,
        &auth.auth_token,
    )
}

pub(super) async fn logout_with(
    store: &Store,
    transport: &RelayTransport,
    server_url: &str,
) -> Result<(), String> {
    let server_url = normalize_server_url(server_url)?;
    if let Some(prev_token) = clear_account_token(store, &server_url)? {
        // Best-effort remote session revocation; local credentials are already scrubbed.
        let _ = transport.logout(&server_url, &prev_token).await;
    }
    Ok(())
}

pub(super) async fn room_create_with(
    store: &Store,
    transport: &RelayTransport,
    server_url: &str,
    name: &str,
    mode: &str,
    local_group_id: Option<&str>,
    exposed_agents: Vec<ExposedAgentSpec>,
    groups_dir: Option<&Path>,
) -> Result<SharedGroupStatus, String> {
    // Phase 1: validate endpoint, credentials, local group binding, and exposed agents locally.
    let server_url = normalize_server_url(server_url)?;
    let trimmed_name = name.trim();
    if trimmed_name.is_empty() || trimmed_name.chars().count() > 80 {
        return Err("协作房间名称长度需在 1–80 个字符之间。".into());
    }
    let token = require_active_token(store, &server_url)?;
    let target_group = precheck_local_group(store, local_group_id, &server_url, true)?;
    let prepared_agents = prepare_exposed_agents(store, &exposed_agents)?;

    // Phase 2: create room, upload room-scoped exposed agents, and pull initial roster.
    let room_mode = if mode.trim().is_empty() {
        "collaboration".to_owned()
    } else {
        mode.trim().to_owned()
    };
    let summary = transport
        .create_room(
            &server_url,
            &token,
            &CreateRoomRequest {
                name: trimmed_name.to_owned(),
                mode: room_mode,
            },
        )
        .await?;
    transport
        .put_room_agents(
            &server_url,
            &token,
            &summary.room_id,
            &UpdateRoomAgentsRequest {
                agents: prepared_agents.clone(),
            },
        )
        .await?;
    let roster = transport
        .get_room_roster(&server_url, &token, &summary.room_id)
        .await?;

    // Phase 3: bind or create the local group and persist room metadata + peer roster.
    let group_id = ensure_local_group_for_room(
        store,
        target_group,
        &server_url,
        &summary.room_id,
        &summary.name,
        &prepared_agents,
        groups_dir,
    )?;
    let status = persist_room_binding(
        store,
        &group_id,
        &server_url,
        &summary.room_id,
        &summary.name,
        &summary.mode,
        &summary.invite_code,
        &summary.creator_handle,
        summary.role == "creator",
        &prepared_agents,
        &roster.agents,
    )?;
    crate::events::emit_groups_sync(Some(&group_id));
    Ok(status)
}

pub(super) async fn room_join_with(
    store: &Store,
    transport: &RelayTransport,
    server_url: &str,
    invite_code: &str,
    local_group_id: Option<&str>,
    exposed_agents: Vec<ExposedAgentSpec>,
    groups_dir: Option<&Path>,
) -> Result<SharedGroupStatus, String> {
    let server_url = normalize_server_url(server_url)?;
    let code = invite_code.trim().to_ascii_uppercase();
    if code.is_empty() {
        return Err("邀请码不能为空。".into());
    }
    let token = require_active_token(store, &server_url)?;
    let target_group = precheck_local_group(store, local_group_id, &server_url, false)?;
    let prepared_agents = prepare_exposed_agents(store, &exposed_agents)?;

    let summary = transport
        .join_room(&server_url, &token, &JoinRoomRequest { invite_code: code })
        .await?;
    transport
        .put_room_agents(
            &server_url,
            &token,
            &summary.room_id,
            &UpdateRoomAgentsRequest {
                agents: prepared_agents.clone(),
            },
        )
        .await?;
    let roster = transport
        .get_room_roster(&server_url, &token, &summary.room_id)
        .await?;

    let group_id = ensure_local_group_for_room(
        store,
        target_group,
        &server_url,
        &summary.room_id,
        &summary.name,
        &prepared_agents,
        groups_dir,
    )?;
    let status = persist_room_binding(
        store,
        &group_id,
        &server_url,
        &summary.room_id,
        &summary.name,
        &summary.mode,
        &summary.invite_code,
        &summary.creator_handle,
        summary.role == "creator",
        &prepared_agents,
        &roster.agents,
    )?;
    crate::events::emit_groups_sync(Some(&group_id));
    Ok(status)
}

pub(super) async fn room_update_agents_with(
    store: &Store,
    transport: &RelayTransport,
    raw_group_id: &str,
    exposed_agents: Vec<ExposedAgentSpec>,
) -> Result<SharedGroupStatus, String> {
    let group_id = store.parent_group_id(raw_group_id.trim())?;
    let current = load_group_status(store, &group_id)?
        .ok_or_else(|| "该群聊尚未绑定共享协作房间。".to_owned())?;
    let token = require_active_token(store, &current.server_url)?;
    let prepared_agents = prepare_exposed_agents(store, &exposed_agents)?;

    transport
        .put_room_agents(
            &current.server_url,
            &token,
            &current.room_id,
            &UpdateRoomAgentsRequest {
                agents: prepared_agents.clone(),
            },
        )
        .await?;
    let roster = transport
        .get_room_roster(&current.server_url, &token, &current.room_id)
        .await?;

    let updated = update_exposed_and_peers(store, &group_id, &prepared_agents, &roster.agents)?;
    crate::events::emit_groups_sync(Some(&group_id));
    Ok(updated)
}

pub(super) async fn group_status_with(
    store: &Store,
    transport: &RelayTransport,
    raw_group_id: &str,
) -> Result<Option<SharedGroupStatus>, String> {
    let Some(mut cached) = load_group_status(store, raw_group_id)? else {
        return Ok(None);
    };
    if let Ok(token) = require_active_token(store, &cached.server_url) {
        if let Ok(roster) = transport
            .get_room_roster(&cached.server_url, &token, &cached.room_id)
            .await
        {
            let _ = refresh_cached_peers(store, &cached.group_id, &roster.agents);
            cached.peers = roster.agents;
        }
    }
    Ok(Some(cached))
}

#[tauri::command]
pub async fn relay_account_list(app: tauri::AppHandle) -> Result<Vec<RelayAccountView>, String> {
    tauri::async_runtime::spawn_blocking(move || list_accounts(&app.state::<Store>()))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn relay_register(
    app: tauri::AppHandle,
    server_url: String,
    handle: String,
    display_name: String,
    password: String,
) -> Result<RelayAccountView, String> {
    let transport = RelayTransport::production()?;
    let store = app.state::<Store>();
    register_with(
        &store,
        &transport,
        &server_url,
        &handle,
        &display_name,
        &password,
    )
    .await
}

#[tauri::command]
pub async fn relay_login(
    app: tauri::AppHandle,
    server_url: String,
    handle: String,
    password: String,
) -> Result<RelayAccountView, String> {
    let transport = RelayTransport::production()?;
    let store = app.state::<Store>();
    login_with(&store, &transport, &server_url, &handle, &password).await
}

#[tauri::command]
pub async fn relay_logout(app: tauri::AppHandle, server_url: String) -> Result<(), String> {
    let transport = RelayTransport::production()?;
    let store = app.state::<Store>();
    logout_with(&store, &transport, &server_url).await
}

#[tauri::command]
pub async fn relay_room_create(
    app: tauri::AppHandle,
    server_url: String,
    name: String,
    mode: String,
    local_group_id: Option<String>,
    exposed_agents: Vec<ExposedAgentSpec>,
) -> Result<SharedGroupStatus, String> {
    let transport = RelayTransport::production()?;
    let store = app.state::<Store>();
    room_create_with(
        &store,
        &transport,
        &server_url,
        &name,
        &mode,
        local_group_id.as_deref(),
        exposed_agents,
        None,
    )
    .await
}

#[tauri::command]
pub async fn relay_room_join(
    app: tauri::AppHandle,
    server_url: String,
    invite_code: String,
    local_group_id: Option<String>,
    exposed_agents: Vec<ExposedAgentSpec>,
) -> Result<SharedGroupStatus, String> {
    let transport = RelayTransport::production()?;
    let store = app.state::<Store>();
    room_join_with(
        &store,
        &transport,
        &server_url,
        &invite_code,
        local_group_id.as_deref(),
        exposed_agents,
        None,
    )
    .await
}

#[tauri::command]
pub async fn relay_room_update_agents(
    app: tauri::AppHandle,
    group_id: String,
    exposed_agents: Vec<ExposedAgentSpec>,
) -> Result<SharedGroupStatus, String> {
    let transport = RelayTransport::production()?;
    let store = app.state::<Store>();
    room_update_agents_with(&store, &transport, &group_id, exposed_agents).await
}

#[tauri::command]
pub async fn relay_group_status(
    app: tauri::AppHandle,
    group_id: String,
) -> Result<Option<SharedGroupStatus>, String> {
    let transport = RelayTransport::production()?;
    let store = app.state::<Store>();
    group_status_with(&store, &transport, &group_id).await
}

pub(super) async fn envelope_list_with(
    store: &Store,
    transport: &RelayTransport,
    raw_group_id: &str,
) -> Result<Vec<RelayEnvelope>, String> {
    let group_id = store.parent_group_id(raw_group_id.trim())?;
    let binding = load_group_status(store, &group_id)?
        .ok_or_else(|| "该群聊尚未绑定共享协作房间。".to_owned())?;
    let (my_handle, token) = require_active_account(store, &binding.server_url)?;
    let list = transport
        .list_envelopes(&binding.server_url, &token, &binding.room_id, None)
        .await?;
    if reconcile_completed_envelopes(store, &group_id, &binding.room_id, &my_handle, &list)? > 0 {
        crate::events::emit_conversation_sync(&group_id);
    }
    Ok(list)
}

#[tauri::command]
pub async fn relay_sync_group(
    app: tauri::AppHandle,
    group_id: String,
) -> Result<RelaySyncSummary, String> {
    let transport = RelayTransport::production()?;
    let store = app.state::<Store>();
    let summary = sync_group_once(&store, &transport, &group_id).await?;
    let _ = envelope_list_with(&store, &transport, &group_id).await;
    Ok(summary)
}

#[allow(clippy::too_many_arguments)]
#[tauri::command]
pub async fn relay_dispatch_remote(
    app: tauri::AppHandle,
    group_id: String,
    to_handle: String,
    to_agent: String,
    kind: String,
    mode: String,
    title: String,
    instruction: String,
) -> Result<RelayEnvelope, String> {
    let transport = RelayTransport::production()?;
    let store = app.state::<Store>();
    dispatch_remote_envelope_with(
        &store,
        &transport,
        RemoteDispatchInput {
            group_id,
            to_handle,
            to_agent,
            kind,
            mode,
            title,
            instruction,
            from_agent: None,
            reply_to_envelope_id: None,
        },
    )
    .await
}

#[tauri::command]
pub async fn relay_envelope_list(
    app: tauri::AppHandle,
    group_id: String,
) -> Result<Vec<RelayEnvelope>, String> {
    let transport = RelayTransport::production()?;
    let store = app.state::<Store>();
    envelope_list_with(&store, &transport, &group_id).await
}

#[tauri::command]
pub async fn relay_idea_list(
    app: tauri::AppHandle,
    group_id: String,
) -> Result<Vec<GroupIdea>, String> {
    tauri::async_runtime::spawn_blocking(move || list_group_ideas(&app.state::<Store>(), &group_id))
        .await
        .map_err(|e| e.to_string())?
}

#[allow(clippy::too_many_arguments)]
#[tauri::command]
pub async fn relay_idea_upsert(
    app: tauri::AppHandle,
    group_id: String,
    id: Option<String>,
    title: String,
    summary: String,
    status: String,
    linked_outline_slug: Option<String>,
) -> Result<GroupIdea, String> {
    let transport = RelayTransport::production()?;
    let store = app.state::<Store>();
    idea_upsert_with(
        &store,
        &transport,
        &group_id,
        id.as_deref(),
        &title,
        &summary,
        &status,
        linked_outline_slug.as_deref(),
    )
    .await
}

#[tauri::command]
pub async fn relay_idea_delete(
    app: tauri::AppHandle,
    group_id: String,
    id: String,
) -> Result<(), String> {
    let transport = RelayTransport::production()?;
    let store = app.state::<Store>();
    idea_delete_with(&store, &transport, &group_id, &id).await
}

#[tauri::command]
pub async fn relay_shared_doc_list(
    app: tauri::AppHandle,
    group_id: String,
    doc_kind: Option<String>,
) -> Result<Vec<GroupSharedDoc>, String> {
    tauri::async_runtime::spawn_blocking(move || {
        list_shared_docs(&app.state::<Store>(), &group_id, doc_kind.as_deref())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn relay_shared_doc_upsert(
    app: tauri::AppHandle,
    group_id: String,
    doc_kind: String,
    slug: String,
    title: String,
    content: String,
) -> Result<GroupSharedDoc, String> {
    let transport = RelayTransport::production()?;
    let store = app.state::<Store>();
    shared_doc_upsert_with(
        &store, &transport, &group_id, &doc_kind, &slug, &title, &content,
    )
    .await
}

#[tauri::command]
pub async fn relay_run_creator_subagent(
    app: tauri::AppHandle,
    group_id: String,
    subagent_kind: String,
    agent_id: Option<String>,
    model: Option<String>,
) -> Result<GroupSharedDoc, String> {
    let transport = RelayTransport::production()?;
    let store = app.state::<Store>();
    run_creator_subagent_with(
        Some(&app),
        &store,
        &transport,
        &group_id,
        &subagent_kind,
        agent_id.as_deref(),
        model.as_deref(),
    )
    .await
}

#[tauri::command]
pub async fn relay_patch_list(
    app: tauri::AppHandle,
    group_id: String,
) -> Result<Vec<RelayPatchStream>, String> {
    tauri::async_runtime::spawn_blocking(move || {
        list_patch_streams(&app.state::<Store>(), &group_id)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn relay_patch_check(
    app: tauri::AppHandle,
    patch_id: String,
) -> Result<RelayPatchStream, String> {
    tauri::async_runtime::spawn_blocking(move || {
        check_patch_stream(&app.state::<Store>(), &patch_id)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn relay_patch_apply(
    app: tauri::AppHandle,
    patch_id: String,
) -> Result<RelayPatchStream, String> {
    tauri::async_runtime::spawn_blocking(move || {
        apply_patch_stream(&app.state::<Store>(), &patch_id)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn relay_patch_reject(
    app: tauri::AppHandle,
    patch_id: String,
    reason: Option<String>,
) -> Result<RelayPatchStream, String> {
    tauri::async_runtime::spawn_blocking(move || {
        reject_patch_stream(&app.state::<Store>(), &patch_id, reason)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn subagent_evolution_snapshot(
    app: tauri::AppHandle,
    conversation_id: String,
) -> Result<SubagentEvolutionSnapshot, String> {
    tauri::async_runtime::spawn_blocking(move || {
        build_evolution_snapshot(&app.state::<Store>(), &conversation_id)
    })
    .await
    .map_err(|e| e.to_string())?
}
