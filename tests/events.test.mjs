import { after, test } from "node:test";
import assert from "node:assert/strict";
import { createServer } from "vite";

const server = await createServer({
  configFile: false,
  server: { middlewareMode: true, hmr: false, watch: { ignored: ["**/src-tauri/**"] } },
  optimizeDeps: { noDiscovery: true },
  appType: "custom",
});
after(() => server.close());

const { applyStreamDeltas, mergeSnapshotWithLiveStream } = await server.ssrLoadModule("/src/features/chats/events.ts");

test("ignores deltas for other conversations without cloning snapshot", () => {
  const snap = {
    conversation_id: "conv-1",
    session: { thread_id: "t1", status: "running", model: "m", error: null },
    messages: [],
    approvals: [],
  };
  const next = applyStreamDeltas(snap, [
    { conversation_id: "conv-2", item_id: "m1", role: "assistant", mode: "append", text: "hi" },
  ]);
  assert.equal(next, snap);
});

test("appends streaming chunks and replaces final item in place", () => {
  const snap = {
    conversation_id: "conv-1",
    session: { thread_id: "t1", status: "running", model: "m", error: null },
    messages: [{ id: "u1", role: "user", text: "hello", created_at: "2026-11-24T00:00:00Z" }],
    approvals: [],
  };
  const afterAppend = applyStreamDeltas(snap, [
    { conversation_id: "conv-1", item_id: "r1", role: "thinking", agent: "codex", mode: "append", text: "先思考" },
    { conversation_id: "conv-1", item_id: "m1", role: "assistant", agent: "codex", mode: "append", text: "你" },
    { conversation_id: "conv-1", item_id: "m1", role: "assistant", agent: "codex", mode: "append", text: "好" },
  ]);
  assert.equal(afterAppend.messages.length, 3);
  assert.equal(afterAppend.messages[1].role, "thinking");
  assert.equal(afterAppend.messages[1].text, "先思考");
  assert.equal(afterAppend.messages[2].text, "你好");

  const afterReplace = applyStreamDeltas(afterAppend, [
    { conversation_id: "conv-1", item_id: "m1", role: "assistant", agent: "codex", mode: "replace", text: "你好！" },
  ]);
  assert.equal(afterReplace.messages.length, 3);
  assert.equal(afterReplace.messages[2].text, "你好！");
});

test("mergeSnapshotWithLiveStream preserves ahead streaming text when sync snapshot lags", () => {
  const livePrev = {
    conversation_id: "conv-1",
    session: { thread_id: "t1", status: "running", model: "m", error: null },
    messages: [
      { id: "u1", role: "user", text: "hello", created_at: "2026-11-27T00:00:00Z" },
      { id: "a1", role: "assistant", agent: "codex", text: "这是一段已经流式到达前端的较长内容", created_at: "2026-11-27T00:00:01Z" },
      { id: "t2", role: "thinking", agent: "codex", text: "刚启动的新思考块", created_at: "2026-11-27T00:00:02Z" },
    ],
    approvals: [],
  };
  const laggingIncoming = {
    conversation_id: "conv-1",
    session: { thread_id: "t1", status: "running", model: "m", error: null },
    messages: [
      { id: "u1", role: "user", text: "hello", created_at: "2026-11-27T00:00:00Z" },
      { id: "a1", role: "assistant", agent: "codex", text: "这是一段已经流式", created_at: "2026-11-27T00:00:01Z" },
    ],
    approvals: [],
  };
  const merged = mergeSnapshotWithLiveStream(livePrev, laggingIncoming);
  assert.equal(merged.messages.length, 3);
  assert.equal(merged.messages[1].text, "这是一段已经流式到达前端的较长内容");
  assert.equal(merged.messages[2].id, "t2");

  // Once the turn finishes, incoming snapshot is authoritative.
  const finishedIncoming = {
    ...laggingIncoming,
    session: { thread_id: "t1", status: "completed", model: "m", error: null },
  };
  const finalSnap = mergeSnapshotWithLiveStream(livePrev, finishedIncoming);
  assert.equal(finalSnap, finishedIncoming);
});

test("first delta of a new message with end_chars does not trigger resync and updates live_seq", () => {
  const snap = {
    conversation_id: "conv-1",
    session: { thread_id: "t1", status: "running", model: "m", error: null },
    messages: [],
    approvals: [],
  };
  const next = applyStreamDeltas(
    snap,
    [{ conversation_id: "conv-1", item_id: "m1", role: "assistant", agent: "codex", mode: "append", text: "你好", end_chars: 2 }],
    10,
  );
  assert.equal(next.messages.length, 1);
  assert.equal(next.messages[0].text, "你好");
  assert.equal(next.live_seq?.m1, 10);
  assert.equal(Boolean(next.needs_resync), false);
});

test("duplicate append delta with end_chars already covered does not change text or live_seq", () => {
  const snap = {
    conversation_id: "conv-1",
    session: { thread_id: "t1", status: "running", model: "m", error: null },
    messages: [{ id: "m1", role: "assistant", agent: "codex", text: "你好世界", created_at: "2026-12-03T00:00:00Z" }],
    approvals: [],
    live_seq: { m1: 5 },
  };
  const next = applyStreamDeltas(
    snap,
    [{ conversation_id: "conv-1", item_id: "m1", role: "assistant", agent: "codex", mode: "append", text: "世界", end_chars: 4 }],
    12,
  );
  assert.equal(next, snap);
  assert.equal(next.messages[0].text, "你好世界");
  assert.equal(next.live_seq?.m1, 5);
});

test("partial overlap appends only missing suffix and handles CJK and emoji code points", () => {
  const snap = {
    conversation_id: "conv-1",
    session: { thread_id: "t1", status: "running", model: "m", error: null },
    messages: [{ id: "m1", role: "assistant", agent: "claude", text: "你好🚀", created_at: "2026-12-03T00:00:00Z" }],
    approvals: [],
  };
  // "你好🚀" has 3 Unicode code points; incoming "🚀世界🎉" has 4 code points, end_chars = 6 -> start = 2, overlap = 1 ("🚀")
  const overlapped = applyStreamDeltas(
    snap,
    [{ conversation_id: "conv-1", item_id: "m1", role: "assistant", agent: "claude", mode: "append", text: "🚀世界🎉", end_chars: 6 }],
    21,
  );
  assert.equal(overlapped.messages[0].text, "你好🚀世界🎉");
  assert.equal(overlapped.live_seq?.m1, 21);
  assert.equal(Boolean(overlapped.needs_resync), false);

  // Subsequent normal append with emoji
  const continued = applyStreamDeltas(
    overlapped,
    [{ conversation_id: "conv-1", item_id: "m1", role: "assistant", agent: "claude", mode: "append", text: "👍!", end_chars: 8 }],
    22,
  );
  assert.equal(continued.messages[0].text, "你好🚀世界🎉👍!");
  assert.equal(continued.live_seq?.m1, 22);
  assert.equal(Boolean(continued.needs_resync), false);
});

test("missing prefix triggers needs_resync without appending text or updating live_seq", () => {
  const snap = {
    conversation_id: "conv-1",
    session: { thread_id: "t1", status: "running", model: "m", error: null },
    messages: [{ id: "m1", role: "assistant", agent: "gemini", text: "ab", created_at: "2026-12-03T00:00:00Z" }],
    approvals: [],
    live_seq: { m1: 3 },
  };
  // cur = 2, delta = "ef" (len 2), end_chars = 6 -> start = 4 > cur
  const gapped = applyStreamDeltas(
    snap,
    [{ conversation_id: "conv-1", item_id: "m1", role: "assistant", agent: "gemini", mode: "append", text: "ef", end_chars: 6 }],
    9,
  );
  assert.equal(gapped.messages[0].text, "ab");
  assert.equal(gapped.live_seq?.m1, 3);
  assert.equal(gapped.needs_resync, true);

  // Non-existent item with start > 0 also triggers needs_resync without creating a broken message
  const emptySnap = {
    conversation_id: "conv-1",
    session: { thread_id: "t1", status: "running", model: "m", error: null },
    messages: [],
    approvals: [],
  };
  const missingItem = applyStreamDeltas(
    emptySnap,
    [{ conversation_id: "conv-1", item_id: "m2", role: "assistant", agent: "gemini", mode: "append", text: "tail", end_chars: 10 }],
    15,
  );
  assert.equal(missingItem.messages.length, 0);
  assert.equal(missingItem.live_seq, undefined);
  assert.equal(missingItem.needs_resync, true);
});

test("mergeSnapshotWithLiveStream uses event_seq watermark for replace and completed turns", () => {
  const base = {
    conversation_id: "conv-1",
    session: { thread_id: "t1", status: "running", model: "m", error: null },
    messages: [
      { id: "m1", role: "assistant", agent: "gemini", text: "旧文本", created_at: "2026-12-03T00:00:00Z" },
    ],
    approvals: [],
  };
  // Replace mode produces shorter non-prefix text at seq = 20, plus a brand new item at seq = 21.
  const livePrev = applyStreamDeltas(
    base,
    [
      { conversation_id: "conv-1", item_id: "m1", role: "assistant", agent: "gemini", mode: "replace", text: "修正后" },
      { conversation_id: "conv-1", item_id: "m2", role: "assistant", agent: "gemini", mode: "append", text: "新回复", end_chars: 3 },
    ],
    20,
  );

  // Incoming snapshot has event_seq = 18 (< 20) and turn is ALREADY completed -> must STILL preserve live stream!
  const staleCompletedIncoming = {
    conversation_id: "conv-1",
    event_seq: 18,
    session: { thread_id: "t1", status: "completed", model: "m", error: null },
    messages: [
      { id: "m1", role: "assistant", agent: "gemini", text: "旧文本", created_at: "2026-12-03T00:00:00Z" },
    ],
    approvals: [],
  };
  const merged = mergeSnapshotWithLiveStream(livePrev, staleCompletedIncoming);
  assert.equal(merged.messages.length, 2);
  assert.equal(merged.messages[0].text, "修正后");
  assert.equal(merged.messages[1].id, "m2");
  assert.equal(merged.messages[1].text, "新回复");
  assert.equal(merged.live_seq?.m1, 20);
  assert.equal(merged.live_seq?.m2, 20);

  // Once a newer snapshot arrives with event_seq = 20 (>= live_seq), snapshot wins and live_seq is pruned.
  const freshIncoming = {
    conversation_id: "conv-1",
    event_seq: 20,
    session: { thread_id: "t1", status: "completed", model: "m", error: null },
    messages: [
      { id: "m1", role: "assistant", agent: "gemini", text: "最终落库文本", created_at: "2026-12-03T00:00:00Z" },
      { id: "m2", role: "assistant", agent: "gemini", text: "新回复最终版", created_at: "2026-12-03T00:00:01Z" },
    ],
    approvals: [],
  };
  const converged = mergeSnapshotWithLiveStream(merged, freshIncoming);
  assert.equal(converged, freshIncoming);
  assert.equal(converged.messages[0].text, "最终落库文本");
  assert.equal(converged.live_seq, undefined);
});
