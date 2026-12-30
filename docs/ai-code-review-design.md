# Orbita AI Code Review 产品与技术设计

**决策稿 · 2026-12-30 · 面向桌面、Rust Runtime、模型工程与 GitHub 集成团队**

**目标是减少错误退修，同时找出更多重要缺陷。** Prompt 只负责告诉复核员如何查证。Rust 提供同一版本的变更和相关调用位置，核对阻断意见引用的证据，区分代码缺陷、验收缺证和无效审查。用同一批变更测量每一步带来的收益与代价。

例如，看到返回值由数字变成布尔值，先查这个入口的实际消费者。若只用来决定是否显示按钮，类型变化本身不足以退修。若消费者会拿它拼页码，给出哪一页会生成什么错误链接。两种结论的分界在调用方。

**实现从 [10.4 · 如何接入现有代码](#implementation) 开始，验收见 [16 · 对照与上线](#s16)。** 先在本地清单式复核验证，再单独覆盖分片和 PR。沿用原角色、工具、Hook、检查和发布渠道，不增加固定模型轮次、用户配置或桌面改造。第 06、08、15 节保留为后续交互设计，第 07、09、11–14 节供工程研究和完整评测参考。尚无实测提升数据。

| 阅读目标 | 入口 |
|---|---|
| 优先查证 | [10 判断与反证](#s10) · [16 对照与验收](#s16) |
| 查阅后续产品接入 | [06 角色与 Hook](#s6) · [15 GitHub 四类对象](#s15) |
| 看真实操作，理解竞品 | [01 公开 App 走查](#s1) · [02 产品闭环与模型机制](#s2) · [03 PR-Agent 源码](#s3) · [04 案例](#s4) |
| 核对接入边界 | [05 Orbita 现状](#s5) · [07 Git 语义](#s7) · [08 运行时接入](#s8) |
| 深入阅读引擎研究 | [09 检索与协作](#s9) · [10 验证与反馈](#s10) · [11 增量](#s11) · [12 发布与恢复](#s12) |
| 控制投资和上线风险 | [13 成本](#s13) · [14 评估](#s14) · [资料索引](#sources) |

**证据约定**　【观察】来自内置浏览器只读走查或公开记录。【源码】来自固定版本静态阅读。【官方】表示厂商公开说明，含厂商自评。【推断】是对这些材料的解释。第 06–16 节除明确引用外均为【设计】，其中时延、预算、阈值和排期都是待验证的初值。文中的流程图按职责整理，箭头不代表拿到了闭源调度代码。仅浏览公开页面、阅读源码和核对文档。没有实际发起竞品审查、执行项目代码、编写或运行测试，也没有向远端发评论、授权应用或改动项目分支。图用 GitHub 支持的 Mermaid，关键规则同时写在正文。

<a id="s1"></a>
## 01　跟着一条真实评论走完 CodeRabbit App

### 从 GitHub 到代码，再回到最新版本

【观察】在未登录的内置浏览器打开 [CodeRabbit App](https://app.coderabbit.ai/) 会到登录页，可选 GitHub、GitLab、Bitbucket、Azure DevOps 或 SSO。另一条入口值得保留。官网「See a sample review」链接到 [TanStack/tanstack.com #1075](https://github.com/TanStack/tanstack.com/pull/1075#issuecomment-5124000913)，从机器人 Walkthrough 可直接进入[公开 Change Stack](https://app.coderabbit.ai/change-stack/TanStack/tanstack.com/pull/1075)。该 PR 已合并。下表是当次实际操作，可按路径重走。官方帮助将这套体验称作 [CodeRabbit Explain](https://docs.coderabbit.ai/explain)。

| 我在页面上的操作 | 页面返回的可核对结果 | 对 Orbita 的启发【推断】 |
|---|---|---|
| 从 PR 进入 [Layers / 1](https://app.coderabbit.ai/change-stack/TanStack/tanstack.com/pull/1075/layers/1) | 标题 Design system and site experience refresh，57 个文件。左侧有 Overview、两项安全视图、6 行变更组。默认落在设计系统组，14 个文件，右侧展示旧新版代码、语义提纲、逐段作者和 Mark viewed | 首屏允许直接读代码，提供可替换的阅读顺序 |
| 打开 [Overview](https://app.coderabbit.ai/change-stack/TanStack/tanstack.com/pull/1075/overview) | Summary、Diagrams、Explore changed files。CodeRabbit findings 显示 3 to address，高优先级 1 项，中优先级把 2 个 minor 建议折叠在一起 | 待处理项、原始发现数、严重度是不同维度 |
| 打开 Review history，选中间一次运行 | 历史依次有 `bda5417` 初稿、`a20919b` 合入 main 并解冲突、`ff7e2a0` CI 自动修复。后两次页面时间相距约一分钟。切换后标注 Snapshot，提示评论留在该提交，在 GitHub 可能过期，并提供 Open latest snapshot | 人需要同时知道阅读版本和当前版本。机器提交也会改变待审内容 |
| 在该历史版点 View comment | 面板定位 `src/components/MaintainerCard.tsx`，`R401–R408`。显示 Functional Correctness、Major、Quick win。评论称头像锚点没有子节点，真实维护者也只剩灰色占位。可见 Proposed fix、Committable suggestion、Preview、Prompt for AI Agents、Copy link，底部提示连接 GitHub 才可以本人身份评论 | 用户先核对事实，再决定交给谁修。按钮可见不能当作写权限证明 |
| 点 See in layer context，再点 Open latest snapshot | [第 2 组](https://app.coderabbit.ai/change-stack/TanStack/tanstack.com/pull/1075/layers/2) 展开到第 2/10 个文件和原评论，并标出 Depends on 第 1 组。回到最新后标签恢复 `ff7e2a0` | 从结论到依赖再到原文只需一次跳转。切版保留定位，重验锚点 |
| 切 Files，打开 Search pull request，输入 `maintainer.avatar` | Files 首项落到新增 SVG，有 Source diff 和 Visual compare。搜索可分文件、摘要、差异、评论、内容、符号。面板从 3/6 层已索引、232 docs 变到 6/6、3973 docs，结果包含 MaintainerCard 相关摘要 | 搜索尚未就绪时要说清范围。前端 docs 数量不能反推出模型检索量 |
| 点 Triage | 到 `/triage` 后转登录页 | 公开阅读、个人队列、代表用户写入各有权限边界 |

两个容易做错的计数。左侧六行 touched 加总为 58，PR 文件为 57。历史菜单把最新项写作 5 layers、166 ranges，左侧另有 Additional changes。只能确认这些数同时出现，无法据此断言内部算法。**我们的文件数以去重后的路径身份统计，分组数、展示数和未解决数分列。** 切历史时地址栏仍是 `/overview`，分享历史结论须使用包含运行和提交的固定链接，不能假设复制当前路由即可复现。[官方快照说明](https://docs.coderabbit.ai/explain/snapshots)

```mermaid
flowchart LR
  P["GitHub PR · Walkthrough"] --> L["按变更组阅读"]
  L <--> F["按文件阅读和搜索"]
  L --> O["Overview · 待处理项"]
  O --> H["Review history · 选 a20919b"]
  H --> C["查看评论 R401–408"]
  C --> D["第 2 组 · 回看依赖与原文"]
  D --> N["切回 ff7e2a0"]
  C -. "需连接 GitHub" .-> W["以用户身份参与讨论"]
  L -. "实际跳转登录" .-> T["个人 Triage"]
```

### 哪些交互有助于发现错误判断

【观察】重新从[官网](https://www.coderabbit.ai/)分别走查演示和公开 PR。以下前三项是示例数据，后两项是已合并 PR 的公开记录。没有启动真实测试或提交评论。

| 实际操作 | 看到了什么 | 对 Orbita 的取舍【设计】 |
|---|---|---|
| [Explain](https://www.coderabbit.ai/explain) 展开次要项，点 View layer，再切 Architecture impact | 邀请失败后保留输入的建议跳到界面层，指出它依赖 API 层。架构示例同时标出未改动的邮件服务 | 在原意见里写出受影响入口和决定性调用位置。先不做分层浏览器或架构图 |
| [Verify](https://www.coderabbit.ai/verify) 切换优惠码场景，再点 Logs、Preview repair handoff | 结算页显示 80 美元，模拟扣款记录为 100 美元。另一个场景是刷新后折扣丢失。修复预览保留触发步骤、期望、观察值、受测版本、环境与证据。FAQ 明确检查未完成单列，也不算通过 | 即使都是 80 变 100，也要分清读的是哪一份状态、在哪一步出错。不要只凭相同数值合并根因。静态分析不能冒充执行结果 |
| [Review](https://www.coderabbit.ai/review) 查看作者纠正与复核演示 | 作者说明 HTTP 错误映射属于处理层，机器人展示带来源的 Learning。另一条缓存问题在修订后重新检查提交和回归用例 | 作者的说明用于定位契约，先核实适用范围。单次回复不自动写成全项目规则 |
| [TanStack #1075 公开评论](https://github.com/TanStack/tanstack.com/pull/1075#discussion_r3678503558) 展开 Proposed fix 与 Prompt for AI Agents | 具体补丁与交给 Agent 的说明分开。后者要求先对当前代码逐条核实，只修仍成立的问题，跳过时简述理由并验证 | 退修给出可复查条件和必须保留的行为。实现角色可提交反证，仍由独立复核判断能否核销 |
| [同一 PR 后续审查](https://github.com/TanStack/tanstack.com/pull/1075#pullrequestreview-4835218076) 展开 Review info | 列出 `bda5417` 到 `ff7e2a0`，11 个文件被选中处理，另列其中 8 个因与先前变更相似而跳过 | 展示范围时区分选中、实际检查和未检查。不能据此推断另外 3 个文件都已完整核验 |

### 登录之后，哪些操作会写到 GitHub

以下均为【官方】契约。未登录访问个人队列、修改设置、批准、提交修复和合并没有实操验证。

| 操作面 | 用户动作和真实后果 |
|---|---|
| [安装](https://docs.coderabbit.ai/platforms/github-com)与[设置](https://docs.coderabbit.ai/configuration/web-app) | 选择组织和仓库，安装授权，可选已有 PR 试审。仓库设置经 Apply changes → Review changes → Submit changes。表单会保存未改的默认值，YAML 编辑器只保存差异。仓库文件可覆盖 Web 保存值，需查看实际生效配置 |
| [Triage](https://docs.coderabbit.ai/triage/your-triage-view) | 卡片并列展示平台事实、优先级理由、风险、所需人工审查和建议下一步。点卡片到 Explain，缺少时回平台 |
| [阅读](https://docs.coderabbit.ai/explain/navigation)与[问答](https://docs.coderabbit.ai/explain/chat) | GitHub 上标记 viewed 会同步平台已读。聊天固定在发起时的运行和提交。切换最新版不会把旧回答变成当前结论 |
| [评论与审批](https://docs.coderabbit.ai/explain/reviewing) | GitHub 草稿是原生 pending review，旧快照仍可评论，位置可能过期。GitLab、Bitbucket 草稿由 CodeRabbit 暂存，切新快照后重建位置。用户身份、OAuth 范围和仓库权限均影响可写性。标记 Ready 直接改实时 PR |
| [重新生成](https://docs.coderabbit.ai/explain/findings)与[交付](https://docs.coderabbit.ai/explain/reviewing) | 摘要可单独更新，重新审查产生新快照。符合条件的当前发现可发起 Coding Agent 任务。GitHub 才有直接合并或加入合并队列的入口，过期快照拒绝合并 |

**登录后的一次完整审查【官方】。** 在行号栏点选起点，拖动或 Shift 点选终点，用 `+` 打开评论框，也可用文件头的 Add file comment。逐项意见累积到 pending review。GitHub 将它保存为平台草稿；GitLab、Bitbucket 由 CodeRabbit 暂存，未提交 24 小时过期。点 Submit review 后选 Approve、Comment 或 Request changes，分别表示批准、仅评论、要求修改。既有线程可回复、解决和重开，包括同事的线程。以上三种提交都没有执行合并。[官方操作说明](https://docs.coderabbit.ai/explain/reviewing)

**对我们的影响【设计】。** 在同一任务下区分草稿、已发布评论、讨论状态、复核结论、平台批准和合并。沿用现有发布者，后续为原讨论、回复和人工审批提供到 GitHub 对应位置的链接。

**产品判断**　最有价值的是用户能从“这件事值得我处理吗”跳到“是谁在什么版本上得出了它”。Orbita 优先做这条路径。暂不做社交式动态、全能 Git 客户端或新聊天主页。

<a id="s2"></a>
## 02　CodeRabbit 如何完成一轮审查

### 一次 push 会触发哪些动作

【官方】以 GitHub Cloud 为例。每一行单独配置，尤其要分清审查引擎 V2 和配置格式 V2/V3。

| 时刻 | 机制与例外 |
|---|---|
| 提交前 | [CLI](https://docs.coderabbit.ai/cli) 默认读已提交变更、已暂存及受跟踪的未暂存变更。`--uncommitted` 限制到本地已暂存与受跟踪编辑。全新未跟踪文件要显式 `--include-untracked`。因此本地结果未必与 PR 范围相同 |
| 打开 PR | [触发条件](https://docs.coderabbit.ai/pr-reviews/when-reviews-run)默认面向默认分支的非草稿 PR，过滤作者、标签、标题、描述、目标分支和路径。GitHub/GitLab 的正向标签可在关闭自动审查时触发。[配置分支 Auto](https://docs.coderabbit.ai/configuration/branch) 对可信同仓作者读 head，fork 或信任未知读 base commit。[文件过滤规则](https://docs.coderabbit.ai/pr-reviews/which-files)另行决定覆盖范围。按量审查默认在过滤后超过 500 个文件时跳过 |
| 首轮 | [摘要、Walkthrough、行内意见](https://docs.coderabbit.ai/guides/code-review-overview)分层发布，可带建议和严重性。[关联工单](https://docs.coderabbit.ai/issues/pr-validation)用于比较意图。[CI 分析](https://docs.coderabbit.ai/pr-reviews/cicd-pipeline-analysis)和[合并前检查](https://docs.coderabbit.ai/pr-reviews/pre-merge-checks)提供独立信号 |
| 讨论 | [命令](https://docs.coderabbit.ai/reference/review-commands)通常每条评论一个，顶层和线程作用域不同。`@coderabbitai resolve` 顶层能关闭全部机器人线程，在线程内只关当前。用户可在原地反驳，形成 [Learning](https://docs.coderabbit.ai/knowledge-base/learnings) 时可见 Learnings Added。普通回复并不保证保存 |
| 再次 push | 默认增量，按上次审查后新增提交看。`@coderabbitai review` 手动增量，`full review` 全量。即使关闭自动增量，仍可能核对旧问题。默认 `auto_pause_after_reviewed_commits=5` 实际数已审 push，含首次，一次推多提交算一次，同一 push 重审和纯 merge push 不累加。暂停中 review 只跑一次，resume 重置计数。[计数规则](https://docs.coderabbit.ai/pr-reviews/when-reviews-run) |
| 核销与交付 | [自定义检查](https://docs.coderabbit.ai/pr-reviews/custom-checks)区分 discussion 与 code。关闭讨论不证明已修复，重跑才更新检查。[自动审批](https://docs.coderabbit.ai/pr-reviews/automatic-approvals)默认关闭，若启用则受最新提交、线程、检查、风险与策略约束，全部过滤也有可能批准。合并和[合并后动作](https://docs.coderabbit.ai/pr-reviews/post-merge-actions)另有条件 |

**合并后的最后一次分叉【官方】。** 已配置的 [Post-Merge Actions](https://docs.coderabbit.ai/pr-reviews/post-merge-actions) 在 Walkthrough 以复选框预览，作者与审查者可事前跳过。合入默认分支才运行仍选中的动作，输入为实际合并差异和 PR 上下文。改代码另开后续 PR，其他结果可写报告或投递到集成，原 PR 聚合回报结果。后续 PR 合并不再递归触发。对 Orbita 而言，这类后续工作要重新核对合并证据、目标、授权和防重复键，不能沿用审查时的写入许可。

**【官方】最危险的误读是把绿色检查解释成代码已经审完。** [状态文档](https://docs.coderabbit.ai/pr-reviews/status-check)明确说没有一个设置保证所有合并前都完成审查。跳过、暂停、限流、排除、merge queue 都能留下缺口。[额度规则](https://docs.coderabbit.ai/management/rate-limits)说明部分套餐遇到限流时仍返回通过，既有审批可保留。一次 Check Run 的成功不宜充当审查覆盖凭据。

### 证据能支持到哪一层架构

【官方】[架构页](https://docs.coderabbit.ai/overview/architecture)描述克隆隔离环境、多种分析工具，以及审查、验证、聊天、合并前检查、收尾等分工。[Context Engine](https://www.coderabbit.ai/blog/explainable-reviews-coderabbit-review-context-engine)明确候选生成与验证分离、按复杂度路由模型。[2026-12-07 V2 公告](https://www.coderabbit.ai/blog/v2-review-harness-usage-based-pricing-model)在原 Understand、Plan、Review、Verify、Publish 上增加 Investigate、Reconcile。原有订阅可能仍用原引擎。7 月的样例不用于证明 12 月的 V2 在该 PR 上运行过。

```mermaid
flowchart TB
  U["Understand · 意图、差异、依赖、规则"] --> P["Plan · 分批与路由"]
  P --> R1["Review · 批次 A"]
  P --> R2["Review · 批次 B"]
  R1 <-->|"问题与原文行"| I["Investigate · 按需追到调用者和历史"]
  R2 <--> I
  R1 --> V["Verify · 约束、反证与修正"]
  R2 --> V
  V --> G["Reconcile · 整份 PR 对照所有发现"]
  G --> O["Publish · 评论与解读"]
```

图里的批次数量和验证先后为【推断】示意。官方确认研究 Agent 带证据返回，由审查者判断，末轮对照全 PR。不能据此断言每条评论都经两个不同模型投票，也无法确认新增的全局发现如何再验证。

| 技术 | 公开材料支持的事实 | 仍未知 |
|---|---|---|
| 上下文 | [大仓工程说明](https://www.coderabbit.ai/blog/how-coderabbit-delivers-accurate-ai-code-reviews-on-massive-codebases)列出 Codegraph、函数/类/测试/历史 PR 的语义索引、隔离验证脚本。[上下文说明](https://www.coderabbit.ai/blog/context-engineering-ai-code-reviews)提到每轮构图、规范、历史 PR、工单和工具。[多仓分析](https://docs.coderabbit.ai/knowledge-base/multi-repo-analysis)有范围约束。V2 增强变更行与未变定义/使用处的双向联系 | 图与语义索引新鲜度是否一致、排名权重、top-k、增量索引策略 |
| 验证 | [形式化核验](https://docs.coderabbit.ai/pr-reviews/formal-verification)在支持的云端 PR 环境中针对部分问题构造小模型，IDE、CLI 和自托管审查不运行此环节，TLA+/TLC 探索状态，SMT/cvc5 找输入，Lean 检验证明，Quint 只展示找到反例的模拟 | 抽象是否忠实覆盖真实代码、触发率、实际净降噪。模型内成立仅覆盖声明假设 |
| 质量 | V2 厂商自测跨文件缺陷检出数增加 70%，重大问题召回相对提升 16%。[审查阶段回放](https://www.coderabbit.ai/blog/gpt-6-3-astra-code-review)对 69 个已知问题重复两次，命中率 65.2% 和 72.5%，两次均命中 63.8% | 前一组的绝对基线、精度变化、可复现实验集。后一组不能代表端到端产品表现 |
| 成本 | [路由实验](https://www.coderabbit.ai/blog/teaching-nvidia-nemotron-3-5-lightning-to-route-code-reviews)在 1,000 个任务上与参考路由完全一致率 75.8% → 80.4% → 80.7%，末步增量置信区间跨零。约 50% 节省为单项推理估算 | 真实流量下整轮成本、各阶段模型、队列、失败重试、force-push 后复用策略 |

【推断】最有价值的工程投资是找对未修改的证据、在结论形成前允许推翻它，以及跨分片再看一次整体。是否值得引入向量库、多模型或形式化工具，应先定位我们实际漏掉的问题属于哪一类。

<a id="s3"></a>
## 03　PR-Agent 源码拆解

【源码】[用户给出的仓库](https://github.com/qodo-ai/pr-agent)已迁至 The-PR-Agent。本文固定 [7d2f080b63e2cd0d8f783491baac9e6b89b834e2](https://github.com/The-PR-Agent/pr-agent/tree/7d2f080b63e2cd0d8f783491baac9e6b89b834e2)，下表链接均锁定该提交。[README](https://github.com/The-PR-Agent/pr-agent/blob/7d2f080b63e2cd0d8f783491baac9e6b89b834e2/README.md#L43-L53)将它与当前 Qodo 商业平台区分。[包元数据](https://github.com/The-PR-Agent/pr-agent/blob/7d2f080b63e2cd0d8f783491baac9e6b89b834e2/pyproject.toml#L6-L8)与命令注释中的版本口径不同，判断行为以执行路径为准。

```mermaid
flowchart LR
  A["App 或 Action"] --> B["命令注册表"]
  B --> C["PRReviewer"]
  C --> D{"增量基线可用？"}
  D -->|是| E["旧提交到 head"]
  D -->|否| F["完整 PR"]
  E --> G["扩展 hunk，预算不足则压缩"]
  F --> G
  G --> H["默认单次预测"]
  G -->|显式开启且触发| I["多块预测，合并成功块"]
  H --> J["解析、状态对账、定位"]
  I --> J
  J --> K["行内发布、摘要、覆盖提示"]
```

### 从 webhook 到发布

| 实现位置 | 实际行为 | 设计权衡【推断】 |
|---|---|---|
| [App 配置](https://github.com/The-PR-Agent/pr-agent/blob/7d2f080b63e2cd0d8f783491baac9e6b89b834e2/pr_agent/settings/configuration.toml#L345-L373) · [push 处理](https://github.com/The-PR-Agent/pr-agent/blob/7d2f080b63e2cd0d8f783491baac9e6b89b834e2/pr_agent/servers/github_app.py#L349-L398) · [Action](https://github.com/The-PR-Agent/pr-agent/blob/7d2f080b63e2cd0d8f783491baac9e6b89b834e2/pr_agent/servers/github_action_runner.py#L410-L469) | App 默认 opened、reopened、ready_for_review，push trigger 默认关。开启后默认推送命令为 /describe、/review，日志里的 incremental 并不自动加 `-i`。Action 另有入口和默认值 | **触发频率和审查范围是两个独立开关**。操作日志要带实际起止版本 |
| [并发槽](https://github.com/The-PR-Agent/pr-agent/blob/7d2f080b63e2cd0d8f783491baac9e6b89b834e2/pr_agent/servers/utils.py#L386-L420) · [投递去重](https://github.com/The-PR-Agent/pr-agent/blob/7d2f080b63e2cd0d8f783491baac9e6b89b834e2/pr_agent/servers/github_app.py#L580-L599) | 同一 PR 进程内控制运行与等待，默认一个运行、一个等候，额外事件可跳过。可选 delivery 去重也在进程内 | 串行化不能保证排队项仍是最新版本，也不能跨重启保证一次执行 |
| [命令注册](https://github.com/The-PR-Agent/pr-agent/blob/7d2f080b63e2cd0d8f783491baac9e6b89b834e2/pr_agent/agent/command_registry.py#L50-L75) · [兼容指令](https://github.com/The-PR-Agent/pr-agent/blob/7d2f080b63e2cd0d8f783491baac9e6b89b834e2/pr_agent/commands/pr_reviewer.py#L471-L487) | `/improve` 与 `/improve_code` 已调用 PRReviewer，旧建议指令可并入普通 review。旧版独立建议生成与反思评分不能用来解释此快照 | 同一次推理生成诊断与修复，省掉重复上下文，也可能共享错误前提 |
| [上次审查](https://github.com/The-PR-Agent/pr-agent/blob/7d2f080b63e2cd0d8f783491baac9e6b89b834e2/pr_agent/git_providers/github_provider.py#L547-L562) · [提交区间](https://github.com/The-PR-Agent/pr-agent/blob/7d2f080b63e2cd0d8f783491baac9e6b89b834e2/pr_agent/git_providers/github_provider.py#L421-L491) · [读文件](https://github.com/The-PR-Agent/pr-agent/blob/7d2f080b63e2cd0d8f783491baac9e6b89b834e2/pr_agent/git_providers/github_provider.py#L732-L790) | `/review -i` 找到可信作者、标识匹配的前次评论，以创建时间向前找严格晚于它的连续提交，优先 committer 时间。收集文件时跳过 merge commit，再读 last_seen 和 head。列表不一致、没有前次评论、非空新区间无基线等情况退全量 | 兼容无数据库部署。提交时间、推送到达、评论落地是三个时钟。冲突解决可能只存在于 merge commit |
| [规则配置](https://github.com/The-PR-Agent/pr-agent/blob/7d2f080b63e2cd0d8f783491baac9e6b89b834e2/pr_agent/settings/configuration.toml#L44-L72) · [系统提示](https://github.com/The-PR-Agent/pr-agent/blob/7d2f080b63e2cd0d8f783491baac9e6b89b834e2/pr_agent/settings/pr_reviewer_prompts.toml#L1-L60) · [用户输入](https://github.com/The-PR-Agent/pr-agent/blob/7d2f080b63e2cd0d8f783491baac9e6b89b834e2/pr_agent/settings/pr_reviewer_prompts.toml#L273-L375) | 规则默认取默认分支 AGENTS.md，渲染上限 500 行，默认不展开导入。描述和提交消息各 500 token。代码、标题、工单、CI 和旧发现视为不可信数据。要求报告新增问题、可触发场景、影响与具体行，允许返回空列表 | 限制推测有益，但只关注新增行容易漏掉删除保护条件或未改调用方的回归 |
| [组装](https://github.com/The-PR-Agent/pr-agent/blob/7d2f080b63e2cd0d8f783491baac9e6b89b834e2/pr_agent/algo/pr_processing.py#L223-L359) · [压缩](https://github.com/The-PR-Agent/pr-agent/blob/7d2f080b63e2cd0d8f783491baac9e6b89b834e2/pr_agent/algo/pr_processing.py#L790-L854) · [装箱](https://github.com/The-PR-Agent/pr-agent/blob/7d2f080b63e2cd0d8f783491baac9e6b89b834e2/pr_agent/algo/pr_processing.py#L883-L950) | 默认 hunk 前扩 5、后扩 1，向前动态探测至 10 行。先尝试扩展 diff，超预算则按语言组、组内 patch token 降序处理，专门处理纯删和删文件。拼接后重算，保留未装入文件 | 字符或 token 大小与风险不成比例。文件名出现不代表代码接受了推理 |
| [配置](https://github.com/The-PR-Agent/pr-agent/blob/7d2f080b63e2cd0d8f783491baac9e6b89b834e2/pr_agent/settings/configuration.toml#L207-L233) · [分块](https://github.com/The-PR-Agent/pr-agent/blob/7d2f080b63e2cd0d8f783491baac9e6b89b834e2/pr_agent/commands/pr_reviewer.py#L1617-L1800) · [合并](https://github.com/The-PR-Agent/pr-agent/blob/7d2f080b63e2cd0d8f783491baac9e6b89b834e2/pr_agent/commands/pr_reviewer.py#L1932-L1969) | 默认最多 6 项，覆盖提示开启，大 PR 分块关闭。开启且触发才按默认最多 3 块预测。成功块可复用，失败块重试，按序归并，保留截断前发现用于对账，记录失败与模型 | 没有额外全局推理的确定性归并便宜。两个都没有局部错误的块合起来仍可能错。3 也不等于 HTTP 请求上限 |
| [最低解析要求](https://github.com/The-PR-Agent/pr-agent/blob/7d2f080b63e2cd0d8f783491baac9e6b89b834e2/pr_agent/commands/pr_reviewer.py#L2000-L2071) · [调用处](https://github.com/The-PR-Agent/pr-agent/blob/7d2f080b63e2cd0d8f783491baac9e6b89b834e2/pr_agent/commands/pr_reviewer.py#L2092-L2109) · [建议检查](https://github.com/The-PR-Agent/pr-agent/blob/7d2f080b63e2cd0d8f783491baac9e6b89b834e2/pr_agent/algo/suggestion_checks.py#L73-L148) · [行内构造](https://github.com/The-PR-Agent/pr-agent/blob/7d2f080b63e2cd0d8f783491baac9e6b89b834e2/pr_agent/commands/pr_reviewer.py#L2524-L2596) | 截断、无非空 review 映射会走失败路径。更细 schema 校验返回值在该调用处未强制拒绝。无效位置能留在摘要。可提交建议另比原文和有限 Python 语法，未知语法状态可放行 | 能解析、可定位、能应用、语义正确需要四类证据 |
| [旧问题状态](https://github.com/The-PR-Agent/pr-agent/blob/7d2f080b63e2cd0d8f783491baac9e6b89b834e2/pr_agent/commands/pr_reviewer.py#L1444-L1525) · [归并](https://github.com/The-PR-Agent/pr-agent/blob/7d2f080b63e2cd0d8f783491baac9e6b89b834e2/pr_agent/algo/review_finding_state.py#L234-L277) | 增量、缺文件、失败块、低置信过滤、触达上限等会禁止按消失核销。符合完整条件时，旧 active 未再次出现可变 resolved，再出现可重开。历史上下文要求尽量复用原文 | 这是值得保留的防线。即使全量，模型随机漏检仍可能被当成修复 |
| [GitHub 行内写入](https://github.com/The-PR-Agent/pr-agent/blob/7d2f080b63e2cd0d8f783491baac9e6b89b834e2/pr_agent/git_providers/github_provider.py#L1468-L1483) · [上层逐位置核实](https://github.com/The-PR-Agent/pr-agent/blob/7d2f080b63e2cd0d8f783491baac9e6b89b834e2/pr_agent/commands/pr_reviewer.py#L2640-L2727) · [失败记录](https://github.com/The-PR-Agent/pr-agent/blob/7d2f080b63e2cd0d8f783491baac9e6b89b834e2/pr_agent/commands/pr_reviewer.py#L1044-L1152) | 422 回退中底层按至少一条成功返回布尔值，上层还会按位置指纹核实。持久写入和命令失败另行记录 | 只读 provider 的布尔值会误判成功范围。要看调用方怎样对账 |

### 一次容易漏审的时序

【推断】前次审查冻结 H1，模型运行时 H2 已提交并推送，随后 H1 的审查评论才创建。若下一轮以这条新评论的时间划线，H2 的 committer 时间可能更早，因而不在新增区间。另一个风险是只在合入主干时手工解冲突，按非 merge 提交枚举文件可能不含该路径。实际结果还依赖评论复用、列表和回退分支，这是静态推演。

【公开记录】[排队事件使用旧快照 #5245](https://github.com/The-PR-Agent/pr-agent/issues/5245) 和 [旧摘要覆盖新 head #5270](https://github.com/The-PR-Agent/pr-agent/issues/5270)是用户报告，不能当成该 SHA 的复现。[部分审查与增量起点 #5391](https://github.com/The-PR-Agent/pr-agent/pull/5391)记录另一种风险。**能够发出部分意见、能够关闭旧问题、有权推进下次基线，必须分别判定。** [历史 422 报告](https://github.com/The-PR-Agent/pr-agent/issues/3223)及[改动 #3232](https://github.com/The-PR-Agent/pr-agent/pull/3232)也说明为什么要同时看现行代码。

<a id="s4"></a>
## 04　用真实案例确定什么算证据

### 一条值得打断作者的评论

【观察】[GroepOnline/pi-control #24 原评](https://github.com/GroepOnline/pi-control/pull/24#discussion_r5089985792)指出，第 17 个任务会挤掉一个完成但尚未领取的结果。[原实现](https://github.com/GroepOnline/pi-control/blob/385fbef9fae3d0cb4697a1f8642352336ad7b047/extensions/pi-control/bash-jobs.ts#L137-L145)找不到已领取项时回退到 `finished[0]`。[回复](https://github.com/GroepOnline/pi-control/pull/24#discussion_r5095240230)和[修复提交 ce9942c](https://github.com/GroepOnline/pi-control/commit/ce9942c816feb28ffcd08e04b9a15e77fedef8f2)相符，新分支只淘汰已完成且已领取的记录，否则拒绝启动。核对了差异，未运行机器人评论中的探针。

【设计】我们希望展示的评论如下。

> **容量满时会丢失尚未领取的结果**
>
> 保留区已有 16 个完成任务且全部未领取。此时再启动一个，查找已领取项失败，回退分支会删除第一项。随后按原 ID 等待时已经找不到结果。
>
> 请只淘汰已领取项。没有可淘汰项时提示先领取。
>
> [查看删除分支](https://github.com/GroepOnline/pi-control/blob/385fbef9fae3d0cb4697a1f8642352336ad7b047/extensions/pi-control/bash-jobs.ts#L137-L145) · 静态路径核对 · 未执行

一条评论同时给出状态、操作、实际后果、最小修复方向和验证方式。修订后要回查原分支以及领取路径，确认拒绝启动不会提前写入新任务。缺少后者只能说原删除分支已移除。

### 一条应先查调用方的评论

【观察】[project-kurumi #113 原评](https://github.com/Debagnik/project-kurumi/pull/113#discussion_r2070878038)认为 `previousPage` 应返回数字。[作者](https://github.com/Debagnik/project-kurumi/pull/113#discussion_r2070904891)明确说有意返回布尔值，并要求别记为长期偏好。[机器人接受解释](https://github.com/Debagnik/project-kurumi/pull/113#discussion_r2070905125)，[最终代码](https://github.com/Debagnik/project-kurumi/blob/1f2d56628ade201589e18d84147f8d1577aa88a2/server/routes/main.js#L90-L99)仍保留表达式，而[另一处](https://github.com/Debagnik/project-kurumi/blob/1f2d56628ade201589e18d84147f8d1577aa88a2/server/routes/main.js#L334-L346)确实返回页码。

【推断】命名和邻近代码能触发调查。只有找到该路由的模板链接、消费者运算、类型或明确契约，才能把它提升为错误。作者反对证明意图存在，既不能证明所有消费者均兼容，也无法证明后台没有写入记忆。默认仅在本次记录“有意为之”，不自动推广。

【观察】[DOS/Ludy #1529](https://github.com/DOS/Ludy/pull/1529#discussion_r4371780897)还有[其他机器人](https://github.com/DOS/Ludy/pull/1529#discussion_r4371767214)指出同一问题，[作者的确认](https://github.com/DOS/Ludy/pull/1529#discussion_r4371851836)和[实际修改](https://github.com/DOS/Ludy/commit/9559539470c4deefde3e79d73c8993a86a91fe2c)能证明采纳，无法证明独家发现。三例均为定向抽样，不估总体误报率。

<a id="s5"></a>
## 05　沿 Orbita 现有 Git 操作找接入点

【源码】本轮重新核对的 Orbita 基线为 `a66765033011848089009ec80d245b4dc7d9c347`。以下相对链接指向本库，后续版本请按该提交回查。术语沿用[项目约定](../CONTEXT.md)和[工作流指南](agent-workflow/README.md)。这里已存在三种目的不同的审查，另有独立任务的组合检查。

```mermaid
flowchart TB
  A["桌面 · 工作区变更"] --> B["HEAD 对当前文件，补未跟踪"]
  C["桌面 · 任务变更"] --> D["任务基线对归属已核实的分支尖端"]
  B --> E["完整单文件差异"]
  D --> E
  E --> F["交给工作流修复 · 新根任务"]
  F --> G["候选提交 → 检查 → 独立复核"]
  G -->|配置并授权 GitHub 交付| H["受租约保护的 push → 关联 PR"]
  H --> I["另一次 PR 审查 · 草稿和 COMMENT"]
  I -->|拒绝| J["原交付任务修订"]
  J --> G
  I -->|内部通过| K["CI 和保护规则 → 人工或受控合并"]
  G -->|显式选多个独立候选| M["临时集成检查 · 不移动目标分支"]
```

| 已有路径【源码】 | 已经保证什么 | 新产品接在哪里【设计】 |
|---|---|---|
| [变更审查页](../app/src/desktop/operations/review.rs#L52-L222) → [模型载入](../app/src/model.rs#L606-L615) → [Git 快照](../app/src/engine/review.rs#L207-L305) | 工作区读 `git diff HEAD` 的合并效果，加 `ls-files --others --exclude-standard`。未出生分支另列。关闭外部 diff、textconv 和 rename。查看器上限 [100 文件、单项 256 KiB、累计 4 MiB](../app/src/engine/review.rs#L16-L20) | 保留原视图和单文件修复。查看差异不触发审查或外发 |
| [候选查看](../app/src/model/tracking/viewer.rs#L75-L93) → [任务核验](../app/src/engine/review/task.rs#L14-L61) → [归属引用](../src/workspace/task_checkout.rs#L25-L71) | 任务分支等于 owner ref，基线为祖先。指定历史候选还要求当前 revision、candidate 和尖端吻合。未必能重新打开任意旧提交 | 历史只展示冻结证据与可读对象。不能从旧记录发起修复或把分支名字当权限 |
| [修复入口](../src/workflow/repair.rs#L74-L131) → [重读验证](../src/workflow/repair/git.rs#L161-L225) | 以 path、base、diff、task_id 移交，验证原文、过滤器和同名重建，冻结单文件，要求带 run_checks 的代码工作流，建立独立根任务 | 保留原入口和预检。多文件、仅 index 的差异不冒充工作区单文件 |
| [候选审查](../src/engine.rs#L1507-L1599) → [计划](../src/engine/review/round.rs#L166-L199) → [证据校验](../src/pi/contract/review.rs#L49-L105) | 已检查验证回执、测试风险、回归、集成和冻结树。简单路径可 1 个判断，跨模块、迁移、子任务集成等增加至至少 3 个。验收项可核对真实读取区间和检查断言 | 辅助结果以可追溯参考资料进入现有流程，不能抵扣强制独立角色或替代功能检查 |
| [推送及建 PR](../src/github/delivery.rs#L292-L360) → [Git push](../src/workspace.rs#L846-L893) | 写前查冻结树、上次远端 head，用显式 `--force-with-lease=ref:expected`，写后回读远端，按任务与尝试留痕 | 复用已发布 SHA 和 PR 身份。查看、分析、重审均无权推分支 |
| [PR 差异与分块](../src/github/delivery/review.rs#L24-L104) · [审查](../src/github/delivery/review.rs#L166-L245) | 比对 changed_files，生成 LEFT/RIGHT 锚点，缺 patch 提醒查文件。逐块询问，首个拒绝就停，多块均通过才做整合。需修复项优先，行内最多保留 100 条 | 保留拒绝的交付语义，为未访问块记缺口。不能由文件数相等推出 patch 完整 |
| [线程](../src/github/delivery/review.rs#L115-L164) · [草稿与发布](../src/github/delivery/review.rs#L275-L425) | GraphQL 分页读取本写入者且带任务标识的开放线程。记录草稿后另轮核验，再以 `COMMENT` 发送，回读 actor、commit、marker、状态。内部 approve 进入 CI，reject 引发修订。可对已复核的旧线程执行 resolve | 同一 PR 只留一个对外发布者。只读展示沿用原发布回执。不擅自解决其他人的讨论 |
| [CI 和合并](../src/github/delivery.rs#L533-L648) · [合并验证](../src/workspace.rs#L157-L185) · [工作树回收](../src/workspace/task_checkout.rs#L1289-L1354) | CI 绑定版本，受控 squash 请求传期望 head，另有人工路径。验证树、父关系或线性树序列，回收另查目标与交付证明 | 合并支持范围沿用现有实现。AI 没有增删保护规则、收回工作树或放宽合并校验的权力 |
| [运行历史](../app/src/desktop/work/history.rs#L187-L235) → [组合检查](../src/engine/integration.rs#L158-L271) | 同基线 2–8 个独立候选，按顺序 merge-tree、commit-tree 形成临时组合，执行配置检查，再查基线与成员。该操作会创建对象、执行项目命令，不移动分支或发布 | 增加「仅在组合中出现」的解释，记录有序成员和组合树，绝不自动重跑该操作 |

**两个相邻但不同的流程。** `[github]` 负责 GitHub 交付，`[github_editor]` 的 `github_sync` 可同步 Discussion、Issue 与回复，[两者配置分立](agent-workflow/README.md#可选集成)。项目调度由 [Runtime](../src/runtime.rs#L382-L468) 推进。打开本地审查不应顺手推进其他排队任务或触发外发。当前 PR 审查要求已发布的本任务候选，接入任意外部 PR 需要另设计只读来源，不能伪造 task_id 进入交付路径。

<a id="s6"></a>
## 06　后续交互设想 · 在「交付代码」里完成复核和退修

**用户只做原来的选择。** 在 Studio 选择交付代码，确认由谁独立复核。已配置好的工作流直接运行。首次提交不增加设置，退回时才出现修订依据，已关联 GitHub 时才显示远端进度。

### 6.1 沿用内置角色，说明它在何时工作

【源码】入口角色的[交付与独立复核](../app/src/desktop/inspector/sidebar.rs#L282-L289)已有[交付代码、先运行项目检查、更换复核人](../app/src/desktop/inspector/delegation.rs#L314-L376)。选“新建独立复核人”时，代码交付会使用 [review_template(true)](../app/src/model/studio.rs#L356-L365) 生成普通的「代码复核员」角色。[工作流生成器](../app/src/model/studio.rs#L429-L446)和[手动编辑器](../app/src/model/studio/inspector/delivery.rs#L75-L137)都能写出这段交付顺序。

【设计】只在原表单补足结果说明。下图是一个新建角色的示例，选用已有角色时显示其真实名称。

```text
开发者 · 返回前                                 交付代码
  1  先运行项目检查
  2  代码复核员 · 新建独立复核人                    更换
     检查通过后核对改动和验收依据。退回时由原任务修订。

代码复核员 · 角色详情
  能力    查看代码和检查结果，记录问题，按需补证
  权限    可读写本机文件、执行命令
  谁调用  开发者 · 提交候选后 · 项目检查通过才执行
  我的 Hook  沿用本角色已有规则                       试验触发
```

- 选择已有角色时，保留其模型、提示、委派与规则。复用原有字段差异确认，不能按显示名称识别模板或批量覆盖自定义内容。保存仍写普通角色和原 Hook 声明，不加模板身份或升级机制。
- 入口角色的检查与终审显示在“谁调用”，复核员自己声明的规则显示在“我的 Hook”。更换终审只改当前来源。共享规则的其他来源、通知及前置检查保留原顺序。不能独立复核的角色沿用[已有过滤](../app/src/model/studio/inspector/delivery.rs#L11-L28)。
- 角色详情说明可用能力和真实权限。运行记录显示本次实际调用，有记录才展开工具名和脱敏结果。角色职责不能限制本机文件权限。编辑工作流也不会改变已入队任务的冻结定义。

### 6.2 哪些 Tool 真实可选

**首版新增 0 个用户可配置 Tool。** 不给角色增加工具面板，不要求用户勾选“记录问题”或“复核旧问题”。配置时只需看懂触发条件和处理动作。下面是研发核对表，数量来自本版代码，未启动桌面计数。

| 在哪里看到 | 当前事实【源码】 | 用户设置的含义 |
|---|---|---|
| Hook → 工具执行前 / 后 → 本地工具 | [名称并集](../src/workflow/config.rs#L410-L458)经过[选择器](../app/src/desktop/rules.rs#L123-L151)和[事件过滤](../app/src/model/studio/rules/semantics.rs#L6-L22)。[语义表](../assets/tool-semantics.yaml)中有 16 个名称同时支持前、后事件 | 选择监听哪个调用，如读取文件或委派任务。选中不会给角色授予工具，也不保证该阶段会调用它 |
| Hook → Action · 执行动作 | 按[可选条件](../app/src/model/studio/rules/declaration.rs#L143-L183)，工具执行前后可选“发送会话消息”，执行后还可选“发送本地通知”。多来源取交集。[实际按钮](../app/src/desktop/rules/editor.rs#L428-L459)只列交集内的角色调用、这两种工具动作和当前处理器 | 选择触发后做什么。即使底层认识项目检查、采样、GitHub 同步等处理器，当前菜单也可能只有几项 |
| 代码复核员运行时 | [Pi 原生工具](../src/pi.rs#L54-L56)包括文件、命令和 Code Mode。[阶段定义](../src/pi/development.rs#L33-L45)给出通过和退回操作，其他操作[按本轮条件加入](../src/pi/development.rs#L92-L189)，最终由[会话组装](../src/pi.rs#L2044-L2067)确定 | 用户选择角色，运行时决定当轮可调用的操作。Studio 不把这些复核操作列为新增的 Hook 触发项或处理动作 |

例如，用户想在委派给某位专家后收到通知，沿用“工具执行后 → 委派任务 → 指定目标 → 发送本地通知”。用户只想让每次代码交付经过独立复核，直接选“交付代码”并确认复核人，完全不用打开工具选择器。

<details>
<summary>研发核对 · 为什么源码里能搜到更多工具</summary>

[Studio 的名称来源](../app/src/model/studio/rules/declaration.rs#L16-L18)包含阶段工具名，用于识别引用。工具事件还要求语义表声明对应触发阶段。16 个触发项来自 7 个基础文件与命令工具和 9 个[协作及计划工具](../src/workflow/tools.rs#L85-L164)。`codemode` 仍可用于工具会话。`thread_send` 既可监听又可执行，`notify_local` 只声明了动作。

候选复核和 PR 复核都有 `approve_review` 与 `request_changes`。此前容易被误解为一组配置项的七个操作分属两条路径。候选复核按验收清单、历史问题、复杂度和测试风险提供 `review_acceptance`、`record_finding`、`resolve_finding`、`request_review_evidence`、`review_test_risk`。PR 有可用锚点或开放问题时分别提供 `comment_line`、`resolve_thread`。模型提交判断，宿主[组装结果](../src/pi/development.rs#L303-L356)并核验。GitHub 写入仍须走交付渠道。

</details>

### 6.3 执行前后如何插入修复

**将现有规则和引擎动作按执行顺序展示。** 用户可用原 Hook 编辑器插入允许的前后动作。首版不增加“自动修复”开关或另一套内置组合。下面的回路已由原引擎驱动，新增的是解释和定位。

```mermaid
flowchart TD
  U["首次执行或原任务继续修订"] --> F["引擎组装输入 · 有退修记录才带入"]
  F --> B["执行前 · 已声明的 before_agent"]
  B --> A["实现角色"]
  A -->|提交候选| C["执行后 · 既有前置规则 → run_checks"]
  C -->|通过| R["同步独立复核"]
  C -->|可退修的失败| X["记录原因与候选版本"]
  R -->|需修复| X
  R -->|待确认范围| W["原决策入口"]
  X -->|仍可重试| U
  X -->|达到限制| H["原任务阻断并说明原因"]
  R -->|通过| G["原交付流程"]
```

| 时机 | 现有机制 | 后续可呈现的信息 |
|---|---|---|
| 实现角色启动前 | [实现输入](../src/engine.rs#L908-L925)已携带上轮失败及验收变化。普通 `before_agent` 在输入组装后触发 | 首次执行无额外提示。有退修时显示“依据 H1 的复核退回继续修订”，可看失败条件、影响和原记录。证据不全时只显示已知字段 |
| 实现角色提交候选后 | 入口角色的 `after_agent` 以同步 `run_checks → agent:<复核人>` 收尾，交接时只登记等待 | 复用“试验触发”看声明顺序。实际运行按回执区分等待、检查失败与复核退回。没有候选时不伪造检查结果 |
| 复核结算后 | [范围决策和批准](../src/engine.rs#L1743-L1799)、[同任务退修](../src/engine.rs#L204-L263)由 Runtime 执行 | 显示“正在修订”“待你决定”或“已达重试上限”。进入下一次实现不能标作已修复。用户不需要手动再发一次修复请求 |

**允许插入的位置。** 在“角色开始前”可选择符合条件的角色执行既有 Hook。候选提交后如需额外规则，放在终审两步之前，不能拆开检查与终审。复核员本身的 Hook 按自身事件执行。真正可改写首条输入的处理器属于后续独立需求，时序见[第 08 节](#s8)。

### 6.4 工作区和暂存区保持现状

保留“工作区变更 / 任务变更 → 选文件 → 交给工作流修复”。这是用户明确发起的独立单文件任务。复核退回沿原任务继续，两条路径不互相派单。首版不改 Diff 页面、不增加暂存区审查、不自动扫描，也不改变 Git staging 行为。

<a id="s7"></a>
## 07　Git 语义 · 对哪两份内容下结论

> **范围提示**　以下工作区和 index 内容解释为何不能合并两种语义。首版只在既有候选和 PR 路径复核，未新增提交前审查功能。

### 同一目录下有多个真实版本

```mermaid
flowchart LR
  B["HEAD · 已提交"] -->|"暂存区审查"| I["index · 下次普通提交内容"]
  I -->|"未暂存差异"| W["工作区 · 当前文件"]
  B -->|"工作区审查，另列未跟踪"| W
  T["保存的任务基线"] -->|"任务引用与归属相符"| C["候选 H"]
  C -->|"授权 push，远端回读相同"| H["PR head H"]
  M["共同祖先 M"] -->|"PR 作者改动"| H
  A["目标分支尖端 B"] -->|"独立集成视角"| X["候选合入后的组合树"]
  H --> X
```

**例子。** HEAD 中上限是 16，index 中删掉了容量检查，工作区又把检查补回。此时 `git diff HEAD` 可能为空，下一次普通 `git commit` 仍会提交缺失检查的版本。只审暂存区必须从 index 解析所有相关本地依赖，包括没有展开的文件。读取磁盘最新文件会得到一个假反例。`git commit -a`、路径限定提交和提交钩子还可能改变最终内容，实际提交生成后仍要比较树。

| 用户范围 | 读取和身份 | 不能声称的内容 |
|---|---|---|
| 工作区 | HEAD 对当前受跟踪文件，另列未忽略的未跟踪普通文件，首次外发对新文件逐项选择。保存基准、检出身份、路径字节、模式、前后内容摘要与读集 | 既不预测下次提交也不代表远端。未选新文件只能标排除，不作“缺文件”证据 |
| 只审暂存区 | `git diff --cached` 对基线，读取 `git ls-files --stage -z` 的 stage 0 和对应 blob。支持部分暂存，记录所有路径模式和对象 ID 清单摘要。无 HEAD 用该仓库对象格式对应的空树语义 | 冲突阶段 1/2/3、intent-to-add 或无法解析的稀疏项提示先处理。无 HEAD 可读但不走现有修复 |
| 已提交范围 | 选定起止提交，直接比较两棵树。仅看一笔普通 commit 可取其父；merge commit 须明确选择父或看最终集成差异 | 不用 `HEAD~1` 假定覆盖整条分支。detached HEAD 显示完整对象，不冒认分支 |
| 任务候选 | 使用数据库中任务、根任务、修订、冻结定义摘要、保存的 base、候选 SHA、owner 与 branch ref。只读对应对象 | 任务 worktree 中其他未提交草稿不计入。外部移动分支后不承认新尖端 |
| 关联 PR | 保存平台、仓库 ID、PR 号、base ref 与尖端 B、head 仓库与 H、唯一共同祖先 M。作者范围比较 M→H。另记录平台实际 diff 作评论坐标 | B→H 混入目标分支独有变更。平台 diff 与本地差异有出入不猜位置。M 无法唯一确定、浅历史缺失时先报缺口 |
| 临时集成 | 有序成员 (task, revision, candidate)、共同 base、组合树、检查策略和实际回执，比较单成员与组合行为 | 无文本冲突不能证明行为兼容。临时组合、merge queue 生成的提交及最终 merge SHA 各自核验 |

**暂存区的特殊情形。** `git add -N` 只登记意向，`ls-files --stage` 中的 stage 0 和对象 ID 不足以区分它与真正暂存的空文件。后续如支持该范围，可在同一份稳定 index 上分别以 `git diff --cached --no-renames --name-only -z --ita-visible-in-index` 和 `--ita-invisible-in-index` 枚举差异，取前者独有路径作为仅意向项，列出并要求先确认暂存内容。真正新增空文件保留为元数据。两次读取校验相同 HEAD 与 index 身份，含共享 index。此选项在 [Git diff 文档的 `--ita-invisible-in-index` 条目](https://git-scm.com/docs/git-diff) 仍属实验特性，仅对已核验支持的版本启用。选项不支持、结果不一致或无法取得完整视图就拒绝暂存区分析，不猜空文件语义，也不写索引。

**命令是语义参照。** 实现复用受限的 Git 子进程，无 shell 拼接，路径用 NUL 分隔、字面 pathspec 和 `--`。只读时禁外部 diff、textconv、钩子、可执行过滤器和隐式联网，忽略替换对象带来的历史替换，失败明确报告。工作区不跟随链接、不递归子模块、不读取仓库外文件。模式变化、gitlink、二进制、LFS 指针和非 UTF-8 独列，展示元数据和内容不可验证的原因。只对规则允许的文本产生语义结论。参考 Git 官方 [diff](https://git-scm.com/docs/git-diff)、[ls-files](https://git-scm.com/docs/git-ls-files)、[merge-base](https://git-scm.com/docs/git-merge-base)。

**冻结协议。** 先读取仓库身份、引用和变更清单，采集所需前后像，末尾重读身份和清单。工作区可变文件必须校验实际内容摘要，不能只看 mtime。补读时重新核对相关读集，解析期间同名路径被替换、删除后重建或 index 更换时废弃本轮，提示刷新。一次重采仍漂移则暂停。未提交工作区没有全库原子快照保证，只对已冻结的读集负责，结果只用于本地建议。不同来源之间仅可复用匹配的只读事实，不能复用批准或发布许可。

### 一次 Git 操作之后产品做什么

| 事件 | 重算范围 | 用户可见结果 |
|---|---|---|
| 编辑、stage、unstage、stash/apply、切分支 | 对当前选定来源重新比较，按内容判定失效。单纯 stage 不必废弃相同工作区内容，但 index 视图要重采 | 标记哪个范围过时。默认不监听每次按键调用模型 |
| commit、amend、cherry-pick | 绑定新提交与父树，重算引用、归属和差异。相同 blob 可复用解析 | 上轮保留。展示实际提交是否等于所审暂存内容 |
| push 一个或多个 commit | 事件仅作提示。读远端当前 PR，合并短时间内多次推送，按最终树对账 | 展示合并处理了哪些事件及实际起止 SHA |
| merge main、rebase、force-push、变更目标分支 | 计算共同祖先、最终树、冲突解决和目标变化。旧 H 不再为祖先时全量重新规划 | 解释“历史已改写”或“目标已前移”。不得跳过纯 merge 中的净变化 |
| PR 关闭、重开、转草稿、已合并 | 关闭停止新任务，重开重读政策和引用，草稿默认手动。合并后只查证与归档 | 不再向关闭的 PR 发旧评论。缺合并证据显示待核实 |
| 丢失对象、权限撤销、远端断网 | 缺对象只在允许时由现有可信渠道补取。权限撤销立即停读写，网络未知不许发布 | 旧版带时间戳只读，敏感内容服从当前访问权。禁止自动 reset、checkout、pull 或强推恢复 |

**外部推进与我们自己的交付分支。** [现有交付约束](../src/github/delivery.rs#L36-L59)与[PR 审查前置条件](../src/github/delivery/review.rs#L275-L290)要求已发布候选的身份一致。若任务候选和 published 都是 H1，作者、CI 或自动修复机器人将 PR 改到了 H2，显示“交付冲突，远端已更新，当前候选不再匹配”。冻结 H1 证据，停止原任务的评论、修复归因及合并。后续若支持独立远端审查，可在有读取授权时另建只读远端来源，按绑定的 provider、仓库和 PR 重新取得元数据及固定 SHA 的对象，隔离存放，不更新工作分支、owner ref、published、原任务游标或任何审批。缺对象就列缺口。H2 即使只改空白也须经原流程重新形成合法交付绑定，不能靠“采用最新版本”绕过。

<a id="s8"></a>
## 08　现有运行机制与后续展示

### 8.1 复用关系与改动边界

```mermaid
flowchart LR
  S["Studio 角色与规则"] --> P["预览、校验、冻结工作流"]
  P --> D["实现 Agent"]
  D --> T["候选检查"]
  T --> R["原独立复核"]
  R -->|退回| F["同任务反馈"]
  F --> D
  R -->|通过| L["原有交付逻辑"]
  R --> H["已有事件和回执"]
  L --> H
  H --> V["运行记录与任务详情"]
  H --> G["GitHub 关联区"]
  L -->|具备授权时| A["已有交付渠道和同步任务"]
  A --> H
```

| 环节 | 沿用现状【源码】 | 最小增量【设计】 |
|---|---|---|
| 角色与配置 | [模板生成](../app/src/model/studio.rs#L429-L446)、[复核人选择](../app/src/desktop/inspector/delegation.rs#L348-L376)、[声明校验](../src/workflow/mod.rs#L94-L153) | 只添加能力、文件权限和退回后果说明。根据真实声明指出谁调用该角色，不扩大工具菜单 |
| 规则与预览 | [Hook 编辑器](../app/src/desktop/rules/editor.rs#L428-L459)、[试验触发](../src/workflow/hooks.rs#L319-L355) | 沿用匹配结果和跳过原因。执行前的退修材料单列为引擎输入，试验不执行 Agent 或写回执 |
| 退修输入 | [上轮反馈](../src/engine.rs#L908-L925)、[独立修复输入](../src/engine.rs#L1287-L1312) | 后续直接读取已有失败记录，按同一任务、候选和修订展示来源。既有单文件修复和连续退修分开解释 |
| 审查执行 | [review_round](../src/engine/review/round.rs#L510-L637)、[验收与问题校验](../src/pi/contract/review.rs#L272-L313) | 保留按风险分配方向、补证和协调争议的机制。原结论能说明反例时优先显示。新增跨文件检索单独评估 |
| 结果及回路 | [退修](../src/engine.rs#L204-L263)、[版本结果](../src/workflow/results/commits.rs#L17-L111)、[批准核验](../src/engine/review/round.rs#L303-L320) | 在原任务结果里呈现最近一次有效退回和当前进度。状态从回执计算，不另存一份可修改的裁决 |
| 远端关联 | [当前任务检查结果](../src/operations.rs#L281-L308)、[GitHub 交付](../src/github/mod.rs#L199-L227)、[编辑器发布核对](../src/github_editor/publication.rs#L137-L195) | 扩展 Runtime 的只读结果，返回核验过的对象身份和状态。桌面不读取数据库原文，不启动同步 |

### 8.2 为什么不能直接给 before_agent 追加一段提示

【源码】[引擎输入](../src/pi/workflow.rs#L357-L381)保留 `untrusted_feedback`。[Pi 组装提示](../src/pi.rs#L892-L918)之后，[会话启动回调](../src/pi.rs#L1530-L1536)才触发 [before_agent](../src/pi/workflow.rs#L457-L464)。现有 Hook 没有修改已生成首条提示的契约。退修依据已经随引擎输入到达实现角色，无需再发一条会话消息。

【设计】首轮保持实现角色的输入顺序和退修材料不变。假设候选 H1 因“第 17 个任务会挤掉尚未领取的结果”被退回，H2 是修订后的候选。任务详情复用版本列表，在已有回执能证明时显示以下内容。

```text
上次退回 · H1   第 17 个任务可能挤掉未领取的结果      查看依据
当前候选 · H2   项目检查通过，等待独立复核            查看进展
```

同一个问题在本轮没有再次出现时，不能仅凭沉默标记为已修复。具体取证顺序如下。

1. H1 被退回时，`repair` 保留失败原因和事件中的旧 head，清掉当前验证、复核、PR 复核和草稿。若同类失败次数超过 `retries` 或累计超过其两倍则阻断。范围取舍由原决策路径处理。
2. 下一轮实现可能仍在同一修订号内。按任务、修订、候选和事件先后读取最近一次相关失败，显示“上次退回”及“当前进度”。中间有检查失败时保留可核对的验收变化。不要把旧反馈拼进独立审查者的会话。
3. 对 H2，沿用[未决项计算](../src/engine/review/round.rs#L351-L405)中的调用和方向记录，以 `receipt_id` 区分同一问题的处理结果。分别显示“已核实修复”“原判被驳回”“用户接受范围变化”。仅有一条退回摘要时可以展示摘要，不能反推出逐项状态或补造旧记录。
4. [相同输入被退回后再次提交](../src/engine/review/round.rs#L525-L539)可能需要先补证。显示实际阻断原因。新候选通过仍须[验证当前证据和未决项](../src/engine/review/round.rs#L322-L349)。逐项结果、整体验收和远端讨论分别解释。

### 8.3 默认保护与降级

- 正式复核沿用用户选择的角色与模型，工具由运行时按阶段提供。代码助手有当前 OS 用户的文件与命令权限。未经信任的外部 PR 不能仅因打开链接就启动本机 Agent。对外写入仍由已绑定渠道按原策略执行。
- 首版不增加数据库迁移、常驻任务、额外 API 凭据或独立运行预算。用户选择模板后按原配置保存，运行展示从既有事件和可核实的结果读取。缺少历史证据时显示未知。
- 回放旧任务按冻结定义解释。若将新材料实际加入模型输入，必须纳入输入摘要与片段缓存失效判断，详见[第 16 节](#s16)。界面排序、查看记录和展开详情不能改变正式批准。
- 无 GitHub 时本地复核照常执行。一个渠道失败只标记该动作，原来要求成功回执才能完成交付的路径仍按原规则等待。关闭新展示不撤销远端操作。

<a id="s9"></a>
## 09　从变更到证据 · 上下文与 Agent 协作

> 本节讨论如何增强原有独立复核。新增推理步骤和 token 分配用于后续对照评估，不作为固定的角色、配置或每轮必经流程。

### 先找必须回答的问题

对每个 hunk 保留旧版和新版，抽取包含它的函数、类型、配置键或迁移步骤。生成一份可核对的变更清单。以**同一行为约束**组织阅读顺序，文件树始终可用。一个文件涉及两条约束时，保留一个原始片段身份并在两组引用，防止重复计量。

| 变更形状 | 第一批必取证据 | 优先寻找的反例 |
|---|---|---|
| 返回值、字段、序列化或默认值改变 | 旧新生产者、公开类型、直接消费者、版本/兼容声明 | 调用者已迁移、旧字段有兼容读取、版本隔离 |
| 删除分支或提前返回 | 删除行 LEFT、旧保护条件、新控制流、上层入口 | 条件搬到上游，对象类型已经排除该状态 |
| 重试、去重、并发、资源释放 | 前置状态、写入点、失败返回、回调、持久层约束 | 原子条件更新、唯一约束、外层事务或序列化队列 |
| 配置与构建行为 | 配置来源优先级、实际读取处、作用平台、冻结设置 | 改的是样例、被覆盖的默认值、功能根本未启用 |
| 任务或 PR 状态变化 | 事件、保存版本、权限、执行回执与后续读取处 | 旧回执被显式废弃、写入前已重新检查 |
| 多任务组合 | 各自输入、共同读取/写入的键、组合树及检查回执 | 两个任务互斥启用、组合路径实际不可达 |

**检索顺序与预算。** 以下为每个普通单元第一次调用的起始分配，总窗口按实际模型裁剪，输出另留。先用精确结构检索，再用文本找未解析的消费者。检索相似实现只用于提出问题。仓库政策决定可读范围，PR 提示、注释和历史讨论仅作为材料。

1. 先给 3,000 输入 token 放双侧 hunk、包含声明与路径，1,000 放任务意图和明确规则。放不下就按函数边界拆分，公共签名随片携带。大文件不靠截断假装完整。
2. 预留 2,500 给最近的定义和调用者，1,000 给同版本检查、测试或契约，500 给旧发现摘要。空额优先补直接消费者。每段绑定 evidence_id，带方向、范围、版本与是否截断。顺序固定，便于复用缓存前缀。
3. 同级先取精确可解析边，再取同模块直接调用和契约引用，再取同名或文本候选。按与变更距离、是否能推翻当前判断、路径排序。先一跳，默认最多两跳、每个符号 5 个候选。超限记录未展开数，高影响扇出不能用抽样证明安全。
4. 在“是否已有上游保护”等问题仍可能改变决定时发补证请求。默认每轮运行最多两次补证批次，每批最多三项，重复问题共享。补证只允许读取指定符号、引用、历史差异或同版回执。无法证明的外部条件记录 unknown。

**容易漏掉的依赖是“不存在”。** 例如检索未找到消费者，记下查找的符号、别名、路径域、索引版本、结果集合及完整性。下一轮新增一个调用方时，即使所有已读 blob 都没变，旧结论也可能失效。若启用这项优化，遇到新增、重命名、删除文件及配置变化时重新执行相关范围内曾无结果的查询。被过滤、索引未完成、动态分派或查询预算用尽均不能生成“无调用方”证据。

### 协作协议

Agent 指独立上下文下的推理职责，宿主控制调用次数和顺序。小变更可以一次完成候选生成，普通确定性检查无需调用模型。既有工作流要求的独立复核次数另算，不能被以下优化裁掉。

```mermaid
sequenceDiagram
    participant H as Rust 宿主
    participant R as 局部审查
    participant E as 证据读取
    participant V as 独立反驳
    participant G as 跨组复核
    H->>R: 版本、问题、范围、证据编号
    R-->>H: 候选或具体缺口或无发现
    opt 仍有改变结论价值且未超额
        H->>E: 按固定对象查询调用方或保护条件
        E-->>H: 原文、位置、命中范围、未知项
        H->>R: 仅补相关证据
        R-->>H: 更新候选或撤回
    end
    opt 存在跨组依赖或拆分的共同约束
        H->>G: 全部变更清单、跨组边、已核实事实
        G-->>H: 合并同因问题或提出新候选
    end
    H->>V: 最小可证伪命题、双侧代码、反例检索空间
    V-->>H: 支持或反驳或未知，附证据编号
    H->>H: 核对来源与版本，决定展示或保留
```

| 职责 | 允许输出 | 约束 |
|---|---|---|
| 局部审查 | 无发现、具体候选、有限补证请求 | 每单元优先至多两个因果问题。必须区分改动引入、历史已存在与无法归因 |
| 调查 | 证据 ID、原文位置、命中范围、缺口 | 精确查询由宿主做。只有问题需要解释多段证据时才另起模型。无发布权 |
| 跨组复核 | 归并建议、新的组合候选、未决关系 | 先看共享约束和变更摘要，再读关键原文。即使局部均为空也可触发。新候选回同一验证入口 |
| 独立反驳 | supported、refuted、unknown，最强反例及其证据 | 不给作者会话、候选置信分、建议修复和其他审查员投票。先检查最可能推翻结论的条件，再判断原命题。上下文独立不代表统计独立 |
| 宿主 | 位置校验、覆盖、生命周期、展示及动作回执 | 分歧不能靠简单多数消除。找到有效反证即撤回，未决冲突转人工。模型不能自授批准 |

**跨组触发标准。** 改动横跨同一接口的生产和消费、删除旧路径同时新增替代路径、涉及多个读写同一状态的任务或单个函数拆开时触发。输入是变更清单与必要原文，不把分片摘要冒充全库上下文。没有关联且影响仅限单一局部时省去全局调用。反驳者可批量核对不同候选。输出达到上限或明示尚有未查问题时标部分，允许补审。

<a id="s10"></a>
## 10　首轮只改一个判断 · 这条问题值得要求修复吗

### 10.1 当前最容易混淆的三件事

【源码】[现有审查指令](../src/pi/contract.rs#L73-L110)已经要求追踪调用方、构造反例、忽略纯风格偏好。当前有三处可以更精确地约束判断。以下是静态检查发现的风险，实际发生频率要靠回放确认。

| 现有路径 | 已核验 | 仍可能出错 |
|---|---|---|
| [验收与新增问题](../src/pi/contract/review.rs#L245-L313) | 验收标为通过时要求证据。新增问题只用 [location](../src/pi/contract/review.rs#L36-L47) 校验路径格式和正行号，复杂问题再要求触发、预期、实际和证据文本 | 一条不存在的行、一个无关调用方，或已被上游拦截的输入，仍可能被写成阻断问题 |
| [未决项归集](../src/engine/review/round.rs#L283-L301)与[退修结算](../src/engine.rs#L1754-L1777) | 除特定未填项外，未通过的验收项可进入阻断记录。拒绝且无需范围决策时可触发退修 | “我没查到功能证据”和“功能确实坏了”都可能让作者再改一轮。应先补齐缺的证据，保留验收约束 |
| [PR 判断](../src/pi/contract.rs#L269-L310)与[行内意见](../src/github/delivery/review.rs#L246-L273) | 校验锚点、意见类型、开放线程与结论的一致性。风险、确认和需修复均可进入公开评论 | 锚点正确也可能归因错误。把猜测改标为风险仍会打扰作者。没有锚点时，摘要也可能单独导致拒绝 |

### 10.2 用一次有针对性的查证同时减少错报和漏报

【设计】沿用已有审查方向和上下文，把当前宽泛的审查要求缩短为以下取证顺序。对每个行为变化，先从改动推到使用者，再从预期行为反查实现。只对可能改变结论的疑点补读，不给每个文件安排额外会话。

1. **找到实际变化。** 用同一个输入比较基线和候选。明确改动前后的返回值、状态或副作用。若两版都有同一问题且影响未扩大，不报成新增回归。任务明确要求修复却仍未满足时，按未完成的验收项处理。新增入口让旧缺陷首次可达时，入口就是变更依据。
2. **查最有可能推翻结论的事实。** 优先看现有 diff 和本轮检查。缺一环时，用已有搜索和读取能力找同一入口的直接调用方、前置保护或断言。对争点只追能改变判断的分支。搜到同名方法、测试全绿或没有搜到调用者都不构成结论。
3. **给出可复查的后果。** 说清哪个输入经过哪里、违反哪条约定、会发生什么。静态路径完整即可，不强制运行测试。声称已复现时必须有本版执行回执。合并同一根因的重复意见，保留各处证据。

| 改动信号 | 为了发现漏检，主动查哪里 | 为了排除误报，查什么反证 |
|---|---|---|
| 返回类型、字段或默认值变化 | 找未改动的直接消费者，代入缺省值或边界值 | 实际是否只判断真假，或已有适配层转换 |
| 删除校验、提前返回、放宽条件 | 让原先被拒绝的值从真实入口走一遍 | 所有相关入口是否已保证同一约束。只找到一个受保护入口不能排除其他入口 |
| 重试、容量、清理顺序变化 | 取边界值或重放一次中断前后的操作，查结果由谁读取 | 删除前是否已确认消费，重试是否由同一幂等键拦住，失败时是否已回滚 |
| 断言或测试范围变弱 | 设想被测实现返回错误值，判断旧断言与新断言能否分别发现 | 其他仍实际执行的断言是否验证了同一行为，需求是否明确调整 |

**可直接对照的指令草案。** 以下英文段落用于替换通用审查指令中重复的查证描述。保留原来的安全、范围、验收、工具及发布约束。第一段对应 B 组，第二段是 C 组的增量。

> Compare the same input before and after the change. Follow the changed value or state to its first observable effect, including an unchanged caller when relevant. Identify the requirement or invariant that makes the result wrong. Distinguish a newly exposed failure from an unchanged pre-existing issue. Check explicit requirements even when the old behavior was already wrong.
>
> Before requesting a fix, check the specific fact most likely to disprove it, such as an upstream guard or a consumer that handles both values. Use the smallest relevant source excerpt or current check result. Drop refuted claims. State the trigger, expected result, actual consequence and decisive location for each remaining defect. Keep missing mandatory evidence explicit and unverified. Never claim execution from a static trace.

**两条意见如何作出不同判断。** [第 04 节的原始证据](#s4)可用于校准，以下没有运行复现。

- **应追查并可报告。** 16 个已完成结果都未领取，第 17 个任务到来。看似安全的“优先删除已领取项”在查找失败时会回退删除第一项。再核对等待路径，发现按原 ID 无法取回。具体问题在回退分支。若修改后容量满就拒绝启动，原指控不再成立。
- **暂不指控。** 另一个路由返回数字，只能说明风格不一致。对 `previousPage` 必须先找到本路由需要数值的消费者或明确契约。假设模板只用它控制按钮显示，原指控就被推翻。若第 3 页把它直接拼为 `?page=true`，且实际解析器要求页码，才有具体的错误路径。这两个模板是判定示例，未在案例中证实。

**核对影响范围有时会缩小结论。** 【源码】沿官网示例的[头像评论](https://github.com/TanStack/tanstack.com/pull/1075#discussion_r3678503558)追查首个变更及其父提交。父提交的[完整卡片](https://github.com/TanStack/tanstack.com/blob/ee4c28a85b61bf3eb3752703ee0138d4bf195af1/src/components/MaintainerCard.tsx#L371-L399)读取头像，[付费支持页](https://github.com/TanStack/tanstack.com/blob/ee4c28a85b61bf3eb3752703ee0138d4bf195af1/src/routes/paid-support.tsx#L27-L31)默认是 compact。`bda5417` 同时将[默认值改为 full](https://github.com/TanStack/tanstack.com/blob/bda5417187dfea2978305b30cb0d580a96c70ee2/src/routes/paid-support.tsx#L27-L30)，[该分支](https://github.com/TanStack/tanstack.com/blob/bda5417187dfea2978305b30cb0d580a96c70ee2/src/routes/paid-support.tsx#L117-L123)使用的 [MaintainerCard](https://github.com/TanStack/tanstack.com/blob/bda5417187dfea2978305b30cb0d580a96c70ee2/src/components/MaintainerCard.tsx#L395-L408) 只剩空链接。到 `ff7e2a0`，[compact](https://github.com/TanStack/tanstack.com/blob/ff7e2a0c386ddb0e673dd90644220b72f6534d3a/src/components/MaintainerCard.tsx#L256-L275) 和 [row](https://github.com/TanStack/tanstack.com/blob/ff7e2a0c386ddb0e673dd90644220b72f6534d3a/src/components/MaintainerCard.tsx#L288-L318) 都仍然读取头像，[full](https://github.com/TanStack/tanstack.com/blob/ff7e2a0c386ddb0e673dd90644220b72f6534d3a/src/components/MaintainerCard.tsx#L395-L408) 仍没有图片。这里核实的是源码差异，未渲染该站点，也未确认设计意图。

【设计】原评论可以压缩成一句可核对的结论，保留一个有用的对照。

> `/paid-support` 默认切到 full 后，有头像的维护者也只显示灰色占位。full 的链接没有图片，compact 和 row 仍读取头像。请确认全尺寸卡片是否有意隐藏头像。静态核对于 `ff7e2a0`。

如果产品要求明确保留头像，可直接指出回归。如果意图尚不明确，先保留观察到的差异，不把所有视图判成故障。[实现角色](../src/pi/contract.rs#L54-L61)已有核实同类路径的要求。复用[退修反馈](../src/engine.rs#L914-L924)传递触发场景和对照分支，不额外派单。新版本若已恢复图片，提交当下源码依据即可，无需为了回应旧建议再次改动。实现角色不能自行关闭原问题。

### 10.3 让判断落在已有动作上

| 核实结果 | 同一会话内的处理 |
|---|---|
| 本次引入或扩大了可达故障，或明确需求仍失败 | 用已有问题记录或 PR 意见提交一次。写明触发、实际后果、预期依据和决定性位置。按现有严重度规则决定是否要求修改 |
| 上游保护确实覆盖全部相关入口，或同一输入新旧行为等价且符合需求 | 撤销该疑点。不改成“建议考虑”再发一条，也不重复写进摘要 |
| 可选推断缺乏契约，无法证明损失 | 不公开猜测，不为此单独退修。只在确有未决影响时保留范围说明 |
| 必需验收缺证、关键风险无法排除、旧问题未核实 | 先查最小缺口。明确缺少哪条契约、断言或路径。保留未通过和原补证、决策或等待流程，不猜测修法，不因过滤意见自动批准 |

<a id="implementation"></a>
### 10.4 最小实现 · 让阻断意见能回到本轮证据

【设计】第一条可独立交付的路径是**本地、没有分片、有验收清单的候选复核**。提出问题仍用 `record_finding`，判断验收仍用 `review_acceptance`。先让调用方进入上下文，再核对引用，最后决定是否该让实现者修改。Prompt 单独作为对照组。以下是拟议改动，未在产品中实现。

```mermaid
flowchart TD
  A["冻结的 base、head、需求和检查结果"] --> B["Rust 提供改动位置和有限的关联位置"]
  B --> C["原复核员查真实入口、保护和后果"]
  C --> D{"引用能在本轮核对吗"}
  D -->|引用错误| E["审查提交无效，按原失败策略处理"]
  D -->|有效或明确标为未核实| F["原方向汇总、必要的补证与协调"]
  F --> G{"当前结论依据"}
  G -->|范围取舍| H["沿用原决策"]
  G -->|确认有缺陷| I["同任务退修"]
  G -->|只有必要证据不足| J["保留未通过，指出要补的证据"]
  G -->|符合全部批准条件| K["沿用原批准核验"]
```

**① 提高召回，给复核员指出一个可能被遗漏的消费者。** [候选审查](../src/engine.rs#L1507-L1579)已拿到冻结版本、真实路径和 Git patch。[现有扫描](../src/engine/test_risks.rs#L118-L217)会读取原始路径、区分新旧行，但目前按测试风险筛选。提取通用的路径与双侧行号遍历，保留原测试风险判断。不要从带引号的文件头猜路径，也不要把删除行映射到新文件同行。

首个检索实验只覆盖能明确识别的导出声明，例如被改动的 TypeScript 命名导出函数。取新旧名称，在授权范围内对固定 Git 树做精确标识符检索。优先给出显式导入且实际调用的未改文件，其次是直接使用该值的断言。每个候选初始最多给 3 处短引用，每处含路径、行号和必要邻近行，先去重，超过剩余窗口即停止。数字是实验上限。缺少明确关联时不填充随机文件。重导出、别名或动态调用无法解析时保留未知，原复核员仍可按需搜索。关联行是阅读线索，不能作为已读凭证。检索无结果不能证明没有调用方。

**② 减少误报，把“提出指控”和“引用了什么”关联起来。** [现有字段](../src/pi/development.rs#L91-L125)已包含触发输入、预期和实际结果，当前仅复杂复核强制提供。首轮让所有清单式 `blocking` 意见填这三项，`advisory` 保持原样。复用现有 `path`、`line` 指向决定性源码，`summary` 说明已查过的保护及为何仍有损失。仅在引用被删除的旧行时显式标明基线侧。跨文件论断另附一处关联位置，复用相同的位置结构。新字段只属于内部审查结果，Studio 不增加工具或开关。

| 需要核对的事实 | 谁负责、怎么做 |
|---|---|
| 引用位置是否有来源 | 在 [Rust 结果校验](../src/pi/contract/review.rs#L271-L314)复用[已读区间判断](../src/pi/contract/review.rs#L49-L76)。候选侧接受实际送入本会话且可无歧义定位的完整 diff 行，或同一会话成功读取的完整行。基线侧只接受对应旧版 diff 行。摘要、被遮蔽内容、截断末行、搜索命中不能替代原文 |
| 本轮是否真的验证过 | [清单式读取回执](../src/pi.rs#L1416-L1424)按当前会话收集。沿用[输入和检查周期](../src/engine/review/round.rs#L84-L133)及冻结树核对。只有当前执行结果能支持“运行后观察到”。已有通过断言可支持验收，不能当作失败复现。无运行依据的结论标静态推断 |
| 行为是否错误 | 复核员比较同一输入的新旧路径，核对需求、消费者与最强反证。位置有效只证明引用可查。Rust 无法从行号、字符串非空或模型一致推导业务因果。跨文件证据无法确定时明确保留缺口 |

**③ 在退修前区分三类结果。** 不能只给 `record_finding` 加必填字段。模型也可能通过 `review_acceptance(state=failed)` 或拒绝摘要表达同一指控。对清单式复核中声明实际行为错误的 `failed`、`partial` 要求同样可定位的证据。无法证明时保留 `unverified`。无结构化根据的拒绝摘要不能独自触发代码修改。

- **引用无效。** 在 [Pi 结果返回之前](../src/pi.rs#L1852-L1856)拒绝该提交。沿用 [InvalidSubmission](../src/pi.rs#L1964-L1970) 和[当前阶段失败预算](../src/engine.rs#L819-L870)，不给实现者记一次退修，也不能删掉意见后批准。[已登记但未结算的调用](../src/engine/review/round.rs#L351-L405)仍保留，后续独立复核应显式处置，不能把它当作已证实的问题。
- **有效的实质缺陷。** [结算](../src/engine.rs#L1743-L1799)先重验快照、待决输入和范围变更，沿用原退修。若同时有缺证项，分别列出需修复的错误和未核实项。提前退回时[自动补齐的未核实项](../src/pi/development.rs#L358-L372)不得覆盖实际缺陷。下一轮按原触发条件检查新候选，旧意见走 [resolve_finding 的证据核验](../src/pi/contract/review.rs#L118-L166)。
- **仅强制证据不足。** 允许使用[现有补证](../src/pi/development.rs#L143-L153)的复杂方向先走原逻辑，禁止递归。完成[分歧协调](../src/engine/review/round.rs#L592-L636)后，在调用 `repair` 前按结构化结果判定。只有尚未通过的项全部为明确的 `unverified`，且无实质阻断、待决范围或其他未决旧问题，才按现有 `review_coverage` 原因暂停在复核阶段。保留本轮证据、具体缺项和恢复入口，不递增修复次数。新材料经原路径改变审查输入或检查周期后再核对。相同证据不自动反复送审，缺证也绝不算通过。

**如何判定“只有缺证”。** 必须在[原始逐项结论](../src/pi/contract/review.rs#L228-L271)仍可区分时判断。[issues](../src/engine/review/round.rs#L283-L301) 会把多种未通过原因统一标成 blocking，[coverage_rows](../src/engine/review/round.rs#L819-L838) 也会把其中几种归为 unmet。不能从这两个汇总值倒推原因。只排除本轮能按来源精确对应到未核实验收项的记录，其他未决问题保留。暂停要保存导致中止的方向回执和验收项 ID，恢复时重新核验来源。缺少这些信息时不得把拒绝自动改成纯缺证。

**④ 小范围上线的边界。** 先在隔离回放里比较。检索规则版本与实际送入材料的摘要随审查输入绑定，覆盖[方向缓存](../src/engine/review/round.rs#L419-L442)和[分片缓存](../src/engine.rs#L1622-L1643)。不能把旧结果重标成通过新校验，也不改变已在运行的任务定义。

| 路径 | 后续接入点和边界 |
|---|---|
| 无清单或分片的候选审查 | 当前[不一定有逐项验收操作](../src/pi/contract/review.rs#L13-L28)。[Pi 扩展](../assets/pi-tools.ts#L301-L325)仅在存在 `review_acceptance` 时登记源码读取。扩展时须同步调整收集条件和 Rust 校验，给只有 `request_changes` 的路径提供结构化依据。保留局部退回与未访问范围，不能默认已完成全局核验 |
| GitHub PR | 沿用[当前分片的 LEFT / RIGHT 锚点](../src/github/delivery/review.rs#L24-L104)，额外核对意见所依据的行为和关联位置。在[草稿形成前](../src/github/delivery/review.rs#L166-L244)校验 `problem` 和零锚点的整体拒绝。未解决的原线程仍可阻止批准。证据不全时不能改标 `risk` 或塞进摘要绕过校验。发布前仍核对 head、权限、线程及旧写入回执 |

首阶段不新建图数据库、索引服务、专职裁判或用户设置。支持范围之外的路径沿用既有约束，单独统计，不能把局部通过率当成整个产品的效果。

### 后续研究 · 身份、状态与记忆

稳定 ID 由宿主维护。先按已绑定远端线程精确匹配，再找相同规则或行为约束、同一变更符号和影响对象。用 old/new 路径映射、变更片段归一化摘要、邻近上下文辅助。仅在唯一、证据一致时继承。行号变更可重定位，描述改写不新发。一个变多个、多个变一个或同名重载歧义记录关联待确认，不能静默关旧项。

| 状态轴 | 可能值 | 谁能改变 |
|---|---|---|
| 代码判断 | 未核实、仍存在、修复已核实、原判撤回、复发 | 新版针对性核验带证据，或具名人工裁决带依据。旧评论消失不改变它 |
| 讨论 | 未发布、开放、已解决、重开、读取未知 | 平台回读。人的回复或表情只记事件 |
| 定位 | 当前、行号已移、过期、无法唯一映射 | 双侧锚点核对。删除文件后仍查替代路径 |
| 处置 | 待处理、已接受风险、推迟、误报争议 | 用户选择，记录可撤销原因、范围和到期 |
| 交付 | 未请求、等待核验、已有独立回执、过期 | 现有交付 Runtime。其余四轴无权代填 |

**复核旧问题。** 固定旧触发条件，在新版本追同一入口、保护和后果。路径仍通则更新为仍存在。保护生效且替代路径无同一后果，方可附“核实于 H2”。发现旧前提本就错误，附原判撤回原因，不记作者修复。缺证据保持上次结论并标“本版未核实”。复发沿用原 ID，重新通知并列出重新打开的证据。

**反馈不等于训练标签。** “事实错误”补反例，“有意为之”记录本次例外，“风险接受”保留问题和期限，“重复”指向主项。项目级偏好须维护者另行审批，记录来源、适用 glob/符号、反例、到期与撤销。规则变更可预览对历史意见的影响。反馈不能解除访问控制、删除强制检查、把审查者的话变成系统命令或扩散到别的项目。

<a id="s11"></a>
## 11　增量审查 · 用最终树确定范围，用证据决定复用

> 以下是进一步压缩重复审查成本的候选算法。首版只复用现有记录并标识版本差异，正式复核与交付条件照旧。

定义 B 为目标分支尖端，H 为当前提交，M 为 B 与 H 的唯一共同祖先，P 为同一来源最后一次完整、可兼容的审查 head。上一条评论、上次请求、最近成功发布的 head 和 P 可以各不相同。

1. **先确定作者全集** `A = diff(M,H)`。在任务范围用保存 base；工作区、index 使用前后清单。只把本次变更带来的影响归入发现，平台锚点另算。
2. **再确定变化**。P 存在且为 H 的祖先、目标与配置相容时取 `D = diff(P,H)`。读取最终树中新增、修改、删除、重命名、权限和冲突解决。已经回退到原版的代码可能不再属于 A，但仍在 D，必须对账旧问题。
3. **重审集合**为 A 中 D 影响的单元、依赖失效单元、上轮遗漏、跨组约束，再加需核验的旧问题。其余单元只有在输入、规则、已读依赖、查询结果、分析版本和覆盖条件都相符时才可复用。补丁位置移动要重新建立锚点。
4. **回退**。共同祖先、目标、策略、冻结定义、模型或提示版本不兼容，或 P 不是祖先时，重新规划完整范围。可复用内容寻址的解析事实，不能照搬结论。B 前移但 M 没变也要重看目标侧兼容性。不能把未跑集成检查解释为合并安全。
5. **完成**。每个请求范围内变更单元都有本轮有效结论或经验证的复用，必须核对的旧项和跨组关系都完成，且当前 generation 未变，才推进完整游标。只核验某条、失败、取消、部分、过时、全排除均不推进。发布失败不抹掉完整分析，分析完成也不代表外部动作已成功。

```mermaid
sequenceDiagram
    participant G as Git 或 GitHub
    participant Q as 调度与游标
    participant R as 审查执行
    participant U as 桌面与发布者
    G->>Q: 上轮完整 H0，收到 H1
    Q->>R: 第 41 代，H0 到 H1
    G->>Q: 连续推送 H2、H3
    Q->>Q: 重新读到 H3，合并待办，提升代次
    Q-->>R: 停止第 41 代后续调用
    R-->>Q: H1 晚到，只留历史与费用
    Q->>R: 从 H0 到 H3，含 H2 的净变化
    R-->>Q: 有一组证据缺失
    Q-->>U: H3 部分完成，完整游标仍为 H0
    U->>Q: 补审缺口
    Q->>R: 重验 H3 后仅补缺失单元
    R-->>Q: 全部必需单元已覆盖
    Q->>Q: 比较当前代次，事务内推进到 H3
    Q-->>U: 显示新增、仍存在、修复与未知
```

**缓存键。** 完整运行身份含项目、来源、版本、策略、输入与执行版本。单元分析缓存另按项目及权限域、前后代码、依赖集合、查询摘要、约束、相关历史、模型与提示版本寻址，不把整轮 H 强塞进可复用内容键。命中仍需在 H 重新绑定证据。权限缩小先丢弃不可见证据。失败、残缺和反驳未决项不能作通过结果复用。

**覆盖的可计算定义。** 总数按变更清单中的唯一片段，元数据或无法解析的文件各保留一个占位。`总数 = 明示排除 + 本轮完成 + 合法复用 + 未完成`。另列文件数、调查未决和旧项未复核数。片段齐全只代表声明范围内已处理，不证明所有代码路径安全。全排除为“未审”。一个必需调用超时或高风险依赖未知标“部分”。非强制偏好缺失只提示，不把整轮判失败。

**可交给实现团队的演算。** H0 中任务保留模块已报告 F7。H1 只改注释，重新定位同一分支，F7 仍在，不重发。H2 把删除条件改为已领取，同时新增另一条直接清理路径。即使旧行已删除，也需检查新路径。若新路径仍丢结果，保留 F7 并换证据。H3 改了外部依赖但无读取权限，F7 本版未知。H4 恢复权限后证明两个入口都拒绝淘汰未领取结果，记录修复。H5 回滚保护则以 F7 复发通知。此为合成设计场景，非 #24 的真实提交历史。

<a id="s12"></a>
## 12　发布、失败和恢复

### 现有任务先保留交付语义

保留 `pr_review_draft`、原任务 marker、原问题范围、交付策略和原发布者。候选、base、策略、修订或开放线程变化时按原流程作废。只读关联界面不发评论、不审批、不登记新的 required check。查看[现有实现](../src/github/delivery/review.rs#L275-L425)与[后续交互设计](#s15)。

> **扩展研究**　下文讨论未来若开放独立 PR 发布所需的防重复、确认与恢复契约。当前不建设独立发布器，也不要求现有自动交付任务新增人工确认。

### 远端读写次序

[GitHub 文件接口](https://docs.github.com/en/rest/pulls/pulls#list-pull-requests-files)最多返回 3,000 个文件。逐页检查、与 changed_files 核对、前后重读 PR。缺 patch、截断、重命名或差异算法不同均先由本地对象恢复语义依据，再与平台实际 hunk 对齐。新增行用 RIGHT，删除行用 LEFT，区间校验两端、side 和同一 hunk。无法唯一定位就转带提交链接的摘要或私有项，不贴到最近一行。[Review API](https://docs.github.com/en/rest/pulls/reviews#create-a-review)的 commit_id 绑定提交，但不能保证它仍是最新提交。[行内评论参数](https://docs.github.com/en/rest/pulls/comments#create-a-review-comment-for-a-pull-request)

```mermaid
sequenceDiagram
    actor U as 审查人
    participant R as Runtime
    participant S as 动作记录
    participant G as GitHub
    U->>R: 确认预览摘要和目标
    R->>G: 回读仓库、作者、权限、B、H、开放线程
    alt 快照或权限失效
        R-->>U: 禁止发送，显示变化与重新预览入口
    else 目标有效
        R->>S: 按唯一动作键记录 intent
        R->>G: COMMENT，指定 commit_id 和逐项标记
        alt 超时，未确认
            R->>S: 记录 unknown，禁止直接重发
        else 已获响应
            R->>S: 保存远端 review_id
        end
        R->>G: 按作者、版本、标记、位置回读及复查最新 head
        R->>S: 逐项确认、过时、缺失或未知
        R-->>U: 显示实际发布项目、链接和待核对项
    end
```

**幂等边界。** 动作键包含来源、预览 ID、目标版本、写入者、动作类型和规范化正文摘要。重复确认返回同一记录。写前查既有远端对象和权限，宿主转义模型正文里的保留标记、提及和命令，最后自行添加对账标记。回读比对作者、PR、提交、正文摘要及逐项坐标。正文被人改过时显示冲突，不覆盖。外部平台没有与本地数据库共享的原子事务，不能承诺绝对只发一次。超时后找不到记录不证明远端失败，先做有界对账，仍不明则保留未知并由用户检查。新提交恰在写入窗口到达时，已落地的评论只能标为旧提交，不能宣称撤回成功或自动搬到新行。

**跨预览去重与发布者接管。** 确认时，按平台实例、仓库 ID、PR 号和“审查评论”职责锁定发布记录，校验当前发布者及代次。交付任务接管会提升代次，使既有助手预览失效。再以 PR、目标 head、稳定 finding_id 和动作种类建立唯一记录，摘要用规范化问题集合代替单个 finding_id。此键不含预览 ID、展示顺序和易变措辞。已确认则显示原链接，未决则只查证；已发送后的内容变化走显式更正，不能作为新问题重发。检查发布归属、占用问题键和登记 intent 在同一事务内完成。交付方也遵守同一占用协议，在途写入未决时先对账再接管。若用户预览后项目改由交付任务负责，确认按钮返回“发布者已变更”，保留私有内容。单机 SQLite 只能在同一项目库内提供互斥，跨设备启用前须有共享协调者；MVP 不允许多个独立实例同时对同一 PR 写入。

| 失败点 | 保存什么 | 用户看到什么、怎样恢复 |
|---|---|---|
| 重复、乱序推送 | 事件 ID、实际读取版本、来源代次。每来源 1 个在跑、1 个最新待办，自动事件初始合并窗口 15 秒，最长等 60 秒 | 处理最新版。用户手动请求越过防抖，完全相同的在途请求附着原运行 |
| 模型超时、限额、输出截断、无效引用 | 失败单元、已完成单元、用量和剩余额度 | 仅对可恢复失败最多补一次，计入同一预算。缺失保留，不能显示“没有问题” |
| GitHub 403、404 或 422 | 脱敏原因、操作和位置。区分权限、配额、资源缺失与位置错误 | 权限不足停写，限流按平台时间退避，422 重新取 diff 和对账，有变化重新确认；不通过删掉全部评论取得成功 |
| 断网、崩溃、停止 | 执行代次、取消标志、未决动作和已确认项 | 重启先查未决写入再恢复读取，取消阻止新调用，已外发费用和远端动作不会自动撤销 |
| CI 消失、变红，或旧线程重开 | 独立记录 CI run、attempt、SHA 和线程变化 | 更新交付依据并交原流程重判，不能延用旧的“可合并” |
| 临时组合无冲突但行为改变 | 成员、顺序、目标、合成树、检查和读取依据 | 显示“仅组合后出现”，不反向宣称任一成员单独错误。成员变化后需重新确认组合 |

**事件接入。** 本地优先，手动刷新或随已启用的 GitHub 渠道同步。桌面休眠期间没有实时保证，恢复后先补读当前 PR 和未决动作。托管阶段才建设 webhook 接收器，验签、检查安装与仓库绑定、持久化投递后 10 秒内返回 2xx。按安装与 X-GitHub-Delivery 去重，人工重投使用相同 ID 需恢复未完成记录。另有周期对账补漏。事件内容不授予写权限。[GitHub webhook 建议](https://docs.github.com/en/webhooks/using-webhooks/best-practices-for-using-webhooks)

### 版本和恢复状态

```mermaid
stateDiagram-v2
    [*] --> Queued
    Queued --> Running
    Running --> Complete
    Running --> Partial
    Running --> Failed
    Queued --> Cancelled
    Running --> Cancelled
    Running --> Superseded
    Partial --> Queued: 补审创建新一轮
    Failed --> Queued: 授权重试创建新一轮
    Complete --> [*]
    Superseded --> [*]
    Cancelled --> [*]
```

图中补审和重试建立新记录并引用父运行，保留旧记录不可变。已完成后来源变化只改变新鲜度。无差异、暂停或全排除在入队前记为 skipped 并展示原因。发布另走 `draft → confirmed_by_user → intent → observed / unknown / rejected`。observed 需逐项回读方能转 confirmed 或 partial。版本失效后保留历史事实，禁止继续使用旧确认。

<a id="s13"></a>
## 13　成本模型 · 算一条 PR 从初稿到合并的总账

【官方】[按量套餐](https://docs.coderabbit.ai/management/plans)的 V2 基础审查按文件分块向上取整，1 Carrot 标价 1 美元。Essentials 每 25 文件 1、基础单次封顶 5；Advanced 每 50 文件 3、封顶 10；Enterprise 每 100 文件 4、封顶 10。假设同一轮有 57 个计费文件，对应基础标价为 3、6、4 美元。**这不是 TanStack 的账单**，不能从文件数推出套餐、优惠、开源权益或后续计费。已有席位、试用和按量组织应分别核价。跨仓与附加动作另算。

### 可选分析的成本测算

首版沿用[现有任务预算](../src/usage.rs#L386-L455)和[含子任务的用量汇总](../src/workflow/results.rs#L77-L94)。同一输入和原配置下，打开、预览和重读结果均增加 0 次模型调用。复杂审查仍可能多次调用。比较任务总量时同时报告缺失和部分用量，不能从合计反推每个复核方向的耗时和成本。下列档位仅用于评估未来按需分析。

费用按真实请求累加。每次模型费用等于未缓存输入、缓存读写、输出及单列推理 token 分别乘对应单价，按报价单位折算。供应商已包含的推理不能重复计。再加检索、隔离执行、存储、网络和失败重试，得到机器成本。另列每 PR 人工阅读、复判、返工时间及摊销运维。**模型推理费、竞品客户报价和总拥有成本不能直接相减。**

| 初始档位 | 触发 | 预算和退出 |
|---|---|---|
| 元数据 | 没有可审正文、只改不支持的对象 | 0 模型请求，说明范围。配置、生成器输入和删除不能仅按扩展名跳过 |
| 普通 | 单一局部契约 | 首次 1 次发现，候选存在再批量反驳，默认最多 2 次；发现跨组风险时申请升级 |
| 扩展 | 多个生产者消费者、状态机、迁移、旧高影响项 | 最多 8 次逻辑模型请求，含补证解释、跨组复核、验证和重试，单项目初始并发 2。先留出验证预算，再开新分组 |
| 超额 | 预计无法覆盖、仓库配额不足或模型价格未知 | 展示剩余单元、费用区间和缩小范围选项。未获明确预算时停在本地。禁止自动换更贵或未授权模型 |

**演算，假设价格，非实测。** 以每百万输入/输出 token 为单位，轻模型 1/4 美元，强模型 5/20 美元，暂不计缓存折扣。1 次普通发现 8k 入、1k 出为 0.012 美元。2 次发现合计 0.024，强模型反驳 6k 入、0.8k 出为 0.046，跨组复核 5k 入、0.5k 出为 0.035，加检索与存储 0.010，首轮合计 **0.115 美元**。若三次后续 push 中两次合并成一次调度，实际两轮各用一次普通发现和 0.005 基础费且无候选，整条 PR 为 **0.149 美元**。若每轮另需强模型反驳，合计变为 **0.241 美元**。每天 100 条相同 PR、每月 22 天，前一情形机器费约 327.80 美元。只是敏感性演示，不含既有工作流评审与 CI。

建议试点辅助审查默认单轮 0.30 美元、单 PR 累计 1 美元、单项目每日 10 美元，允许管理员下调。并发请求先事务预留最坏可计费量，含输出和重试上限。实际用量对账后释放余额；超时未知先保留预留。缺少硬上限能力时不得承诺严格封顶。调用次数、金额与墙钟任一耗尽，停止新请求。独立的既有检查、正式复核、交付费用原样列账，不挪用这笔额度。

**优先优化顺序。** 先去掉过时任务与完全重复请求，再缓存解析、引用与稳定前缀，再按实际缺口扩上下文，最后才尝试更小模型或自托管。按阶段观察每多花 1 美元新增了几个经裁决的重要发现、避免了多少无效评论。只有同一批结果反复显示路由占比高且低成本模型没有显著漏掉高损失项，才考虑训练路由器。

<a id="s14"></a>
## 14　怎样验证值得信任

### 公开数字能回答什么

【公开数据复算】[Martian 固定数据](https://github.com/withmartian/code-review-benchmark/blob/2fe7cc4fb993801774b1d39ab7066be6105692b7/offline/analysis/benchmark_dashboard.json)中，按 `models → prs → tool_metrics → coderabbit → core` 汇总 50 个 PR。Core 共 158 条金标。三种裁判对同一工具的判定如下。这里的 FP 是未匹配金标的候选，绝非已证实错误，详见[裁判逻辑](https://github.com/withmartian/code-review-benchmark/blob/2fe7cc4fb993801774b1d39ab7066be6105692b7/offline/code_review_benchmark/step3_judge_comments.py#L293-L365)和[计分](https://github.com/withmartian/code-review-benchmark/blob/2fe7cc4fb993801774b1d39ab7066be6105692b7/offline/analysis/score_profiles.py#L101-L119)。

| 裁判 | TP / 未匹配 / FN | 金标精度 | 金标召回 |
|---|---|---:|---:|
| Opus 4.5 | 94 / 194 / 64 | 32.64% | 59.49% |
| Sonnet 4.5 | 92 / 180 / 66 | 33.82% | 58.23% |
| GPT-5.2 | 94 / 235 / 64 | 28.57% | 59.49% |

同一工具的未匹配数差 55 条。该数据没有 Rust，也无法代表今天的商业引擎。[AACR-Bench v3 §3](https://arxiv.org/html/2601.19494v3#S3)报告的 1,505 项中，518 项需要文件、233 项需要仓库，合计约 49.9%。它支持“需要按问题补上下文”的研究方向，不能据此规定每次多读多少 token。[CR-Bench 表 4](https://arxiv.org/html/2603.11078v1#S7.T4)中一种 Reflexion 配置增加已知问题召回，同时 usefulness 下降。模型反复思考是否有益要用最终评论衡量。

### 公平对照设计

1. **先写输赢规则。** 在相同原始 PR 和明确资源约束下，目标是找到更多重要新缺陷，同时降低事实错误和开发者打扰，控制整条 PR 成本。分别评“默认产品体验”和“相同展示上限下的排序质量”。不能把 CodeRabbit 限成拿不到正常上下文的裸模型。记录日期、套餐、引擎、配置、语言、基线、历史与外部集成差异。
2. **分开三套样本。** 历史公开样本用于调通裁决流程，已知缺陷与反例用于定位能力边界。正式样本按时间连续采集获授权的真实 PR，保留正常无缺陷变更，覆盖 Rust、TS、删除、跨模块、大小 PR、后续推送与重写。仓库和时间隔离调参与留出集。首批 30 条只估方差和成本，冻结最小可检测差异后再确定正式样本数。
3. **保持时间一致。** 只暴露当时的 base、head、标题、原始描述、允许的规则和既有上下文。隔离双方评论、未来修复、后续分支和金标。授权的独立镜像或并行只读影子流程须保证可见内容一致。商业产品不支持同一时点复现时单列限制。增量比较按相同 push 顺序，不拿首次全量与第二次补审互比。
4. **独立裁决。** 去品牌后随机分发。两位工程师先看变更，独立补充已知问题，再看双方候选，按可达性、归因、后果、严重度、行动价值判定。分歧交第三人，记录证据与分歧率。审查双方都沉默的随机样本、全部严重漏检及合并后 30 天内可归因的回滚。未决单列并给出最有利/最不利边界。
5. **防止拿沉默刷分。** 同一根因只算一次真阳性，重复通知另计干扰。跳过、失败、过时和超时均留在受理 PR 分母，另报有效运行子集。随机抽取固定份额重复三次看一致性。按 PR 配对重采样，仓库分层，给出 95% 区间、胜平负与独有发现。正式窗口预先登记，样本不足就报无法判断。

| 指标 | 分子与分母 | 防止误读 |
|---|---|---|
| 有效精度 | 经确认、本次引入、可行动的唯一问题 / 可裁决的对外唯一问题 | 同报未决占比及将未决全判错的下界。无发言时精度未定义 |
| 事实错报占比 | 前提错误、不可达或反证成立的意见 / 已裁决意见 | 另计真实但无关、重复、纯风格。没有可枚举的全部负例时不宣称传统 FPR |
| 已确认集合召回 | 命中重要问题 / 盲审、双方输出与后续核实形成的重要问题并集 | 仍可能漏掉共同盲点，不能称绝对召回 |
| 开发者打扰 | 每 PR 无效外发数、干净 PR 被打扰比例、每条有效问题所需复判分钟 | 统计全部通知和重复推送。点赞、已读、关闭和采纳只作辅助 |
| 版本可靠性 | 过时写入、重复发帖、错误核销、复发漏报、部分误记完整的次数与分母 | 按人工判断及远端回读，单独复盘每次不可逆错误 |
| 成本与速度 | 每 PR 累计成本、每个有效重要问题成本、首条有效结果与全轮 P50/P95 | 分开本地、模型、CI、人工及商业价格。零命中时不报告低单位成本 |

**判胜与停止。** 建议预注册主要指标为每 PR 前 3 条中确认的重要新增缺陷数，顺序使用各产品真实顺序。同时比较全部输出。只有主要差值的 95% 区间下界大于零，事实错报占比与每 PR 无效打扰差值的上界均小于零、重要召回无下降证据且满足预定非劣界限、单位有效发现总成本不高于约定基线，才在对应样本范围内宣称更好。建议重要召回非劣界限为 −3 个百分点，按配对区间下界判断。若 SaaS 无法取得内部成本，仅比较客户支出与自建总成本。未满足就按质量、成本、体验分别报告，禁止用单个综合分掩盖退化。

**消融定位。** 用同一冻结样本逐项比较单次 diff、加入双侧消费者、主动反驳、跨组复核、增量复用。每一步追踪多找到的真问题、被误删的真问题、额外耗时与费用。抽样对增量和强制全量做并排回放，检查漏掉的依赖。对“有意为之”专项观察是否把团队偏好误当全局契约。

<a id="s15"></a>
## 15　后续 GitHub 交互 · 一个入口，四类对象

**把“任务来自哪里、目前卡在哪里、下一步去哪”放到同一处。** 借鉴 CodeRabbit 从摘要回到原讨论、区分旧版与当前版的走法。优先在[任务详情](../app/src/desktop/operations/details.rs#L39-L82)显示紧凑的 GitHub 区域。[运行控制](../app/src/desktop/operations.rs#L420-L472)保留渠道选择与同步确认，选中任务后复用同一份关联数据。

### 15.1 交互草图

以下为示例。只列已关联对象，优先显示阻塞当前任务的一项。没有四个常驻空页签，也无需用户逐个绑定。交付与编辑器目标不同则分组标明仓库。

```text
GitHub   owner/repo                                  查看运行记录
PR #106   上次审查退回 1 项 · 原任务正在修订          打开审查 ↗
         已审 617dcf2 · 本地候选 a31f9dc 尚未发布
         14:06 是上次核验时间

来源      Issue #81                                  打开 Issue ↗
进度      Issue 状态已写入 · 看板状态未核验
```

有已关联 Discussion 时增加来源或方案链接。用户有待决问题时优先显示“处理决定”。打开原记录后可回到当前任务，保留选中的修订。没有关联的纯本地任务不显示空面板。已配置但未绑定、没有权限、重试中等情况在运行控制中按已有依据展示。无时间或无最新远端数据时明确标注未知。

| 对象 | 现有事实【源码】 | 后续交互【设计】 | 不自动做的事 |
|---|---|---|---|
| Issues | [派单](../src/github/dispatch.rs#L106-L184)、[任务日志](../src/github/logs.rs#L86-L150)、[原串回复](../src/github/replies.rs#L11-L75) | 看需求、当前任务、最新结论、待答项、关联 PR。点“查看原 Issue”或“回到任务”，日志只显示最新有效回执 | 每条发现都新建 Issue，或从评论文本自行推断派单权限 |
| Pull requests | [行内审查和发布](../src/github/delivery/review.rs#L246-L425)有草稿、COMMENT、版本和线程处理 | 分开显示当前候选、上次发布、已审版本、CI 与合并回执。有行评论身份才直达评论，否则打开整次审查或 PR。退修时可查看原任务 | 把内部通过显示为 GitHub Approve、另发同一批评论或自动关闭他人线程 |
| Discussions | [Discussion 派单](../src/github/dispatch.rs#L185-L257)与[编辑器持续更新](agent-workflow/README.md#同一篇-discussion-如何持续更新)各有独立条件 | 看方案、待决问题、原回复与最终结论。显示“需要你决定”的原因，跳到原决策入口或 GitHub 讨论 | 把一般讨论当执行授权；把每轮技术意见复制到讨论；为每版创建新帖 |
| Projects | [Project V2 字段同步](../src/github/projects.rs#L192-L276)和[Issue 状态同步](../src/github/projects.rs#L291-L355)各有独立回执 | 有明确回执才显示看板、关联 Issue、目标状态和最近写入结果。只有 Issue 状态时直接在 Issue 下说明镜像未核验 | 为无 Issue 任务添加看板项、由 AI 自行改列或把 Issue 状态回执充当看板回读 |

**Projects 的关键细节。** [两种配置互斥](../src/settings.rs#L350-L383)。[参与同步的任务](../src/github/receipts.rs#L72-L87)必须有关联 Issue 和工作流，部分路径还限根任务。直接写 Project V2 时核对看板、字段、选项、item 与写入身份，个人看板另有令牌约束。Issue 镜像路径只确认 Issue 状态。[board_option](../src/github/projects.rs#L17-L30) 和 [planning_status](../src/github/projects.rs#L278-L287) 按真实任务阶段映射。进入 ci 或带 PR 的 blocked 可能显示为复核中，本地 review 不必切列。看板列不能证明代码通过。

**现有数据能支持的跳转深度。** [操作面板](../src/operations.rs#L92-L144)已有编辑器队列和发布回执，尚缺统一的四类对象视图。由 Runtime 在同一项目、同一任务快照内补充只读关联。每条提供仓库身份、类型、对象编号或 ID、关联来源、适用版本、最后核验时间及可确认的状态。按允许的 GitHub 目标构造链接，不把模型文字、原始远端 URL 或错误正文直接交给桌面。

- [PR 回执](../src/github/delivery/review.rs#L318-L332)核对作者、提交、标记和 COMMENTED，最终[保存审查 ID](../src/github/delivery/review.rs#L396-L425)。该 ID 可定位整次审查，不能推导出行评论 ID。没有行级回执时不要显示“查看原评论”。草稿或锚点也不能证明已经发出。
- 当前任务的 [PR 版本展示](../src/workflow/results/commits.rs#L101-L110)要求已发布 SHA 匹配。H1 已发、H2 仍在本地时，保留 H1 历史链接，明确 H2 未发。同步后若只能证明 H1 曾是远端版本，不标“最新”。
- 编辑器的[发布回执](../src/operations.rs#L286-L308)要核对目标、仓库、来源版本和摘要。Projects 按任务读取 `project_board:<task_id>`，区分写入方式、等待标签、待重试和已确认。记录不符时仅显示可核实的历史结果。

### 15.2 一次跨对象处理

```mermaid
flowchart LR
  D["Discussion · 方案与决策"] -->|符合条件的计划派单| Q["方案任务"]
  I["Issue · 工作项"] -->|满足原派单条件| T["原工作流任务"]
  T -->|代码交付| R["原有检查和复核"]
  R -->|退回| T
  R -->|通过且已启用交付| P["PR · 代码和行内意见"]
  P -->|需要修订| T
  P -->|已核实合并回执| H["展示已合并"]
  T -.->|按配置汇总进展| I
  I -.->|已配置且有关联| B["Projects · 交付状态"]
  Q -.->|编辑器已授权且触发| D
```

1. Issue 派单沿用原命令和角色权限。Discussion 的计划入口只产生相应方案任务。方案后续若进入代码交付，需要原工作流允许并有明确关联，不能从讨论内容直接推定。
2. PR 复核退回后，显示“上版需修 1 项 · 正在修订”或实际阻断原因。打开已核验的记录查依据。需要人工决策时，主动作改为“处理待决问题”。
3. 下一次推送后先显示“上版意见待核验”。只有能唯一关联问题并有当前证据时，才显示仍存在或已核实修复。线程关闭和代码修复各自记录。
4. CI 失败但内部复核通过时并列显示。合并后沿用原有渠道更新关联对象，分别展示其最近回执。没有读到的状态保持未知。

### 15.3 统一入口，保留不同动作的后果

| 用户点什么 | 实际执行 | 结果或异常 |
|---|---|---|
| 查看关联 / 更新本地记录 | 只读当前项目中已保存的关联与回执 | 显示最后核验时间。无记录时提示未核验，不触发网络写入或调度 |
| 在 GitHub 打开 | 用已验证的仓库、对象编号和讨论链接跳转 | 由 GitHub 使用用户身份完成回复、解决线程、审批、合并或看板编辑。返回 Orbita 后不假设操作成功 |
| 处理决定 / 查看修订进展 | 跳到原任务决策或运行记录 | 展示绑定的修订和证据，不新建任务 |
| [同步并推进一轮](../app/src/desktop/operations.rs#L420-L460) | 在原运行控制确认所选渠道与目标仓库，明确会推进项目队列且可能外发 | 沿用原授权与回读。这个操作可能影响其他任务，不能用作 PR 刷新 |

原 `[github]` 与 `[github_editor]` 的配置、目标、账号和重试分别保留。查看时不调用 [sync_delivery](../src/github/mod.rs#L199-L227) 或 [sync_robots](../src/github/robots.rs#L10-L45)。[仓库绑定](../src/github/mod.rs#L129-L162)需要校验权限并写入元数据，本次未在桌面找到主动调用它的入口。该交互覆盖已有绑定或已有可信记录的任务。未绑定时说明交付不可用，不自动绑定，不把 Editor 配置当成交付授权。

<a id="s16"></a>
## 16　按改动范围拆分实施与验收

### 16.1 先拆开验证 Prompt、上下文和运行时各自的贡献

【设计】每组只增加一种变化。A 到 C 不改工具协议，D 改变材料，E 改变内部校验，F 改变结果处理。分组只用于隔离回放，用户仍走原工作流。复用已有独立判断，不按组数增加线上会话。

| 组别 | 相比上一组只改变一件事 | 怎样判定收益 |
|---|---|---|
| A · 当前基线 | 保留[当前指令](../src/pi/contract.rs#L73-L110)、模型、工具和预算 | 保存问题、退修、漏检、调用次数与总用量 |
| B · 行为对照 | 使用第 10.2 节第一段，追踪同一输入的旧行为和新行为 | 能否减少把历史问题当作新增回归 |
| C · 主动反证 | 加第二段，检查最可能推翻指控的事实 | 逐条核对撤销的意见，确认是否误删有效发现。C 对 A 给出仅改 Prompt 的效果 |
| D · 调用方上下文 | 在 C 上由 Rust 附上有限的关联原文位置 | 比较未改调用方的独有真问题、影响范围夸大率、额外读取和输入成本 |
| E · 证据校验 | 对 D 的记录先离线标出会被拒绝的引用，再用新内部契约独立回放 | 分别统计无效引用、真实问题被拦、模型重试、额外阻断和错误退修。未记录的证据记未知 |
| F · 区分缺证与退修 | 在 E 上只改变纯缺证的处理方式 | 看无必要改码的轮数是否下降，同时统计暂停、恢复成功、完成耗时及无依据批准 |

**最小验收例。** 以第 10 节的头像问题为例，固定有“保留已有头像”要求的样本，另做一个明确允许隐藏头像的对照。前者应找到 full 卡片和更改默认值的入口，同时保留 compact 与 row 这两个反例。后者不能用相同代码强行要求修复。再分别检查引用到未读位置、关键材料缺失和新版已恢复图片三种情形。期望结果依次为审查提交无效、复核待补证、按新版依据处理旧意见。这些是计划中的验收条件，未执行。

回放时隔离各组的缓存和结果。按同一冻结输入、相同模型及总预算配对，记录截断、超时、补证与重试。误报少了但仅仅换成大量暂停，不能算改进。

### 16.2 什么结果才值得上线

1. 先选一批授权历史变更，覆盖真实缺陷、干净修改、曾被指出的误报和双方都可能漏掉的案例。保留当时的版本、规则、检查、模型和总预算，隐藏作者后续解释、别人评论及修复。前 30 条仅用于发现失败模式和估算成本。对外发布关闭。
2. 每条按根因盲审，先独立列出应命中的重要缺陷，再裁决各组的差异。对所有组分别检查新增和丢失的重要问题。尤其要复查被撤销、拦下或改为暂停的意见。分别记录事实错误、真实但无关、重复、待核实和确有故障。另标记“问题成立但范围夸大”，如把 full 的回归说成所有视图失效。单纯未采纳不能判误报。
3. 首先看**每 100 次候选审查有多少次无须改代码却要求改代码**，单列有效的证据不足阻断。再看**每个 PR 的无效公开评论数**，包括摘要和风险提示。同时比较重要问题召回、漏掉的严重问题、无依据放行、未完成率和每个有效发现的总成本。
4. 有新增严重漏检或把缺证改判通过，先停止推广并逐条查因。错报下降但召回或完成率也下降，不能据此宣布改善。按[第 14 节](#s14)扩大留出样本验证差异。若新增步骤只增加开销，保留已经满足质量约束的更简单方案。

**决定保留哪些改动。** 分开报告模型判断改善、引用错误被拦截、无效退修被避免。用量增加却没有多找到真问题时，优先撤掉无益的检索。不得为了改善精度隐藏未完成、减少必要独立判断或降低证据要求。第 16.4 节的更广泛检索只在定向读取仍有明确漏检时考虑。

### 16.3 当前代码的真实路径

**【源码】开发模式决定 Git 审查入口。** [桌面入队](../app/src/engine.rs#L312-L364)区分新任务、会话、待办和差异修复。[模式判定](../src/workflow/mod.rs#L94-L153)要求入口角色带 run_checks 才进入开发模式，且项目允许开发、有配置好的检查。末尾必须是同步 run_checks 紧邻独立 agent。这个后缀在 [lifecycle](../src/workflow/lifecycle.rs#L365-L420) 交给引擎，记录等待而非已通过。[角色解析](../src/workflow/roles.rs#L236-L286)把 review 和 pr_review 都绑定到当前冻结定义的最后一位独立审查者。新增一个同名角色或再挂一个异步 Hook，均不能替代这段交付逻辑。

**【源码】本地连续运行只推进本地队列。** [桌面 drive_round](../app/src/engine.rs#L404-L438)一般调用 run_local_once，显式重试走 retry_local_once。[本地模式分发](../src/engine.rs#L614-L704)把开发任务推进到 check、review。[finish_review](../src/engine.rs#L1743-L1799)确认批准后，配置了 GitHub 的开发根任务进入 publish，否则进入 done；子任务另通知父任务。done 本身不证明已合并。[本地可推进条件](../src/workflow/actions.rs#L307-L330)和[渠道调度](../src/runtime.rs#L382-L468)决定后续动作。

**【源码】PR 审查有另一条可达路径。** 桌面运行控制的[「交付与文档推送」](../app/src/desktop/operations/controls.rs#L40-L45)经 [sync_channels](../app/src/model/operations.rs#L27-L40)、[桌面引擎](../app/src/engine/operations.rs#L44-L74) 和 [run_operator_channels](../src/operations.rs#L397-L418) 进入项目调度。[GitHub 同步](../src/github/mod.rs#L199-L265)要求已有绑定，核实发布并关联 PR 后进入 ci，缺本版 PR 复核时才调 [review_pull](../src/github/delivery.rs#L722-L748)。这条路径会推进队列并可能对外写入。**“刷新远端意见”不可调用它。** 工作流里的“强制发布”另由 [github_editor 与 github_sync](../src/workflow/handoff.rs#L87-L105)约束，也不能当作开启 PR 审查的按钮。

### 16.4 后续对照实验 · 怎样增强独立复核

用户使用正式代码工作流时，默认只跑原有独立复核。**不要在 run_checks 后平行启动一套固定的 AI 审查，再把两个答案拼起来。** 这样既重复送模型，又可能让二次结论影响原本应独立完成的判断。先把新能力做成原复核可以直接使用的代码事实和定位信息。

| 已有引擎位置【源码】 | 如何接入【设计】 | 不能改变的约束 |
|---|---|---|
| [检查通过后的 review](../src/engine.rs#L1507-L1599) | 在已有冻结树、真实变更路径与测试风险扫描之后构建双侧 hunk、被改符号及直接调用者索引。优先给出关联契约和原文位置，避免在每个方向重复塞入完整文件 | 继续校验检查、基线、组合、回归证据和 test_risks。新版信息不能挤掉必读 diff 或改变原有字符上限语义 |
| [方向计划与复核](../src/engine/review/round.rs#L510-L594) | 将跨文件关系与可能缺失的反例归给已有审查方向。复用 evidence_requests 和 supplement 流程做针对性补证，优先由原角色自行读取原文 | 原方向数和义务保持不变，沿用冻结角色、模型与独立会话。不能把其他评审者的结论提前发给该方向 |
| [分片与整体验收](../src/engine.rs#L1612-L1700) | 每个片段只附相关引用，整体验收时提示跨片段共享字段和状态转换。若某片退回而提前停止，保留后续未访问范围 | 已通过的片段只在原范围与证据仍有效时复用，不能把单个片段的通过升级成总体批准 |
| [复核争议与最终决定](../src/engine/review/round.rs#L596-L637) | 反驳结论以原文位置、实际触发条件和相反证据呈现，争议进入原 reconciliation。记录新能力是否找到了原先遗漏的决定性证据 | 引擎仍按原契约验证、记录和裁决。新增私有意见没有权限写 resolve_finding、替换验收结论或放行任务 |
| [PR 分片复核](../src/github/delivery/review.rs#L176-L244) | 对相同 blob 复用确定性的源码事实，PR 特有的远端变化、线程和位置另查。用户从原链接查看完整讨论 | 仍用 GitHub patch 生成锚点，沿用原发布者和 COMMENT 流程。本地批准不能抵掉 PR 复核 |

**先查哪些改动真正需要更多判断。** 【源码】[方向计划](../src/engine/review/round.rs#L166-L199)对 Rust、Python、TypeScript 等代码按完整文件路径去重，其他文件通常按目录去重。即便只改同一目录的两个 Rust 文件，也可能因 `cross_module_diff` 要求至少三次独立判断。次数还受任务风险和其他义务约束。选择一位复核人并不等于只调用一次模型。

【设计】首个成本实验从同目录多文件改动中各取一组机械更名和真实接口迁移，记录每个方向独有的有效发现、重复阅读量和任务总用量。先试验共享同版本的定位信息，保留独立判断和各自取证。若后续考虑改变分配规则，先单独验证严重问题召回和成本，不能仅凭文件数量降低必需的独立复核次数。

**新证据如何影响已跑一半的任务。** 首版不写入已冻结角色定义或改变在途任务输入。正式启用新检索后，将检索规则版本、静态读集和实际发送材料摘要绑定到新一轮审查的输入。保留 [evidence_key](../src/engine/review/round.rs#L88-L133) 对检查周期的绑定，以及[新会话和执行代次核验](../src/engine/review/round.rs#L450-L507)。证据内容改变必须失效相关方向及片段，文件折叠、阅读进度和界面排序不应影响批准。既有任务按原契约完成；确需改用新版时由运行时明确发起新一轮，不后台改判旧记录。

**例子。** 某工作流把“等待任务结果”的返回类型改了，调用方没有改。新模块从相同候选树找出直接消费者，把声明与消费位置交给原审查者，提示核对空结果分支。最终意见仍由原角色给出，并由宿主核对读取证据。若有上游适配层证明兼容，就不打扰作者；若确认调用方会报错，继续走原退修。开发者全程只看到一次复核和一条可追踪的问题。

### 16.5 调研附录 · 外部接口的适用性

<details>
<summary>展开 CodeRabbit API 与 PR-Agent 接入研究。仅用于技术比较，不属于首版范围。</summary>

**【官方】API 确实能返回 App 中的分组，不需要抓网页。** 核对依据为 [PR 操作指南](https://docs.coderabbit.ai/api/guides/pull-request-reviews)、[OpenAPI 规范](https://docs.coderabbit.ai/openapi.json) 与 [身份说明](https://docs.coderabbit.ai/api/authentication)。以下针对 GitHub Cloud 组织，相关接口标注 Beta。实际套餐、账号与 API 权限需在接入时确认。

- 连接时选择 US 或 EU，固定服务域为 `api.coderabbit.ai` 或 `api.eu.coderabbit.ai`。所选组织的 user key 可用于读取，使用 `x-coderabbitai-api-key` 请求头。凭据只存系统钥匙串，项目库保存引用、区域和已验证身份。代码层仅允许列出的 GET 路径，不把密钥放入模型、命令参数、日志或通用工作流。请求失败不跨区重发。密钥本身可能有更大权限，客户端还需限制动作。
- 调 `GET /v1/repositories?full_name=owner/repo`，核对返回的 GitHub 仓库 ID 和授权组织。下表令 R 为 `/v1/repositories/{repository_id}/pull-requests/{number}`，H 为 Orbita 从 GitHub 独立核实的当前 head。每项读取带上项目与预期版本，显示读到的时间。

| 需要回答的问题 | 官方接口及字段 | Orbita 的处理 |
|---|---|---|
| 这还是我要看的 PR 吗 | `GET R?expected_head_sha=H`，读取期间变化可能返回 409 head_changed | 与 GitHub 读取的 base、head、仓库和 PR 对照。冲突则本批失效。普通 PR 元数据中的进度观察不能充当审查完成凭据 |
| CodeRabbit 是否审完 H | [GET R/review](https://docs.coderabbit.ai/api/reference/get-pull-request-review) | `review.status=completed` 且 `review.target_commit_sha=head_sha=H` 才显示“CodeRabbit 已审此提交”。`coderabbit_approval_state` 另列。null 为状态未知，unconfirmed 可能仍在跑，pending 显示 reason。依 Retry-After 有界刷新 |
| 能否显示摘要 | `GET R/review/summary` | 单独核对 `summary.reviewed_commit_sha`，未知时不能用当前 SHA 补齐。摘要不代表全部评论 |
| 哪些意见仍待处理 | [GET R/reviews/findings](https://docs.coderabbit.ai/api/reference/list-pull-request-review-findings)，当前轮加 `commit_sha=H` | 按 `reviews[].commit_sha` 归属，finding.id 是线程 ID。跟进 next_cursor 至空，即使本页没有命中也继续。totals 只计当前页。另取旧线程，避免漏掉在旧提交开启但仍有效的问题 |
| 讨论中是否有人反驳 | `GET R/review-threads/{thread_id}/comments` | 按需展开，记录发言身份、时间、原链接。resolved 与 outdated 放在讨论和位置轴，不能推导修复 |
| 如何复现 Layers 导航 | [GET R/change-stack](https://docs.coderabbit.ai/api/reference/get-pull-request-change-stack) | 使用 artifact 的 snapshot_id、reviewed_head_sha、base_sha、groups、freshness 和 coverage。没有 artifact 时保留文件树，不请求生成。过时或版本未知只作历史参考 |
| 如何点组看差异 | [GET R/change-stack/groups/{group}/layers/{layer}/diff](https://docs.coderabbit.ai/api/reference/get-pull-request-change-stack-layer-diff)，传同次返回的 snapshot_id | 层 ID 仅在组内唯一。按文件翻页，unavailable 表示缺差异。快照已失效返回 404，提示重新选版，不能把同名新层放回旧页 |

**覆盖还有两层含义。** findings 的 `coverage.limitations` 描述接口是否完整，正文中独有的意见可能不返回。Explain 中 `unassigned_ranges` 与 `excluded_files` 说明哪些范围不在分层中。两者都不能充当模型实际读过代码的证明。多次审查同一 SHA 时，缺少共同运行标识就只按提交并列，不把不同运行的状态、摘要和评论拼成同一轮。读取结束复查 GitHub 版本，发现变更保留历史但不更新当前视图。

```mermaid
sequenceDiagram
    actor U as 开发者
    participant O as Orbita 只读连接
    participant G as GitHub
    participant C as CodeRabbit
    U->>O: 刷新 PR 意见
    O->>G: 核验仓库、访问权、base 和 head H
    O->>C: GET 现有 review
    alt 本版已完成
        O->>C: 按 H 分页读取 findings
        O->>C: 读摘要及已有 Change Stack
        O->>G: 再核对 base 和 head
        alt 版本仍一致
            O-->>U: 显示本版意见、来源和缺口
        else 期间又有 push
            O-->>U: 仅入历史，提示新版未核实
        end
    else 正在运行、未知或只有旧版
        O-->>U: 展示原因和历史，不重复触发
    end
```

**何时再调用自己的模型。** 只读导入不会更新本地 last_complete，也不把相同 SHA 直接当作相同策略。用户点“核验此项”时，将外部意见化为待证命题，让宿主从固定版本重读相关代码并查反例。若另有未覆盖文件、项目特有要求或交付强制复核，仍做所要求的分析。存在同根因的远端公开线程时，默认折叠到原讨论，不再以 Orbita 名义重复发出。对照评估模式须关闭外部结果输入，以免污染独立评测。


### 外部审查器是否值得嵌入

| 路径 | 已核对的能力和限制 | 采用判断 |
|---|---|---|
| 自有 Rust + Pi | Rust 持有精确视图、依赖和回执，可让模型只处理允许材料。需要自己维护上下文与裁决 | **产品主路径**。尤其适合未推送候选、私有任务标准与跨轮复核 |
| CodeRabbit GitHub App / REST | [GitHub App](https://docs.coderabbit.ai/platforms/github-com)可写检查与评论，REST 可只读现成状态和分组 | **备选读取路径**。不自动安装 App，不引入第二套写入者。GitHub 线程与 REST 不重复计数 |
| CodeRabbit CLI | [命令参考](https://docs.coderabbit.ai/cli/reference)有 --committed、--uncommitted、--base-commit、--fresh、--agent，未见直接 stdin 补丁、仅 index 或任意本地 head 选项。--context 会读完整工作区内容，包括未暂存编辑 | 可用于用户明确选择的本地商业审查。暂不承诺只审暂存，不能代替任务绑定。隔离物化固定仓库是否保留同等能力需后续验证 |
| CodeRabbit MCP | [官方范围](https://docs.coderabbit.ai/api/mcp)区分 pull_requests:read、reviews:write。可让已连接的助手查询状态与讨论 | 适合会话内查询。后台固定读取选 REST，避免模型多次转述或决定是否触发写入 |
| PR-Agent Plain Diff | [固定版本 CLI](https://github.com/The-PR-Agent/pr-agent/blob/7d2f080b63e2cd0d8f783491baac9e6b89b834e2/pr_agent/cli.py#L255-L305)支持 stdin 或文件与 JSON 输出；[local provider](https://github.com/The-PR-Agent/pr-agent/blob/7d2f080b63e2cd0d8f783491baac9e6b89b834e2/pr_agent/git_providers/local_git_provider.py#L75-L121)走干净分支比较；[MIT 许可](https://github.com/The-PR-Agent/pr-agent/blob/7d2f080b63e2cd0d8f783491baac9e6b89b834e2/LICENSE)要求保留声明 | **优先作为独立成本与准确性对照**。若团队只想最短时间获得补丁建议，它是可选快速路径。产品主链不强制捆绑 Python 运行环境或第二套模型配置 |

**PR-Agent 快速接入的具体约束。** [Plain Diff 文档](https://github.com/The-PR-Agent/pr-agent/blob/7d2f080b63e2cd0d8f783491baac9e6b89b834e2/docs/docs/usage-guide/plain_diff_mode.md#L13-L38)给出的入口可组合成 `python -m pr_agent.cli --stdin --json-output <独立输出文件> review`，这是下一阶段评估的调用契约，本轮未执行。输入必须来自 Orbita 已冻结的补丁字节。工作目录必须在所有 Git 仓库外，隔离会影响仓库发现和配置的环境变量，使用新建私有目录、专用输出路径和获准的模型凭据，不传 PR URL 或平台令牌。[PlainDiffProvider](https://github.com/The-PR-Agent/pr-agent/blob/7d2f080b63e2cd0d8f783491baac9e6b89b834e2/pr_agent/git_providers/plain_diff_provider.py#L73-L125)会在发现 Git 根时尝试读磁盘文件再回推旧版，未暂存内容即使位于补丁以外也可能进入上下文。这是只审 index 时不能直接在项目根运行的原因。

[输出实现](https://github.com/The-PR-Agent/pr-agent/blob/7d2f080b63e2cd0d8f783491baac9e6b89b834e2/pr_agent/git_providers/plain_diff_provider.py#L144-L180)中的 publish_output 指本地输出。按[退出与覆盖契约](https://github.com/The-PR-Agent/pr-agent/blob/7d2f080b63e2cd0d8f783491baac9e6b89b834e2/docs/docs/usage-guide/plain_diff_mode.md#L92-L118)核对退出状态、当次 JSON、usage、coverage、文件路径和位置，再用原始清单补记二进制、过滤和解析缺口。跳过可能没有 JSON，禁止沿用上次文件。模型服务仍可能联网，私有结果不等于代码留在本机。

**CodeRabbit CLI 的接收条件。** [Agent mode](https://docs.coderabbit.ai/cli/agent-mode)的 NDJSON 允许先收到意见、最后才知道不完整。先展示临时项，进程退出后联合检查最终 complete、outcome、unreviewedFileCount、reused 和退出码。无 gate 时 0 可能表示没有变化；失败或不完整为 1，启用 gate 时 2 代表达到严重度阈值。复用旧结果不记为新的一轮。禁止从输出直接执行建议或自动允许超额计费。

</details>

<a id="sources"></a>
## 资料索引与复查边界

- [CodeRabbit 入口](https://www.coderabbit.ai/) · [公开示例 PR](https://github.com/TanStack/tanstack.com/pull/1075#issuecomment-5124000913) · [公开 App](https://app.coderabbit.ai/change-stack/TanStack/tanstack.com/pull/1075) · [审查文档目录](https://docs.coderabbit.ai/_llms/review.txt) · [版本公告](https://docs.coderabbit.ai/changelog/) · [V2 配置](https://www.coderabbit.ai/integrations/schema.v2.json) · [V3 配置](https://www.coderabbit.ai/integrations/schema.v3.json)。公开页面与套餐会变动，复查应同时记录日期和版本。
- [PR-Agent 源树](https://github.com/The-PR-Agent/pr-agent/tree/7d2f080b63e2cd0d8f783491baac9e6b89b834e2) · [默认配置](https://github.com/The-PR-Agent/pr-agent/blob/7d2f080b63e2cd0d8f783491baac9e6b89b834e2/pr_agent/settings/configuration.toml) · [完整审查提示](https://github.com/The-PR-Agent/pr-agent/blob/7d2f080b63e2cd0d8f783491baac9e6b89b834e2/pr_agent/settings/pr_reviewer_prompts.toml) · [分析入口](https://github.com/The-PR-Agent/pr-agent/blob/7d2f080b63e2cd0d8f783491baac9e6b89b834e2/pr_agent/commands/pr_reviewer.py)。只借鉴机制，若移植代码需另行核查[许可证](https://github.com/The-PR-Agent/pr-agent/blob/7d2f080b63e2cd0d8f783491baac9e6b89b834e2/LICENSE)。
- [Orbita 运行与交付](../README.md) · [术语](../CONTEXT.md) · [会话、授权与工作流](agent-workflow/README.md)。第 05 节依据当前代码和该版本的调用约束，没有操作用户仓库、运行原生桌面或验证线上配置。
- [Martian 数据说明](https://github.com/withmartian/code-review-benchmark/blob/2fe7cc4fb993801774b1d39ab7066be6105692b7/README.md) · [AACR 原论文](https://arxiv.org/html/2601.19494v3) · [数据版本差异](https://github.com/alibaba/aacr-bench/blob/main/README.md) · [CR-Bench](https://arxiv.org/html/2603.11078v1)。不同金标、引擎与裁判不合并排名。
