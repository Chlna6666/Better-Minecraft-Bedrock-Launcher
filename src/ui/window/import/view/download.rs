use gpui::{Context, IntoElement, ParentElement, SharedString, Styled, div, px};

use super::{ImportPresentation, ImportWindowView, StatusKind, compatibility};
use crate::core::minecraft::import::{compatibility::Version, download};
use crate::core::minecraft::install::ContentImport;
use crate::core::minecraft::remote_versions::RemoteMinecraftVersion;
use crate::ui::components::toast;
use crate::ui::hooks::local_versions::LocalVersionsSnapshot;
use crate::ui::theme::ThemeColors;
use crate::ui::views::download::{open_content_install, state::ImportAfterInstall};

impl ImportWindowView {
    pub(super) fn needs_download(&self, versions: &LocalVersionsSnapshot) -> bool {
        !cfg!(target_os = "android")
            && !self.target.lock_version
            && (!versions.loading || versions.loaded)
            && !self.has_invalid_or_failed_preview()
            && self.requirements.target_version().is_some()
            && !versions.versions.iter().any(|instance| {
                self.requirements
                    .matches_preferred(compatibility::game_version(instance))
            })
    }

    pub(super) fn suggested_download(
        &self,
        versions: &LocalVersionsSnapshot,
    ) -> Option<&(RemoteMinecraftVersion, Version)> {
        if !self.needs_download(versions) {
            return None;
        }
        let target = self.download_target.as_ref()?.as_ref().ok()?;
        // A catalog fallback can already be available as a local import target.
        (!versions
            .versions
            .iter()
            .any(|instance| compatibility::game_version(instance) == Some(target.1)))
        .then_some(target)
    }

    pub(super) fn resolve_download(&mut self, cx: &mut Context<Self>) {
        if self.download_lookup.is_some() || self.download_target.is_some() {
            return;
        }

        let resolve =
            gpui_tokio::Tokio::spawn_result(cx, download::resolve_target(self.requirements));
        self.download_lookup = Some(cx.spawn(async move |view, cx| {
            let target = resolve
                .await
                .map_err(|error| SharedString::from(error.to_string()));
            let _ = view.update(cx, |this, cx| {
                this.download_lookup = None;
                this.download_target = Some(target);
                this.sync_selected_folder(cx);
                cx.notify();
            });
        }));
    }

    pub(super) fn start_download(&mut self, launch: bool, cx: &mut Context<Self>) {
        if self.is_importing || self.has_invalid_or_failed_preview() {
            return;
        }
        let versions = super::snapshot(cx);
        let Some((remote, expected_version)) = self.suggested_download(&versions).cloned() else {
            return;
        };
        let files = self
            .file_paths
            .iter()
            .map(|path| path.display().to_string())
            .collect();
        self.status = None;
        let result = open_content_install(
            remote,
            ImportAfterInstall {
                content: ContentImport {
                    files,
                    requirements: self.requirements,
                    expected_version,
                },
                launch,
            },
            cx,
        );
        match result {
            Ok(()) if self.presentation == ImportPresentation::Overlay => {
                crate::ui::state::import::clear_import_overlay(cx);
            }
            Ok(()) => {}
            Err(error) => {
                let message = t!("Import.download_failed", error = &error.to_string());
                self.status = Some((StatusKind::Error, message.clone()));
                toast::error(cx, message);
            }
        }
        cx.notify();
    }
}

pub(super) fn render(
    view: &ImportWindowView,
    versions: &LocalVersionsSnapshot,
    colors: &ThemeColors,
) -> impl IntoElement {
    let suggestion = if let Some((_, version)) = view.suggested_download(versions) {
        Some(t!(
            "Import.download_suggestion",
            version = &version.to_string()
        ))
    } else if view.download_lookup.is_some() {
        Some(t!("Import.download_resolving"))
    } else {
        view.download_target
            .as_ref()
            .and_then(|result| result.as_ref().err())
            .cloned()
    };

    div()
        .flex()
        .flex_col()
        .gap(px(8.))
        .children(suggestion.map(|message| {
            div()
                .text_size(px(12.))
                .text_color(colors.text_secondary)
                .child(message)
        }))
}
