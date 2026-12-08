import { after, test } from "node:test";
import assert from "node:assert/strict";
import { createServer } from "vite";
const server = await createServer({ configFile: false, server: { middlewareMode: true, hmr: false, watch: { ignored: ["**/src-tauri/**"] } }, optimizeDeps: { noDiscovery: true }, appType: "custom" });
after(() => server.close());
const { isImeKeyEvent } = await server.ssrLoadModule("/src/features/chats/ime.ts");

test("treats isComposing keydown as IME", () => {
  assert.equal(isImeKeyEvent({ isComposing: true, keyCode: 13 }), true);
});

test("treats WebKit post-compositionend Enter (isComposing false, keyCode 229) as IME", () => {
  assert.equal(isImeKeyEvent({ isComposing: false, keyCode: 229 }), true);
});

test("a plain Enter is not IME", () => {
  assert.equal(isImeKeyEvent({ isComposing: false, keyCode: 13 }), false);
});
