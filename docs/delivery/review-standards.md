# 规范审查

以 `c896589e` 为基线，HEAD 无新增提交。审查包含未跟踪文件，无法据此区分既有工作与本轮改动。以下为静态检查，未运行 GPUI 或原生验收。

## 明确违反规范

**交付门禁缺少双项目派单回执。** `app/src/desktop/interaction/global_topics.rs:9,122` 在重开并核对两份冻结定义后输出 `PASS GPUI global-topics`。`check.sh:174` 和 `.github/workflows/orbita.yml:85` 只绑定了另一项 `sidebar` 回执，该测试在确认派单前结束。复核时在两处搜索 `global-topics`，均无匹配。即使侧栏预检通过，也无法从 CI 回执证明实际派单后的历史隔离。按 `AGENTS.md:34,52`、`app/README.md:28` 和 `app/qa/business.md:30`，在 `verify_desktop` 绑定完整测试名与独立标记，并在 CI 核验对应成功行。

## 判断项

**可能的 Duplicated Code。** `src/workflow/threads/sessions.rs:12,59` 两处重复 `IN ('plan','implement','brainstorm_overall','brainstorm_synthesize')`。仅在 `latest` 添加一个无节点阶段，列表会显示该阶段的会话，`binding` 却拒绝解析。建议共用阶段判定，并测试列表返回的会话可在同一修订和代次下解析。

## 其余抽查

`app/src/model/launch.rs:498–618` 在接收预检回包和确认时比对项目、定义与简报。`app/src/engine.rs:288–335` 重新打开目标运行时并核对策略。`app/src/model/stream.rs:54–67` 校验停止请求的代次。上述路径未发现可确认的越权或迟到覆盖问题。
