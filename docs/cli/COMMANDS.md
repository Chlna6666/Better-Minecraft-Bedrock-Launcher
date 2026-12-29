# 命令参考

以下签名省略统一的 `BMCBL` 前缀。新命令组支持在组名之后放置 `--json`。方括号表示可选项。需要复核当前版本的完整参数说明时使用 `BMCBL <组> <命令> --help`。

## 启动与基础信息

| 命令 | 用途 |
|---|---|
| `launch [VERSION] [--silent / --gui] [--game-args ARGS] [--json]`（别名 `play`） | 启动已有实例。默认静默。--gui 不与 --json 共用。 |
| `list [--json]` | 已安装实例列表。 |
| `info [--json]` | 启动器构建及数据目录。 |
| `import FILE` | 进入旧有图形导入流程。无头导入见下方。 |
| `help` / `--help` / `--version` | 命令说明和启动器版本。 |

## 实例与配置

| 命令 | 用途 |
|---|---|
| `instance list` | 已安装实例清单。 |
| `instance show NAME` / `instance path NAME` / `instance stats NAME` | 详情、实际文件路径和使用统计。 |
| `instance rename NAME NEW_NAME` | 精确目录名改名。 |
| `instance remove NAME --yes` | 确认删除指定实例。 |
| `instance settings NAME list` / `get KEY` / `set KEY VALUE` / `reset KEY` | 7 项支持的启动器设置。list 给出默认值。 |
| `instance options NAME [--player ID] list` / `get KEY` / `set KEY VALUE` | 现有玩家 options.txt 可编辑键。GDK 要指定玩家目录。 |
| `instance assets NAME KIND [--player ID]` | worlds、resource-packs、behavior-packs、skins、screenshots。 |
| `instance backup NAME --kind KIND --folder FOLDER [--player ID] --output FILE --offline`（别名 export） | 完整备份指定单独实例资产。 |
| `instance restore NAME --kind KIND --folder NEW_FOLDER [--player ID] --archive FILE --offline --yes`（别名 import） | 原子恢复至新资产目录。 |

## 游戏和资源

| 命令 | 用途 |
|---|---|
| `game catalog [--query TEXT] [--refresh] [--limit 20]` | 远程游戏版本目录。 |
| `game store show [--dry-run]` | 商店商品信息。 |
| `game store download --directory PATH [--dry-run]` | WinGet 离线下载（要求有效授权）。 |
| `game store install [--dry-run]` / `launch [--dry-run]` | 系统商店版安装/启动，而非历史独立实例。 |
| `resource search QUERY [--limit 10] [--offset 0]` | CurseForge 基岩版搜索。 |
| `resource files PROJECT_ID` | 最近可见文件及可下载状态。 |
| `resource download PROJECT_ID FILE_ID` | 使用 API 提供的公开分发链接下载确切文件。 |
| `resource inspect FILE` | 检查包类型、名称、有效性等元数据。 |
| `resource install FILE --instance NAME [--player ID]` | 无头导入实例，拒绝现有资源冲突。 |
| `resource export SOURCE --output ARCHIVE --offline`（别名 backup） | 导出单独资源/行为/皮肤包。 |
| `resource restore ARCHIVE --destination NEW_DIR --offline --yes`（别名 import、unpack） | 归档安全恢复到新目录。 |

## 离线地图

| 命令 | 用途 |
|---|---|
| `world info PATH --offline` | 世界和 LevelDB 元数据。 |
| `world chunks PATH --offline [--dimension 0] --min-x X --min-z Z --max-x X --max-z Z [--limit N] [--offset N]` | 有界区块列表（坐标为区块）。 |
| `world chunk PATH --offline [--dimension 0] --x X --z Z` | 单区块记录。 |
| `world block PATH --offline [--dimension 0] --x X --y Y --z Z` | 绝对坐标方块状态。 |
| `world blocks PATH --offline [--dimension 0] --min-x X --min-y Y --min-z Z --max-x X --max-y Y --max-z Z [--limit N] [--offset N]` | 批量精确方块状态。 |
| `world entities PATH --offline [--dimension 0] --x X --z Z [--kind actor / block-entity] [--text] [--limit N] [--offset N]` | 单区块实体或方块实体。 |
| `world export SOURCE --output ARCHIVE --offline`（别名 backup） | 归档到新文件。 |
| `world restore ARCHIVE --destination NEW_DIR --offline --yes`（别名 import） | 校验后原子恢复到新目录。 |

参见 [世界解析](WORLD.md) 和 [备份恢复](BACKUP.md) 的限制、输出和实用 Agent 示例。

## 插件与诊断

| 命令 | 用途 |
|---|---|
| `plugin list` | 已安装插件及启用状态，不执行代码。 |
| `plugin inspect PACKAGE` | 插件 manifest、能力和 SHA-256。 |
| `diagnostics list [--limit 20]` | 已保存的游戏异常会话摘要。 |
| `diagnostics show REPORT_ID` | 某报告的退出状态和摘要。 |

未覆盖领域见 [能力对照](CAPABILITIES.md)。不要假设桌面 UI 中的操作均已有 CLI 实现。
