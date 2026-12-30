# 26 条追加原生验收

[完整矩阵](acceptance.md) · [交付报告](final.md) · [后续 16 条复验](native16.md)

本页保留上一轮的覆盖口径、安装包身份和截图编号。后续 16 条的结论按新报告更新。

**26 条都已在原生窗口操作。10 条覆盖表内核对步骤，另 16 条有未操作到的分支或交互条件。** 「覆盖」只针对流程矩阵列出的本轮目标。使用预填草稿、独立进程或少测一个特定异常分支的项目，按实际边界在表中标明。 此表按流程列出实际观察和缺口，右栏对应 `target/qa/extra26/` 内的 PNG 文件名，可在证据压缩包内查找。桌面操作与回执共同证明每项结果。模型请求使用真实 Pi 1.12.0 和临时 IPv4 回环服务，回答及工具选择由脚本控制。此次没有请求云模型，也没有再次运行早期 MLX 试验。

|流程|范围|原生操作与边界|截图（省略 .png）|
|---|---|---|---|
|F03|部分|无 Git 的 notes 中发送已带附件的草稿，再插入追问并发送，四条消息属于同一线程。未操作系统选框|`chat-new`、`chat-send`、`chat-done`、`chat-insert`、`chat-second`|
|F04|覆盖|首轮完成前逐段增加，长回复跟随到底部。完成后可展开及收起工作过程，正文仍可读|`chat-send`、`chat-progress`、`chat-first`、`chat-done`、`sibling-ongoing`、`sibling-after`、`predict-work-show`、`predict-work-open`、`predict-work-scroll`、`predict-work-close`|
|F06|覆盖|停止后服务断流，保留已停止的半截正文，再发一轮完成，下一轮没有把半截正文当历史答案|`predict-stop-stream`、`predict-interrupted`、`predict-resume`、`predict-restored-final`、`predict-package-resumed`、`predict-ship-confirm`、`predict-ship-resume`|
|F08|部分|实际点击取消和接受，取消不改草稿，接受仅写入一次。复测无额外请求。实体键及输入法组合未验|`predict-suggest`、`predict-dismiss`、`predict-accept`、`predict-again7`、`predict-accepted7`|
|F09|部分|从项目导入 tips.md，保存、恢复默认文本、重载、重启。无工具请求带入自定义内容。未手输改写|`predict-settings`、`predict-import`、`predict-save`、`predict-default`、`predict-reload`、`predict-again7`|
|F11|覆盖|生成 Inventory 时停止，服务断流，原目标保留。重试后先看草稿，确认保存才增加模板|`retry-draft`、`retry-generate`、`retry-saved`、`creation-starting`、`creation-cancel`、`creation-retry`、`creation-saved`|
|F12|部分|发送修改要求，查看带来源的差异、忽略，再生成并采纳，保存前文件未变。未人为制造失效应用|`retry-adjust`、`retry-proposal`、`retry-reject`、`retry-new-proposal`、`retry-apply`、`retry-saved-again`|
|F14|部分|手稿内打开条件编辑器、调整执行时机、追加条件并拖动排序。未逐项改写文件和交付物|`hooks-manuscript`、`hooks-delivery`、`hooks-reorder`、`hooks-edit-inline`、`hooks-reapply`|
|F15|覆盖|画布编辑的路径与结果在手稿回显，手稿拖动后重启，角色及动作顺序保持|`hooks-both`、`hooks-delivery`、`hooks-reorder`、`hooks-check-open`、`hooks-check-order`|
|F21|部分|Host 委派 Analyst，后者等待 Specialist，逐级回传后交付。复测可区分两次启动。未删去必需回执做反例|`tree-canvas`、`tree-run`、`tree-result`、`tree-numbers`|
|F22|部分|两条定向消息和两份结果均为 observed，追踪到 queued 与 observed。未重复注入相同消息|`tree-messages`、`tree-analyst-anchor`、`tree-specialist-anchor`|
|F23|部分|展开 A23，跳至 Analyst 再至 Specialist，逐级返回保留滚动位置及展开状态。复测定位至 A23 和 S23。未删除规则或手输草稿|`tree-expand`、`tree-analyst`、`tree-specialist`、`tree-return1`、`tree-return2`、`tree-analyst-anchor`、`tree-specialist-anchor`|
|F25|覆盖|设置全部满足、路径等于 left.txt 且执行成功，选择转发到 host，重开核对条件和顺序|`hooks-catalog`、`hooks-outcome`、`hooks-both`、`hooks-check-order`、`hooks-reapply`|
|F26|覆盖|工具执行前隐藏结果并标记既有结果条件不可用，执行后可再次选择结果与转发|`hooks-before`、`hooks-before-fields`、`hooks-post`、`hooks-fields`、`hooks-enable-forward`|
|F27|覆盖|独立观察者回答 17。两个 Pi 会话编号不同，继承 filtered_snapshot。逐行核对，分叉问题和回答仅出现在独立日志|`hooks-run`、`hooks-done`、`hooks-correct`、`hooks-package-receipts`|
|F28|覆盖|工作流启动前与读文件后各送达一次，重开可见完成。试验命中一条，前后两份文件的标识、摘要、修改时间及 150 条事件均不变|`hooks-run`、`hooks-list`、`hooks-correct`、`hooks-preview-rules`、`hooks-preview-start`、`hooks-package-receipts`|
|F29|部分|host 收到且观察到一条转发，只有成功状态与空回执，没有原始工具正文。未测试越权接收人|`hooks-list`、`hooks-correct`、`hooks-enable-forward`|
|F30|覆盖|命中、四次跳过及递归失败均有回执，点击失败项能看到具体规则|`hooks-list`、`hooks-fault`、`hooks-correct`、`hooks-package-receipts`、`hooks-ship-open`、`hooks-ship-receipts`|
|F32|部分|六次运行启动只发一次启动通知。循环触发 reader 被拦截。未注入相同工具事件|`hooks-fault`、`hooks-correct`|
|F34|部分|等待时退出重开，选择 Equation，双击提交只有一次答复和一次恢复。未独立重放过期答复|`stop-advance`、`stop-restart`、`stop-resumed`、`stop-choice`、`stop-answered`|
|F39|部分|512 输入、80 输出、128 缓存读取、0 写入，合计 720，命中率 20%。重启一致，上下文未知。未触发压缩|`plan-info`、`plan-fixed`、`plan-usage-fixed`、`plan-totals-final`、`reassign-green-info`、`reassign-ship-info`|
|F40|覆盖|普通会话从空表到 0/1、交付后 1/1。角色执行时 1/3，悬浮显示完成、进行中、待办，交付或取消后隐藏进度线，保留历史|`plan-chat`、`plan-fixed`、`plan-completed`、`plan-usage-fixed`、`role-run`、`role-details`、`progress-run`、`progress-pause`、`progress-expanded`、`progress-end`、`release-run`、`release-tooltip`、`release-cancelled`、`release-past-todos`|
|F41|部分|双击首次转换只创建一项。另一个项目取消后双击重新派单，保留旧任务，仅创建一个新任务。完成回写，重启后分别打开并返回。未单独注入失败或在中途手输新草稿|`plan-convert`、`plan-use`、`plan-dispatch`、`plan-done`、`plan-return`、`plan-completed`、`plan-usage-fixed`、`plan-task-final`、`plan-return-final`、`reassign-cancelled`、`reassign-retry-offer`、`reassign-retry-pick`、`reassign-retry-dispatch`、`reassign-done`、`reassign-confirmed`、`reassign-package-info`、`reassign-package-old-task`、`reassign-red-info`、`reassign-green-info`、`reassign-green-old`、`reassign-green-new`、`reassign-green-from-new`、`reassign-ship-select`、`reassign-ship-resume`、`reassign-ship-info`、`reassign-ship-old`、`reassign-ship-from-old`、`reassign-ship-again`、`reassign-ship-new`、`reassign-ship-from-new`|
|F42|部分|取消确认后继续，二次确认停止当前运行。停止一项、一个工作进程，未同时挂满异步作业或制造未确认退出|`stop-prompt`、`stop-keep`、`stop-again`、`stop-commit`、`peer-confirm7`、`peer-cancel7`、`release-stop`、`release-keep`、`release-again`、`release-cancelled`|
|F43|部分|停止前后 proposal.md 摘要一致，重开保留两轮记录。另一实例重开可见未完三项清单，终态无新事件。未主动注入迟到写入|`stop-running`、`stop-commit`、`stop-retained`、`release-history`、`release-record`、`release-past-todos`、`release-ship-history`、`release-ship-record`、`release-ship-back`、`release-ship-detail`|
|F45|部分|三个独立应用进程分别运行两个项目主题和普通会话，A 断开后 B 和 C 均继续。未在单窗口并发|`peer-running`、`sibling-send`、`stop-running`、`stop-commit`、`sibling-after`、`peer-still-active`|

## 关键记录

- F03 的对话为 `a169dbf243154739919e723fff0c6a17`。首轮附件来自未发送草稿。F06 修复后用第二个临时目录复测，部分正文记为 `chat_interrupted`，后续请求只带两个用户消息，不含被打断的助手回答。F08 第四次预测后点击接受，下一次请求为普通聊天。F09 的调用原文带有标记 `NATIVE-MD-26`。
- F21 的任务 `67866818173c4d25b048f0849ae314e8` 进入 done。两轮 Analyst 使用同一 Pi 会话。图上第一次按钮为原委派标题，第二次前缀为「第 2 次」。消息 S23、S21 从 Specialist 到 Analyst，A23、A21 从 Analyst 到 Host，四条均有接收记录。
- F27 的工作流 `03efd96f552c4ca6936df93925c889ac` 进入 done。分叉源 `01a2c29d-2e1a-724c-af35-06d0f46a320a`，独立会话 `5235e65964254ac2abcb5d4f763c9f21`。接收方拿到过滤后的状态 succeeded 和空 receipt。共四条跳过、两份本地文件通知。递归被拒绝并显示原因。工作流完成后才修改模板条件并排序。
- F40–41 由 `475677c453e74b70a2b11aed3acbab02` 发起，项目中唯一任务 `01eb2e854e1548478998a80a0828169f` 交付后，来源收到 done 更新。首轮回归中发现长文本挤出转换按钮，修复后核对完整按钮与 1/1 进度。随后修复重启丢失用量。
- F34 的任务 `526960be73c24671a1d4e98c5a5b05ee` 只有一条 decision_answered 和一条 decision_resumed。F42 在事件 24 停止，事件 25 写入 workflow_ended。停止前后文件摘要 `9fbaf6c93a87a562c9d33a77892f81cb17e8e254978baa47e2e509843a152a84` 一致。F45 在 A 的连接 7 断开后，B 继续至第 66 段，C 至第 51 段。测试随后分别停止 C 和 B 的活动轮次。

## 操作与例外

窗口均为 1280×800。按可执行路径、PID、窗口、AppKit 状态及临时配置目录核对，使用后台点击、滚动和拖动。先使用上轮 DMG 的独立安装副本，期间用本机重新签名的调试构建逐项复测。调试构建沿用该安装副本的资源和内置 Pi。未操作已有用户实例。预置的项目、模板和输入草稿没有预造业务消息或完成结果。

- 初次第三轮停止点击没有及时得到可见确认，随后停止该窗口操作并结束测试进程。独立实例已确认断流，后续又在修复版验证保留正文与重发。一次并行截图因控制目标改变被工具拒绝，之后每个目标单独重新核验和截图。第一次调试构建启动两秒时窗口尚未建立，待核实目标后才操作。
- 后台模式改为在同一 GPUI 窗口内确认，避免系统弹窗改变目标。第一次通用弹层将点击传到下方并截断说明，已经改为遮挡下层的确认视图，见 `peer-confirm7`、`peer-cancel7`。正常启动继续使用 macOS 系统弹窗。本轮不验证该系统弹窗。重启用已核验 PID 结束测试进程并重新启动，未模拟正常菜单退出。
- `business.json` 是只读核验摘录，`concurrent.log` 有三个活动连接，`proposal.md` 是保留下来的部分成果。`actions.log` 按 UTC 时间、PID 和窗口记录目标及操作，`windows.log` 记录 inactive 校验。旧图与复测图同时保留，不将尝试次数当作通过数。

## 追加核验细节

- F11 另在新会话中停止模型起草。服务观察到第一个请求断开，界面保留目标，模板目录仍只有一个文件。重试后出现草稿，第 2 个请求正常结束，保存后才有第二个文件。
- F27 独立会话 7 行日志中的第 6、7 行分别包含提问和回答，源会话 11 行都没有这两段文本。F28 选取「工作流开始前」试验，显示命中 1 条。对照 `notify-before.log` 和 `notify-after.log`，文件标识、长度、修改时间、摘要及事件数量一致。
- F40 修复前角色卡只有 1/3 计数，悬浮将进行中与待办都画成空圈。修复后 `progress-pause` 和 `release-tooltip` 在后台指针停在卡片上时显示三种任务状态。直接移动指针没有触发提示，使用从画布拖至卡片后停留的方式复核。详情打开时隐藏悬浮提示。完成分支 `006509e023f24e80b4edbb0890448bff` 和取消分支 `23291f999dcb43a7bdc3d4874fb228ae` 都隐藏进度线，保留三项历史。
- F41 第二次试验的来源是 `a863d16a1c5b4e848071c6b300e8f05f`。首次任务 `ce1e7459b5b34739b8288948c0239891` 排队时取消，二次派单任务 `221de5c74d384117aed512ed03e0c202` 完成。回执中仅后者仍绑定原事项。旧版第一次恢复出现两个同名按钮，重开后按钮又同时消失。修复后按任务编号保留最新回执，显示短编号和状态，两个入口分别指向对应记录，旧任务也能返回来源。
- F42 在独立安装副本取消确认后，运行中的卡片仍在，详情没有意外弹出。再确认后事件 12 记录停止一项任务、一个运行及一个工作进程，事件 13 是终态，重开后没有在册执行者。受控服务随后向已断开的客户端发送下一段时记录 `BrokenPipeError`。这条断流日志保留在 `release.log`。两次局部图像对比因卡片悬浮底色变化暂停，人工检查窗口与事件后继续。首次重开重新派单会话时还因确认恢复和关系入口导致控件位置变化，重新读图后操作。

## 当轮安装副本

`accept.a5ykxg` 是发现角色进度线缺失时使用的包，`accept.6Dngrz` 修复进度线后仍有重派关联入口问题。当轮交付的是 `accept.L9cMnX`。解压证据后查询 `target/qa/extra26/install9.log`、`rehash9.log` 及 `installed-native.log`。最后四组启动的可执行文件 SHA-256 为 `8dd4126b6e956c737ca69907d12cc38e8686ee816695481bbb9d11951c081dad`。磁盘映像有独立的校验值，见[交付记录](final.md)。

|PID / 窗口|安装副本中复核的内容|截图前缀|
|---|---|---|
|36190 / 11343|恢复原会话，720 tokens 与 1/1 保持可见。点旧任务、返回、点新任务、再次返回，两次标题栏编号分别匹配两个真实任务|reassign-ship|
|36339 / 11345|重开会话，附件、中断标记、部分正文及下一轮完整答复均可见|predict-ship|
|36544 / 11347|打开停止的角色会话，进入并返回 update_plan 历史。已停止状态、三项清单仍在，卡片不再画绿色进度线|release-ship|
|36690 / 11349|重开已交付任务，Hook 列表能区分送达成功、跳过与递归故障。历史中两条失败仍有原因|hooks-ship|

此处是对该轮安装程序的重点复验。其他截图来自前面列出的各轮构建。修复前截图和失败断言用作复现证据，未纳入通过计数。压缩包仅收录表中对应的原生截图，未包含临时数据库、会话目录或个人账户。
