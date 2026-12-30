# Pi 1.12.0 与 Orbita Hook 的执行边界

**要在本机工具产生副作用之前拒绝调用，Pi 已有可等待的 `tool_call`。** Orbita 主工作流目前从 RPC 的 `tool_execution_start` 生成 `before_tool`。这条通知没有等待 Rust 批准的应答步骤。Rust 可以阻止自己接下来受理的业务操作，也可以拒绝本次结果，但仅凭这条通知无法保证 Pi 尚未执行 `write` 或 `bash`。另一个容易混淆的边界是 `agent_before_settle`，它能让同一会话再请求模型，工作流候选是否成立仍由 Rust 判断。下文分别列出实现、可复用接口和验证范围。

## 取证基线

- [离线清单](../../../tests/offline/package.json#L5)和[锁文件](../../../tests/offline/package-lock.json#L7-L96)固定 `@earendil-works/pi-coding-agent`、`pi-agent-core`、`pi-ai`、`pi-codemode` 为 **1.12.0**。本机四包的 `package.json` 第 3 行均已核对。[check.sh](../../../check.sh#L115-L132)比对安装版本和非可选依赖的缓存完整性字段。生产启动取配置的 `pi_bin` 或 PATH 上的 `pi`，见 [pi_command](../../../src/pi.rs#L113-L155)。离线锁不能证明任意用户机器的版本。
- 本文引用当前有未提交改动的工作区。基底 `c896589e81d83aa2610dc0f3daca9492e2009789`，读取时 `git hash-object` 得到 [assets/pi-tools.ts](../../../assets/pi-tools.ts) 的 `0768790bb2961136b1cb66346a800aa3bcd89a3f`、[src/pi.rs](../../../src/pi.rs) 的 `a14f78269c5166da57fd2243e25f12e91b404024`、锁文件的 `7315e01c0b6fa781edc625b50ba2e6aa82286ef9`。不能只按基底提交回查。
- Pi 引用均为安装包内一手文档、声明和实际执行的 JS，行号从 1 开始。以 `tests/offline/node_modules/@earendil-works/` 为根，`P` 指 `pi-coding-agent/dist/`，`D` 指 `pi-coding-agent/docs/`，`A` 指 `pi-agent-core/dist/`。下文 `S`、`R`、`T`、`M` 分别指 `P/core/agent-session.js`、`P/core/extensions/runner.js`、`P/core/extensions/types.d.ts`、`P/core/session-manager.js`。安装包可由锁文件的 `resolved` 和 `integrity` 定位，避免引用滚动更新的上游主分支。

## 从进程到一次执行

```text
Rust 创建临时 context.json 和 pi-tools.ts，指定 --session、工具、模型
  → pi --mode rpc → createAgentSessionFromServices → createAgentSession
  → Agent + AgentSession → runRpcMode → subscribe → bindExtensions
  → Rust 取得 get_state / get_commands，核验身份和扩展，发 prompt
  → Pi 处理输入，进入一次或多次底层 Agent 循环
  → Pi 发 agent_settled → Rust 校验本次调用和业务证据 → 可能产生候选
```

依据为 [Rust 启动参数](../../../src/pi.rs#L2077-L2111)、[握手](../../../src/pi.rs#L2326-L2393)、[事件泵](../../../src/pi.rs#L3449-L3503)，以及 `P/main.js:673–805,865–867`、`P/core/agent-session-services.js:136`、`P/core/sdk.js:70–82,247–317`、`P/modes/rpc/rpc-mode.js:235–253,319–345`。SDK 可直接嵌入 Node/Bun。裸 SDK 不自动装载 CLI 的 Code Mode、工具搜索和 MCP，需通过资源加载器提供扩展并绑定。更换会话后要重绑订阅，销毁后旧 `ctx` 失效。见 `D/sdk.md:3–16,40–60,96–116`。

| 宿主路径 | 真实边界与差异 |
| --- | --- |
| 主工作流角色 | [RPC_ARGS 与原生工具](../../../src/pi.rs#L39-L54)关闭自动扩展、MCP、技能、模板和上下文文件，显式加载适配器，每次启动重设工具。`doctor` 清空工具。`loop_session_start` 触发身份核验及 `before_agent`，早于发提示。`after_agent` 仅对指定阶段和状态、有正文且没有派单的候选发出，研究还要先通过它才能提交。见 [启动回调](../../../src/pi.rs#L1535-L1546)、[Events](../../../src/pi/workflow.rs#L415-L453)、[finish](../../../src/pi/workflow.rs#L520-L554)。 |
| 普通聊天 | [run_chat](../../../src/workflow/chat/rpc.rs#L172-L192) 与 [Policy::Chat](../../../src/workflow/chat/rpc.rs#L234-L285) 以 `+工具名` 保留操作者扩展并排除 `tool_search`。适配器在 `session_start` 补回 `codemode`，注册实时协作工具后返回。聊天委派和计划走实时调用。见 [适配器入口](../../../assets/pi-tools.ts#L405-L421)、[分流](../../../assets/pi-tools.ts#L481-L495)。 |
| 额外 `agent:<角色>` Hook | [run_hook](../../../src/workflow/chat/rpc.rs#L149-L170) 借用聊天 RPC，使用独立会话、显式系统提示和任务协作 schema，禁用证据工具。[on_call](../../../src/workflow/hook_agent.rs#L219-L295) 在 Rust 调用 `tools::call` 两侧执行工具 Hook，按调用 ID 和摘要去重。原生文件与 Shell 调用在 [Turn::record](../../../src/workflow/chat/rpc/turn.rs#L264-L337) 校验配对和预算，未逐个进入这个 `on_call`。不能假设与主角色的工具 Hook 覆盖相同。[真实 Pi 用例](../../../src/workflow/hook_agent/tests.rs#L52-L121) 中脚本写、读、查 Thread，只产生一条业务工具记录，见 [模拟提供商](../../../src/workflow/hook_agent/offline-provider.mjs#L19-L42)。 |
| `sample` | [独立进程](../../../src/workflow/sample.rs#L117-L170) 禁用工具。[专用扩展](../../../src/workflow/sample/extension.js#L6-L46) 在 `session_start` 核对模型，从副本 `buildSessionContext → convertToLlm`，去掉系统消息中的工具变更，追加临时输入，以 `streamSimple(..., {maxRetries: 0})` 取一次结果和用量。没有启动来源 Agent 循环。 |

## 事件能改变什么

Pi 内部 `pi.on` 的返回值由各自的分发器处理。`AgentSession.subscribe` 是对外通知，`_emit` 调用监听器而不等待其返回值。RPC 把公开事件写到 stdout，另等输出流背压。两者并不构成扩展回调的远程实现。见 `R:774–854`、`S:741–750,857–875`、`P/modes/rpc/rpc-mode.js:235–253`、`D/json.md:43–58`。完整事件重载见 `T:1260–1300`。

| 时间点 | Pi 可以做的事 | 复用限制与依据 |
| --- | --- | --- |
| 输入与发起 | 扩展命令可先消费输入。`input` 可放行、转换或处理，`before_agent_start` 可追加自定义消息、替换本轮系统提示。 | `agent_start` 属于底层循环，可能重复。Orbita `/orbita-protocol` 校验事件 ID 或重试 ID，再 `sendMessage(..., {triggerTurn:true})`，不能当作通用用户输入。`D/extensions.md:310–336,1115–1121`、`S:1617–1645,1731–1743`、[协议命令](../../../assets/pi-tools.ts#L423-L442)。 |
| 每次模型请求 | `context` 变换非系统消息，`context_with_system` 可调整含系统消息的投影，`before_provider_request` 可改载荷。 | 删除系统消息可能丢失工具声明。提供商事件取决于传输支持。[原生搜索](../../../assets/pi-tools.ts#L85-L154) 仅对支持的 Responses API 注入 `web_search`，依据搜索完成、结构化引用和响应终态走 `citations`。提供商搜索不经过本机工具事件。`D/extensions.md:352–371,827–844`。 |
| 一条消息 | `message_end` 可替换同角色消息。适配器据 assistant 的直接调用列表预判 `delegate_task(mode=wait)`。 | 此时可能尚未执行工具。先调用扩展，再通知订阅者，再追加到 SessionManager。不能假定收到通知就能从 JSONL 读到该消息。`R:879–914`、`S:857–875`、[批次判断](../../../assets/pi-tools.ts#L485-L495)。 |
| 一轮模型回复及工具完成 | 扩展 `turn_end` 在消息落盘后看到 `messageEntryId`、`toolResultEntryIds` 和上下文预览。可提议 `custom`、`custom_message`、`context_edit`、`compaction` 及 `continue`。 | 处理器依次看前一份提案，返回字段会替换该字段，追加须保留先前条目。异常会上报，后续处理器仍运行。整份校验，落盘无事务保证。公开 `turn_end` 的字段较少。`D/extensions.md:715–750`、`R:774–819`、`S:607–621,717–741`。 |
| 底层循环结束至最终空闲 | `agent_end` 后可能重试、压缩或继续排队消息。`agent_before_settle` 可追加条目并请求再执行，须有可运行上下文。`agent_settled` 仅通知，带 `aborted`。 | 提前取消可以跳过前者，在处理期间取消仍可能写入合法条目。`continue:false` 无法清除已排队工作。Rust 还检查派单批次、未完成调用、协议事件和中止状态。`S:1590–1613,1703–1729`、`D/extensions.md:663–695`、[结算](../../../src/pi.rs#L2666-L2682)、[事件泵](../../../src/pi.rs#L3274-L3294)。 |

## `ctx`、SessionManager 和会话副本

- 普通事件拿到 `ExtensionContext`，含 `ui`、`mode`、`hasUI`、`cwd`、只读 `sessionManager`、模型与注册表、运行信号、取消、压缩和队列查询。命令另有 `waitForIdle`、新建、切换和分叉等操作。只有工具 `execute(id, params, signal, onUpdate, ctx)` 的 `ExtensionToolContext` 额外提供 `tools`、`executeTool`。`createToolContext` 用 `Object.defineProperties` 添加非枚举属性并绑定父 ID 和默认信号。展开复制 `ctx` 会丢掉这些属性，还会把动态 getter 固定为当时的值。见 `T:239–335,491–565`、`R:628–743`、`P/core/extensions/wrapper.js:8–14`。
- 持久会话可以 `open` 指定文件，`inMemory` 可从外部条目构造。新建文件通常等第一条用户或助手消息才写出。Orbita 聊天用 `persist_noclobber` 预建 v3 头，复用前检查文件、目录和 ID。已启动会话用 Pi `sessionId` 作 `thread_id`，派单预留的节点 ID 可能随后变化。见 `M:816–846,1371–1416`、[会话头](../../../src/workflow/chat/rpc.rs#L97-L140)、[预留与实际会话测试](../../../tests/workflow-pi-offline.py#L283-L309)。
- `getBranch()` 取当前叶子的祖先链。`buildSessionProjection()` 处理压缩和上下文编辑，`buildSessionContext()` 取投影后的消息、思考级别和模型。全文件、当前分支、模型实际看到的请求各有不同。`appendEntry` 保存扩展状态，`custom_message` 可进上下文。Orbita 只在资源名称改变时写 `pi-loop.context`。见 `M:124–146,173–232,258–288,946–960,999–1015,1114–1145`、[资源快照](../../../assets/pi-tools.ts#L443-L461)、[去重测试](../../../tests/web-research.cjs#L183-L211)。
- [取样快照](../../../src/workflow/sample.rs#L27-L86) 按打开时长度复制完整行，校验父链。[after_tool 补录](../../../src/workflow/lifecycle/jobs.rs#L350-L397) 若副本中缺该调用，追加脱敏的合成 `toolResult`，外层 `isError` 固定为 `false`。嵌套调用本身没有独立持久消息，且主工作流已缩减结果。故这份副本不能保证等同于原始子工具输出或其真实错误状态。异步取样要保留触发时副本，不能临执行才重读最新文件。

## 工具调用与 Code Mode

```text
模型直接调用                         脚本 tools.<name>(args)
Agent Loop                           → 原生 ctx.executeTool
  │                                  → NestedToolCallRunner 分配子 ID
  └──────────────┬───────────────────┘
                 ↓
  tool_execution_start（原始参数，记尝试）
    → 查工具、准备参数、校验 → tool_call（可阻止）
    → execute → tool_result（可修改结果）
    → tool_execution_end（完成或报错）
       ├─ 直接调用 → toolResult 消息
       └─ 子调用 → 返回脚本，摘要随父 toolResult 保存
```

依据为 `A/agent-loop.js:372–463,477–534,551–654`、`S:427–517,816–830`、`P/extensions/codemode/execute.js:477–505`、`P/core/nested-tool-calls.js:93–176`。

1. **拦截和审计分开。** 未知工具、参数错误、预先取消可跳过 `tool_call`，阻止执行后跳过 `tool_result`，仍会有失败的结束事件。执行体抛错会转成错误结果并经过 `tool_result`。`tool_call` 首次 `block:true` 短路，异常也能阻止执行。修改参数要原地改 `event.input`，不会再次按 schema 校验。`tool_result` 可改内容、详情、结构化结果、错误位和用量，异常被报告后继续，不能借此回滚写入。见 `R:915–987`、`T:1140–1176`、`D/extensions.md:973–987`。
2. **并发与结束。** 直接批次有任一 `sequential` 工具就整批串行，否则按序预检、并发执行、按原顺序生成结果消息。非空批次全部结果 `terminate:true` 才停止因工具调用产生的续轮。嵌套执行另用队列串行化要求独占的调用，不能据此推断所有兄弟和外层调用互斥。适配器从子结束事件记住 `terminate` 并传给父脚本，即便脚本丢弃结果。它没有给任意同批原生兄弟补 `terminate`。见 `A/agent-loop.js:168–185,372–463`、`P/core/nested-tool-calls.js:113–155`、[父脚本处理](../../../assets/pi-tools.ts#L326-L389)、[混合批次测试](../../../tests/workflow-tools.cjs#L229-L265)。
3. **工具可见性。** `ctx.tools` 包含激活的 `direct` 以及注册的 `codemode`、`deferred`，排除 `model-only`。不能仅查模型声明判断脚本能调用什么。Orbita 显式 `mode:"on"`、`models:false`、`inlineBudget:0`，保留直接工具和原生 `ctx`，禁止过期父调用与递归。`appendEntry` 空实现仅传给 Code Mode，丢弃 `store()` 写入，分支已有 `codemode-store` 则拒绝。见 `S:1286–1296`、[适配器](../../../assets/pi-tools.ts#L334-L375)、[真实 SDK 装载](../../../tests/codemode.mjs#L80-L131)。
4. **预算和取消。** 外层及嵌套尝试共用本次扩展实例的 `max_tool_calls`，正数时开始事件扣额，按 ID 分配许可，调用时消费，结束时清除。每脚本最多 64 次嵌套，第 65 次开始即触发取消。合并调用方信号，限制 30 秒、4096 输出 token，额外拒绝非文本或序列化内容超过 65536 字节的结果。见 [脚本限制](../../../assets/pi-tools.ts#L326-L403)、[共享预算](../../../assets/pi-tools.ts#L463-L481)、[失败与取消测试](../../../tests/codemode.mjs#L215-L294)。
5. **证据完整性。** Pi 子 ID 形如 `parent/1`，以事件的 `parentToolCallId` 为准。`nestedCalls` 记录调用、状态、耗时和有限错误文本，最多 256 项，参数单项 8 KiB、总计 32 KiB，超出可能省略并标记 `complete:false`。它没有完整子结果。Orbita 清空脚本 `details`，Rust 核对活动父子、参数、工具名单和完成顺序。见 `P/core/nested-tool-calls.js:11–78,96–176`、[Rust 配对](../../../src/pi.rs#L3290-L3375)、[伪造与错配测试](../../../src/pi.rs#L4407-L4501)、[跨 JSONL 与数据库核验](../../../tests/fixtures/workflow-pi/codemode.py#L42-L84)。

## Rust 如何接收工具与交互

主角色的 [事件分派](../../../src/pi.rs#L1461-L1533) 将通过 `session.record` 的开始和结束帧传给 [Events::tool](../../../src/pi/workflow.rs#L451-L494)。委派目标从同一调用的开始帧恢复。`update_plan` 只有在核对 token、启动记录、成功状态并保存规范化计划后才发 `after_tool`。脚本和子调用的 Hook 参数通常缩为 `{}`，委派保留 `role`，结果仅保留 `isError`。**在 Rust 同步执行处理器，只保证该 Rust 路径等待返回。** 若新设计要求本机工具先获准再执行，可在扩展 `tool_call` 内等待专用宿主应答并对缺失应答明确阻止。现有业务路由有名称、参数和活跃调用校验，不能直接当作任意工具的通用审批通道。

`ctx.ui.input(title, placeholder, {signal})` 在 RPC 模式产生 `extension_ui_request`，以传输 `id` 匹配 `extension_ui_response`。`hasUI` 此时为真，`custom()` 仍不可用。Orbita 用标题 `orbita:<路由>:<token>` 和 JSON 占位文本作机器通信。传输 ID 只对应一次应答，工具 `call_id` 才关联执行。Rust 对 `workflow` 按 schema 比对原始与规范化参数，对 `orch` 要求委派参数完全一致。见 `D/rpc-extension-ui.md:3–25,65–80,174–198`、`P/modes/rpc/rpc-mode.js:44–92,625–640`、[事件泵](../../../src/pi.rs#L3156-L3259)、[参数匹配](../../../src/workflow/tools.rs#L10-L65)。

| 路由或工具 | 应答与后续效果 |
| --- | --- |
| `workflow` | [实时工具](../../../assets/pi-tools.ts#L165-L215) 返回 `details.workflow`，失败报 `isError`，不再登记为待结算写操作。[Events::call](../../../src/pi/workflow.rs#L495-L519) 注入宿主会话，转 [call_with_tools](../../../src/workflow/tools.rs#L185-L256)。 |
| `orch`、计划和一般操作 | [委派](../../../assets/pi-tools.ts#L769-L798) 核对 `staged`、`recorded:false`、模式、让出标志及 ID 配对。[Rust 预留](../../../src/pi.rs#L1153-L1185) 后仍需核对完成帧和批次。工作流 [计划](../../../assets/pi-tools.ts#L495-L575) 返回 `token,todos`，一般操作返回 `token,operation`。预留不代表已启动。 |
| 专用业务路由 | [编辑器](../../../assets/pi-tools.ts#L645-L687) 串行处理，支持图文和结束提示。[提交、记忆、探测](../../../assets/pi-tools.ts#L750-L810) 各有应答格式。`probe_check` 直接发参数。[候选复核](../../../assets/pi-tools.ts#L811-L894) 区分缺项、冲突、已记录和修订，核对回执 ID。工具执行成功仍可能 `accepted:false`。 |
| 本机文件和证据 | [工作区覆盖](../../../assets/pi-tools.ts#L217-L324) 优先草稿，`read_input` 核对摘要，合格 `read` 才附 `source_read`。[证据查阅](../../../assets/pi-tools.ts#L576-L633) 查随附记录或只读 SQLite。工作目录不限制本机权限，[实际测试](../../../tests/workspace-tools.mjs#L51-L91) 可写目录外文件并经链接读取。 |

### 真人答题与模型继续执行

- **主角色**收到 `waiting:true` 时，[事件回调](../../../src/pi.rs#L1137-L1152) 直接返回 `decision::Waiting`。[request 与 park](../../../src/workflow/decision.rs#L166-L300) 记录来源、请求和恢复阶段。[桌面表单](../../../app/src/desktop/work/decision.rs#L67-L164) 提交后经 [Model](../../../app/src/model.rs#L763-L797) 和 [engine::answer](../../../app/src/engine.rs#L340-L352) 进入 [decision::answer_in](../../../src/workflow/decision.rs#L329-L389)，合并部分答案，整批完成才恢复。
- **聊天及共用 RPC 路径**在 `on_call` 返回等待时直接返回报告，早于普通 UI 应答入队。未识别的第三方阻塞对话会收到取消。见 [Turn::tool 与 record](../../../src/workflow/chat/rpc/turn.rs#L140-L231)。[脚本等待单测](../../../tests/codemode.mjs#L133-L178) 模拟 UI 把等待值交回扩展，证明父脚本传播结束标志，不能用它推断生产等待路径必经正常 `agent_settled`。聊天跨进程的部分答复、顺序恢复和重复提交拒绝见 [real_pi](../../../tests/workflow_pi.rs#L66-L128)。
- **运行中追加指导**可用 `steer`，在当前回复及工具之后送入。`followUp` 等待已有工作处理完。忙时 `prompt` 需要指定行为。排队、被扩展消费和实际送达应分开记录。见 `D/sdk.md:64–70`、`S:831–856`、[Rust 引导回执](../../../src/pi.rs#L3266-L3273)。

## 验证范围

本次使用 Node.js 22.22.3 和锁定安装，在临时 HOME 下运行 `node --test tests/workflow-tools.cjs tests/codemode.mjs`，34 项通过。以仓库外临时目录为工作目录运行 `tests/web-research.cjs`，27 项通过。`node tests/workspace-tools.mjs tests/offline/node_modules/.bin/pi` 返回 Pi 1.12.0 工作区检查通过。CJS 用例在 PATH 首位使用 `tests/offline/node_modules/.bin`。

[workflow-tools.cjs](../../../tests/workflow-tools.cjs#L34-L107) 和 [web-research.cjs](../../../tests/web-research.cjs#L116-L181) 模拟扩展宿主。[codemode.mjs](../../../tests/codemode.mjs#L22-L105) 混合使用模拟上下文和实际 `createAgentSession`，后者直接调用工具，没有完整模型循环。本次另以已存在的工作区探针对 `A/agent-loop.js:477–534,558–630` 的 `runToolCall` 做了五种检查。缺参跳过前后回调，阻止保留 `terminate`，返回 `updatedInput` 无效，原地改值直接传到执行体，执行抛错仍进入后处理。

仅阅读、未重跑 Rust 集成和桌面测试。[离线模型脚本](../../../tests/workflow-pi-offline.py#L178-L360)、[Hook 声明](../../../tests/fixtures/workflow-pi/codemode.yaml#L6-L15) 和 [跨层断言](../../../tests/fixtures/workflow-pi/codemode.py#L42-L84) 覆盖真实 Pi 的嵌套读写、受限预算、会话续接以及异步 `github_sync` 事件关联。它们没有证明同步 Rust `before_tool` 能在原生工具写入前阻止副作用。若要验证这一点，应在隔离目录用可观察的文件写入，分别阻塞直接与嵌套调用的审批应答，检查应答前和拒绝后文件均未创建，并核对失败帧及业务回执。
