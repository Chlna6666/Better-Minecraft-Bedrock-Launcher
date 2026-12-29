use super::*;
use crate::core::{
    minecraft::{
        options,
        paths::{self, BuildType, Edition, GameDataRoot, GamePathOptions},
    },
    version::settings::preferences,
};
use anyhow::ensure;
use std::path::Path;
fn details(v: &LaunchVersionEntry) -> Value {
    json!({"folder":v.folder,"name":v.name,"version":v.version,"manifestVersion":v.manifest_version,"kind":v.kind,"path":v.path,"launches":v.game_info.total_sessions})
}
pub(super) fn paths(v: &LaunchVersionEntry, player: Option<String>) -> Result<GamePathOptions> {
    let build_type = match v.kind.to_ascii_lowercase().as_str() {
        "gdk" => BuildType::Gdk,
        "uwp" | "appx" => BuildType::Uwp,
        _ => bail!("不支持的实例类型：{}", v.kind),
    };
    if build_type == BuildType::Gdk {
        ensure!(
            player.as_deref().is_some_and(|id| !id.is_empty()
                && !id.eq_ignore_ascii_case("shared")
                && id
                    .chars()
                    .all(|c| c.is_alphanumeric() || matches!(c, '-' | '_'))),
            "GDK 需要 --player 指定有效的非 Shared 玩家目录名"
        );
    } else {
        ensure!(player.is_none(), "UWP 不使用 --player");
    }
    let display = v.name.to_ascii_lowercase();
    let edition = if display.contains("preview") || display.contains("beta") {
        Edition::Preview
    } else {
        Edition::Release
    };
    Ok(GamePathOptions {
        build_type,
        edition,
        version_name: v.folder.to_string(),
        enable_isolation: false,
        user_id: player,
        allow_shared_fallback: false,
    })
}
pub(super) async fn run(cmd: Instance) -> Result<Value> {
    match cmd {
        Instance::Backup(args) => super::backup::instance_export(args).await,
        Instance::Restore(args) => super::backup::instance_restore(args).await,
        Instance::Path { instance: which } => Ok(json!(instance(&which).await?.path)),
        Instance::Stats { instance: which } => {
            let v = instance(&which).await?;
            let s = &v.game_info;
            ensure!(!s.load_failed, "历史统计无法读取");
            Ok(
                json!({"folder":v.folder,"sessions":s.total_sessions,"playSeconds":s.total_play_time,"firstPlayed":s.first_play_time,"lastPlayed":s.last_play_time,"daily":s.daily}),
            )
        }
        Instance::Assets {
            instance: which,
            kind,
            player,
        } => super::inventory::assets(&instance(&which).await?, player, kind),
        Instance::List => Ok(Value::Array(
            api::list().await?.iter().map(details).collect(),
        )),
        Instance::Show { instance: which } => Ok(details(&instance(&which).await?)),
        Instance::Settings {
            instance: which,
            command,
        } => {
            let v = instance(&which).await?;
            let dir = Path::new(v.path.as_ref());
            match command {
                Setting::List => Ok(Value::Array(preferences::list(dir)?)),
                Setting::Get { key } => preferences::get(dir, &key),
                Setting::Set { key, value } => preferences::update(dir, &key, Some(&value)),
                Setting::Reset { key } => preferences::update(dir, &key, None),
            }
        }
        Instance::Options {
            instance: which,
            player,
            command,
        } => {
            let v = instance(&which).await?;
            let args = paths(&v, player)?;
            let root =
                paths::resolve_game_root(&args).ok_or_else(|| anyhow!("找不到实例数据目录"))?;
            let version = options::schema::Version::parse(&v.version);
            let doc = options::load(options::Target {
                version,
                user: args.user_id,
                root: GameDataRoot {
                    path: root.into(),
                    build_type: args.build_type,
                    edition: args.edition,
                },
            })
            .map_err(|e| anyhow!("无法读取玩家选项：{e:?}"))?;
            let fields = options::fields(&doc.original, version);
            match command {
                OptionEdit::List => Ok(Value::Array(
                    fields
                        .into_iter()
                        .map(|(f, text)| json!({"key":f.key,"value":text}))
                        .collect(),
                )),
                OptionEdit::Get { key } => {
                    let (_, val) = fields
                        .iter()
                        .find(|(f, _)| f.key == key)
                        .ok_or_else(|| anyhow!("当前版本没有可编辑的选项 {key}"))?;
                    Ok(json!({"key":key,"value":val}))
                }
                OptionEdit::Set { key, value } => {
                    ensure!(
                        fields.iter().any(|(f, _)| f.key == key),
                        "当前版本没有可编辑的选项 {key}"
                    );
                    let updated = options::replace(&doc.original, &key, &value)
                        .ok_or_else(|| anyhow!("无效或重复的选项"))?;
                    options::save(&doc, &updated)
                        .map_err(|e| anyhow!("无法保存玩家选项：{e:?}"))?;
                    Ok(json!({"key":key,"value":value}))
                }
            }
        }
        Instance::Rename {
            instance: which,
            name,
        } => {
            let v = instance(&which).await?;
            ensure!(&*v.folder == which, "重命名需要精确的实例目录名");
            let id = api::start_rename_version_task(which, name).map_err(anyhow::Error::msg)?;
            wait_task(&id).await
        }
        Instance::Remove {
            instance: which,
            yes,
        } => {
            ensure!(yes, "删除实例需要 --yes");
            let v = instance(&which).await?;
            ensure!(&*v.folder == which, "删除需要精确的实例目录名");
            let id = api::start_delete_version_task(which).map_err(anyhow::Error::msg)?;
            wait_task(&id).await
        }
    }
}
