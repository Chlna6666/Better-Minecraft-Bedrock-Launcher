use super::{InstallSnapshot, PackageId, is_loader_component};
use crate::core::levilamina::{
    planner::{PackageDisposition, ResolvedPackage, role_clash},
    updates::ModUpdate,
};

impl InstallSnapshot {
    pub(in crate::core::levilamina) fn matches_updates(&self, selected: &[ModUpdate]) -> bool {
        selected.iter().all(|update| {
            let installed = &update.installed;
            self.packages.iter().any(|package| {
                package.id.path.eq_ignore_ascii_case(&installed.package_id)
                    && package.id.variant == installed.variant
                    && package.version == installed.version
            }) && (update.variant == installed.variant
                || (self.lock.packages.iter().any(|package| {
                    package
                        .package_id
                        .eq_ignore_ascii_case(&installed.package_id)
                        && package.variant == installed.variant
                        && package.manifest_format == installed.manifest_format
                        && package.manifest_label == installed.manifest_label
                }) && !self.lock.packages.iter().any(|package| {
                    package
                        .package_id
                        .eq_ignore_ascii_case(&installed.package_id)
                        && package.variant == update.variant
                })))
        })
    }

    pub(in crate::core::levilamina) fn validate_update_plan(
        &self,
        plan: &[ResolvedPackage],
        selected: &[ModUpdate],
    ) -> Result<(), String> {
        for update in selected {
            if !plan.iter().any(|candidate| {
                candidate
                    .id
                    .path
                    .eq_ignore_ascii_case(&update.installed.package_id)
                    && candidate.id.variant == update.variant
                    && candidate.variant.label == update.variant
                    && candidate.manifest.version == update.version
                    && candidate.manifest.format_version == update.format
                    && candidate.disposition == PackageDisposition::Install
            }) {
                return Err(t!("LeviLaminaUpdates.stale").to_string());
            }
        }
        for package in &self.lock.packages {
            if !package.explicit
                || is_loader_component(&package.package_id)
                || selected.iter().any(|update| {
                    update
                        .installed
                        .package_id
                        .eq_ignore_ascii_case(&package.package_id)
                        && update.installed.variant == package.variant
                })
            {
                continue;
            }
            if plan.iter().any(|candidate| {
                candidate.disposition == PackageDisposition::Install
                    && candidate.id.path.eq_ignore_ascii_case(&package.package_id)
                    && ((candidate.id.variant == package.variant
                        && candidate.manifest.version != package.version)
                        || role_clash(
                            &PackageId {
                                path: package.package_id.clone(),
                                variant: package.variant.clone(),
                            },
                            package.manifest_format.unwrap_or(0),
                            &candidate.id,
                            candidate.manifest.format_version,
                        ))
            }) {
                return Err(t!(
                    "LeviLaminaUpdates.requires_selection",
                    name = &package.package_id
                )
                .to_string());
            }
        }
        Ok(())
    }
}
