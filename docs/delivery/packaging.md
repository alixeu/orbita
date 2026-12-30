# macOS 运行时打包

构建机需要 Apple 芯片、macOS 26 或更高版本、Xcode 工具链、Rust、官方 arm64 Node.js 22.22.3 发行目录（保留 `bin/node` 和同级目录下的 `LICENSE`）及 npm。系统最低版本见 [Info.plist](../../app/Info.plist)。在仓库根目录执行以下命令。

```sh
sh check.sh prepare
sh app/packaging/test-runtime.sh
```

`prepare` 按 [锁文件](../../tests/offline/package-lock.json) 填充 npm 缓存并编译测试。后续步骤须使用同一缓存。`app/package.sh` 调用 [stage-runtime.sh](../../app/packaging/stage-runtime.sh)，从缓存离线安装生产依赖，禁用安装脚本和 npm 命令链接。缓存缺失时重新执行 `prepare`。安装包不复制开发者的 `node_modules`、模型凭据或用户设置。

## 启动与许可

桌面启动器需要从当前可执行文件定位 `Contents/Resources/runtime/bin` 并将它放在 PATH 首位。默认命令 `pi` 使用相邻的 `node` 和相对位置固定的 Pi 1.12.0 CLI。显式配置的外部程序需单独准备。正常使用内置运行时无需全局安装 Pi、Node 或 npm。模型访问仍需用户配置。项目工具、Git 和第三方服务的可用性取决于本机环境与授权。

`Contents/Resources/runtime/Node-LICENSE` 保留 Node 发行版许可。`THIRD_PARTY_NOTICES.txt` 按包列出版本、许可和文件位置，补充未单列 MIT 许可文件的包。原包的许可、README 和第三方声明随包保留。发布前仍需核对上游版权声明、预打包代码及 Rust 依赖许可。升级时同步检查 Node 版本、Pi 入口、原生模块、许可与测试断言。

## 验收边界

独立测试仅在临时目录中暂存运行时，移动到含空格的路径，验证原生签名、Pi 版本及离线模型目录。它不调用模型，也不验证桌面启动器。集成后运行 `sh check.sh package` 和 `sh check.sh accept`。保留同一修订的检查记录，再按[桌面验收指南](../../app/qa/business.md#manual-window-checks)在隔离环境中验证挂载、复制、卸载镜像后的独立启动、会话、工作流和重启恢复。检查实际进程路径，排除开发机上的全局 Pi 和 Node。

签名顺序为 arm64 Node 和 Pi 原生插件、应用、磁盘镜像。当前 `codesign --sign -` 只做本地临时签名。Developer ID 分发还需要正式证书、加强运行时及适用的 Node 权限、可信时间戳、Apple 公证、装订票据和 Gatekeeper 验证。本地签名成功不能证明下载后的应用可通过 Gatekeeper。
