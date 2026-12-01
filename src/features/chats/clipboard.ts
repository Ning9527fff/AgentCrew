import { useCallback, useEffect, useRef, useState } from "react";

/**
 * Copy plain text to the system clipboard with a DOM execCommand fallback
 * for WebView contexts where navigator.clipboard may be unavailable or denied.
 */
export async function copyTextToClipboard(text: string): Promise<boolean> {
  if (typeof navigator !== "undefined" && navigator.clipboard?.writeText) {
    try {
      await navigator.clipboard.writeText(text);
      return true;
    } catch {
      // Fall through to legacy execCommand fallback
    }
  }

  if (typeof document === "undefined") return false;
  const textarea = document.createElement("textarea");
  textarea.value = text;
  textarea.setAttribute("readonly", "");
  textarea.style.position = "fixed";
  textarea.style.top = "-9999px";
  textarea.style.left = "-9999px";
  textarea.style.opacity = "0";
  document.body.appendChild(textarea);

  const selection = document.getSelection();
  const savedRanges: Range[] = [];
  if (selection) {
    for (let i = 0; i < selection.rangeCount; i++) {
      savedRanges.push(selection.getRangeAt(i).cloneRange());
    }
  }

  let ok = false;
  try {
    textarea.focus({ preventScroll: true });
    textarea.select();
    textarea.setSelectionRange(0, text.length);
    ok = document.execCommand("copy");
  } catch {
    ok = false;
  } finally {
    document.body.removeChild(textarea);
    if (selection) {
      selection.removeAllRanges();
      for (const range of savedRanges) {
        try {
          selection.addRange(range);
        } catch {
          // Ignore invalid restored range
        }
      }
    }
  }
  return ok;
}

export function useCopyToClipboard(options?: {
  timeoutMs?: number;
  onSuccess?: () => void;
  onError?: () => void;
}) {
  const timeoutMs = options?.timeoutMs ?? 1800;
  const [copied, setCopied] = useState(false);
  const timerRef = useRef<number | null>(null);
  const onSuccessRef = useRef(options?.onSuccess);
  const onErrorRef = useRef(options?.onError);
  onSuccessRef.current = options?.onSuccess;
  onErrorRef.current = options?.onError;

  useEffect(() => {
    return () => {
      if (timerRef.current !== null) window.clearTimeout(timerRef.current);
    };
  }, []);

  const copy = useCallback(async (text: string) => {
    const ok = await copyTextToClipboard(text);
    if (ok) {
      setCopied(true);
      if (timerRef.current !== null) window.clearTimeout(timerRef.current);
      timerRef.current = window.setTimeout(() => {
        setCopied(false);
        timerRef.current = null;
      }, timeoutMs);
      onSuccessRef.current?.();
      return true;
    }
    onErrorRef.current?.();
    return false;
  }, [timeoutMs]);

  return { copied, copy };
}

function serializePlainNode(node: Node, listDepth = 0): string {
  if (node.nodeType === Node.TEXT_NODE) {
    return node.textContent ?? "";
  }
  if (node.nodeType !== Node.ELEMENT_NODE) return "";

  const el = node as HTMLElement;
  if (el.dataset.copyIgnore === "true") return "";

  const tag = el.tagName.toLowerCase();
  if (tag === "br") return "\n";
  if (tag === "hr") return "\n";

  if (tag === "pre") {
    const codeEl = el.querySelector("code");
    const raw = (codeEl?.textContent ?? el.textContent ?? "").replace(/\n$/, "");
    return raw ? `\n${raw}\n\n` : "";
  }

  if (tag === "code") {
    return el.textContent ?? "";
  }

  if (/^h[1-6]$/.test(tag) || tag === "p" || tag === "blockquote") {
    const inner = serializePlainChildren(el, listDepth).trim();
    return inner ? `${inner}\n\n` : "";
  }

  if (tag === "ul" || tag === "ol") {
    const lines: string[] = [];
    el.childNodes.forEach(child => {
      if (child.nodeType !== Node.ELEMENT_NODE) return;
      const item = child as HTMLElement;
      if (item.tagName.toLowerCase() !== "li") return;
      const content = serializePlainChildren(item, listDepth + 1).trim();
      if (content) {
        const indent = "  ".repeat(listDepth);
        lines.push(`${indent}${content}`);
      }
    });
    return lines.length ? `${lines.join("\n")}\n\n` : "";
  }

  if (tag === "table") {
    const rows: string[] = [];
    el.querySelectorAll("tr").forEach(tr => {
      const cells: string[] = [];
      tr.querySelectorAll("th, td").forEach(cell => {
        cells.push(serializePlainChildren(cell, listDepth).trim().replace(/\n+/g, " "));
      });
      if (cells.length) rows.push(cells.join("\t"));
    });
    return rows.length ? `${rows.join("\n")}\n\n` : "";
  }

  return serializePlainChildren(el, listDepth);
}

function serializePlainChildren(node: Node, listDepth = 0): string {
  let out = "";
  node.childNodes.forEach(child => {
    out += serializePlainNode(child, listDepth);
  });
  return out;
}

/**
 * Serialize a user text selection inside a rendered markdown container into clean plain text
 * ONLY when the selection spans UI chrome marked with data-copy-ignore="true" (such as code
 * block headers/copy buttons). Otherwise returns null so the browser handles normal native
 * plain-text copying without injecting Markdown syntax markers like `**` or fenced backticks.
 */
export function serializeMarkdownSelection(container: HTMLElement): string | null {
  const selection = window.getSelection();
  if (!selection || selection.isCollapsed || selection.rangeCount === 0) return null;
  const range = selection.getRangeAt(0);
  if (!container.contains(range.commonAncestorContainer)) return null;

  // If the entire selection is inside a single <code>/<pre>, let native plain-text copy handle it.
  const ancestorEl =
    range.commonAncestorContainer.nodeType === Node.ELEMENT_NODE
      ? (range.commonAncestorContainer as HTMLElement)
      : range.commonAncestorContainer.parentElement;
  if (ancestorEl?.closest("pre")) {
    return null;
  }

  const fragment = range.cloneContents();
  const wrapper = document.createElement("div");
  wrapper.appendChild(fragment);

  // Strip UI chrome (like code block headers/copy buttons) from the cloned selection.
  const ignored = wrapper.querySelectorAll("[data-copy-ignore='true']");
  if (ignored.length === 0) return null;
  ignored.forEach(node => node.remove());

  const serialized = serializePlainChildren(wrapper)
    .replace(/\n{3,}/g, "\n\n")
    .trim();
  return serialized || null;
}
