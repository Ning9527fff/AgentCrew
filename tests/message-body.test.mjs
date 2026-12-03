import assert from "node:assert/strict";
import { after, test } from "node:test";
import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { createServer } from "vite";

const server = await createServer({ server: { middlewareMode: true, hmr: false }, optimizeDeps: { noDiscovery: true }, appType: "custom" });
after(() => server.close());
const { default: MessageBody, primeAttachmentPreview } = await server.ssrLoadModule("/src/features/chats/MessageBody.tsx");
const { default: ChatStage } = await server.ssrLoadModule("/src/features/chats/ChatStage.tsx");
const { default: TaskActivity } = await server.ssrLoadModule("/src/features/chats/TaskActivity.tsx");
const { formatReplyPreview } = await server.ssrLoadModule("/src/features/chats/replyPreview.ts");
const render = text => renderToStaticMarkup(createElement(MessageBody, { text }));

test("displays generated PNG data while rejecting other data URLs", () => {
  const png = "data:image/png;base64,iVBORw0KGgo=";
  assert.ok(render(`![生成的图片](${png})`).includes(`src="${png}"`));
  assert.doesNotMatch(render("![不安全](data:image/svg+xml;base64,PHN2Zz4=)"), /src="data:/);
  assert.doesNotMatch(render(`[链接](${png})`), /href="data:/);
});

test("renders images as accessible thumbnails that open a preview", () => {
  const html = render("![边牧](https://example.com/dog.png)");
  assert.match(html, /class="message-image-thumbnail"/);
  assert.match(html, /aria-label="放大图片：边牧"/);
  assert.match(html, /aria-haspopup="dialog"/);
  assert.match(html, /<img[^>]+src="https:\/\/example.com\/dog.png"/);
});

test("resolves local image references separately and rejects paths and link protocols", () => {
  const url = "ai-gent-image:00000000-0000-4000-8000-000000000001";
  assert.match(render(`![边牧](${url})`), /正在读取图片/);
  assert.doesNotMatch(render(`![边牧](${url})`), /src="ai-gent-image:/);
  assert.doesNotMatch(render(`[链接](${url})`), /href="ai-gent-image:/);
  assert.doesNotMatch(render("![图片](ai-gent-image:../../auth.json)"), /正在读取图片|src="ai-gent-image:/);
});

test("loads local workspace, absolute, file:// and Windows paths through local image reader", () => {
  for (const src of [
    "direction-a-login.png",
    "./previews/workbench.png",
    "/Users/demo/project/detail.png",
    "file:///Users/demo/project/detail%20view.png",
    "C:/Users/demo/project/detail.png",
  ]) {
    const html = render(`![效果图](${src})`);
    assert.match(html, /正在读取图片/, src);
    assert.doesNotMatch(html, /<img\b/, src);
  }
});

test("renders Windows drive, file:///C:/ and line-numbered file links as LocalFileLink", () => {
  for (const [href, expectedTitle] of [
    ["D:\\work\\repo\\doc\\方案.md", "查看文件：D:\\work\\repo\\doc\\方案.md"],
    ["C:/Users/demo/project/README.md:42", "查看文件：C:/Users/demo/project/README.md:42"],
    ["file:///C:/Users/demo/doc/%E6%96%B9%E6%A1%88.md", "查看文件：C:/Users/demo/doc/方案.md"],
    ["FILE://localhost/D:/repo/app.ts#L18", "查看文件：D:/repo/app.ts:18"],
    ["README.md:12", "查看文件：README.md:12"],
  ]) {
    const html = render(`[打开方案](${href})`);
    assert.match(html, /class="message-file-link"/, href);
    assert.ok(html.includes(expectedTitle), `${href} -> ${html}`);
  }
});

test("renders the review table with inline code and aligned cells", () => {
  const html = render("核对结论：实现符合要求\n\n| 要求 | 结果 | 依据 |\n| --- | :---: | --- |\n| 初始显示 0 | ✅ | 第 62 行 `<output>` 内容为 0 |\n| 加一 | ✅ | `update(count + 1)` |");
  assert.match(html, /class="message-table"[^>]*tabindex="0"/);
  assert.match(html, /<thead><tr><th>要求<\/th>/);
  assert.match(html, /<td style="text-align:center">✅<\/td>/);
  assert.match(html, /<code>&lt;output&gt;<\/code>/);
  assert.equal((html.match(/<tbody><tr>|<\/tr><tr>/g) ?? []).length, 2);
});

test("renders headings, nested lists, tasks, quotes, links and fenced code", () => {
  const html = render("## 标题\n\n**加粗** *斜体* ~~删除~~\n\n1. 第一项\n   - 子项\n\n- [x] 完成\n\n> 引用\n\n[文档](https://example.com)\n\n````html\n<output>0</output>\n```\n````");
  for (const fragment of ["<h2>标题</h2>", "<strong>加粗</strong>", "<em>斜体</em>", "<del>删除</del>", "<ol>", "<ul>", 'type="checkbox"', 'checked=""', "<blockquote>", 'target="_blank"', 'rel="noopener noreferrer"', '<code class="language-html">&lt;output&gt;0&lt;/output&gt;\n```']) assert.ok(html.includes(fragment), fragment);
});

test("keeps raw HTML inert and rejects executable links", () => {
  const html = render('<script>alert(1)</script>\n\n<img src=x onerror=alert(1)>\n\n[点击](javascript:alert%281%29)');
  assert.doesNotMatch(html, /<script|<img|href="javascript:/);
  assert.match(html, /&lt;script&gt;/);
});

test("keeps plain text line breaks and renders an unfinished streamed code block", () => {
  assert.match(render("第一行\n第二行"), /<p>第一行\n第二行<\/p>/);
  assert.match(render("```ts\nconst value = 1;"), /<pre><code class="language-ts">const value = 1;\n<\/code><\/pre>/);
});

test("folds progress across tools and preserves speaker and status boundaries", () => {
  globalThis.localStorage = { getItem: () => null };
  try {
    const messages = [
      { role: "assistant", agent: "codex", text: "第一段" },
      { role: "tool", text: "工具结果" },
      { role: "assistant", agent: "codex", text: "第二段" },
      { role: "assistant", agent: "deepseek", text: "另一个成员" },
      { role: "system", text: "状态边界" },
      { role: "assistant", agent: "deepseek", text: "状态后回复" },
      { role: "user", text: "新问题" },
      { role: "assistant", agent: "deepseek", text: "新回复" },
    ].map((message, index) => ({ ...message, id: String(index), created_at: null }));
    const html = renderToStaticMarkup(createElement(ChatStage, {
      scope: { projectId: null, groupId: null }, scopeKey: "markdown-test", title: "测试",
      snapshot: { session: null, messages, approvals: [] }, probe: null, model: "", connecting: false,
      collaborationModels: { codex: "", deepseek: "" },
    }));
    assert.equal((html.match(/class="message-body"/g) ?? []).length, 5);
    assert.match(html, /<p>第二段<\/p>/);
    assert.doesNotMatch(html, /第一段/);
    assert.match(html, /aria-expanded="false"/);
    assert.doesNotMatch(html, /工具结果/);
    assert.equal(messages[0].text, "第一段");
  } finally {
    delete globalThis.localStorage;
  }
});


test("highlights agent mentions and uses orange styling for the current user", () => {
  const html = render("@Codex 请复核。@DeepSeek 请检查。@你 请确认。@我 @用户 @user");
  assert.equal((html.match(/class="message-mention"/g) ?? []).length, 2);
  assert.equal((html.match(/class="message-mention message-mention-self"/g) ?? []).length, 4);
  assert.match(html, /title="Codex · 智能体">@Codex<\/span>/);
  assert.match(html, /title="当前用户">@你<\/span>/);
});

test("keeps quoted mentions, code, links, emails, unknown names and escaped text plain", () => {
  for (const text of ['> @Codex 请检查', '`@Codex`', '```\n@Codex\n```', '“**@Codex** 请复核”', '"@你"', '[ @Codex ](https://example.com)', 'name@Codex.com', '@Unknown @CodexExtra @Codex-foo', String.raw`\@Codex`]) {
    assert.doesNotMatch(render(text), /class="message-mention/, text);
  }
  assert.match(render('“历史提及 @Codex” **@DeepSeek** 请检查'), /class="message-mention"[^>]*>@DeepSeek/);
});

test("only decorates members of the current conversation", () => {
  const html = renderToStaticMarkup(createElement(MessageBody, { text: "@Codex @DeepSeek @你", members: ["codex"] }));
  assert.equal((html.match(/class="message-mention"/g) ?? []).length, 1);
  assert.match(html, /<\/span> @DeepSeek /);
});

test("renders agentcrew-dispatch blocks as visible handoff cards", () => {
  const html = render("先出方案。\n```agentcrew-dispatch\n{\"to\":\"codex\",\"instruction\":\"修改 UsageDashboard.tsx 为折线图\",\"return_to_sender\":true}\n```");
  assert.match(html, /class="message-dispatch-card"/);
  assert.match(html, /@Codex/);
  assert.match(html, /派发任务/);
  assert.match(html, /完成后回传验收/);
  assert.match(html, /修改 UsageDashboard\.tsx 为折线图/);
});

test("renders multiple newline-separated JSON objects inside one agentcrew-dispatch block", () => {
  const html = render([
    "第 1 轮开始。",
    "```agentcrew-dispatch",
    '{"to":"codex","instruction":"正方立论：死守 1+1=2","return_to_sender":true}',
    '{"to":"gemini","instruction":"反方立论：死守 1+1=3","return_to_sender":true}',
    "```",
  ].join("\n"));
  assert.doesNotMatch(html, /正在整理派发指令/);
  assert.equal((html.match(/class="message-dispatch-card"/g) ?? []).length, 2);
  assert.match(html, /@Codex/);
  assert.match(html, /正方立论：死守 1\+1=2/);
  assert.match(html, /@gemini/i);
  assert.match(html, /反方立论：死守 1\+1=3/);
});

test("does not treat single tildes as strikethrough in Markdown mode", () => {
  const html = render("nangua@kocotree:~$ docker inspect app\nnangua@kocotree:~$\n\n~~真实删除线~~");
  assert.doesNotMatch(html, /<del>[^<]*docker inspect/);
  assert.ok(html.includes("<del>真实删除线</del>"), html);
});

test("renders CJK emphasis and strikethrough adjacent to full-width punctuation", () => {
  const html = render([
    "**对，这次没有修改 PG 建表或迁移脚本，也没有执行 SQL。**改的是读写数据库的代码，复用现有 `api_send_requests` 等表。",
    "",
    "所以，**没改数据库结构，仍然需要验证数据库读写逻辑。**目前也可以先只做编译检查。",
    "",
    "这是*斜体内容。*紧跟文字，以及~~旧方案（已废弃）。~~新方案。",
  ].join("\n"));
  assert.ok(html.includes("<strong>对，这次没有修改 PG 建表或迁移脚本，也没有执行 SQL。</strong>改的是读写数据库的代码"), html);
  assert.ok(html.includes("所以，<strong>没改数据库结构，仍然需要验证数据库读写逻辑。</strong>目前也可以先只做编译检查。"), html);
  assert.ok(html.includes("这是<em>斜体内容。</em>紧跟文字"), html);
  assert.ok(html.includes("<del>旧方案（已废弃）。</del>新方案。"), html);
  assert.doesNotMatch(html, /\*\*|~~/);
});

test("renders user messages as plain text while preserving reply quotes, attachments, mentions, skills and fenced code", () => {
  const renderUser = (text, props = {}) =>
    renderToStaticMarkup(createElement(MessageBody, { text, plainUser: true, ...props }));

  const shellPrompt = [
    "nangua@kocotree:~$ docker logs \\",
    "> --since '2026-11-30T09:35:00+08:00' \\",
    "> --until '2026-11-30T10:10:00+08:00'",
    "# comment",
    "*not italic* ~~not del~~",
    "nangua@kocotree:~$",
  ].join("\n");
  const shellHtml = renderUser(shellPrompt);
  assert.doesNotMatch(shellHtml, /<blockquote>|<h1>|<em>|<del>/);
  assert.ok(shellHtml.includes("&gt; --since &#x27;2026-11-30T09:35:00+08:00&#x27;"));
  assert.ok(shellHtml.includes("# comment"));

  const attachmentId = "00000000-0000-4000-8000-000000000009";
  const richUser = [
    "> 回复 Codex：检查一下日志",
    "",
    "@Codex 用 /review 看这段：",
    "```bash",
    "echo ok",
    "```",
    `![shot.png](ai-gent-attachment:${attachmentId})`,
  ].join("\n");
  const richHtml = renderUser(richUser);
  assert.match(richHtml, /<blockquote><p>回复 Codex：检查一下日志<\/p><\/blockquote>/);
  assert.match(richHtml, /class="message-mention"[^>]*>@Codex<\/span>/);
  assert.match(richHtml, /class="message-skill"[^>]*>\/review<\/span>/);
  assert.match(richHtml, /class="message-code-block"/);
  assert.match(richHtml, /正在读取图片/);
});

test("renders optimistic inline data-URL images in plainUser mode and hands off primed attachment previews without loading flash", () => {
  const renderUser = text => renderToStaticMarkup(createElement(MessageBody, { text, plainUser: true }));
  const png = "data:image/png;base64,iVBORw0KGgo=";
  const optimisticHtml = renderUser(`请查看以下图片：\n\n![shot.png](${png})`);
  assert.match(optimisticHtml, /class="message-image-thumbnail"/);
  assert.ok(optimisticHtml.includes(`src="${png}"`), optimisticHtml);
  assert.doesNotMatch(optimisticHtml, /!\[shot\.png\]/);

  const unsafeHtml = renderUser("![bad](data:image/svg+xml;base64,PHN2Zz4=)");
  assert.doesNotMatch(unsafeHtml, /<img/);

  const primedId = "00000000-0000-4000-8000-0000000000aa";
  primeAttachmentPreview(primedId, png);
  const handoffHtml = renderUser(`请查看以下图片：\n\n![shot.png](ai-gent-attachment:${primedId})`);
  assert.ok(handoffHtml.includes(`src="${png}"`), handoffHtml);
  assert.doesNotMatch(handoffHtml, /正在读取图片/);
});

test("renders standalone :codex-file-citation directives as artifact cards and inline citations as LocalFileLink", () => {
  const path = "/Users/nangua/Desktop/李妍/outputs/20261201_工序单价管理/服装工序单价管理_第四版.xlsx";
  const standalone = [
    "已生成新版，原文件未改动。",
    "",
    `:codex-file-citation{path="${path}" artifact_kind="workbook" purpose="output"}`,
    "",
    "- 工序单价总库：已导入",
  ].join("\n");
  const cardHtml = render(standalone);
  assert.match(cardHtml, /class="message-file-citation-list"/);
  assert.match(cardHtml, /class="message-file-citation-card"/);
  assert.match(cardHtml, /服装工序单价管理_第四版\.xlsx/);
  assert.match(cardHtml, />表格</);
  assert.match(cardHtml, />输出产物</);
  assert.match(cardHtml, /class="message-file-link"/);
  assert.doesNotMatch(cardHtml, /:codex-file-citation/);
  assert.doesNotMatch(cardHtml, /<p><div class="message-file-citation/);

  const inlineHtml = render(`已生成 :codex-file-citation{path="${path}" artifact_kind="workbook" purpose="output"}，请查收。`);
  assert.match(inlineHtml, /<p>已生成 <a[^>]+class="message-file-link"[^>]*>服装工序单价管理_第四版\.xlsx<\/a>，请查收。<\/p>/);
  assert.doesNotMatch(inlineHtml, /class="message-file-citation-card"/);
  assert.doesNotMatch(inlineHtml, /:codex-file-citation/);

  const streamingHtml = render(`已生成：\n\n:codex-file-citation{path="${path}" artifact_kind="work`);
  assert.match(streamingHtml, /message-file-citation-pending/);
  assert.doesNotMatch(streamingHtml, /:codex-file-citation/);

  const fencedHtml = render(`\`\`\`markdown\n:codex-file-citation{path="${path}"}\n\`\`\``);
  assert.match(fencedHtml, /:codex-file-citation/);
  assert.doesNotMatch(fencedHtml, /message-file-citation-card/);

  const preview = formatReplyPreview(standalone);
  assert.ok(preview.includes("[文件: 服装工序单价管理_第四版.xlsx]"), preview);
  assert.doesNotMatch(preview, /:codex-file-citation/);
});

test("groups consecutive standalone user message images into a single horizontal image grid", () => {
  const renderUser = text => renderToStaticMarkup(createElement(MessageBody, { text, plainUser: true }));
  const png1 = "data:image/png;base64,iVBORw0KGgo=";
  const png2 = "data:image/png;base64,R0lGODlhAQABAIAAAAAAAP///yH5BAEAAAAALAAAAAABAAEAAAIBRAA7";
  const html = renderUser(`你看这两张表：\n\n![表1](${png1})\n\n![表2](${png2})`);
  assert.match(html, /<p>你看这两张表：<\/p><div class="message-image-grid">/);
  assert.equal((html.match(/class="message-image-grid"/g) ?? []).length, 1);
  assert.equal((html.match(/class="message-image-thumbnail"/g) ?? []).length, 2);
});

test("TaskActivity expands live worklog during active turns and collapses when completed", () => {
  const activity = [
    { id: "m1", role: "tool", text: "命令：ls -la\n状态：completed\n退出码：0\n耗时：12ms\nREADME.md", createdAt: "2026-12-02T00:00:00Z" },
  ];
  const activeHtml = renderToStaticMarkup(createElement(TaskActivity, {
    block: {
      id: "turn-live",
      active: true,
      activity,
      startedAt: "2026-12-02T00:00:00Z",
      endedAt: null,
    },
  }));
  assert.match(activeHtml, /aria-expanded="true"/);
  assert.match(activeHtml, /class="task-activity-items worklog-timeline is-live-scroll"/);
  assert.match(activeHtml, /ls -la/);

  const settledHtml = renderToStaticMarkup(createElement(TaskActivity, {
    block: {
      id: "turn-done",
      active: false,
      activity,
      startedAt: "2026-12-02T00:00:00Z",
      endedAt: "2026-12-02T00:00:10Z",
    },
  }));
  assert.match(settledHtml, /aria-expanded="false"/);
  assert.doesNotMatch(settledHtml, /worklog-timeline/);
  assert.match(settledHtml, /1 次命令/);
});
