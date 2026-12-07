import { after, test } from "node:test";
import assert from "node:assert/strict";
import { createServer } from "vite";

const server = await createServer({ configFile: false, server: { middlewareMode: true, hmr: false, watch: { ignored: ["**/src-tauri/**"] } }, optimizeDeps: { noDiscovery: true }, appType: "custom" });
after(() => server.close());
const { subscribeNotificationActivation } = await server.ssrLoadModule("/src/features/chats/notificationActivation.ts");
const tick = () => new Promise(resolve => setImmediate(resolve));

function backend(initial = null) {
  let pending = initial;
  let callback;
  let removed = false;
  return {
    transport: {
      listen: async fn => { callback = fn; return () => { removed = true; }; },
      take: async () => { const result = pending; pending = null; return result; },
    },
    click(id) { pending = { conversation_id: id }; callback(); },
    get removed() { return removed; },
  };
}

test("opens a cold-start click after subscribing, and does not open it twice", async () => {
  const b = backend({ conversation_id: "saved" });
  const opened = [];
  const errors = [];
  const stop = subscribeNotificationActivation(async a => opened.push(a.conversation_id), e => errors.push(e), b.transport);
  await tick();
  assert.deepEqual(opened, ["saved"]);
  b.click("next");
  await tick();
  assert.deepEqual(opened, ["saved", "next"]);
  assert.deepEqual(errors, []);
  stop();
  assert.equal(b.removed, true);
});

test("serializes slow navigation so the newest click wins", async () => {
  const b = backend();
  const opened = [];
  let release;
  const gate = new Promise(resolve => { release = resolve; });
  const stop = subscribeNotificationActivation(async a => {
    if (a.conversation_id === "slow") await gate;
    opened.push(a.conversation_id);
  }, assert.fail, b.transport);
  await tick();
  b.click("slow");
  await tick();
  b.click("new");
  await tick();
  assert.deepEqual(opened, []);
  release();
  await tick();
  assert.deepEqual(opened, ["slow", "new"]);
  stop();
});

test("a missing session error does not break later notification clicks", async () => {
  const b = backend();
  const opened = [];
  const errors = [];
  const stop = subscribeNotificationActivation(async a => {
    if (a.conversation_id === "deleted") throw new Error("missing");
    opened.push(a.conversation_id);
  }, e => errors.push(e.message), b.transport);
  await tick();
  b.click("deleted");
  await tick();
  b.click("exists");
  await tick();
  assert.deepEqual(errors, ["missing"]);
  assert.deepEqual(opened, ["exists"]);
  stop();
});

test("cleanup before listen resolves preserves pending activation for remount", async () => {
  let attach;
  let takes = 0;
  let removed = false;
  const stop = subscribeNotificationActivation(assert.fail, assert.fail, {
    listen: () => new Promise(resolve => { attach = resolve; }),
    take: async () => { takes++; return { conversation_id: "saved" }; },
  });
  stop();
  attach(() => { removed = true; });
  await tick();
  assert.equal(removed, true);
  assert.equal(takes, 0);
});
