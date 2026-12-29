//! Bounded, read-only map queries for agents and terminals.
use super::*;
use anyhow::{Context as _, ensure};
use bedrock_world::{BlockPos, BlockState, ChunkPos, Dimension, OpenOptions, World, nbt::NbtTag};
use std::{
    fs,
    path::{Path, PathBuf},
};

const MAX_CHUNKS: i64 = 4096;
const MAX_BLOCKS: i64 = 4096;
const MAX_LEVEL_BYTES: u64 = 16 * 1024 * 1024;
const MAX_DB_BYTES: u64 = 32 * 1024 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Args)]
pub(crate) struct Source {
    /// 已关闭的 Bedrock 世界目录或其 level.dat。
    path: PathBuf,
    /// 确认来源为离线世界/备份，非正在写入的数据库。
    #[arg(long, required = true)]
    offline: bool,
}
#[derive(Debug, Clone, PartialEq, Eq, Args)]
pub(crate) struct Dim {
    /// Bedrock 数值维度 ID；0=主世界，1=下界，2=末地。
    #[arg(long, default_value_t = 0, allow_hyphen_values = true)]
    dimension: i32,
}
impl Dim {
    fn value(&self) -> Dimension {
        Dimension::from_id(self.dimension)
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Args)]
pub(crate) struct ChunkCoordinate {
    #[command(flatten)]
    dim: Dim,
    #[arg(long, allow_hyphen_values = true)]
    x: i32,
    #[arg(long, allow_hyphen_values = true)]
    z: i32,
}
impl ChunkCoordinate {
    fn pos(&self) -> Result<ChunkPos> {
        coordinate(self.x, true)?;
        coordinate(self.z, true)?;
        Ok(ChunkPos {
            x: self.x,
            z: self.z,
            dimension: self.dim.value(),
        })
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Args)]
pub(crate) struct Point {
    #[command(flatten)]
    dim: Dim,
    #[arg(long, allow_hyphen_values = true)]
    x: i32,
    #[arg(long, allow_hyphen_values = true)]
    y: i32,
    #[arg(long, allow_hyphen_values = true)]
    z: i32,
}
#[derive(Debug, Clone, PartialEq, Eq, Args)]
pub(crate) struct Rect {
    #[arg(long, allow_hyphen_values = true)]
    min_x: i32,
    #[arg(long, allow_hyphen_values = true)]
    min_z: i32,
    #[arg(long, allow_hyphen_values = true)]
    max_x: i32,
    #[arg(long, allow_hyphen_values = true)]
    max_z: i32,
}
impl Rect {
    fn count(&self, chunk: bool) -> Result<i64> {
        for v in [self.min_x, self.max_x, self.min_z, self.max_z] {
            coordinate(v, chunk)?
        }
        ensure!(
            self.min_x <= self.max_x && self.min_z <= self.max_z,
            "范围最小值大于最大值"
        );
        (i64::from(self.max_x) - i64::from(self.min_x) + 1)
            .checked_mul(i64::from(self.max_z) - i64::from(self.min_z) + 1)
            .ok_or_else(|| anyhow!("范围超出可表示空间"))
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Args)]
pub(crate) struct Page {
    #[arg(long,default_value_t=100,value_parser=clap::value_parser!(u32).range(1..=500))]
    limit: u32,
    #[arg(long, default_value_t = 0)]
    offset: u32,
}
#[derive(Debug, Clone, PartialEq, Eq, clap::ValueEnum)]
pub(crate) enum Kind {
    Actor,
    BlockEntity,
}
#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub(crate) enum Command {
    /// 将离线世界完整导出到新归档（排除临时数据库锁）。
    #[command(visible_alias = "backup")]
    Export(super::backup::ExportArgs),
    /// 将世界归档恢复到新目录，完整校验后原子发布。
    #[command(visible_alias = "import")]
    Restore(super::backup::RestoreArgs),
    /// 读取存档格式、版本、世界名称、出生点及常用游戏规则。
    Info {
        #[command(flatten)]
        source: Source,
    },
    /// 按明确的区块坐标范围列出已保存的区块（最多探测 4096 个）。
    Chunks {
        #[command(flatten)]
        source: Source,
        #[command(flatten)]
        dim: Dim,
        #[command(flatten)]
        rect: Rect,
        #[command(flatten)]
        page: Page,
    },
    /// 读取单一区块版本及记录标签、长度和子区块索引。
    Chunk {
        #[command(flatten)]
        source: Source,
        #[command(flatten)]
        chunk: ChunkCoordinate,
    },
    /// 精确读取世界方块坐标上的存储状态（不是渲染器推测）。
    Block {
        #[command(flatten)]
        source: Source,
        #[command(flatten)]
        point: Point,
    },
    /// 批量解析一个小范围内的方块（最多 4096 个，按页输出）。
    Blocks {
        #[command(flatten)]
        source: Source,
        #[command(flatten)]
        dim: Dim,
        #[command(flatten)]
        rect: Rect,
        #[arg(long, allow_hyphen_values = true)]
        min_y: i32,
        #[arg(long, allow_hyphen_values = true)]
        max_y: i32,
        #[command(flatten)]
        page: Page,
    },
    /// 按区块列出实体或方块实体的类型和位置。
    Entities {
        #[command(flatten)]
        source: Source,
        #[command(flatten)]
        chunk: ChunkCoordinate,
        #[arg(long, value_enum, default_value = "actor")]
        kind: Kind,
        #[command(flatten)]
        page: Page,
        /// 附加告示牌可见文本（仅 block-entity；各字段最多 1024 字符）。
        #[arg(long)]
        text: bool,
    },
}
fn coordinate(v: i32, chunk: bool) -> Result<()> {
    // Chunk bounds are derived from the full representable signed block range.
    ensure!(
        !chunk || (-134_217_728..=134_217_727).contains(&v),
        "区块坐标超出可表示的世界范围"
    );
    Ok(())
}
fn height(y: i32) -> Result<()> {
    ensure!(
        (-2048..=2047).contains(&y),
        "Y 超出 Bedrock i8 子区块索引范围"
    );
    Ok(())
}
fn long_text(s: &str, max: usize) -> String {
    s.chars().take(max).collect()
}
fn scalar(tag: &NbtTag) -> Value {
    match tag {
        NbtTag::Byte(v) => json!(v),
        NbtTag::Short(v) => json!(v),
        NbtTag::Int(v) => json!(v),
        NbtTag::Long(v) => json!(v.to_string()),
        NbtTag::Float(v) => json!(v),
        NbtTag::Double(v) => json!(v),
        NbtTag::String(s) => json!(long_text(s, 1024)),
        NbtTag::List(v)
            if v.len() <= 16
                && v.iter().all(|v| {
                    matches!(
                        v,
                        NbtTag::Byte(_) | NbtTag::Short(_) | NbtTag::Int(_) | NbtTag::Long(_)
                    )
                }) =>
        {
            Value::Array(v.iter().map(scalar).collect())
        }
        _ => Value::Null,
    }
}
fn state(s: Option<&BlockState>) -> Value {
    s.map_or(Value::Null,|s|json!({"name":long_text(&s.name,256),"version":s.version,"states":s.states.iter().take(64).map(|(key,v)|(long_text(key,128),scalar(v))).collect::<serde_json::Map<String,Value>>()}))
}
fn page(rows: Vec<Value>, query: Page) -> Value {
    page_mapped(rows, query, std::convert::identity)
}
fn checked_metadata(path: &Path) -> Result<fs::Metadata> {
    let m = fs::symlink_metadata(path).with_context(|| format!("无法读取 {}", path.display()))?;
    let linked = crate::core::minecraft::cloud_saves::archive::link(&m);
    ensure!(!linked, "拒绝跟随世界文件中的符号链接或重解析点");
    Ok(m)
}
/// Neither the source nor its DB may be opened for writing, repaired, or upgraded.
struct OfflineWorld {
    world: World,
    _lock: fs::File,
}
impl OfflineWorld {
    fn open(source: &Source) -> Result<Self> {
        ensure!(source.offline, "请确认 --offline");
        crate::core::minecraft::cloud_saves::archive::game_closed()
            .map_err(|_| anyhow!("游戏正在运行或无法确认已退出。请关闭游戏后解析离线存档"))?;
        let input = &source.path;
        let dir = if input
            .file_name()
            .is_some_and(|name| name.eq_ignore_ascii_case("level.dat"))
        {
            input
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or_else(|| Path::new("."))
        } else {
            input.as_path()
        };
        ensure!(checked_metadata(dir)?.is_dir(), "需要 Bedrock 世界目录");
        let level = checked_metadata(&dir.join("level.dat"))?;
        ensure!(
            level.is_file() && level.len() <= MAX_LEVEL_BYTES,
            "level.dat 缺失或超出 16 MiB 限制"
        );
        let db = dir.join("db");
        ensure!(
            checked_metadata(&db)?.is_dir(),
            "只支持 Bedrock LevelDB 世界"
        );
        let lock_path = db.join("LOCK");
        ensure!(
            checked_metadata(&lock_path)?.is_file(),
            "世界数据库缺少常规 LOCK 文件"
        );
        let lock = fs::File::open(lock_path)?;
        lock.try_lock_shared()
            .map_err(|_| anyhow!("世界数据库正被占用或无法获得只读共享锁"))?;
        let mut total = 0u64;
        let mut count = 0usize;
        for entry in fs::read_dir(&db)? {
            let entry = entry?;
            let m = checked_metadata(&entry.path())?;
            ensure!(m.is_file(), "数据库内含非常规文件");
            total = total.saturating_add(m.len());
            count += 1;
            ensure!(
                count <= 65536 && total <= MAX_DB_BYTES,
                "数据库超过 CLI 的文件数或 32 GiB 输入限制"
            );
            if entry.file_name().to_string_lossy().starts_with("MANIFEST-") {
                ensure!(
                    m.len() <= 128 * 1024 * 1024,
                    "数据库 manifest 超出 128 MiB 限制"
                );
            }
        }
        let current_path = db.join("CURRENT");
        let current = checked_metadata(&current_path)?;
        ensure!(
            current.is_file() && current.len() <= 256,
            "不是有效的 Bedrock LevelDB CURRENT"
        );
        let manifest_name = fs::read_to_string(&current_path)?;
        let manifest_name = manifest_name.trim();
        ensure!(
            manifest_name.strip_prefix("MANIFEST-").is_some_and(
                |suffix| !suffix.is_empty() && suffix.bytes().all(|byte| byte.is_ascii_digit())
            ),
            "LevelDB CURRENT 未指向合法内部 manifest"
        );
        ensure!(
            checked_metadata(&db.join(manifest_name))?.is_file(),
            "数据库 manifest 缺失"
        );
        let world = World::open(
            dir,
            OpenOptions {
                read_only: true,
                format: bedrock_world::WorldFormatHint::LevelDb,
            },
        )?;
        Ok(Self { world, _lock: lock })
    }
}
fn position(pos: ChunkPos) -> Value {
    json!({"x":pos.x,"z":pos.z,"dimension":pos.dimension.id()})
}
fn text_at(nbt: &NbtTag, field: &str) -> Option<String> {
    let NbtTag::Compound(fields) = nbt else {
        return None;
    };
    match fields.get(field)? {
        NbtTag::String(v) => Some(long_text(v, 1024)),
        NbtTag::Compound(f) => match f.get("Text") {
            Some(NbtTag::String(v)) => Some(long_text(v, 1024)),
            _ => None,
        },
        _ => None,
    }
}
fn entity_budget(world: &World, pos: ChunkPos, kind: &Kind) -> Result<()> {
    use bedrock_world::{ActorDigestKey, ChunkKey, ChunkRecordTag, scan::decode_actor_ids};
    const MAX_BYTES: usize = 16 * 1024 * 1024;
    let storage = world.storage();
    let tag = match kind {
        Kind::Actor => ChunkRecordTag::Entity,
        Kind::BlockEntity => ChunkRecordTag::BlockEntity,
    };
    let mut bytes = storage
        .get(&ChunkKey::new(pos, tag).encode())?
        .map_or(0, |data| data.len());
    ensure!(bytes <= MAX_BYTES, "区块实体数据超出 16 MiB 限制");
    if *kind == Kind::Actor
        && let Some(digest) = storage.get(&ActorDigestKey::new(pos).storage_key())?
    {
        ensure!(digest.len() <= 8192, "区块 actor 索引超过 1024 项");
        for id in decode_actor_ids(&digest)? {
            bytes = bytes.saturating_add(storage.get(&id.storage_key())?.map_or(0, |v| v.len()));
            ensure!(bytes <= MAX_BYTES, "区块实体数据超出 16 MiB 限制");
        }
    }
    Ok(())
}
fn summarize_actors(world: &World, pos: ChunkPos, query: Page) -> Result<Value> {
    use bedrock_world::scan::ActorSource;
    let actors = world.actors(pos)?;
    ensure!(actors.len() <= 8192, "区块的解码实体数超过 8192 项");
    let filtered = actors
        .into_iter()
        .filter(|actor| {
            actor.entity.identifier.as_deref().is_some_and(|id| {
                !id.eq_ignore_ascii_case("minecraft:player") && !id.eq_ignore_ascii_case("player")
            })
        })
        .collect::<Vec<_>>();
    Ok(page_mapped(filtered, query, |record| {
        let source = match record.source {
            ActorSource::InlineChunk(_) => "inline",
            ActorSource::ActorPrefix(_) => "actor-storage",
        };
        json!({"identifier":record.entity.identifier.as_deref().map(|s|long_text(s,512)),
            "position":record.entity.position,"source":source})
    }))
}

fn summarize_block_entities(
    world: &World,
    pos: ChunkPos,
    query: Page,
    text: bool,
) -> Result<Value> {
    let records = world.block_entities(pos)?;
    ensure!(records.len() <= 8192, "区块的解码方块实体数超过 8192 项");
    Ok(page_mapped(records, query, |record| {
        let entity = record.entity;
        let mut row = json!({"identifier":entity.id.as_deref().map(|s|long_text(s,512)),
            "position":entity.position,"index":record.index});
        if text
            && entity
                .id
                .as_deref()
                .is_some_and(|id| id.to_ascii_lowercase().contains("sign"))
        {
            let fields = ["Text", "FrontText", "BackText"]
                .into_iter()
                .filter_map(|key| text_at(&entity.nbt, key).map(|s| (key, s)))
                .collect::<std::collections::BTreeMap<_, _>>();
            row["text"] = json!(fields);
        }
        row
    }))
}

fn page_mapped<T>(rows: Vec<T>, query: Page, mut map: impl FnMut(T) -> Value) -> Value {
    let total = rows.len();
    let offset = query.offset as usize;
    let items = rows
        .into_iter()
        .skip(offset)
        .take(query.limit as usize)
        .map(&mut map)
        .collect::<Vec<_>>();
    json!({"total":total,"offset":offset,"returned":items.len(),
        "nextOffset":(offset+items.len()<total).then_some(offset+items.len()),"items":items})
}

pub(super) fn run(cmd: Command) -> Result<Value> {
    match cmd {
        Command::Export(args) => {
            super::backup::export(args, crate::core::minecraft::local_backup::Kind::World)
        }
        Command::Restore(args) => {
            super::backup::restore(args, crate::core::minecraft::local_backup::Kind::World)
        }
        Command::Info { source } => {
            let snapshot = OfflineWorld::open(&source)?;
            let world = &snapshot.world;
            let doc = world.read_level_dat()?;
            let mut fields = serde_json::Map::new();
            for key in [
                "LevelName",
                "SpawnX",
                "SpawnY",
                "SpawnZ",
                "StorageVersion",
                "NetworkVersion",
                "MinimumCompatibleClientVersion",
                "lastOpenedWithVersion",
                "GameType",
                "Difficulty",
                "Generator",
                "currentTick",
                "Time",
            ] {
                if let Some(value) = doc.field(key)? {
                    fields.insert(key.to_owned(), scalar(value));
                }
            }
            Ok(
                json!({"format":format!("{:?}",world.format()),"levelDatVersion":doc.version(),"metadata":fields,"warnings":doc.warnings.len(),"readOnly":true}),
            )
        }
        Command::Chunks {
            source,
            dim,
            rect,
            page: query,
        } => {
            let tested = rect.count(true)?;
            ensure!(tested <= MAX_CHUNKS, "每次最多探测 {MAX_CHUNKS} 个区块");
            let snap = OfflineWorld::open(&source)?;
            let mut rows = Vec::new();
            for z in rect.min_z..=rect.max_z {
                for x in rect.min_x..=rect.max_x {
                    let pos = ChunkPos {
                        x,
                        z,
                        dimension: dim.value(),
                    };
                    if snap.world.check_chunk_saved(pos)? {
                        rows.push(position(pos))
                    }
                }
            }
            let mut result = page(rows, query);
            result["tested"] = json!(tested);
            Ok(result)
        }
        Command::Chunk { source, chunk } => {
            let pos = chunk.pos()?;
            let snap = OfflineWorld::open(&source)?;
            let data = snap.world.chunk(pos)?;
            let records=data.records.iter().map(|r|json!({"tag":format!("{:?}",r.key.tag),"subchunkY":r.key.subchunk_y,"bytes":r.value.len()})).collect::<Vec<_>>();
            ensure!(records.len() <= 4096, "区块记录数超限");
            Ok(
                json!({"position":position(pos),"saved":!records.is_empty(),"version":data.version,"records":records}),
            )
        }
        Command::Block { source, point } => {
            height(point.y)?;
            let snap = OfflineWorld::open(&source)?;
            let pos = BlockPos {
                x: point.x,
                y: point.y,
                z: point.z,
            };
            let state_value = snap.world.block_state(point.dim.value(), pos)?;
            Ok(
                json!({"position":pos,"dimension":point.dim.dimension,"state":state(state_value.as_ref())}),
            )
        }
        Command::Blocks {
            source,
            dim,
            rect,
            min_y,
            max_y,
            page: query,
        } => {
            height(min_y)?;
            height(max_y)?;
            ensure!(min_y <= max_y, "Y 范围无效");
            let total = rect
                .count(false)?
                .checked_mul(i64::from(max_y) - i64::from(min_y) + 1)
                .ok_or_else(|| anyhow!("范围溢出"))?;
            ensure!(total <= MAX_BLOCKS, "每次最多解析 {MAX_BLOCKS} 个方块");
            let snap = OfflineWorld::open(&source)?;
            let positions = (rect.min_z..=rect.max_z).flat_map(|z| {
                (rect.min_x..=rect.max_x)
                    .flat_map(move |x| (min_y..=max_y).map(move |y| BlockPos { x, y, z }))
            });
            let offset = query.offset as usize;
            let limit = query.limit as usize;
            let positions = positions.skip(offset).take(limit);
            let rows = snap
                .world
                .block_states(dim.value(), positions)?
                .into_iter()
                .map(|r| json!({"position":r.pos,"state":state(r.state.as_ref())}))
                .collect::<Vec<_>>();
            Ok(
                json!({"total":total,"offset":offset,"returned":rows.len(),"nextOffset":(offset+rows.len()<total as usize).then_some(offset+rows.len()),"dimension":dim.dimension,"items":rows}),
            )
        }
        Command::Entities {
            source,
            chunk,
            kind,
            page: query,
            text,
        } => {
            ensure!(
                !text || kind == Kind::BlockEntity,
                "--text 仅适用于 block-entity"
            );
            let pos = chunk.pos()?;
            let snap = OfflineWorld::open(&source)?;
            entity_budget(&snap.world, pos, &kind)?;
            let mut result = match kind {
                Kind::Actor => summarize_actors(&snap.world, pos, query)?,
                Kind::BlockEntity => summarize_block_entities(&snap.world, pos, query, text)?,
            };
            result["chunk"] = position(pos);
            Ok(result)
        }
    }
}
