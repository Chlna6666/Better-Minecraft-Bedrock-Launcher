# CLI 世界解析

`world` 为 Agent 与批处理提供结构化 Bedrock 存档读取，不需要启动游戏、窗口或额外服务。使用内置 bedrock-world、bedrock-leveldb 和 NBT 解码器，避免渲染器猜测。

## 安全约束

- 仅接收明确指定的离线世界目录或 `level.dat`，要求 `--offline`。应优先分析备份；不会保存、升级、修复、复制或删除地图。
- 拒绝检测到 Minecraft 正运行、数据库无法取共享只读锁、缺少 LOCK、非常规文件及链接的存档。检查与锁不保证其它不遵守锁的程序不会写入，因此禁止分析活动世界。
- 当前支持基岩版 LevelDB（现代调色板与历史数值方块）。没有 Java Anvil、旧 Pocket chunks.dat、压缩包的自动转换或修改入口。
- 每次最多探测 4096 个区块，批量方块共 4096 个坐标；分页每次 1–500 条。范围为包含两端的整数。单次世界数据库上限 32 GiB、65536 个文件、level.dat 16 MiB、MANIFEST 128 MiB。实体查询预检单区块 16 MiB 与至多 1024 个 actor 索引，仅用于正常/可信备份，不是恶意地图沙箱。
- 明确区分区块坐标（chunks/chunk/entities）与世界方块坐标（block/blocks）。维度使用存储数字：0 主世界、1 下界、2 末地，其他整数保留原自定义维度身份；Y 使用 Bedrock subchunk 可存储范围 -2048…2047，不代表所有游戏版本都允许这一高度。
- 不返回账号、玩家背包、全局 NBT、实体 UID、世界种子或命令方块指令。告示牌文本仅显式 `--text` 才输出。

## Agent 示例（PowerShell）

```powershell
$world = 'D:\Maps\OfflineCopy'
$exe = '.\BMCBL.exe'

& $exe world info $world --offline --json
& $exe world chunks $world --offline --dimension 0 --min-x -8 --min-z -8 --max-x 8 --max-z 8 --limit 100 --offset 0 --json
& $exe world chunk $world --offline --dimension 1 --x -1 --z -1 --json
& $exe world block $world --offline --dimension 0 --x -1 --y -63 --z -1 --json
& $exe world blocks $world --offline --min-x -2 --max-x 2 --min-y 60 --max-y 64 --min-z -2 --max-z 2 --limit 100 --offset 0 --json
& $exe world entities $world --offline --x 0 --z 0 --kind actor --json
& $exe world entities $world --offline --x 0 --z 0 --kind block-entity --text --json
```

所有命令使用已有 schemaVersion=1、ok、data/error 包络。成功 exit 0，运行错误 exit 1，参数错误 exit 2。分页返回 total、offset、returned、nextOffset（最后一页为 null）、items。块列表按 Z、X、Y 顺序；区块列表按 Z、X。区块列表只表示该位置存在库能辨识的持久化区块记录，不代表完整可渲染地形。单块返回 state=null 代表核心未解析到持久化块状态（包含缺失/省略记录），不自行推断为确定空气。史旧数值状态明确保留 `legacy:<ID>` 与 data，不猜现代名称。现代状态名按实际调色板持久化内容返回（主层，并不展开所有流体/附加层）；NBT Long 以十进制字符串表示以防 JavaScript 精度丢失。复杂块状态不展开，文本长度有限。实体清单是核心解码出的记录，不是完整性审计，也不含玩家记录；个别损坏/缺失 actor 数据可能无法列出。

测试入口：`cargo test --offline --locked -p bmcbl --test cli_world`。合成 FlatWorld + 历史区块和实体记录，真实读取命令验证结果、分页、负坐标、维度、错误码、锁拒绝与全目录 SHA-256 字节不变。
