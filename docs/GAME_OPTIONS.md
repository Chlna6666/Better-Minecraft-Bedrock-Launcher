# Bedrock 游戏选项编辑器

入口：游戏库 → 选择实例 → 实例设置 → 游戏选项。GDK 先在该页选择玩家；UWP 使用该实例与版本对应的本地设置目录。切换「可视化」与「源文本」共用草稿，点保存才会写盘。退出游戏后再保存。备份在同一目录的 `options.txt.bmcbl.bak`，每次成功写入保留上一份内容。

## 字段识别

只为原文件里实际出现一次、类型和语义已经核对的键提供控件。版本号从实际安装包清单获取；对已知有加入版本的字段再做版本筛选。其余非敏感且唯一的键可以在「其他字段」按名称搜索、按前缀分组、逐项编辑原始值。身份和敏感键、重复和异常记录不会当成普通设置；整份源文本可查看，写入时另行校验。不将整套新版默认值灌入旧文件，也不将一个平台的设备限制视为所有设备的能力。

- `gfx_vsync` 是存为 0/1 的开关；`gfx_ui_profile` 的 0/1 代表两种界面布局，不是布尔值。
- `gfx_gamma`、音量、灵敏度等使用实数，不能因为当前值写成 0 或 1 而变成开关。
- `gfx_viewdistance` 用方块而非区块；不把早期表示滑块档位的 `gfx_renderdistance` 当作该字段的别名。
- 对旧键（如 `ctrl_sensitivity`）和分设备的新键（如 `ctrl_sensitivity2_mouse`）分别就地编辑，不互相改名。
- 名称优先读取当前安装中原版资源包的对应语言；已知语言清单从该包的 `texts/languages.json` 获取。无法读取时回退启动器翻译。避免猜测无法证实的标签和代码间映射。

### 图形 API 和画质

- `graphics_api`：Wiki 从基岩版 1.21.120 起记录为 0/1，不是「0=DX11、1=DX12」的公开承诺。在两份本机 Windows GDK 文件中都观察到值 0，旧 UWP 文件中没有。在没有 Windows 实际后端切换证据的情况下，编辑器只显示原始枚举和该限制，不给旧版本补写。
- `graphics_mode`：这是画质模式；游戏原版资源和 [Microsoft Learn：Vibrant Visuals](https://learn.microsoft.com/en-us/minecraft/creator/documents/vibrantvisuals/introvibrantvisuals?view=minecraft-bedrock-stable) 明确它不同于 API。显示简易、精美、灵动视效和光线追踪，实际可用性取决于硬件和资源包。阴影、反射、体积雾、升频、材质流送、视距、垂直同步和限帧是独立设置。
- `gfx_max_framerate:0` 表示不限帧，不证明实际渲染或显示能达到某一帧率。
- 启动器 GPUI 的 D3D11/D3D12 选项只影响启动器，不会冒充游戏后端开关。

## 持久化边界

以实例解析的数据根目录为边界，只读取指定账户的文件；不搜索其他账户作为回退。文件不存在则提示用该账户运行游戏，不创建通用模板。保存前复核内容快照、游戏进程和目录；使用同目录临时文件替换，不截断原件。表单只改目标值，保留 BOM、行结尾、未知键、冒号及排列顺序。源文本允许编辑未识别字段，但其游戏语义无法验证；保护账户身份字段和旧版本标记。未改动的不规范或新版本字段不会因编辑其他字段被清理。

参考：[Minecraft Wiki 的基岩版 options.txt](https://minecraft.wiki/w/Options.txt_(Bedrock_Edition))；[Microsoft Learn：Windows GDK 目录迁移](https://learn.microsoft.com/en-us/minecraft/creator/documents/gdkpcprojectfolder)。Wiki 是社区维护的字段资料而非微软的完整 schema；字段表配合实际 UWP/GDK 文件及当前版本原版资源进行核对。

## 核对与回归

字段表包含 186 种分别核对类型的键。Windows 本机旧 UWP 文件（380 行）实际出现其中 73 个；两份 GDK 文件（520、522 行）分别出现 156、157 个。最终可视化数量还取决于版本、重复键和值的表示。没有核实的键不会用数值 0/1 猜成布尔开关。以上不是所有版本的兼容性保证。

在仓库根目录运行 `cargo test -p bmcbl --lib core::minecraft::options::tests` 可重跑隔离用例。测试覆盖旧/新目录、多账户、类型和版本识别、外部写入、备份、未知字段及原文件格式，不使用真实玩家设置。
