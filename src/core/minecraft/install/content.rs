use std::collections::BTreeSet;
use std::fs;
use std::io::ErrorKind;
use std::sync::Arc;

use crate::core::minecraft::assets::{ImportAssetsRequest, start_import_assets_task};
use crate::core::minecraft::import::compatibility::{Compatibility, Requirements, Version};
use crate::core::minecraft::paths::{
    BuildType, Edition, GamePathOptions, normalize_game_path_options, resolve_target_parent,
};
use crate::core::version::{api, launch_versions::LaunchVersionEntry};
use crate::tasks::runtime::blocking;
use crate::utils::file_ops::bmcbl_subdir;

#[derive(Clone, Debug)]
pub(crate) struct ContentImport {
    pub(crate) files: Arc<[String]>,
    pub(crate) requirements: Requirements,
    pub(crate) expected_version: Version,
}

impl ContentImport {
    pub(super) async fn reserve_folder(preferred_name: String) -> Result<String, String> {
        blocking::run_io(move || {
            let root = bmcbl_subdir("versions");
            fs::create_dir_all(&root)?;
            for suffix in 1_u64.. {
                let folder = if suffix == 1 {
                    preferred_name.clone()
                } else {
                    format!("{preferred_name} ({suffix})")
                };
                match fs::create_dir(root.join(&folder)) {
                    Ok(()) => return Ok(folder),
                    Err(error) if error.kind() == ErrorKind::AlreadyExists => continue,
                    Err(error) => return Err(error),
                }
            }
            unreachable!("instance folder suffix exhausted")
        })
        .await?
        .map_err(|error| error.to_string())
    }

    pub(super) async fn installed_version(
        &self,
        folder: &str,
    ) -> Result<LaunchVersionEntry, String> {
        let path = bmcbl_subdir("versions").join(folder);
        let entries = api::list_changed(&BTreeSet::from([path]))
            .await
            .map_err(|error| error.to_string())?;
        entries
            .into_iter()
            .find(|entry| {
                Version::installed(&entry.version, &entry.manifest_version).is_some_and(|actual| {
                    actual.matches_minimum(self.expected_version)
                        && self.requirements.assess(Some(actual)) != Compatibility::BelowMinimum
                })
            })
            .ok_or_else(|| t!("Import.download_target_not_found").to_string())
    }

    pub(super) async fn start(&self, version: &LaunchVersionEntry) -> Result<String, String> {
        let build_type = if version.kind.eq_ignore_ascii_case("gdk") {
            BuildType::Gdk
        } else {
            BuildType::Uwp
        };
        let edition = if version.name.contains("Preview") || version.name.contains("Beta") {
            Edition::Preview
        } else {
            Edition::Release
        };
        let options = GamePathOptions {
            build_type,
            edition,
            version_name: version.folder.to_string(),
            enable_isolation: false,
            user_id: None,
            allow_shared_fallback: false,
        };
        let options = blocking::run_io(move || {
            let mut options = normalize_game_path_options(&options);
            // A fresh GDK install may not have a signed-in user's directory yet.
            options.allow_shared_fallback = build_type == BuildType::Gdk
                && resolve_target_parent(&options, "minecraftWorlds", false).is_none();
            options
        })
        .await?;
        start_import_assets_task(
            ImportAssetsRequest {
                build_type,
                edition,
                version_name: options.version_name,
                enable_isolation: options.enable_isolation,
                user_id: None,
                file_paths: self.files.to_vec(),
                overwrite: false,
                allow_shared_fallback: options.allow_shared_fallback,
            },
            t!("Import.content_task_title_plain").to_string(),
        )
    }
}
