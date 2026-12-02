<div align="center">

<img src="src-tauri/icons/128x128@2x.png" alt="AgentCrew" width="80" height="80" />

# AgentCrew

**面向开发者的本地多 AI Agent 协作桌面工作台**

把本机安装的 **Codex、Claude Code、Gemini、DeepSeek** 以及自定义 **OpenAI 兼容 API 成员**汇聚到同一个桌面界面中，在一个工作台内完成独立私聊、多 Agent 群聊并行分工、实时工作日志追踪、Git Diff 审阅、本地知识库检索与 Token 配额监控。

[![Latest Release](https://img.shields.io/github/v/release/Sun-0102/AgentCrew?style=flat-square&color=4f46e5)](https://github.com/Sun-0102/AgentCrew/releases/latest)
[![Platform](https://img.shields.io/badge/platform-macOS%20%7C%20Windows-1e293b?style=flat-square)](https://github.com/Sun-0102/AgentCrew/releases)
[![Stack](https://img.shields.io/badge/built%20with-Tauri%202%20%C2%B7%20Rust%20%C2%B7%20React-0f172a?style=flat-square)](#本地开发与构建)
[![License](https://img.shields.io/github/license/Sun-0102/AgentCrew?style=flat-square&color=10b981)](LICENSE)

[下载安装](#下载安装与快速上手) · [界面与特性](#核心特性与界面一览) · [演示视频](#演示视频) · [支持的 Agent](#支持的-agent-与扩展性) · [本地开发](#本地开发与构建) · [文档导航](#文档导航)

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

1. **接入本机 Agent**：首次启动自动发现本机已安装的 Codex / Claude Code / Gemini / DeepSeek；也可点左侧「接入」复制配对提示词自助接入。
2. **关联本地项目**：在左侧「项目」添加本地仓库目录，或创建「群聊」并绑定目标项目工作区。
3. **开始协作与审阅**：直接发送消息协商分工，或 `@成员` 并行执行；输入 `/` 附加本机技能；完成后在右侧抽屉查看 Git Diff、发起跨厂商复核，并按 `⌘U` / `Ctrl+U` 查看用量看板。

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

## 开源协议

本项目基于 [MIT License](LICENSE) 开源。
