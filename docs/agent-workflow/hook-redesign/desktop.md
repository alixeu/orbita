# Orbita Desktop Hook 调研

**最容易误判的两处是试验对象和执行结果。** 从某条 Hook 进入试验，页面可能在解释入口角色的另一组规则。看到 GitHub Hook 排队或通过，也可能根本没有产生 Editor 作业。前者可以沿点击命令直接定位，后者需要同时读调度器和桌面投影。

依据为工作区源码和测试，基线 `c896589e81d83aa2610dc0f3daca9492e2009789`，含当时未提交和未跟踪的文件。链接指向工作区相对路径和行号。以下为静态核验，未运行 GPUI、Pi 或真实外部同步。文中测试说明断言覆盖的范围。

## 从用户操作追到定义

1. **新建与导入。** 画布的 `board-add-hook` 经 `open_rules(None)` 打开命名表单，第一条来源取入口角色。普通角色默认同步 `after_agent → sample`。生成器也会写入终审、引用核验、工具和结束声明。导入副本可以没有名称。见 [board/toolbar.rs:74–89](../../../app/src/desktop/board/toolbar.rs#L74-L89) [desktop/rules.rs:174–182](../../../app/src/desktop/rules.rs#L174-L182) [rules/catalog.rs:103–130](../../../app/src/model/studio/rules/catalog.rs#L103-L130) [rules/declaration.rs:78–114](../../../app/src/model/studio/rules/declaration.rs#L78-L114) [model/studio.rs:407–462](../../../app/src/model/studio.rs#L407-L462)。
2. **配置。** 六个事件分属工作流根与角色。工具事件可选本地工具，`delegate_task` 可再限定目标。每条来源分别决定事件内位置，同名来源共享动作、采样指令和等待方式，可选动作取交集。开始工作流前不能采样，核验引用、项目检查和提供后续选择锁定同步。见 [workflows/hooks.rs:17–43](../../../app/src/engine/workflows/hooks.rs#L17-L43) [desktop/rules.rs:125–172](../../../app/src/desktop/rules.rs#L125-L172) [rules/editor.rs:131–269](../../../app/src/desktop/rules/editor.rs#L131-L269) [rules/declaration.rs:116–151](../../../app/src/model/studio/rules/declaration.rs#L116-L151) [rules/declaration.rs:293–337](../../../app/src/model/studio/rules/declaration.rs#L293-L337)。
3. **应用与保存。** 表单在克隆上移除旧声明、恢复相对顺序、检查同名重叠和结构。试验把结果放入临时设计，应用才提交到草稿。保存副本会使预检失效，交付要求不完整仍可保存。入口最后需要独立同步复核，代码交付的项目检查紧邻终审。交付表单也会改同一数组。见 [rules/catalog.rs:209–296](../../../app/src/model/studio/rules/catalog.rs#L209-L296) [studio/rules.rs:119–143](../../../app/src/model/studio/rules.rs#L119-L143) [model/studio.rs:650–671](../../../app/src/model/studio.rs#L650-L671) [src/library.rs:187–225](../../../app/src/library.rs#L187-L225) [workflows/draft.rs:54–108](../../../app/src/engine/workflows/draft.rs#L54-L108) [inspector/delivery.rs:102–136](../../../app/src/model/studio/inspector/delivery.rs#L102-L136)。
4. **重新打开。** 当时的 GPUI 用例从“全局规则”创建采样规则，先应用、再保存，直接读 `Workflows/<key>.json` 的 `roles.writer.hooks.after_agent`，最后新建应用实例从两个入口确认名称和动作。多来源撤销和同名冲突修复当时另有模型测试。

### 问题一　“全局 Hook”混用了管理范围和生效范围

画布按名称分组，匿名声明各自成组。来自两个角色的同名规则可投影成一个节点、两条来源边和一条激活边。执行仍查各自的事件数组，角色间不继承。画布标题写“全局 Hook”，目录的“工作流事件”只筛根事件。用户可以从“全局规则”新建一条只对 writer 生效的规则，上述重开测试就是实例。见 [board/toolbar.rs:57–66](../../../app/src/desktop/board/toolbar.rs#L57-L66) [rules/catalog.rs:42–65](../../../app/src/model/studio/rules/catalog.rs#L42-L65) [board/scene.rs:125–150](../../../app/src/desktop/board/scene.rs#L125-L150) [studio/rules.rs:27–34](../../../app/src/model/studio/rules.rs#L27-L34) [rules/trial.rs:82–88](../../../app/src/desktop/rules/trial.rs#L82-L88)。

目录还存在更具体的误读路径。任一来源符合筛选就保留整组，卡头从第一条取动作和同步性，再列出全部来源。导入同名但等待方式不一致的声明时，筛选“异步”可能看到标“同步”的卡片。编辑器能识别冲突并要求显式统一。可用首条同步、第二条异步的同名声明验证筛选、标题和保存三个位置。见 [desktop/rules.rs:356–417](../../../app/src/desktop/rules.rs#L356-L417) [rules/editor.rs:188–204](../../../app/src/desktop/rules/editor.rs#L188-L204) [rules/catalog.rs:155–204](../../../app/src/model/studio/rules/catalog.rs#L155-L204)。

## 调试时究竟试了谁

| 点击位置 | 命令与实际输入 |
| --- | --- |
| 画布 Hook 详情、角色侧栏 | 两者均发无参数的 `Studio::Preview`。无规则子页时走 `draft.entry()`，默认 `after_agent / candidate`。[board/toolbar.rs:496–502](../../../app/src/desktop/board/toolbar.rs#L496-L502) [inspector/sidebar.rs:287–295](../../../app/src/desktop/inspector/sidebar.rs#L287-L295) [model/studio.rs:774–777](../../../app/src/model/studio.rs#L774-L777) [studio/rules.rs:209–223](../../../app/src/model/studio/rules.rs#L209-L223) [rules/declaration.rs:350–375](../../../app/src/model/studio/rules/declaration.rs#L350-L375) [workflows/hooks.rs:68–75](../../../app/src/engine/workflows/hooks.rs#L68-L75) |
| 目录内某条来源的“试验” | `Try(h)` 携带声明，按来源、事件、工具和原数组位置恢复目标。[desktop/rules.rs:416–452](../../../app/src/desktop/rules.rs#L416-L452) [studio/rules.rs:219–221](../../../app/src/model/studio/rules.rs#L219-L221) |
| 编辑器“试验触发” | 先校验整组，按当前来源创建临时试验，移动后显式取表单目标。试验界面以临时设计查名称和顺序。[studio/rules.rs:130–142](../../../app/src/model/studio/rules.rs#L130-L142) [rules/declaration.rs:286–291](../../../app/src/model/studio/rules/declaration.rs#L286-L291) [rules/trial.rs:17–30](../../../app/src/desktop/rules/trial.rs#L17-L30) [rules/trial.rs:57–104](../../../app/src/desktop/rules/trial.rs#L57-L104) |

**问题二　详情入口丢失上下文。** 用入口 writer、普通角色 child 和只声明于 child 的 `after_tool / delegate_task / qa` 举例。详情会列出 child 及目标 qa，点击试验却可得到 writer 的终审命中。同一条来源在目录内试验才能直接带入 child 和 qa。多来源详情也没有把某一行传给试验。见 [board/toolbar.rs:375–388](../../../app/src/desktop/board/toolbar.rs#L375-L388)。当时的 GPUI 用例检查侧栏按钮滚动可见，模型测试检查精确目标、跳过原因和返回栈。尚缺从这两个详情控件点击后核对来源和命中行的断言。

**试验的证明范围。** `Probe::report` 调用运行时 `preview_with_target`。实际调度和试验共用匹配计划，失败或取消只保留 GitHub 通知。原数组下标与命中执行序号分开，遇同步退修时后续命中项可能没有执行。试验不创建会话、跑检查或发送通知。见 [rules/declaration.rs:430–445](../../../app/src/model/studio/rules/declaration.rs#L430-L445) [workflow/hooks.rs:247–319](../../../src/workflow/hooks.rs#L247-L319) [hooks/tests.rs:100–136](../../../src/workflow/hooks/tests.rs#L100-L136) [desktop/rules.rs:247–261](../../../app/src/desktop/rules.rs#L247-L261) [rules/trial.rs:105–155](../../../app/src/desktop/rules/trial.rs#L105-L155)。

**问题三　独立会话的权限提示不足。** 详情和编辑器说明按引用读取材料，未在这两处交代工具权限。真实 Agent Hook 可用本机文件和 Shell，固定版本 Pi 的测试会检查实际写出的文件。只读承诺只适用于试验。建议在选择独立角色时明确提示文件写入、命令执行和可信目录要求。见 [board/toolbar.rs:408–416](../../../app/src/desktop/board/toolbar.rs#L408-L416) [rules/editor.rs:36–43](../../../app/src/desktop/rules/editor.rs#L36-L43) [workflow/hook_agent.rs:201–258](../../../src/workflow/hook_agent.rs#L201-L258) [hook_agent/tests.rs:52–108](../../../src/workflow/hook_agent/tests.rs#L52-L108) [hook_agent/tests.rs:166–175](../../../src/workflow/hook_agent/tests.rs#L166-L175) [原生验证说明](../../../app/qa/business.md#manual-window-checks)。

## 派单、执行与等待

“预检”及“发起任务”分别将选中副本写到临时文件。预检核对展开定义，记录项目、简报、来源、发布选择和策略。启动再次比较，按普通新任务、聊天交接或修复任务分流。运行页取任务冻结定义。推进一轮调用项目调度器，指定失败重试才传任务和事件 ID。运行期间每 750 毫秒尝试回读选中任务。见 [work/launch.rs:232–250](../../../app/src/desktop/work/launch.rs#L232-L250) [model/launch.rs:435–484](../../../app/src/model/launch.rs#L435-L484) [model/launch.rs:532–567](../../../app/src/model/launch.rs#L532-L567) [src/engine.rs:287–334](../../../app/src/engine.rs#L287-L334) [workflow/handoff.rs:17–47](../../../src/workflow/handoff.rs#L17-L47) [src/engine.rs:383–426](../../../app/src/engine.rs#L383-L426) [src/engine.rs:450–478](../../../app/src/engine.rs#L450-L478)。

| 用户看到的等待 | 实际等待对象与结束依据 |
| --- | --- |
| 委派必须等待 | 角色的 `wait_for` 约束委派调用的 mode，修改委派偏好不产生 Hook。[inspector/role.rs:288–300](../../../app/src/desktop/inspector/role.rs#L288-L300) [orchestration/delegation.rs:286–300](../../../src/orchestration/delegation.rs#L286-L300) |
| 同步采样或额外角色 | 返回核验结果。退修停止本次序列并记反馈。同来源、版本重放复用已完成步骤，等待或故障可重入。[lifecycle/jobs.rs:290–310](../../../src/workflow/lifecycle/jobs.rs#L290-L310) [lifecycle/journal.rs:100–135](../../../src/workflow/lifecycle/journal.rs#L100-L135) [workflow/hooks.rs:468–505](../../../src/workflow/hooks.rs#L468-L505) [hooks/tests.rs:317–359](../../../src/workflow/hooks/tests.rs#L317-L359) |
| 项目检查及入口终审 | 引擎记录 `workflow_engine_handoff` 和阶段列表，先返回 waiting。桌面按绑定的复核阶段、同回执的另一会话及完成状态统计通过。[workflow/lifecycle.rs:339–400](../../../src/workflow/lifecycle.rs#L339-L400) [engine/trace.rs:175–217](../../../app/src/engine/trace.rs#L175-L217) [live/records.rs:157–201](../../../app/src/desktop/live/records.rs#L157-L201) |
| 异步采样或角色 | 登记后继续。后到结果按有效性记录完成、过期或故障，反馈或结束建议另记。[lifecycle/jobs.rs:166–230](../../../src/workflow/lifecycle/jobs.rs#L166-L230) [lifecycle/jobs.rs:312–349](../../../src/workflow/lifecycle/jobs.rs#L312-L349) [lifecycle/tests.rs:154–215](../../../src/workflow/lifecycle/tests.rs#L154-L215) |
| 待决策、待发布核验 | 运行页根据实际 pending、失败事件和 can_advance 提供答复、重试或推进。答复绑定完整任务 ID 和请求，发布核验可以没有问题且不能推进。[desktop/live.rs:382–424](../../../app/src/desktop/live.rs#L382-L424) [src/model.rs:779–792](../../../app/src/model.rs#L779-L792) [src/engine.rs:340–349](../../../app/src/engine.rs#L340-L349) [engine/details.rs:214–239](../../../app/src/engine/details.rs) |
| 可选后续工作流 | 成功根任务的 `offer_handoff` 只产生回执。用户在任务详情选目标和简报，经操作 token 提交，运行时复核当前交付和来源。[workflow/lifecycle.rs:318–326](../../../src/workflow/lifecycle.rs#L318-L326) [operations/details.rs:375–402](../../../app/src/desktop/operations/details.rs#L375-L402) [model/details.rs:407–443](../../../app/src/model/details.rs#L407-L443) [workflow/continuation.rs:132–142](../../../src/workflow/continuation.rs#L132-L142) [workflow/continuation.rs:275–299](../../../src/workflow/continuation.rs#L275-L299) |

### 问题四　GitHub 的登记、执行和送达被压缩成一个状态

可选同步且 Editor 关闭时，`workflow_sync` 直接返回 `Ok(())`，未到入队语句。调用方仍可异步返回 Registered 或同步返回通过。桌面将 registered 投影为 queued，显示“排队中”，checked 显示“已完成”。因此即使看到这些字样，也无法证明已创建 Editor 作业。强制发布另有启用状态、目标与声明检查，不能套用这个例子。见 [github_editor/scheduler.rs:94–114](../../../src/github_editor/scheduler.rs#L94-L114) [workflow/lifecycle.rs:327–334](../../../src/workflow/lifecycle.rs#L327-L334) [workflow/lifecycle.rs:364–367](../../../src/workflow/lifecycle.rs#L364-L367) [engine/trace.rs:600–607](../../../app/src/engine/trace.rs#L600-L607) [desktop/live.rs:52–61](../../../app/src/desktop/live.rs#L52-L61) [workflow/handoff.rs:63–78](../../../src/workflow/handoff.rs#L63-L78)。

运行页只把匹配的异步 Hook 结果合并回登记节点。GitHub 走独立 Editor 调度路径。事件详情已有“外部执行结果另查回执”提示，派单页也提示可选同步仍可能对外发布。建议将未启用、已登记和外部送达分别呈现，只有可核对的作业或发布回执才显示相应状态。见 [src/trace.rs:474–486](../../../app/src/trace.rs#L474-L486) [github_editor/scheduler.rs:271–319](../../../src/github_editor/scheduler.rs#L271-L319) [engine/timeline.rs:371–397](../../../app/src/engine/timeline.rs#L371-L397) [work/launch.rs:191–201](../../../app/src/desktop/work/launch.rs#L191-L201)。

## 审计与历史改进

- **本次发生了什么。** 运行时按边界保存变化的回执，记录来源、版本、角色、事件、工具、调用、父调用和有效委派目标。桌面按冻结声明原下标校验名称，按任务、修订、完整键和处理器合并异步结果。运行页“Hook 回执”统计投影节点，同一激活与回执可以合并，重试仍分开。见 [lifecycle/journal.rs:76–129](../../../src/workflow/lifecycle/journal.rs#L76-L129) [engine/trace.rs:68–95](../../../app/src/engine/trace.rs#L68-L95) [engine/trace.rs:520–526](../../../app/src/engine/trace.rs#L520-L526) [src/trace.rs:399–440](../../../app/src/trace.rs#L399-L440) [src/trace.rs:995–1029](../../../app/src/trace.rs) [desktop/live.rs:537–549](../../../app/src/desktop/live.rs#L537-L549) [desktop/live.rs:737–762](../../../app/src/desktop/live.rs#L737-L762)。
- **问题五　委派命中依据没有完整呈现在回执抽屉。** 该抽屉只有工具节点填入调用和父调用，Hook 节点显示处理器、会话和回执摘要。“原始事件”打开经过筛选的事件卡，其 Hook 依据未单列实际 target。同名规则下区分具体委派目标仍需回查来源。建议显示来源角色、事件、工具、实际目标和声明序号，保留现有脱敏。见 [live/records.rs:102–132](../../../app/src/desktop/live/records.rs#L102-L132) [live/evidence.rs:349–395](../../../app/src/desktop/live/evidence.rs#L349-L395) [operations/documents.rs:27–43](../../../app/src/desktop/operations/documents.rs#L27-L43) [engine/timeline.rs:371–398](../../../app/src/engine/timeline.rs#L371-L398) [engine/trace.rs:900–934](../../../app/src/engine/trace.rs)。
- **换成当前草稿会怎样。** “对比历史版本”从项目取最多 200 条相关记录，优先同摘要，结果或反馈关联原触发事件，带实际目标重新匹配。应用前核对证据任务、事件 ID、原摘要和提案摘要。只更新已保存副本，旧任务保留冻结版本。见 [desktop/shell.rs:703–710](../../../app/src/desktop/shell.rs#L703-L710) [workflows/history.rs:23–36](../../../app/src/engine/workflows/history.rs#L23-L36) [workflow/improve.rs:79–115](../../../src/workflow/improve.rs#L79-L115) [workflow/improve.rs:124–149](../../../src/workflow/improve.rs#L124-L149) [build/dialogs.rs:435–464](../../../app/src/desktop/build/dialogs.rs#L435-L464) [workflows/history.rs:62–100](../../../app/src/engine/workflows/history.rs#L62-L100)。

**优先补的验收。** 先让同一个 child 委派案例从画布、角色侧栏、目录、未应用表单进入试验，再对照实际回执及历史重放。另用关闭 Editor 的隔离项目验证可选同步的作业数与可见状态。当时的离线交付测试覆盖重试、历史失败与独立复核计数。复验时按[后台窗口验收规程](../../../app/qa/business.md#manual-window-checks)核对界面与持久化记录。
