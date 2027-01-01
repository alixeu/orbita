# Orbita 原型需求核对

按[原台账](README.md#工程矩阵)的 01–32 查找。依据原型说明（`PROTOTYPE.md`）、工具清单（`TOOL-MAP.md`）、本轮开始前的工作树和当前源码。「已有」表示此前可用，「补齐」指出本轮变化，「改用」表示原方案已调整。代码入口供复查，不能代替本轮原生窗口操作或真实模型请求的证据。

## 导航与普通会话

| 编号 | 结论与用法 | 核对入口 |
| --- | --- | --- |
| 01 | 补齐。工作区随窗口伸缩，菜单限制高度并可滚动。紧凑窗口仍需检查遮挡。 | [窗口布局](../../app/src/desktop/shell.rs) |
| 02 | 补齐。侧栏统一查找项目、模板和会话，⌘K 还可定位角色与运行主题。收放时工作区随侧栏宽度调整，中途反向从当前宽度继续。 | [侧栏](../../app/src/desktop/sidebar.rs) · [收放](../../app/src/desktop/shell.rs) |
| 03 | 改用 [D01](decisions.md#d01)。全局模板各一张角色与 Hook 缩略图，[项目下](../../app/src/desktop/sidebar.rs)只列会话和运行主题。拖到项目或点加号只开空白主题，提交预检、确认后才冻结新任务。 | [缩略图](../../app/src/desktop/sidebar/mini.rs) · [派单](../../app/src/model/launch.rs) |
| 04 | 补齐。运行页只留一条顶栏，上排显示运行编号和会话数，下排显示主题。窄窗用图标切换关系图与时间轴，选中底色随视图滑动。搜索、停止按运行状态显示。 | [运行顶栏](../../app/src/desktop/live.rs) |
| 05 | 补齐。快照、历史和控制移入「更多运行操作」。审批和发布仍须分别核对回执。 | [菜单](../../app/src/desktop/live.rs) · [运行操作](../../src/workflow/actions.rs) |
| 06 | 已有普通目录对话、文本附件、停止和续聊。展开工作摘要、工具回执或助手来源消息时，内容在原处淡入。最终回复单列。 | [对话](../../app/src/desktop/work/chat.rs) · [消息](../../app/src/desktop/work/chat/transcript.rs) |
| 07 | 补齐。点输入框下方的模型名，在当前会话上方的浮层中搜索模型或输入 `provider/model`，再选思考强度。切换模型时保留兼容的强度。Pi 未确认指定值时报错，实际使用值见运行记录。 | [入口](../../app/src/desktop/work/chat.rs) · [选择器](../../app/src/desktop/work/models.rs) · [Pi 确认](../../src/workflow/chat/rpc/turn.rs) |
| 08 | 补齐。聊天、起草、辅助修改、角色和预测按各自用途选模型。带问题的异步 Agent Hook 可单独覆盖模型和强度。 | [角色](../../app/src/desktop/inspector/role.rs) · [分叉配置](../../src/workflow/config/tests.rs) |
| 09 | 补齐。生成时看输出和工具次数，可停止后补充要求。辅助修改逐项采纳，起草结果仍需保存。 | [修改预览](../../app/src/desktop/build/dialogs.rs) · [流式输出](../../src/workflow/chat/driver/stream.rs) |
| 10 | 补齐。输入停顿后可用 Tab 接受灰字、Esc 取消。失焦、过期或草稿变化后丢弃旧建议。 | [预测](../../app/src/desktop/prediction.rs) |
| 11 | 已有独立预测设置。补齐导入、重新读取 Markdown 和模型校验。开启后会发送草稿、上文和帮助材料，可能计费。 | [预测设置](../../app/src/desktop/prediction/settings.rs) |

## 编排与运行

| 编号 | 结论与用法 | 核对入口 |
| --- | --- | --- |
| 12 | 补齐。新建工作流可预览三种示例，用示例替换自填目标前需确认。生成后「角色」「手稿」「Hooks」共用一份草稿。保存模板和运行是两次操作。 | [起草](../../app/src/desktop/build.rs) · [预览](../../app/src/desktop/build/preview.rs) · [工具栏](../../app/src/desktop/board/toolbar.rs) |
| 13 | 已有拖动、缩放和适配。选中角色可查看关联、设置自调用。聚焦角色时画布移向选中节点，连续缩放可累加，拖动或滚动会中断过渡。 | [画布](../../app/src/desktop/board.rs) · [关系](../../app/src/model/studio/graph.rs) |
| 14 | 补齐。手稿可改委派对象、条件、内容及文件路径，悬停可拖排同组条目。调用说明写入提示词，不强制委派。 | [行内编辑](../../app/src/model/studio/prose/inline.rs) · [手稿](../../app/src/desktop/build/views.rs) |
| 15 | 已有头像、职责、提示词与模型。补齐关系编辑。改显示名保留 ID，删除前需处理引用。 | [角色编辑](../../app/src/desktop/inspector/role.rs) · [引用](../../app/src/model/studio/inspector/roles.rs) |
| 16 | 补齐。按执行实例区分同名角色，待启动项没有 Pi 会话编号。运行中按记录显示思考、调用工具、回答、等待、完成或异常。 | [会话记录](../../app/src/desktop/live/records.rs) · [执行](../../src/workflow/activity/executions.rs) |
| 17 | 已有可选的单行委派标题 `title`，最多 80 个字符。卡片和助手来源用它识别任务，完整要求写在 `task`。 | [委派](../../src/orchestration/delegation.rs) · [助手来源](../../app/src/desktop/work/chat/transcript.rs) |
| 18 | 补齐。关系图追溯上下游，时间轴按事件绘制等待、决策、委派和回传。新增执行时，卡片或时间轴行与委派线一起淡入。平移回已有卡片不重播入场。 | [关系图](../../app/src/desktop/live/graph.rs) · [时间轴](../../app/src/desktop/live/timeline.rs) · [时段与回传](../../app/src/desktop/live/timeline/history.rs) |
| 19 | 补齐。点卡片核对会话与消息，仅可向仍允许追问的运行实例发送。点来源查看原记录，按「返回原消息」返回。 | [追问](../../app/src/desktop/live/followup.rs) · [来源](../../app/src/model/details/sources.rs) |
| 20 | 改用实时记录和静态历史，无播放器或时间指针。「全部停止」须确认，仅针对所选运行，保留已有成果与时段。 | [停止](../../app/src/desktop/stop.rs) · [运行时](../../src/runtime/stop.rs) |

## 委派、Hook 与外观

| 编号 | 结论与用法 | 核对入口 |
| --- | --- | --- |
| 21 | 补齐。工具参数、执行结果和动作分开声明。桌面新建规则提供 7 个 Pi 和 8 个协作触发工具，定义文件另支持 `update_plan`。 | [工具目录](../../assets/tool-semantics.yaml) · [桌面筛选](../../app/src/model/studio/rules/semantics.rs) |
| 22 | 补齐。同会话消息可只传 `message_id`，工作流可附版本。跨会话带 `thread_id`，不复制父会话。原生检索角色不接收引用。 | [普通会话测试](../../src/workflow/chat/tests.rs) · [工作流](../../src/orchestration/delegation.rs) |
| 23 | 已有。启动后刷新 `thread_list`，用 Pi 的 `sessionId` 定位会话。启动前的临时句柄不能证明已执行，队列操作用 `task_id`。 | [会话映射](../../src/workflow/threads/sessions.rs) |
| 24 | 补齐。区分预留、启动、送达和完成。直接调用与 Code Mode 嵌套委派都遵守宿主的强制等待。 | [Pi 桥接](../../assets/pi-tools.ts) · [嵌套调用测试](../../tests/codemode.mjs) |
| 25 | 已有。连续自调用默认关闭，可设 1–3 次，按分支计算。经通用助手中转不能重置上限。 | [调用链校验](../../src/workflow/roles.rs) |
| 26 | 补齐。调用前只看允许的上下文和参数，调用后才有结果。失败或取消不提供成功回执。 | [事件字段](../../src/workflow/hooks/matcher.rs) |
| 27 | 补齐。选触发时机、全部或任一条件和动作。试算列出命中与跳过原因，不执行动作。处理失败须明确匹配「执行结果 是 失败」。 | [试算](../../app/src/desktop/rules/trial.rs) · [失败用例](../../src/workflow/hooks/action_tests.rs) |
| 28 | 改用已声明的两种工具动作。发送会话消息可附选定字段，本机通知执行固定脚本。异步分叉提问只用于调用前后、角色返回或工作流结束，须有来源会话，不授予批准。 | [消息](../../src/workflow/lifecycle/actions.rs) · [通知](../../src/workflow/lifecycle/external.rs) · [分叉](../../src/workflow/hook_agent.rs) |
| 29 | 有关联的卡片各显示一个单色 Hook 图标。点图标打开触发记录，按运行内的 H001 等编号查看来源、分叉与回执。独立分叉不画普通委派线。分叉不再触发下一轮规则。 | [卡片入口](../../app/src/desktop/live/graph.rs) · [编号](../../app/src/desktop/live/records.rs) · [回执](../../app/src/desktop/live/evidence.rs) · [防循环](../../src/workflow/hook_agent/tests.rs) |
| 30 | 视觉基线要求欢迎页、聊天页、关系画布和运行页统一使用中性色底，不加背景图片、极光或背景染色，保留玻璃材质、角色头像和图标。演示入口设在「设置」，使用独立的只读工作区，退出后返回原工作区。标题、正文和注释分设字号与行高。通用图标按钮改为圆形，键盘聚焦时显示轮廓。 | [头像](../../app/src/avatars.rs) · [控件](../../app/src/desktop/ui.rs) |
| 31 | 部分实现。玻璃模式下，「更多」菜单用半透明底、内缘高光和双层阴影，未实现实时背景折射。面板可选纯色，也遵循系统减少透明度设置。搜索或模态窗口打开时侧栏改用纯色。 | [浮层](../../app/src/desktop/ui.rs) · [材质选择](../../app/src/desktop/shell.rs) |
| 32 | 部分实现。通用按钮的悬停、按下反馈和卡片选中标记约 160 毫秒，搜索、模型选择浮层和「更多」淡入约 180 毫秒，侧栏收放和设置面板入场约 240 毫秒，切页约 320 毫秒。 | [动效](../../app/src/desktop/ui/motion.rs) · [侧栏与浮层](../../app/src/desktop/shell.rs) · [运行菜单](../../app/src/desktop/live.rs) |

## Nexus 测试与演示验收目标

Nexus 的组织定义入口为 [`app/assets/nexus/organization.yaml`](../../app/assets/nexus/organization.yaml)。从「设置」→「演示模式」→「进入演示」应打开只读示例，展示 6 个部门、18 个角色及其原文说明和授权调遣候选。验收对照数据源核实角色、部门顺序和全部中文关系；每个角色的普通调遣候选都包含自身。候选名单表示可选目标，不表示固定执行顺序，运行图只表示实际调用。

逐项核对 12 条 Hook 的所有者、事件、条件、动作、目标和模式。所有者、条件和动作依用户中文原文；所有者为角色名或「全局」，角色目标使用对应中文角色名，工具型目标为 `null`。仅「工具异常调查」与「性能异常调查」为异步，其余 10 条同步。Hook 目标只能在对应事件的精确条件下进入，不能变成普通调遣权限或扩大工具、文件及下游角色权限；禁止 Hook 重入。测试递归约束为同一路径中同角色最多再自调一层，并拒绝跨角色回返到该路径的任何祖先。

演示只能查看和切换示例，不写入正式工作流库，不自动执行任务或 Hook，不启动模型、不访问网络或凭据、不更改默认团队或用户项目。若进行真实模型演练，Nexus 仅使用 Luna。固定 Pi 兼容性检查与协议回环兼容性检查不调用真实 Luna 模型，也不计作 Luna 实跑。正式代码的 `run_checks` 必须先于独立终审；正式文档不配置 `run_checks`。Nexus 演示不执行这两类交付动作。

Nexus 测试与演示的证据统一保存到 `target/qa/ld-delivery/regression/nexus/`。

## 看记录时注意

- **浮层退场**　在原视图关闭搜索、设置或运行页的「更多」时，文字和控件立即移除，仅保留不可交互的面板轮廓，约 180 毫秒内淡出。搜索和设置的遮罩同步淡出。切换页面时不保留旧浮层。
- **用量与清单**核对目标：按每次角色执行分别显示该次已上报的输入/输出 Token、缓存读写与命中率、当前上下文及窗口；缺报标为未知，缓存不补零。即使复用同一聊天会话，各次角色执行也只显示各自上报值，不合并会话累计量或分摊到其他执行；顶栏不汇总。运行中状态图标变化时渐显；未成功角色有真实 TodoList 时，绿线按该次执行最新清单的已完成数/总数伸缩，无清单时不画。成功角色无论没有清单或清单滞后都画满绿，实际清单保持原样。整次运行完成或取消后，关系图和时间轴隐藏完成勾与绿线，仍保留用量、上下文、来源、Hook 和打开对应记录的入口。[会话详情](../../app/src/desktop/live/evidence.rs)应以文字保留清单状态。
- **普通会话**从标题或侧栏进[会话信息](../../app/src/desktop/work/chat/info.rs)。切换已有会话或查看助手来源只读，不唤醒 Pi。助手等待答复时，[问题留在根会话](../../src/workflow/chat/tests.rs)。未完成项可[转为任务](../../app/src/desktop/work/todos.rs)，重开看原任务，失败或停止后可重新派单。
- **历史对比**用原事件分别试算冻结定义和草稿。需要原调用参数、目录或回执时，[核对 Pi 记录和宿主证据](../../src/workflow/improve/recording.rs)，不足或冲突则拒绝比较，不重新执行工具。
- **权限**由运行时复核。工具动作只开放声明的选项，启用工具的 Agent 仍能以当前系统用户权限操作文件和 Shell。只运行可信定义，隔离凭据。见[本机权限](../agent-workflow/README.md#pi-codemode)和[Hook 规则](../agent-workflow/README.md#hook-顺序和重放)。

**仍需复核**　窗口未激活或开启「减少动态效果」时直接显示终态。后台截图只能核对布局与终态，连续切换、拖动打断和过渡节奏需按[原型验收要求](prototype.md)另行人工核对。逐帧性能评估暂缓。本文未核验真实模型响应、窗口交互或重启后的显示。实机复核还需核对模型和思考强度、紧凑窗口、输入法及重启后的模板、会话与任务记录。
