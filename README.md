<h1 align="center">
  <img src="assets/orbita.png" alt="" width="64" valign="middle" /> orbita
</h1>

<p align="center">
  <img src="https://img.shields.io/badge/macOS_26+-Apple_silicon-147CE5?logo=apple&amp;logoColor=white" alt="macOS 26+ · Apple silicon" />
  <img src="https://img.shields.io/badge/Rust-GPUI-323232?logo=rust" alt="Rust + GPUI" />
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MITNC--1.1-147CE5" alt="MITNC-1.1" /></a>
</p>

<h2 align="center">从一次对话开始，把团队分工保存为工作流</h2>

<p align="center">
  在 Mac 上和 Pi 一起读代码、查问题。需要多个 Agent 协作时，<br />
  从当前会话派单，跟踪每个角色的进展，逐版审阅成果。
</p>

<p align="center">
  <strong><a href="#快速开始">快速开始</a> &nbsp;·&nbsp; <a href="app/README.md">桌面端指南</a> &nbsp;·&nbsp; <a href="docs/agent-workflow/README.md">工作流指南</a> &nbsp;·&nbsp; <a href="docs/rust-api.md">Rust API</a></strong>
</p>

<p align="center">
  <img src="docs/assets/readme/hero.png" width="100%" alt="orbita 界面示意图，左侧为导航，中间为登录测试排查对话，右侧为任务进度" />
  <br />
  <sub>本页界面与动图均为占位示意，后续将替换为实际截图和录屏。</sub>
</p>

## 功能

<table>
<tr>
<td width="50%" valign="top">

### 在目录里直接提问

<img src="docs/assets/readme/chat.gif" width="100%" alt="在目录里直接提问（演示占位）" />

「登录测试为什么失败？」选一个可信目录就能问 Pi。接着让临时助手核对会话过期逻辑，结果会回到原对话。普通会话无需 Git 或项目配置。

[开始对话 →](app/README.md#操作)

</td>
<td width="50%" valign="top">

### 把分工存成模板

<img src="docs/assets/readme/workflow.gif" width="100%" alt="把分工存成模板（演示占位）" />

让一个角色定位问题，另一个负责修复，再由独立角色复核。你可以自己搭建，也可以让 Pi 根据对话起草。保存后，同一套分工能在多个项目里复用。

[起草工作流 →](docs/agent-workflow/README.md#从空白起草)

</td>
</tr>
<tr>
<td valign="top">

### 跟踪每次委派

<img src="docs/assets/readme/activity.gif" width="100%" alt="跟踪每次委派（演示占位）" />

从会话把修复任务交给工作流，继续在原会话里讨论。打开任务详情，用角色关系图看谁在做什么，沿时间轴查看消息、待答问题和执行记录。

[了解角色协作 →](docs/agent-workflow/README.md#协作与事件处理)

</td>
<td valign="top">

### 逐版审阅成果

<img src="docs/assets/readme/review.gif" width="100%" alt="逐版审阅成果（演示占位）" />

对比修复前后的改动，核对这一版的独立复核结果。如果漏掉了过期会话的测试，可以退回修订。满意后再批准并归档。

[查看交付流程 →](app/README.md#操作)

</td>
</tr>
</table>

## 快速开始

在搭载 Apple 芯片、运行 macOS 26 或更高版本的 Mac 上，准备稳定版 Rust、Xcode 命令行工具、Git、Python 3 和 npm。在仓库根目录运行以下命令。

```sh
npm install -g @earendil-works/pi-coding-agent@1.12.0
cargo run --locked -p orbita-app
```

已有 `pi` 1.12.0 可跳过第一条命令。[打包版](app/README.md#安装和首次启动)已内置 Node.js 和 Pi。

> [!IMPORTANT]
> 只在可信环境中运行。启用工具的 Agent（包括审核员和 Agent Hook）能以当前系统用户的权限执行命令、读写项目外的文件。Git 工作树无法隔离这些权限。请隔离敏感文件与凭据，谨慎处理外部输入。[了解本机权限与调用记录](docs/agent-workflow/README.md#pi-codemode)

打开「设置」登录 Pi，选择模型并点「检测模型」。然后进入「会话」→「选择目录」，选中项目，发送第一个问题。

### 先用一个自己的角色

从侧栏打开「协作库」。这里的角色、能力、Hook 和团队保存在本机，跨项目复用。请把工作方法写进库，把本次资料留在消息里，避免把凭据写进指令。

1. 在「角色」点「新建角色」，填写名称和工作说明。也可以输入「建一位原话核对员，区分访谈原话、作者解释和待证实的推测」，点「起草角色」。核对模型、能力和指令后点「保存到协作库」。在「能力」可给实际工具取名、填写使用指引。
2. 在「Hook」新建「聊天输入框」动作，选择这位角色，要求「标出没有原话支持的推断」，选「仅旁注」。处理角色的模型须留空跟随 Pi 默认模型，或填写完整的 `provider/model`，启用时不能用项目别名。快捷键填 `j`，选「启用」并保存。留空可只用菜单。要停用时选「暂停」并保存。
3. 回到聊天输入框，选中文字后按 ⌥⌘J 或从 Hook 菜单触发。没有选区时会发送整段草稿。模型还会收到角色工作说明和处理要求，不附聊天历史或附件，不使用工具。处理中可点「取消」，输入框聚焦时也可按 Esc。旁注只供查看。若选「预览后替换」，点「采用」才改稿，可立即撤销，发送仍由你决定。

团队、Hook 和工作流也可用一句话起草。协作库的一句话起草和未指定模型的输入框动作使用 Pi 全局默认模型。未设置默认值且只有一个可用模型时，就用该模型。发送前会显示具体的 `provider/model`，本次请求只使用这个模型。若默认模型尚未解析，首次按快捷键只打开菜单，核对模型后再触发。

协作库起草会发送要求和[对应的目录信息](docs/agent-workflow/README.md#从协作库起草)。起草和处理草稿都可能把内容发给模型服务并计费，取消无法收回已发出的内容。

**分享与导入。** 选中角色、能力、Hook 或团队，点「分享副本」，检查指令和依赖中的私密内容后手动复制 JSON。Orbita 不代发，也不自动附带会话历史、项目资料、凭据或审批。接收方点「导入副本」，粘贴后点「检查副本」，核对来源、模型和规则再点「确认导入」。

[导入](src/workflow/library/exchange.rs)只复用完全相同的依赖，不覆盖已有条目。同一副本内可以有同名但 ID 不同的配置。新增条目与本机同类条目重名或 ID 冲突、缺少依赖、夹带无关条目或检测到疑似凭据时，会拒绝导入。导入不授予权限，输入框 Hook 暂停且快捷键清空。

### 在会话里选人

打开「团队」，选角色或团队，临时增减后点「应用名单」。这一步不发消息。想复用临时名单，可点「另存为团队」，在草稿中修改预填的团队名后保存。

协作库名单只有一人时默认点名，多人时默认由「助手协调」，可直接回答或按需派单。点名多人时，每人收到相同的消息和附件，独立作答。连续的只读成员可在并发上限内同时工作，有写入或 Shell 权限的成员单独执行。角色和任务按点名顺序排列，回复按实际提交顺序显示。点名不会自动附带整段聊天历史，成员仍可加载项目上下文并使用获准工具。若其他窗口替换了名单，旧点名会被拒绝，刷新后请重新选人。

若另一窗口修改了同一聊天草稿，自动保存会暂停，点「备份本稿并载入磁盘稿」可先将当前正文、收件人和附件存为本机 JSON，再载入另一窗口的版本。备份含原文，请妥善保管，需取回文字时按提示路径手动复制（macOS 默认 `~/Library/Application Support/orbita/chat-drafts/backup-*.json`）。

库角色的模型留空时跟随会话。应用名单时，项目别名按当前项目解析为 `provider/model` 并固定在名单中，无法解析则拒绝应用。从模板选人会沿用会话模型，保留模板明确设置的工具限制。「仅回复」模板的成员不使用可选工具。聊天意见不能代替工作流的独立复核。

库中条目的「使用位置」显示库内引用，不提供调用历史。改动不会自动更新已应用的名单、工作流副本或已派助手。已用旧版「仅回复」模板组队的会话，需重新应用模板才会采用新的工具限制。要复用团队交付，在角色或团队详情点「起草工作流」，核对入口和交付前的检查。

在回答下点「选取原文」，拖选文字或点「选首句」，用「上一句」「下一句」切换选句。核对后点「选段加入草稿」或「选段交给工作流」。收起后可引用全文。引用带有来源会话和消息 ID，仍需另行发送或确认派单。用回答派单默认只传简报。勾选「关联原会话」后，工作流才可按需读取完整原会话并回传进展和结果。

### 第一次派单

1. **保存模板**　在「想让团队完成什么？」填写目标。自定义目标可点「本地生成草稿」或「用已有团队起草」，再选「仅文档」或「含代码」。也可点「用模型设计团队」并核对发送内容。若需沿用对话上下文，选「在会话中起草」。核对角色、模型和 Hook，校验后保存模板。
2. **选择项目**　回到会话点「交给工作流」，选择模板和已有基线提交的 Git 主工作区根目录。如果缺少配置，点「创建 .loop.toml」，再核对[允许修改的路径和检查命令](docs/rust-api.md#显式派单与推进队列)。
3. **确认派单**　填写简报，核对发布要求后点「运行预检」。点「确认派单」才会入队并冻结本次定义。此后编辑模板只影响新任务。
4. **推进与审阅**　点「推进一轮」后，在运行页的「更多运行操作」中查看「任务详情」，有问题或待办时可进入「待决策」或「待办操作」。对于「已交付 · 可选定稿」的方案，可退回修订，或依次点「批准并归档」→「核对操作」→「确认执行」。看到「等待本地归档」后再推进一轮，确认状态变为「已完成」。

**队列范围**　「推进一轮」和「连续推进」会处理整个项目队列。只想重试当前失败时，等到允许重试后点「重试本轮」。意外中断时请按[恢复指南](app/README.md#重试与恢复)操作。

**GitHub 同步**　启用 GitHub 编辑器的项目即使没有要求强制发布，触发 `github_sync` Hook 后也可能同步内容。派单前请检查模板中的 [Hook 规则](docs/agent-workflow/hook-redesign/README.md)。

## 开发文档

- [接入 Rust 库](docs/rust-api.md) · [续接会话](docs/rust-api.md#新建与续接普通会话) · [派单与调度](docs/rust-api.md#显式派单与推进队列) · [展示待办与成果](docs/rust-api.md#显示待办与成果)
- [项目术语](CONTEXT.md) · [Pi 工具与权限](docs/pi-native-reuse.md) · [本机通知](docs/delivery/extension.md) · [存储与恢复](docs/sqlite-alternatives.md)
- [单角色工作流示例](docs/agent-workflow/README.md#单角色回复) · [打包指南](docs/delivery/packaging.md) · [工程交付记录](docs/delivery/README.md)

## 构建与回归测试

在仓库根目录按目标选择命令。两个 Cargo 包共用 `Cargo.lock` 和 `target/`。离线测试和打包另需 Node.js 22.22.3、npm 和 Python 3.12。首次下载依赖需要联网。

| 目标 | 命令 | 范围与输出 |
| --- | --- | --- |
| 仅测运行时 | `sh check.sh core` | 测试 `orbita` 的全部目标，无需编译 GPUI |
| 日常回归 | `sh check.sh` | macOS 测整个工作区，含集成测试。其他系统默认只测运行时 |
| 准备依赖 | `sh check.sh prepare` | 按 [npm 锁文件](tests/offline/package-lock.json)安装测试用 Pi，编译工作区测试但不运行。下两项需先准备依赖 |
| 离线回归 | `sh check.sh offline` | 运行 Node、Python 和 [Pi RPC 集成测试](tests/workflow_pi.rs) |
| 生成发布包 | `sh check.sh package` | Apple 芯片 Mac 上运行工作区和离线检查，再打包校验。默认输出 `target/macos/orbita.app` 和 `target/macos/orbita.dmg` |
| 打包验收并留存记录 | `sh check.sh accept` | Apple 芯片 Mac 上自动补齐依赖，在独立主目录中完成测试与打包。每次新建 `target/qa/accept.*/`，内含 `sources.sha256`、`report.txt` 和 `check.log`，成功后在其 `macos/` 下取应用和磁盘映像 |

另可在准备依赖后运行 `cargo test --locked --offline -p orbita --test team_selfcheck -- --ignored --nocapture`。[团队自检](tests/fixtures/team-selfcheck/run.py)用固定版本的 Pi 和本机模拟模型，分别点名一位和十位成员执行同一套 [Node 测试](tests/workflow-tools.cjs)，核对会话、工具回执和逐项结果。成员都有 `bash` 权限，分片串行执行。耗时和并发记录只反映这组测试，不能据此判断模型质量或并行加速。

两个打包命令都使用本机临时签名，未经过 Apple 公证。

打包校验用 `--check-startup` 检查空库启动和重新载入项目。[托管 CI](.github/workflows/orbita.yml) 另做[原生窗口冒烟测试](app/qa/business.md#packaged-smoke-in-hosted-macos-ci)，仅验证窗口可见性和尺寸。

常规桌面改动不写自动化测试。按[人工验收流程](app/qa/business.md#manual-window-checks)，经授权后用后台 Computer Use 在隔离环境中操作内含 Node 和 Pi 的完整应用包，核对界面结果、业务记录与重启后的状态。上述命令不执行这一步。

## 许可证

orbita 采用 [MIT + No Capture License（MITNC-1.1）](LICENSE)。符合条件的用户可以商用、修改和再分发。该协议对特定主体设有限制，属于源码可用许可，不符合 OSI 的开源定义。
