use super::*;
use crate::core::{
    curseforge::{CurseForgeClient, SearchModsQuery},
    minecraft::{assets, import::inspect_archive},
};
use anyhow::ensure;
pub(super) async fn run(cmd: Resource) -> Result<Value> {
    match cmd {
        Resource::Export(args) => {
            super::backup::export(args, crate::core::minecraft::local_backup::Kind::Pack)
        }
        Resource::Restore(args) => {
            super::backup::restore(args, crate::core::minecraft::local_backup::Kind::Pack)
        }
        Resource::Inspect { file } => {
            let p = inspect_archive(&file, None)?;
            Ok(
                json!({"name":p.name,"kind":p.kind,"version":p.version,"size":p.size,"valid":p.valid,"invalidReason":p.invalid_reason,"subPackages":p.sub_packs.as_ref().map_or(0,Vec::len)}),
            )
        }
        Resource::Install {
            file,
            instance: which,
            player,
        } => {
            let v = instance(&which).await?;
            let args = instances::paths(&v, player)?;
            let file = file.canonicalize()?;
            let path = file
                .to_str()
                .ok_or_else(|| anyhow!("路径不是有效的 Unicode"))?
                .to_owned();
            let preview = inspect_archive(&file, None)?;
            ensure!(
                preview.valid,
                "资源包不符合格式要求：{}",
                preview.invalid_reason.as_deref().unwrap_or("unknown")
            );
            let check = assets::check_import_conflict(assets::CheckImportRequest {
                build_type: args.build_type,
                edition: args.edition,
                version_name: args.version_name.clone(),
                enable_isolation: args.enable_isolation,
                user_id: args.user_id.clone(),
                file_path: path.clone(),
                allow_shared_fallback: false,
            })
            .await
            .map_err(anyhow::Error::msg)?;
            ensure!(
                !check.has_conflict && check.related_conflicts.iter().all(|x| !x.has_conflict),
                "资源与已安装内容冲突，不会覆盖"
            );
            let id = assets::start_import_assets_task(
                assets::ImportAssetsRequest {
                    build_type: args.build_type,
                    edition: args.edition,
                    version_name: args.version_name,
                    enable_isolation: args.enable_isolation,
                    user_id: args.user_id,
                    file_paths: vec![path],
                    overwrite: false,
                    allow_shared_fallback: false,
                },
                "导入本地资源",
            )
            .map_err(anyhow::Error::msg)?;
            wait_task(&id).await
        }
        Resource::Search {
            query,
            limit,
            offset,
        } => {
            let c = CurseForgeClient::new().map_err(anyhow::Error::msg)?;
            let resp = c
                .search_mods(SearchModsQuery {
                    search_filter: Some(query),
                    page_size: Some(limit),
                    index: Some(offset),
                    ..Default::default()
                })
                .await
                .map_err(anyhow::Error::msg)?;
            Ok(Value::Array(
                resp.data
                    .into_iter()
                    .filter(|m| m.matches_bedrock_catalog(None, None, ""))
                    .map(|m| json!({"id":m.id,"name":m.name,"slug":m.slug,"summary":m.summary}))
                    .collect(),
            ))
        }
        Resource::Files { project } => {
            let files = files(project).await?;
            Ok(Value::Array(files.into_iter().map(|f|json!({"id":f.id,"name":f.file_name,"displayName":f.display_name,"size":f.file_length,"versions":f.game_versions,"downloadable":f.download_url.as_deref().is_some_and(|s|s.starts_with("https://"))})).collect()))
        }
        Resource::Download { project, file } => {
            ensure!(file > 0, "文件 ID 必须为正数");
            let client = CurseForgeClient::new().map_err(anyhow::Error::msg)?;
            let (item, md5) = client
                .distributable_file(project, file)
                .await
                .map_err(anyhow::Error::msg)?;
            let url = item
                .download_url
                .as_deref()
                .filter(|u| u.starts_with("https://"))
                .ok_or_else(|| anyhow!("来源没有提供公开的 HTTPS 下载地址"))?;
            let parsed = url::Url::parse(url)?;
            ensure!(
                parsed.host_str().is_some()
                    && parsed.username().is_empty()
                    && parsed.password().is_none(),
                "无效的资源下载地址"
            );
            let safe = crate::downloads::api::safe_file_name(&item.file_name);
            ensure!(
                safe == item.file_name && !safe.is_empty() && !safe.contains([':', '/', '\\']),
                "无效的下载文件名"
            );
            let name = format!("cf-{project}-{file}-{safe}");
            let path = crate::utils::file_ops::curseforge_downloads_dir().join(&name);
            let id =
                crate::downloads::api::download_resource_to_cache(url.to_owned(), name, md5, None)
                    .await
                    .map_err(anyhow::Error::msg)?;
            let task = wait_task(&id).await?;
            let size = std::fs::metadata(&path)?.len();
            ensure!(size == item.file_length, "下载长度与项目文件记录不匹配");
            Ok(json!({"project":project,"file":file,"path":path,"size":size,"task":task}))
        }
    }
}
async fn files(project: i32) -> Result<Vec<crate::core::curseforge::CurseForgeFile>> {
    ensure!(project > 0, "项目 ID 必须为正数");
    let c = CurseForgeClient::new().map_err(anyhow::Error::msg)?;
    let m = c.fetch_mod(project).await.map_err(anyhow::Error::msg)?;
    ensure!(
        m.id == project && m.matches_bedrock_catalog(None, None, ""),
        "不是 CurseForge 基岩版项目"
    );
    Ok(c.fetch_mod_files(project, None)
        .await
        .map_err(anyhow::Error::msg)?
        .data)
}
