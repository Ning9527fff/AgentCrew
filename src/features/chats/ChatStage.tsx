import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState, type ChangeEvent, type ClipboardEvent, type DragEvent, type ReactNode } from "react";
import { createPortal } from "react-dom";
import { invoke } from "@tauri-apps/api/core";
import Icon from "../../components/Icon";
import Avatar from "../../components/Avatar";
import Dialog from "../../components/Dialog";
import MessageBody, { primeAttachmentPreview } from "./MessageBody";
import TaskResults from "./TaskResults";
import GroupCollabModal from "./GroupCollabModal";
import SubagentEvolutionModal from "./SubagentEvolutionModal";
import TaskActivity from "./TaskActivity";
import TurnDiffCard from "./TurnDiffCard";
import TurnDiffDrawer, { type FilePreviewTarget, type TurnDiffOption } from "./TurnDiffDrawer";
import TurnTimeline from "./TurnTimeline";
import { buildTimelineTurns } from "./turn-timeline";
import { isDelegationReceipt, parseDelegationReceipt, replyBlocks, timestamp, type ReplyBlock } from "./activity";
import { restoreUserDraft } from "./user-message";
import { isImeKeyEvent } from "./ime";
import ProjectAgentPicker from "./ProjectAgentPicker";
import ModelConfigPopover from "./ModelConfigPopover";
import ContextMeter from "./ContextMeter";
import DelegatedTaskCard from "./DelegatedTaskCard";
import { activeMention, insertMention, mentionSegments, messageRecipients } from "./mentions";
import { formatReplyPreview } from "./replyPreview";
import GroupMemberStatus from "./GroupMemberStatus";
import GroupMembers from "./GroupMembers";
import QueuedMessagesBar from "./QueuedMessagesBar";
import UserInputCard from "./UserInputCard";
import { deleteSkillTokenAtCursor, insertSkill, requestedSkills, skillCommandSpans, skillPrefix, type Skill } from "./skills";
import { createTextPasteAttachment, formatAttachmentSize, isLargeTextPaste, MAX_ATTACHMENTS, prepareAttachments, type Attachment, type SavedAttachment } from "./attachments";
import { useCopyToClipboard } from "./clipboard";
import { deriveSessionTitle } from "./sessionTitle";
import { clearSessionOverrides } from "./modelDefaults";
import { agents, agentName, providerKind, mentionName, useAgents, clock, desktop, running, statusLabels, taskLabels, compactContext, forkConversation, type Group, type GroupSession, type PrivateSession, type ProjectSession, type Message, type Probe, type QueuedMessage, type Scope, type Snapshot } from "./api";
import { gitLiveTurnDiff, gitOverview, type TurnDiffSummary } from "../git/api";
import type { Project } from "../projects/api";
import {
  getWikiBinding,
  getWikiSettings,
  listWikiSources,
  parseWikiBindingSourceIds,
  setWikiBinding,
  WIKI_BINDING_NONE,
  type ExplicitWikiRef,
  type WikiBinding,
  type WikiSearchHit,
  type WikiSource,
} from "../wiki/api";
import WikiPickerPopover from "../wiki/WikiPickerPopover";
import WikiArchiveDialog from "../wiki/WikiArchiveDialog";
import {
  getRelayGroupStatus,
  RELAY_AVAILABILITY_MAP,
  RELAY_CAPABILITY_LABELS,
  RELAY_ROOM_MODE_LABELS,
  requestOpenRelaySettingsTab,
  subscribeRelayStatus,
  type SharedGroupStatus,
} from "./relayApi";

interface Props {
  scope: Scope; scopeKey: string; title: string; group?: Group; project?: Project; agent?: string;
  snapshot: Snapshot; probe: Probe | null; model: string; connecting: boolean;
  onAgent: (agent: string) => void;
  collaborationModels: Record<string, string>;
  codexServiceTier?: string; onServiceTier?: (value: string) => void;
  reasoningEffort?: string; collaborationEfforts?: Record<string, string>; collaborationTiers?: Record<string, string>;
  onReasoningEffort?: (value: string) => void;
  onModel: (model: string) => void; onConnect: () => void; onInvite: () => void; onSettings: () => void;
  canSaveAsDefault?: boolean; defaultScopeLabel?: string; onSaveAsDefault?: () => void;
  onRefresh: () => Promise<void>; notify: (text: string) => void;
  session?: GroupSession | PrivateSession | ProjectSession; onGroups?: () => void; onRenameSession?: () => void; onArchiveSession?: () => void; sessionSaving?: boolean;
  onDeleteSession?: () => void; onGroupUpdated?: (group: Group) => void;
  sidebarControls?: ReactNode;
  headerExtra?: ReactNode;
  onOpenGit?: (path?: string) => void;
  isDraft?: boolean;
  onCreateDraftSession?: (seedTitle: string) => Promise<{ scope: Scope; session: GroupSession | PrivateSession | ProjectSession } | null>;
  onCommitDraftSession?: (session: GroupSession | PrivateSession | ProjectSession) => void;
}
interface Reply { author: string; text: string }

function MessageCopyButton({ text, onNotify }: { text: string; onNotify: (message: string) => void }) {
  const { copied, copy } = useCopyToClipboard({
    onSuccess: () => onNotify("已复制消息"),
    onError: () => onNotify("复制失败，请选择文字后手动复制"),
  });
  return (
    <button
      type="button"
      className={copied ? "is-copied" : undefined}
      disabled={!text}
      onClick={() => void copy(text)}
      aria-label={copied ? "已复制消息" : "复制消息"}
      title={copied ? "已复制" : "复制消息"}
    >
      <Icon name={copied ? "check" : "copy"} size={14} />
    </button>
  );
}

function DelegationReceiptRow({
  text,
  members,
  onOpenFile,
  workspacePath,
  onNotify,
}: {
  text: string;
  members?: string[];
  onOpenFile?: (path: string, line?: number) => void;
  workspacePath?: string;
  onNotify?: (message: string) => void;
}) {
  const [expanded, setExpanded] = useState(false);
  const parsed = useMemo(() => parseDelegationReceipt(text), [text]);
  const summaryText = useMemo(() => {
    if (parsed.items.length === 0) return "↩ 子任务结果已回传";
    if (parsed.items.length === 1) {
      const item = parsed.items[0];
      return `↩ ${agentName(item.agent)} 已回传子任务结果 · ${item.statusLabel}`;
    }
    const allSameStatus = parsed.items.every(item => item.statusLabel === parsed.items[0].statusLabel);
    if (allSameStatus) {
      const names = parsed.items.map(item => agentName(item.agent)).join("、");
      return `↩ ${names} 已回传 ${parsed.items.length} 项子任务结果 · ${parsed.items[0].statusLabel}`;
    }
    const details = parsed.items.map(item => `${agentName(item.agent)}（${item.statusLabel}）`).join("、");
    return `↩ ${details} 已回传子任务结果`;
  }, [parsed.items]);

  return (
    <div className={`delegation-receipt-row${expanded ? " is-expanded" : ""}`}>
      <button
        type="button"
        className="delegation-receipt-trigger"
        aria-expanded={expanded}
        onClick={() => setExpanded(value => !value)}
      >
        <span className="delegation-receipt-summary">{summaryText}</span>
        <span className="delegation-receipt-sep" aria-hidden="true">·</span>
        <span className="delegation-receipt-toggle">{expanded ? "收起" : "展开"}</span>
      </button>
      {expanded && (
        <div className="delegation-receipt-body">
          <MessageBody
            text={parsed.body}
            members={members}
            onOpenFile={onOpenFile}
            workspacePath={workspacePath}
            onNotify={onNotify}
          />
        </div>
      )}
    </div>
  );
}

function matchesDelegatedParent(block: ReplyBlock, parentMessageId: string | null | undefined): boolean {
  if (!parentMessageId) return false;
  return block.id === parentMessageId || block.messageIds.includes(parentMessageId);
}

const USER_BUBBLE_COLLAPSED_HEIGHT = 160;
const USER_BUBBLE_OVERFLOW_THRESHOLD = 216;

function CollapsibleUserBubble({ text, children }: { text: string; children: ReactNode }) {
  const bodyRef = useRef<HTMLDivElement>(null);
  const [overflows, setOverflows] = useState(false);
  const [expanded, setExpanded] = useState(false);

  useLayoutEffect(() => {
    const el = bodyRef.current;
    if (!el) return;
    const measure = () => {
      const next = el.scrollHeight > USER_BUBBLE_OVERFLOW_THRESHOLD;
      setOverflows(prev => (prev === next ? prev : next));
    };
    measure();
    if (typeof ResizeObserver === "undefined") return;
    const observer = new ResizeObserver(measure);
    observer.observe(el);
    return () => observer.disconnect();
  }, [text]);

  const charCount = useMemo(() => text.replace(/\s+/g, "").length, [text]);
  const collapsed = overflows && !expanded;

  return (
    <div className={`message-bubble user-collapsible-bubble${overflows ? " is-collapsible" : ""}${expanded ? " is-expanded" : ""}`}>
      <div className="user-bubble-body-wrap">
        <div
          ref={bodyRef}
          className="user-bubble-body"
          style={collapsed ? { maxHeight: USER_BUBBLE_COLLAPSED_HEIGHT } : undefined}
        >
          {children}
        </div>
        {collapsed && <div className="user-bubble-fade" aria-hidden="true" />}
      </div>
      {overflows && (
        <div className="user-bubble-collapse-bar">
          <span className="user-bubble-collapse-hint">长消息 · 约 {charCount} 字</span>
          <button
            type="button"
            className="user-bubble-collapse-toggle"
            aria-expanded={expanded}
            onClick={() => setExpanded(v => !v)}
          >
            <span>{expanded ? "收起" : "展开全部"}</span>
            <Icon name="down" size={13} />
          </button>
        </div>
      )}
    </div>
  );
}
const drafts = new Map<string, { text: string; files: Attachment[]; reply: Reply | null }>();
export function discardSessionDraft(session: GroupSession | PrivateSession | ProjectSession) {
  const key = "group_id" in session
    ? (session.id === session.group_id ? `group:${session.group_id}` : `group:${session.group_id}:${session.id}`)
    : "project_id" in session
      ? (session.is_default ? `project:${session.project_id}` : `project:${session.project_id}:${session.id}`)
      : (session.is_default ? `private:${session.agent_id}` : `private:${session.agent_id}:${session.id}`);
  drafts.delete(key);
  localStorage.removeItem(`ai-gent.draft.${key}`);
  clearSessionOverrides(key);
}

export default function ChatStage(p: Props) {
  useAgents();
  const provider = providerKind(p.agent ?? "codex");
  const { scope, scopeKey, title, group, project, agent = "codex", snapshot, probe, model, connecting, onAgent, onModel, onConnect, onInvite, onSettings, onRefresh, notify } = p;
  const [text, setText] = useState(() => drafts.get(scopeKey)?.text ?? localStorage.getItem(`ai-gent.draft.${scopeKey}`) ?? "");
  const [files, setFiles] = useState<Attachment[]>(() => drafts.get(scopeKey)?.files ?? []);
  const [previewImage, setPreviewImage] = useState<{ src: string; alt: string } | null>(null);
  const [reply, setReply] = useState<Reply | null>(() => drafts.get(scopeKey)?.reply ?? null);
  const [sending, setSending] = useState(false);
  const [dragging, setDragging] = useState(false);
  const [editingQueueId, setEditingQueueId] = useState<string | null>(null);
  const [optimistic, setOptimistic] = useState<(Message & { scopeKey: string; baselineCount: number })[]>([]);
  const [acting, setActing] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [panel, setPanel] = useState<"members" | "status" | "diff" | null>(null);
  const [diffTurnId, setDiffTurnId] = useState<string>("");
  const [diffFile, setDiffFile] = useState<string | null>(null);
  const [wikiRefreshTick, setWikiRefreshTick] = useState(0);
  const [wikiSources, setWikiSources] = useState<WikiSource[]>([]);
  const [wikiRefs, setWikiRefs] = useState<ExplicitWikiRef[]>([]);
  const [explicitWikiBinding, setExplicitWikiBinding] = useState<WikiBinding | null>(null);
  const [defaultPrivateWikiSourceId, setDefaultPrivateWikiSourceId] = useState<string | null>(null);
  const [archiveTarget, setArchiveTarget] = useState<{ title: string; content: string } | null>(null);
  const [compactingContext, setCompactingContext] = useState(false);

  async function handleCompactContext() {
    if (compactingContext || !desktop) return;
    setCompactingContext(true);
    try {
      const res = await compactContext({
        agent,
        projectId: scope.projectId,
        groupId: scope.groupId,
        sessionId: scope.sessionId,
      });
      notify(res.message);
      onRefresh?.();
    } catch (err) {
      notify(err instanceof Error ? err.message : String(err));
    } finally {
      setCompactingContext(false);
    }
  }

  async function handleForkMessage(messageId: string) {
    if (!desktop) return;
    try {
      const res = await forkConversation({
        agent,
        projectId: scope.projectId,
        groupId: scope.groupId,
        sessionId: scope.sessionId,
        upToMessageId: messageId,
      });
      window.dispatchEvent(new CustomEvent("agentcrew:forked", { detail: res }));
      notify("已从该消息分叉创建新会话，并带入前置摘要");
    } catch (err) {
      notify(err instanceof Error ? err.message : String(err));
    }
  }

  const wikiConversationId = group?.id ?? snapshot.conversation_id ?? "";

  useEffect(() => {
    if (!desktop) return;
    let cancelled = false;
    void listWikiSources()
      .then(list => {
        if (!cancelled) setWikiSources(list);
      })
      .catch(() => {});
    void getWikiSettings()
      .then(s => {
        if (!cancelled) setDefaultPrivateWikiSourceId(s.enabled ? (s.default_private_source_id ?? null) : null);
      })
      .catch(() => {});
    if (!wikiConversationId) {
      setExplicitWikiBinding(null);
      return () => { cancelled = true; };
    }
    void getWikiBinding(wikiConversationId)
      .then(b => {
        if (!cancelled) setExplicitWikiBinding(b);
      })
      .catch(() => {
        if (!cancelled) setExplicitWikiBinding(null);
      });
    return () => { cancelled = true; };
  }, [wikiConversationId, wikiRefreshTick]);

  const [relayStatus, setRelayStatus] = useState<SharedGroupStatus | null>(null);

  useEffect(() => {
    const gid = group?.id;
    if (!gid) {
      setRelayStatus(null);
      return;
    }
    let active = true;
    const loadRelay = () => {
      void getRelayGroupStatus(gid)
        .then(status => {
          if (active) setRelayStatus(status);
        })
        .catch(() => {
          if (active) setRelayStatus(null);
        });
    };
    loadRelay();
    const unsubscribe = subscribeRelayStatus(changedGroupId => {
      if (!changedGroupId || changedGroupId === gid) {
        loadRelay();
      }
    });
    return () => {
      active = false;
      unsubscribe();
    };
  }, [group?.id]);

  function openRelaySettings() {
    requestOpenRelaySettingsTab();
    onSettings();
  }

  const boundWikiSourceIds = useMemo(() => {
    if (group || scope.projectId) {
      if (!explicitWikiBinding || explicitWikiBinding.source_id === WIKI_BINDING_NONE) return [];
      return parseWikiBindingSourceIds(explicitWikiBinding);
    }
    if (explicitWikiBinding?.source_id === WIKI_BINDING_NONE) return [];
    if (explicitWikiBinding) return parseWikiBindingSourceIds(explicitWikiBinding);
    return defaultPrivateWikiSourceId ? [defaultPrivateWikiSourceId] : [];
  }, [group, scope.projectId, explicitWikiBinding, defaultPrivateWikiSourceId]);

  const wikiSourceNameMap = useMemo(
    () => new Map(wikiSources.map(s => [s.id, s.name])),
    [wikiSources],
  );

  async function saveWikiBinding(nextSourceIds: string[] | null, explicitlyDisabled = false) {
    if (!wikiConversationId) return;
    const updated = await setWikiBinding({
      conversationId: wikiConversationId,
      sourceId: explicitlyDisabled ? WIKI_BINDING_NONE : null,
      sourceIds: explicitlyDisabled ? null : nextSourceIds,
    });
    setExplicitWikiBinding(updated);
    if (explicitlyDisabled || (nextSourceIds !== null && nextSourceIds.length === 0)) {
      notify("本会话已取消关联知识库");
    } else if (nextSourceIds && nextSourceIds.length > 0) {
      notify(nextSourceIds.length > 1 ? `已关联 ${nextSourceIds.length} 个知识库` : "已更新本会话知识库");
    } else {
      notify(!group && !scope.projectId && defaultPrivateWikiSourceId ? "已恢复跟随默认知识库" : "本会话已取消关联知识库");
    }
  }

  async function removeBoundWikiSource(sourceId: string) {
    if (!wikiConversationId || group) return;
    const remaining = boundWikiSourceIds.filter(id => id !== sourceId);
    if (remaining.length === 0) {
      const needExplicitNone = !scope.projectId && !!defaultPrivateWikiSourceId;
      await saveWikiBinding(null, needExplicitNone);
    } else {
      await saveWikiBinding(remaining, false);
    }
  }

  function toggleWikiRef(hit: WikiSearchHit) {
    setWikiRefs(prev => {
      const exists = prev.some(r => r.source_id === hit.source_id && r.rel_path === hit.rel_path);
      if (exists) {
        return prev.filter(r => !(r.source_id === hit.source_id && r.rel_path === hit.rel_path));
      }
      return [...prev, { source_id: hit.source_id, rel_path: hit.rel_path, title: hit.title }];
    });
  }
  const [previewFile, setPreviewFile] = useState<FilePreviewTarget | null>(null);
  const [diffRefresh, setDiffRefresh] = useState(0);
  const [resultsOpen, setResultsOpen] = useState(false);
  const [collabOpen, setCollabOpen] = useState(false);
  const [evolutionOpen, setEvolutionOpen] = useState(false);
  const [sessionMenu, setSessionMenu] = useState(false);
  const sessionMenuRef = useRef<HTMLDivElement>(null);
  const gitWorkspacePath = project?.primary_root ?? snapshot.session?.workspace_path ?? "";
  const [hasGitHistory, setHasGitHistory] = useState(false);
  const gitCheckedPathRef = useRef<string>("");
  useEffect(() => {
    if (!desktop || !gitWorkspacePath) {
      gitCheckedPathRef.current = "";
      setHasGitHistory(false);
      return;
    }
    if (gitCheckedPathRef.current !== gitWorkspacePath) {
      gitCheckedPathRef.current = gitWorkspacePath;
      setHasGitHistory(false);
    }
    let cancelled = false;
    void gitOverview(gitWorkspacePath)
      .then(info => {
        if (!cancelled) {
          setHasGitHistory(Boolean(info.is_repo && (info.total_commits > 0 || info.files.length > 0)));
        }
      })
      .catch(() => {
        if (!cancelled) setHasGitHistory(false);
      });
    return () => { cancelled = true; };
  }, [gitWorkspacePath, snapshot.messages.length]);
  useEffect(() => {
    if (!sessionMenu) return;
    const click = (event: MouseEvent) => { if (!sessionMenuRef.current?.contains(event.target as Node)) setSessionMenu(false); };
    const key = (event: KeyboardEvent) => { if (event.key === "Escape") setSessionMenu(false); };
    document.addEventListener("click", click); document.addEventListener("keydown", key);
    return () => { document.removeEventListener("click", click); document.removeEventListener("keydown", key); };
  }, [sessionMenu]);
  useEffect(() => {
    if (!p.isDraft) return;
    const frame = requestAnimationFrame(() => input.current?.focus());
    return () => cancelAnimationFrame(frame);
  }, [p.isDraft, scopeKey]);
  const syncComposerHeight = useCallback(() => {
    const field = input.current;
    if (!field) return;
    const computed = window.getComputedStyle(field);
    const minHeight = parseFloat(computed.minHeight) || 65;
    const parsedMax = parseFloat(computed.maxHeight);
    const maxHeight = Number.isFinite(parsedMax) && parsedMax > 0 ? parsedMax : 240;
    field.style.height = "auto";
    const nextHeight = Math.min(Math.max(field.scrollHeight, minHeight), maxHeight);
    field.style.height = `${nextHeight}px`;
    field.style.overflowY = field.scrollHeight > maxHeight + 1 ? "auto" : "hidden";
    if (highlight.current) {
      highlight.current.scrollTop = field.scrollTop;
      highlight.current.scrollLeft = field.scrollLeft;
    }
  }, []);
  useLayoutEffect(() => {
    syncComposerHeight();
  }, [text, scopeKey, syncComposerHeight]);
  useEffect(() => {
    const field = input.current;
    if (!field || typeof ResizeObserver === "undefined") return;
    let lastWidth = field.clientWidth;
    const observer = new ResizeObserver(() => {
      if (field.clientWidth !== lastWidth) {
        lastWidth = field.clientWidth;
        syncComposerHeight();
      }
    });
    observer.observe(field);
    return () => observer.disconnect();
  }, [syncComposerHeight]);
  const [mentions, setMentions] = useState(false);
  const [mentionQuery, setMentionQuery] = useState("");
  const [mentionIndex, setMentionIndex] = useState(0);
  const dismissedMentionRef = useRef<number | null>(null);
  const mentionControlRef = useRef<HTMLDivElement>(null);
  const mentionMenuRef = useRef<HTMLDivElement>(null);
  useEffect(() => {
    if (!mentions) return;
    const onPointerDown = (event: MouseEvent) => {
      const targetNode = event.target as Node;
      if (
        mentionMenuRef.current?.contains(targetNode) ||
        mentionControlRef.current?.contains(targetNode) ||
        input.current?.contains(targetNode)
      ) return;
      setMentions(false);
    };
    document.addEventListener("mousedown", onPointerDown);
    return () => document.removeEventListener("mousedown", onPointerDown);
  }, [mentions]);
  const [skillQuery, setSkillQuery] = useState<string | null>(null);
  const [skills, setSkills] = useState<Skill[]>([]);
  const [skillsLoaded, setSkillsLoaded] = useState(false);
  const [skillsLoading, setSkillsLoading] = useState(false);
  const [skillsError, setSkillsError] = useState<string | null>(null);
  const [skillIndex, setSkillIndex] = useState(0);
  const skillItems = skills.filter(skill => !skillQuery || `${skill.name} ${skill.description} ${skill.source}`.toLowerCase().includes(skillQuery.toLowerCase()));
  const task = snapshot.task;
  const taskActive = !!task && ["running", "cancelling"].includes(task.status);
  const taskControllable = !!task && ["running", "paused", "cancelling"].includes(task.status);
  const target = agent;
  const executingAgent = snapshot.agent ?? agent;
  const feed = useRef<HTMLDivElement>(null);
  const feedShell = useRef<HTMLDivElement>(null);
  const input = useRef<HTMLTextAreaElement>(null);
  const highlight = useRef<HTMLDivElement>(null);
  const fileInput = useRef<HTMLInputElement>(null);
  const nearBottom = useRef(true);
  const [following, setFollowing] = useState(true);
  const [flashingTurnId, setFlashingTurnId] = useState<string | null>(null);
  const flashTimerRef = useRef<number | null>(null);
  const programmaticScrollRef = useRef(false);
  const lastScrollTopRef = useRef(0);
  const lastScrollHeightRef = useRef(0);
  const touchYRef = useRef<number | null>(null);
  const updateFollowing = useCallback((next: boolean) => {
    nearBottom.current = next;
    setFollowing(prev => (prev === next ? prev : next));
  }, []);
  const scrollToBottom = useCallback(() => {
    updateFollowing(true);
    const el = feed.current;
    if (!el) return;
    programmaticScrollRef.current = true;
    el.scrollTop = el.scrollHeight;
    lastScrollTopRef.current = el.scrollTop;
    lastScrollHeightRef.current = el.scrollHeight;
  }, [updateFollowing]);
  const jumpToTurn = useCallback((turnId: string) => {
    const el = feed.current;
    if (!el) return;
    const targetEl = el.querySelector<HTMLElement>(`[data-turn-id="${CSS.escape(turnId)}"]`);
    if (!targetEl) return;
    updateFollowing(false);
    const elRect = el.getBoundingClientRect();
    const targetRect = targetEl.getBoundingClientRect();
    const nextTop = Math.max(0, el.scrollTop + (targetRect.top - elRect.top) - 16);
    el.scrollTo({ top: nextTop, behavior: "smooth" });
    setFlashingTurnId(turnId);
    if (flashTimerRef.current !== null) window.clearTimeout(flashTimerRef.current);
    flashTimerRef.current = window.setTimeout(() => {
      flashTimerRef.current = null;
      setFlashingTurnId(prev => (prev === turnId ? null : prev));
    }, 1200);
  }, [updateFollowing]);
  useEffect(() => {
    nearBottom.current = true;
    setFollowing(true);
    setFlashingTurnId(null);
    lastScrollTopRef.current = 0;
    lastScrollHeightRef.current = 0;
    return () => {
      if (flashTimerRef.current !== null) {
        window.clearTimeout(flashTimerRef.current);
        flashTimerRef.current = null;
      }
    };
  }, [scopeKey]);
  const availableAgents = useAgents();
  const membersKey = group ? group.members.join("\0") : `${agent}\0${availableAgents.map(a => a.id).join("\0")}`;
  const mentionSourceMembers = useMemo(
    () =>
      group
        ? group.members
        : availableAgents
            .filter(a => a.id !== agent && a.enabled && a.registration_state === "active")
            .map(a => a.id),
    [group, availableAgents, agent],
  );
  const sessionMembers = useMemo(
    () => (group ? group.members : [agent]),
    [group, agent],
  );
  const members = useMemo(
    () => (group ? group.members : [agent, ...mentionSourceMembers]),
    [membersKey],
  );
  const mentionItems = (() => {
    const q = mentionQuery.trim().toLowerCase();
    if (!q) return mentionSourceMembers;
    const score = (id: string) => {
      const name = agentName(id).toLowerCase();
      const kind = providerKind(id).toLowerCase();
      const lid = id.toLowerCase();
      if (name.startsWith(q) || lid.startsWith(q) || kind.startsWith(q)) return 0;
      if (name.includes(q) || lid.includes(q) || kind.includes(q)) return 1;
      return 2;
    };
    return mentionSourceMembers
      .map(id => ({ id, rank: score(id) }))
      .filter(item => item.rank < 2)
      .sort((a, b) => a.rank - b.rank)
      .map(item => item.id);
  })();
  const mentionsOpen = mentions && mentionItems.length > 0;
  const activeMentionIndex = Math.min(mentionIndex, Math.max(0, mentionItems.length - 1));
  const busy = sending || running(snapshot.session?.status) || Object.values(snapshot.sessions ?? {}).some(session => running(session?.status)) || taskActive || (!group && !!snapshot.delegation_active);
  const currentAgentRecord = availableAgents.find(a => a.id === agent);
  const agentUnavailable = !group && !!currentAgentRecord && !currentAgentRecord.available;
  const agentUnavailableText = currentAgentRecord?.registration_state === "revoked"
    ? "该成员已移除，仅可查看历史记录"
    : "该成员已停用，启用后可继续对话";
  const composingBlocked = agentUnavailable || !!p.session?.archived || sending || (group ? task?.status === "cancelling" : false);
  const queuedMessages = useMemo(() => (group ? [] : (snapshot.queued_messages ?? [])), [group, snapshot.queued_messages]);
  const pausedQueueCount = queuedMessages.filter(item => item.status === "paused").length;
  const canSteer = !group && provider === "codex" && snapshot.session?.status === "running";
  useEffect(() => {
    setEditingQueueId(null);
  }, [scopeKey]);
  useEffect(() => {
    if (editingQueueId && !queuedMessages.some(item => item.id === editingQueueId)) {
      setEditingQueueId(null);
    }
  }, [editingQueueId, queuedMessages]);
  function startEditQueued(item: QueuedMessage) {
    setEditingQueueId(item.id);
    setText(item.text);
    setFiles([]);
    setReply(null);
    requestAnimationFrame(() => {
      input.current?.focus();
      input.current?.setSelectionRange(item.text.length, item.text.length);
    });
  }
  function cancelEditQueued() {
    setEditingQueueId(null);
    setText("");
  }
  const recipients = group ? messageRecipients(text, members) : [agent];
  const { segments: mentionParts, matched: matchedMentions } = mentionSegments(text, members);
  const knownSkillNames = useMemo(() => new Set(skills.map(skill => skill.name)), [skills]);
  const skillSpans = useMemo(() => {
    const rawSpans = skillCommandSpans(text);
    if (!desktop || skillsLoaded) {
      return rawSpans.filter(span => knownSkillNames.has(span.name));
    }
    return [];
  }, [text, skillsLoaded, knownSkillNames]);
  const hasComposerHighlight = matchedMentions.length > 0 || skillSpans.length > 0;
  const composerParts = useMemo(() => {
    if (!hasComposerHighlight) return [];
    const parts: Array<{ text: string; kind: "plain" | "mention" | "skill"; provider?: string }> = [];
    let offset = 0;
    for (const segment of mentionParts) {
      const segStart = offset;
      const segEnd = offset + segment.text.length;
      offset = segEnd;
      if (segment.agentId) {
        parts.push({ text: segment.text, kind: "mention", provider: segment.provider });
        continue;
      }
      const overlapping = skillSpans.filter(span => span.start >= segStart && span.end <= segEnd);
      if (!overlapping.length) {
        parts.push({ text: segment.text, kind: "plain" });
        continue;
      }
      let localCursor = 0;
      for (const span of overlapping) {
        const localStart = span.start - segStart;
        const localEnd = span.end - segStart;
        if (localStart > localCursor) {
          parts.push({ text: segment.text.slice(localCursor, localStart), kind: "plain" });
        }
        parts.push({ text: segment.text.slice(localStart, localEnd), kind: "skill" });
        localCursor = localEnd;
      }
      if (localCursor < segment.text.length) {
        parts.push({ text: segment.text.slice(localCursor), kind: "plain" });
      }
    }
    return parts;
  }, [hasComposerHighlight, mentionParts, skillSpans]);
  const mentionTone = matchedMentions.length > 1 ? "multi" : matchedMentions.length === 1 ? providerKind(matchedMentions[0]) : "";
  const namedTarget = recipients.length === 1 ? recipients[0] : agent;
  const recipient = namedTarget;
  const ready = group ? recipients.every(id => members.includes(id) && !!p.collaborationModels[id as string]) : !!probe && (!probe.requires_auth || !!probe.auth) && !!model;
  const userMessageCount = snapshot.messages.filter(m => m.role === "user").length;
  const pendingMessages = useMemo(
    () => optimistic.filter(item => item.scopeKey === scopeKey && userMessageCount <= item.baselineCount),
    [optimistic, scopeKey, userMessageCount],
  );
  const [liveTurnDiffs, setLiveTurnDiffs] = useState<Record<string, TurnDiffSummary>>({});
  const baseVisibleMessages = useMemo(
    () => replyBlocks({ ...snapshot, messages: [...snapshot.messages, ...pendingMessages] }, agent),
    [snapshot, pendingMessages, agent],
  );
  const activeTurnTargets = useMemo(
    () =>
      baseVisibleMessages
        .filter(m => m.role === "assistant" && m.active)
        .map(m => ({ id: m.id, agent: m.agent ?? agent, activityCount: m.activity.length })),
    [baseVisibleMessages, agent],
  );
  const activeTurnSig = activeTurnTargets
    .map(t => `${t.id}:${t.agent}:${t.activityCount}`)
    .join("|");
  const liveDiffConversationId = snapshot.conversation_id ?? "";
  const liveDiffWorkspacePath = project?.primary_root ?? snapshot.session?.workspace_path ?? "";

  useEffect(() => {
    setLiveTurnDiffs({});
  }, [scopeKey]);

  useEffect(() => {
    if (!desktop || activeTurnTargets.length === 0) {
      setLiveTurnDiffs(prev => (Object.keys(prev).length > 0 ? {} : prev));
      return;
    }
    let cancelled = false;
    let inFlight = false;
    const poll = async () => {
      if (cancelled || inFlight) return;
      inFlight = true;
      try {
        const entries = await Promise.all(
          activeTurnTargets.map(async target => {
            try {
              const summary = await gitLiveTurnDiff(
                liveDiffConversationId,
                target.agent,
                liveDiffWorkspacePath || undefined,
              );
              return [
                target.id,
                summary && summary.files.length > 0
                  ? { ...summary, from_git: true, live: true }
                  : null,
              ] as const;
            } catch {
              return [target.id, null] as const;
            }
          }),
        );
        if (cancelled) return;
        setLiveTurnDiffs(prev => {
          let changed = false;
          const next: Record<string, TurnDiffSummary> = {};
          for (const [id, summary] of entries) {
            if (!summary) continue;
            next[id] = summary;
            const old = prev[id];
            if (
              !old ||
              old.after_tree !== summary.after_tree ||
              old.files.length !== summary.files.length ||
              old.total_additions !== summary.total_additions ||
              old.total_deletions !== summary.total_deletions
            ) {
              changed = true;
            }
          }
          if (!changed && Object.keys(prev).length === Object.keys(next).length) {
            return prev;
          }
          return next;
        });
      } finally {
        inFlight = false;
      }
    };
    const debounce = window.setTimeout(() => void poll(), 350);
    const interval = window.setInterval(() => void poll(), 3500);
    return () => {
      cancelled = true;
      window.clearTimeout(debounce);
      window.clearInterval(interval);
    };
  }, [activeTurnSig, liveDiffConversationId, liveDiffWorkspacePath]);

  const visibleMessages = useMemo(() => {
    const mapped = baseVisibleMessages.map(m => {
      if (m.role !== "assistant" || !m.active) return m;
      const liveGit = liveTurnDiffs[m.id];
      if (!liveGit) return m;
      return { ...m, turnDiff: liveGit };
    });
    const last = mapped.at(-1);
    const needsPendingReply =
      !group &&
      busy &&
      !snapshot.delegation_active &&
      last?.role === "user" &&
      !mapped.some(m => m.role === "assistant" && m.active);
    if (needsPendingReply && last) {
      mapped.push({
        id: `pending-reply:${last.id}`,
        role: "assistant",
        agent: executingAgent,
        text: "",
        created_at: last.created_at,
        activity: [],
        messageIds: [],
        startedAt: last.created_at,
        endedAt: null,
        active: true,
      });
    }
    return mapped;
  }, [baseVisibleMessages, liveTurnDiffs, group, busy, snapshot.delegation_active, executingAgent]);
  const timelineTurns = useMemo(
    () => buildTimelineTurns(visibleMessages, {
      isGroup: !!group,
      resolveAgentName: id => agentName(id ?? agent),
      formatClock: clock,
    }),
    [visibleMessages, group, agent],
  );
  const turnDiffOptions: TurnDiffOption[] = useMemo(() => {
    const withDiff = visibleMessages.filter(m => m.role === "assistant" && m.turnDiff);
    return withDiff.map((m, idx) => ({
      id: m.id,
      label: m.turnDiff!.live
        ? `进行中 (${m.turnDiff!.files.length} 个文件)`
        : idx === withDiff.length - 1
          ? `最新一轮 (${m.turnDiff!.files.length} 个文件)`
          : `第 ${idx + 1} 轮 (${m.turnDiff!.files.length} 个文件)`,
      summary: m.turnDiff!,
    }));
  }, [visibleMessages]);
  const openTurnDiff = useCallback((turnId: string, filePath?: string) => {
    setPreviewFile(null);
    setDiffTurnId(turnId);
    setDiffFile(filePath ?? null);
    setPanel("diff");
  }, []);
  const openFilePreview = useCallback((filePath: string, line?: number) => {
    setPreviewFile({ path: filePath, line });
    setPanel("diff");
  }, []);
  const userInputRequests = useMemo(
    () => snapshot.approvals.filter(item => item.method === "item/tool/requestUserInput" && Array.isArray(item.questions) && item.questions.length > 0),
    [snapshot.approvals],
  );
  const standardApprovals = useMemo(
    () => snapshot.approvals.filter(item => item.method !== "item/tool/requestUserInput"),
    [snapshot.approvals],
  );
  // 最新一轮若被用户中止，在对应的用户消息下提供“重新编辑”。
  const cancelledUserMessageId = useMemo(() => {
    if (busy) return null;
    let lastUserId: string | null = null;
    let cancelled = false;
    for (const m of visibleMessages) {
      if (m.role === "user" && !isDelegationReceipt(m)) { lastUserId = m.id; cancelled = false; continue; }
      if (lastUserId && m.role === "assistant" && !m.active && m.outcome === "cancelled") cancelled = true;
    }
    return cancelled ? lastUserId : null;
  }, [visibleMessages, busy]);
  function reeditMessage(message: Message) {
    if (text.trim() || files.length) {
      notify("输入框里已有内容，请先发送或清空后再重新编辑");
      return;
    }
    const restored = restoreUserDraft(message.text);
    setText(restored.text);
    setFiles([]);
    setReply(restored.reply);
    if (restored.droppedAttachments) notify("原消息的图片或附件未恢复，请重新添加");
    requestAnimationFrame(() => {
      input.current?.focus();
      input.current?.setSelectionRange(restored.text.length, restored.text.length);
    });
  }
  const hasMessages = visibleMessages.length > 0;
  const providerWorking = running(snapshot.session?.status);
  const attention = !!task?.members?.some(member => member.error) || !!error || !!snapshot.session?.error || !!probe?.sidebar_warning || !!task && ["blocked", "interrupted"].includes(task.status);
  const stateText = error ? "操作未完成" : snapshot.compacting_agent || compactingContext ? `正在整理 ${agentName(snapshot.compacting_agent ?? agent)} 的上下文…` : task?.status === "cancelling" ? "正在停止" : userInputRequests.length ? `${agentName(userInputRequests[0]?.agent_id ?? agent)} 等待你选择回答` : standardApprovals.length ? `${agentName(standardApprovals[0]?.agent_id ?? agent)} 等待你批准` : providerWorking ? `${agentName(executingAgent)} ${statusLabels[snapshot.session?.status ?? "running"] ?? "正在处理"}${task?.status === "paused" ? " · 结束后暂停" : ""}` : !group && snapshot.delegation_active ? "正在执行委派子任务" : sending ? "正在发送" : task ? task.status === "running" ? `${agentName(task.current_agent)} 正在处理` : taskLabels[task.status] ?? task.status : snapshot.session ? statusLabels[snapshot.session.status] ?? "就绪" : connecting ? "正在连接" : ready ? "就绪" : "尚未连接";
  useEffect(() => {
    drafts.set(scopeKey, { text, files, reply });
    const timer = window.setTimeout(() => {
      try {
        if (text) localStorage.setItem(`ai-gent.draft.${scopeKey}`, text);
        else localStorage.removeItem(`ai-gent.draft.${scopeKey}`);
      } catch {
        setError("草稿未能保存，请检查本机存储空间。");
      }
    }, 250);
    return () => window.clearTimeout(timer);
  }, [scopeKey, text, files, reply]);
  const feedSignature = useMemo(
    () =>
      visibleMessages
        .map(m => {
          const notesSig = m.active
            ? m.activity
                .filter(a => a.role === "assistant")
                .map(a => a.text.length)
                .join(",")
            : "";
          return `${m.id}:${m.text.length}:${m.active ? 1 : 0}:${m.activity.length > 0 ? 1 : 0}:${notesSig}:${m.turnDiff ? m.turnDiff.files.length : 0}`;
        })
        .join("|"),
    [visibleMessages],
  );
  useLayoutEffect(() => {
    const el = feed.current;
    if (!el || (hasMessages && !nearBottom.current)) return;
    const targetTop = hasMessages ? el.scrollHeight : 0;
    if (Math.abs(el.scrollTop - targetTop) > 0.5) {
      programmaticScrollRef.current = true;
      el.scrollTop = targetTop;
    }
    lastScrollTopRef.current = el.scrollTop;
    lastScrollHeightRef.current = el.scrollHeight;
  }, [scopeKey, hasMessages, feedSignature]);
  useEffect(() => {
    const el = feed.current;
    if (!el || typeof ResizeObserver === "undefined") return;
    const observer = new ResizeObserver(() => {
      if (!nearBottom.current) return;
      const targetTop = el.scrollHeight;
      if (Math.abs(el.scrollTop - targetTop) > 0.5) {
        programmaticScrollRef.current = true;
        el.scrollTop = targetTop;
      }
      lastScrollTopRef.current = el.scrollTop;
      lastScrollHeightRef.current = el.scrollHeight;
    });
    observer.observe(el);
    return () => observer.disconnect();
  }, [scopeKey]);
  useEffect(() => {
    if (!group || composingBlocked) return;
    if (members.includes(recipient) && recipient !== agent) onAgent(recipient);
  }, [recipient, agent, members.join(","), composingBlocked]);
  async function addFiles(items: File[]) {
    if (!items.length) return;
    try {
      const incoming = await prepareAttachments(items, files.length);
      setFiles(current => [...current, ...incoming]);
      setError(null);
    } catch (cause) { setError(String(cause)); }
  }
  async function attach(event: ChangeEvent<HTMLInputElement>) {
    await addFiles(Array.from(event.target.files ?? []));
    event.target.value = "";
  }
  function handlePaste(event: ClipboardEvent<HTMLTextAreaElement>) {
    if (composingBlocked) return;
    const clipboard = event.clipboardData;
    if (!clipboard) return;
    const pastedFiles = clipboard.files.length
      ? Array.from(clipboard.files)
      : Array.from(clipboard.items).filter(item => item.kind === "file").map(item => item.getAsFile()).filter((f): f is File => !!f);
    const plainText = clipboard.getData("text/plain");
    if (pastedFiles.length) {
      if (!plainText) event.preventDefault();
      void addFiles(pastedFiles);
      return;
    }
    if (plainText && isLargeTextPaste(plainText)) {
      event.preventDefault();
      if (files.length >= MAX_ATTACHMENTS) {
        setError(`一次最多添加 ${MAX_ATTACHMENTS} 个附件。`);
        return;
      }
      try {
        const attachment = createTextPasteAttachment(plainText, files.length + 1);
        setFiles(current => [...current, attachment]);
        setError(null);
        notify("超长文本已自动折叠为文本附件");
      } catch (cause) { setError(String(cause)); }
    }
  }
  function handleDrop(event: DragEvent<HTMLFormElement>) {
    event.preventDefault();
    setDragging(false);
    if (composingBlocked) return;
    const dropped = Array.from(event.dataTransfer?.files ?? []);
    if (dropped.length) void addFiles(dropped);
  }
  const skillsOpen = skillQuery !== null;
  useEffect(() => {
    if (skillsOpen) document.getElementById(`skill-option-${Math.min(skillIndex, skillItems.length - 1)}`)?.scrollIntoView({ block: "nearest" });
  }, [skillsOpen, skillIndex, skillItems.length]);
  const skillsScopeKeyRef = useRef("");
  useEffect(() => {
    let disposed = false;
    const nextKey = `${scopeKey}\0${agent}`;
    const scopeChanged = skillsScopeKeyRef.current !== nextKey;
    skillsScopeKeyRef.current = nextKey;
    setSkillsError(null);
    if (scopeChanged) {
      setSkills([]);
      setSkillsLoaded(false);
    }
    if (skillsOpen) {
      setSkillsLoading(true);
      setSkillIndex(0);
    } else if (!scopeChanged) {
      return;
    }
    if (!desktop) {
      setSkillsLoaded(true);
      setSkillsLoading(false);
      return;
    }
    invoke<Skill[]>("skills_list", { ...scope, agent }).then(items => {
      if (!disposed) {
        setSkills(items);
        setSkillsLoaded(true);
      }
    }).catch(cause => {
      if (!disposed && skillsOpen) setSkillsError(String(cause));
    }).finally(() => {
      if (!disposed) setSkillsLoading(false);
    });
    return () => { disposed = true; };
  }, [scopeKey, agent, skillsOpen]);
  function updateCommands(value: string, cursor: number, opts?: { isDelete?: boolean; fromSelect?: boolean }) {
    const match = activeMention(value, cursor);
    if (!match) {
      dismissedMentionRef.current = null;
      setMentions(false);
      setMentionQuery("");
      setMentionIndex(0);
    } else {
      setMentionQuery(match.query);
      if (!opts?.fromSelect) setMentionIndex(0);
      if (opts?.isDelete) {
        // Never pop open the @ menu while deleting backwards when it is closed,
        // and clear any stale dismissal so typing again immediately re-opens it.
        if (!mentions) {
          dismissedMentionRef.current = null;
        } else if (dismissedMentionRef.current === match.start) {
          setMentions(false);
        }
      } else if (opts?.fromSelect) {
        if (dismissedMentionRef.current === match.start) setMentions(false);
      } else {
        if (dismissedMentionRef.current !== match.start) {
          dismissedMentionRef.current = null;
          setMentions(true);
        }
      }
    }
    setSkillQuery(skillPrefix(value.slice(0, cursor))?.[1] ?? null);
    setSkillIndex(0);
  }
  function chooseSkill(skill: Skill) {
    const cursor = input.current?.selectionStart ?? text.length;
    const next = insertSkill(text, cursor, input.current?.selectionEnd ?? cursor, skill.name);
    if (!next) return;
    setText(next.text);
    setSkillQuery(null);
    requestAnimationFrame(() => { input.current?.focus(); input.current?.setSelectionRange(next.cursor, next.cursor); });
  }
  async function send(overrideMode?: "queue" | "steer") {
    if ((!text.trim() && !files.length) || composingBlocked || !ready) return;
    if (!desktop) { notify("请在桌面版中发送消息，浏览器预览不会调用 Agent"); return; }
    if (!group && editingQueueId) {
      const nextText = text.trim();
      if (!nextText) return;
      const targetId = editingQueueId;
      setSending(true); setError(null);
      try {
        await invoke("agent_queue_update", { ...scope, agent, id: targetId, text: nextText });
        setEditingQueueId(null);
        setText("");
        await onRefresh();
        notify("已更新排队消息");
      } catch (cause) {
        setError(String(cause));
      } finally {
        setSending(false);
      }
      return;
    }
    const targetAgent = recipient;
    if (!members.includes(targetAgent)) { setError("这个 Agent 不在当前群里，请先邀请成员。"); return; }
    const draftText = text;
    const draftFiles = files;
    const draftReply = reply;
    const baseText = draftText.trim() || (draftFiles.every(file => file.isImage) ? "请查看以下图片：" : "请查看以下附件：");
    const singleFollowUpMode: "queue" | "steer" | null = !group && busy
      ? (overrideMode === "steer" && canSteer ? "steer" : "queue")
      : null;
    const showOptimistic = singleFollowUpMode !== "queue";
    let optimisticContent = baseText;
    if (draftReply) optimisticContent = `> 回复 ${draftReply.author}：${draftReply.text.replace(/\n/g, " ").slice(0, 500)}\n\n${optimisticContent}`;
    for (const file of draftFiles) {
      optimisticContent += file.isImage && file.previewUrl
        ? `\n\n![${file.name}](${file.previewUrl})`
        : `\n\n附件：${file.name}（${formatAttachmentSize(file.size)}）`;
    }
    const optimisticId = `optimistic-${Date.now()}-${Math.random().toString(36).slice(2, 8)}`;
    const baselineCount = userMessageCount;
    setText(""); setFiles([]); setReply(null); setSkillQuery(null); setMentions(false);
    if (showOptimistic) {
      setOptimistic(current => [...current, { scopeKey, baselineCount, id: optimisticId, role: "user", text: optimisticContent, created_at: new Date().toISOString(), agent: targetAgent }]);
    }
    setSending(true); setError(null); updateFollowing(true);
    let createdDraftSession: GroupSession | PrivateSession | ProjectSession | null = null;
    try {
      let effectiveScope = scope;
      if (p.isDraft && p.onCreateDraftSession) {
        const seedTitle = deriveSessionTitle(draftText, draftFiles);
        const created = await p.onCreateDraftSession(seedTitle);
        if (!created) {
          throw new Error("无法创建新会话，请重试。");
        }
        effectiveScope = created.scope;
        createdDraftSession = created.session;
      }
      let content = baseText;
      if (draftReply) content = `> 回复 ${draftReply.author}：${draftReply.text.replace(/\n/g, " ").slice(0, 500)}\n\n${content}`;
      for (const file of draftFiles) {
        const saved = await invoke<SavedAttachment>("attachment_save", { name: file.name, mimeType: file.mimeType, data: file.dataBase64 });
        if (saved.is_image && file.previewUrl) {
          primeAttachmentPreview(saved.id, file.previewUrl);
        }
        content += saved.is_image
          ? `\n\n![${saved.name}](ai-gent-attachment:${saved.id})`
          : `\n\n附件：${saved.name}（${formatAttachmentSize(saved.size)}）\n文件路径：${saved.path}`;
      }
      const names = requestedSkills(draftText);
      if (names.length) content += await invoke<string>("skills_prepare", { ...effectiveScope, agents: recipients, names });
      const draftWikiRefs = wikiRefs;
      if (draftWikiRefs.length) {
        setWikiRefs([]);
      }
      const wikiRefsPayload = draftWikiRefs.length
        ? draftWikiRefs.map(({ source_id, rel_path, section }) => ({ source_id, rel_path, section: section ?? null }))
        : null;
      if (group) {
        await invoke("agent_group_send", { groupId: effectiveScope.groupId, targetAgent, models: p.collaborationModels, efforts: p.collaborationEfforts ?? {}, tiers: p.collaborationTiers ?? {}, text: content, wikiRefs: wikiRefsPayload });
      } else {
        await invoke("agent_send", {
          ...effectiveScope,
          agent,
          model,
          serviceTier: provider === "codex" ? p.codexServiceTier ?? "default" : null,
          reasoningEffort: p.reasoningEffort || null,
          followUpMode: singleFollowUpMode,
          text: content,
          wikiRefs: wikiRefsPayload,
        });
      }
      if (createdDraftSession) {
        drafts.delete(scopeKey);
        try { localStorage.removeItem(`ai-gent.draft.${scopeKey}`); } catch {}
        p.onCommitDraftSession?.(createdDraftSession);
      } else {
        await onRefresh();
      }
      if (showOptimistic) setOptimistic(current => current.filter(item => item.id !== optimisticId));
    }
    catch (cause) {
      if (createdDraftSession) {
        p.onCommitDraftSession?.(createdDraftSession);
      }
      if (showOptimistic) setOptimistic(current => current.filter(item => item.id !== optimisticId));
      setText(current => current || draftText);
      setFiles(current => current.length ? current : draftFiles);
      setReply(current => current ?? draftReply);
      const message = String(cause).replace(/^Error:\s*/, "");
      setError(message);
      notify(`发送失败：${message}`);
    } finally { setSending(false); }
  }
  async function action(command: string, args: Record<string, unknown> = {}, reportFailure = false) {
    if (!desktop) return;
    setActing(true); setError(null);
    try { await invoke(command, { ...scope, ...args }); await onRefresh(); }
    catch (cause) { setError(String(cause)); if (reportFailure) throw cause; } finally { setActing(false); }
  }
  function author(message: Message) { return message.role === "user" ? "我" : agentName(message.agent ?? agent); }
  function quote(message: Message) { setReply({ author: author(message), text: message.text }); input.current?.focus(); }
  function editText(event: ChangeEvent<HTMLTextAreaElement>) {
    const field = event.currentTarget;
    const inputType = (event.nativeEvent as InputEvent | undefined)?.inputType ?? "";
    const isDelete = inputType.startsWith("delete") || field.value.length < text.length;
    setText(field.value);
    updateCommands(field.value, field.selectionStart, { isDelete });
  }
  function chooseMention(id: string) {
    const name = mentionName(id);
    const field = input.current;
    const next = insertMention(text, field?.selectionStart ?? text.length, field?.selectionEnd ?? text.length, name);
    dismissedMentionRef.current = null;
    setText(next.text);
    setMentions(false);
    setMentionQuery("");
    setMentionIndex(0);
    setSkillQuery(null);
    requestAnimationFrame(() => {
      input.current?.focus();
      input.current?.setSelectionRange(next.cursor, next.cursor);
    });
  }
  return <section className={`chat-stage ${(p.session || p.isDraft) ? "session-chat" : ""}`} aria-label={title}>
    {collabOpen && group && <GroupCollabModal groupId={group.id} groupName={group.name} relayStatus={relayStatus} members={members} collaborationModels={p.collaborationModels} onOpenRelaySettings={() => { setCollabOpen(false); openRelaySettings(); }} onRefresh={onRefresh} onClose={() => setCollabOpen(false)} notify={notify} />}
    {evolutionOpen && <SubagentEvolutionModal conversationId={snapshot.conversation_id || scope.sessionId || scope.groupId || scope.projectId || agent} conversationTitle={title} isGroup={!!group} onClose={() => setEvolutionOpen(false)} />}
    {resultsOpen && group && scope.groupId && <TaskResults groupId={scope.groupId} latestTask={task} acting={acting} members={members} onClose={() => setResultsOpen(false)} notify={notify} onAction={async value => { if (!task) throw new Error("任务不存在，请刷新后重试。"); await action("group_task_control", { taskId: task.id, action: value }, true); }} />}
    {(p.session || p.isDraft) && group ? <header className="chat-header session-chat-header"><div className="session-chat-lead">{p.sidebarControls}<div className="session-chat-heading"><div className="session-breadcrumb"><button onClick={p.onGroups}><Icon name="group" size={12} />所有群聊</button><span>/</span><span>{group.name}</span><Icon name="right" size={12} /><span>{project?.name ?? "群专用目录"}</span></div><h1 title={title}><span className="session-heading-name">{title}</span>{p.session?.archived && <span className="session-archived-badge">已归档</span>}</h1></div></div><div className="chat-header-actions">{relayStatus && <button type="button" className="outline-button relay-room-badge" onClick={openRelaySettings} aria-label="打开共享协作设置" title={`RoomID: ${relayStatus.room_id} · 点击管理共享协作`}><Icon name="group" size={15} /><span>{`共享房间 · ${relayStatus.room_name} · 邀请码 ${relayStatus.invite_code}`}</span></button>}<button type="button" className="outline-button group-collab-trigger" onClick={() => setCollabOpen(true)} aria-label="打开协作看板"><Icon name="thought" size={16} />协作看板</button><button type="button" className="outline-button subagent-evolution-trigger" onClick={() => setEvolutionOpen(true)} aria-label="打开子代理演进视图"><Icon name="gitBranch" size={16} />子代理演进</button>{p.onOpenGit && hasGitHistory && <button type="button" className="outline-button" onClick={() => p.onOpenGit?.(gitWorkspacePath || undefined)} title="查看代码变更与 Git (⌘G)"><Icon name="diff" size={16} />代码变更</button>}<button className={`members-trigger ${panel === "members" ? "selected" : ""}`} onClick={() => setPanel(panel === "members" ? null : "members")} aria-label="查看聊天成员"><span className="stacked-avatars">{members.map(id => <Avatar agent={id} small key={id} />)}</span>{members.length} 位 Agent{relayStatus && relayStatus.peers.length > 0 ? ` · ${relayStatus.peers.length} 已挂载` : ""} · 你</button>{p.headerExtra}{p.session ? <div className="session-menu-control" ref={sessionMenuRef}><button className="icon-button" aria-label="会话操作" aria-expanded={sessionMenu} aria-controls="session-actions" onClick={() => setSessionMenu(!sessionMenu)}><Icon name="more" size={18} /></button>{sessionMenu && <div className="session-actions" id="session-actions"><button onClick={() => { setSessionMenu(false); p.onRenameSession?.(); }}>重命名会话</button><button disabled={p.sessionSaving || taskControllable} title={taskControllable ? "请先完成或停止当前任务" : undefined} onClick={() => { setSessionMenu(false); p.onArchiveSession?.(); }}>{p.session.archived ? "恢复会话" : "归档会话"}</button><button className="destructive-action" disabled={p.sessionSaving || taskControllable} onClick={() => { setSessionMenu(false); p.onDeleteSession?.(); }}>删除会话</button><hr /><button onClick={() => { setSessionMenu(false); setResultsOpen(true); }}>任务结果</button><button onClick={() => { setSessionMenu(false); onInvite(); }}>群设置</button><button onClick={() => { setSessionMenu(false); openRelaySettings(); }}>共享协作</button><button onClick={() => { setSessionMenu(false); onSettings(); }}>连接与设置</button></div>}</div> : <button className="icon-button" aria-label="群设置" onClick={onInvite}><Icon name="settings" size={17} /></button>}</div></header> : <header className="chat-header"><div className="chat-title">{p.sidebarControls}<Avatar agent={group ? "group" : agent} /><div><h1 title={title}>{title}{!group && <span className="node-badge">本地节点</span>}{p.session?.archived && <span className="session-archived-badge">已归档</span>}</h1><p><span className={`presence-dot ${ready ? "connected" : ""}`} />{group ? project ? `关联项目 · ${project.name}` : "本机协作群 · 独立上下文" : project ? project.name : `${agentName(agent)} · 本地节点`}</p></div></div><div className="chat-header-actions">{group && relayStatus && <button type="button" className="outline-button relay-room-badge" onClick={openRelaySettings} aria-label="打开共享协作设置" title={`RoomID: ${relayStatus.room_id} · 点击管理共享协作`}><Icon name="group" size={15} /><span>{`共享房间 · ${relayStatus.room_name} · 邀请码 ${relayStatus.invite_code}`}</span></button>}{p.onOpenGit && hasGitHistory && <button type="button" className="outline-button" onClick={() => p.onOpenGit?.(gitWorkspacePath || undefined)} title="查看代码变更与 Git (⌘G)"><Icon name="diff" size={16} />代码变更</button>}<button className={`members-trigger ${panel === "members" ? "selected" : ""}`} onClick={() => setPanel(panel === "members" ? null : "members")} aria-label="查看聊天成员"><span className="stacked-avatars">{sessionMembers.map(id => <Avatar agent={id} small key={id} />)}</span><span>{sessionMembers.length} 位 Agent{group && relayStatus && relayStatus.peers.length > 0 ? ` · ${relayStatus.peers.length} 已挂载` : ""}<span className="members-human"> · 你</span></span><Icon name="down" size={14} /></button><button type="button" className="outline-button subagent-evolution-trigger" onClick={() => setEvolutionOpen(true)} aria-label="打开子代理演进视图"><Icon name="gitBranch" size={17} />子代理演进</button>{group && <button type="button" className="outline-button group-collab-trigger" onClick={() => setCollabOpen(true)} aria-label="打开协作看板"><Icon name="thought" size={17} />协作看板</button>}{group && <button type="button" className="outline-button task-results-trigger" onClick={() => setResultsOpen(true)}><Icon name="file" size={17} />任务结果</button>}{group && <button className="outline-button invite-button" onClick={onInvite}><Icon name="settings" size={17} />群设置</button>}{p.headerExtra}{p.session ? <div className="session-menu-control" ref={sessionMenuRef}><button className="icon-button" aria-label="会话操作" aria-expanded={sessionMenu} aria-controls="session-actions" onClick={() => setSessionMenu(!sessionMenu)}><Icon name="more" size={18} /></button>{sessionMenu && <div className="session-actions" id="session-actions"><button onClick={() => { setSessionMenu(false); p.onRenameSession?.(); }}>重命名会话</button><button disabled={p.sessionSaving || busy} title={busy ? "请先完成或停止当前任务" : undefined} onClick={() => { setSessionMenu(false); p.onArchiveSession?.(); }}>{p.session.archived ? "恢复会话" : "归档会话"}</button><button className="destructive-action" disabled={p.sessionSaving || busy} onClick={() => { setSessionMenu(false); p.onDeleteSession?.(); }}>删除会话</button><hr /><button onClick={() => { setSessionMenu(false); onSettings(); }}>连接与设置</button></div>}</div> : <button className="icon-button" aria-label="连接与设置" onClick={onSettings}><Icon name="more" /></button>}</div></header>}
    <div className={`chat-stage-body ${panel === "diff" ? "with-diff-panel" : panel ? "with-panel" : ""}`}><div className="chat-main">
      <div className={`message-feed-shell ${timelineTurns.length >= 2 ? "has-timeline" : ""}`} ref={feedShell}>
      <TurnTimeline
        turns={timelineTurns}
        isGroup={!!group}
        feedRef={feed}
        shellRef={feedShell}
        onSelectTurn={jumpToTurn}
      />
      <div
        className={`message-feed ${following ? "is-following" : ""}`}
        ref={feed}
        onWheel={event => {
          if (event.deltaY < 0) updateFollowing(false);
        }}
        onTouchStart={event => {
          touchYRef.current = event.touches[0]?.clientY ?? null;
        }}
        onTouchMove={event => {
          const y = event.touches[0]?.clientY;
          if (y !== undefined && touchYRef.current !== null && y - touchYRef.current > 2) {
            updateFollowing(false);
          }
          if (y !== undefined) touchYRef.current = y;
        }}
        onScroll={event => {
          const el = event.currentTarget;
          const prevTop = lastScrollTopRef.current;
          const prevHeight = lastScrollHeightRef.current;
          lastScrollTopRef.current = el.scrollTop;
          lastScrollHeightRef.current = el.scrollHeight;
          if (programmaticScrollRef.current) {
            programmaticScrollRef.current = false;
            return;
          }
          const distanceFromBottom = el.scrollHeight - el.scrollTop - el.clientHeight;
          const scrolledUp = el.scrollTop < prevTop - 1 && el.scrollHeight >= prevHeight;
          const scrolledDown = el.scrollTop > prevTop + 1;
          if (scrolledUp) {
            updateFollowing(false);
          } else if (distanceFromBottom <= 24 && (nearBottom.current || scrolledDown)) {
            updateFollowing(true);
          } else if (nearBottom.current && distanceFromBottom > 80) {
            updateFollowing(false);
          }
        }}
        role="log"
        aria-label="聊天消息"
      >
        {!hasMessages && <div className="conversation-welcome"><div className={`welcome-mark ${group ? "group-mark" : ""}`}>{group ? <Icon name="group" size={37} /> : <Icon name="spark" size={37} />}</div><h2>{p.isDraft || p.session ? "一个需求，一段新对话" : group ? "围绕一个目标，一起讨论。" : "今天，想一起完成什么？"}</h2><p>{p.isDraft ? "直接输入你的需求，发送首条消息后将自动创建并命名会话。" : p.session ? p.session.archived ? "这个会话已归档，恢复后可继续讨论。" : "告诉成员这次要完成什么。这个会话从空上下文开始。" : group ? "直接发消息，成员会一起协调分工；@ 谁就只交给谁。" : `讨论一个想法，写一段代码，或把手头的事情交给 ${agentName(agent)}。`}</p><div className="prompt-suggestions">{(group ? ["一起梳理这个需求", "帮我检查一下方案"] : ["帮我理清一个想法", "一起开始一个新任务", "帮我检查一段代码"]).map(prompt => <button disabled={!!p.session?.archived} key={prompt} onClick={() => { setText(prompt); input.current?.focus(); }}>{prompt}<Icon name="right" size={14} /></button>)}</div></div>}
        {visibleMessages.map(message => {
          const isUser = message.role === "user";
          if (isDelegationReceipt(message)) {
            return (
              <div
                key={message.id}
                className={`message-group-block${flashingTurnId === message.id ? " is-turn-flash" : ""}`}
                data-turn-id={message.id}
              >
                <DelegationReceiptRow
                  text={message.text}
                  members={members}
                  onOpenFile={openFilePreview}
                  workspacePath={project?.primary_root ?? snapshot.session?.workspace_path}
                  onNotify={notify}
                />
              </div>
            );
          }
          const attachedTasks = !group
            ? (snapshot.delegated_tasks ?? []).filter(dt => matchesDelegatedParent(message, dt.parent_message_id))
            : [];
          const showAssistantAvatar = !isUser && !!group;
          const isSingleChat = !group;
          const bodyNode = message.text ? (
            <MessageBody
              text={message.text.trimEnd()}
              members={members}
              plainUser={isUser}
              hideDispatch={isSingleChat && attachedTasks.length > 0}
              onOpenFile={openFilePreview}
              workspacePath={project?.primary_root ?? snapshot.session?.workspace_path}
              onNotify={notify}
            />
          ) : null;
          const actionButtons = (
            <div className="message-actions">
              <button type="button" disabled={!message.text} onClick={() => quote(message)} aria-label={`回复${isUser ? "我的" : `${author(message)} 的`}消息`} title="回复"><Icon name="reply" size={14} /></button>
              {!isUser && message.text && desktop && <button type="button" onClick={() => setArchiveTarget({ title: `${title} 结论沉淀`, content: message.text.trim() })} aria-label="沉淀到知识库" title="沉淀到知识库（写入 00-inbox/）"><Icon name="download" size={14} /></button>}
              {!isUser && desktop && <button type="button" onClick={() => void handleForkMessage(message.id)} aria-label="从这里分叉" title="从这里分叉新会话（带入截至本条消息的摘要）"><Icon name="gitBranch" size={14} /></button>}
              <MessageCopyButton text={message.text} onNotify={notify} />
            </div>
          );
          return (
            <div key={message.id} className={`message-group-block${flashingTurnId === message.id ? " is-turn-flash" : ""}`} data-turn-id={isUser ? message.id : undefined}>
              <article className={`message-row ${isUser ? "outgoing" : "incoming"}${isSingleChat ? " is-minimal" : ""}`}>
                {showAssistantAvatar && <Avatar agent={message.agent ?? agent} />}
                <div className="message-content">
                  {!isSingleChat && !isUser && (
                    <div className="message-meta">
                      <strong>{author(message)}</strong>
                      <time>{clock(message.created_at)}</time>
                      {actionButtons}
                    </div>
                  )}
                  {!isUser && <TaskActivity block={message} />}
                  {bodyNode && (isUser ? <CollapsibleUserBubble text={message.text.trimEnd()}>{bodyNode}</CollapsibleUserBubble> : <div className="message-bubble">{bodyNode}</div>)}
                  {!isUser && message.turnDiff && <TurnDiffCard summary={message.turnDiff} active={panel === "diff" && diffTurnId === message.id} activeFile={panel === "diff" && diffTurnId === message.id ? diffFile : null} onViewDiff={filePath => openTurnDiff(message.id, filePath)} onNotify={notify} onReverted={() => setDiffRefresh(v => v + 1)} />}
                  {isUser && message.id === cancelledUserMessageId && (
                    <div className="message-retract-note" role="status">
                      <span>已中止这条消息的回复</span>
                      <button type="button" className="message-retract-action" onClick={() => reeditMessage(message)}>重新编辑</button>
                    </div>
                  )}
                  {(isUser || (isSingleChat && (!message.active || !!message.text))) && (
                    <div className={`message-footer${isUser ? " is-outgoing" : ""}`}>
                      {actionButtons}
                      <time>{clock(message.created_at)}</time>
                    </div>
                  )}
                </div>
              </article>
              {attachedTasks.length > 0 && <div className={`delegated-task-list${isSingleChat ? " is-minimal" : ""}`}>{attachedTasks.map(dt => <DelegatedTaskCard key={dt.id} task={dt} />)}</div>}
            </div>
          );
        })}
        {!group &&
          (snapshot.delegated_tasks ?? [])
            .filter(dt => !visibleMessages.some(m => matchesDelegatedParent(m, dt.parent_message_id)))
            .sort((a, b) => timestamp(a.created_at) - timestamp(b.created_at))
            .map(dt => (
              <div key={dt.id} className="delegated-task-list is-minimal">
                <DelegatedTaskCard task={dt} />
              </div>
            ))}
      </div>
      {!following && hasMessages && (
        <button type="button" className="scroll-bottom-btn" onClick={scrollToBottom} aria-label="滚动到最新消息">
          {busy && <span className="scroll-bottom-dot" aria-hidden="true" />}
          <span>{busy ? "回到最新输出" : "回到底部"}</span>
          <Icon name="down" size={14} />
        </button>
      )}
      </div>
      <div className="composer-area">
        <div className={`chat-status ${attention ? "needs-attention" : ""}`} role="status" aria-live="polite">
          <span className={`presence-dot ${busy ? "connected" : ""}`} /><span className="chat-status-text">{group && task?.members?.length && task.status === "running" && !error && !snapshot.approvals.length ? "群任务正在处理" : agentUnavailable ? agentUnavailableText : p.session?.archived ? "会话已归档，恢复后可继续讨论" : stateText}{task && task.queued_count > 0 ? ` · ${task.queued_count} 项待处理` : ""}{!group && queuedMessages.length > 0 ? ` · ${queuedMessages.length} 条排队${pausedQueueCount > 0 ? "（已暂停）" : ""}` : ""}</span>
          {(attention || standardApprovals.length > 0) && <button type="button" className="status-detail-button" onClick={() => setPanel("status")}>{standardApprovals.length ? "查看请求" : "查看详情"}</button>}
        </div>
        {group && (busy || taskControllable || attention) && (
          <GroupMemberStatus
            snapshot={snapshot}
            members={members}
            acting={acting || sending}
            onRetryMember={memberAgent => {
              if (!task) return;
              void action("group_task_control", { taskId: task.id, action: `retry_${memberAgent}` }, true);
            }}
          />
        )}
        {userInputRequests.length > 0 && (
          <UserInputCard
            request={userInputRequests[0]}
            fallbackAgent={agent}
            acting={acting || sending}
            onSubmit={answers => void action("agent_answer_user_input", {
              agent: userInputRequests[0].agent_id ?? agent,
              id: userInputRequests[0].id,
              answers,
              delegatedTaskId: userInputRequests[0].delegated_task_id,
            })}
            onSkip={() => void action("agent_answer_user_input", {
              agent: userInputRequests[0].agent_id ?? agent,
              id: userInputRequests[0].id,
              answers: {},
              delegatedTaskId: userInputRequests[0].delegated_task_id,
            })}
          />
        )}
        {!group && queuedMessages.length > 0 && (
          <QueuedMessagesBar
            items={queuedMessages}
            busy={busy}
            canSteer={canSteer}
            acting={acting || sending}
            editingId={editingQueueId}
            onEdit={startEditQueued}
            onRemove={id => void action("agent_queue_remove", { agent, id })}
            onSendNow={(id, preferSteer) => void action("agent_queue_send_now", { agent, id, preferSteer })}
            onResume={() => void action("agent_queue_resume", { agent })}
            onClear={() => void action("agent_queue_clear", { agent })}
          />
        )}
        <form className={`composer ${dragging ? "dragging" : ""} ${mentionTone ? `has-mention has-mention-${mentionTone}` : ""} ${editingQueueId ? "is-editing-queue" : ""}`} onDragOver={event => { event.preventDefault(); if (!composingBlocked) setDragging(true); }} onDragLeave={event => { if (!event.currentTarget.contains(event.relatedTarget as Node)) setDragging(false); }} onDrop={handleDrop} onSubmit={event => { event.preventDefault(); void send(); }}>
          {editingQueueId && (
            <div className="queue-edit-banner">
              <Icon name="edit" size={14} />
              <span>正在编辑排队消息 · Enter 保存 · Esc 取消</span>
              <button type="button" className="icon-button" aria-label="取消编辑排队消息" onClick={cancelEditQueued}>
                <Icon name="close" size={14} />
              </button>
            </div>
          )}
          {reply && <div className="reply-preview"><Icon name="reply" size={16} /><div><strong>回复 {reply.author}</strong><p>{formatReplyPreview(reply.text)}</p></div><button type="button" className="icon-button" aria-label="取消回复" onClick={() => setReply(null)}><Icon name="close" size={15} /></button></div>}
          {!!files.length && (
            <div className="attachment-list">
              {files.map((file, index) => (
                <div className="attachment-chip" key={`${file.name}-${index}`}>
                  {file.isImage && file.previewUrl ? (
                    <button
                      type="button"
                      className="attachment-preview-trigger"
                      aria-label={`放大图片：${file.name}`}
                      aria-haspopup="dialog"
                      onClick={() => setPreviewImage({ src: file.previewUrl!, alt: file.name })}
                    >
                      <img className="attachment-thumb" src={file.previewUrl} alt={file.name} />
                      <span>{file.name}<small>{formatAttachmentSize(file.size)} · 图片</small></span>
                    </button>
                  ) : (
                    <>
                      <Icon name="file" size={18} />
                      <span>{file.name}<small>{formatAttachmentSize(file.size)} · 文件</small></span>
                    </>
                  )}
                  <button type="button" aria-label={`移除附件 ${file.name}`} onClick={() => setFiles(current => current.filter((_, i) => i !== index))}>
                    <Icon name="close" size={13} />
                  </button>
                </div>
              ))}
            </div>
          )}
          {previewImage && createPortal(
            <Dialog title="图片预览" onClose={() => setPreviewImage(null)}>
              <div className="image-preview">
                <img src={previewImage.src} alt={previewImage.alt} decoding="async" />
              </div>
            </Dialog>,
            document.body,
          )}
          {skillsOpen && <div className="skill-suggestions" id="skill-suggestions" role="listbox" aria-label="技能列表">
            <div className="menu-caption">{agentName(agent)} · 技能 {skillsLoading ? "" : `(${skills.length})`}</div>
            {skillsLoading ? <p role="status">正在读取本地和运行时技能…</p> : skillsError ? <p role="alert">{skillsError}</p> : !skillItems.length ? <p role="status">{desktop ? "没有匹配的技能。请检查搜索词或当前 Agent 的技能配置。" : "请在桌面版中读取本地技能。"}</p> : skillItems.map((skill, index) => <button type="button" role="option" id={`skill-option-${index}`} aria-selected={index === Math.min(skillIndex, skillItems.length - 1)} key={skill.name} disabled={composingBlocked} onMouseDown={event => event.preventDefault()} onClick={() => chooseSkill(skill)}><strong>/{skill.name}<small className="skill-source">{skill.source}</small></strong><span>{skill.description || "本地技能"}</span></button>)}
          </div>}
          {mentionsOpen && <div className="mention-menu" id="mention-menu" role="listbox" aria-label="选择要 @ 的成员" ref={mentionMenuRef}><div className="menu-caption">选择要 @ 的成员</div>{mentionItems.map((id, index) => <button type="button" role="option" id={`mention-option-${index}`} aria-selected={index === activeMentionIndex} key={id} disabled={composingBlocked} onMouseEnter={() => setMentionIndex(index)} onMouseDown={event => event.preventDefault()} onClick={() => chooseMention(id)}><Avatar agent={id} small /><span>{agentName(id)}<small>{providerKind(id)} · {id.slice(0, 8)}</small></span>{target === id && <Icon name="check" size={16} />}</button>)}</div>}
          {(boundWikiSourceIds.length > 0 || wikiRefs.length > 0) && (
            <div className="composer-wiki-chips">
              {boundWikiSourceIds.map(sid => (
                <span
                  key={`kb:${sid}`}
                  className="wiki-context-chip is-source"
                  title={`本会话知识库：${wikiSourceNameMap.get(sid) ?? sid}`}
                >
                  <Icon name="folder" size={12} />
                  <span>{wikiSourceNameMap.get(sid) ?? sid}</span>
                  {!group && (
                    <button
                      type="button"
                      className="wiki-chip-remove"
                      onClick={() => void removeBoundWikiSource(sid)}
                      aria-label={`取消关联知识库 ${wikiSourceNameMap.get(sid) ?? sid}`}
                      title="取消关联该知识库"
                    >
                      <Icon name="close" size={11} />
                    </button>
                  )}
                </span>
              ))}
              {wikiRefs.map(refItem => (
                <span
                  key={`${refItem.source_id}:${refItem.rel_path}`}
                  className="wiki-context-chip is-ref"
                  title={`仅本轮引用：${refItem.rel_path}`}
                >
                  <Icon name="file" size={12} />
                  <span>{refItem.title || refItem.rel_path}</span>
                  <button
                    type="button"
                    className="wiki-chip-remove"
                    onClick={() => setWikiRefs(prev => prev.filter(x => !(x.source_id === refItem.source_id && x.rel_path === refItem.rel_path)))}
                    aria-label="移除引用"
                    title="移除该文档引用"
                  >
                    <Icon name="close" size={11} />
                  </button>
                </span>
              ))}
            </div>
          )}
          <label className="sr-only" htmlFor="chat-input">输入消息</label>
          <div className={`composer-editor ${hasComposerHighlight ? "has-highlight" : ""}`}>
            {hasComposerHighlight && (
              <div className="composer-highlight" ref={highlight} aria-hidden="true">
                {composerParts.map((part, index) =>
                  part.kind === "mention" ? (
                    <mark key={index} className={`composer-mention is-${part.provider ?? "default"}`}>{part.text}</mark>
                  ) : part.kind === "skill" ? (
                    <mark key={index} className="composer-skill">{part.text}</mark>
                  ) : (
                    <span key={index}>{part.text}</span>
                  ),
                )}
                {text.endsWith("\n") ? "\u200b" : null}
              </div>
            )}
            <textarea id="chat-input" ref={input} value={text} onChange={editText} onPaste={handlePaste} onScroll={event => { if (highlight.current) { highlight.current.scrollTop = event.currentTarget.scrollTop; highlight.current.scrollLeft = event.currentTarget.scrollLeft; } }} onSelect={event => updateCommands(event.currentTarget.value, event.currentTarget.selectionStart, { fromSelect: true })} placeholder={agentUnavailable ? agentUnavailableText : p.session?.archived ? "恢复会话后可继续讨论" : editingQueueId ? "修改排队消息内容，Enter 保存，Esc 取消…" : group ? "在这个会话里继续讨论，输入 / 调用技能，或 @ 指定成员…" : busy ? (canSteer ? "执行中继续输入，Enter 加入排队，或在上方点击 ↵ 纠偏（⌘Enter 直接纠偏）…" : "执行中也可继续输入，发送后自动排队等待…") : "把想法写下来，输入 / 调用技能，支持粘贴或拖拽图片与文件…"} aria-expanded={skillsOpen} aria-controls={skillsOpen ? "skill-suggestions" : undefined} aria-activedescendant={skillsOpen && skillItems.length ? `skill-option-${Math.min(skillIndex, skillItems.length - 1)}` : undefined} disabled={composingBlocked} maxLength={25000} rows={1} onKeyDown={event => {
            if (isImeKeyEvent(event.nativeEvent)) return;
            if (event.key === "Backspace" && !skillsOpen && !event.metaKey && !event.ctrlKey && !event.altKey) {
              const field = event.currentTarget;
              const removed = deleteSkillTokenAtCursor(text, field.selectionStart, field.selectionEnd);
              if (removed) {
                event.preventDefault();
                setText(removed.text);
                updateCommands(removed.text, removed.cursor, { isDelete: true });
                requestAnimationFrame(() => {
                  input.current?.setSelectionRange(removed.cursor, removed.cursor);
                });
                return;
              }
            }
            if (editingQueueId && event.key === "Escape") {
              event.preventDefault();
              cancelEditQueued();
              return;
            }
            if (!group && !text && !editingQueueId && event.altKey && event.key === "ArrowUp" && queuedMessages.length > 0) {
              event.preventDefault();
              startEditQueued(queuedMessages[queuedMessages.length - 1]);
              return;
            }
            if (!group && busy && canSteer && !editingQueueId && !text.trim() && (event.metaKey || event.ctrlKey) && event.shiftKey && event.key === "Enter" && queuedMessages.length > 0) {
              event.preventDefault();
              void action("agent_queue_send_now", { agent, id: queuedMessages[0].id, preferSteer: true });
              return;
            }
            if (skillsOpen) {
              if (event.key === "Escape") { event.preventDefault(); setSkillQuery(null); return; }
              if (event.key === "ArrowDown" || event.key === "ArrowUp") {
                event.preventDefault();
                setSkillIndex(index => (index + (event.key === "ArrowDown" ? 1 : -1) + Math.max(1, skillItems.length)) % Math.max(1, skillItems.length));
                return;
              }
              if ((event.key === "Enter" && !event.shiftKey) || event.key === "Tab") {
                if (skillItems.length) { event.preventDefault(); chooseSkill(skillItems[Math.min(skillIndex, skillItems.length - 1)]); return; }
                if (event.key === "Enter") { event.preventDefault(); return; }
              }
            }
            if (mentionsOpen) {
              if (event.key === "Escape") {
                event.preventDefault();
                dismissedMentionRef.current = activeMention(text, event.currentTarget.selectionStart)?.start ?? null;
                setMentions(false);
                return;
              }
              if (event.key === "ArrowDown" || event.key === "ArrowUp") {
                event.preventDefault();
                setMentionIndex(index => (index + (event.key === "ArrowDown" ? 1 : -1) + mentionItems.length) % mentionItems.length);
                return;
              }
              if ((event.key === "Enter" && !event.shiftKey) || event.key === "Tab") {
                event.preventDefault();
                chooseMention(mentionItems[activeMentionIndex]);
                return;
              }
            }
            if (!group && busy && !editingQueueId && (event.metaKey || event.ctrlKey) && !event.shiftKey && event.key === "Enter") {
              event.preventDefault();
              void send(canSteer ? "steer" : "queue");
              return;
            }
            if (event.key === "Enter" && !event.shiftKey) {
              event.preventDefault();
              void send();
            }
          }} />
          </div>
          <div className="composer-toolbar"><div className="composer-tools"><input className="sr-only" type="file" ref={fileInput} multiple onChange={attach} tabIndex={-1} aria-label="添加图片或文件" /><button className="icon-button" type="button" title="添加图片或文件（单文件不超过 10 MB，支持粘贴和拖拽）" aria-label="添加图片或文件" disabled={composingBlocked || !!editingQueueId} onClick={() => fileInput.current?.click()}><Icon name="attach" size={20} /></button><div className="mention-control" ref={mentionControlRef}><button className={`icon-button ${mentionsOpen ? "selected" : ""}`} type="button" aria-label="指定 Agent" disabled={composingBlocked || !!editingQueueId} onClick={() => { dismissedMentionRef.current = null; setMentionQuery(""); setMentionIndex(0); setMentions(!mentions); }}><Icon name="at" size={19} /></button></div>{desktop && <WikiPickerPopover conversationId={wikiConversationId} isGroup={!!group} isProject={!!scope.projectId} disabled={composingBlocked || !!editingQueueId} sources={wikiSources} explicitBinding={explicitWikiBinding} defaultPrivateSourceId={defaultPrivateWikiSourceId} effectiveSourceIds={boundWikiSourceIds} selectedRefs={wikiRefs} onOpen={() => setWikiRefreshTick(t => t + 1)} onSaveBinding={saveWikiBinding} onToggleRef={toggleWikiRef} onClearRefs={() => setWikiRefs([])} />}<span className="toolbar-divider" /><span className="composer-execution-controls">{scope.projectId && !group && <ProjectAgentPicker agent={agent} disabled={busy || taskControllable || !!p.session?.archived} onAgent={onAgent} onSettings={onSettings} />}<ModelConfigPopover agent={agent} members={members} isGroup={!!group} probe={probe} connecting={connecting} model={model} reasoningEffort={p.reasoningEffort} serviceTier={p.codexServiceTier} disabled={agentUnavailable || !!p.session?.archived} busy={busy || taskControllable} onAgent={p.onAgent} onModel={onModel} onReasoningEffort={p.onReasoningEffort} onServiceTier={p.onServiceTier} onConnect={onConnect} canSaveAsDefault={p.canSaveAsDefault} defaultScopeLabel={p.defaultScopeLabel} onSaveAsDefault={p.onSaveAsDefault} /></span><ContextMeter agent={agent} members={members} isGroup={!!group} model={model} contextUsage={snapshot.context_usage} compactingAgent={snapshot.compacting_agent} compacting={compactingContext} onCompact={() => void handleCompactContext()} /></div><div className="composer-submit">{!probe && !agentUnavailable && <button type="button" className="connect-link" onClick={onConnect} disabled={connecting}>{connecting ? "连接中…" : `连接 ${agentName(agent)}`}</button>}{(busy || taskControllable) && <button className="send-button stop-button" type="button" aria-label="停止任务" title="停止当前任务" disabled={acting || sending || (taskControllable ? task?.status === "cancelling" : ["cancel_requested", "stopping"].includes(snapshot.session?.status ?? ""))} onClick={() => taskControllable && task ? action("group_task_control", { taskId: task.id, action: "cancel" }) : action("agent_cancel", { agent: executingAgent })}><Icon name="stop" size={18} /></button>}<button className={`send-button ${!group && (editingQueueId || busy) ? "queue-button" : ""}`} type="submit" aria-label={!group && editingQueueId ? "保存排队消息" : !group && busy ? "加入排队" : "发送消息"} title={!desktop ? "请在桌面版中发送" : !group && editingQueueId ? "保存排队消息 (Enter)" : group && busy ? "发送插话，各成员在自己的当前轮结束后处理" : !group && busy ? (canSteer ? "加入排队等待 (Enter 排队 · ⌘Enter 直接纠偏)" : "加入排队等待，当前轮完成后自动发送") : "发送消息"} disabled={composingBlocked || !ready || (!text.trim() && !files.length) || !desktop}><Icon name={!group && editingQueueId ? "check" : !group && busy ? "queue" : "send"} size={19} /></button></div></div>
        </form><div className="composer-footer"><span>{p.session ? "本会话独立上下文" : group ? `发送给 ${recipients.map(id => agentName(id)).join("、")}${recipients.length > 1 ? " · 协调分工" : " · 单独处理"}` : "私聊记录独立保存"}</span><span>{!group && busy ? (<>Enter 排队{canSteer && <><span className="keyboard-separator">·</span>⌘Enter 直接纠偏</>} {queuedMessages.length > 0 && <><span className="keyboard-separator">·</span>⌥↑ 编辑排队</>}</>) : (<>Enter 发送<span className="keyboard-separator">·</span>Shift + Enter 换行</>)}</span></div>
      </div>
    </div>{archiveTarget && <WikiArchiveDialog initialTitle={archiveTarget.title} initialContent={archiveTarget.content} defaultSourceId={boundWikiSourceIds[0] ?? null} sourceConversation={title} onArchived={res => { setArchiveTarget(null); notify(`已沉淀到知识库：${res.rel_path}${res.rescan_triggered ? "（已通知 LLM Wiki 重扫）" : ""}`); }} onClose={() => setArchiveTarget(null)} />}{panel === "diff" ? (
      <TurnDiffDrawer
        turns={turnDiffOptions}
        selectedTurnId={diffTurnId}
        selectedFile={diffFile}
        previewFile={previewFile}
        workspacePath={project?.primary_root ?? snapshot.session?.workspace_path ?? undefined}
        refreshToken={diffRefresh}
        onSelectTurn={id => {
          setPreviewFile(null);
          setDiffTurnId(id);
        }}
        onSelectFile={setDiffFile}
        onPreviewFile={filePath => openFilePreview(filePath)}
        onClearPreview={() => {
          setPreviewFile(null);
          if (!diffTurnId && turnDiffOptions.length > 0) {
            setDiffTurnId(turnDiffOptions[turnDiffOptions.length - 1].id);
          }
        }}
        onOpenFullGit={p.onOpenGit}
        onClose={() => {
          setPreviewFile(null);
          setPanel(null);
        }}
      />
    ) : panel && <aside className="detail-panel" aria-label={panel === "members" ? "聊天成员" : "运行状态"}>
      <div className="panel-heading"><h2>{panel === "members" ? "聊天成员" : "运行状态"}</h2><button className="icon-button" aria-label="关闭详情" onClick={() => setPanel(null)}><Icon name="close" size={17} /></button></div>
      {panel === "members" ? group ? <>
        <GroupMembers group={group} onUpdated={updated => { p.onGroupUpdated?.(updated); notify("群成员已更新"); }} onSettings={onInvite} />
        <div className="panel-subsection relay-members-section">
          {relayStatus ? (
            <>
              <p className="panel-caption">
                {`共享房间 · ${relayStatus.room_name}（${RELAY_ROOM_MODE_LABELS[relayStatus.room_mode] ?? relayStatus.room_mode}）· 邀请码 ${relayStatus.invite_code}`}
              </p>
              {relayStatus.peers.length > 0 ? (
                relayStatus.peers.map(peer => {
                  const avail = RELAY_AVAILABILITY_MAP[peer.availability] ?? {
                    label: peer.availability,
                    ready: false,
                  };
                  return (
                    <div className="person-row" key={peer.address}>
                      <Avatar agent={peer.provider_kind} small label={peer.agent_display_name} />
                      <div>
                        <strong>{peer.address}</strong>
                        <small>
                          {`${peer.user_display_name} · ${peer.agent_display_name}`}
                          {peer.model_hint ? ` · ${peer.model_hint}` : ""}
                        </small>
                        {peer.capabilities.length > 0 && (
                          <div className="provider-caps" style={{ marginTop: 4 }}>
                            {peer.capabilities.map(cap => (
                              <span className="provider-cap-pill" key={cap}>
                                {RELAY_CAPABILITY_LABELS[cap] ?? cap}
                              </span>
                            ))}
                          </div>
                        )}
                      </div>
                      <span className={`availability ${avail.ready ? "ready" : ""}`}>
                        {avail.label}
                      </span>
                    </div>
                  );
                })
              ) : (
                <p className="panel-caption">房间内暂未挂载 @handle/agent 成员。</p>
              )}
            </>
          ) : (
            <p className="panel-caption">本群尚未绑定独立 Relay 共享协作房间。</p>
          )}
          <button
            type="button"
            className="outline-button panel-add"
            aria-label="打开共享协作设置"
            onClick={openRelaySettings}
          >
            <Icon name="group" size={16} />
            <span>{relayStatus ? "管理共享协作房间" : "绑定共享协作房间"}</span>
          </button>
        </div>
      </> : <><p className="panel-caption">1 位主负责人 · 1 位成员</p><div className="person-row"><Avatar agent="me" small /><div><strong>我</strong><small>本机用户</small></div><span className="availability ready">你</span></div><div className="person-row" key={agent}><Avatar agent={agent} small /><div><strong>{agentName(agent)}</strong><small>{agents.find(a => a.id === agent)?.description}</small></div><span className="availability ready">{probe ? "已就绪" : "主负责人"}</span></div>{mentionSourceMembers.length > 0 && <div className="panel-subsection"><p className="panel-caption">可按需委派的本机 Agent（未加入会话）</p>{mentionSourceMembers.map(id => <div className="person-row" key={id}><Avatar agent={id} small /><div><strong>{agentName(id)}</strong><small>{agents.find(a => a.id === id)?.description}</small></div><span className="availability">可 @ 委派</span></div>)}</div>}<div className="panel-note"><Icon name="shield" /><p>单聊上下文仅由主 Agent 维护；按需委派的子任务在独立上下文中运行，不会拉入群聊。</p></div></> : <>
        {group && task && <div className="collaboration-card" aria-label="协作任务">
          <div className="collaboration-heading"><strong>{taskLabels[task.status] ?? task.status}</strong><span>已执行 {task.turn_count} 次{task.queued_count > 0 ? ` · ${task.queued_count} 条待处理` : ""}</span></div>
          <p className="collaboration-objective" title={task.objective}>{task.objective}</p>
          <details><summary>任务与模型</summary><p>任务：{task.id}</p><div>{task.members?.map(member=><p key={member.agent}>{agentName(member.agent)}：{member.model || "未选择模型"}</p>)}</div><p>交接和文件依据可在“任务结果”中查看。本轮回复不代表已验证通过，完成与否由你确认。</p></details>
          {task.error && <p className="collaboration-reason">{task.error}</p>}
          <div className="collaboration-actions"><button type="button" className="outline-button" onClick={() => setResultsOpen(true)}>查看任务结果</button>
            {!["cancelling", "cancelled", "completed"].includes(task.status) &&
              task.members
                ?.filter(member => members.includes(member.agent) && (member.status === "blocked" || member.status === "interrupted"))
                .map(member => (
                  <button
                    type="button"
                    className="outline-button"
                    key={`retry-${member.agent}`}
                    disabled={acting || !desktop}
                    aria-label={`重试 ${agentName(member.agent)}`}
                    onClick={() => void action("group_task_control", { taskId: task.id, action: `retry_${member.agent}` }, true)}
                  >
                    重试 {agentName(member.agent)}
                  </button>
                ))}
            {task.status === "running" && <button type="button" className="outline-button" disabled={acting} onClick={() => action("group_task_control", { taskId: task.id, action: "pause" })}>暂停接力</button>}
            {task.status === "paused" && <button type="button" className="outline-button" disabled={acting} onClick={() => action("group_task_control", { taskId: task.id, action: "resume" })}>继续接力</button>}
            {["running", "paused", "cancelling"].includes(task.status) && <button type="button" className="outline-button" disabled={acting || task.status === "cancelling"} onClick={() => action("group_task_control", { taskId: task.id, action: "cancel" })}>停止</button>}
            {["idle", "awaiting_review"].includes(task.status) && <button type="button" className="primary" disabled={acting} onClick={() => action("group_task_control", { taskId: task.id, action: "accept" })}>确认完成</button>}
          </div>
        </div>}
        {standardApprovals.map(approval => <div className="approval-card" key={approval.id}><div><Icon name="shield" size={18} /><strong>{approval.is_delegated ? `委派子任务 (${agentName(approval.agent_id ?? agent)})` : agentName(approval.agent_id ?? agent)} 需要你批准{approval.method.includes("fileChange") ? "文件修改" : "命令执行"}</strong></div><pre>{approval.command ?? "请检查对话中的文件变更。"}</pre>{approval.cwd && <small>{approval.cwd}</small>}<p>{approval.reason}</p><div className="approval-actions"><button className="outline-button" disabled={acting} onClick={() => action("agent_approve", { agent: approval.agent_id ?? agent, id: approval.id, allow: false, delegatedTaskId: approval.delegated_task_id })}>拒绝</button><button className="primary" disabled={acting} onClick={() => action("agent_approve", { agent: approval.agent_id ?? agent, id: approval.id, allow: true, delegatedTaskId: approval.delegated_task_id })}>批准本次</button></div></div>)}
        {(error || snapshot.session?.error) && <div className="inline-error" role="alert">{error ?? snapshot.session?.error}</div>}
        {probe?.sidebar_warning && <div className="sync-notice">最近列表同步未完成，私聊仍可使用。{probe.sidebar_warning}</div>}
        {provider === "gemini" && <p className="panel-caption">Gemini 使用自己的 CLI 和原厂登录，当前已开启自动批准模式（无独立沙箱隔离）。</p>}
        {provider === "claude" && <p className="panel-caption">Claude Code 使用本机 claude CLI 与原厂登录，支持流式回复、工具调用与多轮会话恢复。</p>}
        {provider === "deepseek" && <p className="panel-caption">DeepSeek 按消息更新，按当前运行时提供的工具执行任务。</p>}
        {(project || snapshot.session?.workspace_path) && <div className="project-context"><span>{project ? "当前项目" : "本群工作目录"}</span>{project && <strong>{project.name}</strong>}<code>{project?.primary_root ?? snapshot.session?.workspace_path}</code></div>}
      </>}
    </aside>}</div>
  </section>;
}
