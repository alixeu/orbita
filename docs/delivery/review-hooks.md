# Tool 与 Hook 交叉审查

基线 `c896589e81d83aa2610dc0f3daca9492e2009789`。审查时 HEAD 与基线间没有提交。以下为共享工作区及未跟踪文件的静态走查，按函数定位，行号可能随并行编辑漂移。未判断问题由哪一轮改动引入。以下复现步骤尚未在当前源码构建上运行。

## P1 同一事件可重复使用最后一个工具名额

`src/workflow/lifecycle/external.rs:110–132` 的 `dispatch` 和 `src/workflow/lifecycle/actions.rs:28–38` 的 `send` 都从 `workflow_hook` 统计已登记通知。`external.rs:186–224` 的 `reserve` 只写授权余额和元数据。`src/workflow/lifecycle/journal.rs:97–119` 的 `Boundary::dispatch` 等所有规则执行结束才写 `workflow_hook`。

复现时设 `max_tool_calls=2`，授权一次本地通知，给同一角色的 `after_tool(read)` 依次配置异步通知和向有效同伴发送消息。首次读取占一次。通知预留后，发送动作仍读到零次通知，两个动作均可通过检查。把通知放在第二项则能看到前一项的 `workflow_thread_tool`。嵌套场景可用上限 3，先执行 Code Mode 再调用一次 read。下一次 Pi 调用的检查无法撤销已产生的副作用。

建议在预留通知的事务内按会话和 `call.key` 写唯一扣费记录，发送动作和 Pi 统一查询，重放复用同一条记录。对两种排列、嵌套和重启重放分别断言只有一项副作用。

## P1 同一调用 ID 携带不同输入时沿用旧匹配

`src/workflow/lifecycle.rs:232–262` 的 `agent` 用会话和调用 ID 定位工具事件，版本不包含工具输入或结果。`src/workflow/hooks.rs:524–551` 的 `Step::receipt/replay` 绑定状态、链和声明。`dispatch_with_target` 在第 129 行先重放，跳过 `src/workflow/lifecycle.rs:322–330` 的 `Boundary::execute` 中的匹配。`src/pi/workflow.rs:495–520` 的 `tool` 没有传入工具证据摘要。

复现可沿用 `src/workflow/hooks/action_tests.rs` 的 `typed_action_replay_and_delivery`，先提交 `skip` 和 `README.md`，重启后保持 ID、会话和成功状态，路径改为 `src/lib.rs`。旧 skipped 回执会被复用，冲突不会显式报错。更换同一成功状态的可转发回执字段也有相同风险。

建议在原键下核对规范化输入、父调用标识、已核验结果投影的摘要。冲突时拒绝并留痕，避免创建新键重复执行。排除重试计数、临时凭据和原文。

## P2 清单更新失败时没有结束事件

`assets/tool-semantics.yaml:134–141` 声明 `update_plan` 支持前后触发，`src/workflow/semantics/load.rs:108` 提供失败状态。`src/pi.rs:1496–1539` 的 `ask_scoped` 排除通用结束路径，仅当成功、令牌有效且清单已保存时才通知 Hook。

复现时给 `update_plan` 添加 `after_tool` 条件 `outcome.status equals failed`，在离线 Pi 夹具发出匹配的 start 和 `isError=true` 的 end。直接调用及带 `parentToolCallId` 的调用都不会进入该规则。建议对已关联的失败结束事件发出一次脱敏失败状态，保留成功路径的落库校验。拒绝伪造回执时不得转发清单或令牌。

## 其他核对与验证边界

- `src/workflow/config.rs:244–301` 校验动作时机，`src/workflow/hooks/matcher.rs:52–87,141–156` 按来源调用和目录字段投影结果。原生读写没有可转发的文件正文，`forward_result` 对这些工具仅提供状态。`src/workflow/semantics/load.rs:148–203,318–333` 校验注册参数和允许的回执类型，尚未逐个实测所有返回结构。
- `src/workflow/hooks.rs:496–513` 检查重复处理器和深度，`src/workflow/lifecycle/jobs.rs:348,508,595` 保存链并提供异步恢复。`src/workflow/threads.rs:166–237` 按键去重发信，未见把链写入消息的逻辑。尚未证明消息唤醒后能否形成循环。`external.rs:186–235,238` 检查授权、预留与启动，未做真实外部调用。
- 以临时 HOME 和 ORBITA_APP_HOME 运行已有 `target/debug/deps/orbita-7f0782d5bb0ae752 typed_action workflow::semantics workflow::lifecycle::external`，3 通过、9 失败，出现 `Invalid receipt for notify_local`。当前 `load.rs:47–50,327` 已有不同的白名单和错误格式，不能把旧二进制结果归于当前源码。`cargo test --locked --offline -p orbita --lib -- typed_action workflow::semantics workflow::lifecycle::external` 等待共享构建目录锁 45 秒后超时，当前源码测试结论待定。未运行全量、原生交互或真实项目测试。
