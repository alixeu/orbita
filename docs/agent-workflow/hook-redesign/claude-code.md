# Claude Code Hooks 调研笔记

Claude Code 将触发、执行、裁决分开。事件限定处理器能做什么，匹配规则筛选本次要运行的处理器，宿主再按事件解释返回值。最容易误用的三个地方是把 `Stop` 当成会话关闭，把工具执行后的反馈当成回滚，以及把自动批准当成人工确认。当前参考页列出 **35 个事件、5 类处理器**，在常见的 command、http、prompt、agent 之外还有 `mcp_tool`。[生命周期](https://code.claude.com/docs/en/hooks#hook-lifecycle) · [处理器适用范围](https://code.claude.com/docs/en/hooks#prompt-based-hooks)

## 证据范围

2026-12-29 UTC 获取两份英文 Markdown 全文。下文 R、G 后的数字是该次下载的原始行号，网页链接指向滚动更新的章节。摘要用于识别版本，仓库未收录原文。

| 来源 | Last-Modified（UTC） | 行数 | SHA-256 |
| --- | --- | ---: | --- |
| [R · Hooks reference](https://code.claude.com/docs/en/hooks.md) | 2026-12-29 08:55:47 | 4722 | `80d52791e3386c353bb98c9abd07e14223451a7aa50bf273e2c4da566f9fd39a` |
| [G · Automate workflows with hooks](https://code.claude.com/docs/en/hooks-guide.md) | 2026-12-29 08:55:48 | 1108 | `1116ad08513cd9361ca1f28d047d9963ef1aeaebc23cc38dde314d7f6587f86e` |

当天 GitHub `releases/latest` 指向 [v2.1.358](https://github.com/anthropics/claude-code/releases/tag/v2.1.358)（12 月 24 日发布）。本机 `claude --version` 为 **2.1.319**。文档没有绑定这个本机版本或该发布标签。下文只把菜单体验标为实测，执行语义以参考页为准。公开源码证据固定到各仓库独立提交，未从 [Claude Code 公开树](https://github.com/anthropics/claude-code/tree/08bd28b3ed83384be527538d2451e99cdc5db250) 找到完整 CLI 调度器，不能据 SDK 推断其内部实现。

## `/hooks` 实测与配置来源

在 macOS 临时空项目中用 `env -i`、独立 `HOME` 和 `CLAUDE_CONFIG_DIR`、本地回环 API 地址与占位凭据启动终端 CLI。预置临时目录信任和以下用户设置，通过伪终端输入 `/hooks` 并按 Enter。

```json
{"hooks":{"PreToolUse":[{"matcher":"Bash","hooks":[{"type":"command","command":"true"}]}]}}
```

列表显示 `1 hook on 1 event` 和只读提示。`PreToolUse` 下显示 `[User] true`、`Bash · command`，末尾有 `All events`。再按 Enter 看到 `Command hook`、`PreToolUse · Bash`、用户设置路径和完整命令 `true`，底部指向实际配置文件并提示 Esc 返回。未发送模型任务，未测试真实授权弹窗、插件执行或重启。官方说明 `All events` 也展示未配置的事件。配置文件通常自动重载，列表未更新时可重启。检查执行结果另看 Ctrl+O、实际副作用和 `claude --debug` 日志。菜单出现只证明配置被发现。[R 786–800](https://code.claude.com/docs/en/hooks#the-%2Fhooks-menu) · [G 1034–1041、1091–1103](https://code.claude.com/docs/en/hooks-guide#check-what-a-hook-did)

- **来源叠加**。组织托管、用户 `~/.claude/settings.json`、项目 `.claude/settings.json`、项目私有 `.claude/settings.local.json` 和启用插件的 `hooks/hooks.json` 可同时生效。设置和插件规则也进入子代理。`allowManagedHooksOnly` 可收紧来源，托管强制启用插件有例外。下级 `disableAllHooks` 无法关闭托管规则。[R 279–315](https://code.claude.com/docs/en/hooks#hook-locations)
- **生命周期**。子代理 frontmatter 只在该代理运行时有效，其中 `Stop` 转为 `SubagentStop`。技能被调用后才注册，离开当前对话时清除。只有技能支持 `once`，首次成功后移除，失败、退出 2 或超时仍保留。自 2.1.304 起每个技能来源每会话最多 1024 个处理器，匹配器字符合计最多 16384，超限技能整组不注册。[R 478–492、742–784](https://code.claude.com/docs/en/hooks#hooks-in-skills-and-agents)
- **信任**。交互会话等待目录信任后才运行设置文件中的 Hook。`-p` 和 SDK 默认信任目录，仓库提交的设置可能直接运行本机命令。项目子代理 frontmatter 另有更严格规则。命令继承进程环境，需审查来源，避免把工具输入直接拼进 shell。[R 4643–4677](https://code.claude.com/docs/en/hooks#workspace-trust)

## 事件与匹配

外层 `hooks.<事件>[]` 内每组有可选 `matcher` 和 `hooks[]`。内层每个处理器单独配置 `type`、`timeout`、`statusMessage` 和可选 `if`。下表覆盖参考页全部事件，按匹配目标归类。[R 39–75、317–372](https://code.claude.com/docs/en/hooks#matcher-patterns) · [G 668–837](https://code.claude.com/docs/en/hooks-guide#filter-hooks-with-matchers)

| 匹配目标 | 事件 |
| --- | --- |
| 工具名，包括 `mcp__服务__工具` | `PreToolUse`、`PermissionRequest`、`PermissionDenied`、`PostToolUse`、`PostToolUseFailure` |
| 启动来源、初始化标志、结束原因、指令加载原因 | `SessionStart`、`Setup`、`SessionEnd`、`InstructionsLoaded` |
| 命令名、执行命令的工具 | `UserPromptExpansion`、`PreSkillShellCommand` |
| 代理类型 | `SubagentStart`、`SubagentStop` |
| 通知类型、错误类型、中断来源 | `Notification`、`StopFailure`、`Interrupt` |
| 配置来源、添加目录方式、监听文件名 | `ConfigChange`、`DirectoryAdded`、`FileChanged` |
| 压缩触发方式、目标模型规范名 | `PreCompact`、`PostCompact`、`PreModelSwitch`、`PostModelSwitch` |
| MCP 服务器名 | `Elicitation`、`ElicitationResult` |
| 不支持 matcher | `UserPromptSubmit`、`PostToolBatch`、`Stop`、`TeammateIdle`、`TaskCreated`、`TaskCompleted`、`CwdChanged`、`WorktreeCreate`、`WorktreeRemove`、`MessageDisplay` |

省略、空串、`*` 匹配全部。只含字母、数字、下划线、连字符、空格、逗号和竖线时按精确名称列表匹配，`Edit|Write` 不包含 `NotebookEdit`。其他字符进入无锚点的 JS 正则，`Edit.*` 会命中 `NotebookEdit`。`StopFailure` 与 `FileChanged` 的精确字符集更窄，只有竖线分隔，后者构造监听列表还需要字面文件名。

`if` 使用单条权限规则，例如 `Bash(git *)`，仅支持表中五个工具事件及 `PreSkillShellCommand`，其他事件加上它会跳过处理器。`Bash` 在前置和请求权限时也能拦截 Monitor 命令，批准或改写须显式覆盖 Monitor。技能内嵌 shell 与默认 `@` 文件注入可能根本不产生 `PreToolUse`，不能据工具日志认定所有读取均已审查。[R 445–506](https://code.claude.com/docs/en/hooks#match-monitor-commands) · [R 1978–1997](https://code.claude.com/docs/en/hooks#pretooluse)

## 处理器与协议

| 类型 | 输入与结果 | 一般默认超时 |
| --- | --- | ---: |
| `command` | shell 或带 `args` 的直接执行形式。stdin 收事件 JSON，stdout 给结果，stderr 给诊断，退出码参与裁决 | 600 秒 |
| `http` | POST 同一事件 JSON。2xx 空体表示无意见，2xx 对象按输出协议解析。纯文本、非 2xx、连接失败均按错误处理。头部变量需列入 `allowedEnvVars`，另受 URL 和环境变量策略约束 | 600 秒 |
| `prompt` | `$ARGUMENTS` 注入事件 JSON，可选 `model`，单次判断返回 `ok` 和拒绝理由 `reason`。在 Stop 类事件上 `impossible: true` 可结束无法满足的检查 | 30 秒 |
| `agent` | 实验性子代理，可 Read、Grep、Glob 等，最多 50 轮。沿用 `ok` 协议，拒绝按同事件 prompt 的 `continueOnBlock: true` 处理，不支持 `impossible` | 60 秒 |
| `mcp_tool` | 指定 `server`、`tool`，可用 `${tool_input.file_path}` 等构建 `input`。返回一个纯 JSON 文本内容项。连接中是否等待取决于事件，不会启动 OAuth。无法读取过大答复时 `PreToolUse` 拒绝调用 | 600 秒 |

依据 [R 460–670](https://code.claude.com/docs/en/hooks#hook-handler-fields)、[R 976–996](https://code.claude.com/docs/en/hooks#timeouts)、[R 1166–1178](https://code.claude.com/docs/en/hooks#http-response-handling)、[R 4432–4505](https://code.claude.com/docs/en/hooks#response-schema)、[G 859–967](https://code.claude.com/docs/en/hooks-guide#prompt-based-hooks)。`UserPromptSubmit`、`Interrupt` 和模型切换默认 30 秒，`MessageDisplay` 10 秒，`SessionEnd` 共享 1.5 秒预算。

[R 4342–4390 的完整适用矩阵](https://code.claude.com/docs/en/hooks#prompt-based-hooks) 可压缩为以下四组。

- 五类均可用的 12 个事件为 `PreToolUse`、`PostToolUse`、`PostToolUseFailure`、`PostToolBatch`、`PermissionDenied`、`Stop`、`SubagentStop`、`TaskCreated`、`TaskCompleted`、`TeammateIdle`、`UserPromptSubmit`、`UserPromptExpansion`。
- `PermissionRequest` 跳过 agent。prompt 的 `ok: false` 也不能直接否决请求。
- `Setup` 仅 command。`SessionStart` 支持 command 和 MCP，但启动、继续及恢复时 MCP 尚不可用，后续 `/clear` 或压缩再触发时才可调用。
- 其余 20 个事件支持 command、http、mcp_tool。

[公共输入 R 808–857](https://code.claude.com/docs/en/hooks#common-input-fields) 包含 `session_id`、`transcript_path`、`cwd`、`permission_mode`、`hook_event_name` 等，按需附带 `agent_id`、`agent_type`。工具事件以 `tool_use_id` 关联 `tool_name`、`tool_input` 和结果或错误。会话记录异步写入，Stop 取当轮结语优先用 `last_assistant_message`。

[输出 R 868–950、1179–1216](https://code.claude.com/docs/en/hooks#exit-code-output) 建议结构化结果只写一个 JSON 对象并退出 0，避免 shell 启动文本污染。`hookSpecificOutput.hookEventName` 要与事件一致。同步 `systemMessage` 面向用户，`additionalContext` 给模型，`continue: false` 结束当前轮，单独使用不会拦截工具。退出 2 的含义取决于事件。其他非零退出通常报告错误，但有效 JSON 在默认策略下可能仍被采用，不能把退出码当成唯一判据。

## 权限与副作用

1. **生成参数后**，`PreToolUse` 返回 `hookSpecificOutput.permissionDecision` 和 `permissionDecisionReason`。并发冲突按 `deny > defer > ask > allow`。`updatedInput` 整体替换参数并重新匹配权限规则，`defer` 忽略改写。`defer` 供 `-p` 调用方暂停和恢复，交互主会话回到普通权限流程。`ask` 可展示来源，auto 模式下宿主仍可能先拒绝高风险操作。[R 2211–2283](https://code.claude.com/docs/en/hooks#pretooluse-decision-control) · [R 2320–2400](https://code.claude.com/docs/en/hooks#defer-a-tool-call-for-later)
2. **权限边界**。常规设置和插件的 `allow` 不能越过拒绝规则、部分强制交互和计划模式限制。`deny` 在 bypass 模式仍生效。指南另列无托管配置及特定登录条件下 mod 可以推翻拒绝的例外。[G 986–1005](https://code.claude.com/docs/en/hooks-guide#hooks-and-permission-modes)
3. **即将询问时**，`PermissionRequest` 使用 `hookSpecificOutput.decision.behavior` 的 `allow` 或 `deny`。批准可带 `updatedInput`、`updatedPermissions`，`AskUserQuestion` 与 `ExitPlanMode` 需补齐输入。拒绝可带 `message`、`interrupt`。单独退出 2 不算拒绝。与 SDK `canUseTool` 并发时先裁决者生效。无人值守且无权限宿主时，普通待询问调用若未获批准会被拒绝。`Notification(permission_prompt)` 约等待六秒后才通知。[R 2413–2486](https://code.claude.com/docs/en/hooks#permissionrequest) · [G 436–478](https://code.claude.com/docs/en/hooks-guide#auto-approve-specific-permission-prompts)
4. **已经拒绝或执行后**，auto 的 `PermissionDenied.retry` 只提示模型可重试，无分类结论时忽略。`PostToolUse` 的顶层 `decision: "block"` 追加理由，`updatedToolOutput` 可改写模型看到的结果，磁盘写入仍然存在。逐工具回调可能并发，`PostToolBatch` 在整批结束、下一次模型调用前运行一次。[R 2588–2600](https://code.claude.com/docs/en/hooks#posttooluse-decision-control) · [R 2717–2828](https://code.claude.com/docs/en/hooks#posttoolbatch)
5. **MCP 询问另有协议**。`Elicitation` 和 `ElicitationResult` 处理服务器索取输入。结果 Hook 也会收到用户拒绝或取消，直接返回 `accept` 可能覆盖用户选择。[R 4264–4316](https://code.claude.com/docs/en/hooks#elicitationresult)

## 并发、失败和递归

- 同一事件的匹配项并行启动。跨设置文件相同处理器去重，插件和技能副本独立。prompt 与 agent 合计最多同时运行 12 个，排队时不计超时。拒绝无法撤销并行审计写入。文档给出权限优先级，未据此推定多份参数改写的合并顺序。[R 470–474](https://code.claude.com/docs/en/hooks#hook-handler-fields) · [G 529–559](https://code.claude.com/docs/en/hooks-guide#combine-results-from-multiple-hooks)
- 启动失败、超时、无效 JSON 等默认多为非阻断错误。command 和 http 自 2.1.295、MCP 自 2.1.328 可设 `onFailure: "block"`，按事件退出 2 的效果处理，`PermissionRequest` 特例为拒绝。后台、Stop、SubagentStop、TaskCompleted、TeammateIdle 不适用。SDK 的 `PreToolUse` 回调超时会阻断，Code Mode 还有独立规则。[R 992–996、1024–1084](https://code.claude.com/docs/en/hooks#block-the-action-when-a-hook-fails) · [逐事件退出表 R 1120–1165](https://code.claude.com/docs/en/hooks#exit-code-2-behavior-per-event)
- `async: true` 只用于 command，每次启动独立进程，不能追认或阻断已完成动作。后台 `additionalContext`、`systemMessage` 通常下轮交给模型，`asyncRewake` 退出 2 可立即唤醒空闲会话。[R 4533–4579、4633–4639](https://code.claude.com/docs/en/hooks#run-hooks-in-the-background)
- `Stop` 在正常收尾触发，顶层 `decision: "block"` 与 `reason` 让模型继续。先检查 `stop_hook_active` 可避免重复续跑。默认连续续跑八次后下一次阻断失效，调用工具即重置计数，故不能作为全局总预算。`StopFailure` 在 API 错误时替代 Stop，`Interrupt` 表示中断，二者除 `terminalSequence` 外忽略输出。公开资料未证实所有嵌套代理都有统一防重入屏障。[R 3119–3135](https://code.claude.com/docs/en/hooks#stop) · [G 1043–1059](https://code.claude.com/docs/en/hooks-guide#stop-hook-hits-the-block-cap)

## 公开代码能核实什么

| 固定版本的一手材料 | 可核实的行为 |
| --- | --- |
| [官方 Bash 校验示例 L55–79](https://github.com/anthropics/claude-code/blob/08bd28b3ed83384be527538d2451e99cdc5db250/examples/hooks/bash_command_validator_example.py#L55-L79) | 无效输入退出 1，无关调用退出 0，命中问题写 stderr 并退出 2。示例展示协议，未提供通用 shell 安全保证。 |
| Python SDK [注册 L565–588](https://github.com/anthropics/claude-agent-sdk-python/blob/6194733ee06e0a032d1c34afaafe0363d23aeb1e/src/claude_agent_sdk/_internal/query.py#L565-L588)、[回调 L867–886](https://github.com/anthropics/claude-agent-sdk-python/blob/6194733ee06e0a032d1c34afaafe0363d23aeb1e/src/claude_agent_sdk/_internal/query.py#L867-L886)、[并发说明 L2812–2824](https://github.com/anthropics/claude-agent-sdk-python/blob/6194733ee06e0a032d1c34afaafe0363d23aeb1e/src/claude_agent_sdk/types.py#L2812-L2824) | SDK 维护回调 ID 表，传给 CLI 匹配器及 ID，按 `hook_callback` 请求查表并等待回调，转换 Python 保留字字段。该提交传入 `signal: None`，不能假定已传递取消信号。 |
| 官方插件 Ralph Loop [声明](https://github.com/anthropics/claude-plugins-official/blob/c9308d8f85c0dd11919e9c9620743e5246980241/plugins/ralph-loop/hooks/hooks.json#L1-L15)、[脚本 L23–65](https://github.com/anthropics/claude-plugins-official/blob/c9308d8f85c0dd11919e9c9620743e5246980241/plugins/ralph-loop/hooks/stop-hook.sh#L23-L65)、[续跑 L166–191](https://github.com/anthropics/claude-plugins-official/blob/c9308d8f85c0dd11919e9c9620743e5246980241/plugins/ralph-loop/hooks/stop-hook.sh#L166-L191) | `${CLAUDE_PLUGIN_ROOT}` 定位 Stop 脚本，检查会话及迭代上限，更新状态，再把原提示放进 `reason` 并以 `block` 续跑。插件迭代计数和宿主连续阻断计数彼此独立。 |
| 官方插件 Security Guidance [配置 L26–99](https://github.com/anthropics/claude-plugins-official/blob/c9308d8f85c0dd11919e9c9620743e5246980241/plugins/security-guidance/hooks/hooks.json#L26-L99)、[处理 L4032–4109](https://github.com/anthropics/claude-plugins-official/blob/c9308d8f85c0dd11919e9c9620743e5246980241/plugins/security-guidance/hooks/security_reminder_hook.py#L4032-L4109) | 编辑后按会话、文件和规则原子标记已提示项，汇集 `additionalContext`。提交、推送和 Stop 可用 `asyncRewake` 做耗时检查，结果到达时动作可能早已完成。 |

## 对 Orbita 的启示

以下是设计推论。按[现有术语](../../../CONTEXT.md)，定义快照保留声明顺序，预览可显示来源、触发事件、匹配原因和等待方式。运行记录应另外给出实际处理器版本、耗时、失败类别、合并后的裁决和副作用回执。若引入并行检查，先规定互斥改写如何处理，并把超时、取消和未返回有效裁决分别记录。跨角色续跑需由运行时按根任务计数。异步通知、模型通过、用户确认和已完成的业务动作各自保留证据。
