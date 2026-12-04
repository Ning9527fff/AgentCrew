# AgentCrew 群聊与协作调度问题排查报告

- **审查范围**：群聊后端调度与状态机、派发解析与回传、队列与生命周期管理、前端流式与同步合并逻辑
- **基线版本**：Git HEAD `124a1cf55ea21857cc44acdcbbf19c2ab555c294`
- **审查方式**：静态代码只读审查与交叉核对（未修改业务代码，未通过并发压测或实机启停复现）

---

## 问题总览

| 优先级 | 编号 | 问题摘要 | 主要影响 | 核心代码位置 |
|---|---|---|---|---|
| **P1** | #1 | 停止/暂停与启动之间存在竞态窗口 | 点击停止或暂停后仍可能拉起 Agent | `src-tauri/src/collaboration/mod.rs`、`commands/mod.rs` |
| **P1** | #2 | 任务收尾阶段非原子检查 | 新发消息的 `running` 状态被覆盖为 `idle`，消息滞留队列 | `src-tauri/src/collaboration/mod.rs` |
| **P1** | #3 | 多层派发丢失上游回传链 | 多级接力后最初发起者收不到最终结果 | `src-tauri/src/collaboration/dispatch.rs` |
| **P1** | #4 | 应用退出清理遗漏 Claude Runtime | 应用退出后 Claude 子进程/任务可能继续运行 | `src-tauri/src/lifecycle.rs` |
| **P2** | #5 | 并行回执在部分成员失败时仍按批次回传 | 失败后的部分输出被包装为“已全部结束”回执 | `src-tauri/src/collaboration/dispatch.rs`、`collaboration/mod.rs` |
| **P2** | #6 | 批量派发解析与入队不完整、不原子 | 语法异常静默丢指令，或部分入队后报错无法回滚 | `src-tauri/src/collaboration/dispatch.rs` |
| **P2** | #7 | 派发解析未区分真实指令与示例引用 | 回复中展示协议示例也可能误触发实际派发 | `src-tauri/src/collaboration/dispatch.rs` |
| **P2** | #8 | 启动/执行失败处理使用旧的 `current` 快照 | `attempt` 状态与失败回执记录匹配不准确 | `src-tauri/src/collaboration/mod.rs` |
| **P2** | #9 | 私聊委派（Delegation）未检查全局暂停 | 开启“暂停全部派发”后私聊委派仍继续执行 | `src-tauri/src/delegation.rs` |
| **P2** | #10 | 单聊队列在发送前即删除排队记录 | 删除后发送前若崩溃会永久丢消息 | `src-tauri/src/chat_queue.rs` |
| **P2** | #11 | Git 快照采集阻塞单线程总调度器 | 慢速 Git 操作会卡住所有群聊、队列与定时任务 | `src-tauri/src/collaboration/mod.rs` |
| **P2** | #12 | 前端流事件与全量快照缺少严格序列控制 | 并发交错时可能出现文本短暂回退、闪烁或重复 | `src/features/chats/events.ts` |

---

## 一、P1 高优先级问题

### 1. 停止/暂停与启动之间存在竞态窗口，点击停止后仍可能启动 Agent
- **代码位置**：
  - `src-tauri/src/collaboration/mod.rs`：`tick`（L775-L794）、`tick_member`（L968-L1105）
  - `src-tauri/src/commands/mod.rs`：`group_task_control`（L668-L683）
- **根因分析**：
  - `tick_member` 在 `prepare_input` 选中输入并执行 `task_results::capture`（L1048）采集 Git 快照之后，才通过 `send` 闭包获取 `ExecutionGate` 锁（L776-L777）。
  - 虽然 `group_task_control` 也持有同一把 `ExecutionGate` 锁（L676-L677），但 `send` 闭包拿锁后**仅检查了 `lifecycle.exiting`**（L778-L784），未重新校验任务状态（是否已被 `cancel` / `pause`）、输入记录状态以及 `generation`。
  - 启动返回后更新 `group_task_members` 和 `group_task_inputs` 为 `running`/`delivered`（L1099-L1101）也没有带 `generation` 或任务状态的条件保护。
- **触发时序**：
  ```text
  1. 调度器 tick_member 选中输入 → 释放 DB 事务 → 执行 task_results::capture（未持 ExecutionGate）
  2. 用户点击停止/暂停 → group_task_control 拿锁 → 取消输入、generation+1、释放 ExecutionGate
  3. 调度器进入 send 闭包拿到 ExecutionGate → 仅检查 exiting → 仍使用旧 current 启动 Agent
  ```
- **改进建议**：在 `send` 闭包持有 `ExecutionGate` 锁后、调用 `agents::send` 之前，必须在事务内重新校验任务仍为 `running`、目标输入仍为 `selected` 且 `generation` 未变化；并在启动后的状态更新 SQL 中加上 `generation` 匹配条件。

### 2. 任务收尾阶段非原子检查，可能将用户新发消息的 `running` 状态覆盖为 `idle`
- **代码位置**：
  - `src-tauri/src/collaboration/mod.rs`：`tick_with`（L840-L861）、`change`（L355-L370）、`start_instances`（L626-L631）、`start_scheduler`（L656）
- **根因分析**：
  - `tick_with` 在 L841 查询是否存在 `starting`/`running` 成员或 `queued`/`selected` 输入，随后在 L852-L861 单独调用 `change(..., "idle", ...)` 更新任务状态。
  - “检查无待办工作”与“将任务置为 `idle`”**不在同一个数据库事务中**。
- **影响**：若用户恰好在 L841 查询之后、L852 `change` 写入之前发送新消息（`start_instances` 已将输入入队并将任务置为 `running`），收尾的 `change` 会把任务无条件覆盖为 `idle`。由于后台调度器只扫描 `status IN ('running','paused')`（L656），新消息将滞留队列不再自动执行，直到下次用户手动操作唤醒。
- **改进建议**：将“确认无 `starting`/`running` 成员且无 `queued`/`selected` 输入”与“更新任务状态为 `idle`/`blocked`”合并到同一 `IMMEDIATE` 数据库事务中执行。

### 3. 多层派发丢失上游回传链，且回传关系仅保存在文本前缀中
- **代码位置**：
  - `src-tauri/src/collaboration/dispatch.rs`：`encode_dispatch_input`（L97-L117）、`decode_dispatch_return_to`（L119）、`queue_return_receipt_if_ready`（L303-L394）、`queue_handoff`（L508-L564）
- **根因分析**：
  - 回传目标仅通过输入文本前缀 `[[dispatch:return_to=<lead>]]\n` 进行单层编码，数据库 `group_task_inputs` 或独立调用栈表中未保存完整的上游调用链（例如 A 派发给 B，B 在其回合中又派发给 C 时，C 的输入仅记录 `return_to=B`）。
  - 当 B 在回合中输出新的 `agentcrew-dispatch` 给 C 时，`queue_handoff`（L530-L561）直接 `return Ok(())`，跳过了 `queue_return_receipt_if_ready`。后续即使 C 完成并回传给 B，系统也缺少把最终结果继续上溯回传给 A 的显式状态机契约。
- **影响**：在多级接力派发场景下，最初发起者可能收不到最终汇总结果，或出现回传链路断裂。
- **改进建议**：在 `group_task_inputs` 或专门的派发树/栈表中结构化存储 `parent_dispatch_id` / `root_requester` 与回传契约，避免依赖单层文本前缀。

### 4. 应用退出清理遗漏 Claude Runtime，退出后子进程可能继续执行
- **代码位置**：
  - `src-tauri/src/lifecycle.rs`：`shutdown`（L109-L119）
- **根因分析**：
  - `shutdown` 中依次调用了 `codex::Runtime::shutdown()`、`deepseek::Runtime::shutdown()`、`gemini::Runtime::shutdown()`，但**遗漏了对 Claude Runtime 的 `shutdown()` 调用**。
- **影响**：当用户在 Claude 仍在执行任务时退出应用，Claude 相关的后台子进程或运行中任务可能未被终止而继续执行。
- **改进建议**：在 `lifecycle::shutdown` 中补全 Claude Runtime 的清理调用，并检查所有已注册 Provider 是否均已覆盖。

---

## 二、P2 中优先级问题

### 5. 并行回执在部分成员失败时仍按批次回传，易导致上游误判
- **代码位置**：
  - `src-tauri/src/collaboration/dispatch.rs`：`queue_return_receipt_if_ready`（L421-L483）、`flush_batch_receipt_after_failure`（L486-L506）
  - `src-tauri/src/collaboration/mod.rs`：L828
- **根因分析**：同批次派发多个成员时，只要至少有一位成员产出回复（`completed_count > 0`），即使其他成员失败（`sibling.attempt_error`）或未完成，仍会生成 `batch-receipt` 投递给 `lead`，且提示文本仍写为“你同批次派发的成员（…）已全部结束”（L476）。
- **影响**：上游在部分成员失败的场景下仍可能将局部输出误判为全批完成。

### 6. 批量派发解析与入队不完整、不原子
- **代码位置**：
  - `src-tauri/src/collaboration/dispatch.rs`：`parse_dispatch_blocks`（L54-L92）、`queue_handoff`（L540-L559）
- **根因分析**：
  1. `parse_dispatch_blocks` 遇到无效 JSON 时直接 `break` 放弃块内后续对象，且对缺少 `to`/`instruction` 的项静默 `continue` 忽略，无错误反馈。
  2. `queue_handoff` 在循环内逐条执行 `validate_group_target`、`model_for` 和 `INSERT OR IGNORE`，未使用单一事务包裹。
- **影响**：若批量派发中某一条目标未选模型或校验失败，前面已循环写入的派发记录无法回滚，导致仅部分成员被派发或指令静默丢失。

### 7. 派发解析未区分真实指令与文档/示例引用，可能误触发执行
- **代码位置**：
  - `src-tauri/src/collaboration/dispatch.rs`：`parse_dispatch_blocks`（L23-L50）
- **根因分析**：解析器逐行扫描 ` ```agentcrew-dispatch ` 或 ` ~~~agentcrew-dispatch ` 围栏块，未区分外层嵌套代码块（如 4 反引号包裹的示例说明）或引用语境。
- **影响**：当 Agent 在解释协议格式或给出示例时包含 `agentcrew-dispatch` 块，仍会被解析器捕获并触发实际派发。

### 8. 成员启动/执行失败处理使用旧的 `current` 快照
- **代码位置**：
  - `src-tauri/src/collaboration/mod.rs`：`tick_with`（L818-L834）、`tick_member`（L978-L984）、`finish_attempt`（L1107-L1115）
- **根因分析**：`tick_with` 在 L818 读取 `current` 后传入 `tick_member`。`tick_member` 内部通过 `prepare_input` 更新了数据库中的 `pending_source_message` 并创建了新的 `agent_attempts` 记录（仅更新了局部变量 `current`），但若 `tick_member` 后续步骤返回 `Err`，`tick_with` 的错误处理分支（L819-L834）仍拿着旧的 `current` 调用 `finish_attempt`、`task_results::finish`、`member_status` 和 `flush_batch_receipt_after_failure`。
- **影响**：`finish_attempt` 依赖 `current.pending_source_message` 匹配 `message_id`（L1113），旧快照会导致本次刚创建的 `reserved`/`launching` attempt 未能正确标记为 `interrupted_unknown`，失败回执检查也可能命中旧消息。

### 9. 私聊委派（Delegation）未检查全局暂停标志
- **代码位置**：
  - `src-tauri/src/delegation.rs`（对比 `collaboration/mod.rs` L969-L974 与 `chat_queue.rs` L350-L362）
- **根因分析**：`collaboration::tick_member` 与 `chat_queue::tick` 均会查询 `app_controls.paused` 并在全局暂停时跳过派发，而 `delegation.rs` 中未查询 `app_controls` 或 `paused`。
- **影响**：用户在托盘或控制面板开启“暂停全部派发”后，私聊委派子任务仍会继续推进或回传。

### 10. 单聊队列在发送前即删除排队记录
- **代码位置**：
  - `src-tauri/src/chat_queue.rs`：`send_now`（L322-L343）
- **根因分析**：`send_now` 先执行 `DELETE FROM single_chat_queue` 删除记录，再调用 `dispatch_item` 发送（仅在返回 `Err` 时通过 `restore_paused` 写回）。
- **影响**：若在删除后、发送确认前发生应用崩溃或异常退出，排队消息将永久丢失。

### 11. Git 快照采集与单线程调度循环耦合，慢速 I/O 会阻塞总调度器
- **代码位置**：
  - `src-tauri/src/collaboration/mod.rs`：`start_scheduler`（L638-L698）、`tick_member`（L1048）
- **根因分析**：`start_scheduler` 在单一后台线程中串行驱动 `collaboration::tick`、`delegation::tick`、`chat_queue::tick` 与 `schedules::tick`。虽然 `task_results::capture` 已移出 `ExecutionGate` 锁，但仍在调度主线程中同步执行。
- **影响**：当大仓库的 Git 快照采集耗时较长时，所有无关群聊、单聊队列与定时任务的调度都会被连带阻塞。

### 12. 前端实时流事件与异步全量同步缺少严格序列控制
- **代码位置**：
  - `src/features/chats/events.ts`：`applyStreamDeltas`（L56-L105）、`mergeSnapshotWithLiveStream`（L113-L170）
- **根因分析**：前端依赖 `mergeSnapshotWithLiveStream` 启发式比对 `live.text.startsWith(msg.text)` 及尾部消息来防止 `getSnapshot` 回退流式内容，未基于统一的单调事件序号或版本号进行合并。
- **影响**：在流式 `replace` 模式更新文本、或回合刚结束 `anyActive` 变为 `false` 而数据库状态尚未完全同步的窗口期内，界面可能出现文本短暂回退、闪烁或局部重复。

---

## 三、未验证项与后续建议

1. **未验证项**：以上竞态窗口（#1、#2、#8、#10、#12）均基于代码静态分析得出，尚未通过真实并发压测、数据库锁注入或实机启停应用进行动态复现。
2. **建议修复顺序**：
   - **第一批（止血与状态机一致性）**：修复 #4（补全 Claude 退出清理）、#1（`send` 闭包持锁复查状态与 `generation`）、#2（收尾原子事务）、#8（失败分支重新读取最新 `member_task`）。
   - **第二批（派发契约与调度健壮性）**：修复 #3（结构化保存多层回传链）、#5/#6（批次回执失败语义与原子事务入队）、#9（`delegation` 接入全局暂停）。
   - **第三批（体验与性能隔离）**：优化 #11（Git 快照异步化/隔离线程池）、#10（单聊队列状态机改为 `sending` 过渡态而非先删后发）、#12（前后端统一事件序号）、#7（派发块嵌套上下文识别）。
