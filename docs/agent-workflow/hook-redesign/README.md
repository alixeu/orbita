# Hook 调用与验证

配置和派单以[工作流指南](../README.md#hook-顺序和重放)为准。要核对规则为什么命中、阻断或等待，可按以下顺序检查。

1. 从[桌面操作路径](desktop.md)确认选中的角色、事件和目标，区分草稿试算与已派单任务的冻结定义。
2. 对照 [Rust 运行时](runtime.md)检查声明顺序、同步等待、异步登记和恢复时的回执。正式交付还需核对入口角色的检查和终审。
3. 对照 [Pi 事件](pi.md)和[采样机制](../hook-capabilities.md)区分工具执行、阻止和临时推理。升级 Pi 后可以用[交叉核验记录](evidence.md)中的本地探针复测。

## 设计依据

[工作流对照](../../agent-workflow-comparison.md)、[Hook 交互调研](../hook-ux-research.md)和 [Claude Code 事件分析](claude-code.md)记录了外部系统的行为，不能用作 Orbita 的配置规范。
