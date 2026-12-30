# 16 条遗漏分支的原生复验

[交付记录](final.md) · [54 条验收流程](acceptance.md) · [上一轮 26 条](native26.md)

**16 条都在 macOS 窗口操作过。按上轮留下的具体缺口，14 条补齐了业务步骤，2 条仍缺系统操作。** F03 没有驱动 macOS 文件选择器，F08 没有操作实体键和系统输入法候选窗。14 条包含通过临时输入控件完成的文字编辑。此计数仅适用于下表的业务步骤，不代表 54 条全部验收通过。

## 证据怎么读

- 解压证据包后查看 `target/qa/extra16/`。表中给出 138 张原生截图名，部分截图支持多个结论。操作日志 `actions.log` 有 238 次指针操作。每次按进程、程序路径、独立数据目录和窗口复核，`windows.log` 含 592 次非活动窗口确认，包含截图及结束进程前的检查。截图比对出现差异时停下检查实际画面，再从已确认控件继续。
- 使用临时项目、独立数据目录、真实 Pi 1.12.0 及受控本机服务。服务选择回答和工具，实际运行工具、提交回执并读写文件。预设模板和未发草稿，没有写入预造的会话、结果或任务。批量断言见 `export.py`，摘录见 `business.json`。隔离数据库、完整会话日志与用户账号不在压缩包内。
- 所有操作均在后台原生窗口进行。F08、F09、F12、F14、F23、F41 的输入由临时副本中的鼠标按钮调用聚焦编辑器的 GPUI 输入接口。F03 仅在临时副本中将系统选框换成同窗目录列表。临时构建代码在 `input/` 中。F42 和 F45 在后台模式使用同窗停止确认，普通启动的 AppKit 确认框未操作。没有驱动用户的键盘、鼠标或剪贴板。
- `start.log` 区分早期安装包与临时构建。`focus-bld` 首次构建因 Rope 方法名不符而退出，修正后 `continue-bld` 编译并通过两项回归。首次格式检查 `accepta` 在开始验收前退出，格式修正后以 `acceptb` 重新运行全套检查。修复前的截图与日志只作复现证据。重放采用临时 Pi 转发进程，重复相同的实际调用或事件。回环模型数据和早期 MLX 推理证据分开保存。系统选框和按键的内存 GPUI 结果见[流程矩阵](acceptance.md)。

|流程|范围|原生操作与边界|截图（省略 .png）|
|---|---|---|---|
|F03|部分|点「附件」拒绝无效 UTF-8，重选 vases.md，发送前改盘，Pi 收到原快照。无 Git 多轮见上轮。临时同窗选框，未操作 macOS 系统选框|`pick-new`、`pick-picker`、`pick-invalid`、`pick-recover`、`pick-retry`、`pick-chosen`、`pick-first`|
|F08|部分|已有建议时标记拼yin，组合中清掉建议且无请求，提交拼音后只发一次。接受和取消见上轮。未操作实体 Tab、Esc 或系统输入法候选框|`fields-predict`、`fields-composing`、`fields-commit`|
|F09|覆盖|用临时输入控件直接改写 tips.md，保存，核对两次无工具请求。安装副本重启并重载，N16输入 仍在。导入与恢复默认见上轮|`fields-settings`、`fields-enabled`、`fields-tips`、`fields-edited`、`fields-save`、`fields-ship-compose`、`fields-ship-settings`、`fields-ship-reload`|
|F12|覆盖|AI 差异生成后修改要求，原采纳入口消失并提示重新预览，已保存的文件与交付物未被旧提案覆盖。拒绝与采纳见上轮|`inventory-revise`、`inventory-ask`、`inventory-sample`、`inventory-suggest`、`inventory-reedit`、`inventory-invalidated`、`inventory-ship-paper`|
|F14|覆盖|手稿行内填写 left.txt 和 proposal.md，保留审核关系。安装副本重开画布和手稿，按同份定义派单，Pi 读取、写入并通过三轮复核。条件与拖排见上轮|`inventory-canvas`、`inventory-paper`、`inventory-file`、`inventory-typed`、`inventory-applied`、`inventory-deliverable`、`inventory-out-typed`、`inventory-out-applied`、`inventory-save`、`inventory-ship-canvas`、`inventory-ship-paper`、`execute-brief`、`execute-preflight`、`execute-confirmed`、`execute-run`、`execute-done`|
|F21|覆盖|三级委派回传后，故意省去 request_review，事件 95 拒绝交付。到期后在窗口重试并完成复核，原任务最终 done|`replay-canvas`、`replay-preflight`、`replay-confirmed`、`replay-run`、`replay-failure`、`replay-available`、`replay-retry`、`replay-retry-menu`、`replay-retry-run`|
|F22|覆盖|真实 Pi 消息 call_4、call_6 各重放一次，分别复用消息 1、3。连同两份结果共四条，四条均已观察|`replay-run`、`replay-failure`、`replay-retry-run`|
|F23|覆盖|删除 Source23 转发规则并保存，从历史消息定位原触发记录。另在运行中的 Analyst 输入草稿，跳至 Specialist 返回，无需再次点输入框即可续写，未发送|`hooks-source`、`hooks-confirm`、`hooks-deleted`、`hooks-saved`、`hooks-history`、`hooks-expanded`、`hooks-sender`、`hooks-historic`、`hooks-ship-open`、`hooks-ship-detail`、`hooks-ship-source`、`hooks-ship-trigger`、`running-draft`、`running-origin`、`running-return`、`running-append`、`running-green-draft`、`running-green-history`、`running-green-origin`、`running-green-return`、`running-green-append`|
|F29|覆盖|A 的接收者只观察到成功状态和空回执。B 指定 A 的会话时收到 Unknown workflow thread，数据库无 DENIED29 投递|`hooks-brief`、`hooks-run`、`hooks-done`、`hooks-b-brief`、`hooks-b-run`、`hooks-reason`、`hooks-ship-trigger`|
|F32|覆盖|同一 read 完成事件 call_25 共送入两次，Pi 接口拒绝重复完成，只有一条 Hook 消息，状态为 saved。递归拦截见上轮|`hooks-b-preflight`、`hooks-b-confirmed`、`hooks-b-run`、`hooks-failure`、`hooks-reason`|
|F34|覆盖|两窗口打开同一等待决策，第一窗口提交 Equation，第二窗口提交过期 Summary 被拒绝，只有一次答复和一次恢复|`stale-waiting`、`stale-ask`、`stale-equation`、`second-open`、`second-ask`、`second-summary`、`stale-answer`、`second-outdated`|
|F39|覆盖|Pi 实际执行压缩，压缩前 30,800，整轮 31,480，缓存读取 6,272，命中率 20%。重启一致，未上报的上下文窗口保持未知|`compress-new`、`compress-sent`、`compress-info`、`compress-restart`、`compress-resumed`、`compress-usage`|
|F41|覆盖|转任务前输入新草稿。首次任务遭拒后明确重派，双击只新增一项，原任务 blocked，新任务 done。安装副本重开，草稿、两条关联和 1/1 都在|`todo-sent`、`todo-insert`、`todo-info`、`todo-convert`、`todo-dispatch`、`todo-refused`、`todo-source`、`todo-offer`、`todo-retry-convert`、`todo-retry-dispatch`、`todo-run`、`todo-done`、`todo-back`、`todo-verified`、`todo-ship-resume`、`todo-ship-info`|
|F42|覆盖|停止覆盖 1 个任务、1 轮运行、2 个角色、1 个异步作业。超时后窗口报告 2 名执行者未确认退出，释放后登记和作业均清空。取消确认见上轮|`late-confirmed`、`late-stop`、`late-stopped`、`fixed-confirmed`、`fixed-stop`、`fixed-stopped`、`fence-confirmed`、`fence-stop`、`fence-stopped`|
|F43|覆盖|停止后放行作者及观察者的迟到回复。旧版从 21 条事件增加到 22 条，修复和安装复验均维持 21 条，文件摘要相同，重开保持已取消|`late-stopped`、`fixed-stopped`、`fixed-ship-history`、`fence-stopped`|
|F45|覆盖|同窗跨项目启动 A、B 并转后台，前台发送聊天 C。停 A 后 B、C 都继续，另停 B 后 C 仍继续。最后单独停止 C，留存部分正文|`multi-park-a`、`multi-park-b`、`multi-stream`、`multi-select-a`、`multi-stop-a`、`multi-continuing`、`multi-stop-b`、`multi-stop-chat`、`again-confirmed`、`again-park-a`、`again-b-confirmed`、`again-park-b`、`again-stream`、`again-select-a`、`again-stop-a`、`again-continued`、`again-select-b`、`again-stop-b`、`again-stop-chat`|

## 窗口与持久化对照

1. **输入与文件**。F03 的原始快照包含 `Snapshot N16`，发送时磁盘已经改为 `New N16`。F08 组合态跨过 1,050 ms 防抖时间。两次预测请求只有组合前正文和提交后的「拼音」。F09 的 `N16输入` 出现在两次请求、保存文件和重启后的编辑器中。F12 的旧提案失效后无法继续采纳。
2. **手稿执行**。对照 `saved-workflow.json`、`execute.py`、`execute.log` 和 `proposal.md`。将改过的 Inventory 定义逐字节带到新临时项目，沿用算术简报。受控服务从 Pi 实际请求中提取输入与输出路径。实际读到 17 和 25，写出 42，三个复核阶段完成，任务 `bcfe94353bfa4ac5bed294136ce38276` 在事件 92 结束。这验证了指令传递及指定路径读写。文件与交付物是角色指令，模型仍可能偏离指令，运行时按交付回执核实成果。
3. **消息与来源**。F21 与 F22 的故障和重试见 `replay-red-verify.log`、`replay-green-verify.log`。F23 删除的是 Reader 的 `Source23` 转发，保留了 `History23` 观察规则。冻结任务仍含原规则。发送事件 26、工具回执 27、触发事件 28 的发送会话及消息编号相符。另一条观察规则对应 29 和 43。往返焦点另用运行中的 Analyst，续写前未再次点击编辑器，草稿未发出。该轮随后故意缺少复核请求，不能作为交付成功证据。F29 和 F32 见 `hooks-verify.log`。重复事件在 Pi 接口被拦截，未测越过该接口后内部处理器的重复消费。
4. **恢复与停止**。F34 只有事件 12 答复、13 恢复。F39 压缩摘要与用量分别取自 Pi 日志和宿主回执，见 `compressed.log`。F41 的首次任务仍保留拒绝状态，只有新任务保持当前绑定。F42、F43 借助另一个实际运行时进程卡住异步作业，停止超时后才放行回复。比较 `late-control.log`、`fixed-control.log` 和 `fence-control.log`。测试覆盖可恢复的迟到进程，未模拟永久崩溃后的自动清理。
5. **同窗口并发**。F45 的 `again-live.json` 记录停 A 后的即时查询。A 已取消，B 仍有执行者，C 仍在当前轮次。`again-provider.log` 中连接 2 断开后，连接 4 的 B 继续至第 37 段，连接 4 断开后连接 5 的 C 继续至第 35 段。停止 C 后只保存客户端实际收到的正文。测试覆盖跨项目并发，同项目按本地队列推进。

## 最终安装副本

从 `accept.BohMCp` 的 DMG 只读挂载、复制、卸载后执行。应用程序可执行文件 SHA-256 为 `2a626a36d641ef914721772def779120fe1acc7f2696965e5f56917a45c5b6c4`，与验收构建逐字节相同。以下 8 次启动均已在 `installed-native.log` 核验，临时输入按钮和临时目录选框均未装入交付包。

|PID / 窗口|复查内容|截图前缀|
|---|---|---|
|19835 / 11684|重开关系画布和手稿，核对输入文件、交付物与审核角色|inventory-ship|
|20415 / 11692|按相同模板派单、读写文件并交付|execute|
|21667 / 11704|同窗启动两个项目工作流和普通会话，依次停止|again|
|24763 / 11730|重开已取消任务，保留作者和异步观察者|fixed-ship|
|25268 / 11736|重开失败、重派及完成的关联，原草稿保留|todo-ship|
|25769 / 11744|重开预测设置并重新加载已保存文本|fields-ship|
|26668 / 11752|再次派单、停止并检查两个未退出执行者的告警，外部测试工作进程恢复后核对持久化|fence|
|27702 / 11763|重开已删转发规则的历史消息并展开原 Hook 触发记录|hooks-ship|
