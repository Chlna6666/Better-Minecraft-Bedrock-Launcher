//! Terminal verbs. All mutations are explicit, never triggered by discovery.
use crate::core::version::{
    api,
    launch_versions::{self, LaunchVersionEntry},
};
use crate::tasks::runtime::AppRuntime;
use anyhow::{Result, anyhow, bail};
use clap::{Args, Subcommand};
use serde_json::{Value, json};
use std::path::PathBuf;

mod content;
mod backup;
mod instances;
mod inventory;
mod store;
mod world;

#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub(crate) enum Operation {
    /// 只读解析离线的基岩版世界。
    World(Group<world::Command>),
    /// 查询已保存的游戏诊断摘要，不输出未经脱敏的日志正文。
    Diagnostics(Group<Report>),
    /// 管理 BMCBL 实例及其配置。
    Instance(Group<Instance>),
    /// 显示游戏版本目录，或通过 Windows 商店管理正版游戏。
    Game(Group<Game>),
    /// 检查、导入本地资源，或查询和下载 CurseForge 基岩版项目。
    Resource(Group<Resource>),
    /// 在不运行插件的情况下检查安装包。
    Plugin(Group<Plugin>),
}
#[derive(Debug, Clone, PartialEq, Eq, Args)]
pub(crate) struct Group<T: Subcommand> {
    /// 输出机器可读 JSON；运行错误写入 stderr。
    #[arg(long, global = true)]
    json: bool,
    #[command(subcommand)]
    command: T,
}
#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub(crate) enum Report {
    List {
        #[arg(long,default_value_t=20,value_parser=clap::value_parser!(u32).range(1..=500))]
        limit: u32,
    },
    Show {
        id: String,
    },
}
#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub(crate) enum Instance {
    /// 将明确选择的实例资产导出至新归档，不包含整个玩家或启动器配置。
    #[command(visible_alias="export")]
    Backup(backup::InstanceExport),
    /// 将归档恢复为所指定的新实例资产目录。
    #[command(visible_alias="import")]
    Restore(backup::InstanceRestore),
    /// 输出一个明确实例的路径，可供外部工具使用。
    Path { instance: String },
    /// 查看指定实例的使用统计。
    Stats { instance: String },
    /// 列出实例的数据资源（只读）。
    Assets {
        instance: String,
        kind: inventory::Kind,
        #[arg(long)]
        player: Option<String>,
    },
    /// 列出已安装实例（不启动游戏）。
    List,
    /// 查看一个实例；目录名优先，亦可指定已登记实例的路径。
    Show { instance: String },
    /// 管理指定实例的启动器选项，不修改其他实例。
    Settings {
        instance: String,
        #[command(subcommand)]
        command: Setting,
    },
    /// 检查或编辑实例现有的 options.txt（GDK 需明确指定玩家目录）。
    Options {
        instance: String,
        #[arg(long)]
        player: Option<String>,
        #[command(subcommand)]
        command: OptionEdit,
    },
    /// 重命名实例目录。
    Rename { instance: String, name: String },
    /// 删除实例；必须提供 --yes，且只接受精确目录名。
    Remove {
        instance: String,
        #[arg(long, required = true)]
        yes: bool,
    },
}
#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub(crate) enum Setting {
    /// 显示支持的键、当前值与默认值。
    List,
    Get {
        key: String,
    },
    Set {
        key: String,
        value: String,
    },
    Reset {
        key: String,
    },
}
#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub(crate) enum OptionEdit {
    List,
    Get { key: String },
    Set { key: String, value: String },
}
#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub(crate) enum Game {
    /// 查询当前配置的远程版本索引；不下载游戏文件。
    Catalog {
        #[arg(long)]
        query: Option<String>,
        #[arg(long)]
        refresh: bool,
        #[arg(long,default_value_t=20,value_parser=clap::value_parser!(u32).range(1..=500))]
        limit: u32,
    },
    /// 查询、下载、安装及启动微软商店版（非 BMCBL 独立实例）。
    Store {
        #[command(subcommand)]
        command: store::Command,
    },
}
#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub(crate) enum Resource {
    /// 将单个本地资源包导出到新归档。
    #[command(visible_alias="backup")]
    Export(backup::ExportArgs),
    /// 从归档恢复一个资源包到指定新目录。
    #[command(visible_aliases=["unpack","import"])]
    Restore(backup::RestoreArgs),
    /// 检查本地地图、材质包、附加包的实际内容。
    Inspect { file: PathBuf },
    /// 从目录指定的来源搜索基岩版 CurseForge 项目。
    Search {
        query: String,
        #[arg(long,default_value_t=10,value_parser=clap::value_parser!(u32).range(1..=50))]
        limit: u32,
        #[arg(long, default_value_t = 0)]
        offset: u32,
    },
    /// 列出项目最近可见的文件及下载可用性。
    Files { project: i32 },
    /// 下载指定项目的已公开文件，不猜测下载链接。
    Download { project: i32, file: i32 },
    /// 导入到指定实例。不自动覆写已存在内容。
    Install {
        file: PathBuf,
        #[arg(long)]
        instance: String,
        #[arg(long)]
        player: Option<String>,
    },
}
#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub(crate) enum Plugin {
    /// 查看已安装插件及启用状态；不会运行插件。
    List,
    /// 只读检查本地 .bmcblx 的身份、版本、能力及 SHA-256。
    Inspect { file: PathBuf },
}

impl Operation {
    pub(crate) fn execute(self, runtime: &AppRuntime) -> Result<()> {
        let json_mode = match &self {
            Self::Instance(g) => g.json,
            Self::Game(g) => g.json,
            Self::World(g)=>g.json,
            Self::Diagnostics(g) => g.json,
            Self::Resource(g) => g.json,
            Self::Plugin(g) => g.json,
        };
        let result:Result<Value>=runtime.block_on(async {
            if matches!(&self, Self::Game(Group{command:Game::Catalog{..},..}) |
                Self::Resource(Group{command:Resource::Search{..}|Resource::Files{..}|Resource::Download{..},..})) {
                crate::config::settings::initialize_cache()?;
            }
            match self {
                Self::Instance(g)=>instances::run(g.command).await,
                Self::World(g)=>world::run(g.command),
                Self::Resource(g)=>content::run(g.command).await,
                Self::Diagnostics(g)=>inventory::reports(g.command), Self::Plugin(g)=>match g.command {Plugin::List=>Ok(inventory::plugins()),Plugin::Inspect{file}=>{
                    let (m,hash)=crate::plugins::manifest::inspect_local_package(&file)?;
                    Ok(json!({"id":m.id,"name":m.name,"version":m.version,"apiVersion":m.api_version,"sha256":hash,"capabilities":m.capabilities.iter().map(|c|c.as_str()).collect::<Vec<_>>(),"networkAllowlist":m.network_allowlist}))
                }},
                Self::Game(g)=>match g.command {
                    Game::Store{command}=>store::run(command).await,
                    Game::Catalog{query,refresh,limit}=>{let search=query.unwrap_or_default().to_lowercase();let list=crate::core::minecraft::remote_versions::load(refresh).await?;
                        Ok(Value::Array(list.into_iter().filter(|v|v.version.to_lowercase().contains(&search)).take(limit as usize).map(|v|json!({"version":v.version,"packageVersion":v.package_version,"build":v.build_type,"channel":v.version_type_str,"date":v.date})).collect()))}
                }
            }
        });
        match result {
            Ok(data) => {
                let out = if json_mode {
                    serde_json::to_string(&json!({"ok":true,"schemaVersion":1,"data":data}))?
                } else {
                    human(&data)
                };
                crate::utils::console_output::write_stdout(&format!("{out}\n"))?;
                Ok(())
            }
            Err(e) if json_mode => {
                crate::utils::console_output::write_stderr(&format!(
                    "{}\n",
                    json!({"ok":false,"schemaVersion":1,"error":{"message":e.to_string()}})
                ))?;
                std::process::exit(1)
            }
            Err(e) => Err(e),
        }
    }
}
fn human(v: &Value) -> String {
    fn cell(v: &Value) -> String {
        match v {
            Value::String(s) => s.clone(),
            _ => v.to_string(),
        }
    }
    match v {
        Value::Array(rows) if rows.is_empty() => "（无结果）".into(),
        Value::Array(rows) => rows.iter().map(human).collect::<Vec<_>>().join("\n"),
        Value::Object(row) => row
            .iter()
            .map(|(k, v)| format!("{k}: {}", cell(v)))
            .collect::<Vec<_>>()
            .join("  "),
        _ => cell(v),
    }
}
async fn instance(selector: &str) -> Result<LaunchVersionEntry> {
    if selector.trim().is_empty() {
        bail!("实例名称不得为空")
    }
    let list = api::list().await?;
    if let Some(found) = list
        .iter()
        .find(|v| launch_versions::folder_matches(v.path.as_ref(), selector))
    {
        return Ok(found.clone());
    }
    launch_versions::select_launch_version(&list, Some(selector))
        .cloned()
        .map_err(anyhow::Error::msg)
}
async fn wait_task(id: &str) -> Result<Value> {
    let task = crate::tasks::task_manager::wait_for_task(id)
        .await
        .map_err(anyhow::Error::msg)?;
    if task.status.as_ref() != "completed" {
        return Err(anyhow!(
            "{}",
            task.message.as_deref().unwrap_or(task.status.as_ref())
        ));
    }
    Ok(json!({"taskId":id,"status":task.status.as_ref(),"result":task.message.as_deref()}))
}
