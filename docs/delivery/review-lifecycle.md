# 并发与生命周期审查

基线 `c896589e81d83aa2610dc0f3daca9492e2009789` 到 HEAD 无提交。按工作区差异和未跟踪文件审查，以下为当前实现的风险，无法据此归因到某一轮修改。行号以审查时的工作区为准。复现步骤是根据代码构造的竞争时序，尚未实测触发。

## P1 全部停止可能在执行进程退出前报告成功

`src/runtime/stop.rs:27-46` 在事务内关闭任务、角色和运行记录，提交后立即返回。`app/src/model/stop.rs:79-94` 断开调度作业接收端，凭回执和数据库终态显示“当前运行已停止”。`src/runtime/stop.rs:67-82` 中的异步作业每 100 毫秒读取取消状态，随后才设置独立标志并尝试中断 Hook RPC。界面没有等待进程退出或报告中断失败的依据。

复现时让离线 Pi 保持请求，或让 Hook 在收到取消信号后暂缓退出。通过另一个 Runtime 提交全部停止，保持退出屏障，检查成功提示与进程存活是否重叠。再释放屏障，检查迟到消息、用量、重启状态以及其他根任务。`app/src/desktop/interaction/cancellation.rs:141-157,182-193` 在活跃请求上点击的是本轮停止，全部停止发生在恢复到待复核之后。`src/runtime/stop_tests.rs:104-124` 验证了独立标志，未覆盖桌面成功提示的时序。

建议按根任务、修订和执行实例记录活动进程的退出确认。先持久化禁止新领取的取消决定，待相关执行者确认退出再显示成功。超时显示部分失败和未确认实例，重启后继续核实，保留其他根任务的执行权。

## P1 本地通知可在停止或撤销授权完成后启动

`src/workflow/lifecycle/external.rs:147-152` 在读事务内计算 `live`，随后将布尔值传给 `finish`。`src/workflow/lifecycle/external.rs:238-259,268-282` 单独读取授权、检查标志和脚本，再创建输出文件并启动 Bash。`src/runtime/stop.rs:111-128` 只清理 `workflow:pending:*`，外部通知使用独立回执。既有预留可以阻止重复执行，但无法关闭最后一次检查与进程启动之间的窗口。当前影响限于已登记的本地通知脚本。

复现时在脚本校验通过与 `run` 调用之间设置屏障。由另一 Runtime 完成停止或撤销授权，再放行，检查通知文件、启动次数和回执。`src/workflow/lifecycle/external.rs:400,426` 覆盖不确定预留和授权重放，尚需覆盖并发撤销。

建议让停止、撤权与最终启动使用同一项目级互斥机制。在锁内复核任务、运行、授权版本和预留归属，登记启动并完成进程创建后释放锁。对已启动的进程跟踪退出，对结果未知的预留维持禁止重放。用双 Runtime 屏障测试两种先后顺序，重启后核对输出次数与预算。

## 已有证据和验收边界

- 全局模板。`app/src/desktop/interaction/global_topics.rs:48-117` 断言单缩略图、切换目标项目、确认前队列为空、预检、两份独立定义快照和重开后的项目历史隔离。此处仅审阅测试，未执行 GPUI。还需覆盖源项目允许发布而目标项目禁止的情形，验证确认前切换目标或撤权使旧预检失效。
- 幂等性。`src/workflow/handoff.rs:118-166` 在写事务中按项目和请求标识查回执并比对派单参数。待办按来源绑定及条目去重，取消、失败或阻塞后可产生新尝试。`src/workflow/chat/todo.rs:107-132` 加会话锁并复验条目。普通请求重放与待办重试要分别验收。
- 迟到决策与恢复。`src/runtime/stop_tests.rs:40-60,125-156` 检查停止后拒答、旧运行失效、其他运行仍有效及恢复不重开。`src/orchestration/scheduler.rs:242-247` 在获取执行名额后复核运行。`src/engine/workflow_boundary/tests.rs:67` 覆盖领取后绑定改变。建议增加领取前暂停、另一 Runtime 停止、释放名额的试验，断言 Pi 启动数为零，再交换先后顺序验证已启动进程退出。

## 验证记录

`cargo test --offline --locked -p orbita --lib stop_workflow` 两次超时，第二次明确等待共享构建目录锁。直接运行现有 `target/debug/deps/orbita-7f0782d5bb0ae752`，过滤 `stop_workflow`、`request_replays_only_the_same_project_intent`、`todo_reopens_retries_and_rejects_stale_items`、`failed_output_and_uncertain_reservations_never_retry` 和 `execution_rechecks_the_persisted_binding_after_claim`，7 项通过，973 项过滤。无法确认该二进制对应当前工作区。未执行全量检查、原生窗口或外部服务操作。
