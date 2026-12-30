# Agent Fleet 从团队名单到逐次委派

[会话与工作流设计](README.md) · [术语](../../CONTEXT.md)

**Orbita 最值得借鉴的是让用户看清每次委派的依据和结果。** 保留工作流作者定义的角色。选人时说明推荐理由，派单时说清方法与交付要求，执行后用同一条任务记录展示实际模型、结果版本和送达情况。无需再管理一套可变团队名单。

本文只核对本地 Git 对象。下文的 v2、v3 和 O 分别指下表中的提交。Fleet 引用默认相对 `.pi/harnesses/agent-hub/`，以 `/` 开头的路径从仓库根目录算起。O 的路径均相对 Orbita 根目录。行号从 1 开始。未启动 Fleet、模型或桌面，风险是按代码路径作出的推断，末节方案尚未实施。

| 记号 | 版本 | 提交 |
| --- | --- | --- |
| v2 | Agent Fleet v2.2.6 | `6933ed1d97b5de91d3985b32b16f5d4c3a34afcc` |
| v3 | Agent Fleet v3.0.4 | `94c9957598cdaa1edc967affafe05e771e852146` |
| O | Orbita 研究基线 | `88a2d58fe2ea18b27663604b1102326b822bf855` |

## 谁在工作

Fleet 把 Pi 终端里的操作者、原生子进程和可寻址的外部同伴放在一起。操作者能直接工作，也能派单、另开研究或请多个模型给出判断。原生子进程由 Hub 启动。`coms` 向已有同伴发送请求，例如让 Claude Code 窗格复核。Herdr 管理窗格。切换本地名单不会启动一组进程。v3 把操作者的一轮请求交给 Pi Durable，窗口仍负责检查工具请求，用户可在后台工作期间继续对话。见 v2 `work-mode.ts:128-145`、`policy/roster.ts:35-47`，v3 `/README.md:13-55`、`/docs/durable-hub.md:63-86,260-280`。

## v2 的名单究竟保存了什么

`config/agents.ts:101-109,132-145,166-184` 先扫描 Markdown 定义。同名忽略大小写，按 `agents/`、`.claude/agents/`、`.pi/agents/personas/`、`.pi/agents/` 的顺序取首个成功解析的定义。正文给角色本人，头部可声明工具、`writes: []`、模型、思考级别、子助手和委派深度。`policy/models.ts:59-70` 先取会话覆盖，否则取完整模型配置或定义值，再应用模型替换。名单只引用名字。

v2 `/.pi/agents/teams.yaml:1-41` 的全部预设如下，保留文件顺序。

| 队名 | 成员 |
| --- | --- |
| `default` | builder、test-engineer、code-reviewer、documenter |
| `plan` | planner、plan-reviewer |
| `debug` | test-engineer、builder、code-reviewer |
| `frontend` | planner、builder、bowser、code-reviewer |
| `security` | security-auditor、builder、test-engineer、code-reviewer |
| `hotfix` | builder、code-reviewer |
| `release` | releaser、documenter |
| `info` | documenter、code-reviewer |

`helpers.ts:34-51` 逐行识别顶格队名和缩进的 `- 成员`。例如行尾注释会进入成员名。文件不存在、读取出错或解析不到队名时，加载器合成 `all`，内容是扫描所得的全部定义。**有可选队伍不等于已经选中。** 见 v2 `config/agents.ts:137-143`。

### 启动与恢复

1. 普通 `just fleet` 不预填队名。`--agents <队名>` 在直接启动路径转成 `--agent-team`。兼容入口 `just fleet hub` 预填 `default`，旧 `team` 入口还处理独立的同伴组。见 v2 `/.pi/agent-fleet/scripts/lib/fleet-command.ts:52-57,93-96,150-173,190-195,219-239`。
2. Hub 清空成员状态。从 `getEntries()` 逆查最近一条版本为 1、队名为非空字符串的 `agent-hub-native-roster`。非空显式参数优先，其次是记录，两者都没有就留空。只校验选中的队名，忽略大小写。未知队、空队或缺少任一成员都会告警，整队不激活，也不再试旧队。见 v2 `index.ts:2533-2542,2579-2590`、`work-mode.ts:72-126`。
3. 成功后按当前定义重建成员状态，尝试接用各自的会话文件，再追加 `{version: 1, team}`。这条记录没有成员、提示词、模型和定义摘要。子会话能否续用另有判断。见 v2 `policy/roster.ts:35-47,60-63`、`index.ts:783-792`、`dispatch-native-prepare.ts:77-116`。

两处注释容易误导。YAML 首行称启动时选第一队，命令写成 `/agents-team`。`activateFirstValidTeam` 确实存在，但启动调用的是 `resolveSessionRoster`，交互命令为 `/af-agents-team`。`index.ts:2534-2537` 还称显式 operator 模式会抑制恢复，实际调用没有传 `includePersisted: false`，当时只剩 operator。见 v2 `policy/roster.ts:48-59`、`commands/agents-team.ts:1-9`、`work-mode.ts:1-9,98-109`、`index.ts:2579-2586`。

### 改名单与真正派单

| 入口 | 实际作用 | v2 证据 |
| --- | --- | --- |
| `/af-agents-team` | 选择并校验整队，重建状态，记住队名。 | `index.ts:1533-1568` |
| `/af-agents-add`、`/af-agents-drop` | 多个名字逐个处理。添加拒绝未知或重复定义，空队首次添加取名 `ad-hoc`。移除拒绝正在运行的成员，可用会话保留，坏文件尝试隔离。删光清空内存队名。界面用星号标变动。 | `index.ts:1580-1604`、`policy/roster.ts:64-91` |
| `team_adjust` | 模型提交动作、成员和理由。先检查临时能力限制，再调用相同的增删函数。成功时通知用户，返回状态和当前名单。没有按任务档位限制人数，也没有保存动作。 | `tools/team-adjust.ts:6-19`、`tools/action-executors.ts:152-161` |
| `/af-agents-save` | 名称以字母或数字开头，其后可含 `_`、`-`。拒绝空队。取当前状态里的全部名称，替换或追加 YAML 块，更新内存并记住新队名。 | `index.ts:1605-1631`、`helpers.ts:90-111` |
| `dispatch_agent` | 研究角色另走 `spawn_research`。未在队内时从已安装且可派单的定义补入，排除 `research`、`orchestrator` 类型。补入失败拒绝。此后仍有忙碌、写入和流程检查。并行请求可另建实例。 | `index.ts:363,1100-1107,1150-1153`、`tools/dispatch-execution.ts:95-113,199-211,431-441,467-482` |

**名单不能用作权限控制。** 例如从 `hotfix` 移除 builder 后，再次派给它就可能重新入队。补员发生在派单校验中，名单增加也不能证明进程已启动。`team_adjust` 的说明笼统写成任何已安装角色，实际还受上表所列入口和类型约束。

由此推断有三种恢复风险。其一，临时增删没有留下新名单，删光也没追加清空记录，恢复时可能再次选中原队。其二，即使显式保存，换了同名 YAML 或更高优先级的 Markdown，恢复的成员、指令或模型也可能变化。其三，保存直接遍历状态，若包含仅在内存中生成的并行实例，重启时缺少对应定义可能导致整队失效。依据见 v2 `policy/roster.ts:60-63,80-101`、`index.ts:1100-1107,1612-1629`、`work-mode.ts:111-125`。这些推断只涉及名单恢复，不能据此断言任务证据或会话文件丢失。

## 三次提交拆开了角色、方法和安装包

以下链接指向固定提交，核对的是本地差异。三次变更都已进入 [v2.3.0](https://github.com/chankov/agent-fleet/commit/67cd3bb59c0b8dcd29c2a7e5aca3e0a108d5377f)，早于 v3。

| 提交 | 改变了什么 |
| --- | --- |
| [d542a8ab](https://github.com/chankov/agent-fleet/commit/d542a8abffbda9cd2e0b32ebc9b141aadc2fb5d5) | 增加三种运行角色和十一项实践，旧名称返回迁移提示。此时仍改写了 `teams.yaml`，名单尚在。 |
| [7cb31fc9](https://github.com/chankov/agent-fleet/commit/7cb31fc9aebd220061b9c70962d4bfbdf66b6c21) | 删除团队、同伴组、切换命令、`team_adjust` 和 `--agent-team`。路由以角色为键，同伴另有地址。实践参与模型选择，依赖和写入范围随委派声明。 |
| [9f452d2a](https://github.com/chankov/agent-fleet/commit/9f452d2a661a19225454f6da72396b2c6d598ea5) | 移除 13 份旧角色文件，交付 researcher、reviewer、editor 三份定义，更新安装目录、诊断和迁移说明。 |

v3 仍有 `policy/roster.ts:1-18,34-52`。启动调用 `populate()` 填入已安装的可派角色，按需加入并行实例。研究员走独立入口。这里维护的是运行状态表，用户不用保存队名。见 v3 `index.ts:415,858-865,2507`、`research/spawn-run.ts:46-86`。

- **角色决定能力边界。** researcher 只读，reviewer 只读且可有受限 shell，editor 可按范围写入。定义可换提示词和模型。前两者的工具声明与代码上限取交集，结果为空时回到默认集。editor 的 `toolCeiling` 为 `null`，仍需通过派单和执行检查。见 v3 `config/roles.ts:41-69,153-165,181-195`。
- **实践描述做法和预期证据。** 研究、架构、规划、实现、独立复核、测试、安全、性能、浏览器调试、文档、发布共十一项。未指定时使用角色默认值，未知或不兼容的组合遭拒。例如原 `test-engineer` 写测试用 editor，评估覆盖用 reviewer。实践不会授予发布权。见 v3 `config/practices.ts:16-46`、`config/roles.ts:96-125,245-266,291`。
- **模型选择有顺序成本。** 依次检查实践，首个命中模型或思考级别的实践胜出。该实践内两项分别按会话、配置档、覆盖文件、角色文件取值，完整配置档只看前两层。缺项回到角色设置，不继续找下一实践。只改实践顺序也可能换模型。见 v3 `policy/models.ts:103-145`、`dispatch-native-prepare.ts:74-79`。

还有一处关键差异。v3 `config/roles.ts:55-57` 和 `dispatch-access.ts:24-45` 说普通检查去掉 shell。初步计算确实如此，但 [13b2a695](https://github.com/chankov/agent-fleet/commit/13b2a6957408a403531ae9b4c7a742a77be10f8c) 后，`dispatch-native-prepare.ts:277-319` 可在只读角色原本声明 bash、无需逐项确认且拒写隔离生效时加回 bash。核对能力要追到最终工具集及隔离结果。`dispatch-native-complete.ts:20-45` 同时返回实际模型、工具、隔离及进程信息。

## 从一次输入到可恢复的结果

### 原生执行与上下文

v2 已经按次准备 `session.json`。任务、指令、范围、交付物、输入引用和权限参与续用判断，已有文件还要经过健康和上下文预算检查。启动传入专用系统提示词、有效工具和任务，关闭自动加载技能与上下文文件。Pi 拒绝损坏会话时，隔离成功才尝试干净重跑。见 v2 `dispatch-native-prepare.ts:66-134,218-239,265-296`、`dispatch-native-spawn.ts:178-188,211-236`。

v3 将操作者和原生执行分开处理。阅读 `durable-role-attempt.ts:338-339` 容易把实验性循环当成默认入口。实际 `dispatch-native.ts:68-80,259-284` 绑定请求、任务修订、恢复尝试与派单 ID，依次准备、启动、收尾。`dispatch-native-prepare.ts:239-275,323-355` 构造角色上下文、附加输入材料和范围，启动前重查身份与任务，估算窗口余量。`dispatch-native-spawn.ts:194-209,239-257` 仍调用 Pi 子进程启动器。收尾保留转录路径和诊断，启用输出限制时另存长内容并给父级短回复。见 v3 `dispatch-native-complete.ts:20-45`。因此不能从 Durable 名称推断每个子进程都能断点续跑。

### 调度、反馈与失败

| 阶段 | v3 如何判定 | v3 证据 |
| --- | --- | --- |
| 受理输入 | 窗口记录请求，启动分离的宿主进程。宿主检查前次请求、工作树、会话绑定和代次，认领后提交给 Durable，结束时写独立回执。工具经窗口回到本次会话的检查路径。 | `durable-entry.ts:699-776`、`durable-entry-host.ts:114-144,292,376`、`durable-entry-store.ts:88-103`、`/docs/durable-hub.md:76-85` |
| 安排工作 | 忙碌实例直接拒绝。写操作通常串行。并行写要求原生隔离、互不重叠的明确已有路径。SQLite 事务核验所属任务与工作树，`after` 解析为已成功委派的 ID，未结算的 editor 保留范围。 | `dispatch-native.ts:49-65`、`tools/dispatch-execution.ts:184-211`、`durable-assignment-ledger.ts:10-40,78-115` |
| 继续对话 | `dispatch_agent` 默认支持后台派单，`AGENT_FLEET_DISPATCH_BLOCKING=1` 关闭。后台派单获准并登记后返回 run ID，实际进程启动另查生命周期回执。研究、同伴工具和恢复派单等仍有阻塞路径。运行中输入可排队引导操作者。 | `tools/dispatch-execution.ts:949-964`、`durable-entry.ts:825-868,947,989-996,1152-1161`、`dispatch-native-complete.ts:32-45`、`/docs/durable-hub.md:124-160` |
| 接收结果 | 有效后台结果尝试先写文件，再按当前任务决定是否通知或唤醒。旧任务的结果提示另查。`/hub-agent-result` 按 run ID 取唯一保存记录，保存失败会提示。 | `durable-entry.ts:953-980,1009-1034` |
| 停止与恢复 | `agent_stop` 请求停止，`agent_status` 查证。停止等待同伴后对方可能仍在运行。未认领的请求可记为 `host_not_started`。宿主已认领却无回执时，后续输入被挡住，人工核查后用 `/hub-reconcile` 关闭未知结果，不重放动作。 | `background-status.ts:43-51`、`durable-entry.ts:483-500,825-826,1000-1004`、`durable-entry-host.ts:22-87,114-128` |

v3 的操作者可提议目标和检查清单，人确认后才以新目标开任务，只有人能恢复或清除目标。`set_risk_scope` 取代 v2 的 `set_task_tier`。用户可用 `/hub-stop` 停止请求和后台成员，`/hub-compact` 压缩历史，`just fleet --fleet-session <ID>` 续接。见 v2 `work-mode.ts:14`，v3 `/docs/hub-goal.md:3-19`、`work-mode.ts:14-20,128`、`durable-entry.ts:82-84,448-468,574-579,642`。

文档所说的“自动重试”指一次受限的重新派单授权。目标已确认时，运行时观察到看门狗停止检查任务，核实进程已启动、已关闭、进程组已退出且结果未标记为 `pending`，才可能为该操作登记授权。操作者须用 `RETRY_OF: <operationId>` 作为新简报首行，向同一角色重新派发更窄的任务，范围和交付物不得超出原约定。宿主恢复时不会自动重启子进程或重新发放授权。见 v3 `/docs/durable-hub.md:190-198`、`no-progress.ts:956-970`、`goal-retry.ts:24-30,57-59`。

重试检查读取的 `inspectionOnly` 来自派单时的访问模式，不能证明最终工具集没有 bash。核对实际工具还要看启动前的隔离结果和收尾诊断。见 v3 `tools/dispatch-result.ts:170`、`dispatch-native-prepare.ts:277-319`、`dispatch-native-complete.ts:20-45`。

### Durable 的演进顺序

- [411a4fe6](https://github.com/chankov/agent-fleet/commit/411a4fe6e1191e2acc559707e594bb610344e28c) 引入 Hub 入口和受控读取。[16da9691](https://github.com/chankov/agent-fleet/commit/16da96917fc7cb1c12ee7c4c247310645a744d34) 将角色工作绑定到 Fleet 尝试，[af2dea0c](https://github.com/chankov/agent-fleet/commit/af2dea0c030527d4829549645ed4b06ff8ac0568) 对账委派与复核，[4587e254](https://github.com/chankov/agent-fleet/commit/4587e25464acf89858a4a93b52d4ca127c6da3ad) 单独记录同伴投递和关联回复。操作者恢复、子任务恢复、消息送达各有证据。
- [0907faa3](https://github.com/chankov/agent-fleet/commit/0907faa36469875af92930b870387ff2cb441746) 收敛为单一 Hub 后端，[a252fa3b](https://github.com/chankov/agent-fleet/commit/a252fa3b6d6afd9946c9a65ca2828dd37fd7bcbd) 调整 Durable 操作者运行和压缩路径。[18eedb0f](https://github.com/chankov/agent-fleet/commit/18eedb0f1fe77f414c2e6bcb71b97cfb984088d7) 才加入后台派单，[93967177](https://github.com/chankov/agent-fleet/commit/939671774c267e59cba1e231fc2709aec80d77f7) 再处理派单、上下文恢复和 Claude 复核。[aff19838](https://github.com/chankov/agent-fleet/commit/aff19838a5f3b6d6bced14f7e75789022ff35dc6) 将 Pi 与 Pi Durable 对齐到 1.11.0，见 v3 `/package.json:219,231`。

## Orbita 可以少做什么

Orbita 已经有承担这些职责的对象。重复引入名单、独立模型覆盖表或第二套任务账本，会增加恢复时需要核对的状态。以下为 O 的现状。

| 问题 | Orbita 已有约定 | O 证据 |
| --- | --- | --- |
| 谁可以接单 | 工作流自定义入口与角色池。`delegates` 表达偏好，仍可选其他已声明角色，省略角色得到通用助手。`wait_for` 独立强制等待。角色无 `tools` 字段，复核者和 agent Hook 也能使用本机工具。 | `src/workflow/config.rs:112-125,191-205`、`src/orchestration/delegation/receipt.rs:15-35`、`docs/agent-workflow/README.md:64-69,116-120` |
| 依据哪版定义 | 根任务入队冻结展开后的定义和摘要，子任务、重试、恢复沿用。缺失或不一致时拒绝执行，恢复仍检查当前授权。 | `src/store.rs:1459-1474`、`src/store/subtasks.rs:50-62`、`docs/agent-workflow/README.md:23-25,104-108` |
| 谁来推进 | 普通会话按目录和 Pi 会话 ID 续接，临时助手独立工作，由来源会话驱动。显式交接才进入项目队列。工作流子会话按简报和引用取材，不自动继承父会话全文。工作流工具先预留委派，结算和调度校验后生效。 | `docs/agent-workflow/README.md:9-27,137-139`、`src/pi/contract.rs:36` |
| 如何认定完成 | 返回成果、登记父级通知、实际送达各有记录。普通助手经收件箱或等待回执返回。复核、用户批准、发布、合并分别绑定来源和版本。 | `docs/agent-workflow/README.md:116,159-166`、`CONTEXT.md:12-17` |

### 建议先改一次委派的展示

1. **选人时只读现有角色池。** 在入口角色推荐项之后列出其余角色和通用助手。显示作者写的选人说明、模型来源和是否强制等待。把“可选”和“推荐”分清。普通会话保留直接派给通用助手的短路径。
2. **用简报表达实践。** 例如作者保留自己的 `auditor`，本次只要求“对照基线检查恢复路径，返回复现步骤、证据位置和未验证项”。先复用任务文本与材料引用。重复使用时再由作者写进角色提示词，随定义冻结。无需规定三种角色、十一项枚举或按实践切换模型。实践、角色名和界面徽标都不增加权限。
3. **沿同一条委派记录解释结果。** 预留时显示“待调度”，取得启动记录后再展示实际会话与模型。结果可查时提供来源、版本和证据入口，送达后单独标明。拒绝、取消未确认或结果未知时说明缺哪条回执，避免引导用户重复派单。若现有记录缺少实际模型，先显示未知，不能用配置值冒充。继续由运行时检查归属、冻结定义和当前权限。

建议用三个场景验收。修改同名角色后重启，旧任务仍能说明当时的选择依据。委派给未推荐但要求等待的角色，异步请求应被拒绝。子任务已返回而父级尚未收到时重启，能查到原成果，补送且不重复执行。这些是待验证的目标。

## 本地复核

在 Orbita 仓库根目录执行。将 `show` 后的路径和 `awk` 行号换成上文引用即可查其他段落。历史差异限于实际产品路径，避免混入 `.versions/` 中的归档副本。

```sh
fleet=/Users/alixeu/project/meybe/agent-fleet
v2=6933ed1d97b5de91d3985b32b16f5d4c3a34afcc
v3=94c9957598cdaa1edc967affafe05e771e852146
orbita=88a2d58fe2ea18b27663604b1102326b822bf855
hub=.pi/harnesses/agent-hub
git -C "$fleet" rev-parse 'v2.2.6^{commit}' 'v3.0.4^{commit}'
git -C "$fleet" show "$v2:.pi/agents/teams.yaml" | nl -ba
git -C "$fleet" grep -nE 'activateFirstValidTeam|resolveSessionRoster|persistActiveRoster' "$v2" -- "$hub"
git -C "$fleet" show "$v3:$hub/dispatch-native-prepare.ts" | awk 'NR>=277 && NR<=319 {print NR, $0}'
git -C "$fleet" log --reverse --oneline "$v2..$v3" -- "$hub" .pi/agents agents package.json
for c in d542a8ab 7cb31fc9 9f452d2a 411a4fe6 16da9691 af2dea0c 4587e254 0907faa3 a252fa3b 18eedb0f 93967177 aff19838
do
  git -C "$fleet" show --stat "$c" -- "$hub" .pi/agents agents package.json
done
git show "$orbita:docs/agent-workflow/README.md" | awk 'NR>=104 && NR<=166 {print NR, $0}'
```
