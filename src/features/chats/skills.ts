export interface Skill { name: string; description: string; path: string; source: string }

export interface SkillSpan {
  start: number;
  end: number;
  name: string;
}

const SKILL_BOUNDARY = /[\s，。！？、：；（(,!?;]/u;

// Share literal-text exclusions between autocomplete, highlighting and dispatch.
function* skillTextRanges(text: string) {
  let offset = 0;
  let fence: { marker: string; length: number } | null = null;
  let inline: number | null = null;
  let quote = false;
  for (const raw of text.split("\n")) {
    const lineStart = offset;
    offset += raw.length + 1;
    const trimmed = raw.trimStart();
    const marker = trimmed.match(/^(`{3,}|~{3,})/);
    if (marker && inline === null) {
      quote = false;
      if (!fence) fence = { marker: marker[0][0], length: marker[0].length };
      else if (fence.marker === marker[0][0] && marker[0].length >= fence.length && !trimmed.slice(marker[0].length).trim()) fence = null;
      continue;
    }
    if (fence) continue;
    if (trimmed.startsWith(">")) { quote = true; continue; }
    // Markdown quotes can continue without another > until a blank line or new block.
    if (!trimmed || /^(?:#{1,6}(?:\s|$)|[-+*]\s|1[.)]\s|(?:[-*_]\s*){3,}$)/u.test(trimmed)) quote = false;
    if (quote || trimmed.startsWith("文本附件：") || raw.startsWith("    ") || raw.startsWith("\t")) continue;

    let start: number | null = inline === null ? 0 : null;
    for (const literal of raw.matchAll(/`+|!?\[[^\]\n]*\](?:\([^\n)]*\)|\[[^\]\n]*\])/g)) {
      if (literal[0].startsWith("`")) {
        if (inline === null) {
          if (start !== null) yield { start: lineStart + start, end: lineStart + literal.index };
          start = null;
          inline = literal[0].length;
        } else if (inline === literal[0].length) {
          inline = null;
          start = literal.index + literal[0].length;
        }
      } else if (inline === null) {
        if (start !== null) yield { start: lineStart + start, end: lineStart + literal.index };
        start = literal.index + literal[0].length;
      }
    }
    if (start !== null) yield { start: lineStart + start, end: lineStart + raw.length };
  }
}

// Match the token at the caret, including after body text, without matching paths.
export function skillPrefix(text: string) {
  const match = text.match(/\/([\p{L}\p{N}_.:-]*)$/u);
  if (!match) return null;
  const start = text.length - match[0].length;
  if (start > 0 && !SKILL_BOUNDARY.test(text[start - 1])) return null;
  for (const range of skillTextRanges(text)) {
    if (start >= range.start && range.end === text.length) return match;
  }
  return null;
}

export function skillCommandSpans(text: string): SkillSpan[] {
  const spans: SkillSpan[] = [];
  for (const range of skillTextRanges(text)) {
    for (const match of text.slice(range.start, range.end).matchAll(/\/([\p{L}\p{N}_.:-]+)(?=$|[\s，。！？、：；（）(),!?;])/gu)) {
      const start = range.start + match.index;
      if (start > 0 && !SKILL_BOUNDARY.test(text[start - 1])) continue;
      spans.push({ start, end: start + match[0].length, name: match[1] });
    }
  }
  return spans;
}

export function insertSkill(text: string, start: number, end: number, name: string) {
  const prefix = text.slice(0, start);
  const query = skillPrefix(prefix)?.[1];
  if (query === undefined) return null;
  const next = prefix.slice(0, prefix.length - query.length) + name + " ";
  return { text: next + text.slice(end), cursor: next.length };
}

export function requestedSkills(text: string) {
  return [...new Set(skillCommandSpans(text).map(span => span.name))];
}

// Deletes an entire /skill token (plus a single trailing space when present) on Backspace.
export function deleteSkillTokenAtCursor(
  text: string,
  selectionStart: number,
  selectionEnd: number,
): { text: string; cursor: number } | null {
  if (selectionStart !== selectionEnd || selectionStart <= 0) return null;
  const spans = skillCommandSpans(text);
  for (const span of spans) {
    if (selectionStart === span.end) {
      const deleteEnd = text[span.end] === " " ? span.end + 1 : span.end;
      return { text: text.slice(0, span.start) + text.slice(deleteEnd), cursor: span.start };
    }
    if (selectionStart === span.end + 1 && text[span.end] === " ") {
      return { text: text.slice(0, span.start) + text.slice(selectionStart), cursor: span.start };
    }
  }
  return null;
}
