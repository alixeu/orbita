# 集中验收与交付证据

[工程矩阵](README.md) · [决策](decisions.md) · [桌面验收规程](../../app/qa/business.md) · [检查脚本](../../check.sh) · [CI](../../.github/workflows/orbita.yml)

本表对应共享工作树 `c896589e` 加未提交改动。用户要求优先电脑操作，保留关键回归。每行按实际证据填写，单项仅覆盖所述部分。「待」为无原生操作回执，「—」为该项未单列模型检查。M 表示 Qwen 模型的本机 MLX 真实推理，与脚本响应的离线夹具分开记录。本轮未使用外部模型服务。

## 新增原生验收

原来标为待验的 26 项均已操作，范围与缺口见下表「原生窗口」列。上轮证据见[26 条原生操作](native26.md)。其中 16 条的最新复验、数据库核验及剩余系统操作见[分支复验](native16.md)，本表已更新这 16 行。追加检查使用 1280×800 后台原生窗口和受控回环回复。快捷键、系统文件选框及外部模型未计入本次电脑操作。

## 原生操作 N

后台窗口 `dev.orbita.desktop`，PID 33306，窗口 10857，1280×800。`target/qa/native-verified.log` 对正常窗口 36 次、紧凑窗口 34 次核对均为 active=false。操作员记录从全局模板加号选 notebook 后取消，再在 project 选 Local sum，预检通过后确认派单。真实 Pi 接入本机回环服务，`native-fixture.log` 记录首次故意返回 HTTP 400，到期重试后调用 Code Mode、写入、请求复核，再出现三组读取、检查和批准。操作员另核数据库任务 `2e0e4cb40fc244d6a18921a0b15eabbb` 为 done，第 99 个事件及 `proposal.md` 内容为 `17 + 25 = 42`。只读查询的字段摘录和交付文件分别见 `target/qa/native-business.json`、`target/qa/native-proposal.md`。

截图在 `target/qa/native-*.png`。按步骤查 home、choose、launch、preflight、dispatch、advance、retry-ready、retry、second、review-1 至 review-3、timeline。时间轴显示五次会话，一次失败、四次完成，三个 reviewer 会话构成一组独立复核。同一临时数据目录另在 1000×650 的安装副本重开。PID 63340，窗口 10879，后台状态已逐步核验。紧凑窗口操作见 compact-home、compact-reopen、compact-picker、compact-drag、compact-cancel、compact-notebook、models、chosen、chat-info、canvas、role-form、self-call-3 和 self-call-saved。第一次后台启动曾获得前台，已在点击前结束该测试进程。修订后的后台模式由 AppKit 明确设置为 Accessory。最后一次紧凑窗口关闭点击未能确认退出，随即停止原生交互，核验路径和进程身份后终止该测试进程。没有操作用户原有窗口。

## 证据来源

- 最终 `target/qa/accept.BohMCp/` 完整验收退出 0。505 个文件的清单与交付时一致。24 项桌面及 Model 流程通过，安装副本的空库和已有项目无窗口启动均通过。安装后复测见 `target/qa/extra16/install.log` 以及[模型验证](provider-check.md)。
- 首次通过的工作区、离线和桌面回执见 `target/qa/accept.b0F6GX/check.log`。该次 `sh check.sh accept` 已打印 `PASS workspace tests`、`PASS 24 desktop tests including Model` 和 `PASS offline tools and Pi integrations`。以下 W、O 记录保留中途失败，便于追查。
- W 对应 `target/qa/workspace-2.log`。Runtime 库 987 通过、7 忽略，桌面库 61 通过，桌面二进制 257 通过、7 忽略。脚本随后在第 240 行报告意外的 `&`，状态文件为 2。
- O 对应 `target/qa/offline-1.log`。固定 Pi 1.12.0 及回环夹具。桌面 24 项通过后，登记检查漏列 `desktop::interaction::chat::chat_info_dismisses_and_preserves_composer`，状态文件为 1。`check.sh` 已登记 chat-info，`app/src/desktop/interaction/chat.rs` 已补精确回执，后续 `target/qa/gpui-2.log` 23 项全部通过，包含 chat-info 和 followup 的独立回执。
- `target/qa/extra16/clippyb.log` 无错误。依赖 block 0.1.6 有未来 Rust 兼容警告。P 见 [Provider 回环](provider-check.md)，R 见[性能实测](performance.md)。用例短名在对应日志内检索。后续复测和包版本以 [交付记录](final.md)为准。

## 流程对照

|流程|业务|关联项|操作与预期|自动化和本机实测|原生窗口 N|外部模型|
|---|---|---|---|---|---|---|
|F01|新建项目和重新打开项目|03|在临时目录新建、关闭、重开，核对项目路径与已存会话|O choose_import_and_dispatch、sidebar 重开折叠|已打开既有项目，未新建|—|
|F02|多项目切换和状态隔离|02、03、X8|切换 A/B，项目仅列各自会话与主题，库中模板仍各一张，草稿和权限不串|O global-topics、sidebar|实机切换 notebook，原主题隐藏，仍仅一张模板|—|
|F03|普通会话创建和多轮交流|06、23|无 Git 目录发附件再追问，核对同一 Pi 会话的连续消息|M 无 Git 两轮和四条消息恢复，附件先选后改文件，Pi 收到原快照。O chat 三请求|点「附件」拒绝无效 UTF-8，重选 vases.md，发送前改盘，Pi 收到原快照。无 Git 多轮见上轮。临时同窗选框，未操作 macOS 系统选框|未验|
|F04|实际流式回复|06|最终答复前观察多次真实增量，折叠工作过程仍可读正文|M 首轮 8 批，追问 5 批。内存 GPUI 看到 5 次不同预览并显示完整回答|首轮完成前逐段增加，长回复跟随到底部。完成后可展开及收起工作过程，正文仍可读|未验|
|F05|模型和思考强度切换|07、08|切换后对照下次请求及重开值，不支持的强度不可误发|P 能力与切换，O writer_model 保存|选 fixture/parent，读取 off，聊天页回显|未验|
|F06|停止当前模型回复|06|中途停止，保留已有文本，迟到增量不续写，下一轮仍可发|M 紧凑 GPUI 点击停止，确认断流并保留前轮。旧版未保存预览，修复后以单独事件保留。W live_chat_stop、stale_chat_stop|停止后服务断流，保留已停止的半截正文，再发一轮完成，下一轮没有把半截正文当历史答案|未验|
|F07|消息历史和草稿恢复|06、S5|编辑未发草稿并切换后重启，核对历史、顺序和草稿归属|M 第二进程恢复原答复与未发草稿，O chat、W late_receipt|信息浮层打开与关闭。草稿恢复由 O 核对|—|
|F08|提示词预测、接受和取消|10、S7|Tab 接受、Esc 取消，组合输入和切换后的过期结果不插入|M 无工具请求显示建议，Tab 接受后撤销，语义不准确。O prediction 含取消及重做|已有建议时标记拼yin，组合中清掉建议且无请求，提交拼音后只发一次。接受和取消见上轮。未操作实体 Tab、Esc 或系统输入法候选框|未验|
|F09|Markdown 提示词设置|11|导入修改保存重载再恢复默认，对照预测实际输入|W prediction_markdown_import、opt_in_and_markdown|用临时输入控件直接改写 tips.md，保存，核对两次无工具请求。安装副本重启并重载，N16输入 仍在。导入与恢复默认见上轮|未验|
|F10|工作流创建|12|在全局库创建并重开，核对唯一缩略图及角色关系|O compose 确认保存重开。M 单角色回复预检、派单、重开和幂等|仅见新建页|—|
|F11|AI 生成工作流|09|观察生成请求和进度，补充或停止后重试，确认才落盘|O compose 三次请求、拒绝后保存|生成 Inventory 时停止，服务断流，原目标保留。重试后先看草稿，确认保存才增加模板|未验|
|F12|AI 辅助编辑|09|保留未保存修改，拒绝或应用失败不覆盖，成功后可回看来源|W preview_draft、saving_a_stale_draft，N 起草中断与重试见 F11|AI 差异生成后修改要求，原采纳入口消失并提示重新预览，已保存的文件与交付物未被旧提案覆盖。拒绝与采纳见上轮|未验|
|F13|关系画布编辑|13|拖动缩放、适配、键盘聚焦上下游，重开检查关系|O edit_from_canvas、W compact_window|关系画布打开并编辑角色，保存后缩略图更新|—|
|F14|规则手稿编辑|14|行内改条件、文件和交付物并排序，跳转角色后检查参数|O manuscript、manuscript-condition|手稿行内填写 left.txt 和 proposal.md，保留审核关系。安装副本重开画布和手稿，按同份定义派单，Pi 读取、写入并通过三轮复核。条件与拖排见上轮|—|
|F15|两种视图双向同步|12、14|双向切换并重载，对比稳定身份、条件、顺序与动作参数|O manuscript-condition 重开，W call_and_search_role_revisions|画布编辑的路径与结果在手稿回显，手稿拖动后重启，角色及动作顺序保持|—|
|F16|角色创建、编辑和删除|15|改名保持引用，删除有依赖的角色须处理委派、等待及规则|W role_deletion_checks、O writer_model|已改作者的自调用选项，未实机删除角色|—|
|F17|关系创建和删除|13|新增双向和自调用边再删除，持久定义与图一致|W preferred_edges、O edit_from_canvas，双向删除待查|开启自调用，关系画布出现自调用标记|—|
|F18|同一工作流多次复用|03、S1、X8|全局模板拖到 A/B 或点击、键盘选项目，均开空白输入。取消不入队，提交自动预检，通过后确认才创建独立主题，拒绝可见，无模板复制移动或源数据继承|O sidebar 三种入口、global-topics 两项目|点击及拖放至 notebook，取消后未新增任务。project 派单成功|—|
|F19|修改模板后历史运行保持不变|S1、X3|改模板再开新主题，旧快照、会话和成果保持原值|O global-topics 两版同模板快照独立|模板保存上限 3，旧任务冻结定义仍未设置此字段，成果保留|—|
|F20|多角色并行委派|16、17、24|并发启动同角色两次，对照独立标题、任务和真实会话|O wait、async 分别通过，W parallel_reservations|见三次复核，未证并行委派|未验|
|F21|多层父子任务|22、24|核对祖孙链、等待和结果回传，父任务未获必要回执不可交付|O wait、async，N 三级链路|三级委派回传后，故意省去 request_review，事件 95 拒绝交付。到期后在窗口重试并完成复核，原任务最终 done|未验|
|F22|Agent 之间发送消息|S2|发送后分别比对入队、接收和处理记录，重复投递不重发|W cross_branch_session_messages、typed_action_replay|真实 Pi 消息 call_4、call_6 各重放一次，分别复用消息 1、3。连同两份结果共四条，四条均已观察|—|
|F23|消息来源跳转与返回|S2|展开气泡多层跳转再返回，恢复视图、焦点和草稿，已删规则仍有历史|W receipt_stack、child_receipts，N 草稿续写，系统键盘焦点待查|删除 Source23 转发规则并保存，从历史消息定位原触发记录。另在运行中的 Analyst 输入草稿，跳至 Specialist 返回，无需再次点输入框即可续写，未发送|—|
|F24|Tool 实际调用|21、22、X1、X2|对照直接及嵌套调用输入、结果、预算和父子调用编号|O codemode 嵌套写入及回执|codemode、写入、读取和检查|未验|
|F25|Hook Trigger、Matcher、Action 配置|27、X1|配置多条件全部或任一，重开后类型和比较值一致|O hook-message 预览及保存重开|设置全部满足、路径等于 left.txt 且执行成功，选择转发到 host，重开核对条件和顺序|—|
|F26|Hook 调用前和调用后字段变化|26、X1|同一调用前隐藏结果，调用后可选择实际返回字段|W event_and_action_fields、typed_action_projects|工具执行前隐藏结果并标记既有结果条件不可用，执行后可再次选择结果与转发|—|
|F27|Hook Agent 分叉提问|28|核对来源快照与独立会话身份，原会话无附加写入|O pinned_pi_extra_hook_full_access，分叉机制见 Pi 探针|独立观察者回答 17。两个 Pi 会话编号不同，继承 filtered_snapshot。逐行核对，分叉问题和回答仅出现在独立日志|未验|
|F28|Hook Tool 动作|28、X7|预览无副作用，配置命中即执行本机通知，记录结果且不重复执行|W frozen_notification、failed_output|工作流启动前与读文件后各送达一次，重开可见完成。试验命中一条，前后两份文件的标识、摘要、修改时间及 150 条事件均不变|—|
|F29|消息和工具结果转发|28|定向转发消息和实际结果，核对接收内容、来源与权限|W typed_action_replay、typed_action_projects|A 的接收者只观察到成功状态和空回执。B 指定 A 的会话时收到 Unknown workflow thread，数据库无 DENIED29 投递|—|
|F30|Hook 命中、未命中和失败|27、29|分别制造匹配、跳过和动作失败，检查原因与回执|O hook-message 命中与跳过，W failed_output|命中、四次跳过及递归失败均有回执，点击失败项能看到具体规则|—|
|F31|Hook 事件编号与精确追踪|29|多次事件在来源、目标和回执编号一致，重启再定位|W repeated_roles、delegation_hooks，编号重启待查|时间轴见图标，未点入|—|
|F32|Hook 重复和循环拦截|29、X7|重放及间接递归无重复副作用，拦截原因可查|W agent_cycle、frozen_notification|同一 read 完成事件 call_25 共送入两次，Pi 接口拒绝重复完成，只有一条 Hook 消息，状态为 saved。递归拦截见上轮|—|
|F33|角色自调用及限制|25、X2|测试关闭、默认一次和三次上限，重试及嵌套不能绕过，独立分支互不扣减|W self_call_limit 并行及跨助手|实机从关闭切至 1 次，改 3 次并核对存盘|未验|
|F34|用户决策和等待恢复|05、24、X4|等待中重启并答复，核对只唤醒一次，过期答复拒绝|O wait、archive，N 重启答复|两窗口打开同一等待决策，第一窗口提交 Equation，第二窗口提交过期 Summary 被拒绝，只有一次答复和一次恢复|—|
|F35|实时角色关系图|18|对照真实父子和等待关系，单纯配置边不显示为执行|W live_tick、paired_receipts|紧凑重开能看到作者到三种复核的连线，未验大图|—|
|F36|横向关联时间轴|18|对照并行区间、等待、回传和决策，切图保留定位|W intervals_use_one_clock|时间轴有五行、失败及完成时段|—|
|F37|角色状态变化|16|核对思考、工具、回复、等待、失败与终态事件，终态隐藏图标|W repeated_roles、live_tick|失败、重试、完成可见|—|
|F38|角色会话定位和继续交流|19、23|图和时间轴进入同一准确消息，未启动不可假续聊|O followup 拒绝旧目标，W operator_followup 续接重开|点击首次失败的时间轴会话进入真实 Pi 历史并返回。未实机续聊|未验|
|F39|Token、缓存和上下文统计|S3、S5|每次角色执行独立核算 Provider 上报的输入/输出、缓存读写与命中率、压缩、当前上下文及窗口；复用同一聊天会话也不合并执行间累计量，缺报显示未知且缓存不补零|W session_starts、missing_partial、repeated_roles|Pi 实际执行压缩，压缩前 30,800，整轮 31,480，缓存读取 6,272，命中率 20%。重启一致，未上报的上下文窗口保持未知|未验|
|F40|TodoList 与任务进度|S4、S5|未成功角色有真实清单时按完成比例显示并核对悬停明细，没清单不画线；成功角色无论没清单或清单滞后都满绿且不改实际清单；整次运行完成或取消后隐藏完成勾和线，保留历史|W todo_list_survives、record_todo_list，N 悬浮三态|普通会话从空表到 0/1、交付后 1/1。角色执行时 1/3，悬浮显示完成、进行中、待办，交付或取消后隐藏进度线，保留历史|—|
|F41|TodoList 转实际任务|S6|双击仅建一项，重启仍可回源，成功同步，停止失败可显式重试|W todo_picker、todo_conversion、todo_reopens|转任务前输入新草稿。首次任务遭拒后明确重派，双击只新增一项，原任务 blocked，新任务 done。安装副本重开，草稿、两条关联和 1/1 都在|—|
|F42|停止整个运行|20|先取消再确认，检查队列、活跃角色、等待和异步作业，部分失败可见|O stop-workflow 取消、确认、进程退出和部分失败|停止覆盖 1 个任务、1 轮运行、2 个角色、1 个异步作业。超时后窗口报告 2 名执行者未确认退出，释放后登记和作业均清空。取消确认见上轮|—|
|F43|停止后历史和部分成果保留|20|核对停止前文件、消息、时段及未完清单，拒绝迟到写入|O stop-workflow 重启保留历史|停止后放行作者及观察者的迟到回复。旧版从 21 条事件增加到 22 条，修复和安装复验均维持 21 条，文件摘要相同，重开保持已取消|—|
|F44|运行失败、重试和恢复|24|注入可恢复失败，显示原因，重试只执行所需步骤|O delivery 到期重试，Model 拒绝提前重试|首次 400 后到期重试并交付|未验|
|F45|多运行并发与停止隔离|20、X5、X8|并行两个主题及普通会话，停其一，另两者继续|O stop-workflow 其他项目未变，W stop_workflow_is_atomic_scoped|同窗跨项目启动 A、B 并转后台，前台发送聊天 C。停 A 后 B、C 都继续，另停 B 后 C 仍继续。最后单独停止 C，留存部分正文|—|
|F46|应用退出和重启恢复|X3|重开项目核对定义、会话、事件及待恢复任务，已停止不重启|O reopen、stop-workflow、global-topics|正常窗口交付后关窗，紧凑安装副本重启并重开同一主题|—|
|F47|历史记录与成果查看|05、17、X4|从主题定位成果和版本，独立核对复核、检查、批准及发布状态|O history、archive、reopen|已交付状态和历史失败，文件另核|—|
|F48|正常窗口及紧凑窗口|04、30、X9|分别记录正常与紧凑窗口控件可达和后台状态|O compact_inspector、minimum_window_size|1280×800 与 1000×650 分别核对 PID、窗口、非激活和可见结果|—|
|F49|不同窗口尺寸及动态布局|01、32、S7|连续缩放窗口，检查弹窗、滚动、搜索选中背景和焦点|W measured_resize、O compact_workspace_search|分别启动两个尺寸，未连续缩放|—|
|F50|玻璃材质、视觉细节和交互动效|30、31、32|对照原型检查文字对比、玻璃层级、过渡中断及键盘操作|W text_preferences 仅覆盖缩放|静态玻璃与头像，动效待验|—|
|F51|大规模角色和复杂关系图|18、X5|记录角色数、边数和布局耗时，确认长标题不裁切、边不穿卡|W sidebar_mini、R 关系读取|未验密集图|—|
|F52|长会话及大量历史记录|X5|记录消息量、历史量、重绘、查询与内存，切页后监听释放|W ordinary_history_scale、R 历史读取|未验长时窗口负载|—|
|F53|凭据缺失和模型不可用|08、X6|隔离环境移除可用模型，错误可见且不泄密，恢复配置后重试|P 缺失模型拒绝，缺凭据引导待查|故意 400 不覆盖凭据异常|未验|
|F54|DMG 安装与独立启动|X6、X9|挂载复制到隔离目录，脱离仓库启动，验证资源、对话、工作流及项目重开|挂载、复制、卸载、安装副本双启动和 Pi RPC 见交付记录|早期已验证紧凑窗口。新安装副本卸载映像后启动八次，重开设置和历史、三轮复核交付及同窗并发见分支复验|未验|

## 执行与回填

以临时项目、独立 HOME 和 ORBITA_APP_HOME、受控模型配置运行。行为修改先复现再修复，保存失败及复测日志。桌面流程按[后台窗口验收规程](../../app/qa/business.md#manual-window-checks)操作，独立读取存储并重开复核。工具变更同步核对 `tests/workflow-pi-offline.py`、`tests/fixtures/pi.sh`、`tests/workflow-tools.cjs` 和 `tests/codemode.mjs`。

|根目录命令|核对内容|本表结果|
|---|---|---|
| `sh check.sh prepare` |固定 Pi 依赖及编译|首轮通过，见 `target/qa/orbita-prepare.log`。之后有代码变更|
| `sh check.sh` |macOS 工作区及集成，其他平台默认 core|最初 W 脚本退出 2。修正并固定脚本后，accept 中同一工作区命令通过|
| `sh check.sh offline` |Node、Python、离线 Pi|最初 O 登记检查退出 1。补登后 accept 离线阶段通过，含 24 项桌面与 Model 用例|
| `sh check.sh gpui --log`（历史命令，已移除） |内存平台断言、完整名称和回执，日志在 target/qa|23 项通过，见 `target/qa/gpui-2.log`|
| `sh check.sh package` |应用与映像签名、资源、启动|由 accept 执行相同打包分支，未另跑独立 package 命令|
| `sh check.sh accept` |隔离验收，保存源清单、report.txt 和 check.log|见 `target/qa/accept.BohMCp/` 和[交付记录](final.md)|

证据按工程编号、流程、环境、操作、可见结果、持久记录与重启结果登记。回归失败和复测经过见[交付记录](final.md)。

- 依赖准备安装 121 个 npm 包，编译工作区测试目标。首轮集成检查暴露了回放残留、侧栏模块路径和新派单来源匹配错误，见[首次集成复核](integration.md)。
- [Pi 探针](pi.md)验证独立分叉、工具执行顺序和思考选项。[模型验证](provider-check.md)分别记录六次离线模型能力请求、两次不存在的模型拒绝，以及本机 MLX 实际推理的独立证据。
- [安装脚本](../../app/packaging/verify-install.sh)已在临时测试映像上验证，已拒绝缺少内置运行时的旧包。临时包不作为交付物。

独立审查分别覆盖产品、端到端、架构、Tool 与 Hook、并发生命周期、视觉性能。逐条记录文件位置、影响、复现、修复及复审结果。发布前核对同版 linux、repository-robots、offline-regressions、product 四项 CI。分别收集 `PASS orbita startup project=none` 和 `PASS orbita startup project=loaded`。后台原生验收另需授权及 WindowServer，按规程设置 ORBITA_BACKGROUND=1，逐步核验隔离、应用、PID、窗口 ID 和非活动状态。失败即停该部分，记录原因，禁止前台操作或使用用户输入设备和剪贴板。正常与紧凑窗口分别取证。

## 安装包交付栏

目标为 Apple 芯片 macOS 26 及以上，应用标识 `dev.orbita.desktop`。本次使用独立的验收目录。请按[交付记录](final.md)中的路径及 SHA-256 核对候选文件。仅使用本地临时签名，未做 Developer ID 签名、Apple 公证或对外发布。
