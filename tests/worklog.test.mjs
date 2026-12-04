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

const { parseWorkLogItem, collapseWorkLogItems, groupWorkLogTimeline } = await server.ssrLoadModule(
  "/src/features/chats/worklog.ts",
);

const toolMessage = (id, payload, agent = "claude") => ({
  id,
  role: "tool",
  text: JSON.stringify(payload),
  created_at: "2026-12-03T12:00:00Z",
  agent,
});

test("parses Claude tool_use payloads for core tools, MCP, and unknown tools", () => {
  const bash = parseWorkLogItem(
    toolMessage("t-bash", {
      tool: "Bash",
      input: { command: "git status\ngit diff", description: "检查仓库状态" },
    }),
    false,
    false,
  );
  assert.equal(bash.kind, "command");
  assert.equal(bash.title, "git status");
  assert.equal(bash.subtitle, "检查仓库状态");
  assert.equal(bash.status, "succeeded");
  assert.match(bash.body ?? "", /^输入：\n/);

  const read = parseWorkLogItem(
    toolMessage("t-read", {
      tool: "Read",
      input: { file_path: "/Users/nangua/repo/src/features/chats/worklog.ts", offset: 42 },
    }),
    false,
    false,
  );
  assert.equal(read.kind, "file_read");
  assert.equal(read.action, "读取");
  assert.equal(read.title, "src/features/chats/worklog.ts");
  assert.equal(read.fullPath, "/Users/nangua/repo/src/features/chats/worklog.ts");
  assert.equal(read.subtitle, "L42");

  const edit = parseWorkLogItem(
    toolMessage("t-edit", {
      tool: "Edit",
      input: {
        file_path: "/Users/nangua/repo/src/app.ts",
        old_string: "const a = 1;",
        new_string: "const a = 2;\nconst b = 3;\nconst c = 4;",
      },
    }),
    false,
    false,
  );
  assert.equal(edit.kind, "file_change");
  assert.equal(edit.action, "修改");
  assert.equal(edit.title, "src/app.ts");
  assert.equal(edit.additions, 3);
  assert.equal(edit.deletions, 1);
  assert.equal(edit.diffs?.length, 1);
  assert.equal(edit.diffs?.[0].additions, 3);
  assert.equal(edit.diffs?.[0].deletions, 1);

  const grep = parseWorkLogItem(
    toolMessage("t-grep", {
      tool: "Grep",
      input: { pattern: "parseGeminiUpdate", path: "/Users/nangua/repo/src/features/chats" },
    }),
    false,
    false,
  );
  assert.equal(grep.kind, "search");
  assert.equal(grep.action, "搜索");
  assert.equal(grep.title, "parseGeminiUpdate");
  assert.equal(grep.subtitle, "src/features/chats");

  const todo = parseWorkLogItem(
    toolMessage("t-todo", {
      tool: "TodoWrite",
      input: {
        todos: [
          { content: "排查问题", status: "completed" },
          { content: "补充测试", status: "in_progress" },
        ],
      },
    }),
    false,
    false,
  );
  assert.equal(todo.kind, "plan");
  assert.equal(todo.title, "执行计划");
  assert.equal(todo.subtitle, "1/2 已完成");
  assert.equal(todo.status, "neutral");
  assert.equal(todo.plan?.length, 2);

  const mcp = parseWorkLogItem(
    toolMessage("t-mcp", {
      tool: "mcp__github__create_issue",
      input: { title: "bug" },
    }),
    false,
    false,
  );
  assert.equal(mcp.kind, "tool");
  assert.equal(mcp.title, "github · create_issue");

  const unknown = parseWorkLogItem(
    toolMessage("t-custom", {
      tool: "CustomTool",
      input: { foo: "bar" },
    }),
    false,
    false,
  );
  assert.equal(unknown.kind, "tool");
  assert.equal(unknown.title, "CustomTool");
  assert.match(unknown.subtitle ?? "", /foo/);
});

test("handles Claude tool_result status, output body, and empty input safely", () => {
  const failed = parseWorkLogItem(
    toolMessage("t-fail", {
      tool: "Bash",
      input: { command: "npm test" },
      result: "AssertionError: expected 1 to equal 2",
      is_error: true,
    }),
    true,
    true,
  );
  assert.equal(failed.status, "failed");
  assert.match(failed.body ?? "", /输出：\nAssertionError/);

  const running = parseWorkLogItem(
    toolMessage("t-run", {
      tool: "Bash",
      input: { command: "cargo test" },
    }),
    true,
    true,
  );
  assert.equal(running.status, "running");

  const finishedMidTurn = parseWorkLogItem(
    toolMessage("t-done", {
      tool: "Bash",
      input: { command: "cargo test" },
      result: "ok",
      is_error: false,
    }),
    true,
    true,
  );
  assert.equal(finishedMidTurn.status, "succeeded");
  assert.match(finishedMidTurn.body ?? "", /输出：\nok/);

  const emptyInput = parseWorkLogItem(
    toolMessage("t-empty", {
      tool: "Read",
      input: {},
    }),
    false,
    false,
  );
  assert.equal(emptyInput.kind, "file_read");
  assert.equal(emptyInput.title, "Read");
});

test("preserves Gemini ACP JSON parsing behavior", () => {
  const gemini = parseWorkLogItem(
    toolMessage(
      "g-read",
      {
        title: "Read src/main.ts",
        kind: "read",
        status: "completed",
        locations: [{ path: "/Users/nangua/repo/src/main.ts", line: 10 }],
      },
      "gemini",
    ),
    false,
    false,
  );
  assert.equal(gemini.kind, "file_read");
  assert.equal(gemini.action, "读取");
  assert.equal(gemini.title, "src/main.ts");
  assert.equal(gemini.subtitle, "L10");
  assert.equal(gemini.status, "succeeded");
});

test("groups adjacent completed read-only exploration items while keeping notes, edits, failures, and running steps visible", () => {
  const mk = (id, kind, overrides = {}) => ({
    id,
    kind,
    title: id,
    status: "succeeded",
    createdAt: "2026-12-03T12:00:00Z",
    ...overrides,
  });

  const collapsed = collapseWorkLogItems([
    mk("n1", "note", { status: "neutral", body: "先检查差异" }),
    mk("c1", "command"),
    mk("r1", "file_read", { title: "src/a.ts" }),
    mk("r2", "file_read", { title: "src/a.ts" }),
    mk("s1", "search"),
    mk("n2", "note", { status: "neutral", body: "准备修改文件" }),
    mk("r3", "file_read", { title: "src/b.ts" }),
    mk("e1", "file_change"),
    mk("c2", "command"),
    mk("c3", "command", { status: "failed", exitCode: 1 }),
    mk("c4", "command"),
    mk("c5", "command"),
    mk("c6", "command", { status: "running" }),
  ]);

  const entries = groupWorkLogTimeline(collapsed);

  // Expected sequence:
  // 0: note n1
  // 1: group (c1 + r1/r2 merged count=2 + s1) -> "读取 2 个文件、1 次搜索、执行 1 次命令"
  // 2: note n2
  // 3: single file_read r3 (not grouped because length === 1)
  // 4: file_change e1
  // 5: single command c2 (not grouped because c3 failed)
  // 6: failed command c3
  // 7: group (c4 + c5) -> "执行 2 次命令"
  // 8: running command c6
  assert.equal(entries.length, 9);
  assert.equal(entries[0].type, "item");
  assert.equal(entries[0].item.id, "n1");

  assert.equal(entries[1].type, "group");
  assert.equal(entries[1].id, "group:c1");
  assert.equal(entries[1].reads, 2);
  assert.equal(entries[1].searches, 1);
  assert.equal(entries[1].commands, 1);
  assert.equal(entries[1].summary, "读取 2 个文件、1 次搜索、执行 1 次命令");
  assert.equal(entries[1].items.length, 3);

  assert.equal(entries[2].type, "item");
  assert.equal(entries[2].item.id, "n2");

  assert.equal(entries[3].type, "item");
  assert.equal(entries[3].item.id, "r3");

  assert.equal(entries[4].type, "item");
  assert.equal(entries[4].item.id, "e1");

  assert.equal(entries[5].type, "item");
  assert.equal(entries[5].item.id, "c2");

  assert.equal(entries[6].type, "item");
  assert.equal(entries[6].item.id, "c3");

  assert.equal(entries[7].type, "group");
  assert.equal(entries[7].id, "group:c4");
  assert.equal(entries[7].summary, "执行 2 次命令");

  assert.equal(entries[8].type, "item");
  assert.equal(entries[8].item.id, "c6");
});
