import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import { desktop, running, type Message, type Snapshot } from "./api";

export const STREAM_EVENT = "agentcrew:stream";
export const SYNC_EVENT = "agentcrew:sync";
export const NOTIFICATION_EVENT = "agentcrew:notification";

export interface NotificationEvent {
  id: string;
  kind: "completed" | "failed" | "approval" | "user_input" | "review" | "blocked" | "schedule_failed" | string;
  title: string;
  body: string;
  conversation_id?: string;
  agent?: string;
}

export interface StreamDelta {
  conversation_id: string;
  item_id: string;
  role: string;
  agent?: string;
  mode: "append" | "replace";
  text: string;
  end_chars?: number;
}

export interface StreamBatchEvent {
  seq: number;
  deltas: StreamDelta[];
}

export type SyncScope =
  | "snapshot"
  | "groups"
  | "group_sessions"
  | "private_sessions"
  | "agents"
  | "dispatch"
  | "schedules";

export interface SyncEvent {
  seq: number;
  scopes: SyncScope[];
  conversation_id?: string;
  group_id?: string;
  agent_id?: string;
}

export interface CoalescedSync {
  scopes: Set<SyncScope>;
  conversationIds: Set<string>;
  groupIds: Set<string>;
  agentIds: Set<string>;
  resyncAll: boolean;
}

function codePointLength(text: string): number {
  return Array.from(text).length;
}

export function applyStreamDeltas(snapshot: Snapshot, deltas: StreamDelta[], seq?: number): Snapshot {
  const activeConversationId = snapshot.conversation_id;
  if (!activeConversationId || !deltas.length) return snapshot;

  let messages: Message[] | null = null;
  let liveSeq: Record<string, number> | null = null;
  let needsResync = Boolean(snapshot.needs_resync);
  let needsResyncChanged = false;
  let indexById: Map<string, number> | null = null;

  const ensureIndex = () => {
    if (!indexById) {
      indexById = new Map<string, number>();
      const source = messages ?? snapshot.messages;
      for (let i = 0; i < source.length; i += 1) {
        indexById.set(source[i].id, i);
      }
    }
    return indexById;
  };

  const ensureMessages = () => {
    if (!messages) {
      messages = snapshot.messages.slice();
      ensureIndex();
    }
    return messages;
  };

  const recordLiveSeq = (itemId: string) => {
    if (typeof seq !== "number" || seq <= 0) return;
    const existing = liveSeq ? liveSeq[itemId] : snapshot.live_seq?.[itemId];
    if (existing !== undefined && existing >= seq) return;
    if (!liveSeq) {
      liveSeq = { ...(snapshot.live_seq ?? {}) };
    }
    liveSeq[itemId] = seq;
  };

  for (const delta of deltas) {
    if (delta.conversation_id !== activeConversationId) continue;
    if (delta.mode === "append" && !delta.text) continue;

    const indexMap = ensureIndex();
    const existingIndex = indexMap.get(delta.item_id);
    const currentList = messages ?? snapshot.messages;
    const current = existingIndex !== undefined ? currentList[existingIndex] : undefined;

    if (delta.mode === "append" && typeof delta.end_chars === "number") {
      const cur = current ? codePointLength(current.text) : 0;
      const deltaChars = Array.from(delta.text);
      const deltaLen = deltaChars.length;
      const start = delta.end_chars - deltaLen;

      if (cur < start) {
        if (!needsResync) {
          needsResync = true;
          needsResyncChanged = true;
        }
        continue;
      }
      if (cur >= delta.end_chars) {
        continue;
      }

      const appendText = cur === start ? delta.text : deltaChars.slice(cur - start).join("");
      const nextMessages = ensureMessages();
      if (existingIndex !== undefined && current) {
        nextMessages[existingIndex] = {
          ...current,
          role: delta.role,
          agent: delta.agent ?? current.agent,
          text: current.text + appendText,
        };
      } else {
        const created: Message = {
          id: delta.item_id,
          role: delta.role,
          text: appendText,
          agent: delta.agent,
          created_at: new Date().toISOString(),
        };
        indexMap.set(created.id, nextMessages.length);
        nextMessages.push(created);
      }
      recordLiveSeq(delta.item_id);
      continue;
    }

    if (existingIndex !== undefined && current) {
      const nextText = delta.mode === "append" ? current.text + delta.text : delta.text;
      if (
        nextText !== current.text ||
        current.role !== delta.role ||
        (delta.agent !== undefined && current.agent !== delta.agent)
      ) {
        const nextMessages = ensureMessages();
        nextMessages[existingIndex] = {
          ...current,
          role: delta.role,
          agent: delta.agent ?? current.agent,
          text: nextText,
        };
      }
      recordLiveSeq(delta.item_id);
    } else {
      const nextMessages = ensureMessages();
      const created: Message = {
        id: delta.item_id,
        role: delta.role,
        text: delta.text,
        agent: delta.agent,
        created_at: new Date().toISOString(),
      };
      indexMap.set(created.id, nextMessages.length);
      nextMessages.push(created);
      recordLiveSeq(delta.item_id);
    }
  }

  if (!messages && !liveSeq && !needsResyncChanged) {
    return snapshot;
  }
  return {
    ...snapshot,
    ...(messages ? { messages } : {}),
    ...(liveSeq ? { live_seq: liveSeq } : {}),
    ...(needsResyncChanged ? { needs_resync: needsResync } : {}),
  };
}

const STREAMABLE_ROLES = new Set(["assistant", "thinking", "tool"]);

/**
 * Prevents an asynchronous `getSnapshot` response from regressing live streaming
 * text that arrived via `agentcrew:stream` while the IPC query was in flight.
 */
export function mergeSnapshotWithLiveStream(prev: Snapshot, incoming: Snapshot): Snapshot {
  if (
    !prev.conversation_id ||
    prev.conversation_id !== incoming.conversation_id ||
    !prev.messages.length
  ) {
    return incoming;
  }

  if (typeof incoming.event_seq === "number") {
    const eventSeq = incoming.event_seq;
    const prevLiveSeq = prev.live_seq ?? {};
    const prevById = new Map<string, Message>();
    for (const m of prev.messages) {
      prevById.set(m.id, m);
    }

    let changed = false;
    const incomingIds = new Set<string>();
    const merged = incoming.messages.map(msg => {
      incomingIds.add(msg.id);
      const live = prevById.get(msg.id);
      if (
        live &&
        (prevLiveSeq[msg.id] ?? 0) > eventSeq &&
        live.role === msg.role
      ) {
        if (live.text !== msg.text) {
          changed = true;
          return { ...msg, text: live.text };
        }
      }
      return msg;
    });

    for (const prevMsg of prev.messages) {
      if (!incomingIds.has(prevMsg.id) && (prevLiveSeq[prevMsg.id] ?? 0) > eventSeq) {
        merged.push(prevMsg);
        changed = true;
      }
    }

    const nextLiveSeq: Record<string, number> = {};
    let hasLiveSeq = false;
    for (const [id, seq] of Object.entries(prevLiveSeq)) {
      if (seq > eventSeq) {
        nextLiveSeq[id] = seq;
        hasLiveSeq = true;
      }
    }

    if (!changed && !hasLiveSeq) {
      return incoming;
    }
    return {
      ...incoming,
      ...(changed ? { messages: merged } : {}),
      ...(hasLiveSeq ? { live_seq: nextLiveSeq } : {}),
    };
  }

  const anyActive =
    running(incoming.session?.status) ||
    Object.values(incoming.sessions ?? {}).some(s => running(s?.status)) ||
    incoming.task?.status === "running";
  if (!anyActive) {
    return incoming;
  }

  const prevById = new Map<string, Message>();
  for (const m of prev.messages) {
    prevById.set(m.id, m);
  }

  let changed = false;
  const incomingIds = new Set<string>();
  const merged = incoming.messages.map(msg => {
    incomingIds.add(msg.id);
    const live = prevById.get(msg.id);
    if (
      live &&
      live.role === msg.role &&
      STREAMABLE_ROLES.has(msg.role) &&
      live.text.length > msg.text.length &&
      live.text.startsWith(msg.text)
    ) {
      changed = true;
      return { ...msg, text: live.text };
    }
    return msg;
  });

  // Preserve newly started streaming items at the tail of `prev` that were not yet
  // visible to `getSnapshot` when its DB read ran.
  let lastMatchedPrevIdx = -1;
  for (let i = prev.messages.length - 1; i >= 0; i -= 1) {
    if (incomingIds.has(prev.messages[i].id)) {
      lastMatchedPrevIdx = i;
      break;
    }
  }
  if (lastMatchedPrevIdx >= 0 && lastMatchedPrevIdx < prev.messages.length - 1) {
    for (let i = lastMatchedPrevIdx + 1; i < prev.messages.length; i += 1) {
      const tailMsg = prev.messages[i];
      if (!incomingIds.has(tailMsg.id) && STREAMABLE_ROLES.has(tailMsg.role)) {
        merged.push(tailMsg);
        changed = true;
      }
    }
  }

  return changed ? { ...incoming, messages: merged } : incoming;
}

export interface RealtimeHandlers {
  onStream: (deltas: StreamDelta[], seq?: number) => void;
  onSync: (batch: CoalescedSync) => void;
}

const SYNC_COALESCE_MS = 40;

export function subscribeRealtimeEvents(handlers: RealtimeHandlers): () => void {
  if (!desktop) return () => {};

  let disposed = false;
  let lastSeq = 0;
  let unlistenStream: UnlistenFn | null = null;
  let unlistenSync: UnlistenFn | null = null;
  let flushTimer: ReturnType<typeof setTimeout> | null = null;

  const pending: CoalescedSync = {
    scopes: new Set<SyncScope>(),
    conversationIds: new Set<string>(),
    groupIds: new Set<string>(),
    agentIds: new Set<string>(),
    resyncAll: false,
  };

  const scheduleFlush = () => {
    if (disposed || flushTimer) return;
    flushTimer = setTimeout(() => {
      flushTimer = null;
      if (disposed) return;
      const batch: CoalescedSync = {
        scopes: new Set(pending.scopes),
        conversationIds: new Set(pending.conversationIds),
        groupIds: new Set(pending.groupIds),
        agentIds: new Set(pending.agentIds),
        resyncAll: pending.resyncAll,
      };
      pending.scopes.clear();
      pending.conversationIds.clear();
      pending.groupIds.clear();
      pending.agentIds.clear();
      pending.resyncAll = false;
      if (batch.resyncAll || batch.scopes.size > 0) {
        handlers.onSync(batch);
      }
    }, SYNC_COALESCE_MS);
  };

  const trackSeq = (seq: number) => {
    if (lastSeq > 0 && seq > lastSeq + 1) {
      pending.resyncAll = true;
      scheduleFlush();
    }
    if (seq > lastSeq) lastSeq = seq;
  };

  const triggerResyncAll = () => {
    if (disposed) return;
    pending.resyncAll = true;
    scheduleFlush();
  };

  const onVisibilityChange = () => {
    if (typeof document !== "undefined" && document.visibilityState === "visible") {
      triggerResyncAll();
    }
  };

  const onFocus = () => {
    triggerResyncAll();
  };

  if (typeof document !== "undefined") {
    document.addEventListener("visibilitychange", onVisibilityChange);
  }
  if (typeof window !== "undefined") {
    window.addEventListener("focus", onFocus);
  }

  void listen<StreamBatchEvent>(STREAM_EVENT, event => {
    if (disposed) return;
    const payload = event.payload;
    if (!payload) return;
    trackSeq(payload.seq);
    if (payload.deltas?.length) {
      handlers.onStream(payload.deltas, payload.seq);
    }
  }).then(unlisten => {
    if (disposed) unlisten();
    else unlistenStream = unlisten;
  });

  void listen<SyncEvent>(SYNC_EVENT, event => {
    if (disposed) return;
    const payload = event.payload;
    if (!payload) return;
    trackSeq(payload.seq);
    for (const scope of payload.scopes ?? []) {
      pending.scopes.add(scope);
    }
    if (payload.conversation_id) pending.conversationIds.add(payload.conversation_id);
    if (payload.group_id) pending.groupIds.add(payload.group_id);
    if (payload.agent_id) pending.agentIds.add(payload.agent_id);
    scheduleFlush();
  }).then(unlisten => {
    if (disposed) unlisten();
    else unlistenSync = unlisten;
  });

  return () => {
    disposed = true;
    if (flushTimer) {
      clearTimeout(flushTimer);
      flushTimer = null;
    }
    if (typeof document !== "undefined") {
      document.removeEventListener("visibilitychange", onVisibilityChange);
    }
    if (typeof window !== "undefined") {
      window.removeEventListener("focus", onFocus);
    }
    unlistenStream?.();
    unlistenSync?.();
  };
}

export function subscribeNotifications(onNotification: (event: NotificationEvent) => void): () => void {
  if (!desktop) {
    return () => {};
  }
  let disposed = false;
  let unlisten: UnlistenFn | null = null;
  void listen<NotificationEvent>(NOTIFICATION_EVENT, event => {
    if (disposed || !event.payload) return;
    onNotification(event.payload);
  }).then(fn => {
    if (disposed) fn();
    else unlisten = fn;
  });
  return () => {
    disposed = true;
    unlisten?.();
  };
}
