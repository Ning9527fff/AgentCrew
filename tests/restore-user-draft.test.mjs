import { after, test } from "node:test";
import assert from "node:assert/strict";
import { createServer } from "vite";
const server = await createServer({ configFile: false, server: { middlewareMode: true, hmr: false, watch: { ignored: ["**/src-tauri/**"] } }, optimizeDeps: { noDiscovery: true }, appType: "custom" });
after(() => server.close());
const { restoreUserDraft } = await server.ssrLoadModule("/src/features/chats/user-message.ts");

test("restores plain text unchanged", () => {
  assert.deepEqual(restoreUserDraft("帮我修复滚动\n第二行"), { text: "帮我修复滚动\n第二行", reply: null, droppedAttachments: false });
});

test("restores the quoted reply into a separate reply field", () => {
  const out = restoreUserDraft("> 回复 Claude Code：上一条结论\n\n继续往下做");
  assert.equal(out.text, "继续往下做");
  assert.deepEqual(out.reply, { author: "Claude Code", text: "上一条结论" });
});

test("drops image and attachment markers and reports it", () => {
  const out = restoreUserDraft("看这个\n\n![a.png](ai-gent-attachment:0f8fad5b-d9cb-469f-a165-70867728950e)\n\n附件：notes.txt（1.2 KB）");
  assert.equal(out.text, "看这个");
  assert.equal(out.droppedAttachments, true);
});

test("keeps text that merely mentions an attachment", () => {
  const out = restoreUserDraft("请读附件：说明书里的内容");
  assert.equal(out.text, "请读附件：说明书里的内容");
  assert.equal(out.droppedAttachments, false);
});
