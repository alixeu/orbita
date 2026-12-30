# 安装包许可核对

公开分发前仍需核实缺少原文的依赖、最终链接内容和素材授权。临时签名只能检查完整性，不能确认发布者身份。Developer ID 签名、Apple 公证和许可审查各自需要独立记录。

## 本地复核

在仓库根目录使用同一修订构建的可信本地 DMG。构建条件见[打包说明](packaging.md)。

```sh
sh app/packaging/verify-install.sh target/macos/orbita.dmg
cargo metadata --locked --offline --format-version 1 --filter-platform aarch64-apple-darwin | node -e 'const packages=JSON.parse(require("node:fs").readFileSync(0,"utf8")).packages; console.log(packages.length); for (const pkg of packages) console.log(pkg.name,pkg.version,pkg.license)'
cargo tree --locked --offline -p orbita-app -e normal -i option-ext
cargo tree --locked --offline -p orbita-app -i cbindgen
node -e 'const packages = Object.entries(require("./tests/offline/package-lock.json").packages).filter(([path]) => path).map(([,pkg]) => pkg); for (const [license,group] of Object.entries(Object.groupBy(packages,p => p.license))) console.log(license,group.length)'
```

[安装验证脚本](../../app/packaging/verify-install.sh)检查签名和磁盘映像，挂载只读卷，复制到含空格的临时安装路径并卸载。脚本核对应用元数据、原生依赖和许可文件，使用隔离的 HOME 和系统 PATH 检查 Pi 版本、离线 RPC `get_state`、空库及已保存项目启动。无模型凭据时 Pi 可以报告没有可用模型。该过程不打开窗口、不发送模型请求。它仍需检出目录中的元数据、启动脚本、声明生成器及锁文件作为比对依据。不要用它运行未知来源的应用。

## Node 与 Pi

[暂存脚本](../../app/packaging/stage-runtime.sh)复制 Node.js 22.22.3 arm64 发行版的 `LICENSE` 至 `Contents/Resources/runtime/Node-LICENSE`，其中含 Node 所带组件的条款。保留该全文。核实实际发行包来源和校验值，记录重新签名及删除其他平台预编译文件的处理。

本次离线安装的 [npm 锁文件](../../tests/offline/package-lock.json)包含 121 个依赖路径。MIT 59、Apache-2.0 38、BSD-3-Clause 13、ISC 6、BlueOak-1.0.0 4、0BSD 1。按安装路径计数，未单独拆分已打入 JS 或原生二进制的第三方代码。

[声明生成器](../../app/packaging/notices.cjs)在运行时根目录生成 `THIRD_PARTY_NOTICES.txt`。需要随包保留原始声明及以下例外依据。

- 三个 `@aws-sdk` 包 `credential-provider-http`、`credential-provider-login`、`nested-clients` 引用 `@aws-sdk/core/LICENSE`。逐包确认上游是否另有 NOTICE 或更改说明。
- `data-uri-to-buffer` 的 MIT 条款和版权在 README。`@earendil-works/pi-schema/THIRD_PARTY_NOTICES/typebox-LICENSE` 另行保留。
- 八个 `@earendil-works` 包及 `proxy-agent-negotiate` 由生成器根据作者字段补充 MIT 文本。发布前应对照对应版本上游核实版权持有人、年份及原文。另查 Pi 的 CLI bundle 和 `darwin-platform.node` 所含组件。仅凭 npm 作者和许可证字段无法确认完整归属。

## Rust 与资源

[打包脚本](../../app/package.sh)在签名前运行 [Rust 声明生成器](../../app/packaging/rust-notices.py)，将结果放入 `Contents/Resources/Notices/`。可用 Python 3.12 独立复核，输出目录须为新目录。

```sh
work=$(mktemp -d)
python3 -I -B app/packaging/rust-notices.py "$work/Notices"
diff -r "$work/Notices" target/macos/orbita.app/Contents/Resources/Notices
```

生成器在仓库根目录使用锁定、离线的 Cargo metadata 和 tree，选择 `orbita-app` 在 `aarch64-apple-darwin` 的默认特性普通依赖，排除过程宏、开发和构建边。每个 crates.io 缓存源包均按 [Cargo.lock](../../Cargo.lock) 核对 SHA-256。缺包、摘要不符或来源不支持会终止打包。使用 `ORBITA_BINARY` 时仍需相同修订、特性和本地 Cargo 缓存，脚本无法从二进制反推构建输入。

- `Rust.txt` 按包记录版本、许可表达式、摘要、归档中识别出的许可、版权、NOTICE、专利声明及源文件署名行。rav1e 的 Windows 标点转为 UTF-8。此次独立生成覆盖 441 个包，修正把 `copying.rs` 误认作许可文件的问题后，34 个包仍缺少可识别的独立许可文本，详见生成的 `README.txt`。未用作者字段推算版权。公开分发前按对应版本逐项核实原文，包括内联声明、Unicode、BSD、ISC、Zlib、SPDX 组合条款、修改说明与上游额外 NOTICE。文件名筛选无法证明声明完整。
- `option-ext 0.2.0` 的完整未修改源码随包提供。按 `README.txt` 将 `option-ext-0.2.0.crate` 复制到可写目录并执行 `tar -xzf option-ext-0.2.0.crate`。同目录的 `MPL-2.0.txt` 来自源包的 `LICENSE.txt`。安装脚本核对源包摘要和许可原文。若引入补丁须同时交付对应修改源码。
- `cbindgen 0.28.0` 经 GPUI 构建依赖引入。依赖树不能证明最终链接结果，仍需核对生成代码、静态库及打包工具是否引入额外许可义务。
- `Lucide-LICENSE.txt` 保留[仓库许可](../../app/assets/icons/LICENSE)，`Lucide-Feather.txt` 保留原型的 `lucide-license.txt` 全文。两份署名不同，须按[实际图标](../../app/assets/icons/lucide.json)版本核实适用范围。另查头像、背景、应用图标、字体和 GPUI 内嵌资源的来源与再分发授权。
