# orbita 用了多少 SQLite，哪些状态可以只用文件？

**保留 SQLite 的事务和恢复能力，减少不必要的表和重复查询。** 新建普通聊天库和共享 Telegram 收件箱各用 4 张表，新建项目库用 13 张。Pi 的 JSONL 负责续接模型上下文。Loop 单独记录跨线程消息、执行状态与回执。若要完全改用文件，需要自行保证并发提交、去重、顺序和恢复。只导出 `events` 会漏掉决定下一步动作的状态。

核心库和桌面端的 `cargo tree -i libsqlite3-sys` 都只经过 `orbita → rusqlite`。移除这条依赖还要改写直接使用 SQL 的业务代码、[Pi 扩展](../assets/pi-tools.ts#L5)及[桌面端只读任务加载](../app/src/engine/review/task.rs#L80)。这里讨论的是 Loop 的存储依赖，第三方软件包内部的可选功能不在范围内。

## 精简前后实测

在重构工作树 `c54c7d80` 和首次精简数据库结构后的版本上，使用临时 HOME、Pi 1.12.0、[真实 Rust 测试入口](../tests/workflow_pi.rs#L23)和[本地模拟提供商](../tests/fixtures/workflow-pi/provider.py#L55)重复相同场景。每组启动三次进程、处理 48 次请求，覆盖续聊、部分回答、委派、同步等待、异步协作和独立审核。下表记录主库大小，排除会话文件和 WAL。聊天场景依次累积，文件大小可能随运行内容和分页分配略有变化。

| 检查点 | 修改前 | 修改后 | 修改后有记录的表 |
|---|---:|---:|---|
| 单独用 `Store::open` 新建空项目库 | 252 KiB | 236 KiB | 无 |
| 同一目录两个普通会话 | 260 KiB | 72 KiB | `events`、`metadata` |
| 重启、保存计划，待答问题只回答一部分 | 268 KiB | 80 KiB | 同上 |
| 恢复回答、委派普通助手、交接工作流后的聊天库 | 308 KiB | 120 KiB | 另有 `tasks` |
| 同目录两个工作流共用的项目库 | 444 KiB | 420–428 KiB | `tasks`、`runs`、`events`、`metadata`、`work_nodes`、`work_messages`、`work_records` |

**兼容方向。** 另用修改前的 Rust 程序运行前两轮，再切换为新版。旧聊天库保持 15 表、26 个显式索引，部分回答可恢复，后续委派与两条工作流均完成。两版程序都能读取旧项目库中的原始事件和元数据。新版没有替旧库删表、补索引或迁移数据。旧版 `Store::open` 要求有 15 张表，实测它拒绝打开新版创建的 4 表聊天库和 13 表项目库。需要切回旧版时应使用该版本能识别的备份。

在 Node.js 22.22.3 中拦截 `node:sqlite`、`sqlite`、`sqlite3` 和 `better-sqlite3` 的模块加载。对照用例确认 `import` 和 `require` 都会失败。再开两个独立 Pi CLI 进程指定同一 `--session` 文件，第二次请求包含第一次的用户输入。两次均未触发拦截，临时目录内未见 SQLite 文件。这个试验只覆盖 Pi 续聊。

## 当前成本在哪里

[应用入口](../app/src/chat.rs#L101)调用 [Chat::open](../src/workflow/chat.rs#L463)，按规范化目录的摘要打开 `chats/<摘要>/state.sqlite3`，每个线程另有 [Pi 会话文件](../src/workflow/chat/driver.rs#L42)。普通根会话无需任务，独立委派才创建任务。消息历史来自 [events，线程与收件箱来自 metadata](../src/workflow/chat.rs#L420)。

SQLite [随程序编译](../Cargo.toml#L18)，无需数据库服务。[Store](../src/store.rs#L679) 每次读写都打开连接，读用延迟事务，写用 `BEGIN IMMEDIATE`。在同一台机器上交替运行新旧调试构建，每版 4 轮，每轮用 21 个新临时目录建项目库。对各轮中位数再取中位数，首次建库由 2.47 ms 降至 2.33 ms，重开由 0.66 ms 增至 0.73 ms。测试没有计入模型请求时间。

**建库范围。** [初始化入口](../src/store.rs#L982)复用[共享表](../src/schema.sql)。聊天和[共享机器人](../src/telegram/gateway.rs#L42)只建 `tasks`、`runs`、`events`、`metadata` 和 5 个显式索引。聊天未委派时 `tasks` 可以为空，开启令牌预算后仍会[联查运行状态](../src/usage.rs#L314)，因此保留 `runs` 和[用量索引](../src/usage.rs#L455)。机器人投递被拒绝时会[记录事件](../src/telegram.rs#L890)。两者共用结构，避免维护第三套建库逻辑。

项目再建[工作流和渠道专用表及索引](../src/store/project.sql)，合计 13 张表、25 个显式索引。新库省去 `inbound`、`work_node_deps`、对应的反向索引和无人读取的 `issue_log_initialized` 标记。[回滚测试](../src/store.rs#L3884)改用真实元数据写入。分支依赖仍[写入任务的 `data.depends_on`](../src/store/subtasks.rs#L293)。[兼容测试](../src/store.rs#L3635)覆盖旧表留存、缺少关键表时拒绝打开，以及阻止将收件箱当作项目库打开。

**第一轮 SQL 精简。** 从 Cargo 编译依赖列出的 189 个核心 Rust 文件中排除测试，在字符串中查找 `FROM`、`JOIN`、`INTO`、`UPDATE` 后接业务表名的片段。按相同口径，命中的字符串从 362 个降到 326 个，涉及文件从 79 个降到 78 个，引用 `events` 的字符串从 135 个降到 117 个。该口径不统计建表脚本、桌面端和扩展，也不代表运行时查询次数。这一轮 `src/` 共改动 40 个文件。把拆出的 `src/store/project.sql` 计入后，建表脚本净减 12 行，Rust 运行时代码净增 64 行，测试净增 213 行。

多个调用方现在共用[事件读取](../src/store/events.rs#L27)和[结束运行](../src/store.rs#L1585)的 SQL。线程工具和决策请求共用[委派代次与调用校验](../src/orchestration/dag.rs#L263)，节点取消和重新分派共用[消息失效逻辑](../src/orchestration/mailbox.rs#L1064)。聊天[列出任务](../src/workflow/chat.rs#L153)后直接使用返回行，省去逐项重查。只需展示进度或判断等待状态时，[取子任务 ID 和是否尚未结束](../src/workflow/chat.rs#L144)，避免解析历史任务正文。项目调度、候选版本、证据、外部写入回执仍保留各自的事务条件。扩展仍通过 `node:sqlite` 复核[直接写入授权](../assets/pi-tools.ts#L280)和[证据](../assets/pi-tools.ts#L707)，桌面端仍[检查项目库文件](../app/src/engine/review/task.rs#L104)。

**独立检查后的修正。** 通过真实派单和取消入口，验证[已完成孙任务的描述损坏](../src/workflow/chat/driver/tests.rs#L250)时，仍能取消父任务和另一项运行中的工作，拒绝迟到结果。[缺少文件应用授权回执](../src/brainstorming/deliverable/tests.rs#L294)时保留存储错误类型，拒绝写入并让本次运行留待恢复，不消耗重试次数。

[共享机器人重开收件箱](../src/telegram/tests/intake_cases.rs#L66)和首次建库共用入口。空文件可以初始化，缺表的库在发出请求前就被拒绝。重开时还会[预编译实际预算查询](../src/usage.rs#L449)，不扫描历史数据。[回归测试](../src/store.rs#L3698)覆盖缺少运行状态列、缺少用量索引和同名索引的条件无法满足查询三种情况。

[SQLite 事务](https://www.sqlite.org/lang_transaction.html)让写者串行，读者看到一致的快照。[WAL](https://www.sqlite.org/wal.html) 允许读写并行，当前 [synchronous=FULL](https://www.sqlite.org/pragma.html#pragma_synchronous) 每次提交额外同步 WAL。崩溃后[同一事务内的修改一起生效或一起丢弃](https://www.sqlite.org/transactional.html)。

## 哪些 SQL 值得共用

[判断当前修订是否在运行](../src/brainstorming/deliverable.rs#L132)只用一次，查询和判断放在一起。[Projects 批量读取](../src/github/receipts.rs#L72)有两个调用点，都需要区分单条任务损坏和数据库故障，所以共用同一个实现。事务、授权与恢复条件相同的操作也集中维护。

| 核心 Rust 源码 | 收拢前 | 首次归并 | 继续归并 | 去掉一次性封装后 |
|---|---:|---:|---:|---:|
| 生产 Rust 文件 | 189 | 196 | 196 | 195 |
| 含业务 SQL 字符串的文件 | 78 | 32 | 31 | 67 |
| 直接引用 `rusqlite` 的文件 | 63 | 29 | 28 | 41 |
| 上两类文件的并集 | 82 | 33 | 32 | 68 |
| 命中的 SQL 字符串，含查询片段 | 326 | 322 | 321 | 318 |

把 SQL 集中到 31 个文件后，生产代码净增 743 行，测试净增 170 行，合计 913 行。生产函数和方法增加了 85 个。许多查询只多了一次函数调用，查询本身没变。

这次移除独立的审核查询模块，把一次性查询放回使用处。相对 31 文件版，64 个源码文件共净减 **517 行**。生产代码减少 532 行，函数和方法减少 69 个。测试增加 20 行回归用例，减少 5 行测试专用导入和条件标记。按各版 Cargo 的生产依赖清单及 Rust 语法区分测试文件、内联测试与生产代码，空行和注释均计入。

相对最初的 78 文件版，当前净增 **396 行**，其中生产代码 211 行、测试 185 行，生产函数和方法净增 16 个。原有文件中 61 个仍含业务 SQL，17 个已移出全部业务 SQL，另有 6 个新增私有模块。只含一条 SQL 的文件从最初 27 个变到归并时的 3 个，当前为 25 个。建表脚本和旧库处理方式不变。

| 要改的行为 | 先看这些实现 |
|---|---|
| 任务选择、无效绑定、终态补发 | [工作流队列](../src/store/queue.rs#L69)选择可运行的任务。[恢复绑定](../src/engine/workflow_boundary.rs#L135)和[终态补发](../src/engine/workflow_boundary.rs#L229)分别检查绑定，补发前还要核对修订和代次。 |
| 申请操作、决策与授权 | [来源校验](../src/store.rs#L1062)区分读取既有关系和批准新操作。[事件读取](../src/store/events.rs#L117)保留授权原文和事件 ID。[可选操作](../src/store.rs#L473)缺少回执时不展示，强制写入仍按存储错误处理。 |
| 草稿、独立审核与交付 | [草稿恢复](../src/store/events.rs#L220)按角色、版本和审核范围分别读取原始验收条件、最新草稿和校验结果。[代码审核](../src/workflow/results/commits.rs#L9)只复用已记录的运行或无关联运行的历史证据。[文档交付](../src/brainstorming/outcomes.rs#L122)核对版本、候选和人工批准。 |
| 普通会话和 Hook | [会话恢复](../src/workflow/chat/runs.rs#L123)负责重开、输入确认和结算。[Hook 回执](../src/workflow/lifecycle/journal.rs#L76)负责重放和反馈。[引擎交接](../src/workflow/lifecycle.rs#L365)按操作标识去重。 |
| 委派、消息和外部同步 | [节点](../src/orchestration/dag.rs#L263)校验派单，[邮箱](../src/orchestration/mailbox/workflow.rs#L8)处理投递，[GitHub](../src/github/receipts.rs#L72)和 [Telegram](../src/telegram/work.rs#L703)分别处理渠道状态。 |

[审核启动](../src/engine/review/round.rs#L522)在同一个读事务内取得上次退回记录和输入。退回稿的输入没有变化时直接暂停，只有继续审核时才查询检查批次。复用缓存、写入结果和最终结算仍要重新核对完整证据。[续接](../src/workflow/continuation.rs#L300)直接使用[入队事务](../src/store.rs#L1307)返回的任务和新建标志，同一指纹只检查一次。只有新建的续接任务需要登记交接事件。Hook 和决策按[任务、修订和运行](../src/store.rs#L1563)核对状态，其他任务的回执无法用于当前运行。

在两份隔离副本上启用 SQLite 语句跟踪，分别执行同样的六项测试。下表比较首次归并后的 32 文件版与随后归并到 31 个文件的版本。每项包含测试准备及断言使用的数据库操作，只统计 `Store` 事务内的 `BEGIN DEFERRED` 与以 `SELECT` 开头的语句。查询次数的变化不能直接换算成用户等待时间。

| 测试场景 | 读事务次数 | SELECT 次数 |
|---|---:|---:|
| [委派后跨阶段恢复草稿](../src/pi/candidates/tests.rs#L363) | 12 → 7 | 25 → 25 |
| [连续五次退回后恢复准确版本](../src/pi/candidates/tests.rs#L665) | 32 → 18 | 91 → 91 |
| [独立审核中断、恢复和补审](../src/engine/review/round/tests.rs#L202) | 76 → 72 | 190 → 190 |
| [重复退回稿提前暂停](../src/engine/review/round/tests.rs#L301) | 15 → 14 | 34 → 34 |
| [从人工批准的文档续接](../src/workflow/continuation/tests.rs#L80) | 37 → 37 | 1,158 → 1,154 |
| [从代码交付续接并复核来源](../src/workflow/continuation/tests.rs#L204) | 22 → 22 | 345 → 324 |
| 合计 | **194 → 170** | **1,843 → 1,818** |

六项测试中，写事务总数均为 225 次。两版各执行 255 次 `INSERT`、46 次 `UPDATE` 和 3 次 `DELETE`。去掉一次性封装后重跑这六项，事务数、`SELECT` 次数和增删改次数均与 31 文件版相同。

再加入 11 项委派、消息、取消、恢复和外部同步测试，对照 31 文件版和当前版本。17 项合计，`SELECT` 从 **4,360 次降到 4,225 次**，以 `WITH` 开头的语句均为 20 次。读事务各 242 次，写事务各 476 次，`INSERT` 各 804 次，`DELETE` 各 4 次，`UPDATE` 从 220 次降到 219 次。

- [活跃调用](../src/orchestration/records.rs#L311)一次返回匹配的节点和调用内容，仍核对任务、修订、计划、代次、运行、调用标识及取消状态。[研究员分批追加并恢复报告](../src/orchestration/assignments/recovery/tests.rs#L389)的 `SELECT` 从 803 次降到 716 次，[嵌套委派中断恢复](../src/orchestration/assignments/recovery/tests.rs#L219)从 188 次降到 170 次。
- [更正消息](../src/orchestration/submissions.rs#L708)首次发送就携带证据，省去一次事后更新。旧实现曾因绑定参数错位漏掉证据。[回归测试](../src/orchestration/assignments/recovery/tests.rs#L568)验证只有新消息带上对应证据，重复提交不会重复投递。未回填旧消息。
- 独立复核发现，[线程列表](../src/workflow/threads/history.rs#L255)批量读取后，根节点和一级研究员用不到的派单字段损坏也会让整页失败。现在按需解析。[回归测试](../src/workflow/threads/tests.rs#L383)同时验证嵌套任务所需的字段损坏时仍会报错。

独立检查还复现了一个既有问题。一条 Issue 任务的 `spec` 损坏，能使整批 Projects 同步在写入前失败。[批量读取](../src/store.rs#L239)现在只跳过无法解码的任务，调度、Projects 和 Issue 回复共用这个判断。[回归测试](../src/github/projects.rs#L591)验证正常任务可以继续同步，按 ID 直接读取坏任务仍报错，缺少数据库列等存储故障仍会中止操作。

单条查询也可以直接生成[会话活动中的跨线程消息](../src/workflow/activity/messages.rs)和 [Telegram 摘要](../src/telegram/digest.rs)。它们与各自结果的筛选条件和展示字段一起维护。

## Pi JSONL 能恢复什么

对照[工作树锁定的 Pi 1.12.0](../tests/offline/package-lock.json#L11) 随包 [SessionManager](https://unpkg.com/@earendil-works/pi-coding-agent@1.12.0/dist/core/session-manager.js) 和同版本上游源码。

- [分支](https://github.com/earendil-works/pi/blob/v1.12.0/packages/coding-agent/src/core/session-manager.ts#L1624-L1636)依靠 `id/parentId`。`branch()` 只移动内存指针，下一条记录才体现分叉。重开时[最后一条读入的非头记录成为当前叶子](https://github.com/earendil-works/pi/blob/v1.12.0/packages/coding-agent/src/core/session-manager.ts#L1125-L1144)。两个写者可能各自沿旧叶子继续。
- [新会话](https://github.com/earendil-works/pi/blob/v1.12.0/packages/coding-agent/src/core/session-manager.ts#L1190-L1239)等首条用户或助手消息才用 `wx` 独占创建并逐条写入。已有文件用 `appendFileSync` 追加，没有跨进程写锁，[默认不强制刷盘](https://nodejs.org/docs/latest-v22.x/api/fs.html#fsappendfilesyncpath-data-options)。写失败会撤销内存中的本条记录，无法撤回已写字节。
- [加载](https://github.com/earendil-works/pi/blob/v1.12.0/packages/coding-agent/src/core/session-manager.ts#L619-L675)跳过任意位置的坏行，有效文件头下会给缺换行的尾段补换行。文件能重开，不能据此证明一次委派或一轮对话已完整提交。

## T3 Code 怎么分工

对照 T3 Code 的 `46297a77e618`。Pi 负责续接模型上下文。T3 服务端用[环境主库 `statev2.sqlite`](https://github.com/pingdotgg/t3code/blob/46297a77e618a9dafb33277ebd4cd5d0a634c2db/apps/server/src/config.ts#L158-L163)保存跨线程查询和恢复需要的状态。常规路径是 `<baseDir>/userdata/statev2.sqlite`。同一环境内多个项目共用它。[Loop 的普通聊天](../src/workflow/chat.rs#L463)按工作目录分库，两边的隔离范围不同。

- **继续对话。** T3 从 Pi 的 [`get_state` 响应中取会话文件路径](https://github.com/pingdotgg/t3code/blob/46297a77e618a9dafb33277ebd4cd5d0a634c2db/packages/provider-pi/src/server/adapter.ts#L3998-L4015)，冷启动可传 [`--session`](https://github.com/pingdotgg/t3code/blob/46297a77e618a9dafb33277ebd4cd5d0a634c2db/packages/provider-pi/src/server/mcpInjection.ts#L279-L289)，已有进程可用 [`switch_session`](https://github.com/pingdotgg/t3code/blob/46297a77e618a9dafb33277ebd4cd5d0a634c2db/packages/provider-pi/src/server/adapter.ts#L3930-L3959) 切换 JSONL。这个文件让 Pi 知道模型接下来能看到什么。
- **写入与查询。** T3 [在同一事务中](https://github.com/pingdotgg/t3code/blob/46297a77e618a9dafb33277ebd4cd5d0a634c2db/apps/server/src/orchestration-v2/EventSink.ts#L448-L469)提交[事件、可直接查询的当前状态、命令回执和待执行操作](https://github.com/pingdotgg/t3code/blob/46297a77e618a9dafb33277ebd4cd5d0a634c2db/apps/server/src/orchestration-v2/EventSink.ts#L1396-L1439)。提交后通知订阅者，后台再执行模型调用等操作。收到命令回执时，模型可能尚未开始工作。[事件只保留有限的回放窗口](https://github.com/pingdotgg/t3code/blob/46297a77e618a9dafb33277ebd4cd5d0a634c2db/docs/internals/01_architecture.md#L30-L53)，无法从剩余事件重建整个应用。
- **跨线程阅读。** [`t3_thread_read`](https://github.com/pingdotgg/t3code/blob/46297a77e618a9dafb33277ebd4cd5d0a634c2db/apps/server/src/mcp/OrchestratorMcpService.ts#L4358-L4384) 读取[服务端保存的时间线](https://github.com/pingdotgg/t3code/blob/46297a77e618a9dafb33277ebd4cd5d0a634c2db/apps/server/src/orchestration-v2/ProjectionStore.ts#L12712-L12725)。在同一条真实线程的位置 126 至 154，按位置去重后，`messages` 返回 3 条，`activity` 返回 29 条。后者多出 20 次工具调用、4 次命令执行、1 条系统通知和 1 条推理记录。向前翻页用 [`earlierPosition`](https://github.com/pingdotgg/t3code/blob/46297a77e618a9dafb33277ebd4cd5d0a634c2db/apps/server/src/mcp/OrchestratorMcpService.ts#L4540-L4551)。实测最新页的 `hasMore` 为假，仍能取得更早一页。
- **结果投递。** [委派时确定唤醒方式](https://github.com/pingdotgg/t3code/blob/46297a77e618a9dafb33277ebd4cd5d0a634c2db/apps/server/src/mcp/OrchestratorMcpService.ts#L3697-L3716)，[结算时记录结果来源及投递状态](https://github.com/pingdotgg/t3code/blob/46297a77e618a9dafb33277ebd4cd5d0a634c2db/apps/server/src/orchestration-v2/Orchestrator.ts#L18555-L18604)。父线程读直接子任务时，只有[本页命中终态结果且未截断，必要的停止说明也在页内](https://github.com/pingdotgg/t3code/blob/46297a77e618a9dafb33277ebd4cd5d0a634c2db/apps/server/src/mcp/OrchestratorMcpService.ts#L909-L948)，才会[走确认路径](https://github.com/pingdotgg/t3code/blob/46297a77e618a9dafb33277ebd4cd5d0a634c2db/apps/server/src/mcp/OrchestratorMcpService.ts#L4506-L4539)。这让进度消息和已读结果可以区分。
- **工作流恢复。** 定义是 [TypeScript 文件](https://github.com/pingdotgg/t3code/blob/46297a77e618a9dafb33277ebd4cd5d0a634c2db/docs/user/workflows.md#L11-L16)，运行、步骤、等待和信号有[独立记录](https://github.com/pingdotgg/t3code/blob/46297a77e618a9dafb33277ebd4cd5d0a634c2db/apps/server/src/persistence/Migrations/110_Workflows.ts#L4-L106)。[先登记等待再挂起](https://github.com/pingdotgg/t3code/blob/46297a77e618a9dafb33277ebd4cd5d0a634c2db/apps/server/src/workflows/workflowAgent.ts#L313-L342)。[信号和去重回执一起提交](https://github.com/pingdotgg/t3code/blob/46297a77e618a9dafb33277ebd4cd5d0a634c2db/apps/server/src/workflows/WorkflowStore.ts#L1246-L1289)，[定期扫描已记录但尚未关闭的等待，重新唤醒](https://github.com/pingdotgg/t3code/blob/46297a77e618a9dafb33277ebd4cd5d0a634c2db/apps/server/src/workflows/WorkflowEngine.ts#L1014-L1023)。

**隔离验证。** 用 T3 的建表和等待 SQL 创建临时库。等待 A 收到信号并提交后、发出唤醒前直接退出进程。重开后，超过重试阈值能查回 A 的原结果。同一信号用于等待 B 时，回执冲突使 B 的领取回滚。关闭 A 后补唤醒查询为空。这里只验证了持久化与筛选条件，没有启动完整 T3 服务进行故障注入。

**对 Loop 的启发。** T3 用[会话消息的部分索引](https://github.com/pingdotgg/t3code/blob/46297a77e618a9dafb33277ebd4cd5d0a634c2db/apps/server/src/persistence/Migrations/082_TurnItemConversationIndex.ts#L7-L15)跳过工具记录。用上述 29 条的类型和位置、合成标识及 T3 表结构重放普通本地时间线的选取条件，两种视图的结果位置都与实测相符。Loop 的[完整历史](../src/workflow/chat.rs#L420)和[按版本分页](../src/workflow/chat.rs#L195)现已复用[同一条消息查询](../src/workflow/chat.rs#L126)。新收件箱只为 `kind='chat_message'` 建立按 `json_extract(data,'$.thread_id')` 的[部分索引](../src/store.rs#L1020)。项目库不建此索引，旧库保留原状。Loop 仍依靠事件读取历史，不能照用 T3 的事件清理策略。

**读写取舍。** 从离线新聊天库复制两份临时库，只在对照组去掉消息索引。SQLite 3.50.2 下按 250 个线程写入 10 万条合成事件，其中四分之一是消息，按每批 1,000 条提交。7 轮交替运行，取中位数。目标线程完整读取 100 条从 17.47 ms 降至 0.041 ms，分页 21 条从 3.39 ms 降至 0.017 ms。完整历史、翻页、按消息 ID 取单条、空页和未知线程都与旧 SQL 的内容及顺序一致。代价是这批数据的写入时间从 254 ms 增至 349 ms，主库增大 364 KiB。这个对照只衡量索引对合成负载的影响。调大写入批次、换用真实历史或把模型请求时间计入总耗时，结果都会不同。

## 换成文件必须保留的行为

| 场景 | 最小语义及当前调用位置 |
|---|---|
| 并发与重启 | [根线程文件锁](../src/store.rs#L762)覆盖[整轮输入和中断恢复](../src/workflow/chat/driver.rs#L227)。兄弟可并行调用 Pi，只串行短写入。[恢复](../src/workflow/chat/runs.rs#L123)清理残留运行，按待答问题、子任务和收件箱决定等待或失败。 |
| 投递 | [begin](../src/workflow/chat/runs.rs#L170)记录本轮输入 ID 和尝试次数。[Pi 返回 started](../src/workflow/chat/rpc/turn.rs#L118) 后才[移除已接收的前缀](../src/workflow/chat/runs.rs#L158)，并发到达的消息留到下一轮。 |
| 调用重试 | [工具调用事务](../src/workflow/chat/driver.rs#L56)把子任务、初始消息、工具事件和[调用回执](../src/workflow/chat/calls.rs#L158)一次提交。按线程、子任务代次（若有）和 `call_id` 去重，同名同参数返回原结果，冲突拒绝。换 ID 无此保证。 |
| 父子结算 | [finish](../src/workflow/chat/runs.rs#L245)与 [notify](../src/workflow/chat/calls.rs#L43)一起提交子任务终态和父收件箱。否则写完子结果就崩溃，父线程可能永远等不到通知。[同步等待的报告](../src/workflow/chat/driver/tests.rs#L121)须留到调用方成功结算。 |
| 取消与决策 | [取消子树](../src/workflow/chat.rs#L365)递增代次，[拒绝旧运行迟到的结果](../src/workflow/chat.rs#L82)。[回答](../src/workflow/chat/runs.rs#L60)需匹配请求、运行和任务版本，部分答案和回执一起保存。 |

## 两种零数据库方案

两种方案都由 Loop 保证每个 JSONL 同时只有一个 Pi 写者，运行状态另存。[thread_send](../src/workflow/chat.rs#L264) 可跨根会话投递，发送方回执和接收方入箱必须一起生效。每个聊天目录共用一个提交文件和一把[独立、固定的文件锁](https://man7.org/linux/man-pages/man2/flock.2.html)。写者持独占锁重读、校验版本、更新并同步，读者持共享锁读取已提交版本。推理和等待子任务放在写锁外。

1. **原子快照。** 每次把线程、任务、收件箱、决策、回执及可按版本查询的[消息和计划历史](../src/workflow/chat.rs#L195)写入同目录临时文件。同步文件 → [rename 原子替换](https://man7.org/linux/man-pages/man2/rename.2.html) → [同步父目录](https://man7.org/linux/man-pages/man2/fsync.2.html)后再确认。恢复只读正式文件。实现较短，代价是每次都重写全部历史。逐线程替换会拆散一次跨线程提交。
2. **带提交边界的事件日志。** 每次变更写成一批，包含连续序号、长度、全部状态变化和回执，以校验和与提交标记收尾。[处理短写](https://man7.org/linux/man-pages/man2/write.2.html)，同步成功后确认。恢复只重放[连续、完整且校验通过的批次](https://www.sqlite.org/fileformat2.html#walformat)，持锁截去未提交的残尾，中段损坏停止恢复。减少改写，增加回放、索引重建与压缩成本。现有 `events` 缺少仅写入 `metadata` 的变化，无法单独回放。

仓库内已有[锁文件](../src/store.rs#L762)和[同步临时文件、原子替换、同步目录](../src/workspace/task_checkout.rs#L429)的做法。提交锁必须独立于会被替换的文件。断电持久性还取决于平台和设备，见 [macOS 同步语义](https://developer.apple.com/library/archive/documentation/System/Conceptual/ManPages_iPhoneOS/man2/fsync.2.html)。

### 原子快照实验

用上述待答检查点的合成数据做独立文件原型。新进程从 JSON 恢复 9 条消息、计划、部分答案和回执，补齐后一并保存。四个进程先读同一旧版本，各自原子替换，最终只保留 1 份更新。改为持锁后重读并修改，同样输入保留全部 4 份。随后四个进程模拟 32 个子任务并重试，以任务和代次区分结果，父收件箱每项只有一条通知，过期结果被拒绝。

另一个子任务在替换前后分别遭遇 `SIGKILL`。重开时，子结果、回执、父通知要么全无，要么都在。只验证了进程中止和这些模拟操作，未模拟断电，未将原型接入生产流程。

### 工作流恢复实验

在临时源码副本的 [Store 事务](../src/store.rs#L596)内读取变更后的所有业务行，提交成功才把样本写出。重跑同一组离线用例，获得 59 个聊天和 175 个项目写入后的状态。对相邻状态逐项比较，排除初始化、值不变和只有行顺序改变的情况，找到 **26 次业务数据改变而 `events` 完全相同** 的提交。

| `events` 看不到的变化 | 次数 | 仅从事件恢复的风险 |
|---|---:|---|
| [Pi 确认接收后移除收件箱前缀](../src/workflow/chat/runs.rs#L158) | 11 | 重投已接收的输入 |
| [登记调用并绑定到工作节点](../src/orchestration/assignments/recovery.rs#L25) | 2 | 无法确定哪个调用有权提交结果 |
| 角色会话、工作树保留状态、项目根目录 | 8、4、1 | 续接的上下文或工作区身份不确定 |

独立原型将每次提交的全部差异打包，包含顺序、长度和校验信息。纯文件回放与 234 个检查点逐一对齐。再从新进程启动回放，最终聊天 98 行、项目 216 行均与旧库一致，全程未加载 SQLite。同步等待和异步委派各核对了调用、提交、父消息、候选、复核与交付的关联。对两次结果提交分别截断 5 个位置，均只恢复到前一个完整批次。损坏中间记录、删除或重复批次均被识别。

再用原始构建和临时构建各跑同一组 21 项定向测试，包括[取消后拒绝迟到结果](../src/workflow/threads/tests.rs#L661)、[部分回答恢复](../src/telegram/tests/workflow_cases.rs#L42)、[Telegram 工作去重](../src/telegram/tests/work_cases.rs#L29)及[GitHub 创建成功后丢失响应](../src/github_editor/publication.rs#L1575)。两组全部通过。对临时构建得到的另外 318 个检查点逐一重放，也与对应状态一致。

**验证范围。** 总计 552 个检查点，来自有限场景。原始业务逻辑仍通过 SQLite 执行。文件原型验证的是已知变更的保存与恢复，尚未证明全套业务能独立生成正确的变更。测试未涉及断电、大型历史、真实远端写入或线上迁移。

### 扩展与旧库迁移实验

- 将 Loop 扩展临时副本改为读取原子替换的 JSON 文件，在上述模块拦截下运行 Pi 1.12.0 的[文件工具测试](../tests/workspace-tools.mjs#L39)并增加撤权和证据检查。在[保存原文件后、安装新文件前](../assets/pi-tools.ts#L327)撤销授权，最后一次检查拒绝写入并恢复了原文件。28 条本任务证据分两页返回，跨任务查询被拒绝，后续写入可见。试验使用小型数据，未把整份项目历史交给生产扩展。
- 在合成项目副本中，让一条待确认外部操作及待处理标记停留在已提交的 WAL 中，再开启一笔未提交的确认操作。单独复制主文件丢失两条已提交的状态。只读事务导出能看到待确认状态，且没有误收未提交的确认。一次性导出可以留在旧版本或独立迁移工具中，新版运行时无需保留 SQLite。
- 两个工作流的复核和交付分别发生在同一秒。必须保留[记录插入顺序](../src/brainstorming/review.rs#L338)，仅按时间排序无法区分先后。接手[状态不明的 GitHub 操作](../src/github/mod.rs#L353)时先查远端，不能把等待确认的操作当成未执行。

### 旧程序还能不能写入

在重构版本的隔离副本中，另跑了 16 项现有用例，与上述 21 项有 8 项重叠，合计 29 项不同的定向测试通过。另有两个迁移反例，均使用合成数据。

1. 持有 [Runtime::exclusive](../src/runtime.rs#L207) 时，第二个调度器无法启动，另一个客户端仍能通过 [Store::write](../src/store.rs#L688) 写入。旧数据库和新文件并存时，旧程序重启后仍会写入数据库，新文件不会更新。[旧版暂停标记](../src/store.rs#L2009)的原始值与当前有效暂停状态也可能不同。
2. 移走临时主库和附属文件后，[项目入口](../src/state.rs#L232)拒绝打开，但[普通聊天](../src/workflow/chat.rs#L467)会新建空库，找不到旧线程，还能创建新线程。只移走旧库无法阻止两套状态分开发展。

切换前要停止所有写者并隔离旧入口。按一致快照导出并校验，把旧库备份留在非活动路径，避免长期双写。程序二进制摘要参与[策略计算](../src/settings.rs#L765)，导入时需保留旧审批依据并按原规则重新判断有效性。

### 完整工作流怎样不用数据库

复用现有 Store 的读写入口，按现有状态目录串行提交。聊天按工作目录隔离，项目按项目标识隔离，启用 Telegram 时另有[同一机器人跨项目共用的状态](../src/telegram/gateway.rs#L22)。同一份状态只保留一个权威来源，Pi 消息继续使用原生会话文件。不需要新增存储选择开关或模拟 SQL。需要改写依赖 [Db 直接暴露 rusqlite::Connection](../src/store.rs#L541) 的调用方，现有低层 Rust 接口无法原样保留。文件写入错误也要像[当前存储错误](../src/engine.rs#L474)一样让任务保持可恢复，不能记作一次业务失败。

- **写入。** 小规模数据可用原子快照。历史增长后可以顺序写入完整变更批次。[接收结果](../src/workflow/threads/messages.rs#L203)与[父通知回执](../src/workflow/threads/messages.rs#L444)必须在同一批中生效。重试时仍需核对[操作键和输入](../src/orchestration/records.rs#L218)。扩展授权须读取当前有效代次。
- **读取。** 将[项目识别](../src/state.rs#L232)、[任务领取条件](../src/store/queue.rs#L69)、[历史分页](../app/src/engine/timeline.rs#L34)、[当时的问答](../app/src/engine/timeline/decisions.rs#L26)及 [Hook 历史](../app/src/engine/workflows/history.rs#L22)改为读取已提交的状态。保留原有可见范围和顺序。需要的查询索引可以在内存中重建。
- **跨目录交接。** 保留[项目登记任务和待发消息](../src/telegram/intake.rs#L651)后再推进[机器人游标](../src/telegram/gateway.rs#L188)的顺序。两步之间重启，用同一更新标识识别已有结果。[待发队列](../src/telegram/work.rs#L703)和[外部操作回执](../src/github/delivery.rs#L305)都需要迁移。

**SQLite 和纯文件都只能保证本地提交。** Pi 已接收而 Loop 尚未确认时崩溃，重启可能重投。[聊天交接](../src/workflow/chat.rs#L515)、[工作流入队与 Git 准备](../src/workflow/handoff.rs#L98)也分步完成。外部操作成功后若来不及写回执，重试前应按稳定操作 ID 核对结果，无法核实时保留未知状态。单靠本地提交无法保证外部操作只执行一次。
