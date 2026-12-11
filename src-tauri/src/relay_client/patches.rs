use super::store::{load_group_status, require_active_account, run_relay_git};
use crate::relay_protocol::MAX_PATCH_TEXT_BYTES;
use crate::storage::{canonicalize_path, Store};
use rusqlite::{params, OptionalExtension, TransactionBehavior};
use serde::{Deserialize, Serialize};
use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};

/// Column projection shared by `relay_patch_streams` queries.
const PATCH_COLS: &str = "id, group_id, envelope_id, from_handle, from_agent, title, \
    base_head, files_json, patch_text, status, check_detail, created_at, updated_at";

/// Inbound tributary Git patch stream awaiting dry-run confluence check or mainstream merge (ADR 0014).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RelayPatchStream {
    pub id: String,
    pub group_id: String,
    pub envelope_id: Option<String>,
    pub from_handle: String,
    pub from_agent: String,
    pub task_title: String,
    pub base_head: String,
    pub files: Vec<String>,
    pub patch_text: String,
    pub status: String,
    pub conflict_detail: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

struct TempPatchGuard(PathBuf);
impl Drop for TempPatchGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn write_temp_patch(text: &str) -> Result<TempPatchGuard, String> {
    let p = std::env::temp_dir().join(format!("agentcrew-patch-{}.diff", uuid::Uuid::new_v4()));
    let body = format!("{}\n", text.strip_suffix('\n').unwrap_or(text));
    std::fs::write(&p, body).map_err(|e| format!("无法写入临时补丁文件：{e}"))?;
    Ok(TempPatchGuard(p))
}

fn validate_rel_target(root: &Path, raw: &str) -> Result<(), String> {
    let bad_seg =
        |s: &str| s.is_empty() || matches!(s, "." | "..") || s.eq_ignore_ascii_case(".git");
    if raw.is_empty()
        || raw != raw.trim()
        || raw.starts_with('/')
        || raw.ends_with('/')
        || raw.contains(['\\', '\0', '"'])
        || raw.split('/').any(bad_seg)
        || Path::new(raw).is_absolute()
    {
        return Err("补丁包含非法、绝对或受保护路径（.. 或 .git），已拒绝执行。".into());
    }
    let (comps, mut cur) = (
        Path::new(raw).components().collect::<Vec<_>>(),
        root.to_path_buf(),
    );
    for (i, comp) in comps.iter().enumerate() {
        if !matches!(comp, Component::Normal(_)) {
            return Err("补丁目标必须是安全的相对路径。".into());
        }
        cur.push(comp);
        let last = i + 1 == comps.len();
        match std::fs::symlink_metadata(&cur) {
            Ok(m)
                if !m.file_type().is_symlink()
                    && ((!last && m.is_dir()) || (last && m.is_file())) => {}
            Ok(_) => return Err("补丁路径包含符号链接或非法文件类型，已拒绝执行。".into()),
            Err(e) if e.kind() == ErrorKind::NotFound => break,
            Err(e) => return Err(format!("无法校验补丁路径 {raw}：{e}")),
        }
    }
    Ok(())
}

fn step_hunk(line: &str, old: &mut usize, new: &mut usize) -> bool {
    if *old == 0 && *new == 0 {
        return false;
    }
    match line.as_bytes().first().copied() {
        Some(b' ') => (*old, *new) = (old.saturating_sub(1), new.saturating_sub(1)),
        Some(b'-') if *old > 0 => *old -= 1,
        Some(b'+') if *new > 0 => *new -= 1,
        Some(b'\\') => {}
        _ => {
            (*old, *new) = (0, 0);
            return false;
        }
    }
    true
}

fn extract_patch_paths(patch_text: &str) -> Result<Vec<String>, String> {
    let (mut old_rem, mut new_rem, mut out) = (0usize, 0usize, Vec::new());
    for raw_line in patch_text.lines() {
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        if step_hunk(line, &mut old_rem, &mut new_rem) {
            continue;
        }

        if let Some((o, n)) = line
            .strip_prefix("@@ -")
            .and_then(|s| s.split_once(" @@"))
            .and_then(|(h, _)| h.split_once(" +"))
        {
            let cnt = |s: &str| {
                s.split_once(',')
                    .map_or(Some(1usize), |(_, v)| v.parse().ok())
            };
            if let (Some(oc), Some(nc)) = (cnt(o), cnt(n)) {
                (old_rem, new_rem) = (oc, nc);
            }
        } else if let Some(rest) = line.strip_prefix("diff --git ") {
            if rest.contains('"') || !rest.starts_with("a/") {
                return Err("补丁头部路径格式受限或缺少 a/ 前缀。".into());
            }

            let half_len = rest.len().saturating_sub(5) / 2;
            if rest.len() >= 5
                && (rest.len() - 5) % 2 == 0
                && rest.get(2 + half_len..5 + half_len) == Some(" b/")
                && rest.get(2..2 + half_len) == rest.get(5 + half_len..)
            {
                out.extend([
                    rest.get(2..2 + half_len).unwrap_or("").to_owned(),
                    rest.get(5 + half_len..).unwrap_or("").to_owned(),
                ]);
            } else if let Some((a, b)) = rest
                .split_once(" b/")
                .filter(|_| rest.matches(" b/").count() == 1)
            {
                out.extend([a.get(2..).unwrap_or("").to_owned(), b.to_owned()]);
            } else {
                return Err("补丁头部缺少合法的 b/ 目标路径。".into());
            }
        } else if let Some((pfx, spec)) = line
            .strip_prefix("--- ")
            .map(|s| ("a/", s))
            .or_else(|| line.strip_prefix("+++ ").map(|s| ("b/", s)))
        {
            let path_part = spec.split('\t').next().unwrap_or("");
            if path_part != "/dev/null" {
                out.push(
                    path_part
                        .strip_prefix(pfx)
                        .ok_or("补丁路径缺少标准的 a/ 或 b/ 前缀。")?
                        .to_owned(),
                );
            }
        } else if let Some(p) = ["rename from ", "rename to ", "copy from ", "copy to "]
            .iter()
            .find_map(|k| line.strip_prefix(k))
        {
            out.push(p.to_owned());
        } else if let Some(mode_line) = [
            "new file mode ",
            "new mode ",
            "old mode ",
            "deleted file mode ",
            "index ",
        ]
        .iter()
        .find_map(|&k| line.strip_prefix(k))
        {
            if line.starts_with("new file mode ")
                || line.starts_with("new mode ")
                || line.starts_with("old mode ")
            {
                if !matches!(mode_line, "100644" | "100755") {
                    return Err(format!(
                        "支流补丁仅允许 100644/100755 文件模式，禁止 {}",
                        mode_line
                    ));
                }
            } else if (line.starts_with("new file mode ")
                || line.starts_with("new mode ")
                || line.starts_with("old mode ")
                || line.starts_with("deleted file mode ")
                || line.starts_with("index "))
                && (line.ends_with("120000") || line.ends_with("160000"))
            {
                return Err("支流补丁不允许创建或修改符号链接与子模块。".into());
            }
        }
    }
    (!out.is_empty())
        .then_some(out)
        .ok_or_else(|| "未在补丁中识别到合法的目标文件路径。".into())
}

/// Verifies patch byte budget (`<= 1 MB`) and guarantees every declared or parsed
/// relative target path stays strictly inside `workspace_root` without traversing symlinks.
pub fn validate_patch_safety(
    workspace_root: &Path,
    files: &[String],
    patch_text: &str,
) -> Result<(), String> {
    let m = std::fs::symlink_metadata(workspace_root)
        .map_err(|e| format!("无法访问工作区根目录：{e}"))?;
    if m.file_type().is_symlink() || !m.is_dir() {
        return Err("工作区根目录必须是真实目录且不能为符号链接。".into());
    }
    if patch_text.trim().is_empty() || patch_text.len() > MAX_PATCH_TEXT_BYTES {
        return Err(if patch_text.trim().is_empty() {
            "支流补丁内容不能为空。".into()
        } else {
            "支流代码补丁体积超过 1 MB 上限，请改走常规远端分支协作。".into()
        });
    }
    for path in files
        .iter()
        .cloned()
        .chain(extract_patch_paths(patch_text)?)
    {
        validate_rel_target(workspace_root, &path)?;
    }
    Ok(())
}

fn map_patch_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<RelayPatchStream> {
    let raw: String = r.get(7)?;
    Ok(RelayPatchStream {
        id: r.get(0)?,
        group_id: r.get(1)?,
        envelope_id: r.get(2)?,
        from_handle: r.get(3)?,
        from_agent: r.get(4)?,
        task_title: r.get(5)?,
        base_head: r.get(6)?,
        files: serde_json::from_str(&raw).unwrap_or_default(),
        patch_text: r.get(8)?,
        status: r.get(9)?,
        conflict_detail: r.get(10)?,
        created_at: r.get(11)?,
        updated_at: r.get(12)?,
    })
}

fn load_patch(store: &Store, patch_id: &str) -> Result<RelayPatchStream, String> {
    let sql = format!("SELECT {PATCH_COLS} FROM relay_patch_streams WHERE id = ?1");
    store
        .connect()?
        .query_row(&sql, [patch_id.trim()], map_patch_row)
        .optional()
        .map_err(|e| e.to_string())?
        .ok_or_else(|| "未找到对应的支流补丁记录。".into())
}

fn set_patch_state(
    store: &Store,
    id: &str,
    gid: &str,
    st: &str,
    d: Option<&str>,
) -> Result<RelayPatchStream, String> {
    store.connect()?.execute("UPDATE relay_patch_streams SET status = ?2, check_detail = ?3, updated_at = strftime('%Y-%m-%dT%H:%M:%fZ','now') WHERE id = ?1", params![id, st, d]).map_err(|e| e.to_string())?;
    crate::events::emit_conversation_sync(gid);
    load_patch(store, id)
}

fn resolve_checked_repo(
    store: &Store,
    p: &RelayPatchStream,
    for_apply: bool,
) -> Result<PathBuf, String> {
    let conn = store.connect()?;
    let pid: Option<String> = conn
        .query_row(
            "SELECT project_id FROM chat_groups WHERE conversation_id = ?1",
            [&p.group_id],
            |r| r.get(0),
        )
        .optional()
        .map_err(|e| e.to_string())?
        .ok_or("补丁所属的协作群聊不存在。")?;
    if for_apply
        && pid
            .as_deref()
            .is_some_and(|id| crate::dev_workflow::is_project_busy(store, id))
    {
        return Err("当前项目有正在执行的写入契约，请待其完成后再汇入支流补丁。".into());
    }
    let raw: String = match pid.as_deref() {
        Some(id) => conn
            .query_row(
                "SELECT primary_root FROM projects WHERE id = ?1 AND removed_at IS NULL",
                [id],
                |r| r.get(0),
            )
            .optional()
            .map_err(|e| e.to_string())?
            .ok_or("群聊关联的项目不存在或已移除。")?,
        None => store.conversation_root(&p.group_id)?,
    };
    let ws = canonicalize_path(Path::new(&raw)).map_err(|e| format!("无法访问工作区目录：{e}"))?;
    let top = run_relay_git(&ws, None, &["rev-parse", "--show-toplevel"])
        .map_err(|_| "当前群聊工作目录不是合法的 Git 仓库。".to_owned())?;
    let repo =
        canonicalize_path(Path::new(top.trim())).map_err(|e| format!("无法解析仓库根目录：{e}"))?;
    if (pid.is_none() && repo != ws) || !ws.starts_with(&repo) {
        return Err("当前群聊未绑定合法的 Git 仓库目录。".into());
    }
    validate_patch_safety(&repo, &p.files, &p.patch_text)?;
    if ws != repo
        && p.files
            .iter()
            .cloned()
            .chain(extract_patch_paths(&p.patch_text)?)
            .any(|rel| !repo.join(rel).starts_with(&ws))
    {
        return Err("补丁修改范围超出当前群聊绑定的项目子目录，已拒绝执行。".into());
    }
    Ok(repo)
}

/// Lists inbound tributary patch streams belonging to `raw_gid`, newest first.
pub fn list_patch_streams(store: &Store, raw_gid: &str) -> Result<Vec<RelayPatchStream>, String> {
    let gid = store.parent_group_id(raw_gid.trim())?;
    let sql = format!("SELECT {PATCH_COLS} FROM relay_patch_streams WHERE group_id = ?1 ORDER BY created_at DESC, id DESC");
    let conn = store.connect()?;
    let mut st = conn.prepare(&sql).map_err(|e| e.to_string())?;
    let rows = st
        .query_map([&gid], map_patch_row)
        .map_err(|e| e.to_string())?;
    rows.collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())
}

/// Runs path safety validation and a dry-run `git apply --check` without touching the working tree or index.
pub fn check_patch_stream(store: &Store, patch_id: &str) -> Result<RelayPatchStream, String> {
    let patch = load_patch(store, patch_id)?;
    if patch.status == "merged" {
        return Err("该支流补丁已汇入主干，无需重复预检。".into());
    }
    let repo = resolve_checked_repo(store, &patch, false)?;
    let tmp = write_temp_patch(&patch.patch_text)?;
    let tmp_s = tmp.0.to_str().ok_or("临时补丁文件路径无效。")?;
    match run_relay_git(&repo, None, &["apply", "--check", tmp_s]) {
        Ok(_) => set_patch_state(store, &patch.id, &patch.group_id, "clean", None),
        Err(err) => set_patch_state(store, &patch.id, &patch.group_id, "conflict", Some(&err)),
    }
}

/// Re-verifies busy-project lock, path safety, and `git apply --check`, then applies the patch
/// to the mainstream working tree without modifying the Git staging area and logs `patch-confluence-log`.
pub fn apply_patch_stream(store: &Store, patch_id: &str) -> Result<RelayPatchStream, String> {
    let patch = load_patch(store, patch_id)?;
    if patch.status == "merged" {
        return Err("该支流补丁已汇入主干，请勿重复应用。".into());
    }
    let repo = resolve_checked_repo(store, &patch, true)?;
    let tmp = write_temp_patch(&patch.patch_text)?;
    let tmp_s = tmp.0.to_str().ok_or("临时补丁文件路径无效。")?;
    for args in [&["apply", "--check", tmp_s][..], &["apply", tmp_s][..]] {
        if let Err(err) = run_relay_git(&repo, None, args) {
            let _ = set_patch_state(store, &patch.id, &patch.group_id, "conflict", Some(&err));
            return Err(format!("支流补丁预检或汇入存在冲突，已中止写入：{err}"));
        }
    }
    let actor = load_group_status(store, &patch.group_id)?
        .and_then(|b| {
            require_active_account(store, &b.server_url)
                .ok()
                .map(|(h, _)| h)
        })
        .unwrap_or_else(|| "local".into());
    let ag = if patch.from_agent.trim().is_empty() {
        "agent"
    } else {
        patch.from_agent.trim()
    };
    let line = format!(
        "- 支流 @{}/{ag} 补丁《{}》已汇入主干。",
        patch.from_handle, patch.task_title
    );
    let mut conn = store.connect()?;
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|e| e.to_string())?;
    tx.execute("UPDATE relay_patch_streams SET status = 'merged', check_detail = NULL, updated_at = strftime('%Y-%m-%dT%H:%M:%fZ','now') WHERE id = ?1", [&patch.id]).map_err(|e| e.to_string())?;
    let prev: Option<(String, i64)> = tx.query_row("SELECT content, version FROM group_shared_docs WHERE group_id = ?1 AND doc_kind = 'agent_record' AND slug = 'patch-confluence-log'", [&patch.group_id], |r| Ok((r.get(0)?, r.get(1)?))).optional().map_err(|e| e.to_string())?;
    let (body, ver) = prev.map_or_else(
        || (format!("# 支流补丁汇流日志\n\n{line}"), 1),
        |(old, v)| (format!("{}\n{line}", old.trim_end()), v + 1),
    );
    tx.execute("INSERT INTO group_shared_docs(group_id, doc_kind, slug, title, content, version, updated_by) VALUES(?1, 'agent_record', 'patch-confluence-log', '支流补丁汇流日志', ?2, ?3, ?4) ON CONFLICT(group_id, doc_kind, slug) DO UPDATE SET title = excluded.title, content = excluded.content, version = excluded.version, updated_by = excluded.updated_by, updated_at = strftime('%Y-%m-%dT%H:%M:%fZ','now')", params![patch.group_id, body, ver, actor]).map_err(|e| e.to_string())?;
    tx.commit().map_err(|e| e.to_string())?;
    crate::events::emit_conversation_sync(&patch.group_id);
    load_patch(store, &patch.id)
}

/// Marks an inbound tributary patch stream as `rejected` and records the rejection or conflict note.
pub fn reject_patch_stream(
    store: &Store,
    patch_id: &str,
    reason: Option<String>,
) -> Result<RelayPatchStream, String> {
    let patch = load_patch(store, patch_id)?;
    if patch.status == "merged" {
        return Err("该支流补丁已汇入主干，无法驳回。".into());
    }
    let detail = reason
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or(patch.conflict_detail.as_deref());
    set_patch_state(store, &patch.id, &patch.group_id, "rejected", detail)
}
