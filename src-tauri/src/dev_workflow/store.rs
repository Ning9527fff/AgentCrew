use super::fs_guard::sha256_hex;
use crate::storage::Store;
use rusqlite::{params, Connection, OptionalExtension, Row, Transaction, TransactionBehavior};
use serde::{Deserialize, Serialize};

pub(super) const TIER_LIGHT: &str = "light";
pub(super) const TIER_STANDARD: &str = "standard";
pub(super) const TIER_STRICT: &str = "strict";
const TIERS: [&str; 3] = [TIER_LIGHT, TIER_STANDARD, TIER_STRICT];

pub(super) const ROLE_MODE_SINGLE: &str = "single";
pub(super) const ROLE_MODE_DUAL: &str = "dual";
pub(super) const ROLE_MODE_TRIPLE: &str = "triple";

pub(super) const WORKFLOW_STATUS_BOOTSTRAPPING: &str = "bootstrapping";
/// Reached once the project's workflow files are in place.
pub(super) const WORKFLOW_STATUS_READY: &str = "ready";

pub(super) const PROJECT_MISSING_OR_REMOVED_ERROR: &str = "项目不存在或已移除。";

/// Same limit as project, private and group session names, so a dev session
/// name fits wherever the other session names are shown.
const MAX_SESSION_NAME_CHARS: usize = 40;
/// Model ids are free-form provider strings with no fixed format. The cap only
/// stops a malformed request from storing an arbitrarily long value.
const MAX_MODEL_BYTES: usize = 200;
/// Same length limit as the shape check in `reasoning::save`. Only the shape is
/// checked here; whether the agent supports the level is decided when it is used.
const MAX_EFFORT_BYTES: usize = 32;

const PROJECT_SELECT: &str =
    "SELECT d.project_id, p.name, p.primary_root, d.tier, d.workflow_status, d.archived,
        (SELECT COUNT(*) FROM dev_sessions s WHERE s.project_id=d.project_id AND s.archived=0),
        d.created_at, d.updated_at
     FROM dev_projects d JOIN projects p ON p.id=d.project_id";

const SESSION_SELECT: &str =
    "SELECT conversation_id, project_id, group_id, name, archived, role_mode,
        architect_agent, architect_model, architect_effort,
        coder_agent, coder_model, coder_effort,
        reviewer_agent, reviewer_model, reviewer_effort,
        created_at
     FROM dev_sessions";

#[derive(Debug, Clone, Serialize)]
pub struct DevProject {
    pub project_id: String,
    pub name: String,
    pub primary_root: String,
    pub tier: String,
    pub workflow_status: String,
    pub archived: bool,
    /// Number of dev sessions that are not archived.
    pub session_count: u32,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct RoleBinding {
    pub agent: String,
    pub model: String,
    pub effort: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct DevSessionRoles {
    pub architect: RoleBinding,
    pub coder: Option<RoleBinding>,
    pub reviewer: Option<RoleBinding>,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct DevRolePlan {
    pub role_mode: String,
    pub candidate_agents: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct DevSession {
    /// The id of the underlying `conversations` row.
    pub id: String,
    pub project_id: String,
    pub group_id: Option<String>,
    pub name: String,
    pub archived: bool,
    pub role_mode: String,
    pub roles: DevSessionRoles,
    pub created_at: String,
}

fn project_from_row(row: &Row<'_>) -> rusqlite::Result<DevProject> {
    Ok(DevProject {
        project_id: row.get(0)?,
        name: row.get(1)?,
        primary_root: row.get(2)?,
        tier: row.get(3)?,
        workflow_status: row.get(4)?,
        archived: row.get(5)?,
        session_count: row.get(6)?,
        created_at: row.get(7)?,
        updated_at: row.get(8)?,
    })
}

/// Reads the agent, model and effort columns of one role, starting at `first_column`.
fn role_from_row(row: &Row<'_>, first_column: usize) -> rusqlite::Result<RoleBinding> {
    Ok(RoleBinding {
        agent: row.get(first_column)?,
        model: row.get(first_column + 1)?,
        effort: row.get(first_column + 2)?,
    })
}

fn optional_role_from_row(
    row: &Row<'_>,
    first_column: usize,
) -> rusqlite::Result<Option<RoleBinding>> {
    let agent: Option<String> = row.get(first_column)?;
    let model: Option<String> = row.get(first_column + 1)?;
    let effort: Option<String> = row.get(first_column + 2)?;
    Ok(agent.zip(model).map(|(agent, model)| RoleBinding {
        agent,
        model,
        effort,
    }))
}

fn session_from_row(row: &Row<'_>) -> rusqlite::Result<DevSession> {
    Ok(DevSession {
        id: row.get(0)?,
        project_id: row.get(1)?,
        group_id: row.get(2)?,
        name: row.get(3)?,
        archived: row.get(4)?,
        role_mode: row.get(5)?,
        roles: DevSessionRoles {
            architect: role_from_row(row, 6)?,
            coder: optional_role_from_row(row, 9)?,
            reviewer: optional_role_from_row(row, 12)?,
        },
        created_at: row.get(15)?,
    })
}

fn read_project(connection: &Connection, project_id: &str) -> Result<DevProject, String> {
    connection
        .query_row(
            &format!("{PROJECT_SELECT} WHERE d.project_id=?1"),
            [project_id],
            project_from_row,
        )
        .optional()
        .map_err(|e| e.to_string())?
        .ok_or_else(|| "开发项目不存在。".to_owned())
}

fn read_session(connection: &Connection, id: &str) -> Result<DevSession, String> {
    connection
        .query_row(
            &format!("{SESSION_SELECT} WHERE conversation_id=?1"),
            [id],
            session_from_row,
        )
        .map_err(|e| e.to_string())
}

fn validate_name(value: &str) -> Result<&str, String> {
    let value = value.trim();
    if value.is_empty() || value.chars().count() > MAX_SESSION_NAME_CHARS {
        return Err("会话名称请填写 1–40 个字。".into());
    }
    Ok(value)
}

/// Checks one role and returns the binding as it is stored: the model is trimmed
/// and an empty effort becomes `None`.
fn normalize_role(store: &Store, role: &RoleBinding) -> Result<RoleBinding, String> {
    crate::agents::ensure_enabled(store, &role.agent)?;

    let model = role.model.trim();
    if model.is_empty() || model.len() > MAX_MODEL_BYTES {
        return Err("请为每个角色选择模型。".into());
    }

    let effort = role.effort.as_deref().filter(|effort| !effort.is_empty());
    if let Some(effort) = effort {
        let is_lowercase_word = effort.bytes().all(|byte| byte.is_ascii_lowercase());
        if effort.len() > MAX_EFFORT_BYTES || !is_lowercase_word {
            return Err("请选择有效的思考模式。".into());
        }
    }

    Ok(RoleBinding {
        agent: role.agent.clone(),
        model: model.to_owned(),
        effort: effort.map(str::to_owned),
    })
}

fn role_mode(candidate_count: usize) -> Result<&'static str, String> {
    match candidate_count {
        0 => Err("当前没有可用的已启用 Agent。".into()),
        1 => Ok(ROLE_MODE_SINGLE),
        2 => Ok(ROLE_MODE_DUAL),
        _ => Ok(ROLE_MODE_TRIPLE),
    }
}

/// Returns the group id to store in `dev_sessions.group_id` and the ids of the
/// agents a role may be bound to. The group id is the top-level parent of the
/// given group or group session, or `None` when no group is given. With a group
/// the candidates are its members that pass `ensure_enabled`; without one they
/// are the enabled, active agents of this machine with a supported provider.
/// A group bound to another project is an error.
fn candidate_agents(
    store: &Store,
    project_id: &str,
    group_id: Option<&str>,
) -> Result<(Option<String>, Vec<String>), String> {
    let group_id = group_id.map(str::trim).filter(|id| !id.is_empty());
    if let Some(raw_group_id) = group_id {
        let parent_group_id = store.parent_group_id(raw_group_id)?;
        let group = store.group(&parent_group_id)?;
        if let Some(bound_project_id) = group.project_id.as_deref() {
            if bound_project_id != project_id {
                return Err("所选群聊不属于当前开发项目。".into());
            }
        }
        let candidates = group
            .members
            .into_iter()
            .filter(|member| crate::agents::ensure_enabled(store, member).is_ok())
            .collect();
        return Ok((Some(parent_group_id), candidates));
    }

    let connection = store.connect()?;
    let mut statement = connection
        .prepare(
            "SELECT id, provider_kind FROM agents
             WHERE enabled=1 AND registration_state='active'
             ORDER BY created_at, id",
        )
        .map_err(|e| e.to_string())?;
    let rows = statement
        .query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })
        .map_err(|e| e.to_string())?;
    let candidates = rows
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?
        .into_iter()
        .filter(|(_, provider_kind)| crate::agents::supported(provider_kind))
        .map(|(id, _)| id)
        .collect();
    Ok((None, candidates))
}

fn validate_role_binding(
    store: &Store,
    role: &RoleBinding,
    candidates: &[String],
) -> Result<RoleBinding, String> {
    let normalized = normalize_role(store, role)?;
    if !candidates
        .iter()
        .any(|candidate| candidate == &normalized.agent)
    {
        return Err("所选角色 Agent 不在当前可用范围内。".into());
    }
    Ok(normalized)
}

/// Returns the dev project when a new session may be started in it.
fn project_accepting_sessions(store: &Store, project_id: &str) -> Result<DevProject, String> {
    let project = get_project(store, project_id)?;
    if is_project_missing_or_removed(store, project_id)? {
        return Err(PROJECT_MISSING_OR_REMOVED_ERROR.into());
    }
    if project.archived {
        return Err("开发项目已归档，请恢复后再新建会话。".into());
    }
    Ok(project)
}

/// Resolves the candidate pool and the role mode it implies, together with the
/// group id as it is stored: the top-level parent group, or `None`. The caller
/// checks the project first.
fn role_plan_for(
    store: &Store,
    project_id: &str,
    group_id: Option<&str>,
) -> Result<(Option<String>, DevRolePlan), String> {
    let (normalized_group_id, candidate_agents) = candidate_agents(store, project_id, group_id)?;
    let role_mode = role_mode(candidate_agents.len())?;
    Ok((
        normalized_group_id,
        DevRolePlan {
            role_mode: role_mode.to_owned(),
            candidate_agents,
        },
    ))
}

pub(super) fn role_plan(
    store: &Store,
    project_id: &str,
    group_id: Option<&str>,
) -> Result<DevRolePlan, String> {
    project_accepting_sessions(store, project_id)?;
    role_plan_for(store, project_id, group_id).map(|(_, plan)| plan)
}

/// Tells whether the project is absent from the project list, either because it
/// was removed or because no such project exists. Removal is a soft delete, so a
/// removed project keeps its dev sessions and records readable; callers that
/// must tell the two cases apart need their own lookup.
pub(super) fn is_project_missing_or_removed(
    store: &Store,
    project_id: &str,
) -> Result<bool, String> {
    let is_listed: bool = store
        .connect()?
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM projects WHERE id=?1 AND removed_at IS NULL)",
            [project_id],
            |row| row.get(0),
        )
        .map_err(|e| e.to_string())?;
    Ok(!is_listed)
}

pub(super) fn list_projects(
    store: &Store,
    include_archived: bool,
) -> Result<Vec<DevProject>, String> {
    let connection = store.connect()?;
    let mut statement = connection
        .prepare(&format!(
            "{PROJECT_SELECT}
             WHERE p.removed_at IS NULL AND (?1 OR d.archived=0)
             ORDER BY d.created_at, d.project_id"
        ))
        .map_err(|e| e.to_string())?;
    let rows = statement
        .query_map([include_archived], project_from_row)
        .map_err(|e| e.to_string())?;
    rows.collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())
}

pub(super) fn add_project(
    store: &Store,
    project_id: &str,
    tier: Option<&str>,
) -> Result<DevProject, String> {
    if is_project_missing_or_removed(store, project_id)? {
        return Err(PROJECT_MISSING_OR_REMOVED_ERROR.into());
    }

    let tier = tier.unwrap_or(TIER_STANDARD);
    if !TIERS.contains(&tier) {
        return Err("审查档位无效。".into());
    }

    // An already registered project, archived or not, keeps every column as it is.
    let connection = store.connect()?;
    connection
        .execute(
            "INSERT INTO dev_projects(project_id,tier,workflow_status) VALUES(?1,?2,?3)
             ON CONFLICT(project_id) DO NOTHING",
            params![project_id, tier, WORKFLOW_STATUS_BOOTSTRAPPING],
        )
        .map_err(|e| e.to_string())?;
    read_project(&connection, project_id)
}

pub(super) fn get_project(store: &Store, project_id: &str) -> Result<DevProject, String> {
    let connection = store.connect()?;
    read_project(&connection, project_id)
}

pub(super) fn get_session(store: &Store, id: &str) -> Result<DevSession, String> {
    let connection = store.connect()?;
    read_session(&connection, id)
}

pub(crate) fn verify_dev_session(
    store: &Store,
    project_id: &str,
    id: &str,
) -> Result<bool, String> {
    let exists: Option<String> = store
        .connect()?
        .query_row(
            "SELECT project_id FROM dev_sessions WHERE conversation_id=?1",
            [id],
            |row| row.get(0),
        )
        .optional()
        .map_err(|e| e.to_string())?;
    match exists {
        Some(bound_project) if bound_project == project_id => Ok(true),
        Some(_) => Err("会话不存在或不属于当前项目。".into()),
        None => Ok(false),
    }
}

pub(crate) fn ensure_dev_session_open(store: &Store, conversation: &str) -> Result<(), String> {
    let archived: Option<bool> = store
        .connect()?
        .query_row(
            "SELECT archived FROM dev_sessions WHERE conversation_id=?1",
            [conversation],
            |row| row.get(0),
        )
        .optional()
        .map_err(|e| e.to_string())?;
    if archived == Some(true) {
        Err("开发会话已归档，请恢复后再发送消息。".into())
    } else {
        Ok(())
    }
}

pub(crate) fn dev_session_project_id(
    store: &Store,
    conversation: &str,
) -> Result<Option<String>, String> {
    store
        .connect()?
        .query_row(
            "SELECT project_id FROM dev_sessions WHERE conversation_id=?1",
            [conversation],
            |row| row.get(0),
        )
        .optional()
        .map_err(|e| e.to_string())
}

pub(super) fn list_sessions(store: &Store, project_id: &str) -> Result<Vec<DevSession>, String> {
    let connection = store.connect()?;
    read_project(&connection, project_id)?;

    let mut statement = connection
        .prepare(&format!(
            "{SESSION_SELECT} WHERE project_id=?1 ORDER BY created_at DESC, conversation_id"
        ))
        .map_err(|e| e.to_string())?;
    let rows = statement
        .query_map([project_id], session_from_row)
        .map_err(|e| e.to_string())?;
    rows.collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())
}

pub(super) fn create_session(
    store: &Store,
    project_id: &str,
    name: &str,
    roles: &DevSessionRoles,
    group_id: Option<&str>,
) -> Result<DevSession, String> {
    // Phase 1: validate the project, the name, the candidate pool and every role
    // before opening the write transaction. Each mode checks which roles are
    // given before it checks the bindings themselves.
    let project = project_accepting_sessions(store, project_id)?;
    let name = validate_name(name)?;
    let (group_id, plan) = role_plan_for(store, project_id, group_id)?;
    let candidates = plan.candidate_agents.as_slice();
    let (architect, coder, reviewer) = match plan.role_mode.as_str() {
        ROLE_MODE_SINGLE => {
            if roles.coder.is_some() || roles.reviewer.is_some() {
                return Err("单 Agent 模式直接通过主会话执行，无需指定开发或审查角色。".into());
            }
            let architect = validate_role_binding(store, &roles.architect, candidates)?;
            (architect, None, None)
        }
        ROLE_MODE_DUAL => {
            let coder = roles
                .coder
                .as_ref()
                .ok_or("双 Agent 模式请显式指定规划者与开发测试两个角色。")?;
            if roles.reviewer.is_some() {
                return Err("双 Agent 模式不单独指定第三审查角色。".into());
            }
            let architect = validate_role_binding(store, &roles.architect, candidates)?;
            let coder = validate_role_binding(store, coder, candidates)?;
            if architect.agent == coder.agent {
                return Err("双 Agent 模式下规划者与开发测试须指定不同的 Agent。".into());
            }
            (architect, Some(coder), None)
        }
        ROLE_MODE_TRIPLE => {
            let (Some(coder), Some(reviewer)) = (roles.coder.as_ref(), roles.reviewer.as_ref())
            else {
                return Err("三角色模式请显式指定规划者、实现者与审查者三个角色。".into());
            };
            let architect = validate_role_binding(store, &roles.architect, candidates)?;
            let coder = validate_role_binding(store, coder, candidates)?;
            let reviewer = validate_role_binding(store, reviewer, candidates)?;
            (architect, Some(coder), Some(reviewer))
        }
        _ => return Err("开发会话角色模式无效。".into()),
    };

    // Phase 2: insert the conversation and its dev session registration together.
    let id = uuid::Uuid::new_v4().to_string();
    let mut connection = store.connect()?;
    let tx = connection
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|e| e.to_string())?;
    // conversations.project_id is unique and reserved for the project's default
    // conversation, so the dev session belongs to the project through dev_sessions only.
    tx.execute(
        "INSERT INTO conversations(id,workspace_path) VALUES(?1,?2)",
        params![id, project.primary_root],
    )
    .map_err(|e| e.to_string())?;
    tx.execute(
        "INSERT INTO dev_sessions(conversation_id,project_id,group_id,name,role_mode,
            architect_agent,architect_model,architect_effort,
            coder_agent,coder_model,coder_effort,
            reviewer_agent,reviewer_model,reviewer_effort)
         VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14)",
        params![
            id,
            project_id,
            group_id,
            name,
            plan.role_mode,
            architect.agent,
            architect.model,
            architect.effort,
            coder.as_ref().map(|role| role.agent.as_str()),
            coder.as_ref().map(|role| role.model.as_str()),
            coder.as_ref().and_then(|role| role.effort.as_deref()),
            reviewer.as_ref().map(|role| role.agent.as_str()),
            reviewer.as_ref().map(|role| role.model.as_str()),
            reviewer.as_ref().and_then(|role| role.effort.as_deref()),
        ],
    )
    .map_err(|e| e.to_string())?;
    tx.commit().map_err(|e| e.to_string())?;

    read_session(&connection, &id)
}

pub(super) fn update_session(
    store: &Store,
    project_id: &str,
    id: &str,
    name: &str,
    archived: bool,
) -> Result<DevSession, String> {
    let name = validate_name(name)?;
    // has_active and has_pending_contract take their own connections, so they run
    // before the write transaction instead of inside it.
    let has_active_delegation = archived && crate::delegation::has_active(store, id)?;
    let has_pending_contract = archived && super::contracts::has_pending_contract(store, id)?;

    let mut connection = store.connect()?;
    let tx = connection
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|e| e.to_string())?;
    let was_archived: Option<bool> = tx
        .query_row(
            "SELECT archived FROM dev_sessions WHERE conversation_id=?1 AND project_id=?2",
            params![id, project_id],
            |row| row.get(0),
        )
        .optional()
        .map_err(|e| e.to_string())?;
    let was_archived = was_archived.ok_or("会话不属于当前开发项目。")?;
    let is_archiving = archived && !was_archived;
    if is_archiving
        && (has_active_delegation
            || has_pending_contract
            || crate::project_sessions::session_busy(&tx, id)?)
    {
        return Err("请先完成或停止本会话的任务，再归档。".into());
    }
    tx.execute(
        "UPDATE dev_sessions SET name=?3,archived=?4 WHERE conversation_id=?1 AND project_id=?2",
        params![id, project_id, name, archived],
    )
    .map_err(|e| e.to_string())?;
    tx.commit().map_err(|e| e.to_string())?;

    read_session(&connection, id)
}

/// One file as it is written to the mirror table in a single operation.
pub(super) struct ArtifactContent<'a> {
    /// Relative to `.agentcrew/workflow/`, '/' separated.
    pub rel_path: &'a str,
    pub kind: &'a str,
    pub content: &'a str,
}

#[derive(Debug, Clone, Serialize)]
pub struct DevWorkflowArtifact {
    pub rel_path: String,
    pub kind: String,
    pub session_id: Option<String>,
    /// Length of the mirrored content in bytes.
    pub size: u64,
    pub updated_at: String,
}

/// The materialized tree is the authority for these rows, so the session that
/// wrote a row last is cleared when the row is overwritten.
const WRITE_ARTIFACT_SQL: &str = "INSERT INTO dev_workflow_artifacts(project_id,rel_path,session_id,kind,content,sha256,updated_at) VALUES(?1,?2,NULL,?3,?4,?5,strftime('%Y-%m-%dT%H:%M:%fZ','now')) ON CONFLICT(project_id,rel_path) DO UPDATE SET session_id=NULL,kind=excluded.kind,content=excluded.content,sha256=excluded.sha256,updated_at=excluded.updated_at";

/// An archive mirrors files an agent may have written, so an overwritten row
/// keeps the session it is attributed to.
const MIRROR_ARTIFACT_SQL: &str = "INSERT INTO dev_workflow_artifacts(project_id,rel_path,session_id,kind,content,sha256,updated_at) VALUES(?1,?2,NULL,?3,?4,?5,strftime('%Y-%m-%dT%H:%M:%fZ','now')) ON CONFLICT(project_id,rel_path) DO UPDATE SET kind=excluded.kind,content=excluded.content,sha256=excluded.sha256,updated_at=excluded.updated_at";

pub(super) fn write_artifacts(
    tx: &Transaction<'_>,
    project_id: &str,
    files: &[ArtifactContent<'_>],
) -> Result<(), String> {
    write_artifact_rows(tx, WRITE_ARTIFACT_SQL, project_id, files)
}

pub(super) fn mirror_artifacts(
    tx: &Transaction<'_>,
    project_id: &str,
    files: &[ArtifactContent<'_>],
) -> Result<(), String> {
    write_artifact_rows(tx, MIRROR_ARTIFACT_SQL, project_id, files)
}

fn write_artifact_rows(
    tx: &Transaction<'_>,
    sql: &str,
    project_id: &str,
    files: &[ArtifactContent<'_>],
) -> Result<(), String> {
    let mut statement = tx.prepare_cached(sql).map_err(|e| e.to_string())?;
    for file in files {
        statement
            .execute(params![
                project_id,
                file.rel_path,
                file.kind,
                file.content,
                sha256_hex(file.content.as_bytes()),
            ])
            .map_err(|e| e.to_string())?;
    }
    Ok(())
}

pub(super) fn list_artifacts(
    store: &Store,
    project_id: &str,
) -> Result<Vec<DevWorkflowArtifact>, String> {
    let connection = store.connect()?;
    let mut statement = connection
        .prepare(
            "SELECT rel_path, kind, session_id, length(CAST(content AS BLOB)), updated_at
             FROM dev_workflow_artifacts WHERE project_id=?1 ORDER BY rel_path",
        )
        .map_err(|e| e.to_string())?;
    let rows = statement
        .query_map([project_id], |row| {
            Ok(DevWorkflowArtifact {
                rel_path: row.get(0)?,
                kind: row.get(1)?,
                session_id: row.get(2)?,
                size: row.get::<_, i64>(3)? as u64,
                updated_at: row.get(4)?,
            })
        })
        .map_err(|e| e.to_string())?;
    rows.collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())
}

pub(super) fn artifact_content(
    store: &Store,
    project_id: &str,
    rel_path: &str,
) -> Result<Option<String>, String> {
    store
        .connect()?
        .query_row(
            "SELECT content FROM dev_workflow_artifacts WHERE project_id=?1 AND rel_path=?2",
            params![project_id, rel_path],
            |row| row.get(0),
        )
        .optional()
        .map_err(|e| e.to_string())
}

/// `rel_path`, `content` and `sha256` of every mirrored file, ordered by path.
pub(super) fn artifact_rows(
    store: &Store,
    project_id: &str,
) -> Result<Vec<(String, String, String)>, String> {
    let connection = store.connect()?;
    let mut statement = connection
        .prepare(
            "SELECT rel_path, content, sha256 FROM dev_workflow_artifacts
             WHERE project_id=?1 ORDER BY rel_path",
        )
        .map_err(|e| e.to_string())?;
    let rows = statement
        .query_map([project_id], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?))
        })
        .map_err(|e| e.to_string())?;
    rows.collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())
}

/// Marks the project's workflow files as in place and stores the scan and the
/// configuration they were rendered from.
pub(super) fn mark_project_workflow_ready(
    tx: &Transaction<'_>,
    project_id: &str,
    scan_summary_json: &str,
    workflow_config_json: &str,
) -> Result<(), String> {
    tx.execute(
        "UPDATE dev_projects SET workflow_status=?2,scan_summary_json=?3,workflow_config_json=?4,
            updated_at=strftime('%Y-%m-%dT%H:%M:%fZ','now')
         WHERE project_id=?1",
        params![
            project_id,
            WORKFLOW_STATUS_READY,
            scan_summary_json,
            workflow_config_json,
        ],
    )
    .map_err(|e| e.to_string())?;
    Ok(())
}

pub(super) fn set_project_archived(
    store: &Store,
    project_id: &str,
    archived: bool,
) -> Result<DevProject, String> {
    let connection = store.connect()?;
    connection
        .execute(
            "UPDATE dev_projects SET archived=?2,updated_at=strftime('%Y-%m-%dT%H:%M:%fZ','now')
             WHERE project_id=?1",
            params![project_id, archived],
        )
        .map_err(|e| e.to_string())?;
    read_project(&connection, project_id)
}
