use std::{
    collections::{BTreeMap, HashMap},
    path::PathBuf,
    sync::Arc,
};

use futures::{StreamExt, stream::FuturesUnordered};
use tokio::sync::watch;

use super::{LeviLaminaModEntry, PackageRegistration, dependencies_support_loader, lip, registry};

const MAX_CONCURRENT_LOOKUPS: usize = 8;

#[derive(Clone)]
pub(crate) struct ModUpdate {
    pub name: String,
    pub installed: PackageRegistration,
    pub version: String,
    pub variant: String,
    pub(super) format: u32,
    pub release_url: Option<String>,
}

#[derive(Clone, Default)]
pub(crate) struct CheckProgress {
    pub checked: usize,
    pub items: Arc<[CheckItem]>,
}

#[derive(Clone)]
pub(crate) struct CheckItem {
    pub id: Arc<str>,
    pub state: CheckState,
}

#[derive(Clone, Copy)]
pub(crate) enum CheckState {
    Queued,
    Checking,
    Finished,
    Failed,
}

#[derive(Default)]
pub(crate) struct UpdateReport {
    pub loader_version: String,
    pub checked: usize,
    pub updates: Vec<ModUpdate>,
    pub unavailable: Vec<String>,
    pub failures: Vec<(String, String)>,
}

pub(crate) async fn check(
    directory: PathBuf,
    progress: watch::Sender<CheckProgress>,
) -> Result<UpdateReport, String> {
    let registrations = super::registrations(directory.clone()).await?;
    let mut installed: BTreeMap<String, Vec<PackageRegistration>> = BTreeMap::new();
    for package in registrations {
        if !package.loader_component {
            installed
                .entry(package.package_id.to_ascii_lowercase())
                .or_default()
                .push(package);
        }
    }
    installed.retain(|_, packages| packages.iter().any(|package| package.explicit));
    if installed.is_empty() {
        return Ok(UpdateReport::default());
    }
    let loader_version = super::inspect_installation(directory)
        .await?
        .loader_version
        .ok_or_else(|| t!("LeviLaminaUpdates.loader_missing").to_string())?;
    let mut report = UpdateReport {
        loader_version,
        ..Default::default()
    };
    query_projects(installed, &mut report, &progress).await;
    report.updates.sort_by(|a, b| {
        a.name
            .to_lowercase()
            .cmp(&b.name.to_lowercase())
            .then_with(|| a.installed.package_id.cmp(&b.installed.package_id))
            .then_with(|| a.installed.variant.cmp(&b.installed.variant))
    });
    report.unavailable.sort();
    report.failures.sort();
    Ok(report)
}

async fn query_projects(
    installed: BTreeMap<String, Vec<PackageRegistration>>,
    report: &mut UpdateReport,
    progress: &watch::Sender<CheckProgress>,
) {
    let mut status = CheckProgress {
        checked: 0,
        items: installed
            .values()
            .flatten()
            .filter(|package| package.explicit)
            .map(|package| CheckItem {
                id: Arc::from(package_name(package)),
                state: CheckState::Queued,
            })
            .collect(),
    };
    let mut pending = installed.into_values();
    let mut next_row = 0;
    let mut requests = FuturesUnordered::new();
    loop {
        while requests.len() < MAX_CONCURRENT_LOOKUPS
            && let Some(packages) = pending.next()
        {
            let count = packages.iter().filter(|package| package.explicit).count();
            let rows = next_row..next_row + count;
            next_row = rows.end;
            for item in &mut Arc::make_mut(&mut status.items)[rows.clone()] {
                item.state = CheckState::Checking;
            }
            requests.push(async move {
                let detail = registry::update_detail(&packages[0].package_id).await;
                (rows, packages, detail)
            });
        }
        progress.send_replace(status.clone());
        let Some((rows, packages, detail)) = requests.next().await else {
            break;
        };
        status.checked += rows.len();
        for item in &mut Arc::make_mut(&mut status.items)[rows] {
            item.state = if detail.is_err() {
                CheckState::Failed
            } else {
                CheckState::Finished
            };
        }
        for package in packages.iter().filter(|package| package.explicit) {
            match &detail {
                Ok(Some((entry, notes))) if lip::parse_version(&package.version).is_some() => {
                    if let Some(update) =
                        latest(package, &packages, entry, notes, &report.loader_version)
                    {
                        report.updates.push(update);
                    }
                }
                Ok(_) => report.unavailable.push(package_name(package)),
                Err(error) => report.failures.push((package_name(package), error.clone())),
            }
        }
    }
    report.checked = status.checked;
}

fn package_name(package: &PackageRegistration) -> String {
    lip::PackageId {
        path: package.package_id.clone(),
        variant: package.variant.clone(),
    }
    .display()
}

fn latest(
    installed: &PackageRegistration,
    registrations: &[PackageRegistration],
    entry: &LeviLaminaModEntry,
    notes: &HashMap<String, String>,
    loader_version: &str,
) -> Option<ModUpdate> {
    let current = lip::parse_version(&installed.version)?;
    for version in &entry.client_versions {
        let Ok(target) = semver::Version::parse(version) else {
            continue;
        };
        if target.cmp_precedence(&current).is_le()
            || (current.pre.is_empty() && !target.pre.is_empty())
        {
            continue;
        }
        let Some(&format) = entry.release_formats.get(version) else {
            continue;
        };
        let Some(label) = update_variant(installed, registrations, format) else {
            continue;
        };
        if entry.client_variants.get(version).is_some_and(|variants| {
            variants.iter().any(|variant| {
                variant.label == label
                    && dependencies_support_loader(&variant.dependencies, loader_version)
            })
        }) {
            return Some(ModUpdate {
                name: if entry.name.is_empty() {
                    package_name(installed)
                } else {
                    entry.name.clone()
                },
                installed: installed.clone(),
                version: version.clone(),
                variant: label.to_owned(),
                format,
                release_url: notes.get(version).cloned(),
            });
        }
    }
    None
}

fn update_variant<'a>(
    installed: &'a PackageRegistration,
    registrations: &[PackageRegistration],
    format: u32,
) -> Option<&'a str> {
    match (installed.manifest_format, format) {
        (Some(3), 4) if installed.manifest_label.as_ref() == Some(&installed.variant) => {
            let target = lip::legacy_role(&installed.variant)?;
            (!registrations
                .iter()
                .any(|package| package.variant == target))
            .then_some(target)
        }
        (Some(4), 3) => None,
        (_, 3 | 4) => Some(&installed.variant),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::levilamina::ClientVariant;

    fn registered(variant: &str, format: u32) -> PackageRegistration {
        PackageRegistration {
            package_id: "github.com/Test/Mod".into(),
            variant: variant.into(),
            version: "1.0.0".into(),
            explicit: true,
            enabled: false,
            loader_component: false,
            manifest_format: Some(format),
            manifest_label: Some(variant.into()),
        }
    }

    #[test]
    fn chooses_only_a_newer_stable_release_for_the_installed_variant_and_loader() {
        let installed = registered("", 4);
        let releases = [
            ("4.0.0", "", ">=27.0.0"),
            ("3.0.0-beta.1", "", "*"),
            ("2.0.0", "other", "*"),
            ("1.1.0", "", "26.60.*"),
            ("1.0.0+build.1", "", "*"),
        ];
        let mut entry = LeviLaminaModEntry::default();
        for (version, label, range) in releases {
            entry.client_versions.push(version.into());
            entry.release_formats.insert(version.into(), 4);
            entry.client_variants.insert(
                version.into(),
                vec![ClientVariant {
                    label: label.into(),
                    dependencies: HashMap::from([(
                        "github.com/LiteLDev/LeviLamina".into(),
                        range.into(),
                    )]),
                }],
            );
        }
        let notes = HashMap::from([(
            "1.1.0".into(),
            "https://github.com/Test/Mod/releases/tag/v1.1.0".into(),
        )]);
        let update =
            latest(&installed, &[], &entry, &notes, "26.60.16").expect("compatible update");
        assert_eq!(update.version, "1.1.0");
        assert_eq!(update.release_url.as_ref(), notes.get("1.1.0"));
        assert!(latest(&installed, &[], &entry, &notes, "26.20.0").is_none());
    }

    #[test]
    fn v3_client_only_migrates_to_an_unoccupied_v4_variant() {
        let legacy = registered("client", 3);
        let modern = registered("client", 4);
        assert_eq!(update_variant(&legacy, &[], 4), Some(""));
        assert_eq!(update_variant(&modern, &[], 4), Some("client"));
        assert!(update_variant(&legacy, &[registered("", 4)], 4).is_none());
    }
}
