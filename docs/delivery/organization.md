# 用 YAML 维护组织

从「设置 → 演示模式 → 打开组织 YAML」选择入口文件可只读预览。预览不会启动模型、派单或改动项目。修改文件后重新打开即可查看。「进入演示」读取随 App 打包的 [Nexus 样例](../../app/assets/nexus/organization.yaml)。

## 从一个文件开始

下例可保存为 `organization.yaml`。`entry`、`delegates`、`owner` 和 `agent:` 后的值都引用稳定的角色 ID。修改显示名不会破坏这些关系。没有规则时可填写空列表。

```yaml
kind: organization
name: 文档小组
description: 一人起草，一人复核。
entry: author
collaboration_rules: []
hook_rules: []
roles:
  - id: author
    name: 作者
    department: 内容
    description: 根据资料起草文档。
    prompt: Draft the document using only the supplied evidence.
  - id: reviewer
    name: 审查员
    department: 质量
    description: 独立核查引文与结论。
    prompt: Verify each claim against the supplied evidence.
hooks:
  - id: review
    owner: author
    name: 交付复核
    event: after_agent
    condition: 作者提交候选文档
    action: 审查员逐条核查引文
    handler: agent:reviewer
```

## 按修改范围拆分

当角色和 Hook 需要分开维护时，把 `roles` 或 `hooks` 下的列表原样移入分片。在入口文件中列出相对路径。分片从 `- id:` 开始，不重复写 `roles:` 或 `hooks:`，也不能继续引用其他分片。下面是相同示例拆分后的入口。

```yaml
kind: organization
name: 文档小组
description: 一人起草，一人复核。
entry: author
collaboration_rules: []
hook_rules: []
role_files:
  - roles/content.yaml
  - roles/quality.yaml
hook_files:
  - hooks/delivery.yaml
```

将 `author` 和 `reviewer` 各自的列表项分别放进 `roles/content.yaml` 和 `roles/quality.yaml`，把 `review` 放进 `hooks/delivery.yaml`。单文件和分片可以混用。内联项优先，随后按清单和文件内顺序追加。不会扫描目录，也不会用后出现的声明覆盖前面的声明。同一所有者、同一事件的 Hook 按声明顺序执行。长提示词可写成 `prompt: ./prompts/author.md`，相对路径从**入口文件所在目录**计算。分享时携带整个目录。

[Nexus 的部门文件](../../app/assets/nexus/roles/engineering.yaml)包含角色职责、提示词、工具和调遣关系。[工具 Hook](../../app/assets/nexus/hooks/tools.yaml)给出了委派目标筛选和失败条件。[交付 Hook](../../app/assets/nexus/hooks/delivery.yaml)给出了按序检查和快捷卡。增加部门只需追加角色文件及清单引用，角色和 Hook 数量均由文件决定。

## 预览与运行

- `department`、`description`、`collaboration_rules`、`hook_rules`、`note` 解释组织结构与意图。Hook 的 `condition`、`action` 和 `shortcut` 用于展示。修改说明文字不会改变执行条件或授予权限。
- `owner` 指定所属角色，全局工作流事件省略它。`event`、`handler`、`tool`、`target`、`matcher`、`async` 等沿用[运行时工作流约定](../agent-workflow/README.md)。例如 `target: senior` 只匹配发往 `senior` 的委派，`handler: agent:architect` 才决定触发后由谁处理。
- 普通调遣和 Hook 调用分开处理。`delegates` 是调遣偏好，不能代替工具授权。角色工具、独立复核、递归保护和项目预检仍由 Runtime 执行。只读预览不检查模型可用性，也不读取提示词文件内容。
- 显式导入工作流时，系统把组织声明转换为普通工作流，解析相对提示词并校验。项目使用冻结后的可执行定义。库中副本不保留部门、快捷卡和分片布局。需要维护源结构时请编辑原 YAML，再显式导入。已有任务重启时不会重读改动后的分片。
- 入口和分片需用普通文件。重复 ID、未知角色引用、无效事件、路径越界及链接会导致加载失败。工具能力和固定处理器由宿主提供，YAML 只能组合宿主已支持的能力。
