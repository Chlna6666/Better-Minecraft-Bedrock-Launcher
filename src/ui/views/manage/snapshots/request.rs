use std::path::Path;

use crate::core::minecraft::paths::{
    BuildType, GameDataRoot, GameTargetDir, com_mojang_dir, user_com_mojang_dir,
};

use super::*;

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub(in crate::ui::views::manage) enum Key {
    Config {
        instance: SharedString,
        folder: SharedString,
    },
    Mods(SharedString),
    Game {
        root: GameDataRoot,
        kind: Kind,
        user: Option<SharedString>,
        locale: SharedString,
    },
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(in crate::ui::views::manage) enum Kind {
    Config,
    Mod,
    ResourcePack,
    BehaviorPack,
    SkinPack,
    Cape,
    World,
    WorldSizes,
    Screenshot,
    Server,
    Users,
}

impl Kind {
    pub(in crate::ui::views::manage) fn for_tab(
        tab: ManageTab,
        subtype: ManagePackSubtype,
    ) -> Option<Self> {
        Some(match tab {
            ManageTab::Mod => Self::Mod,
            ManageTab::ResourcePack => match subtype {
                ManagePackSubtype::Resource => Self::ResourcePack,
                ManagePackSubtype::Behavior => Self::BehaviorPack,
            },
            ManageTab::SkinPack => Self::SkinPack,
            ManageTab::Cape => Self::Cape,
            ManageTab::Map => Self::World,
            ManageTab::Screenshot => Self::Screenshot,
            ManageTab::Server => Self::Server,
            ManageTab::Overview | ManageTab::Statistics | ManageTab::VersionSettings => {
                return None;
            }
        })
    }

    pub(in crate::ui::views::manage) fn tracks_asset_paths(self) -> bool {
        !matches!(self, Self::Config)
    }

    pub(in crate::ui::views::manage) fn uses_gdk_user(self) -> bool {
        matches!(
            self,
            Self::World
                | Self::WorldSizes
                | Self::Screenshot
                | Self::Server
                | Self::ResourcePack
                | Self::BehaviorPack
                | Self::SkinPack
                | Self::Cape
        )
    }
}

impl Key {
    pub(in crate::ui::views::manage) fn config(
        version: &super::super::state::ManagedVersionEntry,
    ) -> Self {
        Self::Config {
            instance: version.path.clone(),
            folder: version.folder.clone(),
        }
    }

    pub(in crate::ui::views::manage) fn game(
        root: &GameDataRoot,
        kind: Kind,
        user: Option<&SharedString>,
        locale: &SharedString,
    ) -> Self {
        Self::Game {
            root: root.clone(),
            kind,
            user: (root.build_type == BuildType::Gdk && kind.uses_gdk_user())
                .then(|| user.cloned())
                .flatten(),
            locale: if matches!(
                kind,
                Kind::ResourcePack | Kind::BehaviorPack | Kind::SkinPack | Kind::Cape
            ) {
                locale.clone()
            } else {
                SharedString::default()
            },
        }
    }

    pub(in crate::ui::views::manage) fn kind(&self) -> Kind {
        match self {
            Self::Config { .. } => Kind::Config,
            Self::Mods(_) => Kind::Mod,
            Self::Game { kind, .. } => *kind,
        }
    }

    pub(in crate::ui::views::manage) fn root(&self) -> &Path {
        match self {
            Self::Config { instance: path, .. } | Self::Mods(path) => Path::new(path.as_ref()),
            Self::Game { root, .. } => &root.path,
        }
    }

    pub(in crate::ui::views::manage) fn contains_path(&self, path: &Path) -> bool {
        let Self::Game {
            root, kind, user, ..
        } = self
        else {
            return path.starts_with(self.root());
        };
        let target = match kind {
            Kind::ResourcePack => GameTargetDir::ResourcePacks,
            Kind::BehaviorPack => GameTargetDir::BehaviorPacks,
            Kind::SkinPack => GameTargetDir::SkinPacks,
            Kind::Cape => GameTargetDir::Capes,
            Kind::World | Kind::WorldSizes => GameTargetDir::MinecraftWorlds,
            Kind::Screenshot => GameTargetDir::Screenshots,
            Kind::Server => GameTargetDir::MinecraftPe,
            Kind::Users => return path.starts_with(root.path.join("Users")),
            Kind::Config | Kind::Mod => return false,
        };
        match root.build_type {
            BuildType::Uwp => path.starts_with(com_mojang_dir(&root.path).join(target.name())),
            BuildType::Gdk => {
                if let Some(user) = user {
                    return path
                        .starts_with(user_com_mojang_dir(&root.path, user).join(target.name()))
                        || (target.should_include_shared()
                            && path.starts_with(
                                user_com_mojang_dir(&root.path, "Shared").join(target.name()),
                            ));
                }
                let users = root.path.join("Users");
                let Ok(relative) = path.strip_prefix(users) else {
                    return false;
                };
                relative.iter().next().is_some_and(|user| {
                    path.starts_with(
                        root.path
                            .join("Users")
                            .join(user)
                            .join("games")
                            .join("com.mojang")
                            .join(target.name()),
                    )
                })
            }
        }
    }

    /// A lexical relative path in a target directory, including deleted files.
    /// Unlike a directory scan this does no filesystem I/O on the UI thread.
    fn relative_target<'a>(&self, path: &'a Path, target: GameTargetDir) -> Option<&'a Path> {
        let Self::Game { root, user, .. } = self else {
            return None;
        };
        let base = match root.build_type {
            BuildType::Uwp => com_mojang_dir(&root.path),
            BuildType::Gdk => match user {
                Some(user) => user_com_mojang_dir(&root.path, user),
                None => return None,
            },
        };
        path.strip_prefix(base.join(target.name())).ok()
    }

    pub(in crate::ui::views::manage) fn requires_rescan(&self) -> bool {
        // The Mod snapshot also carries the registration scope revision.
        // Refresh its small manifest list and stamp together.
        matches!(self.kind(), Kind::Screenshot | Kind::Server | Kind::Mod)
    }

    pub(in crate::ui::views::manage) fn matches_change(&self, path: &Path) -> bool {
        match self {
            Self::Game {
                kind: Kind::Screenshot,
                ..
            } => {
                let Some(relative) = self.relative_target(path, GameTargetDir::Screenshots) else {
                    return false;
                };
                let depth = relative.components().count();
                // The scanner admits photos directly in Screenshots or one
                // directory below it. An extensionless first-level path
                // denotes a directory event; callers can announce the root for
                // deleted directories with a dotted name.
                depth == 0
                    || (depth == 1 && relative.extension().is_none())
                    || (depth <= 2
                        && relative
                            .extension()
                            .and_then(|ext| ext.to_str())
                            .is_some_and(|ext| {
                                ["png", "jpeg", "jpg", "json", "mc"]
                                    .iter()
                                    .any(|allowed| ext.eq_ignore_ascii_case(allowed))
                            }))
            }
            Self::Game {
                kind: Kind::Server, ..
            } => self
                .relative_target(path, GameTargetDir::MinecraftPe)
                .is_some_and(|relative| relative == Path::new("external_servers.txt")),
            Self::Game {
                kind: Kind::Users, ..
            } => self.contains_path(path),
            Self::Game { kind, .. } => {
                matches!(
                    kind,
                    Kind::ResourcePack
                        | Kind::BehaviorPack
                        | Kind::SkinPack
                        | Kind::Cape
                        | Kind::World
                        | Kind::WorldSizes
                ) && self.contains_path(path)
            }
            Self::Mods(instance) => {
                let instance = Path::new(instance.as_ref());
                path == instance.join(".bmcbl-levilamina-lock.json")
                    || path.parent().is_some_and(|parent| {
                        parent == instance.join("mods")
                            || parent == instance.join("BLoader").join("mods")
                    })
            }
            _ => false,
        }
    }

    pub(super) async fn scan(&self) -> Result<Snapshot, String> {
        if let Self::Config { folder, .. } = self {
            return Ok(Snapshot::Config(Arc::new(
                data::load_version_config(folder).await?,
            )));
        }
        let Self::Game {
            root,
            kind,
            user,
            locale,
        } = self
        else {
            let (entries, revision) = data::scan_mod_assets(self.root()).await?;
            return Ok(Snapshot::Mods(entries.into(), revision));
        };
        let (tab, subtype) = match kind {
            Kind::ResourcePack => (ManageTab::ResourcePack, ManagePackSubtype::Resource),
            Kind::BehaviorPack => (ManageTab::ResourcePack, ManagePackSubtype::Behavior),
            Kind::SkinPack => (ManageTab::SkinPack, ManagePackSubtype::Resource),
            Kind::Cape => (ManageTab::Cape, ManagePackSubtype::Resource),
            Kind::World | Kind::WorldSizes => {
                return Ok(Snapshot::Assets(
                    data::scan_worlds(root.clone(), user.clone(), *kind == Kind::WorldSizes)
                        .await?
                        .into(),
                ));
            }
            Kind::Screenshot => {
                return Ok(Snapshot::Screenshots(
                    data::scan_screenshots(root.clone(), user.clone())
                        .await?
                        .into(),
                ));
            }
            Kind::Server => {
                let (entries, revision) =
                    data::scan_servers_snapshot(root.clone(), user.clone()).await?;
                return Ok(Snapshot::Servers(entries.into(), revision));
            }
            Kind::Users => return Ok(Snapshot::Users(data::load_gdk_users(root).await?.into())),
            Kind::Config | Kind::Mod => unreachable!("instance scoped snapshot"),
        };
        Ok(Snapshot::Assets(
            data::scan_assets(root.clone(), tab, subtype, locale, user.clone())
                .await?
                .into(),
        ))
    }
}
