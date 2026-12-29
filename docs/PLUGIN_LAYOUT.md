# 插件资源根布局

> 一个插件、一个身份、一个资源根目录、一套生命周期。插件根固定为
> `plugins/<plugin_id>/`；原生库、批准状态、游戏 Mod 与持久化数据都归属其中。

## 目录

| 路径 | 所有者 | 用途 |
| --- | --- | --- |
| `plugin.toml` | 安装包 | 清单、权限与入口声明（保持既有格式） |
| `plugin.wasm` 等入口 | 安装包 | Wasm 组件入口 |
| `assets/`、`README*`、`lang/`、`config/default.toml`、`config/schema.toml` | 安装包 | 只读资源；通过 `read_resource_*` 访问 |
| `config.toml` | 用户/宿主 | 用户配置；更新时原位保留 |
| `game-mods/<module_id>/<sha256>.dll` | 安装包（内容寻址） | 声明的游戏 Mod 载荷；新旧 SHA 可共存 |
| `data/game-mods.json` | 宿主 | 声明路径 → 当前安装 SHA/相对路径的索引 |
| `native/<sha256>/module.dll` | 宿主/安装包（内容寻址） | 原生库；加载前必须由用户按 SHA 批准 |
| `data/approvals/native/<sha256>` | 宿主 | 原生库批准标记，安装包不能写入 |
| `data/approvals/game-mods.json` | 宿主 | 按游戏安装版本哈希授权的模块 SHA |
| `data/kv/` | 宿主 | 插件 KV 存储（原 `cache/plugins/storage/<id>`） |
| `cache/`、`temp/` | 宿主 | 可安全清理；不参与更新保留 |

子目录按需创建；安装/更新不会生成空目录。

## 生命周期

- **安装**：`.bmcblx` 解包到 `plugins/.bmcbl-plugin-install-*`，校验后首次安装整体改名到插件根；包内 `native/` 只接受当前平台的动态库文件名，按实际 SHA 安装，不创建批准标记；`game-mods/` 按 `data/game-mods.json` 建立内容寻址载荷。
- **更新**：只替换包拥有的文件，`config.toml`、`data/`、`native/` 原位保留；先写 `plugins/.bmcbl-plugin-transaction-<id>.json`，`plugin.toml` 最后替换作为提交点，失败或崩溃按日志回滚。相同 SHA 的原生/Mod 文件不重复复制、不覆盖正在使用的文件。
- **卸载**：立即移除清单与入口、停止后续加载，并在 `.bmcbl-plugin-state.toml` 持久化 `pending_remove`；被原生模块或游戏进程占用的文件留在原位。清理只由原生模块释放、游戏进程退出、启动恢复等事件触发，不使用常驻线程或目录轮询。
- **迁移**：旧 `plugin-native/<id>/`、`plugin-game-mods/`、`cache/plugins/storage/<id>` 在启动时按 `layout_version` 一次性迁入插件根；校验目录名、插件清单与文件 SHA，失败保留旧数据并在下次启动重试，成功后删除旧全局目录。

## 路径安全

- 所有相对路径拒绝绝对路径、`..`、`.`、反斜杠、ADS `:`、保留设备名、尾随点/空格和空组件。
- 宿主可写目录（`native/`、`data/`、`game-mods/`、`cache/`、`temp/`）逐段拒绝符号链接/junction；插件根本身必须是 `plugins/` 下的真实目录。
- 资源读取仍要求 `resource.read` 能力与 `permissions.resource.allow`；保留目录不能被声明为普通资源。
- 原生库加载前重验 SHA 与批准标记；游戏 Mod 启动前重验 SHA、PE x64 与所属插件根。

## 批准与权限

- 批准记录只由宿主写入；安装包内容、WASM 插件和列表文件都不能直接创建批准。
- 批准严格绑定 SHA-256：更新产生的新原生库或游戏 Mod 不会继承旧文件的批准。
- 包内原生库使用 `native::request_installed(sha256)` 请求宿主弹窗批准；没有批准时 `native::load` 继续拒绝。

## 桌面工作台（可选）
普通插件页面继续使用现有 WIT 1.0.0 契约和表单布局。需要利用整个桌面区域的工具，在 Cargo 插件元数据中声明：

```toml
[package.metadata.bmcbl-plugin.workspaces.localize]
multiline_inputs = ["val:"]
```

对应生成的 plugin.toml 使用 [workspaces.localize]；localize 替换为已注册的页面 ID。只声明插件自身的页面，不扩大宿主权限。

SDK 的 workspace_page(toolbar, sidebar, detail, status) 约定四个根槽位；workspace_pane(header, body, footer) 约定三槽。sidebar 可为空；非空时，列表内容用 workspace_list_item 声明原生可选行。宿主负责自适应宽度、分隔线、面板独立滚动、固定页头/操作区和状态条。列出的 multiline_inputs action 前缀使用公共 PlainText 多行编辑器，Change 传递真实文本（含换行）。不需要自制弹窗或插入全局样式。旧包无 workspace 声明时不受影响；无效槽位结构退回普通页面布局。

## 原生路径字段（公共组件）

工具页用 `View::path_picker(value, placeholder, action_id, picker)` 统一路径输入与系统文件选择。不要为每个插件再引入一套文件对话框或模拟文件浏览器。

```rust
use bmcbl_plugin_api::{PathPicker, View};

let source = View::path_picker(
    "",
    "选择或粘贴资源路径",
    "source",
    PathPicker::open_file("选择文件…", "Minecraft 资源包", &["mcworld", "mcpack", "zip"])
        .with_alternative(PathPicker::folder("文件夹…")),
);
let destination = View::path_picker(
    "",
    "保存位置",
    "destination",
    PathPicker::save_file("另存为…", "ZIP", &["zip"], "world.zip")
        .error("请选择新的保存位置。"),
);
```

- `folder`、`open_file`、`save_file` 分别调用原生目录、打开和保存对话框；`with_filter` 可追加文件类型，`with_alternative` 最多合并三个明确用途的选择按钮。`disabled(true)` 禁止编辑和浏览，`error(message)` 展示调用方的校验结果。
- 路径可键入、粘贴、清除；浏览按钮使用同一套 Input、Button、SVG 和主题标记；系统对话框异步绑定当前窗口，可用系统键盘交互，返回后恢复输入焦点。取消不修改字段、不触发 Action；确认发送与输入 Change 相同的 action-id/value，按 Enter 仍然发 `-submit`。
- 路径始终保留完整可编辑值。失焦时长文本按实际可用宽度省略，悬停可查看完整路径；编辑、选择或 IME 输入时光标自动保持可见。清空、选择新路径均可通过输入框 Undo 恢复上一草稿。尾部清除按钮固定占位，文字、选区、光标独立裁切；根据字段自身宽度而非窗口宽度折行，嵌套弹窗和窄侧栏无需另写布局。
- 每个逻辑路径字段请使用稳定且唯一的 action-id。宿主按插件、页面、generation、action-id 及同 action-id 的出现序号保留输入实体；工具栏或状态行插入/移除不会重置该字段的焦点与编辑历史。
- 文件筛选只约束原生选择，手动输入必须由插件自己的业务代码校验。保存对话框只返回路径（缺失后缀时按首个格式补全），不会创建、读取、覆盖文件；插件负责权限、输入内容、冲突与最终写入的校验。
- 本组件仅在插件自己已经注册的 `ui.page` 内响应真实用户点击。对话框结果绑定原页面和插件 generation，禁用或重载后的旧结果丢弃；不会发放文件系统 capability、原生库批准、WASI preopen 或任何授权。仅使用明确的可选 `InputNode.action_value` 版本化元数据；WIT 1.0 不变，老宿主降级显示手动输入框（不显示浏览按钮），普通输入和未知/无效元数据不改变行为。
- 设计参照：[Apple HIG File management](https://developer.apple.com/design/human-interface-guidelines/file-management)、[GTK FileDialog](https://docs.gtk.org/gtk4/class.FileDialog.html)、[Qt QFileDialog](https://doc.qt.io/qt-6/qfiledialog.html)、[Mantine FileButton](https://mantine.dev/core/file-button/)。使用本项目原生实现，不复制外部组件代码。

## 桌面数据工作台与紧凑表格（可选）

普通 `workspace_page` 列表布局保持不变。数据密集型工具可声明桌面表格栏位，统一采用宿主的原生行选择、字体、主题和轻分隔线；插件只提供内容和行为。

```toml
[workspaces.review]
multiline_inputs = ["edit:"]
centered_when_empty = true
table_columns = [
  { title = "原文" },
  { title = "译文", hide_below = 420 },
  { title = "状态", width = 76 },
]
```

- `workspace_table_row(&[source, target, status], action, value, selected)` 的栏位与 `table_columns` 一一对应。列表中的多行字符仅在摘要视图被折为单行，原始数据仍按原样显示在详情编辑器。
- 自动按当前窗口调整表格与详情宽度；可通过 `hide_below` 在窄栏收起非核心列。具有 `width` 的列固定宽度，其余分享可用宽度。详情和表格独立滚动，操作区保持在视口内。
- `centered_when_empty` 使单栏文档打开状态居中、保持内容自然高度；窄窗可滚动。常用确认动作用主按钮，次要工具命令用 `View::ghost_button`。不应让每个区块都成为独立卡片。
- 仅增加清单可选字段与普通 WIT ButtonNode 的 SDK helper，不变更 WIT 1.0 或权限。使用这些新增清单字段的包需要支持桌面表格布局的新宿主，旧插件仍按原布局运行。

参考：[shadcn/ui Data Table](https://ui.shadcn.com/docs/components/radix/data-table)、[shadcn/ui Resizable](https://ui.shadcn.com/docs/components/radix/resizable)、[Radix Themes Button](https://www.radix-ui.com/themes/docs/components/button)、[Radix Themes Typography](https://www.radix-ui.com/themes/docs/theme/typography)、[Apple HIG Toolbars](https://developer.apple.com/design/human-interface-guidelines/toolbars)、[Apple HIG Layout](https://developer.apple.com/design/human-interface-guidelines/layout)。仅参考组件的行为、层级及视觉原则，不引入外部框架、样式或资产。


### 全宽表格与并列比较编辑器
对于本地化、差异审核等需要同时阅读两列完整文字的工具，可以在对应 workspace 声明中加入 stacked_table = true。此时 workspace_page 的 sidebar 槽位是上方全宽表格，不是窄侧栏。detail 的 body 用一个容器包含两个 workspace_pane(header, body, footer)（例如原文与译文），宿主在下方等分实际可用宽度。body 是声明的 multiline_inputs 输入时，复用 GPUI PlainText 编辑器并填充实际剩余高度；其余内容独立滚动。分隔条响应拖拽和聚焦后的上下方向键，按布局实测尺寸更新比例；无窗口高度常数和重复背景计时器。表格内以 action value 稳定识别选中行，在条目变化时通过原生 ScrollHandle 将选中项滚动到最近可见边缘，不覆盖用户主动滚动。结果容器没有任何条目时，保留搜索工具栏但省略空表格、分页和分割线，直接显示插件提供的恢复操作。文档页头若首列为两个文本（完整文档名和副标题），宿主按实际分配宽度截断并提供完整文档名 tooltip。无效比较槽位回退普通详情；未声明 stacked_table 的既有工具不受影响。

资源打开等并列字段使用 View::select_full(...)：以下拉触发器的实际绘制宽度确定菜单锚点，普通 View::select 仍保留紧凑大小。View::command_enabled(label, action, primary, ghost, enabled) 声明不可用命令并保留操作位置；新宿主的禁用态使用与启用态相同的共享命令几何，不注册交互。由于旧宿主不识别禁用标记，插件始终仍须验证业务前置条件，禁止仅依赖 UI 执行安全判断。这些语义复用既有 WIT 字段，不更改 WIT 1.0.0 wire contract。

## 原生组件入口：NativeComponentPanel

SDK `NativeComponentPanel` 将缺失、随包待启用、检查、下载、校验、待授权、加载、已就绪及失败状态映射到同一宿主原生 Surface、SVG 图标、状态标签和右对齐操作区。插件仅提供实际状态、当前说明和已有 Action ID；不得将配置线程数、假百分比或尚未发生的下载/授权显示为事实。忙态自动隐藏重复安装主操作；可保留独立日志入口。

```rust
use bmcbl_plugin_api::{NativeComponentPanel, NativeComponentStatus};

let panel = NativeComponentPanel::new(
    "世界转换组件", NativeComponentStatus::Inactive, "待授权",
)
.description("本地组件随安装包提供，需校验并授权后才能处理存档。")
.primary("校验并授权", "install-native")
.secondary("查看日志", "show-log")
.finish();
```

此 helper 只产生普通 ViewTree，不执行 I/O 或变更授权；真正的下载、摘要校验和授权仍使用宿主的既有 native API。自包含安装包不得预写审批标记，必须由用户在宿主确认。下载/校验/授权复合 Job 无独立事件时，应使用可辨识的复合状态，不伪造具体阶段。


### 带工具栏的弹窗

警告、日志等需要滚动的弹窗使用 `View::dialog_sections(header, body)`。标题和关闭按钮仍由宿主绘制；说明、搜索及翻页等控件放在 `header`，仅 `body` 占用剩余高度并滚动。页码按钮传递实际目标页作为 action value，搜索输入提供当前查询；这类控件状态变化后正文回到顶部，刷新记录本身不会重置滚动。普通短确认不需要此布局。两槽仍为标准 WIT 1.0 视图，旧宿主可阅读完整内容但不会固定工具栏。
