# BMCBL CLI：能力与边界

CLI 和 GUI 共用实例目录、版本目录、资源解析/导入与玩家选项校验。以下是已连接的入口，不是对 GUI 全覆盖的承诺。独立终端进程不是运行中 GUI 的控制端。

| GUI 领域 | 无窗口命令 | 范围及限制 |
|---|---|---|
| 已安装版本 | `instance list/show/path/stats/rename/remove`、`launch` | 目录名优先；重名的显示名/版本号报错。改名、删除只接受精确目录名，删除必须 `--yes`。无输入时不猜测要删除的实例。 |
| 每实例启动器配置 | `instance settings NAME list/get/set/reset` | list 给出支持的键及默认值。布尔值用 true/false；热键用 ALT/CTRL/SHIFT/LWIN/RWIN；reduce_pixels 非负。reset 只恢复一个键。只读查询不迁移旧配置，写入保留其他字段。不会通过万能 JSON 编辑器暴露重定向规则或未知配置。 |
| 玩家游戏选项 | `instance options NAME [--player ID] list/get/set` | 只显示该版本及 options.txt 实际存在的已知单值字段；保留其他行并复用 GUI 的并发编辑、游戏运行状态与类型校验。没有通用默认值，不提供猜测性的 reset。 |
| 实例内容 | `instance assets NAME worlds/resource-packs/behavior-packs/skins/screenshots` | 第三个位置只选一种；GDK 须显式给 --player，使用实例的实际隔离配置。只返回清单，不把存档或截图内容发到网络。 |
| 版本发现与游戏安装 | `game catalog`、`game store show/download/install/launch` | catalog 是启动器配置的数据源；store 是 Windows 商店零售版，非独立历史实例。由 WinGet/Windows 执行授权检查，不购买、不接管登录、不自动接受协议。离线下载可能需要组织许可，不能将其当作普通个人账号的保证。 |
| 资源发现与导入 | `resource search/files/download/inspect/install` | 下载使用已配置 CurseForge 来源给出的公开地址；files 默认最近 50 个，download 可直接定位已知的旧文件 ID；检查项目分发开关、文件可用状态、长度和来源提供的 MD5，无下载地址即停止，不猜 CDN 链接。install 无 GUI、拒绝覆盖。缓存文件路径见 data.path。旧 `import` 仍打开 GUI。 |
| 启动器插件 | `plugin list/inspect` | 已安装清单与 .bmcblx 静态预览（身份、能力、网络范围、摘要）；不会执行包代码，也不代替 GUI 的能力授权。 |
| 本地备份/恢复 | `world export/backup/restore/import`、`resource export/restore/import`、`instance backup/restore` | [本地世界、单包与实例资产归档](BACKUP.md)，新目标、无覆盖。 |
| 世界解析 | `world info/chunks/chunk/block/blocks/entities` | [离线只读查询与 Agent 示例](WORLD.md)。 |
| 游戏诊断 | `diagnostics list/show` | 已保存异常会话的摘要和退出码。无原始 WER、dump、正文、跨进程实时任务控制。 |
| 仍未对等 | GUI 内权限与审核、原独立多版本获取/安装、登录、云同步、模组/加载器安装、任意插件动作、地图及图形工具、全局设置、非 Windows 平台安装 | 不把打开 GUI 的快捷方式算作无头实现。 |

## PowerShell 示例

```powershell
$cli = ".\target\debug\BMCBL.exe"
& $cli instance list --json
& $cli instance settings "26.70" list --json
& $cli instance settings "26.70" set shortcut_silent_launch false --json
& $cli instance settings "26.70" reset shortcut_silent_launch --json
& $cli instance options "26.70" --player "玩家目录名" get gfx_vsync --json
& $cli game catalog --query 26.70 --limit 5 --json
& $cli game store install --dry-run --json
& $cli resource search "UI" --limit 5 --json
& $cli resource files 1624543 --json
& $cli resource download 1624543 8832891 --json
# 上一步成功后取 data.path；安装前核对包、目标实例和玩家目录。
& $cli resource inspect "C:\Packs\example.mcpack" --json
& $cli resource install "C:\Packs\example.mcpack" --instance "26.70" --player "玩家目录名" --json
& $cli diagnostics list --limit 5 --json
```

`--json` 放在动词组名之后（例如 `instance --json list` 或 `instance list --json`）。成功响应 stdout 为一行 `{"schemaVersion":1,"ok":true,"data":...}`；常规业务错误为 stderr 单行 JSON，退出 1；参数错误退出 2；帮助/版本退出 0。调用方应分别读取 stdout/stderr，先看退出码再取 data。旧命令保持原成功输出格式。CurseForge 数据字段依据[官方 REST API](https://docs.curseforge.com/rest-api/)。商店技术细节见 [微软 WinGet 下载](https://learn.microsoft.com/windows/package-manager/winget/download)。


开发验收：Windows 在仓库根目录运行 `cargo build --offline --bin BMCBL`，然后 `python scripts/tests/test_cli_contract.py target/debug/BMCBL.exe`。脚本创建隔离临时 profile、合成实例与资源包；不读真实玩家数据，不启动游戏，不访问网络，也不创建另一份 Cargo target。
## 与 LeviLauncher 的公开命令接口对照

参考 [LeviLauncher 官方 README 的 Command Line](https://github.com/LiteLDev/LeviLauncher#command-line)，BMCBL 保持同样易于脚本化的名词分组、别名和独立 JSON 输出。BMCBL 提供 `play`（已有 `launch` 的别名）、`instance path` 和独立逐键设置，而不是持久化隐式的默认目标；目前所有新分组都不需要交互式输入。公开资源功能由 `resource` 分组统一承接。对方公开文档也列出了实例复制/注册、模组、默认实例等功能，这些不意味着 BMCBL 已经一一实现。BMCBL 进一步开放只读世界的结构化解析，可用于 Agent 在小范围内判断实际地图内容。