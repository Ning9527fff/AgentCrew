import { running, type Message, type Snapshot } from "./api";
import { parseWorkLogItem } from "./worklog";
import type { TurnDiffFile, TurnDiffSummary } from "../git/api";

export interface ReplyBlock extends Message {
  activity: Message[];
  messageIds: string[];
  startedAt: string | null;
  endedAt: string | null;
  outcome?: string;
  active: boolean;
  turnDiff?: TurnDiffSummary;
}

export const DELEGATION_RECEIPT_PREFIX = "【委派子任务回执】";

const RECEIPT_STATUS_LABELS: Record<string, string> = {
  completed: "已完成",
  failed: "失败",
  cancelled: "已取消",
  interrupted: "已中断",
  interrupted_unknown: "已中断",
};

export interface DelegationReceiptItem {
  agent: string;
  status: string;
  statusLabel: string;
}

export interface ParsedDelegationReceipt {
  items: DelegationReceiptItem[];
  body: string;
}

export function isDelegationReceipt(message: Pick<Message, "role" | "text">): boolean {
  return message.role === "user" && message.text.trimStart().startsWith(DELEGATION_RECEIPT_PREFIX);
}

export function parseDelegationReceipt(text: string): ParsedDelegationReceipt {
  const items: DelegationReceiptItem[] = [];
  const headerRe = /^###\s*子任务（委派给\s+(.+?)\s*·\s*状态：([^）]+)）/gm;
  let match: RegExpExecArray | null;
  while ((match = headerRe.exec(text)) !== null) {
    const agent = match[1].trim();
    const status = match[2].trim();
    items.push({
      agent,
      status,
      statusLabel: RECEIPT_STATUS_LABELS[status] ?? status,
    });
  }
  const firstHeading = text.search(/^###\s*子任务/m);
  const body = firstHeading >= 0 ? text.slice(firstHeading).trim() : text.trim();
  return { items, body };
}

function pushMessageId(ids: string[], id: string) {
  if (id && !ids.includes(id)) ids.push(id);
}

// SQLite timestamps without an offset are UTC.
export function timestamp(value: string | null) {
  if (!value) return NaN;
  return Date.parse(/[zZ]|[+-]\d\d:\d\d$/.test(value) ? value : `${value.replace(" ", "T")}Z`);
}

export function elapsed(start: string | null, end: string | null, now: number) {
  const seconds = Math.max(0, Math.floor(((end ? timestamp(end) : now) - timestamp(start)) / 1000));
  if (!Number.isFinite(seconds)) return "耗时未知";
  return seconds < 60 ? `${seconds} 秒` : `${Math.floor(seconds / 60)} 分 ${seconds % 60} 秒`;
}

export function replyBlocks(snapshot: Snapshot, fallbackAgent: string): ReplyBlock[] {
  const blocks: ReplyBlock[] = [];
  let current: ReplyBlock | undefined;
  let startedAt: string | null = null;
  const latest = new Map<string, ReplyBlock>();
  const turns = new Map<string, ReplyBlock>();
  const pendingAssignment = new Map<string, Message>();
  const steeredBlocks = new Set<ReplyBlock>();
  const steeredContinuations = new Set<ReplyBlock>();

  for (const message of snapshot.messages) {
    const agent = message.agent ?? fallbackAgent;
    if (message.role === "task_start") {
      const assignment = pendingAssignment.get(agent);
      pendingAssignment.delete(agent);
      const block: ReplyBlock = {
        ...message,
        role: "assistant",
        agent,
        text: "",
        activity: assignment ? [assignment] : [],
        messageIds: assignment ? [message.id, assignment.id] : [message.id],
        startedAt: message.created_at,
        endedAt: null,
        active: false,
      };
      blocks.push(block);
      turns.set(agent, block);
      latest.set(agent, block);
      current = undefined;
      continue;
    }
    if (message.role === "task_end") {
      const block = latest.get(agent);
      if (block) {
        block.endedAt = message.created_at;
        block.outcome = message.text;
      }
      turns.delete(agent);
      if (current?.agent === agent) current = undefined;
      continue;
    }
    if (message.role === "turn_diff") {
      const block = latest.get(agent);
      if (block) {
        try {
          const parsed = JSON.parse(message.text) as TurnDiffSummary;
          if (parsed && Array.isArray(parsed.files) && parsed.files.length > 0) {
            block.turnDiff = { ...parsed, from_git: true };
          }
        } catch {
          // Ignore malformed turn_diff payload
        }
      }
      continue;
    }
    if (message.role === "user" || message.role === "assignment") {
      startedAt = message.created_at;
      current = undefined;
      if (message.role === "user" && message.text.trim()) {
        const isSteer = message.id.startsWith("steer-");
        const steeredAgent = isSteer
          ? (turns.has(agent) ? agent : turns.has(fallbackAgent) ? fallbackAgent : null)
          : null;
        const previousTurn = steeredAgent ? turns.get(steeredAgent) : undefined;
        if (previousTurn) {
          if (previousTurn.activity.length === 0) {
            const index = blocks.lastIndexOf(previousTurn);
            if (index >= 0) blocks.splice(index, 1);
          } else {
            if (!previousTurn.endedAt) {
              previousTurn.endedAt = message.created_at;
            }
            steeredBlocks.add(previousTurn);
          }
        }
        blocks.push({ ...message, activity: [], messageIds: [message.id], startedAt: null, endedAt: null, active: false });
        if (steeredAgent) {
          const continuationId = `${message.id}:reply`;
          const continuation: ReplyBlock = {
            id: continuationId,
            role: "assistant",
            agent: steeredAgent,
            text: "",
            created_at: message.created_at,
            activity: [],
            messageIds: [continuationId],
            startedAt: message.created_at,
            endedAt: null,
            active: false,
          };
          blocks.push(continuation);
          turns.set(steeredAgent, continuation);
          latest.set(steeredAgent, continuation);
          steeredContinuations.add(continuation);
        }
      } else if (message.role === "assignment" && message.text.trim()) {
        pendingAssignment.set(agent, message);
      }
      continue;
    }
    if (!["assistant", "tool", "thinking"].includes(message.role)) {
      current = undefined;
      continue;
    }
    if (!message.text.trim()) continue;
    const turn = turns.get(agent);
    if (turn) {
      turn.activity.push(message);
      pushMessageId(turn.messageIds, message.id);
      continue;
    }
    if (!current || current.agent !== agent) {
      const assignment = pendingAssignment.get(agent);
      pendingAssignment.delete(agent);
      current = {
        ...message,
        role: "assistant",
        agent,
        text: "",
        activity: assignment ? [assignment] : [],
        messageIds: assignment ? [message.id, assignment.id] : [message.id],
        startedAt: startedAt ?? message.created_at,
        endedAt: null,
        active: false,
      };
      blocks.push(current);
      latest.set(agent, current);
    }
    current.activity.push(message);
    pushMessageId(current.messageIds, message.id);
  }

  for (const block of blocks) {
    if (block.role === "user") continue;
    const session = snapshot.sessions?.[block.agent!] ?? (block.agent === (snapshot.agent ?? fallbackAgent) ? snapshot.session : null);
    block.active = latest.get(block.agent!) === block && !block.outcome && running(session?.status);

    const assistants = block.activity.filter(m => m.role === "assistant");
    const hasWorkLog = block.activity.some(m => m.role === "tool" || m.role === "thinking" || m.role === "assignment");
    const lastWorkIndex = block.activity.reduce(
      (last, m, index) => (m.role === "tool" || m.role === "thinking" ? index : last),
      -1,
    );
    const trailingAssistants = block.activity.slice(lastWorkIndex + 1).filter(m => m.role === "assistant");
    const lastReply = trailingAssistants.at(-1);

    if (block.active) {
      // Stream trailing assistant text live in the main reply bubble while keeping thinking & tools in the work log.
      const liveFinal = lastReply ? [lastReply] : [];
      block.text = liveFinal.map(m => m.text.trimEnd()).join("\n\n");
      block.activity = block.activity.filter(m => !liveFinal.includes(m));
    } else {
      // A stopped or failed turn may end on a tool without a final answer.
      // Keep all received assistant text visible instead of folding it away.
      const terminated = ["cancelled", "failed", "interrupted"].includes(block.outcome ?? "");
      const keepAllAssistants = terminated || (steeredBlocks.has(block) && !lastReply);
      const final = hasWorkLog && !keepAllAssistants
        ? assistants.filter(m => m === lastReply || /!\[[^\]]*\]\(/.test(m.text))
        : assistants;
      block.text = final.map(m => m.text.trimEnd()).join("\n\n");
      block.activity = block.activity.filter(m => !final.includes(m));
      if (!block.endedAt) {
        block.endedAt = assistants.at(-1)?.created_at ?? block.activity.at(-1)?.created_at ?? null;
      }
    }

    // Fallback: if no Git turn_diff was captured yet (e.g. while turn is still running,
    // historical turns, or non-Git workspace), synthesize changed files from parsed
    // file_change tool items in this turn's activity.
    if (!block.turnDiff && block.activity.length > 0) {
      const byPath = new Map<string, TurnDiffFile>();
      for (const msg of block.activity) {
        if (msg.role !== "tool") continue;
        const item = parseWorkLogItem(msg, false, false);
        if (item.kind !== "file_change") continue;
        if (item.diffs && item.diffs.length > 0) {
          for (const entry of item.diffs) {
            const key = entry.path;
            const prev = byPath.get(key);
            const status =
              entry.kind?.toLowerCase().startsWith("add") || entry.kind?.toLowerCase().startsWith("create")
                ? "A"
                : entry.kind?.toLowerCase().startsWith("del")
                  ? "D"
                  : "M";
            if (prev) {
              prev.additions += entry.additions;
              prev.deletions += entry.deletions;
              if (entry.diff) {
                prev.inline_diff = prev.inline_diff ? `${prev.inline_diff}\n${entry.diff}` : entry.diff;
              }
            } else {
              byPath.set(key, {
                path: key,
                status,
                additions: entry.additions,
                deletions: entry.deletions,
                inline_diff: entry.diff || undefined,
              });
            }
          }
        } else if (item.fullPath || item.title) {
          const key = item.fullPath || item.title;
          if (!byPath.has(key)) {
            byPath.set(key, {
              path: key,
              status: item.action === "新建" ? "A" : item.action === "删除" ? "D" : "M",
              additions: item.additions ?? 0,
              deletions: item.deletions ?? 0,
              inline_diff: item.body,
            });
          }
        }
      }
      if (byPath.size > 0) {
        const files = [...byPath.values()];
        block.turnDiff = {
          repo_root: "",
          before_tree: "",
          after_tree: "",
          files,
          total_additions: files.reduce((s, f) => s + f.additions, 0),
          total_deletions: files.reduce((s, f) => s + f.deletions, 0),
          from_git: false,
          live: block.active || undefined,
        };
      }
    }
  }
  return blocks.filter(
    block =>
      !(
        steeredContinuations.has(block) &&
        !block.active &&
        !block.text &&
        block.activity.length === 0 &&
        !block.turnDiff
      ),
  );
}
