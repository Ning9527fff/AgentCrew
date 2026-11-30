import assert from "node:assert/strict";
import { after, test } from "node:test";
import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { createServer } from "vite";

const server = await createServer({ server: { middlewareMode: true, hmr: false }, optimizeDeps: { noDiscovery: true }, appType: "custom" });
after(() => server.close());

const { buildTimelineTurns } = await server.ssrLoadModule("/src/features/chats/turn-timeline.ts");
const { default: ChatStage } = await server.ssrLoadModule("/src/features/chats/ChatStage.tsx");

function block(overrides) {
  return {
    id: "m1",
    role: "user",
    text: "",
    created_at: "2026-11-30T14:24:00+08:00",
    activity: [],
    active: false,
    ...overrides,
  };
}

test("builds private chat turns with cleaned prompt and Markdown preview", () => {
  const turns = buildTimelineTurns(
    [
      block({ id: "u1", role: "user", text: "怎么有显示不全的？只读" }),
      block({ id: "a1", role: "assistant", agent: "codex", text: "截图里 **加粗** 没有渲染，是因为 CommonMark 规范。" }),
      block({ id: "u2", role: "user", text: "> 回复 Codex：关于加粗\n\n就是这个没有渲染。帮我解决一下。" }),
      block({ id: "a2", role: "assistant", agent: "codex", text: "已修复中文全角标点紧邻 `**`/`*`/`~~` 时 Markdown 不渲染的问题。" }),
    ],
    { formatClock: () => "14:24" },
  );

  assert.equal(turns.length, 2);
  assert.equal(turns[0].index, 1);
  assert.equal(turns[0].total, 2);
  assert.equal(turns[0].prompt, "怎么有显示不全的？只读");
  assert.equal(turns[0].preview, "截图里 加粗 没有渲染，是因为 CommonMark 规范。");
  assert.equal(turns[1].index, 2);
  assert.equal(turns[1].prompt, "就是这个没有渲染。帮我解决一下。");
  assert.ok(turns[1].preview.includes("已修复中文全角标点紧邻"));
  assert.equal(turns[1].timestamp, "14:24");
});

test("aggregates multiple group member replies under a single user prompt turn", () => {
  const names = { codex: "Codex", deepseek: "DeepSeek" };
  const turns = buildTimelineTurns(
    [
      block({ id: "u1", role: "user", text: "一起评审一下数据库方案" }),
      block({ id: "a1", role: "assistant", agent: "codex", text: "Codex：表结构字段齐全。" }),
      block({ id: "a2", role: "assistant", agent: "deepseek", text: "DeepSeek：建议补充复合索引。" }),
      block({ id: "u2", role: "user", text: "按这个修改吧" }),
      block({ id: "a3", role: "assistant", agent: "codex", text: "", active: true }),
    ],
    {
      isGroup: true,
      resolveAgentName: id => names[id] ?? id ?? "",
      formatClock: () => "15:10",
    },
  );

  assert.equal(turns.length, 2);
  assert.equal(turns[0].replyCount, 2);
  assert.deepEqual(turns[0].replyAgents, ["Codex", "DeepSeek"]);
  assert.equal(turns[0].preview, "DeepSeek：建议补充复合索引。");
  assert.equal(turns[1].replyCount, 1);
  assert.equal(turns[1].active, true);
  assert.equal(turns[1].preview, "正在生成回复…");
});

test("ChatStage renders left turn timeline only when there are at least 2 user turns", () => {
  globalThis.localStorage = { getItem: () => null };
  try {
    const baseProps = {
      scope: { projectId: null, groupId: null },
      scopeKey: "timeline-test",
      title: "测试",
      probe: null,
      model: "",
      connecting: false,
      collaborationModels: { codex: "" },
    };

    const oneTurnHtml = renderToStaticMarkup(createElement(ChatStage, {
      ...baseProps,
      snapshot: {
        session: null,
        approvals: [],
        messages: [
          { id: "u1", role: "user", text: "第一问", created_at: null },
          { id: "a1", role: "assistant", agent: "codex", text: "第一答", created_at: null },
        ],
      },
    }));
    assert.doesNotMatch(oneTurnHtml, /class="turn-timeline"/);

    const twoTurnsHtml = renderToStaticMarkup(createElement(ChatStage, {
      ...baseProps,
      snapshot: {
        session: null,
        approvals: [],
        messages: [
          { id: "u1", role: "user", text: "第一问", created_at: null },
          { id: "a1", role: "assistant", agent: "codex", text: "第一答", created_at: null },
          { id: "u2", role: "user", text: "第二问", created_at: null },
          { id: "a2", role: "assistant", agent: "codex", text: "第二答", created_at: null },
        ],
      },
    }));
    assert.match(twoTurnsHtml, /class="turn-timeline"/);
    assert.equal((twoTurnsHtml.match(/class="turn-timeline-dot(?=["\s])/g) ?? []).length, 2);
    assert.match(twoTurnsHtml, /data-turn-id="u1"/);
    assert.match(twoTurnsHtml, /data-turn-id="u2"/);
  } finally {
    delete globalThis.localStorage;
  }
});
