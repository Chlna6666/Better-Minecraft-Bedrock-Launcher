# Better Minecraft Bedrock Launcher

[English](README.en.md) | [项目文档](docs/README.md)

> **项目来源与开发者署名：** 本仓库的原始项目是 [BMCBL](https://github.com/Chlna6666/Better-Minecraft-Bedrock-Launcher)，由 **Chlna6666 及贡献者** 开发、维护。复制或改编本项目受版权保护的源码时，请依照适用许可证保留版权、许可与来源声明，不要将复制的实现标为独立原创。详见 [LICENSE](LICENSE) 和 [NOTICE.md](NOTICE.md)。

Better Minecraft Bedrock Launcher（BMCBL）是一个使用 Rust + GPUI 构建的
Minecraft Bedrock Edition 桌面启动器。当前版本已经从 Tauri / WebView / React
架构完全迁移到 GPUI 原生界面，可在 Windows 和 Linux 上下载和管理游戏、编辑地图。

> Windows 10/11 和 Linux 均为正式支持平台。Linux 通过 Proton / Wine 运行 GDK 游戏，
> 使用 RoundMCDev GDK-Proton / UMU 登录托管 Xbox 账号时，可读取个人资料、
> 头像、在线状态、好友列表和成就。Realms 的可用性仍取决于账号订阅、游戏版本与微软服务。
> macOS 支持处于规划与技术规范设计阶段，目前尚未提供应用支持。

## 项目状态

| 项目 | 状态 |
| --- | --- |
| UI 框架 | GPUI 原生界面，非 WebView |
| Windows 10 / 11 | 正式支持 UWP 和 GDK 游戏启动 |
| Linux | 正式支持通过 Proton / Wine 运行 GDK 游戏；托管 Xbox 登录使用 RoundMCDev GDK-Proton / UMU |
| macOS | 规划与技术规范设计阶段，尚未提供应用支持 |
| Minecraft 版本类型 | UWP、GDK，含正式版 / 预览版 / 教育版相关分支 |
| 正式版渲染后端 | Windows：DX11；Linux：Vulkan（默认）和 OpenGL 4.5 |
| 插件系统 | WASM 沙箱插件，API 版本 `1.0.0` |
| 许可证 | GPL-3.0 |
| 变更记录 | [CHANGELOG.md](CHANGELOG.md) |

## 功能支持图表

下表按功能标注支持状态。“测试阶段”仅指对应功能，不代表整个平台处于测试阶段。

| 功能 | 状态 | 说明 |
| --- | --- | --- |
| Windows UWP / GDK 启动 | ✅ 支持 | 支持正式版、预览版、教育版等版本分支 |
| Linux GDK 游戏启动 | ✅ 支持 | 通过 Proton / Wine 运行；基本游戏运行与托管 Xbox 个人资料、在线状态、好友和成就可用，目前仅 RoundMCDev / UMU 登录路径有明确支持 |
| 游戏版本下载与安装 | ✅ 支持 | 版本搜索、筛选、本地包识别、重新下载和完整性检查 |
| CurseForge 资源 | ✅ 支持 | 浏览、筛选、分页、详情、分享导入和 Bedrock 资源安装 |
| 资源与存档管理 | ✅ 支持 | Mod、资源包、行为包、地图、截图、服务器和备份操作 |
| 皮肤管理与预览 | ✅ 支持 | 管理皮肤包，预览普通皮肤和 4D / 自定义几何体皮肤，适配 UWP / GDK 版本 |
| 高级地图窗口 | 🧪 测试阶段 | 2D / 3D 地图编辑、版本匹配的方块搜索、模型与图片导入、地图画、区块与记录编辑、撤销/重做 |
| Windows 多用户登录 | ✅ 支持 | 系统账号与多个 BMCBL 托管账号的登录、保存、切换和重新验证，GDK 玩家目录随所选账号切换 |
| Windows GDK 托管账号在线能力 | ✅ 已修复 | 已恢复 Xbox 个人资料、头像、在线状态、好友与成就；可用性受游戏版本、账号权限和网络影响 |
| 自定义云存档（Windows GDK / Linux Proton） | 🧪 测试阶段 | 可选启用 BLoader 自定义云存档代理，支持 HTTPS WebDAV、S3 兼容服务和同步文件夹，默认按玩家隔离 |
| 存档备份与恢复 | ✅ 支持 | 本地地图增量快照、官方 Xbox 本机缓存及自定义云存档副本管理，支持校验、导出与预览导入 |
| 插件工具 | ✅ Windows / 🧪 Linux | 启用插件注册页面后显示「工具」入口 |
| WASM 插件 | ✅ Windows / 🧪 Linux | 沙箱插件、页面/窗口注入、权限和任务能力 |
| macOS | 📋 规划阶段 | 正在制定技术规范，尚未提供可用的启动器与 GDK 游戏启动支持 |

### 登录、账号与在线服务

- Windows 支持系统 Xbox 账号与多个 BMCBL 托管账号。可在账号管理中登录、保存、切换、
  重新验证和移除托管账号；GDK 实例的玩家目录随所选账号切换。
- Windows Win32 GDK 路径已修复此前托管账号的 Xbox 个人资料、头像、在线状态、好友和
  成就不可用问题。启动时核对所选账号与游戏会话，并支持在运行中的兼容游戏中重新验证
  和更新托管会话。在线能力仍受账号权限、网络及游戏版本影响。
- Windows 系统账号继续使用微软官方登录；UWP / AppContainer 不支持 BLoader 托管会话。
  官方 Xbox 云同步是否可用取决于游戏版本和微软服务，与自定义云存档是两套独立功能。
- Linux 通过 UMU（RoundMCDev GDK-Proton）运行器复用同一套托管多账号登录数据：启动器先向
  匿名 stderr 管道预填一小段一次性引导帧（本机抽象 Unix 套接字名 + 随机密钥），BLoader
  在 Wine 进程内通过 `/proc/self/fd/2` 只读打开管道读取引导帧，再经校验对端用户与一次性
  密钥的抽象 Unix 套接字接收完整会话帧，随后在进程内转发给由启动器从 BMCBL/xgameruntime GitHub Release 下载、SHA-256 校验并缓存的 Rust
  `xgameruntime.dll`（首次启动需联网，之后使用本地缓存）；同时持续排空 stderr 以保留兼容层输出。不再把刷新令牌写入 Wine
  注册表、环境变量、命令行或临时文件。该运行时实现 XUser 登录/用户状态、Token 签名
  （含成就 XSTS）、XGame、XSystem、XNetworking 与 XThreading 等接口，使 Xbox 个人资料、
  在线状态、好友和成就读取可在 Linux 下使用；在线能力仍受账号权限、网络和游戏版本影响。
  启动前会清理 Minecraft 自有的临时缓存，并避免在游戏启动期间重绑定其 CRT 标准流，以防止
  启动阶段卡死；游戏窗口关闭或进程退出时由运行时清理 Xbox 在线状态。其他 ProtonGDK 来源暂未
  启用该登录路径。
- BLoader 内置 Persona 已下架部件修复：已保存的角色若引用了游戏无法从目录解析的市场部件，
  游戏会把整条外观回退为默认皮肤。加载器会根据游戏自身的单部件目录查询结果，在本机改写
  外观读取响应并移除这些不可获取部件，不写入账号数据；不可获取部件记录在加载器缓存
  `cache/persona-unresolvable.json` 中，30 天后重新探测。

## 版本与发布

- 稳定版本使用 `v<major>.<minor>.<patch>` tag。Windows 发布附件区分 x64 和实验性 ARM64；ARM64 尚未完成实机游戏兼容性验证。
- Windows 手动下载：在正式版或 Nightly 发布说明中选择对应架构的便携 ZIP（解压后运行 `BMCBL.exe`）或安装版（可选目录，不要求管理员权限）。`.windows.x64.zst` 和 `.windows.arm64.zst` 仅供同架构启动器自动更新，不含游戏、实例和存档。在 ARM64 系统上运行的 x64 启动器仍使用 x64 更新包。
- 仅正式版 `v0.3.0` 为旧启动器提供裸 EXE 过渡入口。错过过渡的旧版和旧 Nightly 请用便携 ZIP 手动更新。
- Nightly 用于测试，不代表稳定版本。
- GitHub Release 的说明会根据提交记录自动生成；主分支推送后也会自动更新
  `CHANGELOG.md` 的提交摘要。
- [查看 GitHub Releases](https://github.com/Chlna6666/Better-Minecraft-Bedrock-Launcher/releases)

## 核心功能

### 游戏启动与版本管理

- 扫描并管理本地 Minecraft Bedrock UWP / GDK 版本。
- 支持正式版、预览版、教育版、教育预览版等分支的版本识别与启动入口。
- 启动前检查 UWP 开发者模式、UWP 运行依赖、GDK GameInput 等必要条件。
- 支持启动参数、启动器启动后保持 / 最小化 / 关闭、UWP 最小化修复等行为配置。
- 支持终端命令行（launch / import / list / info）与独立的启动参数接口，详见
  [docs/cli/README.md](docs/cli/README.md) 与 [docs/STARTUP_ARGUMENTS.md](docs/STARTUP_ARGUMENTS.md)。
- 支持调试控制台、隔离模式、编辑器模式、禁用 Mod 加载、鼠标锁定和自定义解锁热键。
- 使用 BMCBL 自有的 [BLoader](https://github.com/Chlna6666/BLoader) 项目提供的 `BLoader.dll` 加载器，支持
  原生 Mod 注入、注入延迟和多种 Mod 类型配置；Windows Win32 GDK 的托管 Xbox 会话也
  通过其 XUser Bridge 传递。

### 下载中心

- 游戏版本下载：版本搜索、正式 / 预览筛选、本地包识别、重新下载、下载源测速与选择。
- CurseForge 资源浏览：分类、子分类、版本筛选、排序、分页、列表 / 网格视图。
- CurseForge 资源安装：支持 Addon、地图、皮肤、材质包、脚本等 Bedrock 资源类型。
- 分享导入：支持从剪贴板识别 CurseForge 分享内容并打开安装流程。
- 下载设置：多线程、自动线程数、最大线程数、系统 / HTTP / SOCKS5 代理。
- CurseForge API 来源可切换官方、MCIM 镜像或自定义基址。

### 资源与存档管理

- 按版本管理 Mod、资源包、行为包、地图、截图和服务器列表。
- Windows 与 Linux 的 GDK 实例可以选择游戏默认、实例隔离或已登记的自定义数据目录。Linux 的游戏默认目录取自该实例 Wine/Proton 前缀中的活动 Windows 用户，不固定为 `steamuser`。
- 地图、截图和游戏选项按玩家读取；资源包、行为包、皮肤和披风还会读取同一数据根下的 `Shared`。多个实例可明确选用同一自定义数据目录；切换目录不会迁移原存档。
- 支持搜索、排序、导入、备份、删除、打开目录、启用 / 禁用资源。
- Mod 管理支持类型标记：原生、预加载、热注入、LSE QuickJS 等。
- 地图条目支持启动地图、导出地图、编辑 NBT / `level.dat`。
- 截图页支持 GDK 用户目录扫描和截图列表管理。
- 服务器页支持读取服务器列表并查询 MOTD、版本、在线人数和延迟。
- 皮肤页支持按版本管理皮肤包，读取皮肤纹理、模型几何信息并生成预览。
- 支持普通皮肤与 4D / 自定义几何体皮肤预览；GDK 版本按对应游戏目录读取皮肤资源。

### 自定义云存档与增量备份

- 在「云存档设置」管理、测试并切换命名存储配置，支持 HTTPS WebDAV、S3 兼容对象存储
  和本地同步文件夹；远程连接凭据由系统凭据库保存。
- Windows Win32 GDK 与 Linux Proton 实例可在「实例设置」显式启用 BLoader 自定义云存档代理，
  使兼容游戏使用所选存储读写云存档。默认关闭，多账号存储隔离默认开启；该功能仍处于测试阶段。
  Linux 下远程存储的密封凭据随一次性托管会话通道交给 BLoader 在进程内解封，不写入 Wine
  注册表、环境变量或文件；同步文件夹按 Wine `Z:` 路径交给 BLoader。
- 从实例「地图 → 云存档」查看自定义存储中的远程世界、导出副本或备份，不需要启动游戏；
  也可读取本机官方 Xbox WGS 缓存中的存档副本，不直接访问或修改微软云端的官方存档。
- 独立的本地世界备份使用内容寻址的增量快照，只传输存储中缺失的数据块；支持查看快照
  历史、完整性校验、恢复到新位置及另存为 `.mcworld` 后预览导入，不覆盖现有世界。
- 备份或导入前请退出游戏并关闭地图编辑器。增量备份独立于游戏云存档同步，不自动
  迁移官方存档、不处理 Xbox 云同步冲突；自定义云存档也不替代或改变 Xbox 登录。

### 高级地图窗口

地图窗口是当前 GPUI 版本的重点能力，不只是简单查看存档。
地图编辑目前处于测试阶段；使用前请先备份存档。

- 2D 地图瓦片渲染：按当前视口流式渲染可见瓦片，不等待完整世界索引。
- 支持 Surface、Biome、Height、Layer、Cave 等渲染模式。
- 支持主世界、下界、末地和自定义维度。
- 交互式缩放、拖动、定位，按需加载当前瓦片的区块树。
- 渲染会话使用缓存策略、瓦片 manifest、解码瓦片缓存和可取消的 generation 管线。
- 支持 CPU 预算、缓存命中 / 未命中、GPU 后端、回退原因等诊断信息。
- 区块操作：选择区块范围、统计选区、删除区块、重置区块。
- 记录操作：删除当前区块方块实体、删除实体，编辑方块实体、实体、硬编码生成区域、
  HeightMap、Biome Storage、地图记录和全局记录。
- 复制 / 粘贴区块：支持单区块和多区块复制粘贴、旋转、镜像、粘贴预览和确认写入。
- `.mcstructure`：支持选区导出为结构文件，也支持导入结构文件并预览 / 粘贴到世界。
- 3D 编辑器：独立 3D 视窗支持多选区、轴向调整、画笔放置、方盒 / 椭球填充、材质替换、
  清除、复制与粘贴；编辑写入地图历史，可撤销 / 重做。
- 2D / 3D 共享版本匹配的方块目录，支持通过 ID、游戏本地化名称搜索及 Tab 补全，
  并识别已启用资源中的有效自定义方块。
- 在 3D 界面直接进行模型、图片转方块、地图画和结构文件导入，提供独立的配置、
  预览与放置界面，无需来回切换编辑器。
- 3D 模型导入：支持 OBJ（自动关联 MTL）、glTF 和 GLB；可将模型转换为方块，在 3D 预览中定位、旋转、镜像后确认写入。
- 图片导入：支持 PNG、JPG、TGA 和 WebP 转为方块结构；可调整输出尺寸、抖动和深度，预览后放置到世界。
- 3D 预览：可查看结构、导入模型及区块选区。
- 玩家编辑：查看玩家数据，支持移动到地图中心、切换维度、清空背包等快速操作。
- 历史记录：区块删除、重置、粘贴、记录保存 / 删除、玩家编辑、`level.dat` 保存都会
  捕获历史，可撤销 / 重做，并带有回档保护点。
- 写入模式默认需要显式开启，避免误改世界数据。

渲染栈与地图窗口的高层设计见 [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md)；
构建、后端与测试矩阵见 [docs/BUILD_AND_TEST.md](docs/BUILD_AND_TEST.md)。

### 插件工具

- 启用的插件可以注册交互页面，统一从「工具」打开。
- PaperConnect 在独立的 Wasm 插件项目中开发。

### 个性化与设置

- 多语言：自动跟随系统，内置简体中文、繁体中文、英语、日语、韩语。
- 实例统计：累计游玩时间、启动次数、最近使用、活动日历和每日统计，支持悬浮或点击
  查看具体日期的游玩时长与启动次数。
- 渲染器设置：可选择渲染后端和 GPU 适配器。
- 主题定制：主题色、默认 / 本地 / 网络背景、背景模糊、玻璃效果。
- 字体定制：内置字体、本地字体文件、系统字体。
- 更新设置：正式 / 夜版通道、自动检查更新、手动检查更新。
- 诊断与上报：异常退出报告、日志尾部、GitHub Issue、Sentry 上报开关和测试日志。
- 服务连通性测试：启动器核心服务、微软 / Xbox 服务、社区与资源服务。

### 插件系统

BMCBL 的插件系统已经不是旧版 JavaScript 插件，而是 WASM 沙箱插件。

- 插件清单文件为 `plugin.toml`，包格式为 `.bmcblx`。
- 当前插件 API 版本为 `1.0.0`，manifest schema 版本为 `1`。
- 插件可注册导航页、独立窗口、UI 注入点和全局事件订阅。
- Host 能力包括 Toast、导航、窗口、模态框、剪贴板、HTTP 文本请求、资源读取、
  KV 存储、任务进度、配置读写、主题快照和应用信息。
- 插件权限使用 capability 和 allowlist 控制，如 `network.http`、`storage.kv`、
  `config.read`、`config.write`、`ui.page`、`ui.window` 等。
- 设置页提供插件启用状态、权限、配置、README、日志和诊断导出。
- 示例插件位于 `examples/plugins/hello-wasm` 和 `examples/plugins/bedrock-notes`。

## 技术架构

BMCBL 现在是基于 `egpui` 应用框架与 GPUI GUI 核心的原生桌面应用。Tauri 兼容层已经删除，默认构建不包含 Web 前端、
WebView 或 Tauri command wrapper。

```mermaid
flowchart TD
    UI["src/ui\nGPUI 视图、组件、窗口、状态"] --> Core["src/core\nMinecraft、下载、CurseForge"]
    UI --> Plugins["src/plugins\nWASM 插件运行时"]
    UI --> Config["src/config\n配置和迁移"]
    Core --> Downloads["src/downloads\n多线程下载、WU 协议、完整性校验"]
    Core --> Assets["src/assets / assets\n嵌入资源、字体、图标、本地化、运行时负载"]
UI --> GPUI["crates/gpui/gpui\nnova-gfx 渲染、窗口、元素系统"]
UI --> EGPUI["crates/egpui\n应用生命周期、后台运行时、UI bridge"]
EGPUI --> GPUI
    GPUI --> Nova["crates/nova-gfx\nDX11 / DX12 / Vulkan / Metal / OpenGL / WebGL 抽象"]
```

主要目录：

| 路径 | 说明 |
| --- | --- |
| `src/ui` | GPUI 页面、组件、窗口、主题和应用状态 |
| `src/core` | Minecraft、版本、地图、资源包、CurseForge 等核心逻辑 |
| `src/downloads` | 下载任务、多线程下载、Windows Update 协议和完整性校验 |
| `src/plugins` | WASM 插件加载、沙箱执行、UI DSL、热更新和包安装 |
| `src/i18n` | 运行时多语言切换 |
| `src/config` | 配置结构、默认值、迁移和持久化 |
| `assets` | 编译期嵌入的图标、字体、图片、本地化和二进制负载 |
| `crates/egpui` | 独立的桌面应用 host、Tokio/Rayon runtime、任务 scope、服务注册和 UI bridge |
| `crates/gpui/gpui` | 本项目独立维护的 GPUI GUI 核心 |
| `crates/nova-gfx` | GPUI nova 渲染路径使用的跨后端图形抽象 |
| `crates/bmcbl-plugin-api` | 插件 ABI、宏和打包工具 |
| `crates/gpui/gpui_hooks` | GPUI hooks 辅助库 |
| `crates/gpui/lucide_gpui` | Lucide 图标到 GPUI 的适配 |

架构与边界见 [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md)。
crate 职责与状态见 [docs/CRATES.md](docs/CRATES.md)。
命名规范见 [docs/NAMING.md](docs/NAMING.md)，
gpui/nova-gfx 边界约束见 [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md)。

## 实现与加载器说明

- BMCBL 的启动器、GPUI 界面、版本管理、下载、账号流程、世界编辑器和 Linux
  Proton / Wine 启动适配均在本仓库中以 Rust 模块独立实现。
- 本项目不是对其他启动器页面或业务代码的 1:1 搬运；BedrockBoot、BedrockLauncher.Core
  等项目只作为协议、文件格式和兼容性研究参考，BMCBL 的代码和模块结构独立维护。
- BMCBL 使用自有的 [BLoader](https://github.com/Chlna6666/BLoader) 原生加载器项目。
  BLoader 负责原生 Mod 加载以及 Windows Win32 GDK 的 XUser Bridge，BMCBL 负责启动编排、
  配置、账号会话准备和 UI 集成。启动器构建不再嵌入 BLoader 或崩溃记录器。
  启动器启动后台、管理中启用 BLoader、安装或实际启动需要 BLoader 的游戏时，按游戏 EXE 架构
  从官方 BLoader Release 检查并下载
  `*.windows.x64.zst` 或 `*.windows.arm64.zst`；Linux/Wine 同样以 Windows 游戏架构为准。
  普通 ZIP 仅供其他开发者使用，不参与启动器自动更新。
  每种游戏架构只保留一份当前运行时，离线仅使用已验证的当前版本；旧内嵌整对文件可首次校验迁移，
  不保留历史回退版本。新安装需先有对应的机器更新包。

## 开发环境

### 必要条件

- Windows 10 / Windows 11。
- Rust stable，项目使用 edition 2024。
- MSVC 工具链和 Windows SDK。
- Git。
- 可访问 Cargo registry 和所用 Git 依赖。

工作区 crate 位于本仓库 `crates/`，通过根 `Cargo.toml` 的 `[workspace]` 管理；
外部依赖来自 crates.io 或锁定版本的 Git 依赖（见 `Cargo.lock`），不要求额外的同级仓库。
需要修改依赖来源时，在 PR 中说明原因并更新 `Cargo.lock`。

### 构建与运行

```powershell
cargo run --bin BMCBL
cargo build --release --bin BMCBL
```

发布包：Windows 仅含 DX11；Linux 的同一个二进制包含 Vulkan 和 OpenGL。以下为本地开发构建选项：

Windows 默认编译 DX11、DX12、Vulkan 和 OpenGL 4.5，默认启动和回退顺序为
DX11、DX12、Vulkan、OpenGL；可在设置中指定其它首选后端。Linux 默认使用 Vulkan，并提供
OpenGL 4.5。`--no-default-features` 在 Windows 保留 DX11、在 Linux 保留 Vulkan；
可按需重新开启 `gpui-windows-dx12`、`gpui-windows-vulkan` 和 `gpui-opengl`。
指定 adapter 或禁用 renderer fallback 时保持严格选择。

```powershell
cargo run --bin BMCBL
cargo run --bin BMCBL --no-default-features
cargo run --bin BMCBL --no-default-features --features gpui-opengl
```

`build.rs` 会嵌入 Windows 图标、manifest、字体、本地化和图片；不在构建时下载或嵌入 BLoader。

### 常用检查

```powershell
rustfmt --edition 2024 <改动文件...>
cargo check -p bmcbl
cargo test -p gfx-core
pwsh -File scripts/check-docs.ps1
```

更细的 feature、后端与测试分级见 [docs/BUILD_AND_TEST.md](docs/BUILD_AND_TEST.md)。

项目约定 Rust 代码使用：

- edition 2024。
- `unsafe_code = "warn"`。
- Clippy `all` 和 `pedantic` 为 warn。
- 库代码避免 `unwrap()`，优先使用 `?` 传播错误。
- 所有 `unsafe` 块必须写 `// SAFETY:` 注释。
- UI 逻辑遵守 `src/ui` 模块职责划分，避免把 IO、解析、缓存和长任务塞进 render 方法。

### 插件开发

安装 WASM target：

```powershell
rustup target add wasm32-unknown-unknown
```

构建示例插件：

```powershell
cargo build --manifest-path examples/plugins/hello-wasm/Cargo.toml --release --target wasm32-unknown-unknown
cargo build --manifest-path examples/plugins/bedrock-notes/Cargo.toml --release --target wasm32-unknown-unknown
```

示例插件的 `build.rs` 会调用 `bmcbl_plugin_api::pack::auto_pack()`，
自动生成 `.bmcblx` 包。也可以使用 `crates/bmcbl-plugin-api` 中的 `bmcbl-plugin-tools`
进行手动打包。

### 本地化

本地化文件位于 `assets/locales/*.lang`，用户协议文本位于 `assets/locales/agreement/*.md`。
占位符语法、Rust 入口、新增文案流程与校验方式见 [docs/I18N.md](docs/I18N.md)。

## 开发注意事项

- 不要重新引入 Tauri、WebView、Vite 或 React 作为主界面依赖。
- GPUI framework 代码不得依赖 BMCBL 应用路由、页面、资源、下载服务或窗口策略。
- `src/ui` 只负责渲染和协调 UI 状态；网络 IO、解析、下载、缓存和持久化流程应放在
  `src/core`、`src/downloads`、`src/config` 或其他后端模块中。
- 修改地图窗口时先读 [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) 与
  `src/ui/window/map_viewer`，保持可见瓦片流式渲染、缓存和取消 generation 语义。
- 处理世界写入功能时必须保留显式确认、历史捕获和错误反馈，不能静默丢弃失败。
- 新增运行时资源应通过 `build.rs` 或 `include_bytes!` / `include_str!` 嵌入；必须落盘的
  DLL 或驱动负载应写入本地 app data / cache 目录。

## 文档

- 文档入口：[docs/README.md](docs/README.md)
- 架构：[docs/ARCHITECTURE.md](docs/ARCHITECTURE.md)
- 构建与测试：[docs/BUILD_AND_TEST.md](docs/BUILD_AND_TEST.md)
- 命名：[docs/NAMING.md](docs/NAMING.md)
- crate 目录：[docs/CRATES.md](docs/CRATES.md)

文档约定：中文为第一语言；crate README 提供中英双语；不收录测试输出、benchmark 原始
数据、改名历史或带日期的计划草稿。

## 致谢

- MCAPPX：版本索引与元数据支持。
- MCMrARM / mc-w10-version-launcher：Windows Update 协议和版本获取思路参考。
- BedrockLauncher.Core：GDK 解包等 Bedrock 相关实现参考。
- Aetopia / AppLifecycleOptOut：UWP 最小化停滞修复参考。
- MCIM：CurseForge 镜像和下载加速服务。
- GPUI / Zed GPUI：原生 UI 和渲染框架基础。

## 版权与免责声明

BMCBL 遵循 GPL-3.0（GNU General Public License, version 3）。完整许可条款见
[LICENSE](LICENSE)。项目仅用于学习、研究和社区交流。

Minecraft、Minecraft Bedrock Edition 及相关商标、素材和服务归 Mojang Studios /
Microsoft 所有。本项目不是 Mojang 或 Microsoft 的官方产品，也不与其存在从属关系。
