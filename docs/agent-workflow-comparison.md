# orbita 声明式工作流与九个开源项目的设计对照

**优先看 TAKT、Pi Graph 和 Archon。** TAKT 最接近从对话派单到多角色退修的完整体验。Pi Graph 同样让 Agent 起草定义，用 Pi 执行并留下逐步证据。Archon 最值得看的是如何冻结运行所需的文件、测试工作流和接收审批。

**在 orbita 里，Agent 决定怎么分工，运行时检查成果能否交付。** 新安装从普通会话和空模板库开始。用户可以自己设计角色、模型、工具和检查，保存草稿不会派单。正式交付仍走文档或代码两条内置路径。删除预设模板后，这条约束依然存在。

比较基线为 `t3/declarative-workflow-refactor` 工作树，含基于 `72694b290f56` 的未提交改动。下文的本地路径和行号均指向该快照。上游链接固定到核对时的提交。选取五个可直接参照的项目和四个解决局部问题的项目，按公开实现及官方示例比较，不评测模型质量、性能或社区规模。

## 五个直接参考

假设用户要求「把改动交给合适的人，项目检查通过后独立复核。首稿有问题就返工。交付后我再决定要不要写文档。」

| 项目 | 如何描述与分工 | 发现问题时谁决定下一步 | 修改模板或中断以后 |
| --- | --- | --- | --- |
| **orbita** | 普通对话起草 JSON/YAML，显式入队。入口角色从角色池按需委派，六个 Hook 事件约束工作流、角色和工具 | 同步检查可退回作者。引擎接管项目检查和最终复核。`offer_handoff` 只提供交接选项，由用户另选目标 | 沿用已展开的定义快照。复核还要核对候选、基线、策略和检查证据 |
| **[TAKT](https://github.com/nrslib/takt/blob/75fc2c6e58da1b7c7458a2259e9b246b5e0139e0/docs/workflows.md#L1281-L1316)** | YAML 定义步骤和跳转，步骤内部仍可动态分工 | 审核示例把 `Needs fix` 路由回实施，改完再审。作者也可指定别的去向 | 可从失败位置继续或另选起点。动态评审池在进程恢复时重新选择 |
| **[Pi Graph](https://github.com/ali-abassi/pi-graph/blob/4db15464e2268755aafcb52e32341bd536dc56dd/README.md#L11-L25)** | Agent 编写 `steps.yaml`，运行器按依赖执行 Pi 或命令节点 | 随附的 `repo-change` 把修复和终验写成后续节点。修复后做 Git 核验，没有自动回到独立审核 | 保存原始定义。工作流源变化时默认拒绝恢复，可显式选择新版并留痕 |
| **[Archon](https://github.com/coleam00/Archon/blob/4b8f349783258a56dc7fa73d3461387baac7b9fa/README.md#L40-L75)** | YAML 节点图组合模型、脚本、循环、等待和子工作流 | 测试失败可继续实施。审批返回选择，示例用条件决定取消或开 PR | 冻结工作流源文件和关联命令、脚本。续跑默认复用已完成节点的输出 |
| **[pi-loopflows](https://github.com/nik1t7n/pi-loopflows/blob/ede7cb4b23c866406dd49548a915b0f60efd1628/loopflows/build-review.loopflow.json#L16-L43)** | Pi 扩展用 JSON 声明循环体、审核步骤、状态集合和轮数 | `build-review` 遇到 `changes_requested` 再跑编写与审核，`blocked` 停止。默认最多三轮 | 产物写入运行目录。暂停命令的续接依赖进程里的 `pausedRun` |
| **[pi-subagentura](https://github.com/lmn451/pi-subagentura/blob/971c316660ee7b2f88ecc50be0152a7a792dfa2b/docs/workflows.md#L53-L105)** | Pi 扩展可生成脚本，另有实验性声明式计划，按阶段串行或并行 | 计划失败停止启动后续任务。中断后可审批修改尚未开始的任务 | 检查点关联执行代次和计划修订。重试保留已完成任务，获准编辑会使旧版本请求失效 |

这里需要区分审核员要求修改、用户拒绝批准和程序出错。表中采用具体的示例或运行路径，换一个模板可能得到不同结果。

### TAKT 如何兼顾固定审核和临时分工 · [MIT](https://github.com/nrslib/takt/blob/75fc2c6e58da1b7c7458a2259e9b246b5e0139e0/LICENSE#L1-L9)

TAKT 允许用户[在对话中确认任务并入队](https://github.com/nrslib/takt/blob/75fc2c6e58da1b7c7458a2259e9b246b5e0139e0/docs/task-management.md#L56-L66)，模板可以同时包含[固定参加者与按需选择的评审池](https://github.com/nrslib/takt/blob/75fc2c6e58da1b7c7458a2259e9b246b5e0139e0/docs/workflows.md#L425-L463)、[由组长临场拆分的工作](https://github.com/nrslib/takt/blob/75fc2c6e58da1b7c7458a2259e9b246b5e0139e0/docs/workflows.md#L799-L825)。这是它和 orbita 最有价值的交集。差别在于 TAKT 还把步骤之间的控制权给了模板作者。

- [规则求值器](https://github.com/nrslib/takt/blob/75fc2c6e58da1b7c7458a2259e9b246b5e0139e0/src/core/workflow/evaluation/RuleEvaluator.ts#L18-L48)按声明顺序取第一个匹配项，可混用语义标签、状态条件和并行汇总。声明了规则却没有任何匹配时会[中止](https://github.com/nrslib/takt/blob/75fc2c6e58da1b7c7458a2259e9b246b5e0139e0/docs/workflows.md#L332-L364)。[机器检查](https://github.com/nrslib/takt/blob/75fc2c6e58da1b7c7458a2259e9b246b5e0139e0/docs/workflows.md#L211-L225)可区分建议和强制，[强制检查失败](https://github.com/nrslib/takt/blob/75fc2c6e58da1b7c7458a2259e9b246b5e0139e0/docs/workflows.md#L282-L288)还区分退修、耗尽和执行错误。
- [从指定步骤恢复](https://github.com/nrslib/takt/blob/75fc2c6e58da1b7c7458a2259e9b246b5e0139e0/docs/task-management.md#L316-L322)能继承该位置之前的结果。即使定义内容发生变动，部分报告也能按调用位置继承，便于恢复长任务。orbita 仍需核对当前版本的批准证据。

### Pi Graph 如何验证模型做了什么 · [MIT](https://github.com/ali-abassi/pi-graph/blob/4db15464e2268755aafcb52e32341bd536dc56dd/LICENSE#L1-L9)

[运行器](https://github.com/ali-abassi/pi-graph/blob/4db15464e2268755aafcb52e32341bd536dc56dd/scripts/run_steps.py#L376-L385)执行 `gate` 并检查退出码。[严格校验](https://github.com/ali-abassi/pi-graph/blob/4db15464e2268755aafcb52e32341bd536dc56dd/scripts/piw.py#L559-L591)会提示或拒绝恒真条件、只验输出非空等写法。它能发现明确的弱检查，业务覆盖范围仍取决于断言内容。

具体看 [repo-change 的测试与审核](https://github.com/ali-abassi/pi-graph/blob/4db15464e2268755aafcb52e32341bd536dc56dd/actions/repo-change.yaml#L57-L105)。测试节点要求 Agent 跑命令，门槛检查 Git 差异格式、JSON 和 `PASS:` 文本。[修复后的最后一步](https://github.com/ali-abassi/pi-graph/blob/4db15464e2268755aafcb52e32341bd536dc56dd/actions/repo-change.yaml#L108-L135)直接检查 Git 状态和差异格式。这里能确认有改动且差异格式合格。若要求「修复后的版本也必须独立复核」，应再安排复核节点。orbita 则在代码交付引擎里直接核验项目检查与版本绑定的复核回执。

[恢复逻辑](https://github.com/ali-abassi/pi-graph/blob/4db15464e2268755aafcb52e32341bd536dc56dd/scripts/run_bundle.py#L389-L412)区分工作流源与输入。前者可用 `--force-drift` 显式改用当前源并留痕，后者变动时拒绝强制续跑。[Studio](https://github.com/ali-abassi/pi-graph/blob/4db15464e2268755aafcb52e32341bd536dc56dd/README.md#L177-L205)按每次运行保存的图展示节点证据。

### Archon 如何区分收到回答与允许继续 · [MIT](https://github.com/coleam00/Archon/blob/4b8f349783258a56dc7fa73d3461387baac7b9fa/LICENSE#L1-L9)

[依赖关系](https://github.com/coleam00/Archon/blob/4b8f349783258a56dc7fa73d3461387baac7b9fa/packages/docs-web/src/content/docs/reference/workflow-language.md#L88-L90)决定节点何时可运行。[等待审批](https://github.com/coleam00/Archon/blob/4b8f349783258a56dc7fa73d3461387baac7b9fa/packages/docs-web/src/content/docs/guides/approval-nodes.md#L12-L53)允许人、Agent 或另一个工作流通过同一渠道答复。[拒绝也是一个答案](https://github.com/coleam00/Archon/blob/4b8f349783258a56dc7fa73d3461387baac7b9fa/packages/docs-web/src/content/docs/reference/workflow-language.md#L938-L944)，模板要声明拒绝后的动作。对需要本人批准的场景，还应独立验证答复身份和目标版本。

它在[启动时冻结工作流源](https://github.com/coleam00/Archon/blob/4b8f349783258a56dc7fa73d3461387baac7b9fa/packages/docs-web/src/content/docs/reference/cli.md#L1080-L1086)，[恢复时读取完成事件](https://github.com/coleam00/Archon/blob/4b8f349783258a56dc7fa73d3461387baac7b9fa/packages/docs-web/src/content/docs/reference/workflow-language.md#L1167-L1174)。如果某个节点曾返回成功，但外部产物已经失效，作者可以[要求恢复时重跑该节点](https://github.com/coleam00/Archon/blob/4b8f349783258a56dc7fa73d3461387baac7b9fa/packages/docs-web/src/content/docs/reference/workflow-language.md#L1218-L1234)。它的 [workflow test](https://github.com/coleam00/Archon/blob/4b8f349783258a56dc7fa73d3461387baac7b9fa/packages/docs-web/src/content/docs/reference/cli.md#L702-L723) 可以用样例输入验证是否暂停、取消或到达指定节点，无需调用模型。

### 两个 Pi 扩展分别怎样处理返工和计划变动

- **pi-loopflows**（[MIT](https://github.com/nik1t7n/pi-loopflows/blob/ede7cb4b23c866406dd49548a915b0f60efd1628/LICENSE#L1-L9)）用[一段循环](https://github.com/nik1t7n/pi-loopflows/blob/ede7cb4b23c866406dd49548a915b0f60efd1628/extensions/index.ts#L1461-L1534)解释审核状态，达到轮数上限后留下耗尽记录。[写入工作流文件](https://github.com/nik1t7n/pi-loopflows/blob/ede7cb4b23c866406dd49548a915b0f60efd1628/extensions/index.ts#L1641-L1653)与[恢复暂停中的执行](https://github.com/nik1t7n/pi-loopflows/blob/ede7cb4b23c866406dd49548a915b0f60efd1628/extensions/index.ts#L1853-L1874)是两条路径。磁盘上的报告适合复盘，不能仅凭报告推断进程退出后可以接着跑。
- **pi-subagentura**（[MIT](https://github.com/lmn451/pi-subagentura/blob/971c316660ee7b2f88ecc50be0152a7a792dfa2b/LICENSE#L1-L9)）的传统 [/workflow 命令](https://github.com/lmn451/pi-subagentura/blob/971c316660ee7b2f88ecc50be0152a7a792dfa2b/src/workflow-tool.ts#L3148-L3159)要求 Agent 创建、保存并立即运行 JavaScript。另一条[声明式计划路径](https://github.com/lmn451/pi-subagentura/blob/971c316660ee7b2f88ecc50be0152a7a792dfa2b/docs/workflows.md#L112-L135)允许用户编辑中断计划中未开始的任务，[审批通过会增加修订号](https://github.com/lmn451/pi-subagentura/blob/971c316660ee7b2f88ecc50be0152a7a792dfa2b/docs/workflows.md#L138-L174)，继续执行仍需单独操作。orbita 现有的「起草、保存、启动」分离更适合用户先看清执行范围再派单。

## 用八份模板检查 orbita 的行为

在配置了本地检查的临时 Git 项目中，固定工作流名 `code-review`、入口角色、审核员和专家。每份草稿的入口提示词都要求运行项目检查、邀请专家。这里只改变入口角色的 `hooks.after_agent`，按顺序调用 `template::parse`、`hooks::preview` 和 `Runtime::preflight_workflow`。下表用「专家」和「终审」代表 `agent:specialist` 和 `agent:audit`，未标异步的都是同步声明。

| 入口角色提交候选时的声明顺序 | 草稿解析 | 项目预检 |
| --- | --- | --- |
| 空列表，仅在角色池和提示词提到审核 | 通过 | 拒绝，缺少独立终审 |
| 终审 | 通过 | 文档交付，提示词里的测试要求没有启用代码检查 |
| `run_checks` → 终审 | 通过 | 代码交付 |
| 专家 → `run_checks` → 终审 | 通过 | 代码交付，等待专家结论 |
| `run_checks` → 专家 → 终审 | 通过 | 拒绝，项目检查必须紧邻终审 |
| `run_checks` → 异步终审 | 通过 | 拒绝，末项必须是同步独立审核 |
| 异步 `run_checks` → 终审 | 拒绝 | 未进入预检 |
| 异步专家 → `run_checks` → 终审 | 通过 | 代码交付，不等待专家结论 |

**项目检查的顺序会影响专家能看到的证据。** 入口可以先请专家把关，再执行 `run_checks`。核对这次检查结果的职责由终审承担。

八份草稿均未创建任务或执行项目检查。实际运行检查和退修重交另有离线测试覆盖。

## 对 orbita 的建议

**沿用现有流程，把预检通过的含义说清楚。** 桌面端可以直接用 `preflight_workflow` 返回的定义、`delivery_mode` 和 `hooks::preview` 显示交付类型、必经检查与终审角色。发布要求和目标取自本次选择和项目设置。启动时继续按现有规则校验，入队后使用冻结的定义。

| 实测场景 | 现有行为 |
| --- | --- |
| 切换强制发布或更换讨论分类 | 定义摘要都不变。项目策略摘要也未必变化，不能据此推断发布授权 |
| 仅可选角色声明 `github_sync` | 在编辑器配置有效时能满足强制发布的声明条件。可选自动同步要等实际命中才激活 |
| 预检后修改模板或引用的提示词 | 库按路径启动时重新读取。桌面端用已选副本，替换库文件不改变本次选择 |
| 入口先调用自身再终审 | 预检通过，分派在首个回调前拒绝递归，未生成回执 |
| 入口连续两次调用同一专家再终审 | 两次同级检查分别执行，随后终审进入等待 |

最后两项使用真实的 `hooks::dispatch` 与内存回调验证。若在预检中提前提示直接自调用，应保留合法的同级重复检查。

## 四个局部参考

| 设计问题 | 首选参考 | 对 orbita 的启发 |
| --- | --- | --- |
| 外部系统如何派单 | Symphony | 按工单状态核对任务资格，把调度策略和已入队任务的定义分开 |
| 怎样复用对话中的能力 | Goose | 把可委派的配方、固化的参数和允许的工具放在一起，单独说明哪些步骤必须执行 |
| 谁能写到远端 | GitHub Agentic Workflows | 将 Agent 提议的写操作与持有写权限的执行方分开，明确告诉用户哪些动作会影响外部系统 |
| 中断后怎样尝试另一条路径 | LangGraph | 区分只读回看、恢复同一任务和从某版另开分支，后两者可能重新执行有副作用的节点 |

### OpenAI Symphony · [Apache-2.0](https://github.com/openai/symphony/blob/be10a1b79df723d6d7612b5651c8522704dafb2e/LICENSE#L1-L6)

适合研究外部工单如何驱动队列。[规范](https://github.com/openai/symphony/blob/be10a1b79df723d6d7612b5651c8522704dafb2e/SPEC.md#L16-L65)让调度器轮询工单，为每个工单准备工作区，按仓库里的 `WORKFLOW.md` 启动 Agent。一次成功执行可结束于等待人工审核。[动态重载](https://github.com/openai/symphony/blob/be10a1b79df723d6d7612b5651c8522704dafb2e/SPEC.md#L560-L578)影响后续派发、重试安排与新会话。[进程重启](https://github.com/openai/symphony/blob/be10a1b79df723d6d7612b5651c8522704dafb2e/SPEC.md#L1690-L1704)靠工单和保留的工作区重建调度。这种做法适合外部系统持有任务状态的情形，orbita 可借它做渠道状态核对，仍由本地快照解释已经入队的任务。

### Goose Recipes 与 Subrecipes · [Apache-2.0](https://github.com/aaif-goose/goose/blob/250d77def390b48065d22aa8841e1404361b69d8/LICENSE#L1-L6)

- **任务描述**　[官方审查示例](https://github.com/aaif-goose/goose/blob/250d77def390b48065d22aa8841e1404361b69d8/documentation/docs/guides/recipes/subrecipes.md#L59-L94)用 YAML 的 `sub_recipes` 登记子配方名称、路径和预设值，把“先安全扫描，再质量检查”写进 `instructions` 和 `prompt`。主智能体通过 [`delegate(source=…)`](https://github.com/aaif-goose/goose/blob/250d77def390b48065d22aa8841e1404361b69d8/crates/goose/src/agents/platform_extensions/summon.rs#L529-L536) 选择要运行的子任务。
- **执行约束**　示例靠文字表达顺序。运行时对参数和工具另有约束，调用方[不能覆盖预设值](https://github.com/aaif-goose/goose/blob/250d77def390b48065d22aa8841e1404361b69d8/crates/goose/src/agents/platform_extensions/summon.rs#L70-L84)，传入的扩展名列表只能[缩小已解析的可用集合](https://github.com/aaif-goose/goose/blob/250d77def390b48065d22aa8841e1404361b69d8/crates/goose/src/agents/platform_extensions/summon.rs#L1244-L1271)。[子会话再次委派会被拒绝](https://github.com/aaif-goose/goose/blob/250d77def390b48065d22aa8841e1404361b69d8/crates/goose/src/agents/platform_extensions/summon.rs#L874-L884)。
- **中断与改稿**　新委派会[按路径读子配方并渲染](https://github.com/aaif-goose/goose/blob/250d77def390b48065d22aa8841e1404361b69d8/crates/goose/src/agents/platform_extensions/summon.rs#L1145-L1165)，把[配方、模型、扩展和首条消息存入子会话](https://github.com/aaif-goose/goose/blob/250d77def390b48065d22aa8841e1404361b69d8/crates/goose/src/agents/platform_extensions/summon.rs#L978-L1007)。失败或取消后，原父会话能[按 ID 续接并追加指令](https://github.com/aaif-goose/goose/blob/250d77def390b48065d22aa8841e1404361b69d8/crates/goose/src/agents/platform_extensions/summon.rs#L886-L924)，执行时使用[已保存的配置](https://github.com/aaif-goose/goose/blob/250d77def390b48065d22aa8841e1404361b69d8/crates/goose/src/agents/subagent_handler.rs#L30-L62)。因此，改了子配方文件后，要应用新版应发起新委派。
- **失败场景**　想在续接时调高 `max_turns` 会收到参数冲突错误。`resume` 只允许搭配 `instructions`，也不能同时换 `source` 或 `parameters`。[参数校验](https://github.com/aaif-goose/goose/blob/250d77def390b48065d22aa8841e1404361b69d8/crates/goose/src/agents/platform_extensions/summon.rs#L1015-L1037)与[拒绝用例](https://github.com/aaif-goose/goose/blob/250d77def390b48065d22aa8841e1404361b69d8/crates/goose/src/agents/platform_extensions/summon.rs#L1929-L1942)均覆盖这一边界。

### GitHub Agentic Workflows（gh-aw）· [MIT](https://github.com/github/gh-aw/blob/820fa68ddd92670e325468985db7671d1d7f7efe/LICENSE#L1-L21)

- **任务描述**　作者在 `.github/workflows/*.md` 的 YAML 文件头声明触发器和工具，用 Markdown 正文写任务。`gh aw compile` 生成 [GitHub Actions 执行的 `*.lock.yml`](https://github.com/github/gh-aw/blob/820fa68ddd92670e325468985db7671d1d7f7efe/docs/src/content/docs/reference/workflow-structure.md#L8-L43)。
- **执行约束**　默认给智能体[只读权限](https://github.com/github/gh-aw/blob/820fa68ddd92670e325468985db7671d1d7f7efe/docs/src/content/docs/reference/permissions.md#L8-L21)。例如创建 issue 时，智能体提交结构化请求，由[持有 `issues: write` 的独立作业](https://github.com/github/gh-aw/blob/820fa68ddd92670e325468985db7671d1d7f7efe/docs/src/content/docs/reference/safe-outputs.md#L8-L32)执行。编译器用 [`needs` 和 `if`](https://github.com/github/gh-aw/blob/820fa68ddd92670e325468985db7671d1d7f7efe/pkg/workflow/compiler_safe_outputs_job_conditions.go#L94-L131) 编排依赖，取消运行或跳过智能体作业时，写入作业的条件不成立。
- **中断与改稿**　[正文通常在下次运行时读取，权限等配置变更须重新编译](https://github.com/github/gh-aw/blob/820fa68ddd92670e325468985db7671d1d7f7efe/docs/src/content/docs/setup/working-with-workflows.mdx#L95-L109)。跨次运行可通过 [`cache-memory` 恢复已保存的文件](https://github.com/github/gh-aw/blob/820fa68ddd92670e325468985db7671d1d7f7efe/docs/src/content/docs/reference/cache-memory.md#L8-L13)。启用威胁检测时，[保存还要求事件允许写入、相关作业成功且检测通过](https://github.com/github/gh-aw/blob/820fa68ddd92670e325468985db7671d1d7f7efe/docs/src/content/docs/reference/cache-memory.md#L169-L177)，因此中断时的工作目录不能视为已保存。
- **失败场景**　启用 [`on.stale-check: full`](https://github.com/github/gh-aw/blob/820fa68ddd92670e325468985db7671d1d7f7efe/pkg/workflow/stale_check_test.go#L70-L107) 且[锁文件含正文哈希](https://github.com/github/gh-aw/blob/820fa68ddd92670e325468985db7671d1d7f7efe/actions/setup/js/check_workflow_timestamp_api.cjs#L205-L218)时，即使配置头匹配，[运行时还会比对正文](https://github.com/github/gh-aw/blob/820fa68ddd92670e325468985db7671d1d7f7efe/actions/setup/js/check_workflow_timestamp_api.cjs#L345-L358)。正文变更造成哈希不匹配就会[设置 `stale_lock_file_failed` 并终止该步骤](https://github.com/github/gh-aw/blob/820fa68ddd92670e325468985db7671d1d7f7efe/actions/setup/js/check_workflow_timestamp_api.cjs#L459-L484)，需要重新编译。

### LangGraph Python · [MIT](https://github.com/langchain-ai/langgraph/blob/b792412387b682fae4e5468f39e197d6bafccd52/libs/langgraph/LICENSE#L1-L21)

- **任务描述**　开发者用 [`StateGraph`](https://github.com/langchain-ai/langgraph/blob/b792412387b682fae4e5468f39e197d6bafccd52/libs/langgraph/langgraph/graph/state.py#L135-L152) 定义共享状态，节点返回局部更新，按字段指定合并函数，再用 `compile()` 得到可运行的图。
- **执行约束**　[条件边的函数](https://github.com/langchain-ai/langgraph/blob/b792412387b682fae4e5468f39e197d6bafccd52/libs/langgraph/langgraph/graph/state.py#L986-L1006)决定后继节点或结束。审批节点可用 [`interrupt()` 暂停，调用方用 `Command(resume=…)` 回传答案](https://github.com/langchain-ai/langgraph/blob/b792412387b682fae4e5468f39e197d6bafccd52/libs/langgraph/langgraph/types.py#L979-L998)。[官方测试中的审批节点](https://github.com/langchain-ai/langgraph/blob/b792412387b682fae4e5468f39e197d6bafccd52/libs/langgraph/tests/test_pregel.py#L7839-L7856)由代码读取回复并指定去向。若要限制谁能批准，应用应在接受回复前校验身份。
- **中断与改稿**　[配置检查点保存器，以 `thread_id` 关联运行](https://github.com/langchain-ai/langgraph/blob/b792412387b682fae4e5468f39e197d6bafccd52/libs/langgraph/langgraph/graph/state.py#L1198-L1214)，可用 [SQLite 文件](https://github.com/langchain-ai/langgraph/blob/b792412387b682fae4e5468f39e197d6bafccd52/libs/checkpoint-sqlite/langgraph/checkpoint/sqlite/__init__.py#L65-L83)跨进程保存。[状态快照](https://github.com/langchain-ai/langgraph/blob/b792412387b682fae4e5468f39e197d6bafccd52/libs/langgraph/langgraph/types.py#L784-L808)可查看当前值、待执行节点、任务和中断。官方测试从 B 之前的检查点用 [`update_state` 修改状态并分支](https://github.com/langchain-ai/langgraph/blob/b792412387b682fae4e5468f39e197d6bafccd52/libs/langgraph/tests/test_time_travel.py#L143-L179)，保留 A 的结果后重跑 B。从[等待输入的检查点分支](https://github.com/langchain-ai/langgraph/blob/b792412387b682fae4e5468f39e197d6bafccd52/libs/langgraph/tests/test_time_travel.py#L529-L547)会再次提问，可以给出不同答案。
- **失败场景**　恢复时[从被中断节点的开头重新执行](https://github.com/langchain-ai/langgraph/blob/b792412387b682fae4e5468f39e197d6bafccd52/libs/langgraph/langgraph/types.py#L985-L998)。若先发通知再等批准，恢复时可能重复发送。建议把通知移到批准后的独立节点，并给外部写入加幂等键。

## 本地实现与验证范围

| 要核对的问题 | 重构工作树里的位置 |
| --- | --- |
| 普通对话、模板和队列的关系 | `CONTEXT.md`、`docs/agent-workflow/README.md:7–34,82–92`、`tests/template_authoring.rs` |
| 什么属于定义，什么在预检时才判断 | `src/workflow/template.rs:50–70`、`src/workflow/config.rs:43–80,99–165,180–226`、`src/workflow/mod.rs:54–166`、`src/workflow/roles.rs:100–121` |
| 编辑器如何计算终审、试算和预检 | `app/src/engine/workflows.rs:86–125`、`app/src/engine/workflows/hooks.rs:106–129,192–200`、`app/src/model/launch.rs:119–161`、`app/src/model.rs:783`、`src/workflow/handoff.rs:16–76` |
| 预检、选择和发布的关系 | `src/github_editor/context.rs:212–230`、`src/workflow/handoff.rs:27–136`、`app/src/model/conversation/tests.rs:216–242`、`src/workflow/publication.rs:10–104`、`src/github_editor/scheduler.rs:78–102,642–687`。另参见文件操作确认失效测试 `src/workflow/actions/tests.rs:446–499` |
| 为什么预览与正式批准分离 | `src/workflow/hooks.rs:236–272`、`src/workflow/improve.rs:20–75,127–152`、`src/workflow/lifecycle.rs:463–528`。交给引擎时记录等待，预览只解释规则 |
| 为什么会命中却不能调用 | `src/workflow/hooks.rs:81–123,236–272,372–396`、`src/workflow/hooks/tests.rs:478–501` 和 `src/workflow/roles.rs:100–121`。预览判断作用域和事件，分派才检查调用链 |
| 哪些变化会让原检查和复核失效 | `src/engine/workflow_boundary.rs:48–100`、`src/engine/review/round.rs:50–96,297–342`、`tests/workflow_development.rs:231–316`。复核关联工作流摘要、任务修订、基线、候选、策略及检查轮次 |
| 一位终审角色需要几次复核 | `src/engine/review/round.rs:160–216` 和 `src/engine/review/round/tests.rs:346–401,468–479`。引擎按风险决定复核方向，单一终审角色可能需要多次独立判断 |
| 交付后如何启动另一个工作流 | `src/workflow/continuation.rs:79–148,293–358`、`src/workflow/lifecycle/offer_tests.rs:52–124`、`tests/workflow_followup.rs:229–394`。本地根任务须有有效的 `offer_handoff` 回执和当前交付证据，用户再选目标模板和简报。新根任务单独冻结定义 |

两轮本地核验共覆盖 20 项集成测试、105 项相关单元测试和 41 项桌面端测试，合计 166 项，全部通过。集成测试使用临时目录、模拟 Pi 和本地 Git，未调用真实付费模型或远端发布。另做了上文八份草稿的探测。上游项目仅核对固定版本的官方资料、源码或测试，未运行其测试套件。LangGraph 只覆盖 Python 开源库，Symphony 按规范比较。

在上述重构工作树中可用以下命令重跑测试。桌面端测试使用 macOS 环境。

```sh
cargo test --offline --locked --test workflow_api --test workflow_development --test workflow_followup --test template_authoring
cargo test --offline --locked --lib -- engine::review::round::tests workflow::lifecycle::tests workflow::improve::tests engine::workflow_boundary::tests workflow::roles::tests
cargo test --offline --locked --lib -- 'workflow::publication::tests' 'workflow::lifecycle::offer_tests' 'github_editor::publication::tests::disconnected_after_create' 'github_editor::publication::tests::uncertain_discussion' 'github_editor::publication::tests::required' 'github_editor::publication::tests::workflow'
cargo test --offline --locked --lib -- 'github_editor::scheduler::tests' 'workflow::hook_agent::tests' 'workflow::actions::tests' 'workflow::hooks::tests'
cargo test --manifest-path app/Cargo.toml --locked --offline
```
