import assert from "node:assert/strict";
import { after, test } from "node:test";
import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { createServer } from "vite";

const server = await createServer({ server: { middlewareMode: true, hmr: false }, optimizeDeps: { noDiscovery: true }, appType: "custom" });
after(() => server.close());
const { deleteSkillTokenAtCursor, insertSkill, requestedSkills, skillCommandSpans, skillPrefix } = await server.ssrLoadModule("/src/features/chats/skills.ts");
const { default: MessageBody } = await server.ssrLoadModule("/src/features/chats/MessageBody.tsx");
const render = text => renderToStaticMarkup(createElement(MessageBody, { text }));

test("parses skill commands before and after body text and mentions", () => {
  assert.deepEqual(skillCommandSpans("/lovart-api"), [{ start: 0, end: 11, name: "lovart-api" }]);
  assert.deepEqual(skillCommandSpans("/lovart-api /lark-doc 帮我查"), [
    { start: 0, end: 11, name: "lovart-api" },
    { start: 12, end: 21, name: "lark-doc" },
  ]);
  assert.deepEqual(skillCommandSpans("@Claude /lovart-api 帮我查"), [
    { start: 8, end: 19, name: "lovart-api" },
  ]);
  assert.deepEqual(requestedSkills("@Gemini /lovart-api /lovart-api 测试"), ["lovart-api"]);
  assert.deepEqual(skillCommandSpans("/Users/nangua/Documents/file.ts"), []);
  assert.deepEqual(skillCommandSpans("帮我看看 /lovart-api"), [{ start: 5, end: 16, name: "lovart-api" }]);
  assert.deepEqual(requestedSkills("先用 /lovart-api 生成，再用，/lark-doc 整理\n@Gemini /lovart-api 检查"), ["lovart-api", "lark-doc"]);
  assert.equal(skillPrefix("@Claude /lov")?.[1], "lov");
});

test("opens skill suggestions after body text, punctuation and newlines", () => {
  for (const prefix of ["", "帮我看看 ", "@Claude 帮我看看 ", "正文\n", "请用，", "接下来（"]) {
    assert.equal(skillPrefix(`${prefix}/`)?.[1], "", prefix);
    assert.equal(skillPrefix(`${prefix}/lov`)?.[1], "lov", prefix);
  }
  assert.equal(skillPrefix("帮我用 /lovart-api 生成图片"), null);
  assert.deepEqual(requestedSkills("请用（/lovart-api），再用 /lark-doc。"), ["lovart-api", "lark-doc"]);
});

test("keeps paths, URLs and escaped slashes out of skill commands", () => {
  for (const text of [
    "/Users/nangua/Documents/file.ts", "查看 /Users/nangua/file.ts", "查看 ./lark-doc",
    "查看 ../lark-doc", "查看 ~/lark-doc", "查看 src/lark-doc", "查看 https://example.com/lark-doc",
    "查看 https://example.com/", "查看 C:/Users/lark-doc", "查看 \\/lark-doc",
  ]) {
    assert.equal(skillPrefix(text), null, text);
    assert.deepEqual(requestedSkills(text), [], text);
  }
});

test("does not invoke skills in code, quotations or Markdown links", () => {
  for (const literal of [
    "示例 ` /lark-doc `", "示例 `` ` /lark-doc ``", "```text\n/lark-doc\n```",
    "~~~\n/lark-doc\n~~~", "> /lark-doc", "    /lark-doc", "\t/lark-doc",
    "[使用 /lark-doc](https://example.com)", "[文档](/lark-doc)", "![使用 /lark-doc](/image.png)",
    "> 引用说明\n继续引用 /lark-doc", "[使用 /lark-doc][doc]\n\n[doc]: https://example.com",
  ]) {
    assert.deepEqual(requestedSkills(literal), [], literal);
    assert.deepEqual(requestedSkills(`${literal}\n\n实际使用 /lovart-api`), ["lovart-api"], literal);
  }
  for (const prefix of ["示例 ` /", "示例 `` /la", "```text\n/", "~~~\n/la", "> /", "    /la"]) {
    assert.equal(skillPrefix(prefix), null, prefix);
  }
  assert.equal(skillPrefix("> 引用说明\n继续引用 /la"), null);
  assert.equal(skillPrefix("> 引用说明\n\n实际使用 /la")?.[1], "la");
  assert.deepEqual(requestedSkills("> 引用说明\n# 标题\n实际使用 /lark-doc"), ["lark-doc"]);
  assert.deepEqual(requestedSkills("> 引用说明\n- 实际使用 /lark-doc"), ["lark-doc"]);
});

test("selects a skill at the caret without losing surrounding body text", () => {
  const text = "@Claude 请用 /lov 帮我生成图片";
  const cursor = text.indexOf(" 帮我");
  const next = insertSkill(text, cursor, cursor, "lovart-api");
  assert.deepEqual(next, {
    text: "@Claude 请用 /lovart-api  帮我生成图片",
    cursor: "@Claude 请用 /lovart-api ".length,
  });
  assert.deepEqual(requestedSkills(next.text), ["lovart-api"]);
  assert.deepEqual(insertSkill("正文\n/", 4, 4, "lark-doc"), { text: "正文\n/lark-doc ", cursor: 13 });
  assert.equal(insertSkill("正文没有斜杠", 6, 6, "lark-doc"), null);
});

test("deletes whole skill token on Backspace at token end or trailing space", () => {
  assert.deepEqual(deleteSkillTokenAtCursor("/lovart-api 帮我查", 12, 12), {
    text: "帮我查",
    cursor: 0,
  });
  assert.deepEqual(deleteSkillTokenAtCursor("/lovart-api", 11, 11), {
    text: "",
    cursor: 0,
  });
  assert.deepEqual(deleteSkillTokenAtCursor("@Codex /lovart-api ", 19, 19), {
    text: "@Codex ",
    cursor: 7,
  });
  assert.equal(deleteSkillTokenAtCursor("/lovart-api 帮我查", 5, 5), null);
  const text = "先检查 /lark-doc 再整理";
  for (const cursor of ["先检查 /lark-doc".length, "先检查 /lark-doc ".length]) {
    assert.deepEqual(deleteSkillTokenAtCursor(text, cursor, cursor), { text: "先检查 再整理", cursor: 4 });
  }
  assert.equal(deleteSkillTokenAtCursor(text, 4, 13), null);
});

test("renders leading skill commands as styled badges alongside mentions in MessageBody", () => {
  const html = render("@Codex /lovart-api 帮我核对");
  assert.match(html, /class="message-mention"[^>]*>@Codex<\/span>/);
  assert.match(html, /class="message-skill"[^>]*data-skill="lovart-api"[^>]*>\/lovart-api<\/span>/);

  const plainPath = render("/Users/nangua/foo.ts");
  assert.doesNotMatch(plainPath, /message-skill/);
});

test("renders inline skill badges alongside mentions while leaving code and paths plain", () => {
  const html = render("@Codex 请用 /lovart-api 生成图片，再用 /lark-doc 整理");
  assert.match(html, /class="message-mention"[^>]*>@Codex<\/span>/);
  assert.match(html, /data-skill="lovart-api"/);
  assert.match(html, /data-skill="lark-doc"/);
  for (const text of ["查看 /Users/nangua/foo.ts", "示例 ` /lark-doc `", "> /lark-doc", "[文档](/lark-doc)"]) {
    assert.doesNotMatch(render(text), /message-skill/, text);
  }
});
