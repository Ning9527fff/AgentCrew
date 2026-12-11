use super::archive::{archive_project, restore_project};
use super::config::{default_config, WorkflowConfig};
use super::contracts::{self, DevContract};
use super::materialize::{self, MaterializeReport};
use super::render::render_workflow;
use super::scan::{scan_project, ScanSummary};
use super::store::{
    self, DevProject, DevRolePlan, DevSession, DevSessionRoles, DevWorkflowArtifact,
};
use crate::deepseek::ExecutionGate;
use crate::storage::Store;
use serde::Serialize;
use std::path::Path;
use tauri::Manager;

#[derive(Debug, Serialize)]
pub struct DevWorkflowPreview {
    pub scan: ScanSummary,
    pub config: WorkflowConfig,
    /// Path of every file that would be generated, relative to the project's
    /// `.agentcrew/workflow/` directory.
    pub files: Vec<String>,
}

/// Runs a synchronous store call off the IPC thread with the registered Store.
async fn run_blocking<T: Send + 'static>(
    app: tauri::AppHandle,
    action: impl FnOnce(&tauri::AppHandle, &Store) -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    tauri::async_runtime::spawn_blocking(move || action(&app, &app.state::<Store>()))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn dev_project_list(
    app: tauri::AppHandle,
    include_archived: Option<bool>,
) -> Result<Vec<DevProject>, String> {
    run_blocking(app, move |_, store| {
        store::list_projects(store, include_archived.unwrap_or(false))
    })
    .await
}

#[tauri::command]
pub async fn dev_project_add(
    app: tauri::AppHandle,
    project_id: String,
    tier: Option<String>,
) -> Result<DevProject, String> {
    run_blocking(app, move |app, store| {
        let gate = app.state::<ExecutionGate>();
        let _guard = gate.0.lock().map_err(|e| e.to_string())?;
        let project = store::add_project(store, &project_id, tier.as_deref())?;
        crate::events::emit_dev_sync();
        Ok(project)
    })
    .await
}

#[tauri::command]
pub async fn dev_session_list(
    app: tauri::AppHandle,
    project_id: String,
) -> Result<Vec<DevSession>, String> {
    run_blocking(app, move |_, store| {
        store::list_sessions(store, &project_id)
    })
    .await
}

#[tauri::command]
pub async fn dev_session_create(
    app: tauri::AppHandle,
    project_id: String,
    name: String,
    roles: DevSessionRoles,
    group_id: Option<String>,
) -> Result<DevSession, String> {
    run_blocking(app, move |app, store| {
        let gate = app.state::<ExecutionGate>();
        let _guard = gate.0.lock().map_err(|e| e.to_string())?;
        // The workflow tree is formed when the session starts. Holding the
        // gate means an archive cannot slip between this check and the insert.
        materialize::materialize(store, &project_id, false)?;
        let session =
            store::create_session(store, &project_id, &name, &roles, group_id.as_deref())?;
        crate::events::emit_dev_sync();
        Ok(session)
    })
    .await
}

#[tauri::command]
pub async fn dev_session_role_plan(
    app: tauri::AppHandle,
    project_id: String,
    group_id: Option<String>,
) -> Result<DevRolePlan, String> {
    run_blocking(app, move |_, store| {
        store::role_plan(store, &project_id, group_id.as_deref())
    })
    .await
}

#[tauri::command]
pub async fn dev_session_update(
    app: tauri::AppHandle,
    project_id: String,
    id: String,
    name: String,
    archived: bool,
) -> Result<DevSession, String> {
    run_blocking(app, move |app, store| {
        let gate = app.state::<ExecutionGate>();
        let _guard = gate.0.lock().map_err(|e| e.to_string())?;
        let session = store::update_session(store, &project_id, &id, &name, archived)?;
        crate::events::emit_dev_sync();
        Ok(session)
    })
    .await
}

/// Scans the project and renders its workflow in memory. Nothing is written to
/// the database or to the project directory. The directory comes from the
/// registered project, never from the caller.
fn preview_sync(store: &Store, project_id: &str) -> Result<DevWorkflowPreview, String> {
    let project = store::get_project(store, project_id)?;
    let scan = scan_project(Path::new(&project.primary_root))?;
    let config = default_config(&project.name, &project.tier, &scan)?;
    let files = render_workflow(&config)?
        .into_iter()
        .map(|file| file.rel_path)
        .collect();

    Ok(DevWorkflowPreview {
        scan,
        config,
        files,
    })
}

#[tauri::command]
pub async fn dev_workflow_preview(
    app: tauri::AppHandle,
    project_id: String,
) -> Result<DevWorkflowPreview, String> {
    run_blocking(app, move |_, store| preview_sync(store, &project_id)).await
}

/// Writes the rendered workflow tree into the project directory. With
/// `overwrite` unset, local edits are kept.
#[tauri::command]
pub async fn dev_workflow_materialize(
    app: tauri::AppHandle,
    project_id: String,
    overwrite: Option<bool>,
) -> Result<MaterializeReport, String> {
    run_blocking(app, move |app, store| {
        let gate = app.state::<ExecutionGate>();
        let _guard = gate.0.lock().map_err(|e| e.to_string())?;
        let report = materialize::materialize(store, &project_id, overwrite.unwrap_or(false))?;
        crate::events::emit_dev_sync();
        Ok(report)
    })
    .await
}

#[tauri::command]
pub async fn dev_project_archive(
    app: tauri::AppHandle,
    project_id: String,
) -> Result<DevProject, String> {
    run_blocking(app, move |app, store| {
        let gate = app.state::<ExecutionGate>();
        let _guard = gate.0.lock().map_err(|e| e.to_string())?;
        let project = archive_project(store, &project_id)?;
        crate::events::emit_dev_sync();
        Ok(project)
    })
    .await
}

#[tauri::command]
pub async fn dev_project_restore(
    app: tauri::AppHandle,
    project_id: String,
) -> Result<DevProject, String> {
    run_blocking(app, move |app, store| {
        let gate = app.state::<ExecutionGate>();
        let _guard = gate.0.lock().map_err(|e| e.to_string())?;
        let project = restore_project(store, &project_id)?;
        crate::events::emit_dev_sync();
        Ok(project)
    })
    .await
}

/// Lists the mirrored files of the project. The mirror is read; the project
/// directory is never touched.
#[tauri::command]
pub async fn dev_workflow_artifact_list(
    app: tauri::AppHandle,
    project_id: String,
) -> Result<Vec<DevWorkflowArtifact>, String> {
    run_blocking(app, move |_, store| {
        store::list_artifacts(store, &project_id)
    })
    .await
}

/// Reads one mirrored file. `rel_path` is only a lookup key.
#[tauri::command]
pub async fn dev_workflow_artifact_read(
    app: tauri::AppHandle,
    project_id: String,
    rel_path: String,
) -> Result<String, String> {
    run_blocking(app, move |_, store| {
        store::artifact_content(store, &project_id, &rel_path)?
            .ok_or_else(|| "文件不存在。".to_owned())
    })
    .await
}

/// Re-queues an interrupted development contract back to its previous coder or
/// reviewer stage.
#[tauri::command]
pub async fn dev_contract_retry(
    app: tauri::AppHandle,
    contract_id: String,
) -> Result<DevContract, String> {
    run_blocking(app, move |app, store| {
        let gate = app.state::<ExecutionGate>();
        let _guard = gate.0.lock().map_err(|e| e.to_string())?;
        let contract = contracts::retry_interrupted_contract(store, &contract_id)?;
        crate::events::emit_dev_sync();
        Ok(contract)
    })
    .await
}
