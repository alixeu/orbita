# 交叉核验记录

基线为本次工作区，HEAD `c896589e81d83aa2610dc0f3daca9492e2009789` 加未提交内容。当前桌面在 `app/src/desktop/`，只读 HEAD 会漏掉这部分。未覆盖、提交或回滚已有改动。下列观察只适用于该工作区和测试锁定版本。已有[交互调研](../hook-ux-research.md)提供了角色入口、试算与回执的线索，本次重新核查底层保证。

## 真实的拦截点

1. [Pi agent-loop.js](../../../tests/offline/node_modules/@earendil-works/pi-agent-core/dist/agent-loop.js#L385) 先发 start 再准备入参。缺少工具、参数错误等可能根本到不了 `tool_call`。在 [RPC 输出](../../../tests/offline/node_modules/@earendil-works/pi-coding-agent/dist/modes/rpc/rpc-mode.js#L240) 写事件及等待输出缓冲区可写，都没有收到 Rust 同意执行的含义。
2. [Orbita 消费事件](../../../src/pi.rs#L1468) 触发 [Events::tool](../../../src/pi/workflow.rs#L452)，按角色、工具预筛。嵌套调用缩减内容，保留委派角色，结果只给错误标记。对比[已有工作流请求](../../../assets/pi-tools.ts#L182)显式等待 `ctx.ui.input`。因此仅依据 start 处理顺序无法证明本机写入之前已经通过检查。这里是协议分析，没有复现真实越权写入。已有宿主业务请求和结算检查仍有效。
3. [类型定义](../../../tests/offline/node_modules/@earendil-works/pi-coding-agent/dist/core/extensions/types.d.ts#L1033)和 [AgentSession](../../../tests/offline/node_modules/@earendil-works/pi-coding-agent/dist/core/agent-session.js#L428) 明确支持就地改 `event.input`。在仓库根运行 `node docs/agent-workflow/hook-redesign/pi-probe.mjs`，直接调用锁定依赖的 `runToolCall`，只使用内存 echo 工具。此探针只验证底层函数，不代表整个 RPC 或桌面已支持改参。

| 输入或动作 | 实际顺序与结果 |
|---|---|
| 缺少必填数字 | 没有 before、execute、after，返回错误 |
| before 阻止并终止 | 只有 before，错误与 terminate 均为真 |
| before 返回 updatedInput | execute 收到原值 1，随后 after 成功 |
| 原地把数字改为字符串 | execute 收到错误类型字符串，随后 after 成功 |
| execute 抛出异常 | after 收到 isError，返回错误 |

所以审计必须能记录被挡下的尝试，不能只靠 `tool_result`。参数替换要再次过 schema，且将 [Rust 对调用参数的核验](../../../src/pi.rs#L3197)从只认原始帧演进为核验宿主签发的最终参数。直接放宽参数相等检查会损坏证据链。

## Claude Code 的另一组一手证据

[官方仓库](https://github.com/anthropics/claude-code/tree/08bd28b3ed83384be527538d2451e99cdc5db250) 公开了 mods 的实现。这些 TypeScript 接口和文档里 settings 的经典 Hooks 分属不同层。以下仅借鉴实现思路，不推断 settings 能运行 `next()` 或完整 CLI 已开源。

- [agents-md](https://github.com/anthropics/claude-code/blob/08bd28b3ed83384be527538d2451e99cdc5db250/mods/agents-md/hooks/register.ts#L184) 等 `Read` 成功、核实路径归属，再按 Agent 循环跟踪发过的指令。适合说明为何“向谁注入、是否发过”比一个 `context` 字符串重要。
- [sec-default](https://github.com/anthropics/claude-code/blob/08bd28b3ed83384be527538d2451e99cdc5db250/mods/sec-default/hooks/register.ts#L465) 保留原调用，查用户层重写痕迹并判断是否重新执行策略检查。[privacy](https://github.com/anthropics/claude-code/blob/08bd28b3ed83384be527538d2451e99cdc5db250/mods/privacy/hooks/register.ts#L26) 区分实际外发内容与命令说明，保留已有拒绝。Orbita 的可迁移经验是检查最终动作，保留约束来源。
- [官方指南](https://code.claude.com/docs/en/hooks-guide#combine-results-from-multiple-hooks)明确并发时拒绝不能撤销另一个处理器的副作用。多份 `updatedInput` 没有确定的赢家。[参考手册](https://code.claude.com/docs/en/hooks#hook-handler-fields)已列出第五类 `mcp_tool`。把工具当作可复用动作有实际先例。

## 本轮实跑

以下为调研时的命令，最后一条依赖已移除的桌面测试。运行环境为仓库根目录，Node 22.22.3，Pi coding-agent 1.12.0，使用已在本机准备好的 `tests/offline/node_modules`。依赖目录内的链接仅在安装后有效。

```sh
node docs/agent-workflow/hook-redesign/pi-probe.mjs
node --test tests/codemode.mjs
cargo test --locked --offline -p orbita --lib -- workflow::hooks::tests workflow::lifecycle::tests workflow::decision:: workflow::hook_agent::tests
cargo test --locked --offline -p orbita --lib workflow::hook_agent::tests::pinned_pi_extra_hook_full_access -- --ignored --exact
cargo test --locked --offline -p orbita-app --bin orbita-app -- studio::rules::tests writer_model_and_hook_survive_reopen
```

探针 5 个分支通过。既有测试分别通过 15、40、1、22 项，共 78 项。40 项那组默认忽略的真实 Pi Hook 离线测试已单独执行。桌面为内存平台。测试只能证明已有行为，未验证拟议的新协议、原生窗口、远端写入或生产崩溃恢复。
