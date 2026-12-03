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

const { parseWorkLogItem } = await server.ssrLoadModule("/src/features/chats/worklog.ts");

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
