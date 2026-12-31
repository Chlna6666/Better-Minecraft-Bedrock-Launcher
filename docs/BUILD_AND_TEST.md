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
统计图片/图标（含内容去重与 release 期 PNG 无损重编码）、语言包和 BLoader 的原始与嵌入字节。
链接完成后再用脚本补充最终 EXE 大小：

```powershell
pwsh -File scripts/size-report.ps1
pwsh -File scripts/size-report.ps1 -NoBuild
```

脚本默认使用与 Windows 发布相同的 DX11-only 构建参数；`-NoBuild` 只读取现有产物。可用
`-Baseline <json>` 对比包含 `exe_bytes` 的基线 JSON。资源与 EXE 的原始数据只写入
`target/`，不提交到仓库。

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

- Windows：`cargo build --release --bin BMCBL --locked --no-default-features`，仅编译 DX11。正式与 Nightly 均从同一 EXE 构建自动更新包 `BMCBL-x86_64-<tag>.windows.zst`、便携 ZIP 和可选目录的当前用户安装程序。
- Linux：`cargo build --release --bin BMCBL --locked --no-default-features --features gpui-opengl`，同一个二进制内置 Vulkan 和 OpenGL；DEB、RPM、AppImage、Flatpak 只在包装方式上不同。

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

Windows 打包使用 Python 3.14+ 和 NSIS 3（旧 Python 可安装 `zstd` 命令）。例如：
```powershell
python scripts/package_windows.py --binary target/release/BMCBL.exe --output-dir dist/windows --tag v0.3.0 --channel stable --makensis "${env:ProgramFiles(x86)}/NSIS/makensis.exe"
```
输出目录必须为空。更新包是带校验和、明确解压长度的单个 Zstandard 帧；压缩后逐字节内容通过 SHA-256 回读校验。客户端按 GitHub API 的 asset 大小和 SHA-256 验证镜像下载，不接受 ZIP 或安装程序。手动下载放在 `windows-downloads-v0_3_0` 这类非语义化标签的配套 Release；主 Release 正文提供直接链接。只在正式版 `v0.3.0` 的主 Release 上传旧更新器需要的裸 EXE。不要把安装器或 ZIP 上传到主 Release。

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
