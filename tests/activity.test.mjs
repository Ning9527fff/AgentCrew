import { after, test } from "node:test";
import assert from "node:assert/strict";
import { createServer } from "vite";
import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
const server = await createServer({ configFile: false, server: { middlewareMode: true, hmr: false, watch: { ignored: ["**/src-tauri/**"] } }, optimizeDeps: { noDiscovery: true }, appType: "custom" });
after(() => server.close());
const { replyBlocks, elapsed } = await server.ssrLoadModule("/src/features/chats/activity.ts");
const { default: TaskActivity } = await server.ssrLoadModule("/src/features/chats/TaskActivity.tsx");
const message = (id, role, text, seconds, agent = "codex") => ({ id, role, text, created_at: `2026-11-19T10:${String(Math.floor(seconds / 60)).padStart(2, "0")}:${String(seconds % 60).padStart(2, "0")}Z`, agent });
const snapshot = messages => ({ session: { status: "completed" }, messages, approvals: [] });

test("retains progress, separates the final answer, and uses the persisted end time", () => {
  const messages = [message("u", "user", "修复滚动", 0), message("s", "task_start", "running", 2), message("p", "assistant", "检查图片", 3), message("c", "tool", "命令：npm test\n状态：completed", 30), message("f", "assistant", "修复完成", 120), message("e", "task_end", "completed", 145)];
  const block = replyBlocks(snapshot(messages), "codex")[1];
  assert.equal(block.text, "修复完成");
  assert.deepEqual(block.activity.map(m => m.id), ["p", "c"]);
  assert.equal(elapsed(block.startedAt, block.endedAt, Date.now()), "2 分 23 秒");
  const html = renderToStaticMarkup(createElement(TaskActivity, { block }));
  assert.match(html, /用时 2分23秒/);
  assert.match(html, /1 次命令/);
  assert.match(html, /aria-expanded="false"/);
  assert.doesNotMatch(html, /检查图片/);
  assert.equal(messages[2].text, "检查图片");
});

test("shows live progress header before the first output and does not reuse a previous answer", () => {
  const s = snapshot([message("s", "task_start", "running", 0)]);
  s.session.status = "running";
  const block = replyBlocks(s, "codex")[0];
  assert.equal(block.active, true);
  assert.equal(block.text, "");
  const html = renderToStaticMarkup(createElement(TaskActivity, { block }));
  assert.match(html, /is-active/);
  assert.match(html, /正在思考/);
  assert.match(html, /aria-expanded="false"/);
});

test("keeps interleaved group members in their own task records", () => {
  const s = snapshot([message("cs", "task_start", "running", 0), message("ds", "task_start", "running", 1, "deepseek"), message("cp", "assistant", "检查代码", 2), message("dp", "assistant", "检查设计", 3, "deepseek"), message("ct", "tool", "命令：test", 4), message("cf", "assistant", "代码完成", 5), message("ce", "task_end", "completed", 6)]);
  s.sessions = { codex: { status: "completed" }, deepseek: { status: "running" } };
  const blocks = replyBlocks(s, "codex");
  assert.equal(blocks.length, 2);
  assert.equal(blocks[0].text, "代码完成");
  assert.equal(blocks[0].active, false);
  assert.equal(blocks[1].active, true);
  assert.equal(blocks[1].text, "检查设计");
  assert.deepEqual(blocks[1].activity, []);
});

test("omits empty worklog for plain legacy replies and handles missing and UTC timestamps", () => {
  const block = replyBlocks(snapshot([message("u", "user", "问题", 0), message("a", "assistant", "回复", 30)]), "codex")[1];
  assert.equal(renderToStaticMarkup(createElement(TaskActivity, { block })), "");
  assert.equal(elapsed("2026-11-19 10:00:00", "2026-11-19T10:01:02Z", 0), "1 分 2 秒");
  assert.equal(elapsed(null, null, 0), "耗时未知");
});


test("keeps generated images visible beside the final reply", () => {
  const block = replyBlocks(snapshot([message("u", "user", "生成图片", 0), message("t", "tool", "命令：draw", 1), message("i", "assistant", "![图片](ai-gent-image:example)", 2), message("a", "assistant", "完成", 3)]), "codex")[1];
  assert.match(block.text, /!\[图片\]/);
  assert.match(block.text, /完成/);
});

for (const outcome of ["cancelled", "failed", "interrupted"]) {
  test(`keeps previously visible progress in the reply after a turn is ${outcome}`, () => {
    const messages = [
      message("s", "task_start", "running", 0),
      message("p1", "assistant", "正在检查采购数据", 1),
      message("t1", "tool", "命令：check\n状态：completed", 2),
      message("p2", "assistant", "已检查采购数据，开始重新入库", 3),
      message("t2", "tool", "命令：import\n状态：inProgress", 4),
    ];
    const live = replyBlocks({ ...snapshot(messages), session: { status: "running" } }, "codex")[0];
    const liveHtml = renderToStaticMarkup(createElement(TaskActivity, { block: live }));
    assert.match(liveHtml, /正在检查采购数据/);
    assert.match(liveHtml, /已检查采购数据，开始重新入库/);

    const stopped = { ...snapshot([...messages, message("e", "task_end", outcome, 63)]), session: { status: outcome } };
    // Rebuilding from the saved snapshot must retain the text after a reload too.
    for (const saved of [stopped, JSON.parse(JSON.stringify(stopped))]) {
      const block = replyBlocks(saved, "codex")[0];
      assert.equal(block.active, false);
      assert.equal(block.outcome, outcome);
      assert.equal(block.text, "正在检查采购数据\n\n已检查采购数据，开始重新入库");
      assert.deepEqual(block.activity.map(m => m.id), ["t1", "t2"]);
      const html = renderToStaticMarkup(createElement(TaskActivity, { block }));
      assert.match(html, /用时 1分3秒/);
      assert.match(html, /aria-expanded="false"/);
      assert.doesNotMatch(html, /正在检查采购数据|已检查采购数据/);
    }
  });
}

test("keeps earlier progress and a partial streamed reply on cancellation without duplicating either", () => {
  const block = replyBlocks(snapshot([
    message("s", "task_start", "running", 0),
    message("p", "assistant", "开始核对", 1),
    message("t", "tool", "命令：check\n状态：completed", 2),
    message("a", "assistant", "目前已完成前两项，第三项", 3),
    message("e", "task_end", "cancelled", 4),
  ]), "codex")[0];
  assert.equal(block.text, "开始核对\n\n目前已完成前两项，第三项");
  assert.deepEqual(block.activity.map(m => m.id), ["t"]);
});

test("splits active reply block around a mid-turn steer message so post-steer output renders after it", () => {
  const liveMessages = [
    message("u1", "user", "帮我选跨境平台", 0),
    message("s1", "task_start", "running", 1),
    message("t1", "tool", "联网搜索：跨境平台\n状态：completed", 10),
    message("a1", "assistant", "你们准备投入多少试错资金？", 30),
    message("steer-1", "user", "3万之内吧。", 60),
    message("a2", "assistant", "3万元以内，我会优先选国内少量备货。", 75),
  ];
  const liveBlocks = replyBlocks({ ...snapshot(liveMessages), session: { status: "running" } }, "codex");
  assert.deepEqual(liveBlocks.map(b => [b.role, b.text, b.active]), [
    ["user", "帮我选跨境平台", false],
    ["assistant", "你们准备投入多少试错资金？", false],
    ["user", "3万之内吧。", false],
    ["assistant", "3万元以内，我会优先选国内少量备货。", true],
  ]);
  assert.deepEqual(liveBlocks[1].activity.map(m => m.id), ["t1"]);

  const doneMessages = [
    ...liveMessages,
    message("t2", "tool", "联网搜索：Shopee 速卖通\n状态：completed", 80),
    message("a3", "assistant", "最终建议优先试水 Shopee。", 95),
    message("e1", "task_end", "completed", 100),
  ];
  const doneBlocks = replyBlocks(snapshot(doneMessages), "codex");
  assert.deepEqual(doneBlocks.map(b => [b.role, b.text, b.active]), [
    ["user", "帮我选跨境平台", false],
    ["assistant", "你们准备投入多少试错资金？", false],
    ["user", "3万之内吧。", false],
    ["assistant", "最终建议优先试水 Shopee。", false],
  ]);
  assert.equal(doneBlocks[3].outcome, "completed");
  assert.deepEqual(doneBlocks[3].activity.map(m => m.id), ["a2", "t2"]);
});

test("places live continuation indicator after steer and omits empty steer ghost blocks", () => {
  const waitingMessages = [
    message("s1", "task_start", "running", 0),
    message("a1", "assistant", "先确认预算范围", 5),
    message("steer-1", "user", "3万以内", 10),
  ];
  const waitingBlocks = replyBlocks({ ...snapshot(waitingMessages), session: { status: "running" } }, "codex");
  assert.deepEqual(waitingBlocks.map(b => [b.role, b.text, b.active]), [
    ["assistant", "先确认预算范围", false],
    ["user", "3万以内", false],
    ["assistant", "", true],
  ]);

  const emptyBeforeSteer = [
    message("s1", "task_start", "running", 0),
    message("steer-1", "user", "换个方向", 2),
    message("a1", "assistant", "好的，改看新方向", 5),
    message("e1", "task_end", "completed", 6),
  ];
  assert.deepEqual(
    replyBlocks(snapshot(emptyBeforeSteer), "codex").map(b => [b.role, b.text]),
    [
      ["user", "换个方向"],
      ["assistant", "好的，改看新方向"],
    ],
  );

  const emptyAfterSteer = [
    message("s1", "task_start", "running", 0),
    message("a1", "assistant", "先确认预算范围", 5),
    message("steer-1", "user", "3万以内", 10),
    message("e1", "task_end", "completed", 11),
  ];
  assert.deepEqual(
    replyBlocks(snapshot(emptyAfterSteer), "codex").map(b => [b.role, b.text]),
    [
      ["assistant", "先确认预算范围"],
      ["user", "3万以内"],
    ],
  );
});
