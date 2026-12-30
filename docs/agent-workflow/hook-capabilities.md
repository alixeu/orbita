# Hook 能看到什么、能决定什么？

## Orbita 的 sample 是一次快照推理

[采样入口](../../src/workflow/sample.rs#L27)读取触发时已完整写入的 Pi JSONL 记录，校验父子链，保留源会话头。它启动临时 Pi 进程，指定 `--no-session` 和 `--no-tools`。[采样扩展](../../src/workflow/sample/extension.js#L23)通过 `buildSessionContext` 还原有效消息，去除工具声明，附加检查指令，再用来源模型调用一次 `streamSimple`。这条路径没有调用 Pi 的 `forkFrom`，也没有创建可续聊的子线程。临时进程与会话分叉是两个概念。

[工作流处理](../../src/workflow/lifecycle/jobs.rs#L351)会按调用 ID 为 `after_tool` 补齐尚未写入的结果，只修改私有副本。异步执行前先冻结记录。[同步结果](../../src/workflow/lifecycle/jobs.rs#L133)要求 `passed`，不通过时还需要 `feedback`。格式错误属于执行故障。异步返回建议，不能事后放行或拦截。

## Claude Code 的输入边界

[prompt](https://code.claude.com/docs/en/hooks#prompt-hook-configuration) 单次调用模型，默认超时 30 秒。实验性 [agent](https://code.claude.com/docs/en/hooks#agent-based-hooks) 启动子代理，[默认超时](https://code.claude.com/docs/en/hooks#timeouts) 60 秒，最多 50 轮。可用 Read、Grep、Glob，`dontAsk` 会拒绝需审批的命令。

两者用 `$ARGUMENTS` 插入事件 JSON，省略时追加。[`transcript_path`](https://code.claude.com/docs/en/hooks#common-input-fields) 指向异步写入的记录，可能滞后。agent 文档只说明传入 “your prompt and the hook's JSON input”，未承诺像 [fork](https://code.claude.com/docs/en/sub-agents#fork-the-current-conversation) 那样继承完整对话。

两者[共支持 12 个事件](https://code.claude.com/docs/en/hooks#prompt-based-hooks)，包括 `PreToolUse` 和 `Stop`。`PermissionRequest` 另支持 prompt，但它不能拒绝授权。两者[返回 `ok`](https://code.claude.com/docs/en/hooks#response-schema)，为假时须给 `reason`，效果因事件而异。工具调用前拒绝时，prompt 默认结束本轮，agent 反馈原因并继续。

## 对 Orbita 的建议

[Claude Code 支持五类处理器](https://code.claude.com/docs/en/hooks#prompt-based-hooks)，包括 `command`、`http`、`mcp_tool`、`prompt`、`agent`。各事件允许的处理器和决策不同。[后台执行](https://code.claude.com/docs/en/hooks#run-hooks-in-the-background)仅供 `command` 配置，不能阻止已经完成的动作。Orbita 的异步采样有自己的语义。

| 先确定什么 | 建议的最小能力 |
| --- | --- |
| 何时、对谁生效 | 声明事件、来源角色、工具和可选委派目标，预览命中或跳过原因。 |
| 需要什么输入 | 新规则默认提供本次事件，检查上下文一致性时显式选择会话快照。现有 `sample` 保持原行为，避免旧规则丢掉依据。 |
| 谁来检查 | 固定规则走代码，有语义判断才请求模型，需要读文件或运行测试才调用独立 Agent。 |
| 能改变什么 | 调用前可拦截，调用后可反馈，完成前可要求修订。需要用户授权的操作交给运行时单独核验。 |
| 如何处理异常 | 明确等待、超时、取消、重试和去重，分开记录业务拒绝与执行故障。按版本和调用 ID 追溯结果。 |

Pi 1.12.0 的 [Extension 事件文档](https://github.com/earendil-works/pi/blob/v1.12.0/packages/coding-agent/docs/extensions.md)说明 `tool_call` 可阻止执行或更改输入，`tool_result` 可以变换返回值，`tool_execution_end` 可观察未执行的调用。已对照仓库安装的 `tests/offline/node_modules/@earendil-works/pi-coding-agent/docs/extensions.md`。这是 Pi 的扩展能力，Orbita 的工作流配置仍须逐项实现并校验权限。

## 验证

[采样测试](../../src/workflow/sample/tests.rs#L25)共 6 项通过，其中单独运行了默认忽略的 Pi CLI 本地回环测试，核对单次请求及原记录不变。另有 [after_tool 测试](../../src/workflow/lifecycle/tests.rs#L356) 1 项通过。Claude Code 行为依据公开文档，未运行其客户端。
