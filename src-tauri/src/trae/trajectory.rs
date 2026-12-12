use crate::storage::Store;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::Path;

/// Caps individual tool output previews stored in `codex_messages` so large shell dumps
/// do not bloat SQLite rows or UI rendering payloads.
const MAX_TOOL_RESULT_CHARS: usize = 4_000;

/// Caps stderr failure summaries shown to users while scrubbing potential secrets.
const MAX_STDERR_ERROR_CHARS: usize = 360;

pub(super) struct TrajectoryUsage {
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub cached_input_tokens: i64,
}

pub(super) struct TrajectorySync<'a> {
    store: &'a Store,
    conversation_id: &'a str,
    turn_id: &'a str,
    emitted_items: HashMap<String, String>,
}

impl<'a> TrajectorySync<'a> {
    pub(super) fn new(store: &'a Store, conversation_id: &'a str, turn_id: &'a str) -> Self {
        Self {
            store,
            conversation_id,
            turn_id,
            emitted_items: HashMap::new(),
        }
    }

    pub(super) fn has_final_answer(&self) -> bool {
        let final_key = format!("trae:msg:{}", self.turn_id);
        self.emitted_items.contains_key(&final_key)
    }

    pub(super) fn emit_item(&mut self, item_suffix: &str, role: &str, raw_text: &str) {
        let trimmed = raw_text.trim();
        if trimmed.is_empty() {
            return;
        }

        let item_id = format!("trae:{item_suffix}");
        if self.emitted_items.get(&item_id).map(String::as_str) == Some(trimmed) {
            return;
        }

        self.emitted_items
            .insert(item_id.clone(), trimmed.to_owned());
        super::save_message(self.store, self.conversation_id, &item_id, role, trimmed);
    }

    pub(super) fn poll(&mut self, trajectory_path: &Path) -> Option<Value> {
        let raw_content = std::fs::read_to_string(trajectory_path).ok()?;
        let document: Value = serde_json::from_str(&raw_content).ok()?;

        let steps = document["agent_steps"]
            .as_array()
            .or_else(|| document["steps"].as_array());
        let turn_id = self.turn_id;

        if let Some(step_list) = steps {
            for (step_index, step) in step_list.iter().enumerate() {
                for thought_key in ["thought", "thinking", "reflection"] {
                    if let Some(thought_text) = step[thought_key].as_str() {
                        let suffix = format!("think:{turn_id}:{step_index}:{thought_key}");
                        self.emit_item(&suffix, "thinking", thought_text);
                    }
                }

                let tool_calls = step["tool_calls"]
                    .as_array()
                    .or_else(|| step["llm_response"]["tool_calls"].as_array());
                let tool_results = step["tool_results"].as_array();

                let Some(calls) = tool_calls else {
                    continue;
                };

                for (call_index, call) in calls.iter().enumerate() {
                    let tool_name = call["name"]
                        .as_str()
                        .or_else(|| call["tool"].as_str())
                        .unwrap_or("tool");
                    let arguments = if call["arguments"].is_null() {
                        &call["input"]
                    } else {
                        &call["arguments"]
                    };

                    if tool_name == "sequential_thinking" {
                        let parsed_args = arguments
                            .as_str()
                            .and_then(|raw| serde_json::from_str::<Value>(raw).ok());
                        let parsed_thought = parsed_args
                            .as_ref()
                            .and_then(|value| value["thought"].as_str());
                        let thought_text = arguments["thought"]
                            .as_str()
                            .or(parsed_thought)
                            .or_else(|| arguments.as_str());

                        if let Some(thought) = thought_text {
                            let suffix = format!("think:{turn_id}:{step_index}:s{call_index}");
                            self.emit_item(&suffix, "thinking", thought);
                        }
                        continue;
                    }

                    if tool_name == "task_done" {
                        continue;
                    }

                    let call_id = call["call_id"].as_str().or_else(|| call["id"].as_str());
                    let mut matched_result =
                        tool_results.and_then(|results| results.get(call_index));
                    if let (Some(expected_id), Some(results)) = (call_id, tool_results) {
                        let by_id = results.iter().find(|entry| {
                            entry["call_id"] == expected_id || entry["id"] == expected_id
                        });
                        if by_id.is_some() {
                            matched_result = by_id;
                        }
                    }

                    let mut payload = json!({
                        "tool": tool_name,
                        "input": arguments,
                    });
                    if let Some(result_entry) = matched_result {
                        let result_text = result_entry["result"]
                            .as_str()
                            .or_else(|| result_entry["error"].as_str())
                            .unwrap_or("");
                        let truncated: String =
                            result_text.chars().take(MAX_TOOL_RESULT_CHARS).collect();
                        let is_error =
                            result_entry["success"] == false || !result_entry["error"].is_null();
                        payload["result"] = Value::String(truncated);
                        payload["is_error"] = Value::Bool(is_error);
                    }

                    let suffix = format!("tool:{turn_id}:{step_index}:{call_index}");
                    self.emit_item(&suffix, "tool", &payload.to_string());
                }
            }
        }

        let final_answer = document["final_result"]
            .as_str()
            .or_else(|| document["result"].as_str());
        if let Some(answer) = final_answer {
            let suffix = format!("msg:{turn_id}");
            self.emit_item(&suffix, "assistant", answer);
        }

        Some(document)
    }
}

pub(super) fn extract_trajectory_usage(document: &Value) -> TrajectoryUsage {
    let mut input_tokens = 0i64;
    let mut output_tokens = 0i64;
    let mut cached_input_tokens = 0i64;

    let interactions = document["llm_interactions"]
        .as_array()
        .or_else(|| document["agent_steps"].as_array());

    if let Some(entries) = interactions {
        for entry in entries {
            let fallback_usage = &entry["llm_response"]["usage"];
            let usage = entry.pointer("/response/usage").unwrap_or(fallback_usage);

            let cache_creation = usage["cache_creation_input_tokens"].as_i64().unwrap_or(0);
            let prompt_tokens = usage["input_tokens"].as_i64().unwrap_or(0) + cache_creation;
            input_tokens += prompt_tokens.max(0);
            output_tokens += usage["output_tokens"].as_i64().unwrap_or(0).max(0);
            cached_input_tokens += usage["cache_read_input_tokens"]
                .as_i64()
                .unwrap_or(0)
                .max(0);
        }
    }

    TrajectoryUsage {
        input_tokens,
        output_tokens,
        cached_input_tokens,
    }
}

pub(super) fn sanitize_cli_stderr(stderr_output: &str) -> String {
    let trimmed = stderr_output.trim();
    if trimmed.is_empty() {
        return "Trae CLI 执行未完成，请检查模型配置或运行环境。".into();
    }

    let lowered = trimmed.to_ascii_lowercase();
    let contains_secret = [
        "api_key", "sk-", "ak-", "ark-", "secret", "token", "bearer ",
    ]
    .iter()
    .any(|keyword| lowered.contains(keyword));

    if contains_secret {
        return "Trae CLI 执行未完成，请检查模型配置或运行环境。".into();
    }

    trimmed.chars().take(MAX_STDERR_ERROR_CHARS).collect()
}
