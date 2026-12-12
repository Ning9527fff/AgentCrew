import { invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import { desktop, type Agent, type Probe } from "./api";
import { SYNC_EVENT, type SyncEvent } from "./events";

export const DEFAULT_RELAY_SERVER_URL = "http://127.0.0.1:8787";
const DESKTOP_RELAY_REQUIRED_ERROR = "请在桌面版中连接独立 Relay 服务。";

export type RelayCapability = "discuss" | "read_code" | "write_code" | "review";

export const RELAY_CAPABILITIES: RelayCapability[] = [
  "discuss",
  "read_code",
  "write_code",
  "review",
];

export const RELAY_CAPABILITY_LABELS: Record<string, string> = {
  discuss: "讨论",
  read_code: "读代码",
  write_code: "写代码",
  review: "审查",
};

export type RelayRoomMode = "collaboration" | "brainstorm";

export const RELAY_ROOM_MODE_LABELS: Record<string, string> = {
  collaboration: "项目演进",
  evolution: "项目演进",
  brainstorm: "头脑风暴",
};

export const RELAY_AVAILABILITY_MAP: Record<string, { label: string; ready: boolean }> = {
  online: { label: "在线", ready: true },
  ready: { label: "在线", ready: true },
  busy: { label: "忙碌", ready: true },
  offline: { label: "离线", ready: false },
};

export type IdeaStatus = "inbox" | "discussing" | "scheduled" | "archived";

export const IDEA_STATUS_ORDER: IdeaStatus[] = [
  "inbox",
  "discussing",
  "scheduled",
  "archived",
];

export const IDEA_STATUS_LABELS: Record<string, string> = {
  inbox: "待讨论",
  discussing: "讨论中",
  scheduled: "已立项",
  archived: "已归档",
};

export const IDEA_NEXT_STATUS_LABELS: Record<IdeaStatus, string> = {
  inbox: "推进至讨论中",
  discussing: "推进至已立项",
  scheduled: "归档 Idea",
  archived: "重新激活为待讨论",
};

export const IDEA_FILTER_LABELS: Record<IdeaStatus | "all", string> = {
  all: "全部",
  inbox: IDEA_STATUS_LABELS.inbox,
  discussing: IDEA_STATUS_LABELS.discussing,
  scheduled: IDEA_STATUS_LABELS.scheduled,
  archived: IDEA_STATUS_LABELS.archived,
};

export type SharedDocKind = "agent_record" | "wiki";

export const SHARED_DOC_KINDS: SharedDocKind[] = ["agent_record", "wiki"];

export const DOC_KIND_LABELS: Record<string, string> = {
  agent_record: "任务大纲（agentRecord）",
  wiki: "公共 Wiki",
};

export const DEFAULT_SHARED_DOC_META: Record<
  SharedDocKind,
  { slug: string; title: string }
> = {
  agent_record: { slug: "latest-outline", title: "任务大纲与分工切片" },
  wiki: { slug: "team-consensus", title: "群公共知识共识" },
};

export type CreatorSubagentKind = "context_extractor" | "wiki_maintainer";

export const CREATOR_SUBAGENT_LABELS: Record<
  CreatorSubagentKind,
  { idle: string; busy: string }
> = {
  context_extractor: {
    idle: "运行上下文提取 Subagent 生成大纲",
    busy: "正在提炼任务大纲…",
  },
  wiki_maintainer: {
    idle: "运行知识维护 Subagent 更新 Wiki",
    busy: "正在更新公共 Wiki…",
  },
};

export type RemoteDispatchMode = "discuss" | "read_only" | "write" | "review";

export const DISPATCH_MODE_LABELS: Record<string, string> = {
  discuss: "讨论分析（discuss）",
  read_only: "只读探查（read_only）",
  write: "代码编写（write）",
  review: "审查复核（review）",
};

export const ENVELOPE_STATUS_LABELS: Record<string, string> = {
  pending: "待认领",
  queued: "排队中",
  claimed: "已认领",
  running: "执行中",
  completed: "已完成",
  failed: "执行失败",
};

export type PatchStreamStatus =
  | "pending_review"
  | "clean"
  | "conflict"
  | "merged"
  | "rejected";

export const PATCH_STATUS_LABELS: Record<string, string> = {
  pending_review: "待预检",
  clean: "预检无冲突",
  conflict: "存在冲突",
  merged: "已汇入主干",
  rejected: "已驳回",
};

export type EvolutionKindFilter =
  | "all"
  | "delegation"
  | "dev_contract"
  | "governance"
  | "remote_dispatch";

export const EVOLUTION_KIND_LABELS: Record<string, string> = {
  delegation: "本地委派",
  dev_contract: "开发契约",
  context_extractor: "大纲提取 Subagent",
  wiki_maintainer: "Wiki 维护 Subagent",
  creator_subagent: "创建者治理 Subagent",
  governance: "创建者治理 Subagent",
  remote_dispatch: "跨端支流派发",
};

export const EVOLUTION_FILTER_ORDER: EvolutionKindFilter[] = [
  "all",
  "delegation",
  "dev_contract",
  "governance",
  "remote_dispatch",
];

export const EVOLUTION_FILTER_LABELS: Record<EvolutionKindFilter, string> = {
  all: "全部节点",
  delegation: "本地委派",
  dev_contract: "开发契约",
  governance: "创建者治理",
  remote_dispatch: "跨端支流",
};

export const EVOLUTION_STATUS_LABELS: Record<string, string> = {
  pending: "待认领",
  queued: "排队中",
  queued_coder: "待编码",
  queued_reviewer: "待审查",
  claimed: "已认领",
  launching: "启动中",
  running: "执行中",
  running_coder: "编码中",
  running_reviewer: "审查中",
  approved: "审查通过",
  rework_requested: "待返工",
  changes_requested: "待返工",
  draft: "草稿",
  objection: "技术异议",
  blocked: "已阻塞",
  escalated_to_architect: "已升级架构师",
  completed: "已完成",
  failed: "执行失败",
  interrupted: "已中断",
  cancelled: "已取消",
};

export const EVOLUTION_MODE_LABELS: Record<string, string> = {
  read: "只读探查",
  read_only: "只读探查",
  write: "代码编写",
  review: "审查复核",
  discuss: "讨论分析",
};

export interface RelayAccountView {
  server_url: string;
  user_id: string;
  handle: string;
  display_name: string;
  active: boolean;
}

export interface ExposedAgentSpec {
  agent_id: string;
  display_name: string;
  provider_kind: string;
  model_hint: string | null;
  capabilities: string[];
  availability: string;
}

export interface RoomPeerAgent {
  address: string;
  handle: string;
  user_display_name: string;
  agent_id: string;
  agent_display_name: string;
  provider_kind: string;
  model_hint: string | null;
  capabilities: string[];
  availability: string;
  updated_at: string;
}

export interface SharedGroupStatus {
  group_id: string;
  server_url: string;
  room_id: string;
  room_name: string;
  room_mode: string;
  invite_code: string;
  creator_handle: string;
  is_creator: boolean;
  exposed_agents: ExposedAgentSpec[];
  peers: RoomPeerAgent[];
  last_event_seq: number;
}

export interface RelaySyncSummary {
  group_id: string;
  room_id: string;
  published_messages: number;
  pulled_events: number;
  last_event_seq: number;
}

export interface CodePatchPayload {
  base_head: string;
  files: string[];
  patch_text: string;
}

export interface RelayEnvelope {
  id: string;
  room_id: string;
  from_handle: string;
  from_agent: string | null;
  to_handle: string;
  to_agent: string;
  kind: string;
  mode: string;
  title: string;
  context_slice: unknown;
  reply_to_envelope_id: string | null;
  result_summary: string | null;
  patch: CodePatchPayload | null;
  status: string;
  created_at: string;
  updated_at: string;
}

export interface GroupIdea {
  id: string;
  group_id: string;
  title: string;
  summary: string;
  status: string;
  author_label: string;
  linked_outline_slug: string | null;
  updated_at: string;
}

export interface GroupSharedDoc {
  group_id: string;
  doc_kind: string;
  slug: string;
  title: string;
  content: string;
  version: number;
  updated_by: string;
  updated_at: string;
}

export interface RelayPatchStream {
  id: string;
  group_id: string;
  envelope_id: string | null;
  from_handle: string;
  from_agent: string;
  task_title: string;
  base_head: string;
  files: string[];
  patch_text: string;
  status: string;
  conflict_detail: string | null;
  created_at: string;
  updated_at: string;
}

export interface SubagentEvolutionNode {
  id: string;
  kind: string;
  parent_id: string | null;
  title: string;
  owner_label: string;
  agent_label: string;
  mode: string;
  status: string;
  patch_status: string | null;
  started_at: string;
  finished_at: string | null;
  summary: string | null;
  context_preview: string;
}

export interface SubagentEvolutionSnapshot {
  conversation_id: string;
  active_count: number;
  total_count: number;
  nodes: SubagentEvolutionNode[];
}

export type AgentCapSelection = Record<string, string[]>;

const TOOL_CAPABLE_PROVIDERS = new Set([
  "codex",
  "deepseek",
  "gemini",
  "claude",
  "antigravity",
  "trae",
]);

export function defaultCapsForAgent(agent: Pick<Agent, "provider_kind">): string[] {
  if (TOOL_CAPABLE_PROVIDERS.has(agent.provider_kind)) {
    return [...RELAY_CAPABILITIES];
  }
  if (agent.provider_kind === "api") {
    return ["discuss", "review"];
  }
  return [...RELAY_CAPABILITIES];
}

export function specsToSelection(specs: ExposedAgentSpec[]): AgentCapSelection {
  const map: AgentCapSelection = {};
  for (const spec of specs) {
    if (spec.capabilities.length > 0) {
      map[spec.agent_id] = [...spec.capabilities];
    }
  }
  return map;
}

export function buildExposedSpecs(
  selection: AgentCapSelection,
  eligibleAgents: Agent[],
  probes: Record<string, Probe>,
): ExposedAgentSpec[] {
  const specs: ExposedAgentSpec[] = [];
  for (const agent of eligibleAgents) {
    const caps = selection[agent.id];
    if (!caps || caps.length === 0) continue;
    const probe = probes[agent.id];
    const defaultModel =
      probe?.models.find(m => m.isDefault)?.model ??
      probe?.models[0]?.model ??
      null;
    specs.push({
      agent_id: agent.id,
      display_name: agent.name,
      provider_kind: agent.provider_kind,
      model_hint: defaultModel,
      capabilities: RELAY_CAPABILITIES.filter(cap => caps.includes(cap)),
      availability: "online",
    });
  }
  return specs;
}

export function normalizeIdeaStatus(status: string): IdeaStatus {
  if (
    status === "inbox" ||
    status === "discussing" ||
    status === "scheduled" ||
    status === "archived"
  ) {
    return status;
  }
  return "inbox";
}

export function nextIdeaStatus(status: string): IdeaStatus {
  const current = normalizeIdeaStatus(status);
  if (current === "inbox") return "discussing";
  if (current === "discussing") return "scheduled";
  if (current === "scheduled") return "archived";
  return "inbox";
}

export function filterGroupIdeas(
  ideas: GroupIdea[],
  filter: IdeaStatus | "all",
): GroupIdea[] {
  if (filter === "all") return ideas;
  return ideas.filter(item => normalizeIdeaStatus(item.status) === filter);
}

export function countIdeasByStatus(
  ideas: GroupIdea[],
): Record<IdeaStatus | "all", number> {
  const counts: Record<IdeaStatus | "all", number> = {
    all: ideas.length,
    inbox: 0,
    discussing: 0,
    scheduled: 0,
    archived: 0,
  };
  for (const idea of ideas) {
    counts[normalizeIdeaStatus(idea.status)] += 1;
  }
  return counts;
}

export function canEditGroupGovernanceDocs(
  relayStatus: SharedGroupStatus | null | undefined,
): boolean {
  if (!relayStatus) return true;
  return relayStatus.is_creator;
}

export function filterSharedDocsByKind(
  docs: GroupSharedDoc[],
  kind: SharedDocKind | "all",
): GroupSharedDoc[] {
  if (kind === "all") return docs;
  return docs.filter(doc => doc.doc_kind === kind);
}

export function allowedDispatchModesForCapabilities(
  capabilities: string[],
): RemoteDispatchMode[] {
  const modes: RemoteDispatchMode[] = [];
  if (capabilities.includes("read_code")) {
    modes.push("read_only");
  }
  if (capabilities.includes("write_code")) {
    modes.push("write");
  }
  if (capabilities.includes("review")) {
    modes.push("review");
  }
  if (capabilities.includes("discuss") || modes.length === 0) {
    modes.push("discuss");
  }
  return modes;
}

export function formatEnvelopeRoute(envelope: RelayEnvelope): string {
  const sender = envelope.from_agent
    ? `@${envelope.from_handle}/${envelope.from_agent}`
    : `@${envelope.from_handle}`;
  return `${sender} → @${envelope.to_handle}/${envelope.to_agent}`;
}

export function extractEnvelopeInstruction(contextSlice: unknown): string {
  if (typeof contextSlice !== "object" || contextSlice === null) {
    return "";
  }
  const record = contextSlice as Record<string, unknown>;
  return typeof record.instruction === "string" ? record.instruction.trim() : "";
}

export function formatCollabTime(value: string | null | undefined): string {
  if (!value) return "";
  const parsed = new Date(value);
  if (Number.isNaN(parsed.getTime())) return value;
  return parsed.toLocaleString("zh-CN", {
    month: "2-digit",
    day: "2-digit",
    hour: "2-digit",
    minute: "2-digit",
  });
}

export function formatPeerOptionLabel(peer: RoomPeerAgent): string {
  const avail = RELAY_AVAILABILITY_MAP[peer.availability]?.label ?? peer.availability;
  const caps = peer.capabilities
    .map(cap => RELAY_CAPABILITY_LABELS[cap] ?? cap)
    .join("/");
  const capSuffix = caps ? ` · ${caps}` : "";
  return `${peer.address} · ${peer.agent_display_name}（${avail}${capSuffix}）`;
}

export function resolvePreferredSubagent(
  members: string[],
  collaborationModels: Record<string, string>,
): { agentId: string | null; model: string | null } {
  const agentId = members[0] ?? null;
  if (!agentId) return { agentId: null, model: null };
  return {
    agentId,
    model: collaborationModels[agentId]?.trim() || null,
  };
}

export function formatPatchOrigin(
  patch: Pick<RelayPatchStream, "from_handle" | "from_agent">,
): string {
  const agent = patch.from_agent.trim();
  if (!agent) return `@${patch.from_handle}`;
  return `@${patch.from_handle}/${agent}`;
}

export function parseEvolutionTimeMs(
  value: string | null | undefined,
): number | null {
  const raw = value?.trim();
  if (!raw) return null;
  const normalized = /^\d{4}-\d{2}-\d{2} \d{2}:\d{2}:\d{2}(\.\d+)?$/.test(raw)
    ? `${raw.replace(" ", "T")}Z`
    : raw;
  const parsed = Date.parse(normalized);
  return Number.isNaN(parsed) ? null : parsed;
}

export function formatEvolutionDuration(
  startedAt: string,
  finishedAt: string | null | undefined,
  nowMs = Date.now(),
): string {
  const startMs = parseEvolutionTimeMs(startedAt);
  if (startMs === null) return "—";
  const endMs = parseEvolutionTimeMs(finishedAt) ?? nowMs;
  const diffMs = Math.max(0, endMs - startMs);
  if (diffMs < 1000) return "< 1s";

  const totalSeconds = Math.floor(diffMs / 1000);
  if (totalSeconds < 60) return `${totalSeconds}s`;

  const minutes = Math.floor(totalSeconds / 60);
  const seconds = totalSeconds % 60;
  if (minutes < 60) {
    return seconds > 0 ? `${minutes}m ${seconds}s` : `${minutes}m`;
  }

  const hours = Math.floor(minutes / 60);
  const remMinutes = minutes % 60;
  return remMinutes > 0 ? `${hours}h ${remMinutes}m` : `${hours}h`;
}

export function normalizeEvolutionFilterGroup(
  kind: string,
): Exclude<EvolutionKindFilter, "all"> {
  if (kind === "delegation") return "delegation";
  if (kind === "dev_contract") return "dev_contract";
  if (kind === "remote_dispatch") return "remote_dispatch";
  return "governance";
}

export function filterEvolutionNodes(
  nodes: SubagentEvolutionNode[],
  filter: EvolutionKindFilter,
): SubagentEvolutionNode[] {
  if (filter === "all") return nodes;
  return nodes.filter(node => normalizeEvolutionFilterGroup(node.kind) === filter);
}

export function countEvolutionNodesByFilter(
  nodes: SubagentEvolutionNode[],
): Record<EvolutionKindFilter, number> {
  const counts: Record<EvolutionKindFilter, number> = {
    all: nodes.length,
    delegation: 0,
    dev_contract: 0,
    governance: 0,
    remote_dispatch: 0,
  };
  for (const node of nodes) {
    counts[normalizeEvolutionFilterGroup(node.kind)] += 1;
  }
  return counts;
}

const relayStatusListeners = new Set<(groupId?: string) => void>();
let pendingRelayTabRequest = false;
const relayTabListeners = new Set<() => void>();

function notifyRelayStatusChanged(groupId?: string) {
  relayStatusListeners.forEach(listener => listener(groupId));
}

function assertDesktopRelay() {
  if (!desktop) {
    throw new Error(DESKTOP_RELAY_REQUIRED_ERROR);
  }
}

export function requestOpenRelaySettingsTab(): void {
  pendingRelayTabRequest = true;
  relayTabListeners.forEach(listener => listener());
}

export function consumeOpenRelaySettingsTab(): boolean {
  if (!pendingRelayTabRequest) return false;
  pendingRelayTabRequest = false;
  return true;
}

export function subscribeOpenRelaySettingsTab(onRequest: () => void): () => void {
  relayTabListeners.add(onRequest);
  return () => {
    relayTabListeners.delete(onRequest);
  };
}

export function subscribeRelayStatus(onChange: (groupId?: string) => void): () => void {
  relayStatusListeners.add(onChange);
  if (!desktop) {
    return () => {
      relayStatusListeners.delete(onChange);
    };
  }

  let disposed = false;
  let unlistenSync: UnlistenFn | null = null;
  void listen<SyncEvent>(SYNC_EVENT, event => {
    if (disposed || !event.payload) return;
    if (event.payload.scopes?.includes("groups")) {
      onChange(event.payload.group_id);
    }
  }).then(fn => {
    if (disposed) fn();
    else unlistenSync = fn;
  });

  return () => {
    disposed = true;
    relayStatusListeners.delete(onChange);
    unlistenSync?.();
  };
}

export async function listRelayAccounts(): Promise<RelayAccountView[]> {
  if (!desktop) return [];
  return invoke<RelayAccountView[]>("relay_account_list");
}

export async function registerRelayAccount(params: {
  serverUrl: string;
  handle: string;
  displayName: string;
  password: string;
}): Promise<RelayAccountView> {
  assertDesktopRelay();
  const account = await invoke<RelayAccountView>("relay_register", {
    serverUrl: params.serverUrl,
    handle: params.handle,
    displayName: params.displayName,
    password: params.password,
  });
  notifyRelayStatusChanged();
  return account;
}

export async function loginRelayAccount(params: {
  serverUrl: string;
  handle: string;
  password: string;
}): Promise<RelayAccountView> {
  assertDesktopRelay();
  const account = await invoke<RelayAccountView>("relay_login", {
    serverUrl: params.serverUrl,
    handle: params.handle,
    password: params.password,
  });
  notifyRelayStatusChanged();
  return account;
}

export async function logoutRelayAccount(serverUrl: string): Promise<void> {
  assertDesktopRelay();
  await invoke<void>("relay_logout", { serverUrl });
  notifyRelayStatusChanged();
}

export async function createRelayRoom(params: {
  serverUrl: string;
  name: string;
  mode: string;
  localGroupId?: string | null;
  exposedAgents: ExposedAgentSpec[];
}): Promise<SharedGroupStatus> {
  assertDesktopRelay();
  const status = await invoke<SharedGroupStatus>("relay_room_create", {
    serverUrl: params.serverUrl,
    name: params.name,
    mode: params.mode,
    localGroupId: params.localGroupId ?? null,
    exposedAgents: params.exposedAgents,
  });
  notifyRelayStatusChanged(status.group_id);
  return status;
}

export async function joinRelayRoom(params: {
  serverUrl: string;
  inviteCode: string;
  localGroupId?: string | null;
  exposedAgents: ExposedAgentSpec[];
}): Promise<SharedGroupStatus> {
  assertDesktopRelay();
  const status = await invoke<SharedGroupStatus>("relay_room_join", {
    serverUrl: params.serverUrl,
    inviteCode: params.inviteCode,
    localGroupId: params.localGroupId ?? null,
    exposedAgents: params.exposedAgents,
  });
  notifyRelayStatusChanged(status.group_id);
  return status;
}

export async function updateRelayRoomAgents(
  groupId: string,
  exposedAgents: ExposedAgentSpec[],
): Promise<SharedGroupStatus> {
  assertDesktopRelay();
  const status = await invoke<SharedGroupStatus>("relay_room_update_agents", {
    groupId,
    exposedAgents,
  });
  notifyRelayStatusChanged(status.group_id);
  return status;
}

export async function getRelayGroupStatus(groupId: string): Promise<SharedGroupStatus | null> {
  if (!desktop || !groupId.trim()) return null;
  return invoke<SharedGroupStatus | null>("relay_group_status", { groupId });
}

export async function syncRelayGroup(groupId: string): Promise<RelaySyncSummary> {
  if (!desktop || !groupId.trim()) {
    return {
      group_id: groupId,
      room_id: "",
      published_messages: 0,
      pulled_events: 0,
      last_event_seq: 0,
    };
  }
  const summary = await invoke<RelaySyncSummary>("relay_sync_group", { groupId });
  notifyRelayStatusChanged(groupId);
  return summary;
}

export async function dispatchRemoteEnvelope(params: {
  groupId: string;
  toHandle: string;
  toAgent: string;
  kind?: string;
  mode: string;
  title: string;
  instruction: string;
}): Promise<RelayEnvelope> {
  assertDesktopRelay();
  return invoke<RelayEnvelope>("relay_dispatch_remote", {
    groupId: params.groupId,
    toHandle: params.toHandle,
    toAgent: params.toAgent,
    kind: params.kind ?? "task",
    mode: params.mode,
    title: params.title,
    instruction: params.instruction,
  });
}

export async function listRelayEnvelopes(groupId: string): Promise<RelayEnvelope[]> {
  if (!desktop || !groupId.trim()) return [];
  return invoke<RelayEnvelope[]>("relay_envelope_list", { groupId });
}

export async function listGroupIdeas(groupId: string): Promise<GroupIdea[]> {
  if (!desktop || !groupId.trim()) return [];
  return invoke<GroupIdea[]>("relay_idea_list", { groupId });
}

export async function upsertGroupIdea(params: {
  groupId: string;
  id?: string | null;
  title: string;
  summary: string;
  status: IdeaStatus;
  linkedOutlineSlug?: string | null;
}): Promise<GroupIdea> {
  assertDesktopRelay();
  return invoke<GroupIdea>("relay_idea_upsert", {
    groupId: params.groupId,
    id: params.id ?? null,
    title: params.title,
    summary: params.summary,
    status: params.status,
    linkedOutlineSlug: params.linkedOutlineSlug ?? null,
  });
}

export async function deleteGroupIdea(groupId: string, id: string): Promise<void> {
  assertDesktopRelay();
  await invoke<void>("relay_idea_delete", { groupId, id });
}

export async function listGroupSharedDocs(
  groupId: string,
  docKind?: SharedDocKind | null,
): Promise<GroupSharedDoc[]> {
  if (!desktop || !groupId.trim()) return [];
  return invoke<GroupSharedDoc[]>("relay_shared_doc_list", {
    groupId,
    docKind: docKind ?? null,
  });
}

export async function upsertGroupSharedDoc(params: {
  groupId: string;
  docKind: SharedDocKind;
  slug: string;
  title: string;
  content: string;
}): Promise<GroupSharedDoc> {
  assertDesktopRelay();
  return invoke<GroupSharedDoc>("relay_shared_doc_upsert", {
    groupId: params.groupId,
    docKind: params.docKind,
    slug: params.slug,
    title: params.title,
    content: params.content,
  });
}

export async function runCreatorSubagent(params: {
  groupId: string;
  subagentKind: CreatorSubagentKind;
  agentId?: string | null;
  model?: string | null;
}): Promise<GroupSharedDoc> {
  assertDesktopRelay();
  return invoke<GroupSharedDoc>("relay_run_creator_subagent", {
    groupId: params.groupId,
    subagentKind: params.subagentKind,
    agentId: params.agentId ?? null,
    model: params.model ?? null,
  });
}

export async function listRelayPatches(
  groupId: string,
): Promise<RelayPatchStream[]> {
  if (!desktop || !groupId.trim()) return [];
  return invoke<RelayPatchStream[]>("relay_patch_list", { groupId });
}

export async function checkRelayPatch(
  patchId: string,
): Promise<RelayPatchStream> {
  assertDesktopRelay();
  const patch = await invoke<RelayPatchStream>("relay_patch_check", { patchId });
  notifyRelayStatusChanged(patch.group_id);
  return patch;
}

export async function applyRelayPatch(
  patchId: string,
): Promise<RelayPatchStream> {
  assertDesktopRelay();
  const patch = await invoke<RelayPatchStream>("relay_patch_apply", { patchId });
  notifyRelayStatusChanged(patch.group_id);
  return patch;
}

export async function rejectRelayPatch(
  patchId: string,
  reason?: string | null,
): Promise<RelayPatchStream> {
  assertDesktopRelay();
  const normalizedReason = reason?.trim() ? reason.trim() : null;
  const patch = await invoke<RelayPatchStream>("relay_patch_reject", {
    patchId,
    reason: normalizedReason,
  });
  notifyRelayStatusChanged(patch.group_id);
  return patch;
}

export async function getSubagentEvolutionSnapshot(
  conversationId: string,
): Promise<SubagentEvolutionSnapshot> {
  const trimmed = conversationId.trim();
  if (!desktop || !trimmed) {
    return {
      conversation_id: trimmed,
      active_count: 0,
      total_count: 0,
      nodes: [],
    };
  }
  return invoke<SubagentEvolutionSnapshot>("subagent_evolution_snapshot", {
    conversationId: trimmed,
  });
}
