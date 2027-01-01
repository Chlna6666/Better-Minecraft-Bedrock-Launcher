# 构建与测试

本文是 BMCBL 工作区的构建、feature、测试与排障入口。命令以 Windows PowerShell 为主，
Linux 差异单独标注。

## 1. 工具链

- Rust 1.101.0 stable（edition 2024），由仓库根目录 `rust-toolchain.toml` 固定；本地与 CI 使用相同版本，rustup 会自动选择或安装。
- Windows：MSVC 工具链、Windows 10/11 SDK；`cargo` 默认目标 `x86_64-pc-windows-msvc`。
- Linux：`build-essential clang cmake libclang-dev llvm-dev ninja-build pkg-config`，
  以及 `libasound2-dev libdbus-1-dev libegl1-mesa-dev libfontconfig1-dev libfreetype6-dev`、
  `libgl1-mesa-dev libpipewire-0.3-dev libssl-dev libudev-dev libvulkan-dev`、
  `libwayland-dev libx11-dev libx11-xcb-dev libxcb-*-dev libxcursor-dev libxi-dev`、
  `libxkbcommon-dev libxkbcommon-x11-dev libxrandr-dev nasm yasm`。
- `LIBCLANG_PATH`/`PATH` 需要能找到 `libclang.dll`（Windows）或 `libclang.so`（Linux）。
- 插件开发额外需要 `rustup target add wasm32-wasip2`（组件模型 guest 目标）。

## 2. 构建与运行

```powershell
cargo run --bin BMCBL
cargo build --release --bin BMCBL
```

开发 profile 使用 `opt-level = 3`、`line-tables-only` 调试信息；release 使用 fat LTO、
`panic = "abort"`、strip，追求发布体积。

### 2.1 Release 体积报告

`build.rs` 在每次构建时写入 `resource_size_report.json` 与 `resource_size_report.txt`，
统计图片/图标（含内容去重与 release 期 PNG 无损重编码）和语言包；BLoader 的历史体积字段保留兼容，
标记 `delivery: remote`、原始和嵌入字节均为 0，不计入资源体积。
链接完成后再用脚本补充最终 EXE 大小：

```powershell
pwsh -File scripts/size-report.ps1
pwsh -File scripts/size-report.ps1 -NoBuild
```

脚本默认使用与 Windows 发布相同的 DX11-only 构建参数；`-NoBuild` 只读取现有产物。可用
`-Baseline <json>` 对比包含 `exe_bytes` 的基线 JSON。资源与 EXE 的原始数据只写入
`target/`，不提交到仓库。

### BLoader 发布与运行时更新

BMCBL 构建、正式发布及夜间构建均不下载、不嵌入 BLoader。BLoader 的独立发布流程先上传
`BLoader-v{semver}.windows.x64.zst`、`BLoader-v{semver}.windows.arm64.zst`，并提供同名
`.sha256` 校验文件；开发者另可下载普通 ZIP。BMCBL 只消费正式发行中的对应 ZST 包，
不解压开发者 ZIP 作为更新来源。更新格式及校验见 [BLOADER_PLUGIN_MODS](BLOADER_PLUGIN_MODS.md)。

发布 BMCBL 的运行时下载实现之前，必须先发布匹配的 BLoader 机器更新包。只有旧式 ZIP 的
发行版本无法用于首次自动下载。每种架构仅保留一份已校验的当前运行时，离线仅能使用当前版本；
旧内嵌整对文件只能首次校验迁移，不作为历史回退版本。发布 CI 离线检查构建产物的 BLoader 嵌入字节为 0，
并通过针对性测试验证发行契约。

```powershell
python scripts/check_bloader_delivery.py
cargo test --locked -p bmcbl --lib core::minecraft::launcher::bloader::package::tests
cargo test --locked -p bmcbl --lib core::inject::pe::tests
```

### Linux 桌面图标

Cargo 构建阶段通过 `build/linux_desktop.rs` 在本次 `OUT_DIR/linux-desktop/` 生成多分辨率 PNG 和安装清单。GPUI 的 X11 窗口直接使用其中同一批编译图标，不在启动时缩放。打包脚本只安装清单中的文件及 `packaging/linux/` 静态桌面条目；通过 `--desktop-assets` 传入本次编译的资源目录，CI 从 Cargo 的 JSON 构建消息读取准确的路径。

DEB、RPM 由系统软件包管理器注册启动器与游戏桌面标识。AppImage 与 Flatpak 使用各自的桌面集成机制；未经桌面集成的便携版或源码运行在 Wayland 上可能使用系统默认图标。构建和启动程序均不主动写入用户或系统桌面注册文件。

启动器及其子窗口使用 `io.github.chlna6666.BMCBL`。Wine 按 `minecraft.windows.exe` 匹配游戏，不匹配通用 Wine 或 Steam。图标按照 hicolor 1x/2x 目录提供到 512 物理像素，Minecraft 像素画采用点采样保留原始颜色。Flatpak 使用自身命名空间导出游戏条目，匹配依赖桌面支持 `StartupWMClass`。

## 3. Feature 与后端矩阵

根 package 的默认 feature：

```toml
default = ["gpui-windows-dx12", "gpui-windows-vulkan", "gpui-opengl"]
```

target 专属 gpui_3d 依赖负责各平台的基础后端，并将同一选择转发给 gpui：Windows 为 `nova-gfx-dx11`，Linux 为
`nova-gfx-vulkan`（同时启用 Wayland/X11），macOS 为 `nova-gfx-metal`（macOS 应用支持处于规划与技术规范设计阶段，尚未提供）。

| 平台 | 本地默认构建包含 | 默认首选后端 | 可选 |
| --- | --- | --- | --- |
| Windows | DX11 + DX12 + Vulkan + OpenGL | DX11 | 设置中切换任意已编译后端 |
| Linux | Vulkan + OpenGL 4.5 | Vulkan | `gpui-opengl` 已默认启用 |
| macOS | Metal | — | 应用支持处于规划与技术规范设计阶段，尚未提供 |

`--no-default-features` 只保留 target 专属后端（Windows：DX11；Linux：Vulkan），
正式版与 Nightly 使用同一组发布参数，和开发默认值分开：

- Windows：`cargo build --release --bin BMCBL --locked --no-default-features --target <target>`，仅编译 DX11。正式与 Nightly 均构建 x86_64（`x86_64-pc-windows-msvc`）和实验性 ARM64（`aarch64-pc-windows-msvc`），按架构生成自动更新包 `BMCBL-x86_64-<tag>.windows.x64.zst` / `BMCBL-aarch64-<tag>.windows.arm64.zst`、便携 ZIP 和可选目录的当前用户安装程序。ARM64 仅完成交叉编译与静态打包验证，尚未验证原生硬件上的游戏运行兼容性。
- Linux：`cargo build --release --bin BMCBL --locked --no-default-features --features gpui-opengl`，同一个二进制内置 Vulkan 和 OpenGL；DEB、RPM、AppImage、Flatpak 只在包装方式上不同。

Windows on ARM 的宿主、启动器进程与游戏包架构分别检测。普通 x64 GDK 的 BLoader
使用静态 PE 导入及命名管道，不依赖跨进程写入 ARM/x64 指令；其 ARM 实机运行仍未验证。
旧 UWP 的远程 DLL 注入仅允许已验证的原生 x64 Windows 与匹配的 x64 进程、DLL。
原生 ARM UWP 使用系统原版启动；存在未验证的数据重定向或自定义云存档时拒绝静默回退。
混合 ARM64EC/ARM64X 的已识别 PE 和不匹配的加载器/插件 DLL 不进入普通架构加载或更新链路。

打包前 CI 检查本次构建的渲染 crate 以及 GPUI、GPUI 3D 和地图编辑器实际引用的着色器。
以下命令可按需启用其他后端：

```powershell
cargo run --bin BMCBL --no-default-features
cargo run --bin BMCBL --no-default-features --features gpui-opengl
cargo run --bin BMCBL --no-default-features --features gpui-windows-dx12
cargo run --bin BMCBL --no-default-features --features gpui-windows-vulkan
```

后端编译边界：

```powershell
cargo check -p gfx-dx11
cargo check -p gfx-dx12
cargo check -p gfx-vulkan
cargo check -p gfx-opengl
cargo check -p gfx-metal
cargo check -p gfx-webgl
cargo check -p gpui --no-default-features --features nova-gfx-dx12
```

Linux 的 COLRv1 彩色字体使用可选的系统 Cairo（1.18 或更高、启用 FreeType 彩色字形支持）和 FreeType 运行库。仅在遇到实际 COLRv1 字形时动态加载 `libcairo.so.2`、`libfreetype.so.6`，不增加强制链接依赖或开发头文件要求；运行库不可用时仍使用原有 Swash 字形渲染路径。传统 COLRv0、位图 Emoji 和普通字体继续使用 Swash。

后端实现状态：`gfx-webgl` 为 stub；`gfx-metal` 的离屏渲染尚未实现；DX11/DX12/Vulkan/OpenGL
为当前主要维护后端。

Windows 打包使用 Python 3.14+、NSIS 3 与 7-Zip（旧 Python 可使用 `zstandard` 模块或 `zstd` 命令）。ARM64 交叉编译需要 MSVC ARM64 工具链与 Windows SDK，并将 LLVM 的 `clang` 加入 PATH，设置 `AR_aarch64_pc_windows_msvc` 到 LLVM 的 `llvm-lib.exe`。例如：
```powershell
rustup target add aarch64-pc-windows-msvc
$env:Path = "C:\Program Files\LLVM\bin;$env:Path"
$env:AR_aarch64_pc_windows_msvc = "C:\Program Files\LLVM\bin\llvm-lib.exe"
cargo build --release --bin BMCBL --locked --no-default-features --target aarch64-pc-windows-msvc
python scripts/package_windows.py --binary target/aarch64-pc-windows-msvc/release/BMCBL.exe --output-dir dist/windows-arm64 --tag v0.3.1 --channel stable --arch aarch64 --makensis "${env:ProgramFiles(x86)}/NSIS/makensis.exe"
```
输出目录必须为空。x64 与 ARM64 打包分别使用 `--arch x86_64` 和 `--arch aarch64`，打包前核验 PE Machine，安装程序与 ZIP 的内部 BMCBL.exe 必须与对应架构构建产物 SHA-256 一致。发布前再次校验压缩包、架构、NSIS 内部载荷及精确命名的 SHA-256 sidecar。旧 v0.3.0 客户端可能跳过迁移版本，因此正式与 Nightly 暂时提供 x64 的 `.windows.zst` 原字节别名，不重复压缩，也不为 ARM64 提供旧格式；只有明确接受旧客户端手动升级后，才将 `scripts/package_windows.py` 中默认开启的 `LEGACY_X64_UPDATE_ALIAS` 改为 `False`，以节省发布储存空间。实验性 ARM64 Setup 使用独立安装项，不在 x64 主机执行安装。更新包是带校验和、明确解压长度的单个 Zstandard 帧；压缩后逐字节内容通过 SHA-256 回读校验。客户端按 GitHub API 的 asset 大小和 SHA-256 验证镜像下载，不接受 ZIP 或安装程序。手动下载放在 `windows-downloads-v0_3_0` 这类非语义化标签的配套 Release；主 Release 正文提供直接链接。只在正式版 `v0.3.0` 的主 Release 上传旧更新器需要的裸 EXE。不要把安装器或 ZIP 上传到主 Release。

## 4. 测试分级

### 4.1 快速检查（无 GPU 依赖）

```powershell
cargo check -p gfx-core -p gfx-dx11 -p gfx-dx12 -p gfx-vulkan -p gfx-opengl -p gfx-metal -p gfx-webgl
cargo check -p gpui --no-default-features --features "nova-gfx-dx11 nova-gfx-dx12 nova-gfx-vulkan nova-gfx-opengl"
cargo check -p gpui_3d
cargo check -p bmcbl
cargo test -p gfx-core
```

### 4.2 GPUI / nova 单元测试

```powershell
$env:RUST_MIN_STACK = '67108864'
cargo test -p gpui --no-default-features --features nova-gfx-dx12 --lib platform::nova::
cargo test -p gpui --no-default-features --features nova-gfx-dx12 --lib animation::
```

### 4.3 硬件 gate（需要真实 GPU/窗口）

这些测试默认 `#[ignore]`，必须显式运行：

```powershell
cargo test -p gfx-dx11 -- --ignored --nocapture --test-threads=1
cargo test -p gfx-dx12 -- --ignored --nocapture --test-threads=1
cargo test -p gfx-vulkan -- --ignored --nocapture --test-threads=1
cargo test -p gfx-opengl -- --ignored --nocapture --test-threads=1
```

GPUI 生产字形/图片路径由消费方 gate 验证（使用各 backend 的 feature）：

```powershell
cargo test -p gpui --no-default-features --features nova-gfx-dx12 --lib production_glyphs_and_images -- --ignored --nocapture --test-threads=1
```

### 4.4 基准（显式 feature）

```powershell
cargo bench --features bench-support
cargo bench --features bench-support --bench plugin_runtime
```

基准入口只在 `bench-support` 下存在，不能把基准输出写入 `docs/`。

## 4.1 插件运行时与示例插件

```powershell
# 插件运行时单元测试（无头）
cargo test -p bmcbl_plugin_runtime

# 端到端 fixture：先编译示例组件，再跑运行时集成测试
rustup target add wasm32-wasip2
cargo build --target wasm32-wasip2 --manifest-path examples/plugins/hello-wasm/Cargo.toml
cargo test -p bmcbl_plugin_runtime --test fixture -- --ignored

# 示例打包（build.rs auto_pack 产出 .bmcblx）
cargo build --release --target wasm32-wasip2 --manifest-path examples/plugins/hello-wasm/Cargo.toml
```

## 5. 格式、Lint 与文档检查

```powershell
# 只格式化本次改动的文件；仓库历史文件可能存在格式漂移
rustfmt --edition 2024 <改动文件...>
cargo clippy -p gfx-core -- -D warnings
cargo clippy -p gpui --no-default-features --features nova-gfx-dx12 -- -D warnings

pwsh -File scripts/check-docs.ps1
pwsh -File scripts/check-nova-gfx-boundary.ps1
cargo check -p gpui_3d --no-default-features --lib
cargo test -p gpui_3d --no-default-features --lib
pwsh -File scripts/check-gpui-3d-boundary.ps1
pwsh -File scripts/check-bmcbl-gpui3d-integration.ps1
pwsh -File scripts/check-naming.ps1
```

仓库范围 lint 规则：`unsafe_code = "warn"`，Clippy `all`/`pedantic` 为 warn；库代码避免
`unwrap()`，所有 `unsafe` 块必须有 `// SAFETY:` 说明。

## 6. CI

`.github/workflows/compile-check.yml` 在 Windows 与 Linux 上：

1. 安装固定的 Rust 1.101.0 工具链；
2. `cargo check -p bedrock-leveldb -p bedrock-world --all-features`；
3. `cargo build --lib`；
4. `cargo build --bin BMCBL`。

发布与 nightly 流程见仓库 Actions workflow 与根 README 的“版本与发布”章节。

## 7. 常见问题

- **`libclang` 找不到**：安装 LLVM 并把 `LLVM\bin` 加入 `PATH`，设置 `LIBCLANG_PATH`。
- **依赖/编译缓存异常**：先 `cargo clean -p <crate>`；必要时清理整个 `target`，不要手工修改
  `Cargo.lock`。
- **测试进程异常（Windows `0xc0000409`）**：该码也用于 Fast Fail，不能仅凭退出码判定栈溢出。
  首先按规范设置 `RUST_MIN_STACK`；若仍复现，使用 `--nocapture` 和 `RUST_BACKTRACE=full`
  单独运行失败用例，必要时用 CDB/WinDbg 检查异常参数和调用栈。若存在原始断言失败或 panic，
  必须记录为正确性失败；不得仅以增大线程栈或跳过用例作为修复。
- **硬件测试被跳过**：确认已加 `--ignored`，且窗口/GPU 可用。

## 8. 文档与产物

- 测试输出、benchmark 原始数据、截图和日志不进入 `docs/`。
- 文档中的命令必须能在当前工作区直接执行；修改 feature/后端后同步更新本文。

### Windows on ARM 第三方转译组件

- 工具箱 → 诊断支持管理 Box64EC（x64 guest）和 WOWBox64（x86 guest）的官方稳定 WoA 组件；无游戏实例也可使用。启动依赖检查复用同一组件状态。
- 下载/更新/修复仅准备经 SHA-256 验证的 BMCBL 私有运行时组件；不会自动替换 Prism、写入系统注册表或修改 System32。系统登记的提供者与已准备路径匹配不等同于实际激活。
- Prism 通过 Windows Update 更新；Box64 的启用、恢复只能由用户依照项目文档手动处理。FEX 仍仅提供实验文档入口。ARM 硬件上的游戏兼容性尚未验证。

## 9. GPUI 无窗口 SVG 快照

测试窗口走正常的 GPUI 布局、绘制和命中测试，不拉起桌面窗口。测试功能只由 `gpui/visual-test-svg` 显式启用，不放进启动器或发布构建。

```sh
cargo build --locked -p gpui --no-default-features --features visual-test-svg --bin gpui-svg-fixture
./target/debug/gpui-svg-fixture mid > frame.svg
python3 crates/gpui/gpui/tools/check_svg_fixture.py ./target/debug/gpui-svg-fixture
```

Windows 使用 `target/debug/gpui-svg-fixture.exe`。示例支持 `before`、`clicked`、`mid`、`end`、`redacted`；stdout 只有 SVG，可直接交给 AI 或按 XML 比较。打开 SVG 后看到的是选中的单帧，不会自动播放。

接入新页面：在 `TestAppContext::single().add_window_view(...)` 创建真实 `Render` 视图，注入合成数据，设置视口，然后调用 `VisualTestContext::snapshot_svg(SvgLabels::Redacted)`。默认模式不写正文或应用 ID，仅在专门构造的非敏感场景上选择 `FixtureText`。用 `replay_svg` 和 `SvgStep::{Move, Click, Advance, Frame}` 回放操作，回调收到帧名、从脚本开始的时间和 SVG 字符串。每次 `Frame` 强制完整重绘，所以不要用该工具衡量帧率。

- `g[data-kind]` 是实际绘制调用的元素层级，`data-bounds` 是逻辑像素的 x、y、宽、高；命名节点带 `data-id`。顺序编号只对同一树结构稳定，不是控件永久身份。隐藏的 `#hitboxes` 是已发布命中区，不是可点击的 HTML 控件。
- 输出包含纯色矩形、统一描边、逻辑文字、窗口变换后的几何和矩形裁剪。无头测试字体不是系统字体；浏览器会重新绘制文字。绘制调用层级不是无障碍树，也不是 GPU 最终合成结果。
- 不导出图片原文、外部 URL、纹理、阴影、模糊或自定义 shader。富文本字体/装饰、不对称圆角和边框不会精确还原。延迟绘制出现在其实际绘制阶段，而不是原声明节点下。
- `Advance` 推进 GPUI 测试时钟，不推进操作系统或 GPU 的时钟。示例用真实点击触发 `Easing::OutCubic`，在 0/60/120 ms 采样；使用系统时钟的页面需先注入测试时钟。如需核对平台字体、图像像素或 GPU 动画，仍需原生截图。
