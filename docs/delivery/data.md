# 模板、项目话题与恢复

## 领域关系

下图首两行是全局库的接入约定。后续关系对应现有运行时。箭头表示创建或关联，不授予访问权。

```text
全局模板库 ── 1:N ── 模板（仅定义，每个模板一个缩略图）
模板 + 目标项目 → 空白话题草稿 → 明确确认 + 目标项目预检 → 根任务
项目目录 ┬─ 普通会话库 → Pi sessionId = thread_id → 消息、待答问题
         └─ 项目库 → 根任务 tasks.id ┬─ data.agent_workflow + agent_workflow_digest
                                   ├─ 子任务 tasks.parent_id
                                   ├─ runs.id（一次执行尝试）→ events.run_id
                                   ├─ events.task_id → Pi 会话、用量、决策回执
                                   ├─ work_nodes → 角色、代次、活动会话
                                   ├─ work_messages → 发送与接收节点及代次、event_id
                                   └─ work_records → 尝试、提交、候选、审查、交付
```

## 边界与证据

- 拖放、点击、键盘选择都只应打开目标项目的新草稿。不得复制模板、启动任务或继承来源对话、快照、工作区和授权。`src/workflow/template.rs` 的 `parse` 解析内联定义并计算摘要。库应只复用定义，拒绝来源项目的文件引用。内联文本本身仍可能包含私密内容，解析器不负责脱敏。
- `src/workflow/handoff.rs` 的 `freeze_workflow` 重新加载文件并检查项目策略。通用文件入口能加载文件，不能单靠模板路径证明它是受信的全局定义。确认时应绑定目标项目和所见定义摘要，变更后重新确认。`start_workflow` 对相同请求可复用未完成任务。独立话题应使用 `start_workflow_request`，每次新建分配新的请求 ID，同一次提交重试沿用原 ID。存储层测试直接创建根任务，不覆盖桌面确认和该入口。
- `src/store.rs` 的 `preserve_workflow` 保护历史快照及来源会话。`src/workflow/handoff.rs` 在根任务入队事务中写入项目元数据，`workflow_request:<摘要>` 指向本次请求的当前任务，`workflow_intent:<任务 ID>` 保存反向绑定、参数摘要及可选待办身份。重新规划和修订任务正文时保留两份记录。`src/workflow/chat/todo.rs` 按来源会话、行号、原文和该行最近一次移除或替换的版本核对待办。`shared_definition_keeps_topic_history_in_each_project_after_reopen` 以两个临时项目保存同一份定义，再在第二个项目使用新版，重开后检查任务归属和新旧快照。目录隔离无法限制本机工具访问。
- `src/schema.sql`、`src/store/project.sql` 定义两种库。`src/workflow/chat/tests.rs` 覆盖普通会话续接，`src/workflow/decision/tests.rs` 覆盖部分回答重启。`src/usage.rs` 的 `agent_usage` 与 `usage_with_subtasks` 分别提供指定任务和含后代的口径。展示时避免重复累计，未知用量不能推断为零。

## 重启和兼容性

`initialize_schema` 在事务中创建新库。已有库保留旧完整项目结构的收件箱和额外表。此次增加仅编译查询的关键列检查，覆盖任务快照、尝试、事件、元数据、节点身份、消息代次和工作记录。继续预编译预算查询。检查不扫描历史行，也不验证全部约束和内容。缺列时拒绝打开并保留原库，不清库、不猜测缺失数据。本次无结构迁移。遇到损坏应停止写入，保留数据库及 WAL 等伴随文件，使用已核对备份在副本上恢复并复验。

回归命令为 `cargo test --locked -p orbita --lib -- store::tests::reopen store::tests::inboxes store::tests::shared_definition store::tests::local_root_reuse store::tests::workflow_binding workflow::template::tests`。修复前 `reopen_rejects_partial_history_without_overwriting_state` 在 `tasks.data` 失败。独立 SQLite 验证在临时文件中逐项重命名五个字段，重开时七条查询检出对应缺列，恢复列名后五次均读回原游标。此验证不覆盖 Pi 或原生窗口。
