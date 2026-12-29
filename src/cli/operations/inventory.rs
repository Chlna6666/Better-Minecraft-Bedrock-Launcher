use super::*;
use crate::core::minecraft::{
    diagnostics,
    paths::{self, GameDataRoot},
    resource_packs, screenshots, skin_packs, worlds,
};

#[derive(Debug, Clone, PartialEq, Eq, clap::ValueEnum)]
pub(crate) enum Kind {
    Worlds,
    ResourcePacks,
    BehaviorPacks,
    Skins,
    Screenshots,
}
pub(super) fn assets(v: &LaunchVersionEntry, player: Option<String>, kind: Kind) -> Result<Value> {
    let args = instances::paths(v, player)?;
    let path = paths::resolve_game_root(&args).ok_or_else(|| anyhow!("找不到实例数据目录"))?;
    let root = GameDataRoot {
        path: path.into(),
        build_type: args.build_type,
        edition: args.edition,
    };
    let user = args.user_id.as_deref();
    Ok(Value::Array(match kind{
        Kind::Worlds=>worlds::list(&root,user,false)?.into_iter().map(|w|json!({"folder":w.folder_name,"name":w.level_name,"modified":w.modified,"resourcePacks":w.resource_packs_count,"behaviorPacks":w.behavior_packs_count})).collect(),
        Kind::ResourcePacks|Kind::BehaviorPacks=>resource_packs::read_packs_standard(if matches!(kind,Kind::ResourcePacks){"resource_packs"}else{"behavior_packs"},"en_US",&root,user)?.into_iter().map(|p|json!({"folder":p.folder_name,"name":p.manifest.pointer("/header/name"),"version":p.manifest.pointer("/header/version"),"uuid":p.manifest.pointer("/header/uuid")})).collect(),
        Kind::Skins=>skin_packs::read_skin_packs_standard("en_US",&root,user)?.into_iter().map(|p|json!({"folder":p.folder_name,"name":p.display_name,"version":p.version})).collect(),
        Kind::Screenshots=>screenshots::list_screenshots_standard(&root,user)?.into_iter().map(|s|json!({"file":s.file_name,"time":s.capture_time,"size":s.size_bytes})).collect()
    }))
}
fn summary(r: diagnostics::GameSessionReport) -> Value {
    json!({"id":r.id,"version":r.version,"platform":r.platform,"exitCode":r.exit_code,"exitSignal":r.exit_signal,"kind":r.kind,"startedAt":r.started_at,"endedAt":r.ended_at,"acknowledged":r.acknowledged})
}
pub(super) fn reports(cmd: Report) -> Result<Value> {
    match cmd {
        Report::List { limit } => Ok(Value::Array(
            diagnostics::recent_reports(limit as usize, false)
                .into_iter()
                .map(summary)
                .collect(),
        )),
        Report::Show { id } => Ok(summary(
            diagnostics::read_report(&id).map_err(anyhow::Error::msg)?,
        )),
    }
}
pub(super) fn plugins() -> Value {
    let dir = crate::utils::file_ops::bmcbl_subdir("plugins");
    let disabled = crate::plugins::state::disabled(&dir);
    Value::Array(crate::plugins::migration::installed_plugins(&dir).into_iter().map(|(id,m)|json!({"enabled":!disabled.contains(&id),"id":id,"name":m.name,"version":m.version,"apiVersion":m.api_version})).collect())
}
