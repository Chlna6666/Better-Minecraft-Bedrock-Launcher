use anyhow::{Context as _, Result};

use super::compatibility::{Requirements, Version};
use crate::core::minecraft::game_package::GamePackageSource;
use crate::core::minecraft::remote_versions::{self, RemoteMinecraftVersion};

pub(crate) async fn resolve_target(
    requirements: Requirements,
) -> Result<(RemoteMinecraftVersion, Version)> {
    let catalog = remote_versions::load(false).await?;
    let executable_here = |remote: &RemoteMinecraftVersion| {
        #[cfg(windows)]
        {
            use crate::core::minecraft::package_architecture::{compatibility, Compatibility};
            matches!(compatibility(remote.architecture), Compatibility::Native | Compatibility::Emulated)
        }
        #[cfg(not(windows))]
        {
            let _ = remote;
            true
        }
    };
    if let Some(target) = select_target(&catalog, requirements, executable_here) {
        return Ok(target);
    }
    select_target(&remote_versions::load(true).await?, requirements, executable_here)
        .context(t!("Import.download_unavailable").to_string())
}

fn select_target(
    catalog: &[RemoteMinecraftVersion],
    requirements: Requirements,
    executable_here: impl Fn(&RemoteMinecraftVersion) -> bool,
) -> Option<(RemoteMinecraftVersion, Version)> {
    let target = requirements.target_version()?;
    catalog
        .iter()
        .filter_map(|remote| {
            if !remote.meta_present || matches!(remote.archival_status, Some(0 | 1))
                || !executable_here(remote)
            {
                return None;
            }
            let source = GamePackageSource::catalog(&remote.package_id, remote.is_gdk).ok()?;
            // The public release label can omit the build: 26.65 ships as 1.26.6501.0.
            let packaged_version = source
                .gdk_version()
                .and_then(|version| Version::installed(&version, ""));
            let version = packaged_version.or_else(|| Version::installed(&remote.version, ""))?;
            let matches_last_release = packaged_version.is_none()
                && requirements.last_opened.is_some_and(|last| {
                    version.matches_release_without_build(last)
                        && requirements.match_priority(Some(last)) == Some(0)
                });
            // A pack may require a newer game than the world was last opened with.
            let priority = requirements
                .match_priority(Some(version))
                .or_else(|| matches_last_release.then_some(0))
                .or_else(|| version.matches_minimum(target).then_some(2))?;
            Some((priority, remote, version))
        })
        .min_by_key(|(priority, remote, version)| {
            (
                *priority,
                requirements.order_key(Some(*version), false, remote.version_type != 0),
            )
        })
        .map(|(_, remote, version)| (remote.clone(), version))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefers_the_saved_build_even_when_the_catalog_label_omits_it() {
        let gdk = |version: &str, package_version: &str| RemoteMinecraftVersion {
            date: None,
            package_version: None,
            version: version.to_owned(),
            package_id: format!("https://example.com/Minecraft_{package_version}_x64.msixvc"),
            version_type: 0,
            version_type_str: "Release".to_owned(),
            build_type: "GDK".to_owned(),
            archival_status: Some(3),
            meta_present: true,
            md5: None,
            is_gdk: true,
            architecture: crate::core::minecraft::package_architecture::PackageArchitecture::X64,
        };
        let catalog = [gdk("26.60", "1.26.6005.0"), gdk("26.65", "1.26.6501.0")];
        let requirements = Requirements {
            last_opened: Version::installed("1.26.65.1", ""),
            minimum_client: Version::installed("1.26.60", ""),
            ..Requirements::default()
        };
        assert_eq!(
            select_target(&catalog, requirements, |_| true)
                .map(|(entry, _)| entry.version)
                .as_deref(),
            Some("26.65")
        );
        assert_eq!(
            select_target(&catalog[..1], requirements, |_| true)
                .map(|(entry, _)| entry.version)
                .as_deref(),
            Some("26.60")
        );
        assert!(select_target(&catalog, requirements, |_| false).is_none());
    }
}
