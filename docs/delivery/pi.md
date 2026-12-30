# Pi 接入调查

基线为 `c896589e` 加调查时的工作区改动。Node 22.22.3，`tests/offline/package-lock.json` 中的 `pi-coding-agent`、`pi-agent-core`、`pi-ai`、`pi-codemode` 均为 1.12.0。四包安装版本及安装清单中的 integrity 与锁文件一致。以下 `P/` 指 `tests/offline/node_modules/@earendil-works/`，`C/` 指 `P/pi-coding-agent/dist/core/`，RPC 指 `P/pi-coding-agent/dist/modes/rpc/rpc-mode.js`。行号对应调查时版本。

## 会话与继承

- RPC 368–374 的 `get_state` 返回实际模型、思考级别与会话身份。`src/pi.rs` 2343 起处理启动状态。按[会话规则](../agent-workflow/README.md)核对项目、目录、文件和 `sessionId`，用该 ID 定位已启动会话，用 `task_id` 操作队列。恢复时重新核对身份、待答请求及已执行操作，避免重复派单。
- `C/agent-session-runtime.js` 202–269 的 `fork` 默认选用户消息之前，返回选中文字，`position: "at"` 可包含指定条目。RPC 498 只传 `entryId`，会替换当前会话。`C/session-manager.js` 1257 起的 `createBranchedSession` 沿祖先路径复制，重建标签，写新 ID 和 `parentSession`。同文件切换分支仍是原会话。
- Hook 需要独立可续问的分叉时，记录触发会话、已落盘的叶条目和来源操作，在隔离的 SessionManager 实例上分叉并核验新文件。不要在活动父进程上直接调用 RPC fork。原生分叉会复制历史，若只允许部分内容，另建会话注入筛选后的快照，明确标为快照。流中尚未落盘的片段无法用条目 ID 还原。普通委派由调度器创建独立任务。三者都须重新授权，单次模型调用没有可续接身份。

## 扩展、工具和事件

`C/extensions/types.d.ts` 239–353 区分事件 ctx、工具 ctx 与命令 ctx。事件可读 cwd、只读 sessionManager、模型及作用域、思考级别、上下文用量、队列状态和 signal。工具另有 `executeTool`，命令另有 fork 等会话操作。替换后旧 ctx 失效，后续处理使用 `withSession` 传入的新 ctx（`C/agent-session.js` 1128）。禁止把完整 ctx、模型注册表或凭据交给模板。

`P/pi-agent-core/dist/agent-loop.js` 385–423、478–648 与 `C/agent-session.js` 427–517 给出以下顺序。

1. `agent_start` → `turn_start` → 消息开始、可选更新、结束。助手消息结束后仍可调用工具。
2. `tool_execution_start` 先于参数校验。通过校验后 `tool_call` 收到工具名、调用 ID、输入和可选父 ID，可阻止执行。执行中可有 `tool_execution_update`。`tool_result` 可调整 content、details、isError。最终按 ID 关联 `tool_execution_end`，阻止路径可能跳过 `tool_result`。并发调用不能按相邻行配对。
3. 工具结果消息 → `turn_end` → 可能再次 `turn_start` → `agent_end`。会话层还可能重试或压缩。`C/agent-session.js` 791、884–909、3278–3328 发出重试及结算事件。`src/pi.rs` 2424、2671 核对本轮状态。只有未中止的 `agent_settled` 加有效结果、宿主回执和调度校验才能推进。`assets/pi-tools.ts` 774–793 中 staged 仅预留 ID，`recorded` 为 false，wait 要求让出本轮。异步通知不能替代交付检查。

`assets/pi-tools.ts` 174–192 通过 `registerTool`、`execute` 和带 signal 的 `ctx.ui.input` 向 Rust 发送调用 ID 与参数。Hook 匹配只应投影允许的事件字段，执行前由 Rust 复核冻结定义、归属、权限与递归深度。事件 ctx 本身没有工具 ctx 的嵌套执行能力。工具动作需要受控执行入口。

`assets/pi-tools.ts` 330–389、415–417 将原生 Code Mode 的 ctx 和合并取消信号传给工具，限制每脚本 64 次嵌套及文本大小，保留终止决定。Pi 在 `C/agent-session.js` 489–517、822 关联 `parentToolCallId` 和 `nestedCalls`。`src/pi.rs` 3295–3350 关联调用。脚本与子调用共用会话预算，按宿主记录判断业务结果。启用工具时保留直接调用和 Code Mode，预测等无工具请求不开放两者。

## 生成、控制与统计

- RPC 342–352 支持 steer、follow_up、abort，452 支持 abort_retry。`C/agent-session.js` 1767、1956、2167 区分流中插话、排队续问与取消。`src/pi/steering.rs` 发送插话，`src/pi/sessions.rs` 66–70 识别 text、thinking、toolcall 增量。界面仅显示实际提供的增量，以最终消息校准。全部停止还需宿主停止调度和子进程并核对每个任务的终态。
- RPC 401–421 提供可用模型、切换和当前模型的可用思考级别。`P/pi-ai/dist/models.js` 737 起按 reasoning、thinkingLevelMap 过滤，`C/agent-session.js` 2304 起会修正不支持的级别。切换后读回实际值。预测宜使用独立、低优先级、可取消的无工具请求，按输入版本丢弃迟到结果，失败不改草稿。模型支持与否需在目标配置下验证。
- `P/pi-ai/dist/types.d.ts` 308 起定义 usage。`C/agent-session.js` 3635 起按整个文件累计助手、工具、独立 usage、分支摘要和压缩。分叉继承的历史不能再次作为新消耗计费。按实际角色会话与原始请求归集，避免重复累加流快照、最终消息和会话汇总。`src/usage.rs` 208 的命中率为 `cacheRead / (input + cacheRead + cacheWrite)`，零分母无值。`getContextUsage`（3690 起）按当前分支投影估算，压缩后尚无有效回复时 tokens 和 percent 为 null。累计用量不能推导当前窗口占比。

## 离线实测及边界

在 `tests/offline` 用 `env -i`、临时 HOME 与 `node --input-type=module` 加载上述安装包，无网络模型请求。以下为最小探针记录。

| 输入 | 实测结果 |
| --- | --- |
| `SessionManager.create` 写用户、助手、用户，按助手条目 `createBranchedSession`，分别 `open` | 原分支 3 条，新分支 2 条，叶 ID 保留，会话 ID 不同，父文件一致 |
| `runAgentLoop` 注入合成的工具请求与最终回复，在 emit 处记录，分别放行和阻止 | 放行顺序为 start → before → execute → after → end。阻止为 start → before → end 且 isError 为真。两者均有第二轮和 agent_end |
| `getSupportedThinkingLevels` 传非推理模型，再传推理模型且 low 映射 null、max 显式映射 | 分别为 off 和 off、minimal、medium、high、max |

探针只覆盖本地 SDK 和核心循环。重试、取消、Code Mode、RPC 及宿主结算依据源码，未在本次调查中端到端执行。仍需独立验证真实供应商流和计量、Hook 分叉恢复、桌面控件、跨任务停止与重启后的回执去重。
