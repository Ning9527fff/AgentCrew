import Markdown, { defaultUrlTransform } from "react-markdown";
import remarkCjkFriendly from "remark-cjk-friendly";
import remarkCjkFriendlyGfmStrikethrough from "remark-cjk-friendly-gfm-strikethrough";
import remarkGfm from "remark-gfm";
import { Fragment, Children, isValidElement, memo, useCallback, useEffect, useMemo, useState, type ClipboardEvent, type ComponentProps, type ReactNode } from "react";
import { invoke } from "@tauri-apps/api/core";
import { createPortal } from "react-dom";
import LocalFileLink from "./LocalFileLink";
import Dialog from "../../components/Dialog";
import Icon from "../../components/Icon";
import { desktop, useAgents } from "./api";
import { serializeMarkdownSelection, useCopyToClipboard } from "./clipboard";
import { highlightCode, highlightCodeSync } from "./code-highlight";
import {
  citationFileName,
  citationParentSummary,
  formatArtifactKindLabel,
  formatPurposeLabel,
  remarkCodexFileCitations,
} from "./codex-file-citation";
import { remarkMentions, remarkSkills } from "./mention-markdown";
import { parseUserMessage, tokenizeUserText } from "./user-message";

const localImage = /^ai-gent-image:([0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12})$/;
const localAttachment = /^ai-gent-attachment:([0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12})$/;

const WINDOWS_DRIVE_RE = /^[a-z]:(?:[\\/]|%5c)/i;
const LINE_NUMBERED_FILE_RE = /^[^/\\?#]+\.[^/\\?#]+:\d+(?::\d+)?$/;

function parseLocalFileLink(href: string, labelText?: string): { path: string; line?: number } | null {
  const raw = href.trim();
  if (!raw || raw.startsWith("#")) return null;
  if (
    /^[a-z][a-z0-9+.-]*:/i.test(raw)
    && !/^file:\/\//i.test(raw)
    && !WINDOWS_DRIVE_RE.test(raw)
    && !LINE_NUMBERED_FILE_RE.test(raw)
  ) return null;

  let path = raw;
  if (/^file:\/\//i.test(path)) {
    path = path.replace(/^file:\/\/(?:localhost)?/i, "");
    if (/^\/[a-z]:[\\/]/i.test(path)) {
      path = path.slice(1);
    }
  }
  let line: number | undefined;
  const hashMatch = path.match(/#L(\d+)(?:-L?\d+)?$/i);
  if (hashMatch) {
    line = Number(hashMatch[1]);
    path = path.slice(0, hashMatch.index);
  } else {
    const colonMatch = path.match(/:(\d+)(?::\d+)?$/);
    if (colonMatch) {
      line = Number(colonMatch[1]);
      path = path.slice(0, colonMatch.index);
    }
  }
  if (!line && labelText) {
    const labelLine = labelText.trim().match(/:(\d+)(?:-\d+)?$/);
    if (labelLine) line = Number(labelLine[1]);
  }
  try {
    path = decodeURIComponent(path);
  } catch {
    // Keep raw path if URI decoding fails
  }
  if (/^\/[a-z]:[\\/]/i.test(path)) {
    path = path.slice(1);
  }
  return path ? { path, line: Number.isFinite(line) ? line : undefined } : null;
}

function parseLocalImagePath(src: string): string | null {
  const raw = src.trim();
  if (!raw || raw.startsWith("#") || raw.startsWith("//")) return null;
  if (localImage.test(raw) || localAttachment.test(raw)) return null;
  if (/^[a-z][a-z0-9+.-]*:/i.test(raw) && !/^file:\/\//i.test(raw) && !WINDOWS_DRIVE_RE.test(raw)) return null;

  let path = raw;
  if (/^file:\/\//i.test(path)) {
    path = path.replace(/^file:\/\/(?:localhost)?/i, "");
    if (/^\/[a-z]:[\\/]/i.test(path)) {
      path = path.slice(1);
    }
  }
  path = path.split(/[?#]/, 1)[0] ?? "";
  try {
    path = decodeURIComponent(path);
  } catch {
    // Keep raw path if URI decoding fails
  }
  return path.trim() || null;
}

function PreviewImage({ src, alt, ...props }: ComponentProps<"img">) {
  const [open, setOpen] = useState(false);
  return <><button type="button" className="message-image-thumbnail" aria-label={`放大图片：${alt || "图片"}`} aria-haspopup="dialog" onClick={event => { event.preventDefault(); event.stopPropagation(); setOpen(true); }}>
    <img {...props} src={src} alt={alt} decoding="async" />
  </button>{open && createPortal(<Dialog title="图片预览" onClose={() => setOpen(false)}><div className="image-preview"><img src={src} alt={alt} decoding="async" /></div></Dialog>, document.body)}</>;
}

const LOCAL_IMAGE_CACHE_LIMIT = 120;
const localImageCache = new Map<string, string>();

function setLocalImageCache(key: string, url: string) {
  if (localImageCache.has(key)) localImageCache.delete(key);
  localImageCache.set(key, url);
  while (localImageCache.size > LOCAL_IMAGE_CACHE_LIMIT) {
    const oldest = localImageCache.keys().next().value;
    if (oldest === undefined) break;
    localImageCache.delete(oldest);
  }
}

export function primeAttachmentPreview(id: string, dataUrl: string) {
  if (!id || !dataUrl) return;
  setLocalImageCache(`attachment_read:${id}`, dataUrl);
}

function LocalImage({ id, alt, command = "image_read" }: { id: string; alt: string; command?: "image_read" | "attachment_read" }) {
  const cacheKey = `${command}:${id}`;
  const cachedUrl = localImageCache.get(cacheKey);
  const [image, setImage] = useState<{ key: string; url?: string; error?: string }>(() =>
    cachedUrl ? { key: cacheKey, url: cachedUrl } : { key: cacheKey },
  );
  useEffect(() => {
    const hit = localImageCache.get(cacheKey);
    if (hit) {
      setImage(prev => (prev.key === cacheKey && prev.url === hit ? prev : { key: cacheKey, url: hit }));
      return;
    }
    let active = true;
    invoke<string>(command, { id }).then(
      url => {
        setLocalImageCache(cacheKey, url);
        if (active) setImage({ key: cacheKey, url });
      },
      () => { if (active) setImage({ key: cacheKey, error: "图片读取失败" }); },
    );
    return () => { active = false; };
  }, [cacheKey, id, command]);
  const resolvedUrl = cachedUrl ?? (image.key === cacheKey ? image.url : undefined);
  return resolvedUrl
    ? <PreviewImage src={resolvedUrl} alt={alt} />
    : <span role="status">{image.key === cacheKey && image.error ? image.error : "正在读取图片…"}</span>;
}

function LocalFileImage({
  filePath,
  workspacePath,
  alt,
  onOpenFile,
  onNotify,
}: {
  filePath: string;
  workspacePath?: string;
  alt: string;
  onOpenFile?: (path: string, line?: number) => void;
  onNotify?: (message: string) => void;
}) {
  const cacheKey = `${workspacePath ?? ""}\0${filePath}`;
  const [image, setImage] = useState<{ key: string; url?: string; error?: string }>();
  useEffect(() => {
    if (!desktop) {
      setImage({ key: cacheKey, error: "仅桌面版支持加载本地图片" });
      return;
    }
    let active = true;
    invoke<string>("local_image_read", {
      filePath,
      workspacePath: workspacePath ?? null,
    }).then(
      url => { if (active) setImage({ key: cacheKey, url }); },
      cause => {
        const detail = String(cause).replace(/^Error:\s*/, "").trim();
        if (active) setImage({ key: cacheKey, error: detail || "图片读取失败" });
      },
    );
    return () => { active = false; };
  }, [cacheKey, filePath, workspacePath]);

  if (image?.key === cacheKey && image.url) {
    return <PreviewImage src={image.url} alt={alt} />;
  }
  if (image?.key === cacheKey && image.error) {
    const fileName = filePath.split(/[\\/]/).filter(Boolean).pop() ?? filePath;
    return (
      <span className="message-image-fallback" role="status" title={`${filePath}：${image.error}`}>
        <span>{alt || fileName}（{image.error}）</span>
        <LocalFileLink filePath={filePath} workspacePath={workspacePath} onOpenFile={onOpenFile} onNotify={onNotify}>
          {fileName}
        </LocalFileLink>
      </span>
    );
  }
  return <span className="message-image-status" role="status">正在读取图片…</span>;
}

interface DispatchItem {
  to: string;
  instruction: string;
  mode?: string;
  return_to_sender?: boolean;
}

function collectDispatchItems(parsed: unknown): DispatchItem[] {
  const list = Array.isArray(parsed) ? parsed : [parsed];
  return list.filter(
    (item): item is DispatchItem =>
      Boolean(item) &&
      typeof item === "object" &&
      typeof (item as DispatchItem).to === "string" &&
      typeof (item as DispatchItem).instruction === "string" &&
      (item as DispatchItem).instruction.trim().length > 0,
  );
}

function parseDispatchItems(raw: string): DispatchItem[] | null {
  const trimmed = raw.trim();
  if (!trimmed) return null;
  try {
    const items = collectDispatchItems(JSON.parse(trimmed));
    if (items.length > 0) return items;
  } catch {
    // Fall through to multi-object / NDJSON parsing below.
  }
  const items: DispatchItem[] = [];
  let index = 0;
  while (index < trimmed.length) {
    while (index < trimmed.length && /\s/.test(trimmed[index])) index++;
    if (index >= trimmed.length) break;
    const startChar = trimmed[index];
    if (startChar !== "{" && startChar !== "[") return null;
    let depth = 0;
    let inString = false;
    let escaped = false;
    let end = -1;
    for (let i = index; i < trimmed.length; i++) {
      const ch = trimmed[i];
      if (inString) {
        if (escaped) {
          escaped = false;
        } else if (ch === "\\") {
          escaped = true;
        } else if (ch === "\"") {
          inString = false;
        }
        continue;
      }
      if (ch === "\"") {
        inString = true;
      } else if (ch === "{" || ch === "[") {
        depth++;
      } else if (ch === "}" || ch === "]") {
        depth--;
        if (depth === 0) {
          end = i + 1;
          break;
        }
      }
    }
    if (end === -1) return null;
    try {
      items.push(...collectDispatchItems(JSON.parse(trimmed.slice(index, end))));
    } catch {
      return null;
    }
    index = end;
  }
  return items.length > 0 ? items : null;
}

function firstInstructionLine(instruction: string): string {
  const lines = instruction.split(/\r?\n/).map(line => line.trim()).filter(Boolean);
  return lines[0] ?? instruction.trim();
}

function DispatchCardItem({ item, label }: { item: DispatchItem; label: string }) {
  const [expanded, setExpanded] = useState(false);
  const firstLine = firstInstructionLine(item.instruction);
  const isReadOnly = item.mode?.trim().toLowerCase() === "read_only";

  return (
    <div className={`message-dispatch-card${expanded ? " is-expanded" : ""}`}>
      <div className="message-dispatch-head">
        <span className="message-mention">@{label}</span>
        <span className="message-dispatch-badge">派发任务</span>
        {isReadOnly && <span className="message-dispatch-mode">只读</span>}
        {item.return_to_sender !== false && <span className="message-dispatch-return">完成后回传验收</span>}
        <button
          type="button"
          className="message-dispatch-toggle"
          aria-expanded={expanded}
          onClick={() => setExpanded(value => !value)}
        >
          {expanded ? "收起" : "展开"}
        </button>
      </div>
      <div
        className={`message-dispatch-body${expanded ? "" : " is-collapsed"}`}
        title={expanded ? undefined : item.instruction}
      >
        {expanded ? item.instruction : firstLine}
      </div>
    </div>
  );
}

function DispatchCards({ raw, compact = false }: { raw: string; compact?: boolean }) {
  const registry = useAgents();
  const items = parseDispatchItems(raw);
  if (!items) {
    return <div className="message-dispatch-card message-dispatch-pending">正在整理派发指令…</div>;
  }
  const resolved = items.map(item => {
    const targetKey = item.to.trim().replace(/^@/, "").toLowerCase();
    const agent = registry.find(a => a.id.toLowerCase() === targetKey || a.name.toLowerCase() === targetKey);
    const label = agent ? agent.name : item.to.trim().replace(/^@/, "");
    return { item, targetKey, label };
  });
  if (compact) {
    const uniqueLabels = [...new Set(resolved.map(entry => `@${entry.label}`))];
    return (
      <div className="message-dispatch-compact">
        → 已委派给 {uniqueLabels.join("、")}
      </div>
    );
  }
  return (
    <div className="message-dispatch-list">
      {resolved.map(({ item, targetKey, label }, index) => (
        <DispatchCardItem key={`${targetKey}-${index}`} item={item} label={label} />
      ))}
    </div>
  );
}

function CodexFileCitationCard({
  filePath,
  artifactKind,
  purpose,
  label,
  line,
  workspacePath,
  onOpenFile,
  onNotify,
}: {
  filePath: string;
  artifactKind?: string;
  purpose?: string;
  label?: string;
  line?: number;
  workspacePath?: string;
  onOpenFile?: (path: string, line?: number) => void;
  onNotify?: (message: string) => void;
}) {
  const displayName = label || citationFileName(filePath);
  const parentSummary = citationParentSummary(filePath);
  const kindLabel = formatArtifactKindLabel(artifactKind);
  const purposeLabel = formatPurposeLabel(purpose);

  async function runFileAction(action: "open" | "reveal") {
    try {
      if (!desktop) throw new Error("请在桌面版中操作本地文件。");
      await invoke<string>("local_file_action", {
        filePath,
        workspacePath: workspacePath ?? null,
        action,
      });
      onNotify?.(action === "reveal" ? "已打开文件所在位置" : "已用默认应用打开");
    } catch (error) {
      onNotify?.(String(error).replace(/^Error:\s*/, ""));
    }
  }

  return (
    <div className="message-file-citation-card" title={filePath}>
      <span className="message-file-citation-icon" aria-hidden="true">
        <Icon name="file" size={16} />
      </span>
      <div className="message-file-citation-info">
        <div className="message-file-citation-head">
          <LocalFileLink
            href={filePath}
            filePath={filePath}
            line={line}
            workspacePath={workspacePath}
            onOpenFile={onOpenFile}
            onNotify={onNotify}
          >
            {displayName}
          </LocalFileLink>
          {kindLabel && <span className="message-file-citation-badge">{kindLabel}</span>}
          {purposeLabel && <span className="message-file-citation-badge is-subtle">{purposeLabel}</span>}
        </div>
        {parentSummary && <div className="message-file-citation-path">{parentSummary}</div>}
      </div>
      <div className="message-file-citation-actions">
        <button
          type="button"
          className="message-file-citation-action"
          title="用默认应用打开"
          onClick={() => void runFileAction("open")}
        >
          <Icon name="external" size={13} />
          <span>打开</span>
        </button>
        <button
          type="button"
          className="message-file-citation-action"
          title="打开文件所在位置"
          onClick={() => void runFileAction("reveal")}
        >
          <Icon name="folder" size={13} />
          <span>定位</span>
        </button>
      </div>
    </div>
  );
}

function extractPlainText(node: unknown): string {
  if (typeof node === "string") return node;
  if (Array.isArray(node)) return node.map(extractPlainText).join("");
  if (isValidElement<{ children?: unknown }>(node)) return extractPlainText(node.props.children);
  return "";
}

function MarkdownCodeBlock({
  language,
  code,
  children,
  preProps,
  onNotify,
}: {
  language?: string;
  code: string;
  children: ReactNode;
  preProps: ComponentProps<"pre">;
  onNotify?: (message: string) => void;
}) {
  const { copied, copy } = useCopyToClipboard({
    onError: () => onNotify?.("复制失败，请选择文字后手动复制"),
  });
  const syncHighlightedHtml = highlightCodeSync(code, language);
  const [asyncHighlight, setAsyncHighlight] = useState<{
    code: string;
    language?: string;
    html: string;
  } | null>(null);

  useEffect(() => {
    if (syncHighlightedHtml !== null) return;
    let cancelled = false;
    void highlightCode(code, language).then(html => {
      if (!cancelled && html) {
        setAsyncHighlight({ code, language, html });
      }
    });
    return () => {
      cancelled = true;
    };
  }, [code, language, syncHighlightedHtml]);

  const highlightedHtml =
    syncHighlightedHtml ??
    (asyncHighlight && asyncHighlight.code === code && asyncHighlight.language === language
      ? asyncHighlight.html
      : null);

  return (
    <div className="message-code-block">
      <div className="message-code-header" data-copy-ignore="true">
        <span className="message-code-lang">{language || "code"}</span>
        <button
          type="button"
          className={`message-code-copy ${copied ? "is-copied" : ""}`}
          aria-label={copied ? "已复制代码" : "复制代码"}
          title={copied ? "已复制" : "复制代码"}
          onClick={() => void copy(code)}
        >
          <Icon name={copied ? "check" : "copy"} size={13} />
          <span>{copied ? "已复制" : "复制"}</span>
        </button>
      </div>
      {highlightedHtml ? (
        <div
          className="message-code-highlighted"
          dangerouslySetInnerHTML={{ __html: highlightedHtml }}
        />
      ) : (
        <pre {...preProps}>{children}</pre>
      )}
    </div>
  );
}

export default memo(function MessageBody({
  text,
  members,
  plainUser = false,
  hideDispatch = false,
  onOpenFile,
  workspacePath,
  onNotify,
}: {
  text: string;
  members?: string[];
  plainUser?: boolean;
  hideDispatch?: boolean;
  onOpenFile?: (path: string, line?: number) => void;
  workspacePath?: string;
  onNotify?: (message: string) => void;
}) {
  const registry = useAgents();
  const mentionAgents = members ? registry.filter(agent => members.includes(agent.id)) : registry;
  const userBlocks = useMemo(() => (plainUser ? parseUserMessage(text) : null), [plainUser, text]);
  const handleCopy = useCallback((event: ClipboardEvent<HTMLDivElement>) => {
    const markdown = serializeMarkdownSelection(event.currentTarget);
    if (!markdown) return;
    event.preventDefault();
    event.clipboardData.setData("text/plain", markdown);
  }, []);
  const components = useMemo<NonNullable<ComponentProps<typeof Markdown>["components"]>>(
    () => ({
      div: ({ node: _node, children, ...props }) => {
        const data = props as Record<string, unknown>;
        const citationMode = data["data-codex-file-citation"];
        if (citationMode === "pending-card") {
          return <div className="message-file-citation-card message-file-citation-pending">正在整理文件引用…</div>;
        }
        if (citationMode === "card" && typeof data["data-path"] === "string") {
          const lineRaw = typeof data["data-line"] === "string" ? Number(data["data-line"]) : undefined;
          return (
            <CodexFileCitationCard
              filePath={data["data-path"]}
              artifactKind={typeof data["data-artifact-kind"] === "string" ? data["data-artifact-kind"] : undefined}
              purpose={typeof data["data-purpose"] === "string" ? data["data-purpose"] : undefined}
              label={typeof data["data-label"] === "string" ? data["data-label"] : undefined}
              line={lineRaw && Number.isFinite(lineRaw) ? lineRaw : undefined}
              workspacePath={workspacePath}
              onOpenFile={onOpenFile}
              onNotify={onNotify}
            />
          );
        }
        return <div {...props}>{children}</div>;
      },
      span: ({ node: _node, children, ...props }) => {
        const data = props as Record<string, unknown>;
        const citationMode = data["data-codex-file-citation"];
        if (citationMode === "pending-inline") {
          return <span className="message-file-citation-pending">正在整理文件引用…</span>;
        }
        if (citationMode === "inline" && typeof data["data-path"] === "string") {
          const filePath = data["data-path"];
          const label = typeof data["data-label"] === "string" ? data["data-label"] : undefined;
          const lineRaw = typeof data["data-line"] === "string" ? Number(data["data-line"]) : undefined;
          return (
            <LocalFileLink
              href={filePath}
              filePath={filePath}
              line={lineRaw && Number.isFinite(lineRaw) ? lineRaw : undefined}
              workspacePath={workspacePath}
              onOpenFile={onOpenFile}
              onNotify={onNotify}
            >
              {label || citationFileName(filePath)}
            </LocalFileLink>
          );
        }
        return <span {...props}>{children}</span>;
      },
      table: ({ children }) => <div className="message-table" role="region" aria-label="消息表格" tabIndex={0}><table>{children}</table></div>,
      pre: ({ node: _node, children, ...props }) => {
        const child = Children.toArray(children)[0];
        if (isValidElement<{ className?: string; children?: unknown }>(child)) {
          const className = typeof child.props.className === "string" ? child.props.className : "";
          const classes = className.split(/\s+/).filter(Boolean);
          if (classes.includes("language-agentcrew-dispatch")) {
            const raw = extractPlainText(child.props.children);
            return <DispatchCards raw={raw} compact={hideDispatch} />;
          }
          const langClass = classes.find(token => token.startsWith("language-"));
          const language = langClass ? langClass.slice("language-".length) : undefined;
          const rawCode = extractPlainText(child.props.children).replace(/\n$/, "");
          return (
            <MarkdownCodeBlock language={language} code={rawCode} preProps={props} onNotify={onNotify}>
              {children}
            </MarkdownCodeBlock>
          );
        }
        const rawCode = extractPlainText(children).replace(/\n$/, "");
        return (
          <MarkdownCodeBlock code={rawCode} preProps={props} onNotify={onNotify}>
            {children}
          </MarkdownCodeBlock>
        );
      },
      a: ({ node: _node, href, children, onClick, ...props }) => {
        const parsed = href ? parseLocalFileLink(href, extractPlainText(children)) : null;
        if (parsed) {
          return <LocalFileLink {...props} href={href} filePath={parsed.path} line={parsed.line} workspacePath={workspacePath} onOpenFile={onOpenFile} onNotify={onNotify}>{children}</LocalFileLink>;
        }
        const isHttp = !!href && /^https?:\/\//i.test(href);
        return (
          <a
            {...props}
            href={href}
            target="_blank"
            rel="noopener noreferrer"
            onClick={event => {
              onClick?.(event);
              if (event.defaultPrevented || !isHttp || !desktop) return;
              event.preventDefault();
              void invoke("git_open_url", { url: href }).catch(cause => {
                onNotify?.(`无法打开链接：${String(cause)}`);
              });
            }}
          >
            {children}
          </a>
        );
      },
      img: ({ node: _node, src, alt, ...props }) => {
        const imageId = src?.match(localImage)?.[1];
        if (imageId) return <LocalImage id={imageId} alt={alt ?? "生成的图片"} command="image_read" />;
        const attachmentId = src?.match(localAttachment)?.[1];
        if (attachmentId) return <LocalImage id={attachmentId} alt={alt ?? "图片附件"} command="attachment_read" />;
        const localFilePath = src ? parseLocalImagePath(src) : null;
        if (localFilePath) {
          return <LocalFileImage filePath={localFilePath} workspacePath={workspacePath} alt={alt ?? "本地图片"} onOpenFile={onOpenFile} onNotify={onNotify} />;
        }
        return src ? <PreviewImage {...props} src={src} alt={alt} /> : <span>{alt ?? "图片不可用"}</span>;
      },
    }),
    [hideDispatch, onOpenFile, workspacePath, onNotify],
  );
  if (plainUser && userBlocks) {
    return (
      <div className="message-body">
        {userBlocks.map((block, blockIndex) => {
          if (block.type === "reply") {
            return <blockquote key={`reply-${blockIndex}`}><p>{block.text}</p></blockquote>;
          }
          if (block.type === "code") {
            return (
              <MarkdownCodeBlock
                key={`code-${blockIndex}`}
                language={block.language}
                code={block.code}
                preProps={{}}
                onNotify={onNotify}
              >
                <code className={block.language ? `language-${block.language}` : undefined}>{block.code}</code>
              </MarkdownCodeBlock>
            );
          }
          if (block.type === "images") {
            return (
              <div key={`images-${blockIndex}`} className="message-image-grid">
                {block.items.map((item, imageIndex) =>
                  item.type === "image"
                    ? <LocalImage key={imageIndex} id={item.id} alt={item.alt} command={item.command} />
                    : <PreviewImage key={imageIndex} src={item.src} alt={item.alt} />,
                )}
              </div>
            );
          }
          const tokens = tokenizeUserText(block.text, text, block.offset, mentionAgents);
          return (
            <p key={`text-${blockIndex}`}>
              {tokens.map((token, tokenIndex) => {
                if (token.type === "text") {
                  return <Fragment key={tokenIndex}>{token.value}</Fragment>;
                }
                if (token.type === "image") {
                  return <LocalImage key={tokenIndex} id={token.id} alt={token.alt} command={token.command} />;
                }
                if (token.type === "inline-image") {
                  return <PreviewImage key={tokenIndex} src={token.src} alt={token.alt} />;
                }
                if (token.type === "skill") {
                  return (
                    <span
                      key={tokenIndex}
                      className="message-skill"
                      data-skill={token.name}
                      title={`技能：${token.name}`}
                    >
                      {token.value}
                    </span>
                  );
                }
                return (
                  <span
                    key={tokenIndex}
                    className={`message-mention${token.self ? " message-mention-self" : ""}`}
                    title={token.title}
                  >
                    {token.value}
                  </span>
                );
              })}
            </p>
          );
        })}
      </div>
    );
  }
  return <div className="message-body" onCopy={handleCopy}><Markdown remarkPlugins={[[remarkGfm, { singleTilde: false }], remarkCjkFriendly, [remarkCjkFriendlyGfmStrikethrough, { singleTilde: false }], remarkCodexFileCitations, [remarkSkills, { source: text }], [remarkMentions, { agents: mentionAgents, source: text }]]} urlTransform={(url, key) => {
    if (key === "src" && (
      localImage.test(url)
      || localAttachment.test(url)
      || /^data:image\/(png|jpeg|webp|gif|bmp);base64,[A-Za-z0-9+/]+={0,2}$/.test(url)
      || /^file:\/\//i.test(url)
      || WINDOWS_DRIVE_RE.test(url)
    )) {
      return url;
    }
    if (key === "href" && (
      /^file:\/\//i.test(url)
      || WINDOWS_DRIVE_RE.test(url)
      || LINE_NUMBERED_FILE_RE.test(url)
    )) {
      return url;
    }
    return defaultUrlTransform(url);
  }} components={components}>{text}</Markdown></div>;
});
