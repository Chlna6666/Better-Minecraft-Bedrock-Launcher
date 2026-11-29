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
