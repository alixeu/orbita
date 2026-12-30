# 集成编译检查

基于 `c896589e` 的共享工作区持续有并行修改。共享构建目录排队后取消等待，改用临时目录克隆依赖缓存。两次 `cargo check --locked --offline --workspace --all-targets` 均退出 101。`target/qa/integration-isolated.log` 首次记录桌面二进制 15 个错误、测试目标 31 个。`target/qa/integration-retry.log` 复查分别为 18、33 个，目标间存在重复诊断。`target/qa/integration-check.log` 仅记录锁等待。

|复查位置（相对于 app/src）|需协调的修复|
|---|---|
|`desktop/inspector/role.rs` 46–61|将折叠状态的模型说明移出 `glyph` 参数列表，在构建 `form` 的独立语句中添加。图标只接收名称、尺寸、颜色。|
|`desktop/sidebar.rs` 45、153 和 `desktop/sidebar/mini.rs` 163|使用 `orbita_app::engine` 下的 `Summary` 与 `timeline::history_page`，导入 `crate::desktop::ui::avatar`。|
|`desktop/live/timeline.rs` 224|迭代项已拥有索引，使用 `(k, i)`。|
|`desktop/work/launch.rs` 12、`model/demo.rs` 189|显式处理 `Source::Todo`，保留待办来源语义。|
|`desktop.rs` 294、335，`model/launch.rs` 415，`model/details{,/sources}.rs`，`showcase.rs` 及测试|统一移除失效的 `playing`、`Replay`、`Seek`、`Scrub` 和旧回放断言，按当前运行视图验证。测试还涉及 `desktop/operations.rs`、`model/demo/tests.rs`、`model/details/drafts_tests.rs`、`showcase/tests.rs`。|

首次缺失 `global_topics` 模块和 `Response::Source` 参数数量问题在复查中未再报告。角色模型选择器由 `src/workflow/roles.rs` 的 `model_profile` 解析，`src/workflow/hook_agent.rs` 使用同一解析入口。编辑器 `model/studio/rules/declaration.rs` 与 `workflows/hooks.rs` 的三参数声明接口一致。侧栏拖放和加号选项目均调用 `compose_topic`，提交调用 `prepare_topic`，再由启动页预检及确认。运行主题点击通过 `Action::OpenRun` 调用 `engine::inspect`。这些为静态核对，未执行交互、持久化或真实模型验收。
