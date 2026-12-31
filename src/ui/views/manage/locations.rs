//! Read-only shortcuts to the instance's existing on-disk directories.
use super::{InstanceMenu, ManagePageState, ManagePageView};
use crate::core::minecraft::paths::{
    BuildType, GameDataRoot, GamePathOptions, GameTargetDir, game_root_at,
};
use crate::ui::components::toast;
use gpui::{Context, SharedString};
use std::{
    cell::OnceCell,
    path::{Component, Path, PathBuf},
    rc::Rc,
    sync::Arc,
};

type Shortcut = (Option<GameTargetDir>, crate::i18n::I18nKey, &'static str);

const LOCATIONS: [Shortcut; 6] = [
    (
        Some(GameTargetDir::MinecraftWorlds),
        i18n_key!("ManagePage.tabs.maps"),
        lucide_gpui::icon!(map),
    ),
    (
        Some(GameTargetDir::ResourcePacks),
        i18n_key!("ManagePage.tabs.resource"),
        lucide_gpui::icon!(layers),
    ),
    (
        Some(GameTargetDir::BehaviorPacks),
        i18n_key!("Import.behaviorPacks"),
        lucide_gpui::icon!(package),
    ),
    (
        Some(GameTargetDir::SkinPacks),
        i18n_key!("Import.skinPacks"),
        lucide_gpui::icon!(shirt),
    ),
    (
        Some(GameTargetDir::Screenshots),
        i18n_key!("ManagePage.tabs.screenshots"),
        lucide_gpui::icon!(image),
    ),
    (
        None,
        i18n_key!("ManagePage.tabs.mods"),
        lucide_gpui::icon!(puzzle),
    ),
];

#[derive(Clone)]
pub(super) struct Sheet {
    pub path: SharedString,
    directories: Rc<OnceCell<[Vec<Directory>; LOCATIONS.len()]>>,
}

pub(super) struct Row {
    pub key: &'static str,
    pub index: usize,
    pub first: bool,
    pub label: SharedString,
    pub glyph: &'static str,
    pub detail: SharedString,
    pub tooltip: SharedString,
    pub path: Option<PathBuf>,
}

struct Directory {
    path: PathBuf,
    detail: String,
}

impl Sheet {
    pub(super) fn rows(&self) -> Vec<Row> {
        let mut rows = Vec::new();
        for (i, (target, label_key, glyph)) in LOCATIONS.into_iter().enumerate() {
            let key = target.map_or("mods", GameTargetDir::name);
            let label = crate::ui::state::i18n::global_i18n().t_key(label_key);
            let entries = self.directories.get().map(|values| values[i].as_slice());
            if let Some(dirs) = entries.filter(|dirs| !dirs.is_empty()) {
                for (index, dir) in dirs.iter().enumerate() {
                    rows.push(Row {
                        key,
                        index,
                        first: rows.is_empty(),
                        label: label.clone(),
                        glyph,
                        detail: if dirs.len() == 1 {
                            key.into()
                        } else {
                            dir.detail.clone().into()
                        },
                        tooltip: dir.path.display().to_string().into(),
                        path: Some(dir.path.clone()),
                    });
                }
            } else {
                let status = if entries.is_none() {
                    t!("common.loading")
                } else {
                    t!("Library.location_unavailable")
                };
                rows.push(Row {
                    key,
                    index: 0,
                    first: rows.is_empty(),
                    label,
                    glyph,
                    detail: status.clone(),
                    tooltip: status,
                    path: None,
                });
            }
        }
        rows
    }
}

// The directory picker supplies an actual component of Users/, not a display
// name or a path. Never let a stale/invalid choice become an all-users query.
fn player_component(id: &str) -> bool {
    !id.contains(['/', '\\', ':'])
        && !id.ends_with([' ', '.'])
        && !id.eq_ignore_ascii_case("public")
        && matches!(Path::new(id).components().next(), Some(Component::Normal(part)) if part == std::ffi::OsStr::new(id))
}

// Only read the data-location fields. The settings loader may migrate/write
// old configs, which is inappropriate for a file-manager shortcut.
fn data_root(instance: &Path, mut options: GamePathOptions) -> Option<GameDataRoot> {
    #[derive(serde::Deserialize)]
    struct DataLocation {
        #[serde(default)]
        enable_redirection: bool,
        game_data_directory: Option<PathBuf>,
    }
    let object =
        crate::core::version::settings::read_json_object(&instance.join("config.json")).ok()?;
    let location: DataLocation = serde_json::from_value(serde_json::Value::Object(object)).ok()?;
    options.enable_isolation = location.enable_redirection;
    let path = game_root_at(&options, instance, location.game_data_directory.as_deref())?;
    path.is_absolute().then(|| GameDataRoot {
        path: Arc::from(path),
        build_type: options.build_type,
        edition: options.edition,
    })
}

fn directories(instance: &Path, options: GamePathOptions) -> [Vec<Directory>; LOCATIONS.len()] {
    if !instance.is_absolute() || !instance.is_dir() {
        return std::array::from_fn(|_| Vec::new());
    }
    let user = options.user_id.clone();
    let root = data_root(instance, options);
    LOCATIONS.map(|(target, _, _)| match target {
        None => crate::tasks::manage_service::mod_roots(instance)
            .into_iter()
            .map(|(_, path)| path)
            .filter(|p| p.is_dir() && p.to_str().is_some())
            .map(|path| Directory {
                detail: path
                    .strip_prefix(instance)
                    .unwrap_or(&path)
                    .display()
                    .to_string(),
                path,
            })
            .collect(),
        Some(target) => {
            let Some(root) = &root else {
                return vec![];
            };
            if root.build_type == BuildType::Gdk
                && user.as_deref().is_some_and(|id| !player_component(id))
            {
                return vec![];
            }
            let mut dirs: Vec<_> = root
                .scan_dirs(target, user.as_deref())
                .into_iter()
                .filter(|path| path.is_dir() && path.to_str().is_some())
                .filter_map(|path| {
                    let detail = if root.build_type == BuildType::Gdk {
                        let player = path.ancestors().nth(3)?.file_name()?.to_str()?;
                        if !player_component(player) {
                            return None;
                        }
                        format!("{player} · {}", target.name())
                    } else {
                        target.name().to_owned()
                    };
                    Some(Directory { path, detail })
                })
                .collect();
            dirs.sort_by(|a, b| a.path.cmp(&b.path));
            dirs.dedup_by(|a, b| a.path == b.path);
            dirs
        }
    })
}

impl ManagePageView {
    pub(super) fn show_locations(&mut self, path: &SharedString, cx: &mut Context<Self>) {
        let state = cx.global::<ManagePageState>();
        let Some(entry) = state.versions.iter().find(|entry| &entry.path == path) else {
            return;
        };
        let same_instance = self.last_selected_instance_revision.path.as_ref() == Some(path)
            && state.selected().is_some_and(|v| v.path == *path);
        let options = GamePathOptions {
            build_type: entry.build_type(),
            edition: entry.edition(),
            version_name: entry.folder.to_string(),
            enable_isolation: false,
            user_id: same_instance
                .then(|| state.selected_gdk_user.as_ref().map(ToString::to_string))
                .flatten(),
            allow_shared_fallback: false,
        };
        let instance = PathBuf::from(path.as_ref());
        let result = Rc::new(OnceCell::new());
        self.instance_menu = Some(InstanceMenu::Locations(Sheet {
            path: path.clone(),
            directories: result.clone(),
        }));
        let scan = cx
            .background_executor()
            .spawn(async move { directories(&instance, options) });
        cx.spawn(async move |this, cx| {
            let directories = scan.await;
            let _ = this.update(cx, |view, cx| {
                if matches!(view.instance_menu.as_ref(), Some(InstanceMenu::Locations(active)) if Rc::ptr_eq(&active.directories, &result)) {
                    let _ = result.set(directories);
                    cx.notify();
                }
            });
        }).detach();
        cx.notify();
    }

    pub(super) fn open_location(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        #[cfg(test)]
        let probe = cx.try_global::<tests::OpenProbe>().cloned();
        let task = cx.background_executor().spawn(async move {
            #[cfg(test)]
            if let Some(probe) = probe {
                return open_directory(&path, |path| async move {
                    probe.0.lock().unwrap().push(path);
                    Ok(())
                })
                .await;
            }
            open_directory(&path, crate::utils::open_path::open).await
        });
        cx.spawn(async move |_, cx| {
            if let Err(error) = task.await {
                let _ = cx.update(|cx| {
                    toast::error(
                        cx,
                        error
                            .map(SharedString::from)
                            .unwrap_or_else(|| t!("Library.location_unavailable")),
                    )
                });
            }
        })
        .detach();
    }
}

async fn open_directory<F, R>(path: &Path, open: F) -> Result<(), Option<String>>
where
    F: FnOnce(String) -> R,
    R: Future<Output = Result<(), String>>,
{
    // Recheck at activation: a directory may have disappeared since the sheet opened.
    if !path.is_absolute() || !path.is_dir() {
        return Err(None);
    }
    open(path.to_str().ok_or(None)?.to_owned())
        .await
        .map_err(Some)
}

#[cfg(test)]
mod tests;
