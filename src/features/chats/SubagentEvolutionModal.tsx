import { useEffect, useMemo, useState } from "react";
import Dialog from "../../components/Dialog";
import MessageBody from "./MessageBody";
import { desktop } from "./api";
import {
  countEvolutionNodesByFilter,
  EVOLUTION_FILTER_LABELS,
  EVOLUTION_FILTER_ORDER,
  EVOLUTION_KIND_LABELS,
  EVOLUTION_MODE_LABELS,
  EVOLUTION_STATUS_LABELS,
  filterEvolutionNodes,
  formatCollabTime,
  formatEvolutionDuration,
  getSubagentEvolutionSnapshot,
  PATCH_STATUS_LABELS,
  subscribeRelayStatus,
  type EvolutionKindFilter,
  type SubagentEvolutionSnapshot,
} from "./relayApi";

const REFRESH_LABELS: Record<"idle" | "busy", string> = {
  idle: "刷新演进快照",
  busy: "刷新中…",
};

const DETAIL_TOGGLE_LABELS: Record<"open" | "closed", string> = {
  open: "收起上下文切片",
  closed: "展开上下文切片",
};

const SCOPE_HELP_LABELS: Record<"group" | "single", string> = {
  group: "聚合本地委派、开发契约、创建者治理 Subagent 与跨端 @handle/agent 支流节点的演进拓扑。",
  single: "聚合当前会话的本地 Subagent 委派与开发契约演进节点。",
};

interface SubagentEvolutionModalProps {
  conversationId: string;
  conversationTitle: string;
  isGroup: boolean;
  onClose: () => void;
}

export default function SubagentEvolutionModal({
  conversationId,
  conversationTitle,
  isGroup,
  onClose,
}: SubagentEvolutionModalProps) {
  const [snapshot, setSnapshot] = useState<SubagentEvolutionSnapshot | null>(null);
  const [filter, setFilter] = useState<EvolutionKindFilter>("all");
  const [expandedMap, setExpandedMap] = useState<Record<string, boolean>>({});
  const [loading, setLoading] = useState(true);
  const [refreshing, setRefreshing] = useState(false);
  const [error, setError] = useState("");

  useEffect(() => {
    let active = true;
    setLoading(true);
    setError("");
    const loadSnapshot = () => {
      void getSubagentEvolutionSnapshot(conversationId)
        .then(next => {
          if (active) setSnapshot(next);
        })
        .catch(cause => {
          if (active) setError(String(cause));
        })
        .finally(() => {
          if (active) setLoading(false);
        });
    };
    loadSnapshot();
    const unsubscribe = subscribeRelayStatus(() => {
      loadSnapshot();
    });
    return () => {
      active = false;
      unsubscribe();
    };
  }, [conversationId]);

  const nodes = snapshot?.nodes ?? [];
  const counts = useMemo(() => countEvolutionNodesByFilter(nodes), [nodes]);
  const visibleNodes = useMemo(() => filterEvolutionNodes(nodes, filter), [nodes, filter]);

  async function handleRefresh() {
    setRefreshing(true);
    setError("");
    try {
      const next = await getSubagentEvolutionSnapshot(conversationId);
      setSnapshot(next);
    } catch (cause) {
      setError(String(cause));
    } finally {
      setRefreshing(false);
    }
  }

  function toggleNode(id: string) {
    setExpandedMap(prev => ({ ...prev, [id]: !prev[id] }));
  }

  return (
    <Dialog title={`Subagent 演进视图 · ${conversationTitle}`} onClose={onClose} wide>
      <div className="task-results">
        <div className="result-overview" style={{ display: "flex", justifyContent: "space-between", alignItems: "center", gap: 12, flexWrap: "wrap" }}>
          <div>
            <div className="result-eyebrow">
              {`总演进节点 ${snapshot?.total_count ?? 0} 个 · 运行中 ${snapshot?.active_count ?? 0} 个`}
            </div>
            <div className="result-meta" style={{ marginTop: 4 }}>
              {SCOPE_HELP_LABELS[isGroup ? "group" : "single"]}
            </div>
          </div>
          <button type="button" className="outline-button" disabled={refreshing || !desktop} onClick={() => void handleRefresh()}>
            {REFRESH_LABELS[refreshing ? "busy" : "idle"]}
          </button>
        </div>

        {!desktop && <p className="field-help" style={{ margin: "10px 0 0" }}>当前为浏览器预览模式；Subagent 演进快照请在桌面版中查看。</p>}
        {error && <p className="inline-error" role="alert">{error}</p>}

        <div role="group" aria-label="按类型筛选 Subagent 节点" style={{ display: "flex", gap: 6, flexWrap: "wrap", margin: "14px 0" }}>
          {EVOLUTION_FILTER_ORDER.map(key => (
            <button key={key} type="button" className={filter === key ? "primary" : "outline-button"} onClick={() => setFilter(key)}>
              {`${EVOLUTION_FILTER_LABELS[key]} (${counts[key]})`}
            </button>
          ))}
        </div>

        {loading && <p className="panel-caption" role="status">正在加载 Subagent 演进快照…</p>}
        {!loading && visibleNodes.length === 0 && <p className="panel-caption">当前会话暂无匹配的 Subagent 演进节点。</p>}

        <div style={{ display: "flex", flexDirection: "column", gap: 10 }}>
          {!loading && visibleNodes.map((node, index) => {
            const isExpanded = Boolean(expandedMap[node.id]);
            const duration = formatEvolutionDuration(node.started_at, node.finished_at);
            return (
              <div key={node.id} style={{ padding: 14, borderRadius: 10, border: "1px solid var(--line)", background: "var(--surface)", display: "flex", flexDirection: "column", gap: 8 }}>
                <div style={{ display: "flex", justifyContent: "space-between", alignItems: "center", gap: 8, flexWrap: "wrap" }}>
                  <div style={{ display: "flex", alignItems: "center", gap: 8, flexWrap: "wrap" }}>
                    <span className="result-step-number" style={{ width: 26, height: 26, fontSize: 12 }}>{index + 1}</span>
                    <strong>{node.title}</strong>
                    <span className="provider-cap-pill">{EVOLUTION_KIND_LABELS[node.kind] ?? node.kind}</span>
                    <span className="provider-cap-pill">{EVOLUTION_STATUS_LABELS[node.status] ?? node.status}</span>
                    {node.patch_status && <span className="provider-cap-pill">{`补丁：${PATCH_STATUS_LABELS[node.patch_status] ?? node.patch_status}`}</span>}
                  </div>
                  <button type="button" className="outline-button" aria-expanded={isExpanded} aria-label={`${DETAIL_TOGGLE_LABELS[isExpanded ? "open" : "closed"]}：${node.title}`} onClick={() => toggleNode(node.id)}>
                    {DETAIL_TOGGLE_LABELS[isExpanded ? "open" : "closed"]}
                  </button>
                </div>

                <div className="result-meta">
                  {`执行归属：${node.owner_label} · 执行者：${node.agent_label} · 模式：${EVOLUTION_MODE_LABELS[node.mode] ?? node.mode} · 耗时：${duration} · 启动于 ${formatCollabTime(node.started_at)}`}
                  {node.parent_id ? ` · 上游节点：${node.parent_id}` : ""}
                </div>

                {isExpanded && (
                  <div style={{ display: "flex", flexDirection: "column", gap: 8, paddingTop: 6, borderTop: "1px solid var(--line)" }}>
                    <div>
                      <small style={{ color: "var(--muted)", display: "block", marginBottom: 4 }}>输入上下文切片预览</small>
                      <pre style={{ margin: 0, padding: 10, borderRadius: 8, border: "1px solid var(--line)", background: "var(--rail)", fontSize: 12, lineHeight: 1.55, whiteSpace: "pre-wrap", overflowWrap: "anywhere" }}>
                        {node.context_preview || "（无上下文切片摘录）"}
                      </pre>
                    </div>
                    {node.summary && (
                      <div>
                        <small style={{ color: "var(--muted)", display: "block", marginBottom: 4 }}>结果与状态摘要</small>
                        <MessageBody text={node.summary} />
                      </div>
                    )}
                  </div>
                )}
              </div>
            );
          })}
        </div>
      </div>
    </Dialog>
  );
}
