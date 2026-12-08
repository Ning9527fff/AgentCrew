import assert from "node:assert/strict";
import { after, test } from "node:test";
import { createServer } from "vite";

const server = await createServer({ server: { middlewareMode: true, hmr: false }, appType: "custom" });
after(() => server.close());
const { holdModelsUntilSnapshotLoaded } = await server.ssrLoadModule("/src/features/chats/modelDefaults.ts");

test("群聊快照未加载时清空待发送模型，避免把默认模型当成上一次请求的模型", () => {
  const held = holdModelsUntilSnapshotLoaded({ claude: "opus", codex: "gpt-5" }, false);
  assert.deepEqual(held, { claude: "", codex: "" });
});

test("快照加载后原样返回各成员模型", () => {
  const models = { claude: "opus", codex: "gpt-5" };
  assert.equal(holdModelsUntilSnapshotLoaded(models, true), models);
});
