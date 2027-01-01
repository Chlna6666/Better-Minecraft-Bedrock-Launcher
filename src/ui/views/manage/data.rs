use super::snapshots::Kind;
use super::snapshots::{AssetRevision, mod_scope_paths, revision, server_scope_paths};
use anyhow::Context as _;
use gpui::SharedString;
use std::fs::File;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use zip::write::SimpleFileOptions;

use crate::core::minecraft::assets::{
    CheckImportRequest, DeleteAssetPayload, check_import_conflict, delete, inspect_import_file,
};
use crate::core::minecraft::import::{ImportCheckResult, PackagePreview};
pub use crate::core::minecraft::level::LevelDatDocument;
use crate::core::minecraft::paths::{GameDataRoot, GamePathOptions};
use crate::core::minecraft::resource_packs::{Header, McPackInfo};
use crate::core::minecraft::skin_packs::McSkinPackInfo;
use crate::core::minecraft::worlds::WorldSummary;
use crate::core::version::settings::{
    VANILLA_SKIN_PACK_REDIRECTION_SOURCE, VersionConfig, read_version_config, save_version_config,
};
use crate::tasks::manage_service::{self, ManagedModInfo, PackKind};
use crate::ui::views::manage::state::{
    ManageAssetEntry, ManageAssetKind, ManageCapePreviewEntry, ManageGdkUser, ManagePackSubtype,
    ManageScreenshotEntry, ManageServerEntry, ManageServerMotd, ManageServerMotdStatus,
    ManageServerMotdTarget, ManageSkinPreviewEntry, ManageTab, ManageVersionConfig,
    ManagedVersionEntry,
};
use futures_util::stream::{self, StreamExt as _};
use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::{Mutex as AsyncMutex, Semaphore};

const SERVER_MOTD_QUERY_TIMEOUT: Duration = Duration::from_millis(1500);
const SERVER_MOTD_RETRY_COUNT: usize = 2;
const SERVER_MOTD_RETRY_DELAY: Duration = Duration::from_millis(120);
const SERVER_MOTD_TTL: Duration = Duration::from_secs(30);
const MAX_MOTD_ENDPOINTS: usize = 128;

type MotdEndpoint = (SharedString, u16);
type MotdSlot = Arc<AsyncMutex<Option<(Instant, ManageServerMotdStatus)>>>;
static MOTD: LazyLock<Mutex<HashMap<MotdEndpoint, (Instant, MotdSlot)>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
static MOTD_QUERIES: Semaphore = Semaphore::const_new(8);

pub(super) fn cached_server_motd(
    server: &ManageServerMotdTarget,
) -> Option<ManageServerMotdStatus> {
    let mut cache = MOTD.lock().unwrap_or_else(|error| error.into_inner());
    let (accessed, slot) = cache.get_mut(&(server.address.clone(), server.port))?;
    *accessed = Instant::now();
    let ready = slot.try_lock().ok()?;
    let (stored, status) = ready.as_ref()?;
    (stored.elapsed() < SERVER_MOTD_TTL).then(|| status.clone())
}

pub(super) fn invalidate_server_motds(servers: &[ManageServerEntry]) {
    let mut cache = MOTD.lock().unwrap_or_else(|error| error.into_inner());
    for server in servers {
        cache.remove(&(server.address.clone(), server.port));
    }
}

async fn load_server_motd(server: &ManageServerMotdTarget) -> ManageServerMotdStatus {
    let slot = {
        let mut cache = MOTD.lock().unwrap_or_else(|error| error.into_inner());
        let (accessed, slot) = cache
            .entry((server.address.clone(), server.port))
            .or_insert_with(|| (Instant::now(), Arc::new(AsyncMutex::new(None))));
        *accessed = Instant::now();
        let slot = slot.clone();
        while cache.len() > MAX_MOTD_ENDPOINTS {
            let Some(oldest) = cache
                .iter()
                .filter(|(_, (_, slot))| Arc::strong_count(slot) == 1)
                .min_by_key(|(_, (accessed, _))| *accessed)
                .map(|(endpoint, _)| endpoint.clone())
            else {
                break;
            };
            cache.remove(&oldest);
        }
        slot
    };
    let mut ready = slot.lock().await;
    if let Some((stored, status)) = ready.as_ref()
        && stored.elapsed() < SERVER_MOTD_TTL
    {
        return status.clone();
    }
    let _permit = MOTD_QUERIES.acquire().await;
    let status = query_server_motd(server).await;
    *ready = Some((Instant::now(), status.clone()));
    status
}

pub(super) async fn load_version_config(folder: &str) -> Result<ManageVersionConfig, String> {
    let config = manage_service::load_version_config(folder.to_owned()).await?;
    let folder = folder.to_owned();
    let virtual_mods = crate::tasks::runtime::blocking::run_io(move || {
        crate::plugins::game_mods::approvals(&folder)
    })
    .await??;
    Ok(ManageVersionConfig {
        virtual_mods,
        ..version_config_from_core(config)
    })
}

pub async fn save_manage_version_config(
    version: &ManagedVersionEntry,
    config: &ManageVersionConfig,
) -> Result<(), String> {
    let mut core_config = read_version_config(version.folder.to_string()).await?;
    core_config.enable_debug_console = config.enable_debug_console;
    core_config.enable_redirection = config.enable_redirection;
    core_config
        .game_data_directory
        .clone_from(&config.game_data_directory);
    core_config.loader_mode = config.loader_mode;
    core_config.editor_mode = config.editor_mode;
    core_config.disable_mod_loading = config.disable_mod_loading;
    core_config.enable_cosmetics = config.enable_cosmetics;
    core_config.lock_mouse_on_launch = config.lock_mouse_on_launch;
    core_config.unlock_mouse_hotkey = config.unlock_mouse_hotkey.to_string();
    core_config.reduce_pixels = config.reduce_pixels;
    core_config.shortcut_silent_launch = config.shortcut_silent_launch;
    core_config.set_vanilla_skin_pack_redirect(
        config
            .vanilla_skin_pack_redirect
            .as_ref()
            .map(ToString::to_string),
    );

    save_version_config(version.folder.to_string(), core_config).await
}

pub(super) async fn load_gdk_users(root: &GameDataRoot) -> Result<Vec<ManageGdkUser>, String> {
    Ok(manage_service::load_gdk_users(root.path.join("Users"))
        .await?
        .into_iter()
        .map(|user| ManageGdkUser {
            directory_evidence: crate::core::minecraft::player_directory::Evidence::new(
                &user.folder_name,
                user.recorded_xuid,
            ),
            folder_name: SharedString::from(user.folder_name),
            has_worlds: user.has_worlds,
            has_screenshots: user.has_screenshots,
            has_servers: user.has_servers,
            last_modified: user.last_modified,
        })
        .collect())
}

pub(super) async fn scan_assets(
    root: GameDataRoot,
    tab: ManageTab,
    subtype: ManagePackSubtype,
    locale: &str,
    user: Option<SharedString>,
) -> Result<Vec<ManageAssetEntry>, String> {
    let snapshot: Result<Vec<ManageAssetEntry>, String> = match tab {
        ManageTab::ResourcePack => {
            let kind = match subtype {
                ManagePackSubtype::Resource => PackKind::Resource,
                ManagePackSubtype::Behavior => PackKind::Behavior,
            };
            Ok(
                manage_service::load_packs(kind, locale.to_owned(), root, user)
                    .await?
                    .into_iter()
                    .map(|pack| asset_from_pack(pack, subtype))
                    .collect(),
            )
        }
        ManageTab::SkinPack => Ok(
            manage_service::load_skin_packs(locale.to_owned(), root, user)
                .await?
                .into_iter()
                .map(asset_from_skin_pack)
                .collect(),
        ),
        ManageTab::Cape => Ok(manage_service::load_capes(root, locale.to_owned(), user)
            .await?
            .into_iter()
            .map(asset_from_cape)
            .collect()),

        _ => unreachable!("expected a game resource tab"),
    };
    let mut entries = snapshot?;
    let kind = Kind::for_tab(tab, subtype).expect("resource tab");
    crate::tasks::runtime::blocking::run_io(move || {
        for entry in &mut entries {
            entry.icon_digest = entry.primary_image_path().and_then(|path| {
                crate::core::minecraft::assets::image_content_revision(Path::new(path.as_ref()))
            });
            entry.asset_revision = revision::read(entry, kind).ok().map(Arc::new);
        }
        entries
    })
    .await
}

pub(super) fn start_delete_assets_task(
    version: &ManagedVersionEntry,
    config: &ManageVersionConfig,
    tab: ManageTab,
    pack_subtype: ManagePackSubtype,
    selected_gdk_user: Option<&str>,
    folder_names: Vec<String>,
    exact_paths: Vec<PathBuf>,
) -> Result<(String, Option<tokio::sync::oneshot::Receiver<Vec<PathBuf>>>), String> {
    match tab {
        ManageTab::Mod => {
            manage_service::start_delete_mods_task(version.folder.to_string(), folder_names)
                .map(|id| (id, None))
        }
        ManageTab::ResourcePack | ManageTab::SkinPack | ManageTab::Cape | ManageTab::Map => {
            let build_type = version.build_type();
            let edition = version.edition();
            let delete_type = match tab {
                ManageTab::Map => "maps",
                ManageTab::SkinPack => "skins",
                ManageTab::Cape => "capes",
                ManageTab::ResourcePack => match pack_subtype {
                    ManagePackSubtype::Resource => "resourcePacks",
                    ManagePackSubtype::Behavior => "behaviorPacks",
                },
                ManageTab::Mod => unreachable!(),
                ManageTab::Overview
                | ManageTab::Statistics
                | ManageTab::Screenshot
                | ManageTab::Server
                | ManageTab::VersionSettings => unreachable!(),
            };

            if folder_names.len() != exact_paths.len() {
                return Err("Resource selection changed".into());
            }
            let payloads = folder_names
                .into_iter()
                .zip(exact_paths)
                .map(|(folder_name, exact_path)| DeleteAssetPayload {
                    build_type,
                    edition,
                    version_name: version.folder.to_string(),
                    enable_isolation: config.enable_redirection,
                    user_id: selected_gdk_user.map(ToString::to_string),
                    delete_type: delete_type.to_string(),
                    name: folder_name,
                    exact_path: Some(exact_path),
                })
                .collect::<Vec<_>>();
            delete(payloads).map(|(id, paths)| (id, Some(paths)))
        }
        ManageTab::Overview
        | ManageTab::Statistics
        | ManageTab::Screenshot
        | ManageTab::Server
        | ManageTab::VersionSettings => Err(t!("AssetManager.delete_unsupported").to_string()),
    }
}

pub(super) async fn scan_screenshots(
    root: GameDataRoot,
    user: Option<SharedString>,
) -> Result<Vec<ManageScreenshotEntry>, String> {
    let entries = manage_service::load_screenshots(root, user).await?;
    crate::tasks::runtime::blocking::run_io(move || {
        entries
            .into_iter()
            .map(|item| {
                let mut entry = screenshot_from_core(item);
                entry.asset_revision = revision::read_screenshot(&entry).ok().map(Arc::new);
                entry
            })
            .collect()
    })
    .await
}

pub fn start_delete_screenshot_task(entry: &ManageScreenshotEntry) -> Result<String, String> {
    let image_path = entry.image_path.to_string();
    let folder_path = entry.folder_path.to_string();
    let file_name = entry.file_name.to_string();
    let path = PathBuf::from(&image_path);
    let stem = path
        .file_stem()
        .and_then(|value| value.to_str())
        .unwrap_or("");
    let json_path = PathBuf::from(&folder_path).join(format!("{stem}.json"));
    let mc_path = PathBuf::from(&folder_path).join(format!("{stem}.mc"));

    crate::core::minecraft::screenshots::start_delete_screenshot_task(
        crate::core::minecraft::screenshots::McScreenshotInfo {
            key: format!("screenshot:{image_path}"),
            image_path,
            folder_path,
            file_name,
            capture_time: None,
            modified: None,
            size_bytes: None,
            json_path: json_path
                .exists()
                .then(|| json_path.to_string_lossy().to_string()),
            mc_path: mc_path
                .exists()
                .then(|| mc_path.to_string_lossy().to_string()),
            source_root: None,
            gdk_user: None,
        },
    )
}

pub(super) async fn scan_external_servers(
    root: GameDataRoot,
    user: Option<SharedString>,
) -> Result<Vec<ManageServerEntry>, String> {
    let entries = manage_service::load_external_servers(root, user).await?;
    Ok(entries.into_iter().map(server_from_core).collect())
}

pub(super) async fn scan_servers_snapshot(
    root: GameDataRoot,
    user: Option<SharedString>,
) -> Result<(Vec<ManageServerEntry>, Arc<AssetRevision>), String> {
    let paths = server_scope_paths(&root, user.as_deref());
    let before_paths = paths.clone();
    let before =
        crate::tasks::runtime::blocking::run_io(move || revision::read_scope(&before_paths))
            .await?
            .map_err(|error| error.to_string())?;
    let entries = scan_external_servers(root, user).await?;
    let after = crate::tasks::runtime::blocking::run_io(move || revision::read_scope(&paths))
        .await?
        .map_err(|error| error.to_string())?;
    if before != after {
        return Err("Server list changed while reading".into());
    }
    Ok((entries, Arc::new(after)))
}

pub fn start_add_server(
    version: &ManagedVersionEntry,
    config: &ManageVersionConfig,
    selected_gdk_user: Option<&str>,
    name: String,
    address: String,
    port: u16,
) -> Result<(String, tokio::sync::oneshot::Receiver<PathBuf>), String> {
    crate::core::minecraft::servers::start_add(
        external_server_options(version, config, selected_gdk_user),
        name,
        address,
        port,
    )
}

pub fn start_update_server(
    version: &ManagedVersionEntry,
    config: &ManageVersionConfig,
    selected_gdk_user: Option<&str>,
    key: String,
    name: String,
    address: String,
    port: u16,
) -> Result<(String, tokio::sync::oneshot::Receiver<PathBuf>), String> {
    crate::core::minecraft::servers::start_update(
        external_server_options(version, config, selected_gdk_user),
        key,
        name,
        address,
        port,
    )
}

pub fn start_delete_server(
    version: &ManagedVersionEntry,
    config: &ManageVersionConfig,
    selected_gdk_user: Option<&str>,
    entry: &ManageServerEntry,
) -> Result<(String, tokio::sync::oneshot::Receiver<PathBuf>), String> {
    crate::core::minecraft::servers::start_delete(
        external_server_options(version, config, selected_gdk_user),
        entry.key.to_string(),
        format!("{} · {}:{}", entry.name, entry.address, entry.port),
    )
}

pub async fn query_server_motd_batch(
    servers: Vec<ManageServerMotdTarget>,
) -> Vec<(SharedString, ManageServerMotdStatus)> {
    stream::iter(servers)
        .map(|server| async move {
            let key = server.key.clone();
            let status = load_server_motd(&server).await;
            (key, status)
        })
        .buffer_unordered(8)
        .collect()
        .await
}

async fn query_server_motd(server: &ManageServerMotdTarget) -> ManageServerMotdStatus {
    let mut last_error = String::new();

    for attempt in 0..=SERVER_MOTD_RETRY_COUNT {
        // Bedrock queries auto-select the transport: the RakNet unconnected
        // ping and the NetherNet join endpoint race and the faster answer
        // wins, so servers of every game version are covered without pinning
        // one protocol. The transport that answered is cached in the shared
        // client, so repeat queries skip the losing probe.
        let options = mc_motd::QueryOptions::default()
            .bedrock_port(server.port)
            .timeout(SERVER_MOTD_QUERY_TIMEOUT);
        match mc_motd::bedrock::query_with(server.address.as_ref(), options).await {
            Ok(status) => {
                let version = status.version.name.clone().unwrap_or_default();
                return ManageServerMotdStatus::Online(ManageServerMotd {
                    line_1: SharedString::from(status.motd),
                    line_2: second_motd_line(&status.details),
                    version: (!version.trim().is_empty()).then(|| SharedString::from(version)),
                    players_online: status.players.online,
                    players_max: status.players.max,
                    latency_ms: Some(status.elapsed.as_millis()),
                });
            }
            Err(error) => {
                last_error = error.to_string();
            }
        }

        if attempt < SERVER_MOTD_RETRY_COUNT {
            tokio::time::sleep(SERVER_MOTD_RETRY_DELAY).await;
        }
    }

    if last_error.is_empty() {
        last_error = t!("AssetManager.server_not_responding").to_string();
    }
    ManageServerMotdStatus::Offline(SharedString::from(last_error))
}

/// Second MOTD line, which only the RakNet pong carries; NetherNet reports a
/// single server name instead.
fn second_motd_line(details: &mc_motd::Details) -> Option<SharedString> {
    let mc_motd::Details::Bedrock(mc_motd::BedrockDetails::RakNet(details)) = details else {
        return None;
    };
    let line_2 = details.motd_line_2.trim();
    (!line_2.is_empty()).then(|| SharedString::from(line_2))
}

pub async fn set_vanilla_skin_pack_redirect(
    version: &ManagedVersionEntry,
    config: &ManageVersionConfig,
    asset: Option<&ManageAssetEntry>,
) -> Result<ManageVersionConfig, String> {
    let mut next_config = config.clone();

    if let Some(asset) = asset {
        validate_vanilla_skin_pack_source(version)?;
        validate_skin_pack_redirect_target(asset)?;
        next_config.vanilla_skin_pack_redirect = Some(asset.open_path.clone());
    } else {
        next_config.vanilla_skin_pack_redirect = None;
    }

    save_manage_version_config(version, &next_config).await?;
    Ok(next_config)
}

fn validate_vanilla_skin_pack_source(version: &ManagedVersionEntry) -> Result<(), String> {
    let source_path =
        PathBuf::from(version.path.as_ref()).join(VANILLA_SKIN_PACK_REDIRECTION_SOURCE);
    if source_path.is_dir() {
        Ok(())
    } else {
        Err(t!(
            "AssetManager.skin_default_dir_missing",
            path = source_path.display().to_string()
        )
        .to_string())
    }
}

fn validate_skin_pack_redirect_target(asset: &ManageAssetEntry) -> Result<(), String> {
    if asset.kind != ManageAssetKind::SkinPack {
        return Err(t!("AssetManager.skin_pack_select_required").to_string());
    }

    let target_path = PathBuf::from(asset.open_path.as_ref());
    if !target_path.is_dir() {
        return Err(t!(
            "AssetManager.skin_pack_dir_missing",
            path = target_path.display().to_string()
        )
        .to_string());
    }
    if !crate::core::minecraft::skin_packs::read_manifest(&target_path)
        .is_ok_and(|manifest| manifest.is_some())
    {
        return Err(t!("AssetManager.skin_pack_invalid").to_string());
    }

    Ok(())
}

pub async fn inspect_import_path(
    file_path: String,
    locale_code: Option<String>,
) -> Result<PackagePreview, String> {
    inspect_import_file(file_path, locale_code).await
}

pub async fn check_asset_import_conflict(
    version: &ManagedVersionEntry,
    config: &ManageVersionConfig,
    tab: ManageTab,
    selected_gdk_user: Option<&str>,
    file_path: String,
    allow_shared_fallback: bool,
) -> Result<ImportCheckResult, String> {
    check_import_conflict(CheckImportRequest {
        build_type: version.build_type(),
        edition: version.edition(),
        version_name: version.folder.to_string(),
        enable_isolation: config.enable_redirection,
        user_id: if matches!(tab, ManageTab::Map) {
            selected_gdk_user.map(ToString::to_string)
        } else {
            None
        },
        file_path,
        allow_shared_fallback,
    })
    .await
}

pub fn read_level_dat(folder_path: &str) -> Result<LevelDatDocument, String> {
    let level_dat_path = PathBuf::from(folder_path).join("level.dat");
    crate::core::minecraft::level::read(&level_dat_path)
        .map_err(|error| t!("LevelDat.read_failed", error = error.to_string()).to_string())
}

pub fn write_level_dat(folder_path: &str, document: &LevelDatDocument) -> Result<(), String> {
    let level_dat_path = PathBuf::from(folder_path).join("level.dat");
    crate::core::minecraft::level::write(&level_dat_path, document)
        .map_err(|error| t!("LevelDat.write_failed", error = error.to_string()).to_string())
}

pub fn export_map(folder_path: &str, target_path: &str) -> Result<(), String> {
    let source = PathBuf::from(folder_path);
    let target = PathBuf::from(target_path);
    zip_directory(&source, &target).map_err(|error| error.to_string())
}

pub fn backup_map(folder_path: &str, map_name: &str) -> Result<String, String> {
    let source = PathBuf::from(folder_path);
    let backup_dir = crate::utils::file_ops::bmcbl_subdir("backups");
    std::fs::create_dir_all(&backup_dir).map_err(|error| {
        t!("AssetManager.backup_dir_failed", error = error.to_string()).to_string()
    })?;

    let timestamp = chrono::Local::now().format("%Y%m%d_%H%M%S");
    let safe_name: String = map_name
        .chars()
        .map(|character| {
            if character.is_alphanumeric() || character == '-' || character == '_' {
                character
            } else {
                '_'
            }
        })
        .collect();
    let target_path = backup_dir.join(format!("{safe_name}_{timestamp}.mcworld"));
    zip_directory(&source, &target_path).map_err(|error| error.to_string())?;
    Ok(target_path.to_string_lossy().to_string())
}

fn version_config_from_core(config: VersionConfig) -> ManageVersionConfig {
    ManageVersionConfig {
        virtual_mods: Default::default(),
        enable_debug_console: config.enable_debug_console,
        enable_redirection: config.enable_redirection,
        game_data_directory: config.game_data_directory,
        loader_mode: config.loader_mode,
        editor_mode: config.editor_mode,
        disable_mod_loading: config.disable_mod_loading,
        enable_cosmetics: config.enable_cosmetics,
        lock_mouse_on_launch: config.lock_mouse_on_launch,
        unlock_mouse_hotkey: config.unlock_mouse_hotkey.into(),
        reduce_pixels: config.reduce_pixels,
        vanilla_skin_pack_redirect: config.vanilla_skin_pack_redirect.map(SharedString::from),
        shortcut_silent_launch: config.shortcut_silent_launch,
    }
}

pub(super) async fn load_mod_assets(instance: &Path) -> Result<Vec<ManageAssetEntry>, String> {
    let entries = manage_service::load_mods(Arc::from(instance)).await?;
    crate::tasks::runtime::blocking::run_io(move || {
        entries
            .into_iter()
            .map(|item| {
                let mut entry = asset_from_mod(item);
                entry.asset_revision = revision::read(&entry, Kind::Mod).ok().map(Arc::new);
                entry
            })
            .collect()
    })
    .await
}

pub(super) async fn scan_mod_assets(
    instance: &Path,
) -> Result<(Vec<ManageAssetEntry>, Arc<AssetRevision>), String> {
    let paths = mod_scope_paths(instance);
    let before_paths = paths.clone();
    let before =
        crate::tasks::runtime::blocking::run_io(move || revision::read_scope(&before_paths))
            .await?
            .map_err(|error| error.to_string())?;
    let entries = load_mod_assets(instance).await?;
    let after = crate::tasks::runtime::blocking::run_io(move || revision::read_scope(&paths))
        .await?
        .map_err(|error| error.to_string())?;
    if before != after {
        return Err("Mod registration changed while reading".into());
    }
    Ok((entries, Arc::new(after)))
}

pub(super) fn read_asset(
    kind: super::snapshots::Kind,
    root: &GameDataRoot,
    locale: &str,
    path: &Path,
) -> anyhow::Result<Option<ManageAssetEntry>> {
    let Some(parent) = path.parent() else {
        return Ok(None);
    };
    let before = revision::candidate_revision(path, kind);
    let mut asset = match kind {
        Kind::ResourcePack | Kind::BehaviorPack => {
            let subtype = if kind == Kind::ResourcePack {
                ManagePackSubtype::Resource
            } else {
                ManagePackSubtype::Behavior
            };
            crate::core::minecraft::resource_packs::read_pack_folder(path, parent, locale, root)
                .map(|pack| asset_from_pack(pack, subtype))
        }
        Kind::SkinPack => {
            crate::core::minecraft::skin_packs::read_skin_pack_folder(path, parent, locale, root)?
                .map(asset_from_skin_pack)
        }
        Kind::Cape => crate::core::minecraft::capes::read_pack(path, locale)
            .map(asset_from_cape)
            .ok(),
        Kind::World | Kind::WorldSizes => {
            crate::core::minecraft::worlds::summarize(path, root, kind == Kind::WorldSizes)
                .map(asset_from_world)
        }
        _ => None,
    };
    if let Some(entry) = &mut asset
        && !matches!(kind, Kind::World | Kind::WorldSizes)
    {
        entry.icon_digest = entry.primary_image_path().and_then(|path| {
            crate::core::minecraft::assets::image_content_revision(Path::new(path.as_ref()))
        });
        entry.asset_revision = Some(Arc::new(revision::read(entry, kind)?));
        if revision::candidate_revision(path, kind) != before {
            return Err(std::io::Error::other("Asset changed while reading").into());
        }
    }
    Ok(asset)
}

fn asset_from_cape(pack: crate::core::minecraft::capes::CapePackInfo) -> ManageAssetEntry {
    let folder_name = pack
        .path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("cape")
        .to_string();
    let icon_path = pack
        .icon_path
        .or_else(|| pack.capes.iter().find_map(|cape| cape.preview_path.clone()))
        .map(|path| SharedString::from(path.to_string_lossy().into_owned()));
    let previews = pack
        .capes
        .iter()
        .filter_map(|cape| {
            Some(ManageCapePreviewEntry {
                display_name: SharedString::from(cape.name.clone()),
                texture_path: SharedString::from(
                    cape.texture_path.as_ref()?.to_string_lossy().into_owned(),
                ),
                elytra_texture_path: cape
                    .elytra_texture_path
                    .as_ref()
                    .map(|path| SharedString::from(path.to_string_lossy().into_owned())),
                preview_path: SharedString::from(
                    cape.preview_path.as_ref()?.to_string_lossy().into_owned(),
                ),
            })
        })
        .collect::<Vec<_>>();
    ManageAssetEntry {
        key: SharedString::from(format!("cape:{}", pack.path.display())),
        folder_name: SharedString::from(folder_name),
        display_name: SharedString::from(pack.name),
        detail: Some(t!("AssetManager.cape_count", count = pack.capes.len())),
        description: None,
        file_path: SharedString::from(pack.path.to_string_lossy().into_owned()),
        open_path: SharedString::from(
            pack.path
                .parent()
                .unwrap_or(&pack.path)
                .to_string_lossy()
                .into_owned(),
        ),
        icon_path,
        icon_digest: None,
        world_revision: None,
        asset_revision: None,
        modified_iso: None,
        modified_label: None,
        size_bytes: None,
        size_label: None,
        source: None,
        edition: None,
        gdk_user: None,
        enabled: None,
        mod_type: None,
        inject_delay_ms: None,
        resource_pack_count: None,
        behavior_pack_count: None,
        skin_count: None,
        first_skin_full_texture_path: None,
        first_skin_model_label: None,
        skin_previews: None,
        cape_previews: Some(Arc::from(previews)),
        kind: ManageAssetKind::Cape,
    }
}

pub(super) fn asset_from_mod(managed_mod: ManagedModInfo) -> ManageAssetEntry {
    let mut detail = managed_mod
        .version
        .as_ref()
        .filter(|version| !version.trim().is_empty())
        .map(|version| format!("v{version}"))
        .into_iter()
        .collect::<Vec<_>>();
    if managed_mod.mod_type == "hot-inject" {
        detail.push(format!("{} ms", managed_mod.inject_delay_ms));
    }
    if let Some(registration) = &managed_mod.registration {
        let status = if registration.loader_component {
            "LeviLamina".to_owned()
        } else if registration.explicit {
            "Lip".to_owned()
        } else {
            t!("LeviLaminaMods.registered_dependency").to_string()
        };
        detail.push(status);
        if managed_mod.version.as_deref() != Some(registration.version.as_str()) {
            detail.push(
                t!(
                    "LeviLaminaMods.registered_version",
                    version = &registration.version
                )
                .to_string(),
            );
        }
    }
    let detail = (!detail.is_empty()).then(|| SharedString::from(detail.join(" · ")));
    ManageAssetEntry {
        key: SharedString::from(format!("mod:{}", managed_mod.folder_name)),
        folder_name: SharedString::from(managed_mod.folder_name),
        display_name: SharedString::from(managed_mod.name),
        detail,
        description: managed_mod.registration.as_ref().map(|registration| {
            SharedString::from(if registration.variant.is_empty() {
                registration.package_id.clone()
            } else {
                format!("{}#{}", registration.package_id, registration.variant)
            })
        }),
        file_path: SharedString::from(managed_mod.file_path.to_string_lossy().into_owned()),
        open_path: SharedString::from(managed_mod.folder_path.to_string_lossy().into_owned()),
        icon_path: None,
        icon_digest: None,
        world_revision: None,
        asset_revision: None,
        modified_iso: None,
        modified_label: None,
        size_bytes: None,
        size_label: None,
        source: None,
        edition: None,
        gdk_user: None,
        enabled: Some(managed_mod.enabled),
        mod_type: Some(SharedString::from(managed_mod.mod_type)),
        inject_delay_ms: Some(managed_mod.inject_delay_ms),
        resource_pack_count: None,
        behavior_pack_count: None,
        skin_count: None,
        first_skin_full_texture_path: None,
        first_skin_model_label: None,
        skin_previews: None,
        cape_previews: None,
        kind: ManageAssetKind::Mod,
    }
}

fn asset_from_pack(pack: McPackInfo, pack_subtype: ManagePackSubtype) -> ManageAssetEntry {
    let manifest_header = pack
        .manifest_parsed
        .as_ref()
        .and_then(|manifest| manifest.header.as_ref());
    let display_name = manifest_header
        .and_then(|header| header.name.clone())
        .or_else(|| {
            pack.manifest.get("header").and_then(|header| {
                header
                    .get("name")
                    .and_then(serde_json::Value::as_str)
                    .map(ToString::to_string)
            })
        })
        .unwrap_or_else(|| pack.folder_name.clone());

    let detail = manifest_version_label(manifest_header);
    let description = pack
        .short_description
        .filter(|value| !value.trim().is_empty())
        .map(SharedString::from);

    ManageAssetEntry {
        key: SharedString::from(format!("pack:{}", pack.folder_path)),
        folder_name: SharedString::from(pack.folder_name.clone()),
        display_name: SharedString::from(display_name),
        detail,
        description,
        file_path: SharedString::from(pack.folder_path.clone()),
        open_path: SharedString::from(pack.folder_path.clone()),
        icon_path: pack.icon_path.map(SharedString::from),
        icon_digest: None,
        world_revision: None,
        asset_revision: None,
        modified_iso: None,
        modified_label: None,
        size_bytes: None,
        size_label: None,
        source: pack.source.map(SharedString::from),
        edition: pack.edition.map(SharedString::from),
        gdk_user: pack.gdk_user.map(SharedString::from),
        enabled: None,
        mod_type: None,
        inject_delay_ms: None,
        resource_pack_count: None,
        behavior_pack_count: None,
        skin_count: None,
        first_skin_full_texture_path: None,
        first_skin_model_label: None,
        skin_previews: None,
        cape_previews: None,
        kind: match pack_subtype {
            ManagePackSubtype::Resource | ManagePackSubtype::Behavior => {
                ManageAssetKind::ResourcePack
            }
        },
    }
}

fn asset_from_skin_pack(pack: McSkinPackInfo) -> ManageAssetEntry {
    let mut detail_parts = Vec::new();
    detail_parts.push(t!("AssetManager.skin_count", count = pack.skin_count).to_string());
    if pack.slim_skin_count > 0 {
        detail_parts.push(format!("Alex {}", pack.slim_skin_count));
    }
    if let Some(version) = pack.version.clone() {
        detail_parts.push(version);
    }
    let detail = (!detail_parts.is_empty()).then(|| SharedString::from(detail_parts.join(" · ")));
    let first_skin_full_texture_path = pack
        .first_full_skin_texture_path()
        .map(|path| SharedString::from(path.to_string()));
    let skin_previews = skin_previews_from_pack(&pack);
    let description = pack
        .description
        .filter(|value| !value.trim().is_empty())
        .map(SharedString::from);
    let first_skin_model_label = pack
        .skins
        .iter()
        .find(|skin| skin.full_texture_path().is_some())
        .map(|skin| SharedString::from(skin.model_label.clone()));
    ManageAssetEntry {
        key: SharedString::from(format!("skin:{}", pack.folder_path)),
        folder_name: SharedString::from(pack.folder_name.clone()),
        display_name: SharedString::from(pack.display_name),
        detail,
        description,
        file_path: SharedString::from(pack.folder_path.clone()),
        open_path: SharedString::from(pack.folder_path.clone()),
        icon_path: pack.preview_path.or(pack.icon_path).map(SharedString::from),
        icon_digest: None,
        world_revision: None,
        asset_revision: None,
        modified_iso: None,
        modified_label: None,
        size_bytes: None,
        size_label: None,
        source: pack.source.map(SharedString::from),
        edition: pack.edition.map(SharedString::from),
        gdk_user: pack.gdk_user.map(SharedString::from),
        enabled: None,
        mod_type: None,
        inject_delay_ms: None,
        resource_pack_count: None,
        behavior_pack_count: None,
        skin_count: Some(pack.skin_count),
        first_skin_full_texture_path,
        first_skin_model_label,
        skin_previews,
        cape_previews: None,
        kind: ManageAssetKind::SkinPack,
    }
}

fn skin_previews_from_pack(pack: &McSkinPackInfo) -> Option<Arc<[ManageSkinPreviewEntry]>> {
    let previews = pack
        .skins
        .iter()
        .filter_map(|skin| {
            let full_texture_path = skin.full_texture_path()?;
            Some(ManageSkinPreviewEntry {
                display_name: SharedString::from(skin.display_name.clone()),
                full_texture_path: SharedString::from(full_texture_path.to_string()),
                preview_path: skin.preview_path.clone().map(SharedString::from),
                model_label: SharedString::from(skin.model_label.clone()),
                geometry_path: skin.geometry_path.clone().map(SharedString::from),
                geometry_identifier: skin.geometry_identifier.clone().map(SharedString::from),
                base_pose_animation: skin.base_pose_animation.clone().map(SharedString::from),
            })
        })
        .collect::<Vec<_>>();

    (!previews.is_empty()).then(|| Arc::from(previews.into_boxed_slice()))
}

pub(super) async fn scan_worlds(
    root: GameDataRoot,
    user: Option<SharedString>,
    size: bool,
) -> Result<Vec<ManageAssetEntry>, String> {
    Ok(manage_service::load_worlds(root, user, size)
        .await?
        .into_iter()
        .map(asset_from_world)
        .collect())
}

pub(super) fn asset_from_world(world: WorldSummary) -> ManageAssetEntry {
    let display_name = world
        .level_name
        .clone()
        .unwrap_or_else(|| world.folder_name.clone());

    let mut detail_parts = Vec::new();
    if let Some(size) = world.size_readable.clone() {
        detail_parts.push(size);
    }
    let activity = world.last_played.as_ref().or(world.modified.as_ref());
    if let Some(played) = activity {
        detail_parts.push(format_date_label(played));
    }
    let detail = (!detail_parts.is_empty()).then(|| SharedString::from(detail_parts.join(" · ")));

    ManageAssetEntry {
        key: SharedString::from(format!("map:{}", world.folder_name)),
        folder_name: SharedString::from(world.folder_name.clone()),
        display_name: SharedString::from(display_name),
        detail,
        description: None,
        file_path: SharedString::from(world.folder_path.clone()),
        open_path: SharedString::from(world.folder_path.clone()),
        icon_path: world.icon_path.map(SharedString::from),
        icon_digest: world.icon_digest,
        world_revision: Some(world.revision),
        asset_revision: None,
        modified_iso: activity.cloned().map(SharedString::from),
        modified_label: activity
            .map(String::as_str)
            .map(format_date_label)
            .map(SharedString::from),
        size_bytes: world.size_bytes,
        size_label: world.size_readable.map(SharedString::from),
        source: world.source.map(SharedString::from),
        edition: world.edition.map(SharedString::from),
        gdk_user: world.gdk_user.map(SharedString::from),
        enabled: None,
        mod_type: None,
        inject_delay_ms: None,
        resource_pack_count: world.resource_packs_count,
        behavior_pack_count: world.behavior_packs_count,
        skin_count: None,
        first_skin_full_texture_path: None,
        first_skin_model_label: None,
        skin_previews: None,
        cape_previews: None,
        kind: ManageAssetKind::Map,
    }
}

fn screenshot_from_core(
    screenshot: crate::core::minecraft::screenshots::McScreenshotInfo,
) -> ManageScreenshotEntry {
    ManageScreenshotEntry {
        key: SharedString::from(screenshot.key),
        image_path: SharedString::from(screenshot.image_path),
        asset_revision: None,
        folder_path: SharedString::from(screenshot.folder_path),
        file_name: SharedString::from(screenshot.file_name),
        capture_time_iso: screenshot.capture_time.clone().map(SharedString::from),
        capture_time_label: screenshot
            .capture_time
            .as_deref()
            .map(format_date_label)
            .map(SharedString::from),
        modified_iso: screenshot.modified.clone().map(SharedString::from),
        modified_label: screenshot
            .modified
            .as_deref()
            .map(format_date_label)
            .map(SharedString::from),
        size_bytes: screenshot.size_bytes,
        size_label: screenshot
            .size_bytes
            .map(bytes_to_human)
            .map(SharedString::from),
        gdk_user: screenshot.gdk_user.map(SharedString::from),
    }
}

fn server_from_core(
    server: crate::core::minecraft::servers::ExternalServerEntry,
) -> ManageServerEntry {
    ManageServerEntry {
        key: SharedString::from(server.key),
        index: server.index,
        name: SharedString::from(server.name),
        address: SharedString::from(server.address),
        port: server.port,
        file_path: SharedString::from(server.file_path),
        line_number: server.line_number,
    }
}

fn external_server_options(
    version: &ManagedVersionEntry,
    config: &ManageVersionConfig,
    selected_gdk_user: Option<&str>,
) -> GamePathOptions {
    GamePathOptions {
        build_type: version.build_type(),
        edition: version.edition(),
        version_name: version.folder.to_string(),
        enable_isolation: config.enable_redirection,
        user_id: selected_gdk_user.map(ToString::to_string),
        allow_shared_fallback: false,
    }
}

fn version_mods_dir(version_folder: &str) -> PathBuf {
    crate::core::version::locations::directory(version_folder).join("mods")
}

fn manifest_version_label(header: Option<&Header>) -> Option<SharedString> {
    let version = header.and_then(|header| header.version.as_ref())?;
    if version.is_empty() {
        return None;
    }
    Some(SharedString::from(
        version
            .iter()
            .map(u32::to_string)
            .collect::<Vec<_>>()
            .join("."),
    ))
}

fn format_date_label(iso_text: &str) -> String {
    let trimmed = iso_text.trim();
    if let Ok(time) = chrono::DateTime::parse_from_rfc3339(trimmed) {
        return time
            .with_timezone(&chrono::Local)
            .format("%Y/%m/%d")
            .to_string();
    }
    if trimmed.len() >= 10 {
        trimmed[..10].replace('-', "/")
    } else {
        trimmed.to_string()
    }
}

fn bytes_to_human(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut value = bytes as f64;
    let mut unit_index = 0;
    while value >= 1024.0 && unit_index + 1 < UNITS.len() {
        value /= 1024.0;
        unit_index += 1;
    }

    if unit_index == 0 {
        format!("{bytes} B")
    } else {
        format!("{value:.2} {}", UNITS[unit_index])
    }
}

fn zip_directory(source_dir: &Path, target_file: &Path) -> anyhow::Result<()> {
    anyhow::ensure!(
        source_dir.exists(),
        "{}",
        t!("AssetManager.source_dir_missing")
    );

    let file = File::create(target_file).with_context(|| {
        t!(
            "AssetManager.create_target_failed",
            path = target_file.display().to_string()
        )
        .to_string()
    })?;
    let mut zip = zip::ZipWriter::new(file);
    let options = SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated)
        .unix_permissions(0o755);

    let walker = walkdir::WalkDir::new(source_dir);
    for entry in walker.into_iter().filter_map(Result::ok) {
        let path = entry.path();
        let relative_name = path
            .strip_prefix(source_dir)?
            .to_string_lossy()
            .replace('\\', "/");

        if path.is_file() {
            zip.start_file(relative_name, options)?;
            let mut source_file = File::open(path)?;
            let mut buffer = Vec::new();
            source_file.read_to_end(&mut buffer)?;
            zip.write_all(&buffer)?;
        } else if !relative_name.is_empty() {
            zip.add_directory(relative_name, options)?;
        }
    }

    zip.finish()?;
    Ok(())
}
