#[cfg(target_os = "windows")]
mod windows;
#[cfg(target_os = "linux")]
mod linux;

#[cfg(target_os = "windows")]
pub use windows::*;
#[cfg(target_os = "linux")]
pub use linux::*;

#[cfg(target_os = "windows")]
pub(crate) use windows::{resume_after_uwp_check, snapshot_changed};
#[cfg(target_os = "linux")]
pub(crate) use linux::snapshot_changed;

impl From<&crate::core::version::launch_versions::LaunchVersionEntry> for LaunchVersionDescriptor {
    fn from(version: &crate::core::version::launch_versions::LaunchVersionEntry) -> Self {
        Self {
            folder: gpui::SharedString::from(version.folder.clone()),
            name: gpui::SharedString::from(version.name.clone()),
            version: gpui::SharedString::from(version.version.clone()),
            kind: gpui::SharedString::from(version.kind.clone()),
            path: gpui::SharedString::from(version.path.clone()),
            launch_args: None,
        }
    }
}
