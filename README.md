<div align="center">

<img src="src-tauri/icons/128x128@2x.png" alt="AgentCrew" width="80" height="80" />

# AgentCrew

**面向开发者的本地多 AI Agent 协作桌面工作台**

把本机安装的 **Codex、Claude Code、Gemini、DeepSeek** 以及自定义 **OpenAI 兼容 API 成员**汇聚到同一个桌面界面中，在一个工作台内完成独立私聊、多 Agent 群聊并行分工、实时工作日志追踪、Git Diff 审阅、本地知识库检索与 Token 配额监控。

[![Latest Release](https://img.shields.io/github/v/release/Sun-0102/AgentCrew?style=flat-square&color=4f46e5)](https://github.com/Sun-0102/AgentCrew/releases/latest)
[![Platform](https://img.shields.io/badge/platform-macOS%20%7C%20Windows-1e293b?style=flat-square)](https://github.com/Sun-0102/AgentCrew/releases)
[![Stack](https://img.shields.io/badge/built%20with-Tauri%202%20%C2%B7%20Rust%20%C2%B7%20React-0f172a?style=flat-square)](#本地开发与构建)
[![License](https://img.shields.io/github/license/Sun-0102/AgentCrew?style=flat-square&color=10b981)](LICENSE)

[下载安装](#下载安装与快速上手) · [Agent 接入教程](#agent-安装登录与接入教程) · [界面与特性](#核心特性与界面一览) · [演示视频](#演示视频) · [支持的 Agent](#支持的-agent-与扩展性) · [本地开发](#本地开发与构建) · [文档导航](#文档导航)

<br />

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/assets/hero-dark.png" />
  <source media="(prefers-color-scheme: light)" srcset="docs/assets/hero-light.png" />
  <img alt="AgentCrew 主工作台（自动适配 GitHub 浅色 / 暗黑主题）" src="docs/assets/hero-light.png" width="100%" />
</picture>

</div>

---

## 演示视频

https://github.com/user-attachments/assets/08a53d6e-db63-4e72-96a3-0ce67c249fa0

> 按左侧栏从上到下完整演示全模块（61s · 含聚焦缩放特写）：对话与 `/` 斜杠技能 → 群聊多 Agent 并行协作、实时工作日志与内置 Git Diff 审阅 → 本地项目可折叠任务树 → 通用自助配对接入 → 后台定时任务中心 → 设置（本地知识库 LLM Wiki + 配额与用量看板 + 暗黑模式全景切换）。

---

## 核心特性与界面一览

### 1. 精简工作台、单 Agent 专注模式与独立会话管理

- **工作台全局视角 + 两栏专注切换**：默认进入「工作台」一览所有私聊 Agent、自定义 API 成员与协作群；点击最左栏任意 Agent 自动收起工作台进入两栏宽屏专注模式，导航高亮严格互斥，随时按 `⌘B` / `Ctrl+B` 切换沉浸视图。
- **高信噪比会话侧栏**：轻量 `+ 新建` 入口、胶囊分段筛选（进行中 / 定时 / 已归档）、自动清洗预览中的裸露 Markdown 符号、悬停原位浮现操作菜单，以及协作群差异化首字头像，全量同步浅色与暗黑双主题。

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/assets/workbench-dark.png" />
  <source media="(prefers-color-scheme: light)" srcset="docs/assets/workbench-light.png" />
  <img alt="AgentCrew 新版工作台与精修会话侧栏（浅色 / 暗黑双主题）" src="docs/assets/workbench-light.png" width="100%" />
</picture>

### 2. 多 Agent 群聊并行协作与实时工作日志

- **左侧可折叠任务树**：对话、群聊与本地项目统一收口在左侧导航栏，支持按群组/项目折叠展开多会话，消息、草稿与上下文完全隔离。
- **定向 `@` 与并行执行**：群内无 `@` 广播协商分工；`@` 多位成员并行启动、互不阻塞；同一本地工作区内的并发写任务自动串行保护，避免 Git 锁竞争。
- **实时工作日志与修改文件卡片**：执行期间自动展开思考与工具调用日志并跟随滚动，实时显示已编辑文件数与增删行数，轮次结束后自动收起为精简摘要。
- **精细化交互体验**：支持左侧对话轮次时间轴小地图、运行中随时切换模型或插话纠偏（Steer）、Codex 交互式提问卡片（`requestUserInput`）、`/` 斜杠组合调用本机技能、图片附件网格、文件引用卡片以及原生系统完成/审批通知。

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/assets/worklog-live-dark.png" />
  <source media="(prefers-color-scheme: light)" srcset="docs/assets/worklog-live-light.png" />
  <img alt="多 Agent 并行执行与实时工作日志" src="docs/assets/worklog-live-light.png" width="100%" />
</picture>

### 3. 内置 Git Diff 审阅与跨厂商复核闭环

- **单轮代码变更与一键回退**：每轮修改自动生成变更卡片，点击「查看变更」即可在侧边抽屉审阅单栏/双栏 Diff，支持单轮变更回退、Stage / Unstage / Discard。
- **完整 Git 工作流**：内置 AI 生成提交信息、一键 Commit / Push / 切换分支 / 创建 Pull Request，以及按会话隔离的 **Git Worktree**。
- **跨厂商独立复核**：自动归档任务轮次、工具明细与代码快照，支持导出 **Markdown / JSON** 报告，并一键指派另一家 Agent 基于真实文件做独立审查。

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/assets/git-diff-dark.png" />
  <source media="(prefers-color-scheme: light)" srcset="docs/assets/git-diff-light.png" />
  <img alt="内置 Git Diff 审阅抽屉" src="docs/assets/git-diff-light.png" width="100%" />
</picture>

### 4. 配额与用量看板（Usage Dashboard）

- **实时配额窗口**：直观展示 Codex 5 小时滚动限额、7 天配额进度与重置倒计时，避免关键时刻撞上限流。
- **多厂商成本与缓存统计**：按 Agent、模型和私聊/群聊维度汇总 Token 消耗、Prompt 缓存命中率、缓存节省费用与折算成本。
- **完整浅色 / 暗黑双主题**：全量适配工作台、代码块、表格、上下文用量条、Diff 抽屉与设置面板，支持一键切换与 `⌘B` / `Ctrl+B` 专注模式。

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/assets/usage-dashboard-dark.png" />
  <source media="(prefers-color-scheme: light)" srcset="docs/assets/usage-dashboard-light.png" />
  <img alt="配额与用量看板" src="docs/assets/usage-dashboard-light.png" width="100%" />
</picture>

### 5. 更多工作台能力

| 模块 | 说明 |
| --- | --- |
| **通用自助配对（Self-Onboarding）** | 启动自动探测本机组件，也可在「接入」生成 10 分钟配对码，发给同机 Agent 通过回环 HTTP 自动完成身份识别与核验；支持同一厂商多实例与系统代理继承。 |
| **本地知识库（LLM Wiki）** | 接入本地 Markdown 知识库并建立 SQLite FTS5 全文索引；支持私聊默认绑定、单会话快速引用以及一键将高质量回复归档进知识库。 |
| **定时任务调度** | 支持固定间隔、每日、每周或 Cron 定时触发 Agent 任务，隔离会话运行、留存历史记录，并可扫描导入本机 Codex 定时任务。 |
| **本地优先与后台常驻** | Rust 后台驱动队列调度，关闭或隐藏窗口不中断执行；系统托盘一键暂停/继续/退出并自动清理子进程组；全量数据保存在本地 SQLite（schema v30，WAL 模式，升级前自动 `VACUUM INTO` 备份）。 |

---

## 支持的 Agent 与扩展性

AgentCrew 采用开放的 `ProviderAdapter` 适配器架构，不绑定单一厂商，也**不托管或复制任何登录密钥**，直接复用本机已安装并登录的运行组件：

| Agent | 接入协议 / 运行组件 | 登录与配置方式 | 核心能力 |
| --- | --- | --- | --- |
| **Codex** | `Codex App Server`（自动发现客户端内置组件或 `PATH` 中的 `codex` CLI） | 本机执行 `codex login` 或复用 Codex 桌面端登录态 | 流式回复、工具调用、会话恢复、交互审批/提问卡片、运行中纠偏、思考深度/速度档位、原生上下文压缩 |
| **Claude Code** | 本机 `claude` CLI（`stream-json` 协议） | 本机完成 Claude Code 登录配置 | 流式回复、工具调用、会话恢复、进程取消 |
| **Gemini** | `Gemini CLI` 或 `Antigravity (agy)` 的 **ACP v1** 协议 | 本机完成 Gemini CLI / `agy` 登录配置 | 流式回复、工具事件、模型目录、会话恢复、交互审批 |
| **DeepSeek** | `DeepSeek Harness SDK` | 在 DeepSeek Harness 中配置 API 凭证或环境变量 | 流式回复、默认工具集、私聊/群聊会话恢复、进程组取消 |
| **自定义 API 成员** | OpenAI 兼容 Chat Completions API（任意中转或自建端点） | 在「接入」填写 Base URL 与 API Key，测试连通性后拉取并选择模型 | 流式回复、独立私聊/群聊协作、停用或移除后保留历史只读记录 |

如需接入其他兼容 CLI / SDK / ACP 协议的本地编程 Agent，只需在 [`src-tauri/src/providers.rs`](src-tauri/src/providers.rs) 中实现 `ProviderAdapter` trait 并注册到 `BUILT_IN_DRIVERS`，即可复用全部工作台能力。

---

## 下载安装与快速上手

### 直接下载安装包（推荐）

前往 [GitHub Releases](https://github.com/Sun-0102/AgentCrew/releases/latest) 下载对应平台安装包：

- **macOS**：Apple Silicon（`arm64`）与 Intel（`x64`）`.dmg` 安装包
- **Windows**：`x64` NSIS `.exe` 安装包

> 说明：当前安装包尚未配置商业代码签名；macOS 首次打开如遇系统拦截，请在「系统设置 → 隐私与安全性」中允许打开，或执行 `xattr -cr /Applications/AgentCrew.app`。

### 三步开始协作

1. **接入本机 Agent**：先按下方[接入教程](#agent-安装登录与接入教程)安装并配置至少一个 Agent。启动 AgentCrew 后自动扫描，也可在「设置 → 成员与接入」中重新扫描。
2. **关联本地项目**：在左侧「项目」添加本地仓库目录，或创建「群聊」并绑定目标项目工作区。
3. **开始协作与审阅**：直接发送消息协商分工，或 `@成员` 并行执行；输入 `/` 附加本机技能；完成后在右侧抽屉查看 Git Diff、发起跨厂商复核，并按 `⌘U` / `Ctrl+U` 查看用量看板。

---

## Agent 安装、登录与接入教程

### 先确认需要安装什么

请使用 **AgentCrew 桌面版**。浏览器预览不支持扫描和执行本机 Agent。AgentCrew 不会自动安装下表中的组件，也不要求一次装齐；先接入一个即可。

| Agent | 必需的本机组件 | 只安装桌面端是否够 |
| --- | --- | --- |
| [**Codex**](#1-接入-codex) | Codex CLI，或桌面应用内附带的 Codex 运行组件 | **有条件地够。** 内置组件必须能被 AgentCrew 找到，且能启动 App Server。 |
| [**Claude Code**](#2-接入-claude-code) | Claude Code CLI，即 `claude` 命令 | **不够。** 当前扫描不查找 Claude 桌面端内置组件，请另行安装 CLI。 |
| [**Gemini**](#3-接入-gemini) | Gemini CLI 和 Node.js，或支持 ACP 的 Antigravity CLI（`agy`） | **不能仅凭桌面端判断。** 必须能找到对应命令行组件。 |
| [**DeepSeek**](#4-接入-deepseek-harness) | DeepSeek Harness 桌面端及其内置运行资源 | **需要 Harness 桌面端。** 普通聊天网页、API 账号或其他同名客户端不能替代。 |
| [**自定义 API 成员**](#5-添加自定义-api-成员) | 可访问的 API 地址、凭证和模型 | 不需要本机 Agent 组件，按后文手动添加。 |

本机组件的接入流程：

```text
安装组件 → 在原厂组件中登录或配置凭证 → AgentCrew 扫描 → 选择模型 → 发送测试消息
```

以下终端命令由你按需执行。macOS 使用「终端」，Windows 使用 PowerShell。组件必须安装在运行 AgentCrew 的同一台电脑、同一用户环境中；Windows 桌面版不会自动使用仅安装在 WSL 中的组件。

### 1. 接入 Codex

**方式 A：已经安装 Codex 桌面端**

1. 打开 Codex 桌面端，完成登录，并确认能正常使用。
2. 打开 AgentCrew，进入「设置 → 成员与接入」，点击「重新扫描本机组件」。
3. 如果发现 Codex，按后文「验证连接」发送测试消息。
4. 如果未发现，使用方式 B。桌面应用存在不代表其内置组件一定符合当前扫描路径。

macOS 当前会检查 `/Applications` 和 `~/Applications` 下的 `Codex.app`、`ChatGPT.app` 中指定的 Codex 组件路径；Windows 会检查 `%LOCALAPPDATA%\OpenAI\Codex\bin` 下的组件目录。只有实际包含可用组件的安装才会被识别。

**方式 B：安装 Codex CLI**

1. 按 [Codex CLI 官方安装说明](https://developers.openai.com/codex/cli)安装对应系统的 CLI。
2. 打开新终端，依次执行：

   ```bash
   codex --version
   codex login
   ```

3. 按提示完成登录。先确认版本命令成功，再处理登录。
4. 完全退出并重新打开 AgentCrew，然后重新扫描。

AgentCrew 会启动本机 Codex App Server，并读取账号与模型信息。若只使用桌面端内置组件，终端没有 `codex` 命令并不直接表示接入失败；以扫描结果为准。

### 2. 接入 Claude Code

**只安装 Claude 桌面端不能满足当前扫描条件。请安装 Claude Code CLI。**

1. 按 [Claude Code 官方安装说明](https://code.claude.com/docs/en/setup)安装 CLI。常用原生安装命令如下。

   macOS：

   ```bash
   curl -fsSL https://claude.ai/install.sh | bash
   ```

   Windows PowerShell：

   ```powershell
   irm https://claude.ai/install.ps1 | iex
   ```

   Windows 的 Git Bash 等依赖与系统要求以官方安装说明为准。

2. 安装结束后打开新终端，依次执行：

   ```bash
   claude --version
   claude auth login
   ```

3. 按提示完成登录。可运行 `claude`，确认原厂 CLI 可以正常进入会话。
4. 完全退出并重新打开 AgentCrew，在「设置 → 成员与接入」点击「重新扫描本机组件」。
5. 选择 Claude Code，发送测试消息。

AgentCrew 通过本机 `claude` CLI 执行任务。扫描阶段主要检查程序和版本，**不会验证登录凭证是否有效**；显示已连接后仍需验证实际发送。

### 3. 接入 Gemini

**方式 A：安装 Gemini CLI**

1. 按 [Gemini CLI 官方安装说明](https://geminicli.com/docs/get-started/installation/)准备 Node.js 和 npm，并确认符合当前系统要求。
2. 在终端依次执行：

   ```bash
   node --version
   npm --version
   npm install -g @google/gemini-cli
   gemini --version
   gemini
   ```

3. 在 Gemini CLI 中选择 Google 登录，并按浏览器提示完成认证。使用 API Key 或 Vertex AI 的用户，按[官方认证教程](https://geminicli.com/docs/get-started/authentication/)配置。
4. 完全退出并重新打开 AgentCrew，在「设置 → 成员与接入」重新扫描。
5. 选择 Gemini 和可用模型，发送测试消息。

请使用持久安装的 CLI。仅通过一次性 `npx` 运行，不保证 AgentCrew 能找到包目录。扫描时需要找到 `@google/gemini-cli` 包和 Node.js，且组件能够完成 ACP 协议初始化。

**方式 B：已经安装 Antigravity CLI（`agy`）**

1. 在终端运行 `agy --version`，确认命令可用。
2. 按该组件的原厂指引完成登录，确认安装支持 `agy acp`。
3. 回到 AgentCrew 重新扫描，并发送测试消息。

当前 Gemini 适配器会优先选择检测到的 `agy`，然后才查找 Gemini CLI。两者同时安装时，请注意实际使用的组件；只安装 Antigravity 图形界面并不保证 `agy` 可用。

### 4. 接入 DeepSeek Harness

1. 从 [DeepSeek 官网](https://www.deepseek.com/download/)获取 **DeepSeek Harness 桌面端**。产品与平台说明见[官方桌面端文档](https://github.com/deepseek-ai/deepseek-harness/blob/master/apps/desktop/README.md)。
2. 正常安装完整应用。macOS 建议放在 `/Applications` 或 `~/Applications`；Windows 使用安装程序安装，扫描会读取 Harness 的卸载注册信息来定位安装目录。
3. 打开 Harness，按其界面完成登录或配置模型服务凭证，并确认在 Harness 中可以发送消息。
4. 打开 AgentCrew，在「设置 → 成员与接入」重新扫描。
5. 选择 DeepSeek 和可用模型，发送测试消息。

AgentCrew 使用 Harness 桌面端中的运行组件和内置模型目录。应用必须包含适配器所需的 `app.asar` 和内部 Host CLI；安装布局不同的第三方封装不保证兼容。仅安装独立 `dsh` 命令不满足当前桌面组件扫描条件。

扫描阶段不会验证模型服务凭证是否有效。若显示已连接但发送失败，请先回到 Harness 检查认证、模型权限和额度。

### 5. 添加自定义 API 成员

只有模型服务 API、没有上述本机组件时，可使用此方式。API 成员不会被自动扫描发现。

1. 打开「设置 → 成员与接入 → 手动添加 Agent」，选择「通过 API 添加」。
2. 填写成员信息，选择与服务一致的协议（OpenAI 兼容或 Anthropic）。
3. 填写服务提供方给出的 Base URL 和 API Key。Base URL 不应包含具体请求路径，如 `/chat/completions`；以服务方的兼容接口说明为准。
4. 点击「测试连接并拉取模型」，选择要使用的模型并保存。
5. 在成员会话中发送测试消息。

「本机组件配对」用于为已支持的本机组件生成 10 分钟一次性配对码，方便同机 Agent 自助核验或同一厂商多实例接入；它不会替你安装组件，也不能把未适配的任意软件直接变成可执行成员。

### 验证连接

1. 在成员列表中确认目标 Agent 已接入。
2. 打开它的独立会话，选择可用模型。
3. 发送：`请只回复“连接成功”，不要调用工具或修改文件。`
4. 收到正常回复后，再关联项目或加入群聊。测试消息会按对应服务的规则消耗额度。

**“已连接”表示通过了当前组件检查，不保证认证、模型权限或额度始终有效。** Codex 和 Gemini 会读取认证相关信息；Claude Code 和 DeepSeek Harness 的扫描不会实际验证凭证有效性。

### 扫描何时发生

| 时机 | 行为 |
| --- | --- |
| 启动 AgentCrew 桌面版 | 自动扫描，接入新发现的组件；不自动恢复已停用或移除的成员。 |
| 打开设置 | 自动扫描，并可能重新启用已停用或移除的内置成员。 |
| 点击「重新扫描本机组件」或「自动检测并连接」 | 再次扫描，并可能重新启用这些成员。 |

扫描会更新成员记录，并可能启动组件进程，不是纯文件搜索。DeepSeek 有任务执行时会跳过本次探测并保留现有状态。

### 未发现组件或连接失败怎么办

| 现象 | 检查与处理 |
| --- | --- |
| 版本命令提示找不到命令 | 先完成安装，打开新终端重试。检查可执行文件所在目录是否加入 `PATH`。 |
| 终端可运行，但 AgentCrew 未发现 | 完全退出 AgentCrew 后重新打开。桌面应用的环境变量可能与终端不同；确认组件位于支持的目录，或其目录已加入 AgentCrew 进程可见的 `PATH`。 |
| Codex 桌面端可用，但扫描失败 | 内置组件可能不在支持的路径中，或无法启动 App Server；按上文安装独立 Codex CLI 后重试。 |
| Claude 桌面端可用，但未发现 Claude Code | 安装独立 Claude Code CLI，确认 `claude --version` 成功。 |
| Gemini 提示缺少 Node.js、版本不一致或初始化失败 | 检查 Node.js 与 Gemini CLI 安装，先确保 `gemini --version` 和 `gemini` 正常；若存在 `agy`，检查是否优先选中了它。 |
| DeepSeek 提示缺少资源或布局不支持 | 检查是否为完整 Harness 桌面安装。不要只移动其中的可执行文件。 |
| 提示需要登录 | 在对应原厂组件中完成认证，再重新扫描。 |
| 已连接，但发送时认证失败或额度不足 | 先在原厂组件中检查账号、凭证、模型权限和额度；扫描成功不代表这些检查已通过。 |
| API 测试失败或没有模型 | 检查协议、Base URL、凭证、网络和服务端模型列表接口。 |

**查找 CLI 路径**（仅查看安装位置，不执行任务）：

macOS：

```bash
command -v codex
command -v claude
command -v gemini
command -v node
command -v agy
```

Windows PowerShell：

```powershell
Get-Command codex, claude, gemini, node, agy -ErrorAction SilentlyContinue | Select-Object Name, Source
```

只需检查你要使用的组件。未安装其他 Agent 时，相应命令无输出是正常的。

**自定义安装目录：** 扫描检查 `PATH` 和各适配器支持的常见目录，不搜索整个磁盘。当前还支持以下路径覆盖：

| 环境变量 | 应填写什么 |
| --- | --- |
| `AI_GENT_GEMINI_PACKAGE` | `@google/gemini-cli` 包根目录，其中应包含 `package.json`；不是 `gemini` 命令文件。 |
| `AI_GENT_DSH_DESKTOP` | Harness 桌面端可执行文件的绝对路径；不是安装文件夹，也不是安装包。 |

环境变量必须对 **AgentCrew 进程**可见，修改后需完全退出并重新启动应用。在一个终端中临时设置变量，不会改变已运行的 AgentCrew，也不保证从 Dock 或开始菜单启动的应用会继承它。Gemini 的包路径覆盖不会替代 Node.js 的安装要求。

---

## 本地开发与构建

### 环境要求

- **Node.js** 22.12+ & **npm**
- **Rust** 1.90+（含 Cargo）
- **Tauri 2 系统依赖**：
  - **macOS**：Xcode Command Line Tools（macOS 12.0+）
  - **Windows**：MSVC C++ 构建工具链与 WebView2（详见 [Tauri 官方前置要求](https://v2.tauri.app/start/prerequisites/)）
- 本机至少安装并登录一个上述支持的 Agent 运行组件

### 启动与打包

```bash
# 1. 安装前端依赖
npm ci

# 2. 启动桌面开发版（首次运行会自动编译 Rust 后端）
npm run desktop

# 3. 构建当前平台安装包（产物输出至 releases/）
npm run desktop:build
```

> 说明：`npm run dev` 仅启动前端 Vite 预览，目录选择、SQLite 存储与 Agent 进程管理需通过 `npm run desktop` 运行。

### 常用研发与测试命令

```bash
npm run check:ts      # TypeScript 类型检查
npm run build         # TypeScript 类型检查 + 前端生产构建
npm run check:rust    # Rust 后端编译检查
npm run test:frontend # 前端单元测试
npm run test:rust     # Rust 单元测试（不消耗模型额度）
npm test              # 运行前后端全部单元测试
```

GitHub Actions 工作流 [`.github/workflows/build-desktop.yml`](.github/workflows/build-desktop.yml) 已集成质量门禁（`verify`）、macOS arm64/x64 & Windows x64 跨平台打包（`build`）以及 `v*` 标签自动发布（`release`）。

---

## 项目结构与文档导航

<details>
<summary>展开查看完整项目目录结构</summary>

```text
AgentCrew/
├── src/                               # React + TypeScript 前端界面
│   ├── Workbench.tsx                  # 主工作台布局、侧边栏与视图切换
│   ├── components/                    # 通用组件（Avatar、Dialog、Icon）
│   └── features/
│       ├── chats/                     # 聊天舞台、可折叠会话树、时间轴小地图、工作日志、Diff 卡片与交互审批
│       ├── git/                       # Git 变更抽屉、Worktree、Commit/Push/PR
│       ├── projects/                  # 本地项目工作空间管理
│       ├── schedules/                 # 定时任务管理与执行记录
│       ├── usage/                     # Token 用量与配额看板
│       └── wiki/                      # 本地知识库配置、FTS5 检索与归档弹窗
├── src-tauri/                         # Tauri 2 + Rust 后端
│   ├── src/
│   │   ├── providers.rs               # 统一 ProviderAdapter 注册与能力抽象
│   │   ├── codex.rs / deepseek.rs / gemini.rs / claude.rs
│   │   │                              # 各内置 Agent 运行时适配器
│   │   ├── agents.rs / pairing.rs     # Agent 成员表与本机回环 HTTP 自助配对
│   │   ├── groups.rs / group_sessions.rs / private_sessions.rs / project_sessions.rs
│   │   │                              # 多作用域会话与群组管理
│   │   ├── collaboration.rs / group_context.rs / chat_queue.rs
│   │   │                              # 群内调度队列、工作区写锁串行化与上下文预算
│   │   ├── events.rs                  # Tauri Event 实时增量事件推送
│   │   ├── git.rs / task_results.rs   # Git Worktree/Diff/PR、单轮快照回退与任务归档
│   │   ├── schedules.rs               # 定时任务调度与 Codex 定时任务导入
│   │   ├── wiki.rs                    # 本地知识库与 SQLite FTS5 全文索引
│   │   ├── skills.rs / usage.rs / model_defaults.rs
│   │   │                              # 技能发现、Token 用量统计与默认模型偏好
│   │   ├── process.rs / lifecycle.rs  # 跨平台进程组管理、代理继承与托盘生命周期
│   │   ├── storage/                   # SQLite 存储层与自动迁移备份
│   │   └── commands/                  # Tauri IPC 命令入口
│   ├── migrations/                    # SQLite 增量迁移脚本（001 ~ 030）
│   ├── tauri.conf.json                # 通用 / Windows Tauri 配置
│   └── tauri.macos.conf.json          # macOS 打包配置
├── tests/                             # 前端与路由单元测试
├── scripts/
│   └── package-app.mjs                # 跨平台打包与产物归集脚本
└── docs/                              # 产品需求、架构设计、媒体资源与验收记录
```

</details>

| 文档 | 说明 |
| --- | --- |
| [产品需求](docs/01-产品需求.md) | 用户流程、核心范围与功能需求 |
| [技术设计](docs/02-技术设计.md) | 整体架构、本地存储、进程与权限边界 |
| [Agent 接入与协作协议](docs/03-Agent接入与协作协议.md) | 厂商接入协议、统一事件、状态机与交接机制 |
| [开发计划](docs/04-开发计划.md) | 技术验证与分阶段实施规划 |
| [验收清单](docs/05-验收清单.md) | 功能、失败恢复与发布检查项 |
| [界面设计](docs/06-界面设计.md) | 聊天工作台与交互设计说明 |
| [Agent 自助接入与持续协作方案](docs/08-Agent自助接入与持续协作改进方案.md) | 通用配对、动态成员实例与后台调度设计 |
| [PostgreSQL 多端数据共享方案](docs/09-PostgreSQL多端数据共享迁移方案.md) | 后续多端数据共享架构预研 |
| [知识库与 LLM Wiki 接入设计](docs/11-知识库与LLMWiki接入设计.md) | 本地知识库 FTS5 索引、绑定与归档机制 |
| [多 Agent 协作体验升级与按需委派方案](docs/12-多Agent协作体验升级与按需委派设计方案.md) | 协作体验升级、任务委派与上下文控制设计 |
| [验收记录目录](docs/verification/) | 各功能阶段的实测与验收日志 |

---

## 路线图（Roadmap）

- **工程架构与性能加固**：持续拆分前后端高复杂度模块，优化 SQLite 并发读写性能，补齐端到端集成测试与代码签名分发流程。
- **更多 Agent 生态适配**：扩展更多兼容 ACP / CLI 协议的本地编程 Agent 适配器与可视化诊断能力。
- **可选多端同步预研**：按需推进 PostgreSQL 可选后端迁移，支持个人多设备数据共享（详见 [多端数据共享迁移方案](docs/09-PostgreSQL多端数据共享迁移方案.md)）。

---

## 数据与安全说明

- **数据归属本地**：数据库、附件缓存与任务证据全部保存在本机 Tauri 应用数据目录中，项目源码始终留在原始目录。
- **凭证隔离**：对于本机 CLI / SDK Agent，AgentCrew 不读取、复制或转发其原生登录凭据；对于用户主动添加的自定义 API 成员，配置仅保存在本机应用数据目录，不会上传至第三方服务。
- **权限边界**：工作目录约束不等同于操作系统级沙箱；Agent 的命令执行与文件写入受对应运行时策略控制，执行高风险操作前请做好 Git 版本管理。

---

## 反馈与开源

本项目基于 [MIT License](LICENSE) 开源。

如果这个项目或里面的代码对你有帮助，欢迎点个 Star 支持一下；如果觉得哪里设计或实现得不够好，也欢迎随时提 Issue 或 PR 拍砖交流。代码随便“偷”，拿去参考、魔改、二开都完全欢迎！
