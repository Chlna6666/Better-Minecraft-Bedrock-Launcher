//! Import a local package without installing or running it during inspection.
use crate::plugins::{manifest, runtime};
use crate::ui::components::{button, icon::themed_icon, modal, plugin_icon, plugin_install, toast};
use crate::ui::state::import::ImportOverlayState;
use crate::ui::theme::ThemeColors;
use gpui::*;
use std::{path::PathBuf, rc::Rc};

pub(crate) struct Review {
    path: PathBuf,
    manifest: manifest::PluginManifest,
    digest: String,
}

pub(crate) struct Sheet {
    pub(crate) owner: u64,
    pub(crate) review: Entity<Review>,
    pub(crate) dismiss: modal::DismissHandle,
}

pub(crate) fn button(colors: &ThemeColors, id: &'static str) -> Stateful<Div> {
    button::command(colors, id, false)
        .debug_selector(|| id.to_owned())
        .child(themed_icon(
            lucide_gpui::icon!(file_up),
            16.,
            colors.text_secondary,
        ))
        .child(t!("PluginSettings.import_local"))
        .on_click(|event, window, cx| {
            if event.standard_click() {
                pick(window, cx);
            }
        })
}

pub(crate) fn pick(window: &Window, cx: &mut App) {
    if cx
        .global::<ImportOverlayState>()
        .entity_in(window.window_handle().window_id().as_u64())
        .is_some()
    {
        return;
    }
    let Some(selection) = crate::utils::file_picker::prompt_for_file_path(
        window,
        "BMCBL Plugin",
        &[manifest::PLUGIN_PACKAGE_EXTENSION],
    ) else {
        return;
    };
    let handle = window.window_handle();
    cx.spawn(async move |cx| {
        let Some(path) = selection.await else { return };
        let result = crate::tasks::runtime::blocking::run_io(move || {
            let (manifest, digest) = manifest::inspect_local_package(&path)?;
            Ok::<_, anyhow::Error>(Review {
                path,
                manifest,
                digest,
            })
        })
        .await
        .map_err(anyhow::Error::msg)
        .and_then(std::convert::identity);
        let _ = handle.update(cx, |_, window, cx| match result {
            Ok(review) => open(review, window, cx),
            Err(error) => {
                toast::error(
                    cx,
                    format!("{}: {error:#}", t!("PluginSettings.import_failed")).into(),
                );
            }
        });
    })
    .detach();
}

fn open(review: Review, window: &Window, cx: &mut App) {
    let state = cx.global::<ImportOverlayState>();
    if state.plugin.is_some() || state.active.is_some() || state.version.is_some() {
        return;
    }
    let owner = window.window_handle().window_id().as_u64();
    let review = cx.new(|_| review);
    cx.update_global(|state: &mut ImportOverlayState, _| {
        state.plugin = Some(Sheet {
            owner,
            review,
            dismiss: modal::DismissHandle::new(),
        });
    });
}

fn take(id: EntityId, cx: &mut App) -> Option<Entity<Review>> {
    if cx
        .global::<ImportOverlayState>()
        .plugin
        .as_ref()?
        .review
        .entity_id()
        != id
    {
        return None;
    }
    cx.update_global(|state: &mut ImportOverlayState, _| {
        state.plugin.take().map(|entry| entry.review)
    })
}

pub(super) fn overlay(
    colors: &ThemeColors,
    viewport: Size<Pixels>,
    sheet: &Sheet,
    cx: &App,
) -> AnyElement {
    let review = sheet.review.read(cx);
    let manifest = &review.manifest;
    let installed = runtime::plugin_manifest_snapshot(cx, &manifest.id);
    let title = if installed.is_some() {
        t!("PluginSettings.review_update")
    } else {
        t!("PluginSettings.import_local")
    };
    let action = if installed.is_some() {
        t!("DownloadPage.plugins_update")
    } else {
        t!("DownloadPage.plugins_install")
    };
    let header = plugin_install::Header {
        title,
        icon: plugin_icon::render(colors, px(42.), None),
        name: manifest.name.clone().into(),
        metadata: format!("{} · v{}", manifest.id, manifest.version).into(),
    };
    let id = sheet.review.entity_id();
    let palette = colors.system_actions();
    let cancel = sheet.dismiss.clone();
    let close = sheet.dismiss.clone();
    let body = plugin_install::permission_summary(colors, Some(manifest));
    let cancel = button::secondary_button(&palette, "local-plugin-cancel", t!("common.cancel"))
        .debug_selector(|| "local-plugin-cancel".into())
        .on_click(move |_, _, cx| cancel.dismiss(cx));
    let confirm = button::primary_button(&palette, "local-plugin-confirm", action)
        .debug_selector(|| "local-plugin-confirm".into())
        .on_click(move |event, _, cx| {
            if !event.standard_click() {
                return;
            }
            let Some(sheet) = cx.global::<ImportOverlayState>().plugin.as_ref() else {
                return;
            };
            if sheet.review.entity_id() != id || sheet.dismiss.is_closing() {
                return;
            }
            let review = sheet.review.read(cx);
            let (path, digest, dismiss) = (
                review.path.clone(),
                review.digest.clone(),
                sheet.dismiss.clone(),
            );
            dismiss.dismiss(cx);
            let task = runtime::start_reviewed_plugin_import(cx, path, digest);
            match task {
                Ok(task) => crate::ui::views::plugin::observe_task(
                    cx,
                    task,
                    t!("PluginSettings.import_success"),
                    t!("PluginSettings.import_failed"),
                    |_| (),
                ),
                Err(error) => {
                    toast::error(
                        cx,
                        format!("{}: {error}", t!("PluginSettings.import_failed")).into(),
                    );
                }
            }
        });
    let card = plugin_install::shell(colors, viewport, header, body, cancel, confirm, move |cx| {
        close.dismiss(cx)
    });
    modal::dismissible_layer(
        card,
        colors.backdrop,
        Rc::new(move |cx| {
            take(id, cx);
        }),
        modal::DismissOptions::default().with_handle(sheet.dismiss.clone()),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    struct Probe;
    impl Render for Probe {
        fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let colors = ThemeColors::new(0., None);
            div()
                .size_full()
                .children(super::super::render_import_overlay(&colors, window, cx))
        }
    }

    #[gpui::test]
    fn closing_child_window_releases_only_its_plugin_review(cx: &mut TestAppContext) {
        cx.update(|cx| {
            cx.set_global(crate::ui::state::i18n::I18n::new());
            cx.set_global(ImportOverlayState::default());
            cx.set_global(runtime::PluginRegistry::default());
            cx.on_window_closed_id(|id, cx| crate::ui::interface::release_window_overlays(id.as_u64(), cx)).detach();
        });
        let parent = cx.add_window(|_, _| Probe);
        let child = cx.add_window(|_, _| Probe);
        let sibling = cx.add_window(|_, _| Probe);
        let review = child.update(cx, |_, window, cx| {
            let path = PathBuf::from("not-installed.bmcblx");
            let manifest = manifest::PluginManifest::parse(&path, &format!(
                "schema_version=1\nid='test-review'\nname='Test Review'\nversion='1.0.0'\napi_version='{}'\nentry='plugin.wasm'",
                manifest::CURRENT_API_VERSION,
            )).unwrap();
            open(Review { path, manifest, digest: String::new() }, window, cx);
            cx.global::<ImportOverlayState>().plugin.as_ref().unwrap().review.downgrade()
        }).unwrap();
        sibling.update(cx, |_, window, _| window.remove_window()).unwrap();
        assert!(review.upgrade().is_some());
        child.update(cx, |_, window, _| window.remove_window()).unwrap();
        cx.run_until_parked();
        assert!(review.upgrade().is_none());
        parent.update(cx, |_, _, cx| assert!(cx.global::<ImportOverlayState>().plugin.is_none())).unwrap();
    }

    #[gpui::test]
    fn local_plugin_review_cancel_never_starts_install(cx: &mut TestAppContext) {
        use crate::ui::state::i18n::I18n;
        cx.update(|cx| {
            cx.set_global(I18n::new());
            cx.set_global(ImportOverlayState::default());
            cx.set_global(runtime::PluginRegistry::default());
        });
        let (probe, visual) = cx.add_window_view(|_, _| Probe);
        visual.simulate_resize(size(px(680.), px(460.)));
        let handle = visual.update(|window, cx| {
            let path = PathBuf::from("unmounted-fixture.bmcblx");
            let manifest = manifest::PluginManifest::parse(&path, &format!(
                "schema_version=1\nid='test-review'\nname='Test Review'\nversion='1.0.0'\napi_version='{}'\nentry='plugin.wasm'\ncapabilities=['ui.page']",
                manifest::CURRENT_API_VERSION,
            )).unwrap();
            open(Review {path, manifest, digest: String::new()}, window, cx);
            let state = cx.global::<ImportOverlayState>();
            let sheet = state.plugin.as_ref().unwrap();
            assert_eq!(state.entity_in(window.window_handle().window_id().as_u64()), Some(sheet.review.entity_id()));
            sheet.dismiss.clone()
        });
        probe.update(visual, |_, cx| cx.notify());
        let cancel = visual.debug_bounds("local-plugin-cancel").unwrap();
        let confirm = visual.debug_bounds("local-plugin-confirm").unwrap();
        assert!(cancel.right() < confirm.left());
        visual.simulate_click(cancel.center(), Modifiers::default());
        assert!(handle.is_closing());
        visual.update(|window, _| {
            assert!(handle.finish_requested_close_for_test(window.animation_time()))
        });
        probe.update(visual, |_, cx| cx.notify());
        visual.run_until_parked();
        visual.update(|_, cx| assert!(cx.global::<ImportOverlayState>().plugin.is_none()));
    }
}
