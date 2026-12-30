# 工作流 Hook 的配置与交互调研

**建议让用户在三个时点分别看清规则、执行条件和决策后果。** 配置时能追溯规则来源，派单前能解释哪些规则会生效，运行中能看清当前在等谁、操作会影响哪一版成果。

以下依据三款产品的官方文档，未实测客户端。最后一列是对 Orbita 的设计建议。

| 产品 | 用户如何操作 | 适用边界 | Orbita 可借鉴的做法 |
| --- | --- | --- | --- |
| Claude Code | 在终端用 [`/hooks`](https://code.claude.com/docs/en/hooks#the-/hooks-menu) 选中规则，查看执行内容全文和配置文件或插件来源。文档用[事件、匹配条件、处理器](https://code.claude.com/docs/en/hooks#how-a-hook-resolves)解释一次触发。 | 该菜单只读。[后台 Hook](https://code.claude.com/docs/en/hooks#run-hooks-in-the-background) 返回的决策无法阻止已经发生的动作。 | 在规则行写明“何时、对谁、做什么”，展开可看声明位置。选择异步时就说明“任务继续，结果不能批准或退回候选”。 |
| VS Code 的 Copilot 会话 | 先选会话运行环境，再从聊天输入 `/hooks` 或打开 [Hooks 编辑器](https://code.visualstudio.com/docs/agent-customization/hooks#_find-and-manage-hooks)，在 Workspace 或 User 旁新建规则。无法执行的规则显示 [Won’t run 和原因](https://code.visualstudio.com/docs/agent-customization/hooks#_control-which-hooks-run)。 | 仓库规则要求工作目录受信任。[创建示例](https://code.visualstudio.com/docs/agent-customization/hooks#_create-your-first-copilot-hook)只生成配置，配套脚本需另建，并在目标环境验证。 | 从工作流或角色旁新建时预选声明位置。预览保留未命中项并解释原因，区分“条件不匹配”“无权执行”和“尚未执行”。 |
| GitHub Actions 环境审批 | 从运行页通知打开 [Review deployments](https://docs.github.com/en/actions/how-tos/deploy/configure-and-manage-deployments/review-deployments#approving-or-rejecting-a-job)，勾选环境，可填评论，再选 **Approve and deploy** 或 **Reject**。 | [必需审核人](https://docs.github.com/en/actions/reference/workflows-and-actions/deployments-and-environments#required-reviewers)中一人批准即可，可禁止发起人自批。批准后仍须通过其余保护规则，拒绝会使工作流失败。 | 待办写明任务、候选版本和复核结果，按钮直述后果。分别展示用户批准与实际发布的回执，明确区分退修和终止。 |

## Orbita 的实际断点

以“经理每次委派给专家前，都检查任务里有没有验收条件”为例。下面是从源码和交互测试得到的设计判断，尚未通过用户访谈验证。

1. **配置入口离操作太远。** [角色面板](../../app/src/desktop/inspector/role.rs#L300)把用户指向全局规则。[工具选择器](../../app/src/desktop/rules.rs#L125)平铺[全部本地工具名](../../app/src/model/studio/rules/declaration.rs#L16)，选中 `delegate_task` 才出现委派目标。用户需要先知道工具的内部名称。目录里的“全局”还容易被理解成所有角色都会继承。
2. **效果需要用户自行推断。** [规则编辑器](../../app/src/desktop/rules/editor.rs#L214)提供动作、同步或异步、可用数据与限制。[运行时](../../src/workflow/lifecycle.rs#L314)按动作决定实际后果。同步 `sample` 可退回，异步 `sample` 只提建议，`github_sync` 即使同步也只等登记。一个“同步”标签无法说明这些差别。
3. **排查要跨界面。** [试验触发](../../app/src/desktop/rules/trial.rs)已经解释命中和跳过，[运行详情](../../app/src/desktop/live/evidence.rs)也有 Hook 回执和重试记录。[待答问题](../../app/src/desktop/work/decision.rs)有自己的任务归属和过期检查。应在同一条规则旁分别给出模拟条件、实际回执和可用的下一步。

## 建议的操作路径

**先从发起角色进入。** 在经理的委派操作旁提供“委派前检查”。预填 `@manager`、`before_tool`、`delegate_task`。只有从明确的目标进入时才填 `target`。可选“任意目标”，同时解释省略角色的通用助手是否匹配。保留全局目录管理跨角色规则，工具选择器支持中文意图和工具名搜索。当前会话未知时标注“运行时确认”。

**在一句话里编辑条件，旁边验证后果。** 让用户直接读到“经理把任务交给专家之前，由当前模型检查是否写明验收条件。未通过时退回经理”。这条规则的两个选项是“必须通过”和“仅提建议”。其他动作使用自己的文案，例如 GitHub 同步写明等到哪一步、是否可能外发。沿用[按名称分组](../../app/src/model/studio/rules/catalog.rs)机制，应用前列出受影响的来源和各自位置。仍分为应用到草稿、保存工作流两步，运行中的任务保持冻结版本。

**让需要处理的人看见下一步。** 用同一事件的实际声明顺序画出执行列表。把后续步骤标为“满足前置条件后执行”，避免把预览命中数当成执行次数。实际运行从触发记录追到对应版本与反馈。只在存在可核实的关联时跳转到原规则或待答请求。

| 看见的状态 | 准确的下一步 |
| --- | --- |
| 目标不同，规则跳过 | 显示规则要求和本次目标。允许用相同条件重新试验。 |
| 同步检查退回 | 展示反馈和接收角色。对于委派前检查，要求经理补充条件后重新发起。工具执行后的检查不能撤销已发生的动作。 |
| 检查超时或输出无效 | 展示执行故障，跳到本次尝试。重试入口取决于运行时状态。 |
| 正在等用户回答 | 仅当关联的 `request_decision` 仍有效时打开原待答页。回答后由运行时恢复对应任务，保留原退回记录。 |
| GitHub 同步已登记 | 若已有送达回执则链接回执，否则显示尚未确认送达。 |

[决策逻辑](../../src/workflow/decision.rs)区分回答问题与正式批准。需要业务资料时，由负责角色发起问题。普通退回默认交还原角色处理。若未来要求每次委派前必须人工许可，应另行设计绑定具体操作、版本和权限的审批回执，先验证暂停、重启、重复点击和过期拒绝。

## 实施顺序与完成标准

1. **第一批只改 Studio。** 增加角色入口、预填和按后果选择，沿用现有声明结构和 [preview_with_target](../../app/src/model/studio/rules/declaration.rs#L437)。在编辑器内切换专家、其他角色、未指定三种样本。限定专家时只命中第一项，试验不派单、不外发。取消不改变草稿，保存后重开核对 JSON 与界面。同名多来源修改前展示影响范围。
2. **第二批接通运行详情。** 按冻结定义、来源事件、声明位置、工具调用和版本定位[回执](../../src/workflow/lifecycle/journal.rs)。先核实已有记录能否唯一关联，缺失时保留只读详情。验收覆盖退回后后续规则未执行、超时没有业务结论、异步建议过期和重放不重复登记。
3. **第三批连接必要的用户决策。** 在待答页补充来源和答复后果。只接受运行时核验过的请求关联。重启能继续回答同一请求，旧版答复不可作用到新任务，没有有效请求时不显示可操作按钮。新增桌面流程按[后台窗口验收规程](../../app/qa/business.md#manual-window-checks)核对可见结果、持久化记录和重启后的请求状态。

建议用三个无提示任务验收可用性。请首次使用者设置只针对专家的规则，预测改派给作者是否会触发，再从一条退回记录判断下一步由谁处理。记录是否首次完成、是否误以为已派单、是否把回答当作批准。此处未收集真实用户结果。

## 本轮核验

调研时在工作区运行了以下测试。`orbita-app` 的 `writer_model_and_hook_survive_reopen` 通过 1 项，`studio::rules::tests` 通过 21 项。`orbita` 的 `workflow::hooks::tests`、`workflow::lifecycle::tests`、`workflow::decision::` 各通过 11 项。合计 55 项，覆盖现有行为。桌面使用 GPUI 内存平台，未验证原生窗口。独立交互原型使用模拟数据，不调用实际工具，不修改项目状态。
