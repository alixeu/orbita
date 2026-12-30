# 工具语义目录与 Hook 字段契约

桌面编辑器和执行器共用 `orbita::workflow::semantics`。`catalog()?` 和 `rt.tool_semantics()?` 返回同一份 `&'static BTreeMap<String, Tool>`。进程首次访问时校验内置的 [YAML](../../assets/tool-semantics.yaml)。加载失败时拒绝语义规则。无需读取项目文件、启动 Pi 或创建任务。

```rust
use orbita::workflow::semantics::{catalog, Action, Operator, Source, Stage};
use serde_json::json;
let tools = catalog()?;
let write = &tools["write"];
let stage = Stage::After;
for source in [Source::Input, Source::Context, Source::Outcome, Source::Receipt] {
    if let Some(fields) = write.fields(stage, source) {
        for (key, field) in fields {
            if field.operators().is_empty() { continue; }
            let _ = (json!(source), key, &field.label, field.editor, &field.schema);
        }
    }
}
let path = write.field(stage, Source::Input, "path").unwrap();
let op: Operator = serde_json::from_value(json!("equals"))?;
assert!(path.matches(&json!("src/lib.rs"), op, &json!("src/lib.rs"))?);
let send = &tools["thread_send"];
assert_eq!(send.action, Some(Action::ThreadSend));
let _ = (&send.inputs, &send.receipts);
let notify = &tools["notify_local"];
assert_eq!(notify.action, Some(Action::NotifyLocal));
assert!(notify.triggers.is_empty());
assert_eq!(notify.inputs["recipient"].schema["enum"], json!(["local"]));
# Ok::<(), anyhow::Error>(())
```

`Stage::Before`、`Stage::After` 对应 `before_tool`、`after_tool`。字段键由 `Source` 的 serde 名称、点号和字段名组成。执行器按固定键取值，禁止把配置当 JSONPath 求值。示例条件为 `{"field":"input.path","op":"equals","value":"src/lib.rs"}`。`Field::matches` 对无效操作符和非法比较值返回错误。缺失的实际值用 `Value::Null`，未知状态、类型不符和空值即使在 `not_equals` 下也不匹配。

| 条件字段 | 数据来源 | 可用时机 |
| --- | --- | --- |
| `input.path`、`input.role` 等 | 当前工具实参 | 前后 |
| `context.role`、`context.thread_id`、`context.task_id`、`context.run_id`、`context.call_id`、`context.parent_call_id` | 宿主核对的调用身份，嵌套调用关联父 ID | 前后 |
| `outcome.status` | 执行结果 `succeeded`、`failed`、`cancelled`，仅在宿主提供对应状态时匹配 | 后 |
| `receipt.status`、`receipt.delivery` 等 | 本次工具的业务回执 | 后 |

`Field::reference(value)` 只返回可引用的标量。敏感字段、正文、原始错误和未采集的值不能插入消息。可用枚举取 `field.schema["enum"]`。`Tool::inputs` 提供实际调用参数的编辑器、必填性和约束，`Tool::receipts` 描述可能返回的字段。动作返回值不能作为触发字段。`thread_send` 的 `to` 由运行时从已选接收方解析，不能把角色名当成会话授权。`delivery` 的 `queued`、`steer`、`recorded` 都不能证明接收方已读。实际观察状态另查邮箱记录。`delegate_task` 的 `staged` 仅代表预留，须等正常结算、调度核验及启动记录。Pi 未暴露的结果不能根据文本或缺省值推断。

## 注册与验证

[加载器](../../src/workflow/semantics/load.rs) 从真实的 [协作工具](../../src/workflow/tools.rs) 和 [委派](../../src/orchestration/delegation.rs) 构造参数约束。工作流使用整数回复编号，读取消息支持整数和字符串，普通聊天对此有不同限制。角色范围取执行时的冻结定义。Pi 原生参数来自固定版本的工具工厂，快照仅去掉描述。`codemode` 保留在 Pi，会话扩展和开发环境工具不进入目录。

```sh
cargo test --locked -p orbita --lib workflow::semantics
node src/workflow/semantics/native.mjs
```

第二条命令需要已准备的 `tests/offline` 依赖。升级 Pi 时先检查 `node src/workflow/semantics/native.mjs --print` 与 `src/workflow/semantics/native.json` 的差异，复核后更新快照。新增工具要注册真实 schema 和语义行，核对实际回执并增加契约测试。缺少声明、重复声明、字段漂移或类型不符都会阻止目录加载。

## 本地通知与权限

`catalog()?["notify_local"]` 是单独的动作适配器，不能触发规则。声明使用 `handler: tool:notify_local`、`async: true` 和 `recipient: local`。`local_notification()` 提供固定脚本的 SHA-256、可用宿主事件、接收方约束和审计状态。事件来自宿主，用户无法填写命令、文件路径、脚本正文或自定义参数。`reserved` 只代表已占用预算，`delivered` 才表示本地写入成功。执行、计数和实际回执见[受控扩展](extension.md)。

动作默认关闭。目录的 `action` 只描述适配器。真实执行仍须逐次检查项目、任务、快照、会话、目标、权限、预算、取消和防重入。原生 `bash` 只允许观察，绝不接受来自 YAML 的命令、脚本路径或授权。
