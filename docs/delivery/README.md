# Orbita 工程交付台账

最新的[桌面验收与恢复边界](convergence.md)单独记录本轮源码、安装包和业务回执。以下条目保留各自验收时的版本与范围。

目标是从首次安装到普通对话、编排、运行、恢复和交付都能在原生 GPUI 中操作，并能用 Runtime、Pi 和持久化记录复核结果。**用户最新更正覆盖原 03 和补充 1**。全局库每个模板只有一张缩略图，项目下仅有普通会话与运行主题。跨项目入口及验收规则见 [D01](decisions.md#d01) 和 X8。

## 基线与交接

登记时 HEAD 为 `c896589e81d83aa2610dc0f3daca9492e2009789`。共享工作树已有未提交修改、删除和新增文件，包括工作区锁文件、桌面资源和 CI。该提交不能单独标识被测源码。每轮附提交号、工作树源清单或差异摘要、环境和日志位置，变更后重验受影响链路。保留原有改动，勿将并行工作全部归给单一条目。

- [交付记录](final.md) · [架构和改动](architecture.md) · [原型对照](prototype.md) · [架构审查](architecture-review.md) · [Pi 调查](pi.md) · [Provider 核查](provider-check.md) · [工具语义](semantics.md) · [数据调查](data.md) · [打包调查](packaging.md)
- [问题、默认决策及接口](decisions.md) · [26 条原生复验](native26.md) · [16 条遗漏分支复验](native16.md) · [54 条流程、验证记录与安装包交付](acceptance.md) · [术语](../../CONTEXT.md) · [运行约束](../agent-workflow/README.md)
- 负责域后的编号对应本轮工作分组。01 对照原型，08 独立审查架构，22 建立登记。其余各组按表内职责并行开发。新增路径在模块合入后复核。流程、签名、安装与上线的证据分别登记。
- [首次集成](integration.md) · [本机通知](extension.md) · [性能](performance.md) · [许可](licenses.md)
- 独立审查包括[需求](review-spec.md)、[规范](review-standards.md)、[Hook](review-hooks.md)、[生命周期](review-lifecycle.md)。审查记录对应当时的工作树，修复情况以复测为准。

按用户追加要求优先记录实际电脑操作，单测聚焦关键行为。可信本机默认以当前用户权限执行，取消额外通知授权和旧格式兼容要求，见 [D14–D25](decisions.md)。全局模板提交主题后自动预检，明确确认后派单。

S 为第九节补充，X 为跨模块与新增问题。表内列出实现入口和已取得的证据，完整行为以验收栏为目标。N 为后台原生窗口，O 为离线 Pi 或内存 GPUI，W 为工作区具体用例，P 为 Provider 回环探针，M 为本机 MLX 真实推理，R 为性能采样。用例简称可在[验收记录](acceptance.md)所列日志中搜索。单项通过不代表整条命令通过。最终包和后续复测由[交付记录](final.md)汇总。

## 工程矩阵

|ID|用户需求|核对重点|GPUI 入口|Runtime、Pi 或支撑入口|依赖|负责域 Agent|验收行为|流程 F|状态|证据|
|---|---|---|---|---|---|---|---|---|---|---|
|01|修复容器没有铺满的问题|浮层裁切|`app/src/desktop/shell.rs`|`app/src/desktop/ui.rs`|布局|桌面 02|边缘选中背景铺满，缩放后仍可滚动|49|部分验证|W compact_window、O compact_inspector，N 两种窗口。浮层全尺寸待查|
|02|重新设计全局导航|模式切换残留|`app/src/desktop/shell.rs`|`app/src/library.rs`|导航|桌面 02、17|单侧栏分全局库与项目，编排和运行各自切视图|02|部分验证|N home 与 timeline 同侧栏，O home_opens_the_workflow_library|
|03|完整实现项目侧边栏|项目归属更正|`app/src/desktop/sidebar.rs`|`app/src/model/launch.rs`、`src/workflow/handoff.rs`|D01|项目 17、23、32|项目仅列普通会话和运行主题，搜索折叠重开后恢复，模板拖放遵循D01|01,02,18|部分验证|O sidebar、global-topics，N 拖放、选项目、取消、切换后仍仅一张模板。O 重开保留折叠状态|
|04|精简顶部和常驻操作|顶栏密度|`app/src/desktop/shell.rs`|`app/src/desktop/ui.rs`|02|桌面 02|交通灯旁真图标，紧凑菜单无闪电和历史按钮|48|部分验证|N home 显示真实图标，timeline 紧凑操作，菜单逐项待查|
|05|全局清理冗余信息|低频入口可达性|`app/src/desktop/work.rs`|`src/runtime.rs`|04|桌面 02、14、15|删除重复说明，按需仍能审批检查发布|34,47|部分验证|N 预检与交付，O archive。外部发布未操作|
|06|完整普通会话能力|普通目录全链路|`app/src/desktop/work/chat.rs`|`src/workflow/chat/driver/stream.rs`|23|会话 14、16、28|无Git可发附件、补充、停止、续聊，工作可折叠且最终答复独立|03,04,06,07|部分验证|M 两轮和重开，内存 GPUI 实际显示增量并停止。O chat 重开后折叠区显示四次工具操作。见[模型验证](provider-check.md)|
|07|输入框模型与思考强度选择|下次请求参数|`app/src/desktop/work/models.rs`|`app/src/engine/provider.rs`|08|模型 14、24|发送前切模型和强度，核对实际请求|05|部分验证|P 六次回环，O writer_model。N 选择 fixture/parent，外部模型待验|
|08|统一所有 LLM 配置控件|能力一致性|`app/src/desktop/provider.rs`|`app/src/engine/provider.rs`|Provider|模型 12、13、14、19、24|会话、生成、角色、辅助编辑、Hook和预测共用选择，移除模型可恢复|05,53|部分验证|W provider_catalog，P 缺失模型拒绝。各编辑入口未逐项验证|
|09|展示真实 LLM 生成过程|编辑失败保护|`app/src/desktop/build/views.rs`|`src/workflow/improve.rs`|12|编排 15、28|显示真实交流与工具进度，可停止补充重试和回看，确认前保留原稿|11,12|部分验证|O compose 三请求、拒绝、保存及重开。N 停止生成后重试成功，采纳和拒绝均已验证。追加文字后旧预览失效|
|10|提示词预测与补全|过期结果与费用|`app/src/desktop/prediction.rs`|`app/src/engine/prediction.rs`|08|预测 13|灰字防抖，Tab接受、Esc取消，组合输入选区撤销切换后无旧建议|08|部分验证|O prediction 接受取消及撤销重做，W prediction_worker。组合态抑制已测，系统输入法待查|
|11|提示词预测设置|配置持久化|`app/src/desktop/prediction/settings.rs`|`app/src/engine/prediction.rs`|10|预测 13|开关模型强度及自定义提示独立，参考tips.md导入编辑重载和恢复默认|09|部分验证|W prediction_markdown_import、prediction_opt_in，N 项目导入、编辑、保存、安装副本重载和无工具请求内容已核对|
|12|统一工作流编辑模型|定义往返|`app/src/desktop/build.rs`|`src/workflow/config.rs`|S1|编排 12、15、19|角色和Hooks分签，同一草稿可定位错误、保护未保存修改并重开|10,15|部分验证|O manuscript-condition 与 compose，W saving_a_stale_draft|
|13|完整关系画布|配置边语义|`app/src/desktop/board.rs`|`src/workflow/roles.rs`|12|编排 12|拖动缩放适配、聚焦上下游，双向、自调用和Hook关联可编辑|13,17|部分验证|O edit_from_canvas，W measured_resize。复杂图拖拽待查|
|14|自然语言规则手稿|手稿保真|`app/src/desktop/build/views.rs`|`app/src/model/studio/prose.rs`|12|编排 15|行内选角色条件、引用文件交付物、拖排跳转再切图不丢参|14,15|部分验证|O manuscript 两项，W call_and_search_role_revisions。N 手稿拖排、改条件、文件、交付物、重开及指定路径读写|
|15|精简角色配置|引用完整性|`app/src/desktop/inspector.rs`|`src/workflow/roles.rs`|25|编排 12|头像职责提示模型关系可改，改名保身份，删除处理等待及规则引用|16|部分验证|W role_deletion_checks、removing_a_referenced_role，O writer_model|
|16|以真实角色会话为中心的运行现场|执行实例区分|`app/src/desktop/live/records.rs`|`src/workflow/activity/executions.rs`|23|运行 11、20|重复委派分卡，真实待启动和状态可辨，终态隐藏图标与进度|20,37|部分验证|N timeline 五次会话，W repeated_roles。全部状态切换待查|
|17|delegate_task 增加 title|标题语义|`app/src/desktop/live/records.rs`|`src/orchestration/delegation.rs`|21|调度 09、16、20|Schema至历史独立保存短标题，标题不授权|20,47|部分验证|W ordinary_chat_delegation_title，跨页面长标题待查|
|18|角色关系图和横向时间轴|共享事件投影|`app/src/desktop/live/timeline.rs`|`app/src/desktop/live/graph.rs`|16|运行 11、20|图默认展开，横轴含等待决策回传和跨行依赖，切换保留选区缩放|35,36,51|部分验证|N timeline、compact-reopen 三种复核均有连线，W intervals_use_one_clock、paired_receipts。大图待查|
|19|精确定位实际 Pi 会话|精确定位|`app/src/desktop/live/followup.rs`|`src/workflow/threads/operator.rs`|23|运行 11、20、25|悬停或键盘可看详情，点击定位消息，按生命周期限制续聊|38|部分验证|O followup 拒绝过期目标，W operator_followup。实机续聊待查|
|20|实时运行、历史记录与全部停止|停止竞态|`app/src/desktop/stop.rs`|`src/runtime/stop.rs`|24|调度 03、11、35、36|无回放和时间指针，取消确认无影响，显示停止中和部分失败，隔离迟到结果|42,43,45|部分验证|O stop-workflow，W stop_workflow，N 同窗分项目停止、未退出告警及迟到回写复测，终态事件和文件不变|
|21|全面重新设计 Tool 参数|参数归属|`app/src/desktop/rules.rs`|`src/orchestration/tools.rs`|X1|工具 05、09、16|逐参审计来源和必要性，宿主补上下文，错误取消和异步回执一致|24|部分验证|W workflow_schemas_match、O codemode，全部参数错误分支未穷举|
|22|重新设计 delegate_task.references|材料来源|`app/src/desktop/inspector.rs`|`src/orchestration/delegation.rs`|21|工具 09|显式外部引用可定位，拒绝越权及研究范围外材料，避免复制父会话|21,24|已验证关键路径|W delegations_reject_session_inheritance、workflow_delegates_only_a_brief|
|23|统一 Pi Session 身份|临时映射|`app/src/desktop/live/transport.rs`|`src/workflow/threads/sessions.rs`|Pi|会话 04、16、20|启动刷新thread_list，thread_id等于sessionId，队列只用task_id|03,38|部分验证|O chat 续接、W operator_followup，临时句柄转正待实机核对|
|24|统一异步执行机制|异步恢复|`app/src/desktop/operations.rs`|`src/orchestration/scheduler.rs`|23|调度 03、09、18、21|区分预留启动送达完成，超时重试唤醒后仍强制等待复核|20,21,34,44|部分验证|O wait、async、delivery，N 到期重试、三级逐层回传、等待决策重启后仅恢复一次|
|25|角色自调用机制|连续计数|`app/src/desktop/board.rs`|`src/orchestration/delegation.rs`|24|调度 10、12|关闭为0，开启默认1可至3，冻结上限拦截嵌套绕过，独立并行分计|33|部分验证|N 关闭、1 次、3 次及存盘，W self_call_limit。完整嵌套矩阵待查|
|26|接入 Pi 原生上下文和事件|时点字段|`app/src/desktop/rules.rs`|`assets/pi-tools.ts`|X2|Hooks 05、16、18|调用前仅可见授权上下文及参数，调用后才有实际结果|26|部分验证|W event_and_action_fields、typed_action_projects，O codemode|
|27|统一 Hook 核心抽象|业务化条件|`app/src/desktop/rules/editor.rs`|`src/workflow/hooks/matcher.rs`|X1|Hooks 05、18、19|Trigger、Matcher、Action支持类型比较及全部或任一，免写协议字段|25,30|部分验证|O hook-message 命中、跳过、重开，W typed_action_any|
|28|Hook 动作|动作真实性|`app/src/desktop/rules/editor.rs`|`src/workflow/hook_agent/fork.rs`|26,27|Hooks 18、19、21、29|独立Agent可追踪，Tool展示输入预期输出与实际回执，转发走thread_send|27,28,29|部分验证|O pinned_pi_extra_hook_full_access，W typed_action_replay、frozen_notification，N 跨任务接收者拒绝|
|29|Hook 执行追踪与防循环|防循环与来源|`app/src/desktop/live/evidence.rs`|`src/workflow/lifecycle.rs`|28|Hooks 11、18、20、21|每卡一个原创单色 SVG Hook 图标，按时序定位稳定编号，独立虚线卡无伪委派边，重启不重复副作用|30,31,32|部分验证|W agent_cycle、repeated_roles、delegation_hooks，N 复核命中、跳过、递归失败、重复完成事件及重开状态|
|30|保持 Orbita 的整体视觉风格|资源一致性|`app/src/desktop/ui.rs`|`app/src/avatars.rs`|01|视觉 02、12|核对头像、图标、文字层级及正常紧凑窗口|48,50|部分验证|N home、preflight、timeline 和紧凑窗口角色面板均可见图标头像|
|31|增强液态玻璃质感|玻璃可读性|`app/src/desktop/ui.rs`|`app/src/desktop/shell.rs`|30|视觉 02|对照背景、描边、透明层次和浮层文字对比度|50|部分验证|N 正常窗口玻璃层级可见，对比度未量测|
|32|全面实现交互动效|动效中断|`app/src/desktop/board.rs`|`app/src/desktop/ui.rs`|31|视觉 02、11、12|连续悬停切换、弹层、拖拽缩放反馈流畅，取消不残留|49,50|待动态验证|仅代码和静态截图，动效中断未验|
|S1|工作流模板与运行主题|全局复用|`app/src/desktop/sidebar/mini.rs`|`app/src/model/launch.rs`、`src/workflow/handoff.rs`|D01|项目 17、23、26、32|每模板一张真实角色头像关系与启用Hook缩略图，多项目主题各自冻结|18,19|已验证关键路径|O global-topics 两项目快照独立，W sidebar_mini，N home 单缩略图|
|S2|收到消息与来源追踪|来源栈|`app/src/desktop/operations/documents.rs`|`app/src/model/details/sources.rs`|19,29|会话 25|气泡正文展开，多层返回恢复项目主题角色视图缩放滚动消息草稿焦点，删规则仍可溯源|22,23|部分验证|W receipt_stack、child_receipts。N 两层定位、滚动、删规则后回看和返回后续写草稿。实体键未验|
|S3|独立用量统计|统计口径|`app/src/desktop/live/records.rs`|`src/usage.rs`|23|用量 04、20|各角色执行卡按每次角色执行显示该次已上报的输入/输出 Token、缓存读写与命中率、压缩记录、当前上下文及窗口；缺报标为未知，缓存不补零。复用同一聊天会话时，各次执行的上报值仍分别显示，不合并会话累计量或分摊给其他执行；顶栏不汇总|39|部分验证|N 重启还原 720 tokens，另测 Pi 压缩与整轮 31,480 tokens。W missing_partial、session_starts、repeated_roles。云端口径未验|
|S4|TodoList 与绿色进度线|计划事件|`app/src/desktop/live/records.rs`|`src/progress.rs`|16|运行 11、20|运行中，未成功角色有真实清单时按该角色最新 update_plan 的已完成数/总数画细绿线，悬停查看实际清单；未成功且无清单时不画线。角色成功完成后，无论没有清单还是清单滞后，都画满绿，实际清单状态保持原样。整次运行完成或取消后，关系图和时间轴隐藏完成勾与绿线，保留清单及历史详情|40|部分验证|W todo_list_survives、record_todo_list。N 已核空清单、角色 1/3、三态悬浮及交付/停止后隐藏绿线；成功角色满绿和整次完成/取消后的历史详情待复验|
|S5|普通会话信息浮层|信息入口|`app/src/desktop/work/chat/info.rs`|`src/workflow/chat.rs`|S3,S4|会话 14、17|标题和侧栏打开仅关系任务模型用量，外点重复点击Esc关闭并还焦|07,39,40|部分验证|N chat-info 实机开关，O chat-info 登记修正后 GPUI 复测通过|
|S6|TodoList 转实际任务|事项幂等|`app/src/desktop/work/todos.rs`|`src/workflow/chat/todo.rs`|S1,S4|调度 26、27|选择模板创建一次，重复进入原任务，完成回写，失败停止可重试并返回草稿|41|部分验证|N 双击转换，取消和策略拒绝后分别重新派单，完成回写，重启可分别返回新旧任务。W todo_picker、todo_reopens|
|S7|键盘和交互细节|焦点冲突|`app/src/desktop/input.rs`|`app/src/desktop/shell.rs`|03,10|桌面 02、13、17|搜索、换行、关闭、连续提交及异步更新不抢焦点，静止鼠标不覆盖键盘|08,49|部分验证|O sidebar、compact_workspace_search、prediction。输入法及鼠标焦点冲突待查|
|X1|Tool 语义目录与 YAML|描述漂移|`app/src/desktop/rules.rs`|`src/workflow/semantics.rs`、`assets/tool-semantics.yaml`|26|工具 05、18、19|YAML与真实Schema逐项比对，生成类型化编辑器，区分触发字段、动作输入、预期结果|24,25,26|部分验证|W workflow::semantics、O hook-message。编辑器逐工具待验|
|X2|Pi 原生 Code Mode|嵌套一致性|`app/src/desktop/live/transport.rs`|`assets/pi-tools.ts`|21|Pi 09、16|direct和codemode共用ctx权限预算取消等待结束决定，核对nestedCalls和父子ID|24,33|部分验证|O codemode 嵌套读写、预算、恢复，N Pi 使用 codemode|
|X3|持久化与事件恢复|当前数据恢复|`app/src/desktop/live/records.rs`|`src/store.rs`|23|数据 03、06、14|当前格式重开可恢复，乱序缺失事件重建一致，停止后不自启|19,46|部分验证|O reopen、stop-workflow，W journal_tests。异常中断未穷举|
|X4|保留完整交付能力|证据边界|`app/src/desktop/work.rs`|`src/workflow/publication.rs`|24|交付 03、06、37|保留工作区、修改、独立复核、检查、批准、归档、发布合并与后续任务各自凭据|34,47|部分验证|N 交付和三次复核，O archive、reopen。未对外发布合并|
|X5|性能与资源回收|长期负载|`app/src/desktop/live/layout.rs`|`src/store.rs`|18|性能 33|测流式重绘、布局次数、查询、内存、监听释放与预测竞争|45,51,52|部分验证|R 长历史和关系读取已测，未测原生帧率、长期内存|
|X6|安装与运行时分发|首装依赖|`app/src/desktop/shell.rs`|`app/packaging/verify-install.sh`|X4|打包 07、24、30|清洁环境验证资源、许可、Pi与Node发现、Provider引导及独立启动|53,54|部分验证|N 安装副本重开，模型与签名范围见交付记录|
|X7|本机通知动作|重复执行|`app/src/desktop/rules.rs`|`src/workflow/lifecycle/external.rs`|28|Hooks 18、19、29|预览无副作用，配置命中即运行内置 Bash 通知，同一事件不重复执行|28,32|已验证关键路径|W frozen_notification 与 failed_output，N 两次命中各写一份通知，试验前后文件与事件不变|
|X8|更正后的跨项目发起|跨项目误派|`app/src/desktop/sidebar.rs`|`app/src/model/launch.rs`、`src/workflow/handoff.rs`|D01|项目 17、23、32|拖放、点击、键盘仅开目标空白输入，取消不入队，提交自动预检，确认才派单|02,18,45|已验证关键路径|O sidebar 拖放、点击、键盘和预检，N 选择取消及派单，W prepare_topic|
|X9|验收覆盖与发布证据|检查与实机差异|[后台窗口验收](../../app/qa/business.md#manual-window-checks)|`check.sh`|X6|验收 30、31、34|新增流程核对界面与持久化记录，同版CI、双启动及双窗口分别取证|48,54|部分验证|N 两种窗口，GPUI 23 项通过。整体验收见交付记录，未跑同版远程 CI|
