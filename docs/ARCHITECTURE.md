# 系统架构

本文描述 BMCBL 工作区的稳定分层、crate 职责和依赖方向。实现细节以代码和 rustdoc 为准；
跨层变更需要同步更新本文或新增 ADR。

## 1. 分层总览

```mermaid
flowchart TB
    subgraph App["应用层"]
        UI["src/ui\nGPUI 页面/组件/窗口/地图预览"]
        Core["src/core\nMinecraft/版本/资源/地图"]
        Downloads["src/downloads\n下载与完整性校验"]
        Config["src/config\n配置与迁移"]
        Plugins["src/plugins\nWASM 插件宿主"]
    end
    subgraph Framework["应用框架"]
        Egpui["egpui\n生命周期/运行时/服务/UI bridge"]
        EgpuiBuild["egpui-build / egpui-manifest"]
    end
    subgraph UiCore["UI 核心"]
        Gpui["gpui\n窗口/实体/元素/布局/场景/呈现"]
        Gpui3d["gpui_3d\n游戏级 3D 渲染器 + 可选侧载"]
    end
    subgraph Gfx["图形层"]
        Nova["nova-gfx\ngfx-core + 后端"]
    end
    subgraph Domain["领域与存储"]
        Bedrock["bedrock-world / bedrock-leveldb\nbedrock-map-render / bedrock-scene / block-model / voxel / brarchive"]
    end
    UI --> Core
    UI --> Bedrock
    UI --> Config
    UI --> Plugins
    Core --> Downloads
    UI --> Gpui
    UI --> Egpui
    Egpui --> Gpui
    Gpui --> Nova
    Gpui3d --> Gpui
    Gpui3d --> Nova
    Core --> Bedrock
```

## 2. 依赖方向（硬性规则）

```text
BMCBL app (src/)
  -> egpui, gpui_platform, gpui, gpui_3d, gfx-core, bedrock-*, bmcbl-plugin-runtime
egpui -> gpui_platform + gpui
gpui_3d (纯 3D 模块) -> gfx-core (+无 UI 的通用库)
gpui_3d (feature: gpui-sidecar) -> gpui + gfx-core  # 默认启用，可 --no-default-features 禁用
gpui -> gfx-core + 所选 gfx-<backend>
gpui_platform -> gpui + target(gpui_windows | gpui_linux | gpui_macos)
gpui_windows / gpui_linux / gpui_macos -> gpui
bedrock-scene -> bedrock-world + bedrock-block-model + bedrock-map-render + gpui_3d (无 gpui-sidecar)
gfx-<backend> -> gfx-core (+ gfx-memory / gfx-shader)
```

- **禁止反向依赖**：`nova-gfx`/`gfx-*` 不得依赖 `gpui`、`egpui`、应用代码或任何 UI 概念；
  `gpui` 不得依赖 BMCBL 应用层。
- **窗口系统隔离**：`gfx-core` 不依赖 `winit`/`raw-window-handle`；native surface 由各 backend
  的 `SurfaceDevice::SurfaceTarget` 定义。
- **应用框架不拥有业务**：`egpui` 只提供生命周期、运行时、UI bridge、i18n、通用系统托盘/通知/单实例与持久任务抽象；
  下载/存档/地图等语义留在 `src/`。
- **领域 crate 不依赖 UI/GPU**：`bedrock-*` 负责 Bedrock 数据与 CPU 渲染，不依赖 `gpui`。
- **Bedrock 场景构建在领域层**：`bedrock-scene` 将已解码的区块与结构转换为带材质的面、网格和体素描述，
  提供边界快照用于相邻区块的增量构建。它复用 `bedrock-map-render` 的调色板和纯引擎的
  CPU 侧数据类型。世界读取、可见区块调度、纹理上传和 GPU 提交由调用方负责。
- **世界语义与数据库机制分层**：`bedrock-world` 是可复用的地图数据中间层，负责解析、查询和
  编辑有类型的世界数据，包括 `level.dat`、玩家、区块、方块、群系、实体和地图物品；通过
  `WorldStorage` 抽象读写记录，事务统一校验并提交。它不要求调用方直接依赖 LevelDB，可使用
  内存或其他存储实现。新增世界域（例如事件或游戏刻）应归入相应的 `bedrock-world` 领域模块。
  `bedrock-leveldb` 只负责原始键值数据库和文件机制，不承载地图数据语义。
- **NBT 编解码独立**：`bedrock-nbt` 拥有 NBT/SNBT 数据模型、二进制编码与文本解析，
  不依赖世界、存储或 UI；`bedrock-world` 依赖它，并继续管理 `level.dat` 文件头、
  历史版本语义和世界数据校验。应用可直接使用 `bedrock-nbt`。

以上约束即 gpui 与 nova-gfx 的边界；跨层变更需同步更新本文。

### 2.1 3D 引擎 / 通用图形 API / 可选 UI Sidecar

- **渲染生产链**：`gpui_3d` 的 Scene → CPU/GPU 准备 → Resident Buffer/3D Texture →
  Compute/DrawIndirect → `nova-gfx` 原生离屏提交 → 颜色视图和原生提交句柄。
- **UI 消费链**：`gpui_3d::scene_view` 的 Sidecar Adapter → `gpui` 视图布局、裁剪和
  颜色视图采样 → Swapchain Present。纹理合成不意味着 3D 命令被绘制成 2D。
- **资源与同步链**：GPU Owner 负责设备访问合法性、提交顺序和 `SubmissionId`；只有
  GPU Fence 完成才能释放/复用在途资源。具体到稳定物理 Draw Slot：
  `SceneView` 每次 Native DrawIndirect Producer 被接受后记录实际 `SubmissionId`；
  Section 卸载时解除逻辑身份，但将旧 DrawParams/Instance/Bounds 槽位隔离到该
  Producer 的退休队列。后端没有可靠 Producer ID 时，在默认有序图形队列上以
  真实 GUI Consumer Fence 作保守上界，或等待 GPU Owner 全部已提交工作完成。
  GPU 生成的 MeshArena 子分配由 Compute/Graphics 多个提交引用，当前仍需
  更保守的全局完成证明，不得错用 Sidecar 单次 Consumer Fence。
  `BaseIdentity` 包含 `Mesh::generation()`，避免同一 MeshId 新几何覆写在途槽位。
  图的逻辑 `GpuTransition` 必须经原生 API Barrier 和队列同步执行后才能当作已满足。
  不能用 CPU 等待补齐缺失的 GPU 同步。
- **可测量边界**：CPU 场景准备、GPU Owner 主机工作、原生离屏提交、原生 GPU
  BufferUpload/GeneratedMesh/DrawIndirect 时间戳、GPUI Consumer 合成、Present、
  Fence 等待分别记录；只用完成的原生计时样本推断 GPU 执行成本。
- **可选适配原则**：纯 3D 内核模块禁止引用 `gpui::`；`RendererExtension`、
  GPUI Layout/Painter、Sidecar 已通过 Cargo `gpui-sidecar` feature 隔离。
  默认启用以保持启动器行为，独立 3D 应用使用 `--no-default-features` 构建纯引擎，
  无 GPUI 依赖；独立游戏窗口和 Swapchain 仍由消费方提供。
- **默认队列与失败路径**：普通 Sidecar 的 3D 生产者和 UI 消费者默认使用同一条有序
  GPU 图形队列。只有原生 GPU 时间戳证明有收益时才切换到独立物理队列；
  nova-gfx 的通用 IndependentGraphicsIfAvailable 能力仍应保留。性能优化不得以降低画质、
  跳过正确的 Shadow Pass、降帧或每帧 CPU 同步换取表面加速；多 SceneView、窗口尺寸变化、
  挂起/恢复、GPU 设备丢失及在途资源复用都必须有失败路径。


## 3. crate 职责

| crate | 职责 | 关键约束 |
| --- | --- | --- |
| `gpui` | 窗口、实体状态、声明式元素、布局、输入、文本、场景与呈现调度 | 通用 UI 核心，不含 BMCBL 业务；渲染后端通过 nova-gfx |
| `gpui_platform` | 原生应用组装 | 选择桌面平台实现并注入 GPUI |
| `gpui_windows` | Win32 窗口、输入、DirectWrite 和显示时钟 | 拥有 Win32 资源，提供原生帧唤醒 |
| `gpui_linux` | Wayland、X11 和无窗口事件循环，以及窗口与 XDG 桌面设置 | 拥有 Linux/FreeBSD 窗口事件循环 |
| `gpui_macos` | AppKit 窗口、输入、CoreVideo 和 libdispatch | 拥有 AppKit 资源并将 Metal layer 接入呈现 |
| `gpui_3d` | 游戏级 3D 引擎：Scene、GPU Resident、剔除、构网、Graphics/Compute 工作图、DrawIndirect、离屏输出及 GPUI 可选侧载 | 3D 原生 Pass 编码及调度归 3D 引擎；窗口/Swapchain 由 UI/应用拥有 |
| `gpui_tokio` | GPUI 与 Tokio 任务集成 | 不把 Tokio 句柄泄漏进 UI 状态 |
| `gpui_hooks` / `gpui_hooks_macros` | GPUI hooks 与宏 | 只封装 UI 状态复用模式 |
| `gpui_macros` | GPUI 派生宏镜像 | 与上游宏保持行为一致 |
| `lucide_gpui` | Lucide 图标资产到 GPUI 的适配 | 构建期生成图标数据 |
| `egpui` | 桌面应用 host、Tokio/Rayon 运行时、任务 scope、UI bridge、i18n、系统托盘/通知/单实例、持久任务 | 不包含路由、下载、地图等产品语义 |
| `egpui-build` / `egpui-manifest` | `App.toml`/manifest 校验、资源索引、平台打包计划 | 构建期契约，不执行打包工具 |
| `nova-gfx` 族 | 后端无关图形 API 与 DX11/DX12/Vulkan/OpenGL/Metal/WebGL 实现 | 纯图形库，详见 [CRATES](CRATES.md) |
| `bedrock-world` | Bedrock 世界/level.dat/NBT/玩家/区块读写与多版本语义 | 拥有 Bedrock 世界语义 |
| `bedrock-leveldb` | Mojang 修改版 LevelDB 存储引擎 | 只负责存储机制 |
| `bedrock-map-render` | 世界瓦片 CPU 渲染 | 不依赖 gpui |
| `bedrock-scene` | Bedrock 区块与结构的 3D 场景构建、材质与邻块边界 | 输出 CPU 侧几何与材质描述 |
| `bedrock-light` | 有界体素天空光/方块光传播 | 不依赖 UI、GPU 或世界存储 |
| `bedrock-block-model` | 资源包方块模型解析 | 只产出模型描述 |
| `bedrock-brarchive` | BRArchive v1 只读访问 | 不负责解包/解码 |
| `bedrock-voxel` | 图片/OBJ → 方块放置计划 | 不直接写世界 |
| `bmcbl-plugin-api` / `-macros` | WIT 契约、guest 绑定、宏与 `.bmcblx` 打包 | API 版本 `1.0.0`，manifest schema `1` |
| `bmcbl-plugin-runtime` | wasmtime(Cranelift) 组件运行时：epoch 中断、内存熔断、capability 门禁、编译缓存 | 组件模型（WIT `bmcbl:plugin@1.0.0`），不依赖 GPUI |

完整 crate 目录、状态与边界见 [CRATES](CRATES.md)。

## 4. 渲染栈

### 4.1 分层

1. **gpui**：布局/绘制生成不可变 `Scene`，按帧生成 `PresentationPacket`；保留模式重绘、
   damage 合并、部分呈现策略由 gpui 决定。
2. **gpui 的 nova 渲染器**：把场景编码为 `FrameUpload`、`RenderCommand` 列表与
   `RenderPassCommands`，管理 atlas、blur、path mask、retained 资源与提交跟踪。
3. **nova-gfx**：设备/资源/管线/命令/swapchain/surface 原语；backend 负责原生
   acquire/present 同步。核心入口：
   - `PresentationDevice::render_and_present(&PresentFrameDescriptor)`
   - `PresentationDevice::render_to_textures(&[RenderPassCommands])`
   - `SurfaceDevice::{resize_swapchain, recreate_swapchain, swapchain_extent, resolve_composite_alpha}`
4. **backend**：DX11/DX12/Vulkan/OpenGL/Metal/WebGL。`gfx-core` 是无 UI、无窗口句柄的公共契约。

通用 `RendererExtensionPass` 仍可服务普通 UI 扩展；但 `gpui_3d` 的普通 `SceneView`
通过 `gfx-core::OffscreenSubmissionDevice` 创建和提交自己的原生 Graphics Pass，
不再交由 GPUI 重编码/整理 DrawIndirect。GPU Owner 只借出设备访问入口并接收
`SubmissionId` 进行非阻塞 Fence 跟踪；GPUI 最后在对应布局位置采样 3D color view。
`gpui_3d` 的 Graphics→Compute→Composite 效果链尚在逐步迁移，不能将目前的逻辑
`GpuWorkPlan` 检查当作已实现原生 Barrier。提交确认和 GPU Fence 完成是两个独立事件：
前者仅表示 Native Queue 接受工作，后者才允许资源退休。扩展不拥有窗口或 Swapchain。
时间相关扩展可复用不可变 Paint 连续呈现，不触发 UI 布局。
Windows 的 `gpui-gpu-owner` 独立线程负责呈现。窗口指标中的 `renderer_extension_prepare`
单独记录扩展准备的主机耗时，它包含在 `renderer_scene_prepare` 内；两者不可相加，也不等于
GPU 执行耗时。离屏提交与原生等待需分别结合 `offscreen_render` 和后端指标分析。

地图 3D 预览选择最新可用完整游戏安装的原版资源栈；候选安装用于回退，不混合不同版本的
覆盖包。应用负责贴图解码与 mip 生成：颜色图按透明覆盖率过滤，法线与 MER/MERS 数据图
按线性通道过滤。MERS 的 Alpha 表示次表面散射，不能当作透明度清除粗糙度数据。

地图环境、雾与色调的业务着色器属于应用层。BMCBL 通过 `gpui_3d::ScreenShader` 提供
预编译的后端着色器，并以 `ScreenProgram` 选择效果；同一 provider 类型的产物保持不变。
`gpui_3d` 保留通用屏幕 Pass、帧参数布局、资源和缓存生命周期，未指定 provider 时使用
内置环境与色调曲线。

### 界面动画路径

仅改变画面、不改变布局和命中区域的动画，走 GPUI 保留式呈现轨道。页面和子页的位置、
透明度一起采样，不逐帧修改 `left` / `top` 或边距。复杂页面需在同一个合成层里移动文字、
SVG、图像及裁剪；切换时直接使用新页面，动画无需等待结束，系统减少动画时不做位移。

只有真正改变尺寸、布局、可见内容或命中区域的交互才走布局轨道，例如拖拽抽屉、
列表折叠、滚动位置与逐帧变化的数字。迁移动画的验证要同时看逐帧位移、帧间隔和
快速反向切换。如果只删了无调用的兼容 API，不把清理本身计作性能收益。

### 4.2 帧流程（概念）

```text
platform input -> gpui window/entity update
  -> element tree render/prepaint/paint
  -> Scene + PresentationPacket
  -> nova renderer frame encoding
  -> gfx commands / offscreen passes
  -> acquire + submit + present (surface)
  -> frame-ready callback / deferred submission tracking
```

`present_region` 是图形边界的“变化区域”参数；`DirtyRegion`/damage 的合并策略属于 gpui。

### 4.3 后端选择

- Windows 默认构建：DX11（target 依赖）+ DX12 + Vulkan + OpenGL；应用默认后端 `dx11`，
  可在设置中切换。
- Linux：Vulkan（默认）+ OpenGL 4.5；Wayland/X11 由 gpui 平台层选择。
- macOS：应用支持处于规划与技术规范设计阶段，尚未提供；gpui 的 Metal 代码作为目标平台实现维护，不代表启动器或 GDK 游戏已可用。
- WebGL 后端为 stub，`gfx-metal` 的离屏路径仍有未实现能力，详见各 crate README。

## 5. 运行时与线程

- **前台 UI 线程**：`gpui::App`/`Window`/渲染器由 owner 线程持有；GPU 设备不是 `Send`。
- **egpui 运行时**：应用拥有的 Tokio runtime 处理网络/IO，Rayon 处理 CPU 密集任务；
  `TaskScope` 提供取消与终态；`UiHandle`/`UiStreamBridge`/`UiTaskBridge` 把后台结果
  合并后送回 GPUI 前台执行。
- **gpui_tokio**：在 GPUI 任务域中安全使用 Tokio 的适配层；禁止在 render 路径阻塞等待。
- **插件**：WASM 组件（`wasm32-wasip2` + wit-bindgen）在 wasmtime 沙箱中执行；guest
  侧绑定构建期生成，host 能力通过 WIT 接口分组暴露并按 capability/allowlist 门禁，
  UI 注入和事件订阅走插件运行时，不直接持有 GPUI 内部句柄。

### 应用级 Hook 与副作用生命周期

渲染所拥有的局部状态继续使用 `gpui_hooks`。不依赖帧时序的应用订阅、后台任务或文件监听可使用
`src/ui/hooks/effect.rs` 的依赖驱动 Effect：依赖不变复用资源，依赖变化先释放旧资源，组件销毁时
自动清理。管理页的文件更新通过 `src/ui/hooks/asset_changes.rs` 统一调度；每次只观察当前实例、
账号和资源类型的直接目录及已声明的实际文件依赖，合并原生通知并以低频元数据检查处理漏事件。
领域层 `manage/snapshots` 将变更规范化为资源路径，通过现有 AssetChange 事件更新快照和对应
图片缓存。禁止递归轮询世界 LevelDB 或依赖游戏进程退出；切换作用域必须取消旧订阅和丢弃过期结果。
页面首次显示应优先使用同作用域的已完成快照，后台校验不清空列表或阻塞 UI。观察版本与显示内容分开；
内容相同只更新观察版本，不发布 AssetChange；仅图片变化通过独立保留的缩略图 Entity 通知对应的卡片，
无需写入整页全局状态。新增、删除、名称及排序等结构变化才更新必要的列表布局。

## 6. 应用层模块

| 路径 | 职责 |
| --- | --- |
| `src/ui` | 新版 UI 的页面、组件、窗口、主题；只做渲染与 UI 协调 |
| `src/old_ui` | Old UI 的页面、组件和临时界面状态，复用同一组应用服务 |
| `src/cli` | 终端命令行子命令、输出格式与退出码 |
| `src/startup_args` | 启动程序的参数：快捷方式、文件关联、更新器与兼容别名 |
| `src/core` | Minecraft/GDK/版本/账号/CurseForge/地图等领域逻辑 |
| `src/core/minecraft/game_package.rs` | 游戏包来源、缓存策略和获取入口，供安装与导入共用 |
| `src/downloads` | 传输任务、并发、Windows Update 协议与完整性校验 |
| `src/config` | 配置结构、默认值、迁移、持久化 |
| `src/plugins` | 插件加载、manifest、宿主服务和权限。引擎在 `bmcbl-plugin-runtime`，插件页面由 `src/ui/views/plugin` 使用 GPUI 呈现 |
| `src/i18n` | 运行时多语言 |
| `src/tasks` / `src/utils` / `src/http` / `src/archive` | 任务、工具、HTTP、归档支撑 |
| `src/ui/window/map_viewer` | 地图窗口：瓦片流式渲染、区块/记录编辑、结构导入导出、3D 预览 |
| `assets` | 构建期嵌入资源与本地化 |

主窗口由 `src/ui/interface.rs` 托管。UI 和 Old UI 按需创建，在同一原生窗口内切换；
账号、任务、插件注册表、游戏实例与独立地图工作区共享，页面状态分别保留。两个界面的
“设置 → 外观”都能更改 `app_state.interface`。新安装默认 `ui`；已有旧设置缺少该选择时，
先显示 Old UI，完成协议和引导后再询问。只有写入 `ui` 或 `old_ui` 成功才切换，保留旧版
也是明确选择。启用减少动态效果时直接替换界面，不播放整窗动画。

地图窗口的高层语义：可见瓦片按视口流式加载，缓存/解码/generation 可取消；世界写入必须
显式确认并记录历史；具体实现见 `src/ui/window/map_viewer` 与 `src/core` 相关模块。

3D 编辑器按离散圆形选择区块列（最大半径 256 区块），在 IO/构网前排除圆外候选。
缓存保留圆外的少量邻接列，进入和退出圆形范围只切换对应稳定节点的可见性。
材质路径索引保存在应用缓存中，以解析后的资源定义、资源路径目录、资源包顺序与
索引版本确定有效期；查找不执行磁盘写入，由后台 worker 合并持久化。

## 7. 相关文档

- [BUILD_AND_TEST](BUILD_AND_TEST.md)：构建、feature、测试分级
- [CONTRIBUTING](CONTRIBUTING.md)：变更流程与边界检查
- [NAMING](NAMING.md)：公共/内部命名
- [CRATES](CRATES.md)：crate 目录
