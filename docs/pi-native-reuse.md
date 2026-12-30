# orbita 可以复用哪些 Pi 能力

**Pi 提供本机工具和 Code Mode。** orbita 调度任务，核验业务操作并保留交付回执。原生联网搜索由模型服务执行。

当前 Pi 版本由[离线依赖清单](../tests/offline/package.json)指定，[锁文件](../tests/offline/package-lock.json)固定 `@earendil-works/pi-coding-agent`、`pi-ai` 和 `pi-agent-core` 的同一版本。下文 `docs/`、`dist/`、`examples/` 相对 `pi-coding-agent` 包，另两包单独标明。离线实测使用 Node 22.22.3、`createAgentSession`、`SessionManager.inMemory()`、模拟模型回复与合成 Responses 事件，加载了仓库的 [pi-tools.ts](../assets/pi-tools.ts)。最初调研在 Pi 1.9.1 和 1.11.0 上验证了下文的 Responses 回环链路。未调用线上模型，未验证具体账号的联网权限。

## 已删除的重复实现

- **工具历史。** [扩展](../assets/pi-tools.ts) 只写入技能、模板和扩展等资源名。Pi 自己在系统消息中记录 `toolsRemoved`、`toolsAdded`，先删后加，包含一轮内临时加载的工具。[归档](../src/export.rs) 按父记录和压缩边界还原声明。工具执行情况仍看调用及其回执。依据见 `docs/session-format.md`、`pi-agent-core/dist/agent-loop.js` 的 `declareToolChanges` 和 `pi-ai/dist/utils/transcript.js` 的 `getCurrentTools`。见[资源快照测试](../tests/web-research.cjs)和归档单测。
- **单次采样。** [sample::run](../src/workflow/sample.rs) 仅保留 `--no-tools`，删除被覆盖的 `--no-builtin-tools`。实测两种启动方式注册工具数都是零。启动选项不会清洗旧会话，[采样扩展](../src/workflow/sample/extension.js) 仍从会话副本构建上下文，移除历史工具声明后调用 `modelRegistry.streamSimple`。见[采样测试](../src/workflow/sample/tests.rs)和 `dist/core/sdk.js`。
- **文件和命令。** [普通会话](../src/workflow/chat/rpc.rs)和工作流使用 Pi 原生文件工具和 Bash。任务工作区保留 `list_files` 的草稿与项目目录合并和 `measure=true` 计量，以及 `read_input` 的输入校验。运行时在启动前记录基线，在交付时核验结果。见[文件工具测试](../tests/workspace-tools.mjs)。

## 会话工具和联网搜索

**启动。** [受管会话](../src/pi.rs)按阶段提供本机工具和协作、证据、决策、提交等协议工具。工作流角色和具名聊天助手可用 [tools](../src/workflow/capabilities.rs) 缩小可选集合。省略时沿用原集合，`{}` 关闭全部可选项。启用工具的会话保留 `codemode`，直接调用与脚本内调用共用同一份可用工具列表。纯结构化探测保持无工具。

**协作库起草与输入框 Hook。** [桌面端](../app/src/engine/authoring.rs)通过 [Pi 模型接口](../app/src/engine/authoring/text.mjs)单次请求，不加载项目会话历史或工具。工作流的 `sample` 另从来源会话副本构建上下文。

**Code Mode。** 脚本沿用 Pi 原生 `ctx`，可以调用同一会话中的本机工具和业务工具。脚本与子调用分别计入工具预算。见[扩展测试](../tests/workflow-tools.cjs)和[离线端到端测试](../tests/workflow-pi-offline.py)。

**本机权限。** 开放 Bash 或写入工具时，审核员和 Agent Hook 同样能以当前系统用户的权限执行命令或写入文件。运行时独立校验任务归属、复核和交付回执。详见[工作流指南](agent-workflow/README.md#pi-codemode)。

**联网搜索。** `dist/core/tools/index.js` 与 `dist/extensions/index.js` 均未提供 `web_search`。实测 `pi-ai/dist/api/openai-responses-shared.js` 的 `convertResponsesTools` 把同名普通工具编码为 `type: "function"`。Loop 的 `registerNativeSearch` 用 `before_provider_request` 注入 `{type: "web_search"}`，只走 `openai-responses` 和 `openai-codex-responses`。合成流中 `provider_stream_event` 收到已完成的 `web_search_call` 和 `url_citation`，Loop 生成一条来源回执，`processResponsesStream` 输出的助手文本块没有引用标注。原始事件不持久化，见 `docs/extensions.md` 的同名事件。

在本地模拟 Responses 服务上，两版 Pi CLI 各跑了两轮独立会话，均只向 `/v1/responses` 声明 `web_search`。没有搜索时，扩展回传 `searched: false` 和空来源。服务返回已完成的搜索和一条引用时，扩展回传 `searched: true` 和对应 URL。[扩展测试](../tests/web-research.cjs) 还覆盖了失败事件和错误归因。[运行时回归](../src/pi.rs) 验证普通模式允许不搜索，强制引用模式拒绝缺少来源及伪造的链接。

[角色配置](../src/workflow/config.rs) 的 `web_search: true` 只控制提供商原生搜索路由。加 `after_agent` 的 `collect_citations` 才强制正文出现可核验 URL，并逐条匹配提供商回执。见[来源过滤](../src/pi/research.rs)和[引用检查](../src/workflow/lifecycle.rs)。

## T3 Code 的工作流经验

对照 T3 Code 提交 `46297a77e618`。使用其 `packages/provider-pi/src/server/mcpExtension.ts` 生成的扩展和本地模拟 MCP 服务，Pi 1.9.1 和 1.11.0 均先看到三个编排工具，通过原生搜索找到第四个。只查找时没有执行工具。

- **等待和恢复。** T3 的 `apps/server/src/workflows/workflowAgent.ts` 先按运行、步骤、轮次登记等待，再监听结果，恢复后从等待记录继续。Loop 的[普通会话](../src/workflow/chat/driver.rs)用持久化收件箱和调用回执恢复，[工作流](../src/workflow/threads/messages.rs)按任务版本、父子代次和结果引用去重。两者都能避免重复通知，保留现有记录即可。
- **任务与单轮结束分开判断。** T3 长驻会话收到 `agent_settled` 后还会用 `get_state` 排除追加消息和压缩竞态。Loop 每轮启动单独的 RPC 进程，[普通会话](../src/workflow/chat/rpc/turn.rs)和[工作流](../src/pi.rs)都验证本轮已经启动、工具回执和结算情况。根任务能否结束仍由交付条件和独立复核决定。没有为此增加第二个调度器。

## 已复用的能力与仍需本地处理的部分

| 场景 | Pi 提供 | Loop 保留 |
|---|---|---|
| 会话与消息 | `--session` 续接，`sendMessage` 产生可入上下文的 `custom_message`，`appendEntry` 的 `custom` 仅供记录。`steer` 的 `queued` 只确认入队。见 `docs/session-format.md`、`docs/rpc-commands.md`。 | `pi-tools.ts` 的 会话事件和资源快照 已分开。保留 [Steering::observe](../src/pi/steering.rs) 按 `message_end` 确认进入会话，以及[跨会话投递](../src/workflow/threads/messages.rs)与去重。 |
| 用户决策 | `ctx.ui.input/select/confirm/editor` 经 RPC 按 ID 等待本次应答。见 `docs/rpc-extension-ui.md`。 | [普通会话](../src/workflow/chat/rpc/turn.rs) 用 `input` 传工具请求。[request_decision](../src/workflow/decision.rs) 还要持久化多题、部分答案、挂起和重启恢复，按请求与任务版本校验。 |
| 工具拦截 | `tool_call` 可阻止执行，`tool_result` 可改结果。实测被阻止的调用仍有 `tool_execution_start/end`，没有 `tool_result`。见 `docs/extensions.md`、`pi-agent-core/dist/agent-loop.js`。 | [Events::tool](../src/pi/workflow.rs) 从 RPC 事件触发[工作流规则](../src/workflow/hooks.rs)，启动通知不能充当执行前授权。 |
| 子代理 | `examples/extensions/subagent/index.ts` 的 `runSingleAgent` 以 `--mode json -p --no-session` 启动独立 Pi，属于示例扩展。 | [普通助手](../src/workflow/chat/driver.rs) 和[工作流委派](../src/orchestration/delegation.rs) 仍需管理并发名额、角色、引用和任务身份。[调用回执](../src/workflow/chat/calls.rs) 还负责重放去重和取消。 |
