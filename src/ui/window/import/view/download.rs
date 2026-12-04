use gpui::prelude::FluentBuilder as _;
use gpui::{Context, InteractiveElement, IntoElement, MouseButton, ParentElement, Styled, div, px};

use super::{ImportPresentation, ImportWindowView, StatusKind, compatibility};
use crate::core::minecraft::import::{compatibility::Version, download};
use crate::core::minecraft::install::ContentImport;
use crate::ui::components::toast;
use crate::ui::hooks::local_versions::LocalVersionsSnapshot;
use crate::ui::theme::ThemeColors;
use crate::ui::views::download::{open_content_install, state::ImportAfterInstall};

impl ImportWindowView {
    pub(super) fn suggested_download(&self, versions: &LocalVersionsSnapshot) -> Option<Version> {
        if self.is_inspecting
            || self.target.lock_version
            || versions.loading
            || self.preview().is_none()
            || versions.versions.iter().any(|version| {
                self.requirements
                    .match_priority(compatibility::game_version(version))
                    .is_some()
            })
        {
            return None;
        }
        self.requirements.target_version()
    }

    pub(super) fn start_download(&mut self, launch: bool, cx: &mut Context<Self>) {
        if self.finding_download || self.is_importing || self.has_invalid_or_failed_preview() {
            return;
        }
        let requirements = self.requirements;
        let files = self
            .file_paths
            .iter()
            .map(|path| path.display().to_string())
            .collect();
        self.finding_download = true;
        self.status = None;
        let resolve = gpui_tokio::Tokio::spawn_result(cx, download::resolve_target(requirements));
        cx.spawn(async move |view, cx| {
            let target = resolve.await;
            view.update(cx, |this, cx| {
                this.finding_download = false;
                let result = target.and_then(|(remote, expected_version)| {
                    open_content_install(
                        remote,
                        ImportAfterInstall {
                            content: ContentImport {
                                files,
                                requirements,
                                expected_version,
                            },
                            launch,
                        },
                        cx,
                    )
                });
                match result {
                    Ok(()) if this.presentation == ImportPresentation::Overlay => {
                        crate::ui::state::import::clear_import_overlay(cx);
                    }
                    Ok(()) => {}
                    Err(error) => {
                        let message = t!("Import.download_failed", error = &error.to_string());
                        this.status = Some((StatusKind::Error, message.clone()));
                        toast::error(cx, message);
                    }
                }
                cx.notify();
            })?;
            Ok::<(), anyhow::Error>(())
        })
        .detach();
        cx.notify();
    }
}

pub(super) fn render(
    view: &ImportWindowView,
    version: Option<Version>,
    colors: &ThemeColors,
    cx: &Context<ImportWindowView>,
) -> impl IntoElement {
    let enabled =
        !view.finding_download && !view.is_importing && !view.has_invalid_or_failed_preview();
    let handle = cx.entity().downgrade();
    let label = if view.finding_download {
        t!("Import.download_resolving")
    } else {
        t!("Import.download_action")
    };
    let suggestion =
        version.map(|version| t!("Import.download_suggestion", version = &version.to_string()));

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
        .when(view.selected_folder.is_some(), |section| {
            section.child(
                div()
                    .px(px(12.))
                    .py(px(8.))
                    .rounded(px(8.))
                    .bg(colors.surface_hover)
                    .text_size(px(12.))
                    .text_color(if enabled {
                        colors.text_primary
                    } else {
                        colors.text_muted
                    })
                    .child(label)
                    .when(enabled, |button| {
                        button
                            .cursor_pointer()
                            .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                let _ =
                                    handle.update(cx, |view, cx| view.start_download(false, cx));
                            })
                    }),
            )
        })
}
