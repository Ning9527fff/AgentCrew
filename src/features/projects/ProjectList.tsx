import { useEffect, useRef, useState } from "react";
import { createPortal } from "react-dom";
import Dialog from "../../components/Dialog";
import Icon from "../../components/Icon";
import { clock, type ProjectSession } from "../chats/api";
import { openProjectDirectory, removeProject, renameProject, type Project } from "./api";

const DEFAULT_VISIBLE_SESSIONS = 4;

function folderNameFromPath(path: string): string {
  const trimmed = path.replace(/[\\/]+$/, "");
  const parts = trimmed.split(/[\\/]/).filter(Boolean);
  return parts[parts.length - 1] ?? path;
}

export function isProjectSessionRunning(status?: string | null): boolean {
  return !!status && ["starting", "running", "cancel_requested", "stopping", "cancelling"].includes(status);
}

export function isProjectSessionWaiting(status?: string | null): boolean {
  return status === "waiting_approval";
}

export function isProjectSessionActive(status?: string | null): boolean {
  return isProjectSessionRunning(status) || isProjectSessionWaiting(status);
}

function isProjectSessionBusy(status?: string | null): boolean {
  return isProjectSessionActive(status) || status === "paused";
}

function formatSessionTime(value: string | null): string {
  if (!value) return "";
  const date = new Date(value);
  if (Number.isNaN(date.getTime())) return "";
  return date.toDateString() === new Date().toDateString()
    ? clock(value)
    : date.toLocaleDateString("zh-CN", { month: "numeric", day: "numeric" });
}

function sessionStatusRank(status?: string | null): number {
  if (isProjectSessionRunning(status)) return 2;
  if (isProjectSessionWaiting(status)) return 1;
  return 0;
}

type RowMenuState =
  | { kind: "project"; projectId: string; top: number; left: number }
  | { kind: "session"; projectId: string; sessionId: string; top: number; left: number };

export default function ProjectList({
  projects,
  sessionsByProject,
  loadingByProject,
  selectedProjectId,
  selectedSessionId,
  isDraft = false,
  draftProjectId,
  expandedProjects,
  showAllByProject,
  query,
  onlyRunning,
  showArchived,
  saving,
  unreadByConversation,
  onToggleExpand,
  onToggleShowAll,
  onSelectProject,
  onSelectSession,
  onCreateSession,
  onRenameSession,
  onArchiveSession,
  onDeleteSession,
  onRenamed,
  onRemoved,
  onError,
}: {
  projects: Project[];
  sessionsByProject: Record<string, ProjectSession[]>;
  loadingByProject: Record<string, boolean>;
  selectedProjectId?: string;
  selectedSessionId?: string;
  isDraft?: boolean;
  draftProjectId?: string;
  expandedProjects: Record<string, boolean>;
  showAllByProject: Record<string, boolean>;
  query: string;
  onlyRunning: boolean;
  showArchived: boolean;
  saving: boolean;
  unreadByConversation?: Record<string, "completed" | "failed" | "attention">;
  onToggleExpand: (projectId: string) => void;
  onToggleShowAll: (projectId: string) => void;
  onSelectProject: (projectId: string) => void;
  onSelectSession: (projectId: string, session: ProjectSession) => void;
  onCreateSession: (projectId: string) => void;
  onRenameSession: (session: ProjectSession, nextName: string) => Promise<void>;
  onArchiveSession: (session: ProjectSession) => void;
  onDeleteSession: (session: ProjectSession) => void;
  onRenamed: (project: Project) => void;
  onRemoved: (project: Project) => void;
  onError: (message: string) => void;
}) {
  const [target, setTarget] = useState<Project | null>(null);
  const [removing, setRemoving] = useState(false);
  const [renameTarget, setRenameTarget] = useState<Project | null>(null);
  const [renameValue, setRenameValue] = useState("");
  const [renaming, setRenaming] = useState(false);
  const [error, setError] = useState("");

  const [menu, setMenu] = useState<RowMenuState | null>(null);
  const menuRef = useRef<HTMLDivElement>(null);
  const menuTriggerRef = useRef<HTMLButtonElement | null>(null);

  const [editingSessionId, setEditingSessionId] = useState<string | null>(null);
  const [editingName, setEditingName] = useState("");
  const [editingSaving, setEditingSaving] = useState(false);
  const editingInputRef = useRef<HTMLInputElement>(null);
  const committingRenameRef = useRef(false);

  useEffect(() => {
    if (!menu) return;
    const close = () => setMenu(null);
    const click = (e: MouseEvent) => {
      if (!menuRef.current?.contains(e.target as Node) && !(e.target as Element).closest?.(".project-tree-menu-btn")) {
        close();
      }
    };
    const key = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        close();
        menuTriggerRef.current?.focus();
      }
    };
    menuRef.current?.querySelector<HTMLButtonElement>("button:not(:disabled)")?.focus();
    document.addEventListener("click", click);
    document.addEventListener("keydown", key);
    window.addEventListener("resize", close);
    window.addEventListener("scroll", close, true);
    return () => {
      document.removeEventListener("click", click);
      document.removeEventListener("keydown", key);
      window.removeEventListener("resize", close);
      window.removeEventListener("scroll", close, true);
    };
  }, [menu]);

  useEffect(() => {
    if (!editingSessionId) return;
    const frame = requestAnimationFrame(() => {
      editingInputRef.current?.focus();
      editingInputRef.current?.select();
    });
    return () => cancelAnimationFrame(frame);
  }, [editingSessionId]);

  function startInlineRename(session: ProjectSession) {
    setMenu(null);
    committingRenameRef.current = false;
    setEditingSessionId(session.id);
    setEditingName(session.name);
  }

  function cancelInlineRename() {
    committingRenameRef.current = false;
    setEditingSessionId(null);
    setEditingName("");
  }

  async function commitInlineRename(session: ProjectSession) {
    if (committingRenameRef.current) return;
    const trimmed = editingName.trim();
    if (!trimmed || trimmed === session.name) {
      cancelInlineRename();
      return;
    }
    committingRenameRef.current = true;
    setEditingSaving(true);
    try {
      await onRenameSession(session, trimmed);
      setEditingSessionId(null);
      setEditingName("");
    } catch {
      requestAnimationFrame(() => editingInputRef.current?.focus());
    } finally {
      committingRenameRef.current = false;
      setEditingSaving(false);
    }
  }

  async function confirmRemove() {
    if (!target || removing) return;
    setRemoving(true);
    setError("");
    try {
      await removeProject(target.id);
      onRemoved(target);
      setTarget(null);
    } catch (cause) {
      setError(String(cause));
    } finally {
      setRemoving(false);
    }
  }

  async function confirmRename() {
    if (!renameTarget || renaming) return;
    setRenaming(true);
    setError("");
    try {
      const updated = await renameProject(renameTarget.id, renameValue);
      onRenamed(updated);
      setRenameTarget(null);
    } catch (cause) {
      setError(String(cause));
    } finally {
      setRenaming(false);
    }
  }

  const normalizedQuery = query.trim().toLowerCase();

  // Archived flat cross-project view
  if (showArchived) {
    const archivedEntries = projects.flatMap(project =>
      (sessionsByProject[project.id] ?? [])
        .filter(s => s.archived)
        .filter(s =>
          !normalizedQuery ||
          s.name.toLowerCase().includes(normalizedQuery) ||
          (s.preview ?? "").toLowerCase().includes(normalizedQuery) ||
          project.name.toLowerCase().includes(normalizedQuery),
        )
        .map(session => ({ project, session })),
    );

    return (
      <div className="project-tree-archived">
        {archivedEntries.length === 0 ? (
          <p className="project-tree-empty">{normalizedQuery ? "没有找到匹配的归档会话" : "还没有已归档的项目会话"}</p>
        ) : (
          archivedEntries.map(({ project, session }) => {
            const isSelected = !isDraft && selectedProjectId === project.id && selectedSessionId === session.id;
            return (
              <div className={`project-tree-session ${isSelected ? "active" : ""}`} key={session.id}>
                <button
                  type="button"
                  className="project-tree-session-btn"
                  aria-pressed={isSelected}
                  onClick={() => onSelectSession(project.id, session)}
                >
                  <span className="project-tree-session-copy">
                    <strong title={session.name}>{session.name}</strong>
                    <small>{project.name}</small>
                  </span>
                  <time>{formatSessionTime(session.updated_at ?? session.created_at)}</time>
                </button>
                <button
                  type="button"
                  className="project-tree-menu-btn"
                  aria-label={`${session.name}的操作`}
                  disabled={saving}
                  onClick={e => {
                    menuTriggerRef.current = e.currentTarget;
                    const rect = e.currentTarget.getBoundingClientRect();
                    setMenu(
                      menu?.kind === "session" && menu.sessionId === session.id
                        ? null
                        : {
                            kind: "session",
                            projectId: project.id,
                            sessionId: session.id,
                            top: Math.max(8, Math.min(rect.bottom + 6, window.innerHeight - 160)),
                            left: Math.max(8, Math.min(rect.right - 155, window.innerWidth - 163)),
                          },
                    );
                  }}
                >
                  <Icon name="more" size={14} />
                </button>
              </div>
            );
          })
        )}
        {renderMenus()}
        {renderDialogs()}
      </div>
    );
  }

  function renderMenus() {
    if (!menu) return null;
    if (menu.kind === "project") {
      const proj = projects.find(p => p.id === menu.projectId);
      if (!proj) return null;
      return createPortal(
        <div
          className="session-actions session-row-actions"
          ref={menuRef}
          style={{ top: menu.top, left: menu.left }}
          aria-label="项目操作"
        >
          <button
            onClick={() => {
              setMenu(null);
              void openProjectDirectory(proj.id).catch(cause => onError(String(cause)));
            }}
          >
            打开本地文件夹
          </button>
          <button
            onClick={() => {
              setMenu(null);
              setError("");
              setRenameTarget(proj);
              setRenameValue(proj.name);
            }}
          >
            重命名项目
          </button>
          <hr />
          <button
            className="destructive-action"
            onClick={() => {
              setMenu(null);
              setError("");
              setTarget(proj);
            }}
          >
            移除项目
          </button>
        </div>,
        document.body,
      );
    }

    const sessionList = sessionsByProject[menu.projectId] ?? [];
    const sess = sessionList.find(s => s.id === menu.sessionId);
    if (!sess) return null;
    const busy = isProjectSessionBusy(sess.status);
    return createPortal(
      <div
        className="session-actions session-row-actions"
        ref={menuRef}
        style={{ top: menu.top, left: menu.left }}
        aria-label="会话操作"
      >
        <button disabled={saving} onClick={() => startInlineRename(sess)}>
          重命名
        </button>
        <button
          disabled={saving || busy}
          title={busy ? "请先完成或停止任务" : undefined}
          onClick={() => {
            setMenu(null);
            onArchiveSession(sess);
          }}
        >
          {sess.archived ? "恢复会话" : "归档会话"}
        </button>
        <hr />
        <button
          className="destructive-action"
          disabled={saving || busy}
          title={busy ? "请先完成或停止任务" : undefined}
          onClick={() => {
            setMenu(null);
            onDeleteSession(sess);
          }}
        >
          删除会话
        </button>
      </div>,
      document.body,
    );
  }

  function renderDialogs() {
    return (
      <>
        {renameTarget && (
          <Dialog title="重命名项目" onClose={() => { if (!renaming) setRenameTarget(null); }}>
            <form onSubmit={event => { event.preventDefault(); void confirmRename(); }}>
              <p className="project-path-preview" title={renameTarget.primary_root}>{renameTarget.primary_root}</p>
              <label className="field-label" htmlFor="rename-project-name">项目名称 <span>选填</span></label>
              <input
                id="rename-project-name"
                className="text-input"
                value={renameValue}
                onChange={e => setRenameValue(e.target.value)}
                maxLength={60}
                placeholder={folderNameFromPath(renameTarget.primary_root)}
                autoFocus
              />
              <p className="field-help">留空保存将恢复显示文件夹名「{folderNameFromPath(renameTarget.primary_root)}」。</p>
              {error && <p className="inline-error" role="alert">{error}</p>}
              <div className="dialog-footer">
                <span />
                <div className="session-dialog-actions">
                  <button type="button" className="outline-button" disabled={renaming} onClick={() => setRenameTarget(null)}>取消</button>
                  <button type="submit" className="primary" disabled={renaming}>{renaming ? "正在保存…" : "保存"}</button>
                </div>
              </div>
            </form>
          </Dialog>
        )}
        {target && (
          <Dialog title="移除项目" onClose={() => { if (!removing) setTarget(null); }}>
            <p className="session-dialog-intro">确定从项目空间移除「{target.name}」吗？</p>
            <p className="delete-session-description">本地文件、会话记录和关联群聊均保留。重新添加同一目录可恢复此项目。</p>
            {error && <p className="inline-error" role="alert">{error}</p>}
            <div className="dialog-footer">
              <span />
              <div className="session-dialog-actions">
                <button type="button" className="outline-button" disabled={removing} onClick={() => setTarget(null)}>取消</button>
                <button type="button" className="primary danger-button" disabled={removing} onClick={() => void confirmRemove()}>{removing ? "正在移除…" : "确认移除"}</button>
              </div>
            </div>
          </Dialog>
        )}
      </>
    );
  }

  const visibleProjects = projects
    .map(project => {
      const allNonArchived = (sessionsByProject[project.id] ?? []).filter(s => !s.archived);
      const runningCount = allNonArchived.filter(s => isProjectSessionRunning(s.status)).length;
      const waitingCount = allNonArchived.filter(s => isProjectSessionWaiting(s.status)).length;
      const projectMatchesQuery = !normalizedQuery || project.name.toLowerCase().includes(normalizedQuery);
      const matchingSessions = allNonArchived
        .filter(s => {
          if (onlyRunning && !isProjectSessionActive(s.status)) return false;
          if (!normalizedQuery) return true;
          if (projectMatchesQuery) return true;
          return s.name.toLowerCase().includes(normalizedQuery) || (s.preview ?? "").toLowerCase().includes(normalizedQuery);
        })
        .sort((a, b) => {
          const rankDiff = sessionStatusRank(b.status) - sessionStatusRank(a.status);
          if (rankDiff !== 0) return rankDiff;
          return 0;
        });

      return { project, allNonArchived, matchingSessions, runningCount, waitingCount, projectMatchesQuery };
    })
    .filter(({ matchingSessions, projectMatchesQuery }) => {
      if (onlyRunning) return matchingSessions.length > 0;
      if (normalizedQuery) return projectMatchesQuery || matchingSessions.length > 0;
      return true;
    });

  return (
    <div className="project-tree">
      {visibleProjects.map(({ project, allNonArchived, matchingSessions, runningCount, waitingCount }) => {
        const isExpanded = Boolean(expandedProjects[project.id]) || !!normalizedQuery || onlyRunning;
        const isProjectSelected = selectedProjectId === project.id;
        const isProjectLoading = !!loadingByProject[project.id] && !(project.id in sessionsByProject);
        const showDraftRow = isDraft && draftProjectId === project.id && !normalizedQuery && !onlyRunning;
        const showAll = Boolean(showAllByProject[project.id]) || !!normalizedQuery || onlyRunning;
        const visibleSessions = showAll ? matchingSessions : matchingSessions.slice(0, DEFAULT_VISIBLE_SESSIONS);
        const hiddenCount = matchingSessions.length - visibleSessions.length;

        return (
          <div className={`project-tree-node ${isExpanded ? "is-expanded" : ""}`} key={project.id}>
            <div className={`project-tree-header ${isProjectSelected && !isExpanded ? "selected" : ""}`}>
              <button
                type="button"
                className="project-tree-toggle"
                aria-expanded={isExpanded}
                title={`${project.name}（${project.primary_root}）`}
                onClick={() => {
                  const willExpand = !expandedProjects[project.id];
                  onToggleExpand(project.id);
                  if (willExpand && selectedProjectId !== project.id) {
                    onSelectProject(project.id);
                  }
                }}
              >
                <span className="project-tree-chevron">
                  <Icon name={isExpanded ? "down" : "right"} size={13} />
                </span>
                <span className="project-tree-folder">
                  <Icon name="folder" size={15} />
                </span>
                <span className="project-tree-name">{project.name}</span>
                {!isExpanded && runningCount > 0 && (
                  <span className="project-status-dot is-running" title={`${runningCount} 个任务执行中`} />
                )}
                {!isExpanded && runningCount === 0 && waitingCount > 0 && (
                  <span className="project-status-dot is-waiting" title={`${waitingCount} 个任务待确认`} />
                )}
              </button>
              <div className="project-tree-header-actions">
                <span className="project-tree-count">{allNonArchived.length}</span>
                <button
                  type="button"
                  className="project-tree-add-btn"
                  title={`在「${project.name}」新建会话`}
                  aria-label={`在 ${project.name} 新建会话`}
                  onClick={() => onCreateSession(project.id)}
                >
                  <Icon name="plus" size={13} />
                </button>
                <button
                  type="button"
                  className="project-tree-menu-btn"
                  title="项目操作"
                  aria-label={`${project.name}的项目操作`}
                  aria-expanded={menu?.kind === "project" && menu.projectId === project.id}
                  onClick={e => {
                    menuTriggerRef.current = e.currentTarget;
                    const rect = e.currentTarget.getBoundingClientRect();
                    setMenu(
                      menu?.kind === "project" && menu.projectId === project.id
                        ? null
                        : {
                            kind: "project",
                            projectId: project.id,
                            top: Math.max(8, Math.min(rect.bottom + 6, window.innerHeight - 140)),
                            left: Math.max(8, Math.min(rect.right - 155, window.innerWidth - 163)),
                          },
                    );
                  }}
                >
                  <Icon name="more" size={14} />
                </button>
              </div>
            </div>

            {isExpanded && (
              <div className="project-tree-children">
                {showDraftRow && (
                  <div className="project-tree-session active is-draft" aria-current="page">
                    <div className="project-tree-session-btn">
                      <span className="project-tree-session-icon"><Icon name="plus" size={13} /></span>
                      <span className="project-tree-session-copy">
                        <strong>新会话</strong>
                        <small>发送首条消息后自动命名</small>
                      </span>
                    </div>
                  </div>
                )}

                {isProjectLoading ? (
                  <p className="project-tree-loading" role="status">正在读取会话…</p>
                ) : visibleSessions.length === 0 && !showDraftRow ? (
                  <p className="project-tree-empty">{normalizedQuery ? "无匹配会话" : "暂无会话"}</p>
                ) : (
                  visibleSessions.map(session => {
                    const isSelected = !isDraft && isProjectSelected && selectedSessionId === session.id;
                    const isEditing = editingSessionId === session.id;
                    const isRunning = isProjectSessionRunning(session.status);
                    const isWaiting = isProjectSessionWaiting(session.status);

                    return (
                      <div
                        className={`project-tree-session ${isSelected ? "active" : ""} ${isRunning ? "is-running" : isWaiting ? "is-waiting" : ""}`}
                        key={session.id}
                      >
                        {isEditing ? (
                          <div className="project-tree-session-btn is-editing">
                            <input
                              ref={editingInputRef}
                              className="session-inline-input"
                              aria-label="重命名会话"
                              maxLength={40}
                              value={editingName}
                              disabled={editingSaving}
                              onChange={e => setEditingName(e.target.value)}
                              onBlur={() => { if (!editingSaving) void commitInlineRename(session); }}
                              onKeyDown={e => {
                                if (e.nativeEvent.isComposing) return;
                                if (e.key === "Enter") {
                                  e.preventDefault();
                                  void commitInlineRename(session);
                                } else if (e.key === "Escape") {
                                  e.preventDefault();
                                  cancelInlineRename();
                                }
                              }}
                            />
                          </div>
                        ) : (
                          <button
                            type="button"
                            className="project-tree-session-btn"
                            aria-pressed={isSelected}
                            onClick={() => {
                              setMenu(null);
                              onSelectSession(project.id, session);
                            }}
                            onDoubleClick={() => {
                              if (!saving) startInlineRename(session);
                            }}
                          >
                            {isRunning ? (
                              <span className="project-session-spinner" title="正在执行" />
                            ) : isWaiting ? (
                              <span className="project-status-dot is-waiting" title="待确认" />
                            ) : unreadByConversation?.[session.id] ? (
                              <span
                                className={`session-unread-dot is-${unreadByConversation[session.id]}`}
                                title={unreadByConversation[session.id] === "failed" ? "执行失败" : unreadByConversation[session.id] === "attention" ? "等待你处理" : "有新完成结果"}
                              />
                            ) : session.is_scheduled ? (
                              <span className="project-tree-session-icon" title="定时任务会话">
                                <Icon name="clock" size={13} />
                              </span>
                            ) : null}
                            <span className="project-tree-session-title" title={`${session.name}（双击可重命名）`}>
                              {session.name}
                            </span>
                            {isRunning ? (
                              <span className="project-session-badge is-running">执行中</span>
                            ) : isWaiting ? (
                              <span className="project-session-badge is-waiting">待确认</span>
                            ) : (
                              <time>{formatSessionTime(session.updated_at ?? session.created_at)}</time>
                            )}
                          </button>
                        )}
                        <button
                          type="button"
                          className="project-tree-menu-btn"
                          aria-label={`${session.name}的操作`}
                          aria-expanded={menu?.kind === "session" && menu.sessionId === session.id}
                          disabled={saving || isEditing}
                          onClick={e => {
                            menuTriggerRef.current = e.currentTarget;
                            const rect = e.currentTarget.getBoundingClientRect();
                            setMenu(
                              menu?.kind === "session" && menu.sessionId === session.id
                                ? null
                                : {
                                    kind: "session",
                                    projectId: project.id,
                                    sessionId: session.id,
                                    top: Math.max(8, Math.min(rect.bottom + 6, window.innerHeight - 160)),
                                    left: Math.max(8, Math.min(rect.right - 155, window.innerWidth - 163)),
                                  },
                            );
                          }}
                        >
                          <Icon name="more" size={14} />
                        </button>
                      </div>
                    );
                  })
                )}

                {hiddenCount > 0 ? (
                  <button
                    type="button"
                    className="project-tree-more-btn"
                    onClick={() => onToggleShowAll(project.id)}
                  >
                    展开更多 ({hiddenCount})
                  </button>
                ) : showAll && !normalizedQuery && !onlyRunning && matchingSessions.length > DEFAULT_VISIBLE_SESSIONS ? (
                  <button
                    type="button"
                    className="project-tree-more-btn"
                    onClick={() => onToggleShowAll(project.id)}
                  >
                    收起较早历史
                  </button>
                ) : null}
              </div>
            )}
          </div>
        );
      })}

      {projects.length > 0 && visibleProjects.length === 0 && (
        <p className="project-tree-empty">{onlyRunning ? "当前没有正在执行的任务" : "没有找到匹配的项目或会话"}</p>
      )}

      {renderMenus()}
      {renderDialogs()}
    </div>
  );
}
