import { useEffect, useMemo, useState } from "react";
import MessageBody from "./MessageBody";
import { desktop } from "./api";
import {
  allowedDispatchModesForCapabilities, applyRelayPatch, canEditGroupGovernanceDocs,
  checkRelayPatch, CREATOR_SUBAGENT_LABELS, DEFAULT_SHARED_DOC_META, DISPATCH_MODE_LABELS,
  dispatchRemoteEnvelope, DOC_KIND_LABELS, ENVELOPE_STATUS_LABELS, extractEnvelopeInstruction,
  formatCollabTime, formatEnvelopeRoute, formatPatchOrigin, formatPeerOptionLabel,
  PATCH_STATUS_LABELS, rejectRelayPatch, resolvePreferredSubagent, runCreatorSubagent,
  SHARED_DOC_KINDS, upsertGroupSharedDoc, type CreatorSubagentKind, type GroupSharedDoc,
  type RelayEnvelope, type RelayPatchStream, type RemoteDispatchMode, type SharedDocKind,
  type SharedGroupStatus,
} from "./relayApi";

const SAVE_DOC_LABELS: Record<"idle" | "busy", string> = { idle: "保存共享文档", busy: "保存中…" };
const DISPATCH_SEND_LABELS: Record<"idle" | "busy", string> = { idle: "发起跨端派发", busy: "派发中…" };
const SYNC_ROOM_LABELS: Record<"idle" | "busy", string> = { idle: "立即同步房间", busy: "同步中…" };
const PATCH_CHECK_LABELS: Record<"idle" | "busy", string> = { idle: "无损冲突预检", busy: "预检中…" };
const PATCH_APPLY_LABELS: Record<"idle" | "busy", string> = { idle: "汇入主干河道", busy: "汇入中…" };
const PATCH_REJECT_LABELS: Record<"idle" | "busy", string> = { idle: "驳回补丁", busy: "驳回中…" };
const PATCH_PREVIEW_LABELS: Record<"open" | "closed", string> = { open: "收起补丁原文", closed: "展开补丁原文" };

interface DocsTabProps {
  groupId: string; docs: GroupSharedDoc[]; relayStatus: SharedGroupStatus | null;
  members: string[]; collaborationModels: Record<string, string>;
  onReload: () => Promise<void>; onError: (message: string) => void; notify: (text: string) => void;
}

function SharedDocsTab({ groupId, docs, relayStatus, members, collaborationModels, onReload, onError, notify }: DocsTabProps) {
  const canEdit = canEditGroupGovernanceDocs(relayStatus);
  const [docKind, setDocKind] = useState<SharedDocKind>("agent_record");
  const [slug, setSlug] = useState(DEFAULT_SHARED_DOC_META.agent_record.slug);
  const [title, setTitle] = useState(DEFAULT_SHARED_DOC_META.agent_record.title);
  const [content, setContent] = useState("");
  const [editorOpen, setEditorOpen] = useState(false);
  const [saving, setSaving] = useState(false);
  const [runningKind, setRunningKind] = useState<CreatorSubagentKind | null>(null);

  function selectKindPreset(nextKind: SharedDocKind) {
    setDocKind(nextKind);
    const existing = docs.find(item => item.doc_kind === nextKind);
    setSlug(existing?.slug ?? DEFAULT_SHARED_DOC_META[nextKind].slug);
    setTitle(existing?.title ?? DEFAULT_SHARED_DOC_META[nextKind].title);
    setContent(existing?.content ?? "");
  }

  async function handleRunSubagent(subagentKind: CreatorSubagentKind) {
    setRunningKind(subagentKind); onError("");
    try {
      const preferred = resolvePreferredSubagent(members, collaborationModels);
      const doc = await runCreatorSubagent({ groupId, subagentKind, agentId: preferred.agentId, model: preferred.model });
      await onReload();
      notify(`已更新「${doc.title}」v${doc.version}`);
    } catch (cause) { onError(String(cause)); }
    finally { setRunningKind(null); }
  }

  async function handleSaveDoc() {
    setSaving(true); onError("");
    try {
      const doc = await upsertGroupSharedDoc({ groupId, docKind, slug, title, content });
      setEditorOpen(false);
      await onReload();
      notify(`已保存「${doc.title}」v${doc.version}`);
    } catch (cause) { onError(String(cause)); }
    finally { setSaving(false); }
  }

  return (
    <div style={{ display: "flex", flexDirection: "column", gap: 12 }}>
      {canEdit ? (
        <div style={{ display: "flex", gap: 8, flexWrap: "wrap", alignItems: "center" }}>
          {(["context_extractor", "wiki_maintainer"] as CreatorSubagentKind[]).map(kind => (
            <button key={kind} type="button" className="primary" disabled={runningKind !== null || !desktop} onClick={() => void handleRunSubagent(kind)}>
              {CREATOR_SUBAGENT_LABELS[kind][runningKind === kind ? "busy" : "idle"]}
            </button>
          ))}
          <button type="button" className="outline-button" disabled={!desktop} onClick={() => { if (!editorOpen) selectKindPreset(docKind); setEditorOpen(!editorOpen); }}>
            {editorOpen ? "收起手动编辑" : "手动编辑 / 新建文档"}
          </button>
        </div>
      ) : (
        <p className="field-help" style={{ margin: 0, padding: "10px 12px", borderRadius: 8, border: "1px solid var(--line)", background: "var(--sidebar)" }}>
          {`只读镜像（由群创建者端 @${relayStatus?.creator_handle ?? "creator"} 维护广播）`}
        </p>
      )}
      {canEdit && editorOpen && (
        <form onSubmit={e => { e.preventDefault(); void handleSaveDoc(); }} style={{ padding: 12, borderRadius: 10, border: "1px solid var(--line)", background: "var(--sidebar)", display: "flex", flexDirection: "column", gap: 8 }}>
          <div style={{ display: "flex", gap: 8, flexWrap: "wrap" }}>
            <select className="text-input" style={{ flex: 1, minWidth: 160 }} aria-label="公共文档类型" value={docKind} onChange={e => selectKindPreset(e.target.value as SharedDocKind)}>
              {SHARED_DOC_KINDS.map(k => <option key={k} value={k}>{DOC_KIND_LABELS[k]}</option>)}
            </select>
            <input className="text-input" style={{ flex: 1, minWidth: 140 }} aria-label="文档标识 slug" value={slug} onChange={e => setSlug(e.target.value)} placeholder="文档标识 slug" />
            <input className="text-input" style={{ flex: 2, minWidth: 180 }} aria-label="文档标题" value={title} onChange={e => setTitle(e.target.value)} placeholder="文档标题" />
          </div>
          <textarea className="text-input" rows={5} aria-label="公共文档正文" value={content} onChange={e => setContent(e.target.value)} placeholder="输入任务大纲或公共 Wiki Markdown 内容…" />
          <div style={{ display: "flex", justifyContent: "flex-end" }}>
            <button type="submit" className="primary" disabled={saving || !desktop || !slug.trim() || !title.trim()}>{SAVE_DOC_LABELS[saving ? "busy" : "idle"]}</button>
          </div>
        </form>
      )}
      {docs.length === 0 && <p className="panel-caption" style={{ margin: "6px 0" }}>本群暂未生成共享任务大纲或公共 Wiki。</p>}
      {docs.map(doc => (
        <div key={`${doc.doc_kind}:${doc.slug}`} style={{ padding: 14, borderRadius: 10, border: "1px solid var(--line)", background: "var(--surface)", display: "flex", flexDirection: "column", gap: 8 }}>
          <div style={{ display: "flex", justifyContent: "space-between", alignItems: "center", gap: 8, flexWrap: "wrap" }}>
            <div style={{ display: "flex", alignItems: "center", gap: 8, flexWrap: "wrap" }}>
              <strong>{doc.title}</strong>
              <span className="provider-cap-pill">{DOC_KIND_LABELS[doc.doc_kind] ?? doc.doc_kind}</span>
              <small style={{ color: "var(--muted)" }}>{`${doc.slug} · v${doc.version} · @${doc.updated_by} · ${formatCollabTime(doc.updated_at)}`}</small>
            </div>
            {canEdit && <button type="button" className="outline-button" disabled={!desktop} aria-label={`编辑 ${doc.title}`} onClick={() => { setDocKind(doc.doc_kind as SharedDocKind); setSlug(doc.slug); setTitle(doc.title); setContent(doc.content); setEditorOpen(true); }}>编辑</button>}
          </div>
          <MessageBody text={doc.content} />
        </div>
      ))}
    </div>
  );
}

interface DispatchTabProps {
  groupId: string; relayStatus: SharedGroupStatus | null; envelopes: RelayEnvelope[]; syncing: boolean;
  onSyncRoom: () => Promise<void>; onOpenRelaySettings: () => void;
  onReload: () => Promise<void>; onError: (message: string) => void; notify: (text: string) => void;
}

function RemoteDispatchTab({ groupId, relayStatus, envelopes, syncing, onSyncRoom, onOpenRelaySettings, onReload, onError, notify }: DispatchTabProps) {
  const peers = relayStatus?.peers ?? [];
  const [peerAddress, setPeerAddress] = useState(peers[0]?.address ?? "");
  const selectedPeer = useMemo(() => peers.find(p => p.address === peerAddress) ?? peers[0] ?? null, [peers, peerAddress]);
  const allowedModes = useMemo(() => allowedDispatchModesForCapabilities(selectedPeer?.capabilities ?? []), [selectedPeer]);
  const [mode, setMode] = useState<RemoteDispatchMode>(allowedModes[0] ?? "discuss");
  const [title, setTitle] = useState("");
  const [instruction, setInstruction] = useState("");
  const [sending, setSending] = useState(false);

  useEffect(() => {
    if (selectedPeer && selectedPeer.address !== peerAddress) setPeerAddress(selectedPeer.address);
    if (!allowedModes.includes(mode)) setMode(allowedModes[0] ?? "discuss");
  }, [selectedPeer, peerAddress, allowedModes, mode]);

  async function handleDispatch() {
    if (!selectedPeer || !title.trim() || !instruction.trim()) return;
    setSending(true);
    onError("");
    try {
      await dispatchRemoteEnvelope({ groupId, toHandle: selectedPeer.handle, toAgent: selectedPeer.agent_id, kind: "task", mode, title, instruction });
      setTitle("");
      setInstruction("");
      await onReload();
      notify(`已向 ${selectedPeer.address} 发出跨端任务信封`);
    } catch (cause) {
      onError(String(cause));
    } finally {
      setSending(false);
    }
  }

  return (
    <div style={{ display: "flex", flexDirection: "column", gap: 12 }}>
      {!relayStatus ? (
        <div style={{ padding: 14, borderRadius: 10, border: "1px solid var(--line)", background: "var(--sidebar)", display: "flex", justifyContent: "space-between", alignItems: "center", gap: 10, flexWrap: "wrap" }}>
          <span className="field-help" style={{ margin: 0 }}>当前群聊尚未绑定共享协作房间；绑定后即可向房间内已挂载的 @handle/agent 派发跨端任务。</span>
          <button type="button" className="primary" onClick={onOpenRelaySettings}>前往绑定共享房间</button>
        </div>
      ) : (
        <form onSubmit={e => { e.preventDefault(); void handleDispatch(); }} style={{ padding: 12, borderRadius: 10, border: "1px solid var(--line)", background: "var(--sidebar)", display: "flex", flexDirection: "column", gap: 8 }}>
          <div style={{ display: "flex", gap: 8, flexWrap: "wrap" }}>
            <select className="text-input" style={{ flex: 2, minWidth: 220 }} aria-label="目标跨端 Agent" value={selectedPeer?.address ?? ""} onChange={e => setPeerAddress(e.target.value)} disabled={peers.length === 0}>
              {peers.length === 0 && <option value="">房间内暂无已挂载 Agent</option>}
              {peers.map(peer => <option key={peer.address} value={peer.address}>{formatPeerOptionLabel(peer)}</option>)}
            </select>
            <select className="text-input" style={{ flex: 1, minWidth: 160 }} aria-label="派发执行模式" value={mode} onChange={e => setMode(e.target.value as RemoteDispatchMode)} disabled={!selectedPeer}>
              {allowedModes.map(m => <option key={m} value={m}>{DISPATCH_MODE_LABELS[m]}</option>)}
            </select>
          </div>
          <input className="text-input" aria-label="跨端任务标题" value={title} onChange={e => setTitle(e.target.value)} placeholder="输入跨端任务标题（仅附带干净上下文切片与共享大纲摘要）…" />
          <textarea className="text-input" rows={3} aria-label="跨端任务指令" value={instruction} onChange={e => setInstruction(e.target.value)} placeholder="输入具体任务指令、验收边界或审查关注点…" />
          <div style={{ display: "flex", justifyContent: "space-between", alignItems: "center", gap: 8, flexWrap: "wrap" }}>
            <button type="button" className="outline-button" disabled={syncing || !desktop} onClick={() => void onSyncRoom()}>{SYNC_ROOM_LABELS[syncing ? "busy" : "idle"]}</button>
            <button type="submit" className="primary" disabled={sending || !desktop || !selectedPeer || !title.trim() || !instruction.trim()}>{DISPATCH_SEND_LABELS[sending ? "busy" : "idle"]}</button>
          </div>
        </form>
      )}
      {envelopes.length === 0 && <p className="panel-caption" style={{ margin: "6px 0" }}>当前房间暂无跨端任务派发信封记录。</p>}
      {envelopes.map(env => {
        const instructionText = extractEnvelopeInstruction(env.context_slice);
        return (
          <div key={env.id} style={{ padding: 12, borderRadius: 10, border: "1px solid var(--line)", background: "var(--surface)", display: "flex", flexDirection: "column", gap: 6 }}>
            <div style={{ display: "flex", justifyContent: "space-between", alignItems: "center", gap: 8, flexWrap: "wrap" }}>
              <div style={{ display: "flex", alignItems: "center", gap: 8, flexWrap: "wrap" }}>
                <strong>{env.title}</strong>
                <span className="provider-cap-pill">{ENVELOPE_STATUS_LABELS[env.status] ?? env.status}</span>
                <span className="provider-cap-pill">{DISPATCH_MODE_LABELS[env.mode] ?? env.mode}</span>
              </div>
              <small style={{ color: "var(--muted)" }}>{`${formatEnvelopeRoute(env)} · ${formatCollabTime(env.updated_at)}`}</small>
            </div>
            {instructionText && <p style={{ margin: 0, fontSize: 13, color: "var(--text-2)", whiteSpace: "pre-wrap" }}>{instructionText}</p>}
            {env.result_summary && <MessageBody text={env.result_summary} />}
            {env.patch && <small style={{ color: "var(--ok)" }}>{`附带补丁：${env.patch.files.length} 个文件（基线 ${env.patch.base_head.slice(0, 8)}）`}</small>}
          </div>
        );
      })}
    </div>
  );
}

interface PatchConfluenceTabProps {
  relayStatus: SharedGroupStatus | null;
  patches: RelayPatchStream[];
  syncing: boolean;
  onSyncRoom: () => Promise<void>;
  onReload: () => Promise<void>;
  onError: (message: string) => void;
  notify: (text: string) => void;
}

function PatchConfluenceTab({
  relayStatus,
  patches,
  syncing,
  onSyncRoom,
  onReload,
  onError,
  notify,
}: PatchConfluenceTabProps) {
  const [busyAction, setBusyAction] = useState<{
    id: string;
    op: "check" | "apply" | "reject";
  } | null>(null);
  const [expandedMap, setExpandedMap] = useState<Record<string, boolean>>({});
  const [rejectNotes, setRejectNotes] = useState<Record<string, string>>({});

  async function runPatchOperation(
    id: string,
    op: "check" | "apply" | "reject",
    work: () => Promise<string>,
  ) {
    setBusyAction({ id, op });
    onError("");
    try {
      const message = await work();
      await onReload();
      notify(message);
    } catch (cause) {
      await onReload().catch(() => {});
      onError(String(cause));
    } finally {
      setBusyAction(null);
    }
  }

  function togglePatchPreview(id: string) {
    setExpandedMap(prev => ({
      ...prev,
      [id]: !prev[id],
    }));
  }

  return (
    <div style={{ display: "flex", flexDirection: "column", gap: 12 }}>
      <div
        style={{
          padding: "10px 12px",
          borderRadius: 10,
          border: "1px solid var(--line)",
          background: "var(--sidebar)",
          display: "flex",
          justifyContent: "space-between",
          alignItems: "center",
          gap: 10,
          flexWrap: "wrap",
        }}
      >
        <span className="field-help" style={{ margin: 0 }}>
          河流汇流协议：支流独立演进并回传干净 Unified Git Patch；主干先执行 git apply --check 无损预检，确认无冲突后再汇入主干工作区。
        </span>
        {relayStatus && (
          <button
            type="button"
            className="outline-button"
            disabled={syncing || !desktop}
            onClick={() => void onSyncRoom()}
          >
            {SYNC_ROOM_LABELS[syncing ? "busy" : "idle"]}
          </button>
        )}
      </div>

      {patches.length === 0 && (
        <p className="panel-caption" style={{ margin: "6px 0" }}>
          当前群聊暂无待预检或已归档的支流补丁记录。
        </p>
      )}

      {patches.map(patch => {
        const isMerged = patch.status === "merged";
        const isBusy = busyAction !== null;
        const isChecking = busyAction?.id === patch.id && busyAction.op === "check";
        const isApplying = busyAction?.id === patch.id && busyAction.op === "apply";
        const isRejecting = busyAction?.id === patch.id && busyAction.op === "reject";
        const isExpanded = Boolean(expandedMap[patch.id]);
        const baseShort = patch.base_head.trim()
          ? patch.base_head.trim().slice(0, 8)
          : "未标注";
        const rejectDraft = rejectNotes[patch.id] ?? "";

        return (
          <div
            key={patch.id}
            style={{
              padding: 14,
              borderRadius: 10,
              border: "1px solid var(--line)",
              background: "var(--surface)",
              display: "flex",
              flexDirection: "column",
              gap: 10,
            }}
          >
            <div
              style={{
                display: "flex",
                justifyContent: "space-between",
                alignItems: "center",
                gap: 8,
                flexWrap: "wrap",
              }}
            >
              <div style={{ display: "flex", alignItems: "center", gap: 8, flexWrap: "wrap" }}>
                <strong>{patch.task_title}</strong>
                <span className="provider-cap-pill">
                  {PATCH_STATUS_LABELS[patch.status] ?? patch.status}
                </span>
                <small style={{ color: "var(--muted)" }}>
                  {`${formatPatchOrigin(patch)} · 基线 ${baseShort} · ${patch.files.length} 个变更文件 · ${formatCollabTime(patch.updated_at)}`}
                </small>
              </div>
              <button
                type="button"
                className="outline-button"
                aria-expanded={isExpanded}
                aria-label={`${PATCH_PREVIEW_LABELS[isExpanded ? "open" : "closed"]}：${patch.task_title}`}
                onClick={() => togglePatchPreview(patch.id)}
              >
                {PATCH_PREVIEW_LABELS[isExpanded ? "open" : "closed"]}
              </button>
            </div>

            {patch.files.length > 0 && (
              <div style={{ display: "flex", gap: 6, flexWrap: "wrap", alignItems: "center" }}>
                <small style={{ color: "var(--muted)" }}>变更文件：</small>
                {patch.files.map(file => (
                  <code
                    key={file}
                    style={{
                      padding: "2px 8px",
                      borderRadius: 6,
                      border: "1px solid var(--line)",
                      background: "var(--rail)",
                      fontSize: 12,
                    }}
                  >
                    {file}
                  </code>
                ))}
              </div>
            )}

            {patch.conflict_detail && (
              <div
                style={{
                  padding: "8px 10px",
                  borderRadius: 8,
                  border: "1px solid var(--line)",
                  background: "var(--rail)",
                  fontSize: 12,
                  color: "var(--text-2)",
                  whiteSpace: "pre-wrap",
                }}
              >
                <strong style={{ display: "block", marginBottom: 4 }}>冲突详情 / 驳回备注</strong>
                {patch.conflict_detail}
              </div>
            )}

            {!isMerged && (
              <div
                style={{
                  display: "flex",
                  gap: 8,
                  flexWrap: "wrap",
                  alignItems: "center",
                }}
              >
                <button
                  type="button"
                  className="outline-button"
                  disabled={isBusy || !desktop}
                  aria-label={`无损冲突预检：${patch.task_title}`}
                  onClick={() =>
                    void runPatchOperation(patch.id, "check", async () => {
                      const checked = await checkRelayPatch(patch.id);
                      if (checked.status === "clean") {
                        return `预检无冲突：「${checked.task_title}」可安全汇入主干`;
                      }
                      return `预检发现冲突：请检视「${checked.task_title}」冲突详情`;
                    })
                  }
                >
                  {PATCH_CHECK_LABELS[isChecking ? "busy" : "idle"]}
                </button>
                <button
                  type="button"
                  className="primary"
                  disabled={isBusy || !desktop}
                  aria-label={`汇入主干河道：${patch.task_title}`}
                  onClick={() =>
                    void runPatchOperation(patch.id, "apply", async () => {
                      const merged = await applyRelayPatch(patch.id);
                      return `已将「${merged.task_title}」汇入主干工作区并登记汇流日志`;
                    })
                  }
                >
                  {PATCH_APPLY_LABELS[isApplying ? "busy" : "idle"]}
                </button>
                <input
                  className="text-input"
                  style={{ flex: 1, minWidth: 180 }}
                  aria-label={`驳回说明：${patch.task_title}`}
                  value={rejectDraft}
                  onChange={e =>
                    setRejectNotes(prev => ({
                      ...prev,
                      [patch.id]: e.target.value,
                    }))
                  }
                  placeholder="可选：填写冲突消解或驳回原因…"
                />
                <button
                  type="button"
                  className="outline-button"
                  disabled={isBusy || !desktop}
                  aria-label={`驳回补丁：${patch.task_title}`}
                  onClick={() =>
                    void runPatchOperation(patch.id, "reject", async () => {
                      const rejected = await rejectRelayPatch(patch.id, rejectDraft);
                      return `已驳回支流补丁「${rejected.task_title}」`;
                    })
                  }
                >
                  {PATCH_REJECT_LABELS[isRejecting ? "busy" : "idle"]}
                </button>
              </div>
            )}

            {isExpanded && (
              <pre
                style={{
                  margin: 0,
                  padding: 12,
                  borderRadius: 8,
                  border: "1px solid var(--line)",
                  background: "var(--rail)",
                  fontSize: 12,
                  lineHeight: 1.55,
                  maxHeight: 320,
                  overflow: "auto",
                  whiteSpace: "pre-wrap",
                  overflowWrap: "anywhere",
                }}
              >
                {patch.patch_text}
              </pre>
            )}
          </div>
        );
      })}
    </div>
  );
}

interface Props {
  tab: "docs" | "dispatch" | "patches"; groupId: string; relayStatus: SharedGroupStatus | null;
  members: string[]; collaborationModels: Record<string, string>;
  docs: GroupSharedDoc[]; envelopes: RelayEnvelope[]; patches: RelayPatchStream[]; syncing: boolean;
  onSyncRoom: () => Promise<void>; onOpenRelaySettings: () => void;
  onReload: () => Promise<void>; onError: (message: string) => void; notify: (text: string) => void;
}

export default function GroupCollabTabs({ tab, groupId, relayStatus, members, collaborationModels, docs, envelopes, patches, syncing, onSyncRoom, onOpenRelaySettings, onReload, onError, notify }: Props) {
  if (tab === "docs") {
    return <SharedDocsTab groupId={groupId} docs={docs} relayStatus={relayStatus} members={members} collaborationModels={collaborationModels} onReload={onReload} onError={onError} notify={notify} />;
  }
  if (tab === "patches") {
    return (
      <PatchConfluenceTab
        relayStatus={relayStatus}
        patches={patches}
        syncing={syncing}
        onSyncRoom={onSyncRoom}
        onReload={onReload}
        onError={onError}
        notify={notify}
      />
    );
  }
  return <RemoteDispatchTab groupId={groupId} relayStatus={relayStatus} envelopes={envelopes} syncing={syncing} onSyncRoom={onSyncRoom} onOpenRelaySettings={onOpenRelaySettings} onReload={onReload} onError={onError} notify={notify} />;
}
