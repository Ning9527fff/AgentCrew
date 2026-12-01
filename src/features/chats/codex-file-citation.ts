interface MdastNode {
  type: string;
  value?: string;
  children?: MdastNode[];
  position?: { start: { offset?: number }; end: { offset?: number } };
  data?: { hName: string; hProperties: Record<string, string> };
}

export interface CodexFileCitation {
  path: string;
  artifactKind?: string;
  purpose?: string;
  label?: string;
  line?: number;
}

export type CodexCitationSegment =
  | { type: "text"; value: string; start: number; end: number }
  | { type: "citation"; citation: CodexFileCitation; raw: string; start: number; end: number }
  | { type: "pending"; raw: string; start: number; end: number };

const DIRECTIVE_PREFIX = ":codex-file-citation{";

const ARTIFACT_KIND_LABELS: Record<string, string> = {
  workbook: "表格",
  spreadsheet: "表格",
  document: "文档",
  doc: "文档",
  presentation: "演示文稿",
  slides: "演示文稿",
  pdf: "PDF",
  image: "图片",
  chart: "图表",
  code: "代码",
  archive: "压缩包",
  audio: "音频",
  video: "视频",
  data: "数据",
};

const PURPOSE_LABELS: Record<string, string> = {
  output: "输出产物",
  input: "输入文件",
  reference: "参考文件",
  intermediate: "中间文件",
};

export function citationFileName(filePath: string): string {
  const parts = filePath.split(/[\\/]/).filter(Boolean);
  return parts[parts.length - 1] ?? filePath;
}

export function citationParentSummary(filePath: string): string {
  const trimmed = filePath.replace(/[\\/]+$/, "");
  const sep = trimmed.includes("\\") && !trimmed.includes("/") ? "\\" : "/";
  const parts = trimmed.split(/[\\/]/).filter(Boolean);
  if (parts.length <= 1) return "";
  const parentParts = parts.slice(0, -1);
  if (parentParts.length <= 2) {
    return (trimmed.startsWith("/") ? "/" : "") + parentParts.join(sep);
  }
  return `…${sep}${parentParts.slice(-2).join(sep)}`;
}

export function formatArtifactKindLabel(kind?: string): string | null {
  if (!kind) return null;
  const key = kind.trim().toLowerCase();
  if (!key) return null;
  return ARTIFACT_KIND_LABELS[key] ?? kind.trim();
}

export function formatPurposeLabel(purpose?: string): string | null {
  if (!purpose) return null;
  const key = purpose.trim().toLowerCase();
  if (!key) return null;
  return PURPOSE_LABELS[key] ?? purpose.trim();
}

export function parseCodexFileCitationAttrs(rawAttrs: string): CodexFileCitation | null {
  const attrs: Record<string, string> = {};
  let cursor = 0;
  const len = rawAttrs.length;

  while (cursor < len) {
    while (cursor < len && /[\s,]/.test(rawAttrs[cursor])) cursor++;
    if (cursor >= len) break;

    const keyStart = cursor;
    while (cursor < len && /[A-Za-z0-9_-]/.test(rawAttrs[cursor])) cursor++;
    const key = rawAttrs.slice(keyStart, cursor);
    if (!key) {
      cursor++;
      continue;
    }

    while (cursor < len && /\s/.test(rawAttrs[cursor])) cursor++;
    if (rawAttrs[cursor] !== "=") continue;
    cursor++;
    while (cursor < len && /\s/.test(rawAttrs[cursor])) cursor++;
    if (cursor >= len) break;

    let value = "";
    const quote = rawAttrs[cursor];
    if (quote === '"' || quote === "'") {
      cursor++;
      while (cursor < len) {
        const ch = rawAttrs[cursor];
        if (ch === "\\" && cursor + 1 < len) {
          value += rawAttrs[cursor + 1];
          cursor += 2;
          continue;
        }
        if (ch === quote) {
          cursor++;
          break;
        }
        value += ch;
        cursor++;
      }
    } else {
      const valueStart = cursor;
      while (cursor < len && !/[\s,]/.test(rawAttrs[cursor])) cursor++;
      value = rawAttrs.slice(valueStart, cursor);
    }

    attrs[key] = value;
  }

  const path = attrs.path?.trim();
  if (!path) return null;

  const parsedLine = attrs.line ? Number(attrs.line) : undefined;
  const line = parsedLine !== undefined && Number.isFinite(parsedLine) && parsedLine > 0 ? parsedLine : undefined;

  return {
    path,
    artifactKind: (attrs.artifact_kind ?? attrs.artifactKind)?.trim() || undefined,
    purpose: attrs.purpose?.trim() || undefined,
    label: (attrs.label ?? attrs.title)?.trim() || undefined,
    line,
  };
}

function findClosingBrace(text: string, openBraceIndex: number): number {
  let quote: string | null = null;
  for (let i = openBraceIndex + 1; i < text.length; i++) {
    const ch = text[i];
    if (quote) {
      if (ch === "\\" && i + 1 < text.length) {
        i++;
        continue;
      }
      if (ch === quote) quote = null;
      continue;
    }
    if (ch === '"' || ch === "'") {
      quote = ch;
      continue;
    }
    if (ch === "}") return i;
  }
  return -1;
}

export function splitCodexFileCitations(text: string): CodexCitationSegment[] {
  if (!text.includes(DIRECTIVE_PREFIX)) {
    return [{ type: "text", value: text, start: 0, end: text.length }];
  }

  const segments: CodexCitationSegment[] = [];
  let cursor = 0;

  while (cursor < text.length) {
    const matchStart = text.indexOf(DIRECTIVE_PREFIX, cursor);
    if (matchStart === -1) {
      segments.push({ type: "text", value: text.slice(cursor), start: cursor, end: text.length });
      break;
    }

    if (matchStart > cursor) {
      segments.push({ type: "text", value: text.slice(cursor, matchStart), start: cursor, end: matchStart });
    }

    const openBraceIndex = matchStart + DIRECTIVE_PREFIX.length - 1;
    const closeBraceIndex = findClosingBrace(text, openBraceIndex);
    if (closeBraceIndex === -1) {
      // Unclosed directive at the tail while streaming.
      segments.push({
        type: "pending",
        raw: text.slice(matchStart),
        start: matchStart,
        end: text.length,
      });
      break;
    }

    const raw = text.slice(matchStart, closeBraceIndex + 1);
    const rawAttrs = text.slice(openBraceIndex + 1, closeBraceIndex);
    const citation = parseCodexFileCitationAttrs(rawAttrs);
    if (citation) {
      segments.push({
        type: "citation",
        citation,
        raw,
        start: matchStart,
        end: closeBraceIndex + 1,
      });
    } else {
      segments.push({
        type: "text",
        value: raw,
        start: matchStart,
        end: closeBraceIndex + 1,
      });
    }

    cursor = closeBraceIndex + 1;
  }

  return segments;
}

export function stripCodexFileCitationsForPreview(text: string): string {
  if (!text.includes(DIRECTIVE_PREFIX)) return text;
  return splitCodexFileCitations(text)
    .map(segment => {
      if (segment.type === "text") return segment.value;
      if (segment.type === "pending") return "[文件]";
      const name = segment.citation.label || citationFileName(segment.citation.path);
      return `[文件: ${name}]`;
    })
    .join("");
}

function buildCitationProperties(
  display: "card" | "inline",
  citation: CodexFileCitation,
): Record<string, string> {
  const props: Record<string, string> = {
    "data-codex-file-citation": display,
    "data-path": citation.path,
  };
  if (citation.artifactKind) props["data-artifact-kind"] = citation.artifactKind;
  if (citation.purpose) props["data-purpose"] = citation.purpose;
  if (citation.label) props["data-label"] = citation.label;
  if (citation.line !== undefined) props["data-line"] = String(citation.line);
  return props;
}

function makeCitationNode(
  display: "card" | "inline",
  segment: Extract<CodexCitationSegment, { type: "citation" | "pending" }>,
): MdastNode {
  const hName = display === "card" ? "div" : "span";
  if (segment.type === "pending") {
    return {
      type: "codexFileCitationPending",
      data: {
        hName,
        hProperties: {
          "data-codex-file-citation": display === "card" ? "pending-card" : "pending-inline",
        },
      },
      children: [],
    };
  }
  return {
    type: "codexFileCitation",
    data: {
      hName,
      hProperties: buildCitationProperties(display, segment.citation),
    },
    children: [],
  };
}

function tryTransformStandaloneParagraph(node: MdastNode): boolean {
  if (node.type !== "paragraph" || !node.children?.length) return false;
  const collected: Extract<CodexCitationSegment, { type: "citation" | "pending" }>[] = [];

  for (const child of node.children) {
    if (child.type === "break") continue;
    if (child.type !== "text" || typeof child.value !== "string") return false;
    const segments = splitCodexFileCitations(child.value);
    for (const segment of segments) {
      if (segment.type === "text") {
        if (segment.value.trim().length > 0) return false;
      } else {
        collected.push(segment);
      }
    }
  }

  if (collected.length === 0) return false;

  node.type = "codexFileCitationList";
  node.data = {
    hName: "div",
    hProperties: {
      className: "message-file-citation-list",
    },
  };
  node.children = collected.map(segment => makeCitationNode("card", segment));
  return true;
}

export function remarkCodexFileCitations() {
  return (tree: MdastNode) => {
    const visit = (node: MdastNode) => {
      if (
        ["code", "inlineCode", "link", "image", "html", "codexFileCitation", "codexFileCitationPending"].includes(
          node.type,
        )
        || !node.children
      ) {
        return;
      }

      if (tryTransformStandaloneParagraph(node)) {
        return;
      }

      node.children = node.children.flatMap(child => {
        if (child.type !== "text" || !child.value) {
          visit(child);
          return [child];
        }
        if (!child.value.includes(DIRECTIVE_PREFIX)) return [child];

        const segments = splitCodexFileCitations(child.value);
        if (segments.length === 1 && segments[0].type === "text") return [child];

        const baseOffset = child.position?.start.offset;
        return segments.map<MdastNode>(segment => {
          if (segment.type === "text") {
            const nextNode: MdastNode = { type: "text", value: segment.value };
            if (baseOffset !== undefined) {
              nextNode.position = {
                start: { offset: baseOffset + segment.start },
                end: { offset: baseOffset + segment.end },
              };
            }
            return nextNode;
          }
          return makeCitationNode("inline", segment);
        });
      });
    };

    visit(tree);
  };
}
