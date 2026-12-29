//! Explicit local export/restore verbs. All filesystem policy lives in local_backup.
use super::*;
use crate::core::minecraft::{
    local_backup::{self, Kind},
    paths::{self, GameTargetDir},
};

#[derive(Debug, Clone, PartialEq, Eq, Args)]
pub(crate) struct ExportArgs {
    /// 来源目录（单个存档或单个资源包）。
    source: PathBuf,
    /// 新归档的完整路径；父目录须存在。
    #[arg(long)]
    output: PathBuf,
    /// 确认游戏已退出、来源处于离线状态。
    #[arg(long, required = true)]
    offline: bool,
}
#[derive(Debug, Clone, PartialEq, Eq, Args)]
pub(crate) struct RestoreArgs {
    /// 本地 ZIP、MCWORLD 或 MCPACK 归档。
    archive: PathBuf,
    /// 新目录；父目录须存在。绝不覆盖或合并。
    #[arg(long)]
    destination: PathBuf,
    #[arg(long, required = true)]
    offline: bool,
    /// 显式确认恢复至所指定的新目录。
    #[arg(long, required = true)]
    yes: bool,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub(crate) enum AssetKind {
    World,
    ResourcePack,
    BehaviorPack,
    SkinPack,
}
impl AssetKind {
    fn kind(self) -> Kind {
        match self {
            Self::World => Kind::World,
            Self::ResourcePack => Kind::ResourcePack,
            Self::BehaviorPack => Kind::BehaviorPack,
            Self::SkinPack => Kind::SkinPack,
        }
    }
    fn target(self) -> GameTargetDir {
        match self {
            Self::World => GameTargetDir::MinecraftWorlds,
            Self::ResourcePack => GameTargetDir::ResourcePacks,
            Self::BehaviorPack => GameTargetDir::BehaviorPacks,
            Self::SkinPack => GameTargetDir::SkinPacks,
        }
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Args)]
pub(crate) struct Selection {
    /// 精确实例选择器。
    instance: String,
    /// 单个存档、资源包、行为包或皮肤包。
    #[arg(long, value_enum)]
    kind: AssetKind,
    /// 已存在的源文件夹名，或恢复时将要创建的新名称。
    #[arg(long)]
    folder: String,
    /// GDK 显式玩家目录。仅复制所选择资产，不读取整个玩家目录。
    #[arg(long)]
    player: Option<String>,
}
impl Selection {
    async fn resolve(&self) -> Result<PathBuf> {
        local_backup::validate_folder_name(&self.folder)?;
        let v = instance(&self.instance).await?;
        let options = instances::paths(&v, self.player.clone())?;
        let parent = paths::resolve_game_target_parent(&options, self.kind.target(), false)
            .ok_or_else(|| anyhow!("无法确定实例资产目录"))?;
        Ok(parent.join(&self.folder))
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Args)]
pub(crate) struct InstanceExport {
    #[command(flatten)]
    selection: Selection,
    #[arg(long)]
    output: PathBuf,
    #[arg(long, required = true)]
    offline: bool,
}
#[derive(Debug, Clone, PartialEq, Eq, Args)]
pub(crate) struct InstanceRestore {
    #[command(flatten)]
    selection: Selection,
    #[arg(long)]
    archive: PathBuf,
    #[arg(long, required = true)]
    offline: bool,
    #[arg(long, required = true)]
    yes: bool,
}
pub(super) fn export(args: ExportArgs, kind: Kind) -> Result<Value> {
    anyhow::ensure!(args.offline, "需要 --offline");
    Ok(serde_json::to_value(local_backup::export(
        &args.source,
        &args.output,
        kind,
    )?)?)
}
pub(super) fn restore(args: RestoreArgs, kind: Kind) -> Result<Value> {
    anyhow::ensure!(args.offline && args.yes, "需要 --offline --yes");
    Ok(serde_json::to_value(local_backup::restore(
        &args.archive,
        &args.destination,
        kind,
        false,
    )?)?)
}
pub(super) async fn instance_export(args: InstanceExport) -> Result<Value> {
    anyhow::ensure!(args.offline, "需要 --offline");
    let source = args.selection.resolve().await?;
    Ok(serde_json::to_value(local_backup::export(
        &source,
        &args.output,
        args.selection.kind.kind(),
    )?)?)
}
pub(super) async fn instance_restore(args: InstanceRestore) -> Result<Value> {
    anyhow::ensure!(args.offline && args.yes, "需要 --offline --yes");
    let destination = args.selection.resolve().await?;
    Ok(serde_json::to_value(local_backup::restore(
        &args.archive,
        &destination,
        args.selection.kind.kind(),
        true,
    )?)?)
}
