import { useEffect, useMemo, useState } from "react";
import Dialog from "../../components/Dialog";
import GroupCollabTabs from "./GroupCollabTabs";
import { desktop } from "./api";
import {
  countIdeasByStatus, deleteGroupIdea, filterGroupIdeas, formatCollabTime,
  IDEA_FILTER_LABELS, IDEA_NEXT_STATUS_LABELS, IDEA_STATUS_LABELS, IDEA_STATUS_ORDER,
  listGroupIdeas, listGroupSharedDocs, listRelayEnvelopes, listRelayPatches, nextIdeaStatus,
  normalizeIdeaStatus, RELAY_ROOM_MODE_LABELS, syncRelayGroup, upsertGroupIdea,
  type GroupIdea, type GroupSharedDoc, type IdeaStatus, type RelayEnvelope,
  type RelayPatchStream, type SharedGroupStatus,
} from "./relayApi";

type CollabTab = "ideas" | "docs" | "dispatch" | "patches";
const COLLAB_TAB_ORDER: CollabTab[] = ["ideas", "docs", "dispatch", "patches"];
const COLLAB_TAB_LABELS: Record<CollabTab, string> = {
  ideas: "团队 Idea 看板",
  docs: "公共 Wiki & 协作记录",
  dispatch: "跨端任务派发",
  patches: "支流补丁汇流",
};
const SYNC_BUTTON_LABELS: Record<"idle" | "busy", string> = { idle: "立即同步房间", busy: "正在同步…" };
const ADD_IDEA_LABELS: Record<"idle" | "busy", string> = { idle: "新增 Idea", busy: "保存中…" };
const ROOM_SETTINGS_LABELS: Record<"bound" | "unbound", string> = { bound: "房间设置", unbound: "绑定共享房间" };

interface IdeaTabProps { groupId: string; ideas: GroupIdea[]; onReload: () => Promise<void>; onError: (message: string) => void; notify: (text: string) => void; }

function IdeaBoardTab({ groupId, ideas, onReload, onError, notify }: IdeaTabProps) {
  const [filter, setFilter] = useState<IdeaStatus | "all">("all");
  const [title, setTitle] = useState("");
  const [summary, setSummary] = useState("");
  const [status, setStatus] = useState<IdeaStatus>("inbox");
  const [busyId, setBusyId] = useState<string | null>(null);
  const counts = useMemo(() => countIdeasByStatus(ideas), [ideas]);
  const visibleIdeas = useMemo(() => filterGroupIdeas(ideas, filter), [ideas, filter]);
  const filterKeys: Array<IdeaStatus | "all"> = ["all", ...IDEA_STATUS_ORDER];

  async function runIdeaAction(actionId: string, work: () => Promise<string>) {
    setBusyId(actionId); onError("");
    try { const msg = await work(); await onReload(); notify(msg); }
    catch (cause) { onError(String(cause)); }
    finally { setBusyId(null); }
  }

  async function handleAddIdea() {
    if (!title.trim()) return;
    await runIdeaAction("__new__", async () => {
      await upsertGroupIdea({ groupId, title, summary, status });
      setTitle(""); setSummary(""); setStatus("inbox");
      return "已添加团队 Idea 卡片";
    });
  }

  async function handleAdvance(idea: GroupIdea) {
    const next = nextIdeaStatus(idea.status);
    await runIdeaAction(idea.id, async () => {
      await upsertGroupIdea({ groupId, id: idea.id, title: idea.title, summary: idea.summary, status: next, linkedOutlineSlug: idea.linked_outline_slug });
      return `Idea 已更新为「${IDEA_STATUS_LABELS[next]}」`;
    });
  }

  return (
    <div style={{ display: "flex", flexDirection: "column", gap: 12 }}>
      <form onSubmit={e => { e.preventDefault(); void handleAddIdea(); }} style={{ padding: 12, borderRadius: 10, border: "1px solid var(--line)", background: "var(--sidebar)", display: "flex", flexDirection: "column", gap: 8 }}>
        <div style={{ display: "flex", gap: 8, flexWrap: "wrap" }}>
          <input className="text-input" style={{ flex: 2, minWidth: 200 }} aria-label="新增 Idea 标题" maxLength={120} value={title} onChange={e => setTitle(e.target.value)} placeholder="输入待讨论或立项的团队 Idea 标题…" />
          <select className="text-input" style={{ flex: 1, minWidth: 120 }} aria-label="Idea 初始状态" value={status} onChange={e => setStatus(e.target.value as IdeaStatus)}>
            {IDEA_STATUS_ORDER.map(item => <option key={item} value={item}>{IDEA_STATUS_LABELS[item]}</option>)}
          </select>
          <button type="submit" className="primary" disabled={busyId !== null || !desktop || !title.trim()}>{ADD_IDEA_LABELS[busyId === "__new__" ? "busy" : "idle"]}</button>
        </div>
        <textarea className="text-input" rows={2} aria-label="Idea 补充说明" value={summary} onChange={e => setSummary(e.target.value)} placeholder="补充背景、争议点或预期产出（绑定共享房间后自动广播给全员）…" />
      </form>
      <div role="group" aria-label="按状态筛选 Idea" style={{ display: "flex", gap: 6, flexWrap: "wrap" }}>
        {filterKeys.map(key => <button key={key} type="button" className={filter === key ? "primary" : "outline-button"} onClick={() => setFilter(key)}>{`${IDEA_FILTER_LABELS[key]} (${counts[key]})`}</button>)}
      </div>
      {visibleIdeas.length === 0 && <p className="panel-caption" style={{ margin: "6px 0" }}>暂无匹配的团队 Idea 卡片。</p>}
      {visibleIdeas.map(idea => {
        const norm = normalizeIdeaStatus(idea.status);
        return (
          <div key={idea.id} style={{ padding: 12, borderRadius: 10, border: "1px solid var(--line)", background: "var(--surface)", display: "flex", flexDirection: "column", gap: 6 }}>
            <div style={{ display: "flex", justifyContent: "space-between", alignItems: "center", gap: 8, flexWrap: "wrap" }}>
              <div style={{ display: "flex", alignItems: "center", gap: 8, flexWrap: "wrap" }}>
                <strong>{idea.title}</strong>
                <span className="provider-cap-pill">{IDEA_STATUS_LABELS[norm]}</span>
                <small style={{ color: "var(--muted)" }}>{`${idea.author_label} · ${formatCollabTime(idea.updated_at)}`}</small>
              </div>
              <div style={{ display: "flex", gap: 6 }}>
                <button type="button" className="outline-button" disabled={busyId !== null || !desktop} aria-label={`${IDEA_NEXT_STATUS_LABELS[norm]}：${idea.title}`} onClick={() => void handleAdvance(idea)}>{IDEA_NEXT_STATUS_LABELS[norm]}</button>
                <button type="button" className="outline-button" disabled={busyId !== null || !desktop} aria-label={`删除 Idea：${idea.title}`} onClick={() => void runIdeaAction(idea.id, async () => { await deleteGroupIdea(groupId, idea.id); return "已删除 Idea 卡片"; })}>删除</button>
              </div>
            </div>
            {idea.summary.trim() && <p style={{ margin: 0, color: "var(--text-2)", whiteSpace: "pre-wrap", lineHeight: 1.6 }}>{idea.summary}</p>}
          </div>
        );
      })}
    </div>
  );
}

interface Props {
  groupId: string; groupName: string; relayStatus: SharedGroupStatus | null;
  members: string[]; collaborationModels: Record<string, string>;
  onOpenRelaySettings: () => void; onRefresh: () => Promise<void>;
  onClose: () => void; notify: (text: string) => void;
}

export default function GroupCollabModal({
  groupId, groupName, relayStatus, members, collaborationModels,
  onOpenRelaySettings, onRefresh, onClose, notify,
}: Props) {
  const [tab, setTab] = useState<CollabTab>("ideas");
  const [ideas, setIdeas] = useState<GroupIdea[]>([]);
  const [docs, setDocs] = useState<GroupSharedDoc[]>([]);
  const [envelopes, setEnvelopes] = useState<RelayEnvelope[]>([]);
  const [patches, setPatches] = useState<RelayPatchStream[]>([]);
  const [loading, setLoading] = useState(true);
  const [syncing, setSyncing] = useState(false);
  const [error, setError] = useState("");

  async function fetchCollabBundle() {
    const [nextIdeas, nextDocs, nextEnvelopes, nextPatches] = await Promise.all([
      listGroupIdeas(groupId),
      listGroupSharedDocs(groupId),
      relayStatus ? listRelayEnvelopes(groupId).catch(() => []) : Promise.resolve([]),
      listRelayPatches(groupId).catch(() => []),
    ]);
    return { nextIdeas, nextDocs, nextEnvelopes, nextPatches };
  }

  useEffect(() => {
    let active = true;
    setLoading(true);
    setError("");
    void fetchCollabBundle()
      .then(res => {
        if (!active) return;
        setIdeas(res.nextIdeas);
        setDocs(res.nextDocs);
        setEnvelopes(res.nextEnvelopes);
        setPatches(res.nextPatches);
      })
      .catch(cause => { if (active) setError(String(cause)); })
      .finally(() => { if (active) setLoading(false); });
    return () => { active = false; };
  }, [groupId, relayStatus?.room_id]);

  async function reloadAll() {
    const res = await fetchCollabBundle();
    setIdeas(res.nextIdeas);
    setDocs(res.nextDocs);
    setEnvelopes(res.nextEnvelopes);
    setPatches(res.nextPatches);
  }

  async function handleSyncRoom() {
    setSyncing(true); setError("");
    try {
      const summary = await syncRelayGroup(groupId);
      await reloadAll();
      await onRefresh();
      notify(`房间同步完成（推送 ${summary.published_messages} 条 · 拉取 ${summary.pulled_events} 条）`);
    } catch (cause) { setError(String(cause)); }
    finally { setSyncing(false); }
  }

  const roomCaption = relayStatus
    ? `共享房间：${relayStatus.room_name}（${RELAY_ROOM_MODE_LABELS[relayStatus.room_mode] ?? relayStatus.room_mode} · ${relayStatus.peers.length} 位已挂载 Agent）`
    : "当前为本地群协作看板；绑定独立 Relay 房间后可跨设备同步与派发。";

  return (
    <Dialog title={`协作看板 · ${groupName}`} onClose={onClose} wide>
      <div className="task-results">
        <div style={{ display: "flex", justifyContent: "space-between", alignItems: "center", gap: 8, flexWrap: "wrap", marginBottom: 10 }}>
          <span className="field-help" style={{ margin: 0 }}>{roomCaption}</span>
          <div style={{ display: "flex", gap: 8 }}>
            {relayStatus && <button type="button" className="outline-button" disabled={syncing || !desktop} onClick={() => void handleSyncRoom()}>{SYNC_BUTTON_LABELS[syncing ? "busy" : "idle"]}</button>}
            <button type="button" className="outline-button" onClick={onOpenRelaySettings}>{ROOM_SETTINGS_LABELS[relayStatus ? "bound" : "unbound"]}</button>
          </div>
        </div>
        {!desktop && <p className="field-help" style={{ margin: "0 0 10px" }}>当前为浏览器预览模式；共享看板读写与跨端派发请在桌面版中使用。</p>}
        {error && <p className="inline-error" role="alert">{error}</p>}
        <div className="result-tabs" role="tablist" aria-label="群聊共享协作页签" style={{ marginTop: 8 }}>
          {COLLAB_TAB_ORDER.map(key => <button key={key} type="button" role="tab" id={`collab-tab-${key}`} aria-selected={tab === key} aria-controls="group-collab-tabpanel" className={tab === key ? "active" : ""} onClick={() => setTab(key)}>{COLLAB_TAB_LABELS[key]}</button>)}
        </div>
        <div className="result-content" id="group-collab-tabpanel" role="tabpanel" aria-labelledby={`collab-tab-${tab}`}>
          {loading && <p className="panel-caption" role="status">正在加载共享协作看板…</p>}
          {!loading && tab === "ideas" && <IdeaBoardTab groupId={groupId} ideas={ideas} onReload={reloadAll} onError={setError} notify={notify} />}
          {!loading && tab !== "ideas" && <GroupCollabTabs tab={tab} groupId={groupId} relayStatus={relayStatus} members={members} collaborationModels={collaborationModels} docs={docs} envelopes={envelopes} patches={patches} syncing={syncing} onSyncRoom={handleSyncRoom} onOpenRelaySettings={onOpenRelaySettings} onReload={reloadAll} onError={setError} notify={notify} />}
        </div>
      </div>
    </Dialog>
  );
}
