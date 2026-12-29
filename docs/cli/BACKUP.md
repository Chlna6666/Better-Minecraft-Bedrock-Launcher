# 本地导出、备份与恢复

本地资产归档与云同步、账号迁移独立，不需要运行游戏或打开 GUI。所有命令针对一个明确选择的世界或资源包，`--offline` 必须显式给出；恢复必须再给 `--yes`。备份和导出是同一种完整、单资产 ZIP 格式（支持 Minecraft 的 .mcworld/.mcpack 扩展名），不是启动器安装镜像。

## 直接处理离线世界

```powershell
BMCBL world export "D:\Maps\Example" --output "D:\Backups\Example.mcworld" --offline --json
BMCBL world backup "D:\Maps\Example" --output "D:\Backups\Example.zip" --offline --json
BMCBL world restore "D:\Backups\Example.mcworld" --destination "D:\Maps\Example-restored" --offline --yes --json
# import 是 restore 的别名
BMCBL world import "D:\Backups\Example.zip" --destination "D:\Maps\Another-copy" --offline --yes --json
```

存档包含世界完整文件内容（世界自己的玩家状态也属于世界内容），排除运行时 `db/LOCK`；恢复会在新世界中创建一个新的空锁文件。支持平铺的基岩 LevelDB 世界归档，不支持 Java、旧 Pocket 格式或把任意游戏安装包当作地图。世界解析见 [WORLD.md](WORLD.md)。

## 直接处理单一资源包

```powershell
BMCBL resource export "D:\Packs\MyPack" --output "D:\Backups\MyPack.mcpack" --offline --json
BMCBL resource restore "D:\Backups\MyPack.mcpack" --destination "D:\Packs\MyPack-restored" --offline --yes --json
```

`resource backup` 是 export 别名；`resource import`、`resource unpack` 是 restore 别名。支持根目录带有效 manifest 的单一资源、行为、皮肤包。组合包、嵌套压缩包请使用既有 `resource inspect/install` 的专门处理链路；本命令不会执行任何资源内的脚本。

## 指定实例内的资产

先使用 `instance assets NAME worlds/resource-packs/behavior-packs/skins` 查询目录名，再选择一个明确资产。GDK 需要 `--player <玩家目录名>`，不会默认搜索/回退其他账户或 Shared。以下示例按所选实例当前的数据隔离配置定位所属资源目录。

```powershell
BMCBL instance backup "26.70" --kind world --folder "WorldFolder" --player "PlayerDirectory" --output "D:\Backups\World.mcworld" --offline --json
BMCBL instance restore "26.70" --kind world --folder "World-restored" --player "PlayerDirectory" --archive "D:\Backups\World.mcworld" --offline --yes --json
BMCBL instance backup "26.70" --kind resource-pack --folder "PackFolder" --player "PlayerDirectory" --output "D:\Backups\Pack.mcpack" --offline --json
```

另有 `behavior-pack` 与 `skin-pack` 类型，UWP 不传 --player。`instance export` 与 `instance import` 为对应别名。恢复要求目标资产父目录已存在；如果目标资源包集合有相同 UUID，拒绝生成重复包。直接使用 resource export 可处理明确指向的 Shared 单包目录。**不会打包整个实例 exe、加载器、账户、凭证或全量玩家数据目录。** 世界内的合法存档内容不是启动器账号文件。当前不是所有资产的批量事务，也不支持在现有世界上直接“回滚覆盖”。

## 输出与完整性

统一成功 JSON 包络中的 data 包含 kind、path、files、contentBytes、archiveBytes、sha256（归档自身哈希）。失败 stderr 和退出码沿用 CLI 约定；没有自动确认、没有隐式重试覆盖。sha256 可用 `Get-FileHash` 或 `sha256sum` 验证复制与传输。

- 目标父目录须已存在；输出归档或恢复目录必须不存在。备份不允许在来源目录内生成归档。
- 游戏必须关闭。源世界先获得现有数据库锁的共享只读锁；不会强制解锁游戏。
- 检查世界 NBT、合法 CURRENT 指针及 LevelDB 可读性；限制 ZIP 条目和解压数据；所有有效负载经 ZIP CRC 流式读取校验。恢复先解压到同父目录的独立临时目录，检查完整后以系统 no-replace 原子重命名；任何失败保留原有目标。
- 拒绝符号链接、Windows 重解析点、硬链接来源文件、多义路径、重复或大小写冲突名称、路径穿越、常见账户/凭证文件名及嵌套归档。最多 100000 项、16 GiB 内容和 64 MiB 聚合预览数据。仅用于选择明确的可信离线资产，不是针对恶意并发文件系统的安全沙箱。完整性验证不保证每个历史方块/实体的语义都完好。
- 自生成归档是平铺根结构，只保存普通文件内容，不承诺保留文件系统元数据或空目录。

如需自动化回归，使用 `cargo test --offline --locked -p bmcbl --test cli_backup`。仅生成合成世界和资源包，不读取真实用户存档。
