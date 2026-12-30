# 接入 orbita Rust 库

在宿主的 `Cargo.toml` 中加入本地依赖，路径按两个仓库的相对位置调整。实际对话和任务执行通过 RPC 调用外部 `pi`，需要可用的模型和凭据。离线校验工作流无需启动 Pi。

```toml
[dependencies]
orbita = { path = "../orbita" }
anyhow = "1"
serde_json = "1"
```

## 新建与续接普通会话

```rust
use anyhow::{Context, Result};
use orbita::workflow::chat;
use serde_json::Value;
use std::path::Path;

pub fn ask(dir: &Path) -> Result<Value> {
    let first = chat::turn(dir, None, None, Some("登录测试为什么失败？"), None, false)?;
    let id = first["thread_id"].as_str().context("缺少会话 ID")?;
    if first["waiting"] == true {
        return Ok(first);
    }
    chat::turn(dir, Some(id), None, Some("请助手核对过期会话的处理。"), None, false)
}
```

- `thread` 传 `None` 每次都新建。保存返回的 `thread_id`（Pi 的 `sessionId`），后续在同一目录用 `Some(id)` 续接。第三个参数指定模型，最后的 `suggest` 设为 `true` 时可能额外请求一次模型生成追问建议。
- **只读查看**用 `workflow::chat::source_history(dir, root_id, source_id)?`。读根会话时两个 ID 相同，读助手时传同一根会话树中的助手 `thread_id`。目录或归属不符会报错。此调用不建库、不启动 Pi、不恢复中断执行。查看等待答复的助手时，待答问题仍在根会话的 `decisions` 中。根会话历史含 `messages`、`plan`、`tasks`。若用 `chat::turn` 且 `message` 和 `answer` 都传 `None`，可能恢复工作并执行工具。完成一轮后可读取 `text` 和 `usage`。
- 返回历史中，`model` 是会话选择，`reported_model`、`thinking` 和 `usage` 来自最近一次运行的完成记录，缺失时不沿用上一轮。按 `messages` 的从零开始的下标字符串查 `work`，可读对应回复的 `model`、`thinking` 和 `usage`。Pi 报告上下文时用 `usage.contextTokens` 和 `usage.contextWindow`，总用量不能代替当前占用。
- 流式调用先用 `chat::stream_pair()` 取得控制端和流，再用 `stream.with_thinking(Some("high".into()))?` 指定强度。调用流的 `turn` 时须传已有的 `Some(thread_id)`。Pi 未确认显式指定的模型或思考强度时会报错。
- `waiting` 为真时按实际的 `request_id`、题头和选项原文构造 `answer`，例如 `{"request_id":"…","answers":[{"header":"存储","selected":["SQLite"]}]}`。用 `chat::turn(dir, Some(id), None, None, Some(&answer), false)` 答复。

普通会话和临时助手直接在所选目录工作。Pi 可按本机信任设置读写文件、运行命令。临时助手的记录只属于会话，不进入项目调度器。

## 保存会话团队

将[恢复步骤核查示例](agent-workflow/README.md#从空白起草)保存为宿主项目根目录的 `recovery.yaml`。将下面的代码放入宿主的 `src/main.rs`，在该目录运行 `cargo run`。每次运行都会新建一个可续接的空会话，保存团队并打印会话 ID 和名单，不启动 Pi。

```rust
use anyhow::{Context, Result};
use orbita::workflow::{chat, config};

fn main() -> Result<()> {
    let dir = std::env::current_dir()?;
    let snapshot = config::load(&dir.join("recovery.yaml"))?;
    let ids = [String::from("auditor")];
    let history = chat::set_team(&dir, None, Some((&snapshot, &ids)))?;
    let id = history["thread_id"].as_str().context("缺少会话 ID")?;
    println!("{id} {}", history["team"]);
    Ok(())
}
```

传入 `config::load` 返回的完整快照和至少一个不重复的角色 ID。已有根会话空闲时，第二个参数改用 `Some(id)` 可替换名单，用 `chat::set_team(&dir, Some(id), None)?` 清空。返回值是完整会话历史。`team` 为 `null` 或含名称 `name`、角色列表 `roles`、是否来自协作库 `library` 和名单摘要 `digest` 的对象。每个角色含 `id`、`name` 和可选的 `description`。已派助手看 `tasks` 中的 `role`、`role_name`，名单和任务摘要均不含指令。

用同一 ID 调用 `chat::turn` 后，根会话可用 `delegate_task.role` 指定 `auditor`，省略时仍委派通用助手。该助手的意见不能充当工作流复核回执。详见[会话团队](agent-workflow/README.md#会话团队)。

### 从协作库选人

`chat::set_team` 复用模板角色的身份、指令和显式 `tools` 限制。省略 `tools` 时沿用会话工具，但 `outcome: reply` 即使省略该字段也关闭全部可选工具。要同时带入库角色的模型和思考强度，用 [library::Shelf](../src/workflow/library.rs) 展开所选成员，再调用 `set_library_team`。以下函数使用库中第一个已保存的团队创建空会话。

```rust
use anyhow::{Context, Result};
use orbita::workflow::{chat, library};
use serde_json::Value;
use std::path::Path;

pub fn use_team(root: &Path, repo: &Path) -> Result<Value> {
    let shelf = library::load(root)?;
    let team = shelf.teams.first().context("请先保存团队")?;
    let snapshot = shelf.chat_snapshot(&team.name, &team.members)?;
    chat::set_library_team(repo, None, &snapshot, &team.members)
}
```

`root` 是本机协作库目录，`repo` 是会话目录。新增条目用 `library::new_id()`，修改副本后调 `library::save(root, &previous, &next)?`。若磁盘内容已变化，重新加载再核对。起草工作流用 `shelf.definition(&team.name, &team.members)?` 取得可编辑定义，不会自动补终审。

点名时保留用户选人时的根会话历史 `history`。从同一份历史中取会话 ID、`team.digest` 和根会话的 `model`。将后两项原样填入 `chat::InvitationContext`，模型未设置时传 `None`。收件人须为当前名单中不重复的角色 ID。

```rust
use anyhow::{Context, Result};
use orbita::workflow::chat;
use serde_json::Value;
use std::path::Path;

pub fn invite(repo: &Path, history: &Value, message: &str, recipients: &[String])
    -> Result<chat::ChatOutcome>
{
    let id = history["thread_id"].as_str().context("缺少会话 ID")?;
    let expected = chat::InvitationContext {
        team_digest: history["team"]["digest"].as_str().context("缺少名单摘要")?,
        model: history["model"].as_str(),
    };
    let (_control, stream) = chat::stream_pair();
    stream.invite(repo, id, None, message, recipients, expected)
}
```

会话须空闲。其他窗口更换名单后，旧摘要会被拒绝。若本次未显式指定模型且至少一位收件人跟随会话，运行时还会核对根会话的模型选择，包括从未设置变为已设置的情况。核对失败时刷新历史并让用户重新确认收件人和模型，不能自动重发。由助手协调则用 `chat::turn`。

## 显式派单与推进队列

准备一个有基线提交的 Git 主工作区，在根目录放置普通文件 `.loop.toml`。下面是 Rust 项目的示例，检查命令应替换成项目真实的验收步骤。

```toml
[project]
allowed_paths = ["src/**", "tests/**"]

[checks.test]
argv = ["cargo", "test", "--locked"]
```

`path` 指向用户保存并选定的 JSON 或 YAML 文件，建议传绝对路径。预检按当前项目和发布要求检查准入，不创建任务或工作树。用户确认派单后，`start_workflow` 重新读取并冻结定义。保存返回的 ID 再调度。

```rust
use anyhow::Result;
use orbita::Runtime;
use serde_json::Value;
use std::path::Path;

pub fn preflight(repo: &Path, path: &Path, publish: bool) -> Result<Value> {
    Runtime::open(repo)?.preflight_workflow(path, publish)
}

pub fn enqueue(repo: &Path, path: &Path, brief: &str, publish: bool) -> Result<String> {
    let task = Runtime::open(repo)?.start_workflow(path, brief, publish)?;
    Ok(task.id)
}
```

从回答派单默认只传简报，用 `start_workflow`。用户选择「关联原会话」后，使用 `chat::launch_with_publication(repo, thread_id, brief, path, publish)?`。`repo` 是原会话目录，返回的 `task_id` 用于查询队列。原会话可继续对话并接收 `workflow_updates`。`publish` 为 `true` 时，入队即明确要求发布，进入发布等待后可以登记同步，核验本版回执后才能完成。传 `false` 时，只有实际命中 `github_sync` Hook 才首次登记可选自动同步。

用 `chat::todo_links(repo, thread_id)?` 只读查询聊天事项关联的当前任务。`retry_hold` 为 `unconfirmed_exit`（取消后尚未确认退出）、`unavailable`（原任务、工作流快照或停止记录损坏，无法核实）或 `decision`（仍有问题待答复或待决定，包括 `waiting` 阶段的待答问题）时，不能对同一事项重新派单，可用 `task_id` 查看原任务。`retry_hold` 缺省或为 `null` 只表示没有这些额外限制。若为 `unavailable`，即使 `phase` 为 `done`，`completed` 仍为 `false`，不能据此将会话中的事项标为已完成。

外部渠道和项目扫描须在 `.loop.toml` 的 `[workflows]` 中单独绑定项目内的定义文件。未绑定的触发器不能派单。

`let rt = Runtime::open(repo)?;` 打开项目后，若只想重试当前失败，用 `rt.retry_local_once(id, failed_event)?` 传入完整任务 ID 和本次失败事件 ID。若要推进项目，用 `rt.run_local_once()?` 恢复并推进一轮本地项目队列，可能处理其他任务。需要外部渠道时，将 `orbita::Channel` 放入 `BTreeSet` 并调用 `rt.run_channels_once(&selected)?`。空集合等同于本地一轮。Pi 和项目检查仍可能联网。**工作树只隔离 Git 文件状态，检查脚本仍有宿主用户的系统权限。**

## 显示待办与成果

用 `rt.workflow_status(id)?` 只读刷新进展，不会推进队列。`needs_attention` 仅供筛选，不能据此授权重试。任务已取消时，`unconfirmed_worker_count` 是尚未确认退出的执行者数量。仅当已有停止记录损坏、无法核实时，该值为 `null`，此时 `damaged`、`read_only` 和 `needs_attention` 均为 `true`。

`workflow::activity::read(&rt, id)?` 返回当前协作关系与消息，`workflow::results::read(&rt, id)?` 返回成果版本、对比和用量。每次操作后重新读取。

- 结构化问题用 `workflow::decision::pending` 和 `answer` 展示与答复。其他操作取自 `workflow::actions::list`。按 `input` 收集输入，按 `confirm` 请求确认，将原 `token` 和输入传入 `apply`。以返回的 `Task.id` 为准。
- 本地根任务成功交付后，运行时会核对快照、同步 `after_workflow` 处理器 `offer_handoff` 的回执和交付证据。只有验证通过，才可能出现后续工作流操作。用户自行选择目标副本并填写简报。批准成果不会自动启动其他工作。

## 离线验证

本地已有 Cargo 依赖时，在本仓库运行[接口测试](../tests/workflow_api.rs)，覆盖无配置会话、定义预览、交接、强制发布和损坏快照的拒绝路径。

```sh
cargo test --locked --offline --test workflow_api
```

完整的[离线回归](../README.md#构建与回归测试)使用临时目录和本机回环地址提供预设模型响应，无需真实模型凭据。它验证跨进程续接、助手委派和独立复核。桌面派单、失败重试和交付另行手工验证。
