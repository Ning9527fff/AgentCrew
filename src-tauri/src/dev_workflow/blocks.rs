//! Structured blocks that the roles of a dev session put into their replies:
//! the architect's contract block, the coder's result block and the reviewer's
//! result block.
//!
//! The parsed values drive contract status changes, so nothing is guessed: a
//! truncated block, malformed JSON or an invalid field is an error, never a
//! partial value. Nothing here touches the database, files or messages.

use serde_json::{Map, Value};

pub(super) const CONTRACT_BLOCK: &str = "agentcrew-contract";
pub(super) const CODER_RESULT_BLOCK: &str = "agentcrew-coder-result";
pub(super) const REVIEW_RESULT_BLOCK: &str = "agentcrew-review-result";

pub(super) const CODER_STATUS_COMPLETED: &str = "completed";
pub(super) const CODER_STATUS_OBJECTION: &str = "objection";

pub(super) const VERDICT_APPROVED: &str = "approved";
pub(super) const VERDICT_CHANGES_REQUESTED: &str = "changes_requested";
pub(super) const VERDICT_EVIDENCE_INSUFFICIENT: &str = "evidence_insufficient";

/// Upper bound of a parsed summary. The summary goes into the next role's
/// prompt, so a runaway reply must not be passed on in full.
pub(super) const MAX_SUMMARY_BYTES: usize = 8 * 1024;

const FIELD_CODE: &str = "code";
const FIELD_TITLE: &str = "title";
const FIELD_CONTRACT_REL_PATH: &str = "contract_rel_path";
const FIELD_ALLOWED_PATHS: &str = "allowed_paths";
const FIELD_STATUS: &str = "status";
const FIELD_SUMMARY: &str = "summary";
const FIELD_OBJECTION_REASON: &str = "objection_reason";
const FIELD_VERDICT: &str = "verdict";

/// The fields of a contract the architect announces. Their format is checked
/// where the contract is stored, not here.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct ContractBlock {
    pub code: String,
    pub title: String,
    pub contract_rel_path: String,
    pub allowed_paths: Vec<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub(super) struct CoderResultBlock {
    /// One of the `CODER_STATUS_*` values.
    pub status: String,
    pub summary: String,
    /// Present only when the coder objects.
    pub objection_reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub(super) struct ReviewResultBlock {
    /// One of the `VERDICT_*` values.
    pub verdict: String,
    pub summary: String,
}

/// Parses the last contract block of a reply. `Ok(None)` means the reply has
/// no such block.
pub(super) fn parse_contract(text: &str) -> Result<Option<ContractBlock>, String> {
    let label = CONTRACT_BLOCK;
    let Some(object) = last_object(text, label)? else {
        return Ok(None);
    };

    Ok(Some(ContractBlock {
        code: non_empty_text_field(&object, label, FIELD_CODE)?,
        title: non_empty_text_field(&object, label, FIELD_TITLE)?,
        contract_rel_path: non_empty_text_field(&object, label, FIELD_CONTRACT_REL_PATH)?,
        allowed_paths: allowed_paths_field(&object, label)?,
    }))
}

/// Parses the last coder result block of a reply. `Ok(None)` means the reply
/// has no such block.
pub(super) fn parse_coder_result(text: &str) -> Result<Option<CoderResultBlock>, String> {
    let label = CODER_RESULT_BLOCK;
    let Some(object) = last_object(text, label)? else {
        return Ok(None);
    };

    let status = text_field(&object, label, FIELD_STATUS)?;
    if !matches!(
        status.as_str(),
        CODER_STATUS_COMPLETED | CODER_STATUS_OBJECTION
    ) {
        return Err(invalid_field(label, FIELD_STATUS));
    }
    let summary = summary_field(&object, label)?;
    // A completed result carries no objection, whatever the field holds.
    let objection_reason = if status == CODER_STATUS_OBJECTION {
        Some(non_empty_text_field(
            &object,
            label,
            FIELD_OBJECTION_REASON,
        )?)
    } else {
        None
    };

    Ok(Some(CoderResultBlock {
        status,
        summary,
        objection_reason,
    }))
}

/// Parses the last review result block of a reply. `Ok(None)` means the reply
/// has no such block.
pub(super) fn parse_review_result(text: &str) -> Result<Option<ReviewResultBlock>, String> {
    let label = REVIEW_RESULT_BLOCK;
    let Some(object) = last_object(text, label)? else {
        return Ok(None);
    };

    let verdict = text_field(&object, label, FIELD_VERDICT)?;
    if !matches!(
        verdict.as_str(),
        VERDICT_APPROVED | VERDICT_CHANGES_REQUESTED | VERDICT_EVIDENCE_INSUFFICIENT
    ) {
        return Err(invalid_field(label, FIELD_VERDICT));
    }
    let summary = summary_field(&object, label)?;

    Ok(Some(ReviewResultBlock { verdict, summary }))
}

/// Returns the content of the last closed fenced block whose info string is
/// `label`, without the fence lines.
///
/// Fences are recognised like in `collaboration/dispatch.rs`, but strictly: a
/// `label` block that is still open at the end of the text is an error instead
/// of a block, because a truncated reply must not drive a status change.
fn last_block(text: &str, label: &str) -> Result<Option<String>, String> {
    let mut last_closed: Option<String> = None;
    // Open fence: (fence byte, fence width, whether its info string is `label`).
    let mut fence: Option<(u8, usize, bool)> = None;
    let mut current_block = String::new();

    for raw in text.lines() {
        let trimmed = raw.trim_start();
        match fence {
            None => {
                // Quoted lines repeat someone else's text; a fence in them opens nothing.
                if trimmed.starts_with('>') {
                    continue;
                }
                let Some(marker @ (b'`' | b'~')) = trimmed.as_bytes().first().copied() else {
                    continue;
                };
                let width = fence_width(trimmed, marker);
                if width < 3 {
                    continue;
                }
                let info = trimmed[width..].trim();
                // Per CommonMark, backtick fence info strings cannot contain backticks.
                if marker == b'`' && info.contains('`') {
                    continue;
                }
                fence = Some((marker, width, info.eq_ignore_ascii_case(label)));
                current_block.clear();
            }
            Some((open_marker, open_width, is_target)) => {
                let width = fence_width(trimmed, open_marker);
                let is_closing = width >= open_width && trimmed[width..].trim().is_empty();
                if is_closing {
                    fence = None;
                    if is_target {
                        last_closed = Some(std::mem::take(&mut current_block));
                    }
                } else if is_target {
                    current_block.push_str(raw);
                    current_block.push('\n');
                }
            }
        }
    }

    if matches!(fence, Some((_, _, true))) {
        return Err(format!("{label} 块没有结束。"));
    }
    Ok(last_closed)
}

/// Number of consecutive `marker` bytes at the start of `line`.
fn fence_width(line: &str, marker: u8) -> usize {
    line.bytes().take_while(|&byte| byte == marker).count()
}

/// Parses the last `label` block as exactly one JSON object.
fn last_object(text: &str, label: &str) -> Result<Option<Map<String, Value>>, String> {
    let Some(block) = last_block(text, label)? else {
        return Ok(None);
    };
    let content = block.trim();
    if content.is_empty() {
        return Err(format!("{label} 块内容为空。"));
    }

    // `from_str` also rejects anything that follows the first JSON value.
    match serde_json::from_str::<Value>(content) {
        Ok(Value::Object(object)) => Ok(Some(object)),
        Ok(_) => Err(format!("{label} 块不是有效的 JSON 对象：顶层值不是对象。")),
        Err(e) => Err(format!("{label} 块不是有效的 JSON 对象：{e}")),
    }
}

fn invalid_field(label: &str, field: &str) -> String {
    format!("{label} 块的字段 {field} 无效。")
}

/// A required string field, trimmed. An empty string is accepted.
fn text_field(object: &Map<String, Value>, label: &str, field: &str) -> Result<String, String> {
    object
        .get(field)
        .and_then(Value::as_str)
        .map(|value| value.trim().to_owned())
        .ok_or_else(|| invalid_field(label, field))
}

/// A required string field that still has content after trimming.
fn non_empty_text_field(
    object: &Map<String, Value>,
    label: &str,
    field: &str,
) -> Result<String, String> {
    let value = text_field(object, label, field)?;
    if value.is_empty() {
        return Err(invalid_field(label, field));
    }
    Ok(value)
}

/// The optional `allowed_paths` list: absent means empty; when present, every
/// item must be a string with content.
fn allowed_paths_field(object: &Map<String, Value>, label: &str) -> Result<Vec<String>, String> {
    let Some(value) = object.get(FIELD_ALLOWED_PATHS) else {
        return Ok(Vec::new());
    };
    let items = value
        .as_array()
        .ok_or_else(|| invalid_field(label, FIELD_ALLOWED_PATHS))?;

    items
        .iter()
        .map(|item| match item.as_str().map(str::trim) {
            Some(path) if !path.is_empty() => Ok(path.to_owned()),
            _ => Err(invalid_field(label, FIELD_ALLOWED_PATHS)),
        })
        .collect()
}

/// The required `summary`, cut down to `MAX_SUMMARY_BYTES` on a character
/// boundary. An oversized summary is shortened, not rejected.
fn summary_field(object: &Map<String, Value>, label: &str) -> Result<String, String> {
    let mut summary = text_field(object, label, FIELD_SUMMARY)?;
    if summary.len() > MAX_SUMMARY_BYTES {
        let mut end = MAX_SUMMARY_BYTES;
        while !summary.is_char_boundary(end) {
            end -= 1;
        }
        summary.truncate(end);
    }
    Ok(summary)
}
