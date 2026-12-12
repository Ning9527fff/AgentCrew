use super::trajectory::{extract_trajectory_usage, sanitize_cli_stderr, TrajectorySync};
use super::TurnRequest;
use crate::codex::ProcessJob;
use crate::storage::Store;
use rusqlite::{params, OptionalExtension};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::Read;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Polling cadence for reading incremental `--trajectory-file` updates while `trae-cli` runs.
const TRAJECTORY_POLL_INTERVAL: Duration = Duration::from_millis(60);

#[derive(Clone)]
struct RunningCliJob {
    turn_id: String,
    process_job: Arc<ProcessJob>,
}

type RunningJobMap = Arc<Mutex<HashMap<String, RunningCliJob>>>;

struct CliTurnContext {
    executable: PathBuf,
    workspace_path: String,
    conversation_id: String,
    logical_conversation_id: String,
    turn_id: String,
    model: String,
    prompt: String,
}

#[derive(Default)]
pub(crate) struct CliRunner {
    running_jobs: RunningJobMap,
    send_lock: Mutex<()>,
}

fn spawn_pipe_reader<R: Read + Send + 'static>(
    pipe: Option<R>,
) -> Option<std::thread::JoinHandle<String>> {
    pipe.map(|mut stream| {
        std::thread::spawn(move || std::io::read_to_string(&mut stream).unwrap_or_default())
    })
}

fn is_turn_in_status(
    store: &Store,
    conversation_id: &str,
    turn_id: &str,
    expected_status: &str,
) -> bool {
    let Ok(connection) = store.connect() else {
        return false;
    };

    connection
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM trae_sessions WHERE conversation_id=?1 AND turn_id=?2 AND status=?3)",
            params![conversation_id, turn_id, expected_status],
            |row| row.get(0),
        )
        .unwrap_or(false)
}

fn remove_job_if_turn_matches(
    running_jobs: &Mutex<HashMap<String, RunningCliJob>>,
    conversation_id: &str,
    turn_id: &str,
) {
    let mut guard = running_jobs.lock().unwrap_or_else(|e| e.into_inner());
    let matches_turn = guard
        .get(conversation_id)
        .is_some_and(|entry| entry.turn_id == turn_id);
    if matches_turn {
        guard.remove(conversation_id);
    }
}

fn run_cli_turn(store: Store, running_jobs: RunningJobMap, context: CliTurnContext) {
    // Phase 1: ensure the turn is still in `starting` before creating snapshots or spawning a child.
    if !is_turn_in_status(
        &store,
        &context.conversation_id,
        &context.turn_id,
        "starting",
    ) {
        return;
    }

    crate::git::begin_turn_snapshot(&context.conversation_id, "trae", &context.workspace_path);

    let trajectory_path =
        std::env::temp_dir().join(format!("agentcrew-trae-{}.json", context.turn_id));

    // Phase 2: build `trae-cli run` command with options first and `--` separating the user prompt.
    let mut command = crate::gemini::command(&context.executable);
    command
        .current_dir(&context.workspace_path)
        .args([
            "run",
            "--working-dir",
            &context.workspace_path,
            "--model",
            &context.model,
            "--console-type",
            "simple",
        ])
        .arg("--trajectory-file")
        .arg(&trajectory_path)
        .arg("--")
        .arg(&context.prompt)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = match command.spawn() {
        Ok(spawned) => spawned,
        Err(error) => {
            let failure_message = format!("启动 Trae CLI 失败：{error}");
            super::set_status(
                &store,
                &context.conversation_id,
                &context.turn_id,
                "failed",
                Some(&failure_message),
            );
            return;
        }
    };

    let Ok(process_job) = ProcessJob::attach(&child).map(Arc::new) else {
        let _ = child.kill();
        let _ = child.wait();
        let _ = std::fs::remove_file(&trajectory_path);
        super::set_status(
            &store,
            &context.conversation_id,
            &context.turn_id,
            "failed",
            Some("运行组件未进入进程组。"),
        );
        return;
    };

    {
        let mut guard = running_jobs.lock().unwrap_or_else(|e| e.into_inner());
        guard.insert(
            context.conversation_id.clone(),
            RunningCliJob {
                turn_id: context.turn_id.clone(),
                process_job: Arc::clone(&process_job),
            },
        );
    }

    let transitioned_rows = store
        .connect()
        .and_then(|connection| {
            connection
                .execute(
                    "UPDATE trae_sessions SET status='running',updated_at=strftime('%Y-%m-%dT%H:%M:%fZ','now') \
                     WHERE conversation_id=?1 AND turn_id=?2 AND status='starting'",
                    params![context.conversation_id, context.turn_id],
                )
                .map_err(|e| e.to_string())
        })
        .unwrap_or(0);

    if transitioned_rows == 0 {
        remove_job_if_turn_matches(&running_jobs, &context.conversation_id, &context.turn_id);
        let _ = process_job.terminate();
        let _ = child.wait();
        let _ = std::fs::remove_file(&trajectory_path);
        return;
    }

    crate::events::emit_conversation_sync(&context.logical_conversation_id);

    // Phase 3: drain pipes and incrementally stream trajectory updates while this turn stays `running`.
    let stdout_handle = spawn_pipe_reader(child.stdout.take());
    let stderr_handle = spawn_pipe_reader(child.stderr.take());
    let mut trajectory_sync =
        TrajectorySync::new(&store, &context.conversation_id, &context.turn_id);

    while matches!(child.try_wait(), Ok(None)) {
        if !is_turn_in_status(
            &store,
            &context.conversation_id,
            &context.turn_id,
            "running",
        ) {
            let _ = process_job.terminate();
            break;
        }
        let _ = trajectory_sync.poll(&trajectory_path);
        std::thread::sleep(TRAJECTORY_POLL_INTERVAL);
    }

    let exit_result = child.wait();
    remove_job_if_turn_matches(&running_jobs, &context.conversation_id, &context.turn_id);

    let stdout_output = stdout_handle
        .and_then(|handle| handle.join().ok())
        .unwrap_or_default();
    let stderr_output = stderr_handle
        .and_then(|handle| handle.join().ok())
        .unwrap_or_default();

    // Phase 4: re-verify `status='running'` for this exact `turn_id` before writing final assistant output or status.
    if !is_turn_in_status(
        &store,
        &context.conversation_id,
        &context.turn_id,
        "running",
    ) {
        let _ = std::fs::remove_file(&trajectory_path);
        return;
    }

    let final_document = trajectory_sync.poll(&trajectory_path);
    let _ = std::fs::remove_file(&trajectory_path);

    let succeeded = exit_result.is_ok_and(|status| status.success())
        && final_document
            .as_ref()
            .is_none_or(|document| document["success"] != false);

    if succeeded && !trajectory_sync.has_final_answer() {
        let fallback_step_text = final_document
            .as_ref()
            .and_then(|document| document["agent_steps"].as_array())
            .and_then(|steps| steps.last()?["llm_response"]["content"].as_str());
        let reply_text = fallback_step_text.unwrap_or(&stdout_output);
        let suffix = format!("msg:{}", context.turn_id);
        trajectory_sync.emit_item(&suffix, "assistant", reply_text);
    }

    let final_status = if succeeded { "completed" } else { "failed" };

    if let Some(ref document) = final_document {
        let usage = extract_trajectory_usage(document);
        if usage.input_tokens + usage.output_tokens + usage.cached_input_tokens > 0 {
            crate::usage::record(
                &store.path,
                "trae",
                "trae",
                &context.model,
                &context.conversation_id,
                usage.input_tokens,
                usage.output_tokens,
                usage.cached_input_tokens,
                0,
                final_status,
            );
        }
    }

    let failure_reason = if succeeded {
        None
    } else {
        Some(sanitize_cli_stderr(&stderr_output))
    };

    super::set_status(
        &store,
        &context.conversation_id,
        &context.turn_id,
        final_status,
        failure_reason.as_deref(),
    );
}

impl CliRunner {
    pub(crate) fn send_cli(
        &self,
        store: &Store,
        executable: PathBuf,
        request: TurnRequest<'_>,
    ) -> Result<Value, String> {
        let _send_guard = self.send_lock.lock().map_err(|e| e.to_string())?;

        let conversation_id = request.conversation_id.to_owned();
        let model = request.model.to_owned();
        let prepared = super::begin_turn_prompt(store, request)?;

        let turn_id_response = prepared.turn_id.clone();
        let worker_store = Store {
            path: store.path.clone(),
        };
        let running_jobs = Arc::clone(&self.running_jobs);
        let context = CliTurnContext {
            executable,
            workspace_path: prepared.workspace_path,
            conversation_id,
            logical_conversation_id: prepared.logical_conversation_id,
            turn_id: prepared.turn_id,
            model,
            prompt: prepared.prompt,
        };

        std::thread::spawn(move || run_cli_turn(worker_store, running_jobs, context));

        Ok(json!({
            "turn_id": turn_id_response,
            "status": "starting",
        }))
    }

    pub(crate) fn cancel(&self, store: &Store, conversation_id: &str) -> Result<Value, String> {
        let connection = store.connect()?;
        let active_turn_id: Option<String> = connection
            .query_row(
                "SELECT turn_id FROM trae_sessions WHERE conversation_id=?1",
                [conversation_id],
                |row| row.get(0),
            )
            .optional()
            .map_err(|e| e.to_string())?;

        if let Some(ref turn_id) = active_turn_id {
            super::mcp_bridge::cancel_bridge_turn(turn_id);
            super::set_status(store, conversation_id, turn_id, "cancelled", None);
        }

        let job_to_terminate = {
            let mut guard = self.running_jobs.lock().map_err(|e| e.to_string())?;
            let should_remove = match (&active_turn_id, guard.get(conversation_id)) {
                (Some(expected_turn), Some(running)) => running.turn_id == *expected_turn,
                (None, Some(_)) => true,
                (_, None) => false,
            };
            if should_remove {
                guard.remove(conversation_id)
            } else {
                None
            }
        };

        if let Some(entry) = job_to_terminate {
            let _ = entry.process_job.terminate();
        }

        Ok(json!({ "cancelled": true }))
    }

    pub(crate) fn shutdown(&self) {
        let jobs: Vec<RunningCliJob> = {
            let mut guard = self.running_jobs.lock().unwrap_or_else(|e| e.into_inner());
            guard.drain().map(|(_, entry)| entry).collect()
        };

        for entry in jobs {
            let _ = entry.process_job.terminate();
        }
    }

    #[cfg(test)]
    pub(super) fn tracked_turn_id(&self, conversation_id: &str) -> Option<String> {
        let guard = self.running_jobs.lock().unwrap();
        guard
            .get(conversation_id)
            .map(|entry| entry.turn_id.clone())
    }
}
