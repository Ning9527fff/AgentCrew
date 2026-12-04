import { isDelegationReceipt, parseDelegationReceipt, type ReplyBlock } from "./activity";
import { formatReplyPreview } from "./replyPreview";

export interface TimelineTurn {
  id: string;
  index: number;
  total: number;
  prompt: string;
  preview: string;
  replyCount: number;
  replyAgents: string[];
  timestamp: string;
  active: boolean;
}

export interface BuildTimelineTurnsOptions {
  isGroup?: boolean;
  resolveAgentName?: (agentId?: string | null) => string;
  formatClock?: (createdAt: string | null) => string;
}

function stripLeadingQuoteLines(raw: string): string {
  const lines = raw.split("\n");
  let i = 0;
  while (i < lines.length && (/^\s*>/.test(lines[i] ?? "") || !(lines[i] ?? "").trim())) {
    i += 1;
  }
  const rest = lines.slice(i).join("\n").trim();
  return rest || raw;
}

export function buildTimelineTurns(
  blocks: ReplyBlock[],
  options: BuildTimelineTurnsOptions = {},
): TimelineTurn[] {
  const { isGroup = false, resolveAgentName, formatClock } = options;
  const turns: TimelineTurn[] = [];
  let current: TimelineTurn | null = null;

  for (const block of blocks) {
    if (block.role === "user") {
      let prompt: string;
      if (isDelegationReceipt(block)) {
        const parsed = parseDelegationReceipt(block.text || "");
        if (parsed.items.length === 1) {
          const item = parsed.items[0];
          const name = resolveAgentName ? resolveAgentName(item.agent) : item.agent;
          prompt = `↩ ${name} 回传子任务结果 · ${item.statusLabel}`;
        } else if (parsed.items.length > 1) {
          const names = parsed.items
            .map(item => (resolveAgentName ? resolveAgentName(item.agent) : item.agent))
            .join("、");
          prompt = `↩ ${names} 回传 ${parsed.items.length} 项子任务结果`;
        } else {
          prompt = "↩ 子任务结果已回传";
        }
      } else {
        const promptSource = stripLeadingQuoteLines(block.text || "");
        prompt = formatReplyPreview(promptSource, 120) || "（空消息）";
      }
      current = {
        id: block.id,
        index: turns.length + 1,
        total: 0,
        prompt,
        preview: "",
        replyCount: 0,
        replyAgents: [],
        timestamp: formatClock ? formatClock(block.created_at ?? null) : "",
        active: false,
      };
      turns.push(current);
      continue;
    }

    if (block.role === "assistant" && current) {
      current.replyCount += 1;
      if (block.active) current.active = true;
      if (isGroup && resolveAgentName) {
        const name = resolveAgentName(block.agent);
        if (name && !current.replyAgents.includes(name)) {
          current.replyAgents.push(name);
        }
      }
      const cleaned = formatReplyPreview(block.text || "", 220);
      if (cleaned) {
        current.preview = cleaned;
      } else if (!current.preview) {
        if (block.active) {
          current.preview = "正在生成回复…";
        } else if (block.activity.length > 0) {
          current.preview = "已完成执行步骤";
        }
      }
    }
  }

  const total = turns.length;
  for (const turn of turns) {
    turn.total = total;
  }
  return turns;
}
