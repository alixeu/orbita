# Pi 模型接入验证

## 本机真实推理

用临时的 MLX 环境加载 [Qwen2.5-0.5B-Instruct 的 4 位权重](https://huggingface.co/mlx-community/Qwen2.5-0.5B-Instruct-4bit/tree/a5339a4131f135d0fdc6a5c8b5bbed2753bbe0f3)。模型文件 SHA-256 为 `ddffab9cbc7bf6dde941c6724841eeca8981fcfa81ca20ff8efff1396326d153`。使用 MLX 0.33.0、mlx-lm 0.29.1 和 Apple GPU，测试时关闭 Hugging Face 联网与遥测。测试模型和 Python 环境不会随 DMG 安装。

`target/qa/real-local-model.py` 用本机 HTTP 接口把 Pi 的消息和工具定义送入模型的对话模板，逐段返回 MLX 实际生成的文本及用量。服务只监听 `127.0.0.1` 的随机端口。请求使用临时 HOME、全新的 Pi 配置、合成输入和安装副本内置的 Pi 1.12.0。未向外部模型发送请求。

- `target/qa/real-chat.rs` 通过运行时的 `stream_pair` 和 `ChatStream::turn` 从普通无 Git 目录发起提问。第二个进程追问第一轮自行车的颜色，模型答复为 `The bicycle was red.`。第三个进程只读重开同一会话，四条消息完整，累计两次推理。会话 `823afc45d64540b187eff61044279151` 的两个回复在结束前分别读到 8 和 5 批正文，输出用量分别为 9 和 6 个 token。
- `target/qa/real-workflow.rs` 在另一临时 Git 项目预检并派发 `outcome: reply`，运行时实调一次无工具模型。任务 `c21cca339802494791139f707e38a433` 达到 `done`，重开后核对模型、会话、用量和文本。相同请求重放只返回原任务。输入 84、输出 64 个 token。小模型没有严格遵循只写一句话的要求。
- 两次早期测试都得到完整回复和零个预览批次。`target/qa/chatrpc-shape-red.log` 记录 Pi 在 `message_start` 发送角色，在 `message_update` 只发送 `usage` 和 `assistantMessageEvent`。原先对每帧检查角色导致公开正文被忽略。按真实格式修改现有夹具后，两个原有回归都失败。`src/workflow/chat/driver/stream.rs` 改为只提取 `text_delta`，仍拒绝显式非助手角色，未读取思考片段。修复后的原始探针记录为 `target/qa/local-inference-green.log`，回归结果见 `target/qa/chat-stream-{red,green}.log`。

本次只核实这一款本机模型的生成、流式读取和单角色工作流。没有使用个人账号或付费密钥。可调思考强度、外部服务、工具选择能力和多角色复核不能由这组推理证明。

## 通过桌面控件复核

在临时工作目录向测试二进制加入一次性 GPUI 驱动，使用桌面的真实输入、发送、重开和停止控件。测试仅通过 `Driver` 发送事件，使用正常时钟及重绘，未手工改写 Model。为让短回复跨越多帧，本机服务对每段真实输出增加 90 ms 传输延时。GPUI 的 TestPlatform 没有原生窗口。

最初增量可见，结算后两个消息气泡均不可见。`target/qa/real-controls-debug3.log` 记录助手正文顶部为 −106 px，可视区域顶部为 113 px。只指定最大宽度时，标签的换行高度与滚动范围计算不一致。将聊天气泡宽度明确为内容区的 88% 后重新运行。延长现有离线测试的两句对话也复现了同一问题，见 `target/qa/chat-long-red.log` 和 `target/qa/chat-long-green.log`。

修复后的 `target/qa/real-controls-green.log` 记录正常尺寸下发送后出现 5 个不同的预览文本，最终回复完整可见。第二个进程在紧凑尺寸重开，核对原回答及未发草稿，发送下一轮，在两个可见增量后点击停止。Pi 断开生成流，前一轮回答保留。本次没有把本轮被打断的预览当成完整回复保存。

另外通过 `attach-text` 选中临时文本附件再修改磁盘内容。服务收到的是附加时的文本，消息气泡保留文件名，发送完成后输入框取消附加。随后通过预测设置开启预测，下一次模型请求携带的工具数为零，控件上可见灰字，Tab 接受及撤销有效。详见 `target/qa/real-drafts.log`。小模型对颜色的回答包含未执行的工具调用文本，预测给出了不相关的颜色。两者只证明传输及控件行为，未通过答案质量检查。没有将文本算作工具调用或业务成果。

## 上一轮安装副本的真实模型复测

取自 `accept.ZNSsk5` 的 DMG 经第二次独立复制及卸载后，测试进程只从 `Delivery Install.rbPfOM/orbita.app/Contents/Resources/runtime/bin` 和系统目录查找命令。Rust 探针链接本轮运行时代码，临时桌面二进制使用相同的产品源码，附加了内存控件驱动。没有将测试程序或模型加入签名应用。

- `target/qa/mlx-delivery-chat.log` 中，会话 `dbf8c749e2c04dccabb5c57698d5b9d8` 收到 8 和 5 批可见文本。工作流 `8f12ff07626942a8bf67cfc08a189903` 正常结束，保存唯一 Pi 会话 `c5ba3b12eb5b450f8bd38a9f2af1d5d5`，同一派单意图未重跑。
- `target/qa/mlx-delivery-controls.log` 中，正常尺寸显示 6 次不同的流式正文和最终回复。紧凑重开显示原消息、草稿和 2 次新预览，随后中断已传到服务端。
- `target/qa/mlx-delivery-drafts.log` 确认原附件快照、模型回复显示、无工具预测、接受与撤销。模型输出了工具调用样式的文本，预测重复了输入中的名词。未认定答案正确或工具实际执行。

## 追加电脑操作

[26 条原生验收](native26.md)和[16 条分支复验](native16.md)使用真实 Pi 和受控本机服务。后者包含真实 Pi 压缩、同一消息重放、重复工具事件与延迟响应。用量由服务按测试情景给出。重启后中断正文、缓存统计及 TODO 保持可见。未重跑 MLX，也没有使用外部模型。最新安装包及其源码清单以[交付记录](final.md)为准。

## 初始环境

未发现可用 Ollama 实例，标准端口拒绝连接。系统 Foundation Models 返回 `deviceNotEligible`，见 `target/qa/local-foundation-model.log`。随后采用以上临时本机模型，未改变系统模型设置。

## 离线 Pi RPC 实测

工作区基于 `c896589e`，含未提交改动。Node `v22.22.3`，`tests/offline/node_modules/.bin/pi` 版本 `1.12.0`。[回环服务](../../tests/fixtures/workflow-pi/provider.py) 的 Git blob 为 `213a0f8e4cc2578cfd5270020c49356d8725775f`。服务按脚本返回 `OK`。本次只验证 CLI 与模拟服务的交互。

| 临时模型声明 | Pi 返回并逐项读回的级别 | 成功请求 | 无效模型新增请求 |
| --- | --- | ---: | ---: |
| `fixture/parent`，`reasoning=false` | `off` | 1 | 0 |
| `fixture/parent`，`reasoning=true` | `off`, `minimal`, `low`, `medium`, `high` | 5 | 0 |

本次通过一次性 Python 脚本执行，未加入 CI。复核步骤如下。

1. 每组使用独立的 `TemporaryDirectory`，调用 `provider(home, modules)`，将 `modules` 指向仓库的 `tests/offline/node_modules` 绝对路径。仅修改临时 `pi/models.json` 中 `providers.fixture.models[0].reasoning`。使用服务返回的环境和临时工作目录，隔离 `HOME`、`PI_CODING_AGENT_DIR` 并启用 `PI_OFFLINE=1`。
2. 启动 `pi --mode rpc --model fixture/parent --no-tools --no-session --no-context-files --no-extensions --no-skills --no-prompt-templates`。通过 `get_available_thinking_levels` 获取级别，逐项执行 `set_thinking_level` 和 `get_state`，核对 `thinkingLevel` 与模型 ID。
3. 每次发送 `Reply OK.`，服务断言请求未声明工具。逐次检查 `agent_end` 最后一条消息的文本为 `OK` 且 `stopReason` 为 `stop`。未断言服务端实际推理量或请求中的推理参数。
4. 两组最后均执行 `set_model`，指定 `provider=fixture` 和 `modelId=missing`。两次均返回 `success=false` 和 `Model not found: fixture/missing`。请求总数分别为 1 和 5。此处覆盖模型选择失败，未测试流式取消或桌面错误展示。
