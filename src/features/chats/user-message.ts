import type { Agent } from "./api";
import { skillCommandSpans } from "./skills";

export type UserImageToken =
  | { type: "image"; command: "image_read" | "attachment_read"; id: string; alt: string }
  | { type: "inline-image"; src: string; alt: string };

export type UserMessageBlock =
  | { type: "reply"; text: string }
  | { type: "code"; language?: string; code: string }
  | { type: "images"; items: UserImageToken[] }
  | { type: "text"; text: string; offset: number };

export type UserInlineToken =
  | { type: "text"; value: string }
  | UserImageToken
  | { type: "skill"; name: string; value: string }
  | { type: "mention"; value: string; self: boolean; title: string };

const REPLY_PREFIX_RE = /^> (回复 [^\r\n]+)(?:\r?\n\r?\n|\r?\n|$)/;
const FENCE_OPEN_RE = /^[ ]{0,3}(`{3,})([^\r\n`]*)$/;
const LOCAL_MEDIA_RE = /!\[([^\]]*)\]\((?:(ai-gent-(?:image|attachment)):([0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12})|(data:image\/(?:png|jpe?g|gif|webp|bmp|avif);base64,[A-Za-z0-9+/=]+))\)/gi;
const CLOSING_QUOTES: Record<string, string> = { "「": "」", "『": "』", "“": "”", "‘": "’", '"': '"', "'": "'" };

interface LineSlice {
  content: string;
  start: number;
  end: number;
  nextStart: number;
}

function splitLinesWithOffsets(source: string, startOffset: number): LineSlice[] {
  const lines: LineSlice[] = [];
  let cursor = startOffset;
  while (cursor <= source.length) {
    const lf = source.indexOf("\n", cursor);
    if (lf === -1) {
      lines.push({ content: source.slice(cursor), start: cursor, end: source.length, nextStart: source.length });
      break;
    }
    const contentEnd = lf > cursor && source[lf - 1] === "\r" ? lf - 1 : lf;
    lines.push({ content: source.slice(cursor, contentEnd), start: cursor, end: contentEnd, nextStart: lf + 1 });
    cursor = lf + 1;
    if (cursor === source.length) break;
  }
  return lines;
}

function toUserImageToken(match: RegExpExecArray): UserImageToken | null {
  const alt = match[1];
  const kind = match[2]?.toLowerCase();
  const id = match[3]?.toLowerCase();
  const inlineDataUrl = match[4];
  if (kind && id) {
    return {
      type: "image",
      command: kind === "ai-gent-attachment" ? "attachment_read" : "image_read",
      id,
      alt: alt || (kind === "ai-gent-attachment" ? "图片附件" : "生成的图片"),
    };
  }
  if (inlineDataUrl) {
    return {
      type: "inline-image",
      src: inlineDataUrl,
      alt: alt || "图片附件",
    };
  }
  return null;
}

function parseImageOnlyLine(line: string): UserImageToken[] | null {
  LOCAL_MEDIA_RE.lastIndex = 0;
  const images: UserImageToken[] = [];
  let cursor = 0;
  let match: RegExpExecArray | null;
  while ((match = LOCAL_MEDIA_RE.exec(line)) !== null) {
    if (line.slice(cursor, match.index).trim().length > 0) return null;
    const token = toUserImageToken(match);
    if (!token) return null;
    images.push(token);
    cursor = match.index + match[0].length;
  }
  if (images.length === 0 || line.slice(cursor).trim().length > 0) return null;
  return images;
}

export function parseUserMessage(source: string): UserMessageBlock[] {
  const blocks: UserMessageBlock[] = [];
  let cursor = 0;

  const replyMatch = source.match(REPLY_PREFIX_RE);
  if (replyMatch) {
    blocks.push({ type: "reply", text: replyMatch[1] });
    cursor = replyMatch[0].length;
  }

  if (cursor >= source.length) return blocks;

  const lines = splitLinesWithOffsets(source, cursor);
  let textStart: number | null = null;
  let textEnd = cursor;
  let pendingImages: UserImageToken[] = [];

  const flushText = () => {
    if (textStart === null) return;
    const raw = source.slice(textStart, textEnd);
    const trimmedLeading = raw.replace(/^(?:\r?\n)+/, "");
    const leadingLen = raw.length - trimmedLeading.length;
    const trimmed = trimmedLeading.replace(/(?:\r?\n)+$/, "");
    if (trimmed.length > 0) {
      blocks.push({ type: "text", text: trimmed, offset: textStart + leadingLen });
    }
    textStart = null;
  };

  const flushImages = () => {
    if (pendingImages.length === 0) return;
    blocks.push({ type: "images", items: pendingImages });
    pendingImages = [];
  };

  for (let i = 0; i < lines.length; i++) {
    const line = lines[i];
    const openMatch = line.content.match(FENCE_OPEN_RE);
    if (openMatch) {
      const fence = openMatch[1];
      const info = openMatch[2].trim();
      const language = info ? info.split(/\s+/)[0] : undefined;
      const closeRe = new RegExp(`^[ ]{0,3}\`{${fence.length},}[ \\t]*$`);

      let closeIndex = -1;
      for (let j = i + 1; j < lines.length; j++) {
        if (closeRe.test(lines[j].content)) {
          closeIndex = j;
          break;
        }
      }

      if (closeIndex !== -1) {
        flushText();
        flushImages();
        const codeLines = lines.slice(i + 1, closeIndex).map(item => item.content);
        blocks.push({ type: "code", language, code: codeLines.join("\n") });
        i = closeIndex;
        continue;
      }
    }

    const lineImages = parseImageOnlyLine(line.content);
    if (lineImages) {
      flushText();
      pendingImages.push(...lineImages);
      continue;
    }

    if (pendingImages.length > 0) {
      if (line.content.trim().length === 0) {
        continue;
      }
      flushImages();
    }

    if (textStart === null) textStart = line.start;
    textEnd = line.nextStart;
  }

  flushText();
  flushImages();
  return blocks;
}

function buildMentionTargets(agents: Agent[]) {
  const targets = agents.flatMap(agent => {
    const unique = agents.filter(other => other.name.toLowerCase() === agent.name.toLowerCase()).length === 1;
    return (unique ? [agent.id, agent.name] : [agent.id]).map(label => ({ label, name: agent.name, self: false }));
  });
  targets.unshift(...["我", "你", "用户", "user"].map(label => ({ label, name: "当前用户", self: true })));
  targets.sort((a, b) => b.label.length - a.label.length);
  return targets;
}

function tokenizeMentions(
  segment: string,
  fullSource: string,
  segmentOffset: number,
  targets: ReturnType<typeof buildMentionTargets>,
): UserInlineToken[] {
  if (!segment) return [];
  const tokens: UserInlineToken[] = [];
  const quoteStack: string[] = [];
  let start = 0;

  for (let cursor = 0; cursor < segment.length; cursor++) {
    const character = segment[cursor];
    if (character === "\n") {
      quoteStack.length = 0;
      continue;
    }
    if (quoteStack.at(-1) === character) {
      quoteStack.pop();
      continue;
    }
    const closing = CLOSING_QUOTES[character];
    if (closing && (character !== "'" || !/[a-z0-9]/i.test(segment[cursor - 1] ?? ""))) {
      quoteStack.push(closing);
    }
    if (quoteStack.length || character !== "@" || /[a-z0-9_@\\]/i.test(fullSource[segmentOffset + cursor - 1] ?? "")) {
      continue;
    }
    const target = targets.find(
      item =>
        segment.slice(cursor + 1, cursor + 1 + item.label.length).toLowerCase() === item.label.toLowerCase()
        && !/[\p{L}\p{N}_-]/u.test(fullSource[segmentOffset + cursor + item.label.length + 1] ?? ""),
    );
    if (!target) continue;
    if (cursor > start) {
      tokens.push({ type: "text", value: segment.slice(start, cursor) });
    }
    const mention = segment.slice(cursor, cursor + target.label.length + 1);
    tokens.push({
      type: "mention",
      value: mention,
      self: target.self,
      title: target.self ? "当前用户" : `${target.name} · 智能体`,
    });
    cursor += target.label.length;
    start = cursor + 1;
  }

  if (start < segment.length) {
    tokens.push({ type: "text", value: segment.slice(start) });
  }
  return tokens;
}

export function tokenizeUserText(
  text: string,
  fullSource: string,
  offset: number,
  agents: Agent[],
): UserInlineToken[] {
  const targets = buildMentionTargets(agents);
  const spans = skillCommandSpans(fullSource);
  const tokens: UserInlineToken[] = [];

  const pushPlainSegment = (segment: string, segOffset: number) => {
    if (!segment) return;
    const segEnd = segOffset + segment.length;
    const overlapping = spans.filter(span => span.start >= segOffset && span.end <= segEnd);
    if (!overlapping.length) {
      tokens.push(...tokenizeMentions(segment, fullSource, segOffset, targets));
      return;
    }
    let cursor = 0;
    for (const span of overlapping) {
      const localStart = span.start - segOffset;
      const localEnd = span.end - segOffset;
      if (localStart < cursor) continue;
      if (localStart > cursor) {
        tokens.push(...tokenizeMentions(segment.slice(cursor, localStart), fullSource, segOffset + cursor, targets));
      }
      tokens.push({
        type: "skill",
        name: span.name,
        value: segment.slice(localStart, localEnd),
      });
      cursor = localEnd;
    }
    if (cursor < segment.length) {
      tokens.push(...tokenizeMentions(segment.slice(cursor), fullSource, segOffset + cursor, targets));
    }
  };

  LOCAL_MEDIA_RE.lastIndex = 0;
  let lastIndex = 0;
  let match: RegExpExecArray | null;
  while ((match = LOCAL_MEDIA_RE.exec(text)) !== null) {
    if (match.index > lastIndex) {
      pushPlainSegment(text.slice(lastIndex, match.index), offset + lastIndex);
    }
    const alt = match[1];
    const kind = match[2]?.toLowerCase();
    const id = match[3]?.toLowerCase();
    const inlineDataUrl = match[4];
    if (kind && id) {
      tokens.push({
        type: "image",
        command: kind === "ai-gent-attachment" ? "attachment_read" : "image_read",
        id,
        alt: alt || (kind === "ai-gent-attachment" ? "图片附件" : "生成的图片"),
      });
    } else if (inlineDataUrl) {
      tokens.push({
        type: "inline-image",
        src: inlineDataUrl,
        alt: alt || "图片附件",
      });
    }
    lastIndex = match.index + match[0].length;
  }

  if (lastIndex < text.length) {
    pushPlainSegment(text.slice(lastIndex), offset + lastIndex);
  }

  return tokens;
}

export interface RestoredUserDraft {
  text: string;
  reply: { author: string; text: string } | null;
  /** 原消息带有图片或附件，这些无法随文本一起还原。 */
  droppedAttachments: boolean;
}

const ATTACHMENT_LINE_RE = /^附件：.+（[^（）]+）[ \t]*$/gm;

/** 把已发送的用户消息还原成输入框草稿：取回正文与引用，去掉图片和附件标记。 */
export function restoreUserDraft(source: string): RestoredUserDraft {
  let rest = source;
  let reply: RestoredUserDraft["reply"] = null;
  const replyMatch = rest.match(REPLY_PREFIX_RE);
  if (replyMatch) {
    const label = replyMatch[1].replace(/^回复\s*/, "");
    const split = label.indexOf("：");
    reply = split >= 0
      ? { author: label.slice(0, split), text: label.slice(split + 1) }
      : { author: label, text: "" };
    rest = rest.slice(replyMatch[0].length);
  }
  LOCAL_MEDIA_RE.lastIndex = 0;
  const withoutMedia = rest.replace(LOCAL_MEDIA_RE, "");
  const withoutAttachments = withoutMedia.replace(ATTACHMENT_LINE_RE, "");
  const droppedAttachments = withoutAttachments !== rest;
  const text = withoutAttachments.replace(/(?:\r?\n){3,}/g, "\n\n").trim();
  return { text, reply, droppedAttachments };
}
