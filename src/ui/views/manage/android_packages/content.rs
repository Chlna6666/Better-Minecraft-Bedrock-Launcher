use std::{fs::File, path::PathBuf};

use anyhow::{Context as _, Result};
use gpui::{prelude::*, *};
use uuid::Uuid;

use super::{Selection, State};
use crate::{
    android::{
        instance_store,
        instances::content::{self, ContentKind, Entry, ImportKind},
    },
    ui::{components::toast, theme::ThemeColors},
    utils::file_picker,
};

#[derive(Default)]
pub(super) struct Panel {
    generation: u64,
    target: Option<Uuid>,
    rows: Vec<Entry>,
    loading: bool,
    failed: bool,
    busy: bool,
}

pub(super) fn refresh(cx: &mut App) {
    let id = match cx.global::<State>().selected {
        Some(Selection::Instance(id)) => Some(id),
        _ => None,
    };
    let generation = cx.update_global(|state: &mut State, _| {
        let panel = &mut state.content_panel;
        if panel.target != id {
            panel.rows.clear();
        }
        panel.target = id;
        panel.loading = id.is_some();
        panel.failed = false;
        panel.generation = panel.generation.wrapping_add(1);
        panel.generation
    });
    let Some(id) = id else { return };
    let language = cx.global::<crate::ui::state::i18n::I18n>().locale().code();
    let job = cx
        .background_executor()
        .spawn(async move { content::list(&instance_store()?.load(id)?, language) });
    cx.spawn(async move |cx| {
        let result = job.await;
        let _ = cx.update(|cx| {
            cx.update_global(|state: &mut State, _| {
                let panel = &mut state.content_panel;
                if panel.generation != generation {
                    return;
                }
                panel.loading = false;
                match result {
                    Ok(rows) => panel.rows = rows,
                    Err(error) => {
                        panel.failed = true;
                        tracing::warn!(%error, "read Android instance content");
                    }
                }
            });
        });
    })
    .detach();
}

fn set_busy(cx: &mut App, busy: bool) {
    cx.update_global(|state: &mut State, _| state.content_panel.busy = busy);
}

#[derive(Clone, Copy)]
enum Upload {
    Bedrock(ImportKind),
    NativeMod,
}

fn import(instance: Uuid, kind: Upload, window: &Window, cx: &mut App) {
    if cx.global::<State>().content_panel.busy {
        return;
    }
    let (filter, extensions): (SharedString, &[&str]) = match kind {
        Upload::Bedrock(ImportKind::World) => (t!("Android.content_import_world"), &["mcworld", "zip"]),
        Upload::Bedrock(ImportKind::Pack) => (t!("Android.content_import_pack"), &["mcpack"]),
        Upload::NativeMod => (t!("Android.native_mod_import"), &["so"]),
    };
    let Some(selection) = file_picker::prompt_for_file(Some(window), &filter, extensions, cx)
    else {
        return;
    };
    set_busy(cx, true);
    cx.spawn(async move |cx| {
        let result = match selection.await {
            Ok(Some(path)) => {
                cx.background_executor()
                    .spawn(async move {
                        let result = (|| -> Result<_> {
                            let target = instance_store()?.load(instance)?;
                            let file = File::open(&path).context("read the selected document")?;
                            let entry = match kind {
                                Upload::Bedrock(kind) => content::import(&target, kind, file)?,
                                Upload::NativeMod => {
                                    let filename = path.file_name().and_then(|name| name.to_str())
                                        .context("read native mod filename")?;
                                    content::import_native_mod(&target, filename, file)?
                                }
                            };
                            Ok(Some(entry.kind))
                        })();
                        cleanup_import(&path);
                        result
                    })
                    .await
            }
            Ok(None) => Ok(None),
            Err(error) => Err(error.context("open the selected Android document")),
        };
        let _ = cx.update(|cx| {
            set_busy(cx, false);
            match result {
                Ok(Some(kind)) => {
                    if super::selected(cx) == Some(Selection::Instance(instance)) {
                        use super::super::{ManagePackSubtype, ManagePageState, ManageTab};
                        if matches!(kind, ContentKind::ResourcePack | ContentKind::BehaviorPack)
                            && cx.global::<ManagePageState>().tab == ManageTab::ResourcePack
                        {
                            cx.update_global(|state: &mut ManagePageState, _| {
                                state.pack_subtype = if kind == ContentKind::BehaviorPack {
                                    ManagePackSubtype::Behavior
                                } else {
                                    ManagePackSubtype::Resource
                                };
                            });
                        }
                        refresh(cx);
                    }
                    toast::success(cx, t!("Android.content_imported", kind = type_label(kind)));
                }
                Ok(None) => {}
                Err(error) => {
                    tracing::warn!(error = %format_args!("{error:#}"), "import Android instance content");
                    toast::error(cx, t!("Android.content_failed", error = format!("{error:#}")));
                }
            }
        });
    })
    .detach();
}

fn cleanup_import(path: &std::path::Path) {
    let root = crate::utils::file_ops::bmcbl_dir();
    let Some(parent) = path.parent() else { return };
    if parent
        .file_name()
        .is_some_and(|name| name.to_string_lossy().starts_with("batch-"))
        && root
            .parent()
            .is_some_and(|files| parent.parent() == Some(files.join("gpui-import").as_path()))
        && std::fs::remove_file(path).is_ok()
    {
        let _ = std::fs::remove_dir(parent);
    }
}

fn prepare_export(
    instance: Uuid,
    kind: ContentKind,
    id: Uuid,
) -> Result<(tempfile::TempDir, PathBuf, String)> {
    let target = instance_store()?.load(instance)?;
    let root = crate::utils::file_ops::bmcbl_dir();
    let stage = tempfile::Builder::new()
        .prefix(".content-export-")
        .tempdir_in(root)?;
    let filename = if kind == ContentKind::NativeMod {
        content::describe(&target, kind, id, "en-US")?.name
    } else {
        format!("{id}.{}", kind.extension())
    };
    let source = stage.path().join(&filename);
    content::export(&target, kind, id, File::create(&source)?)?;
    Ok((stage, source, filename))
}

fn export(instance: Uuid, kind: ContentKind, id: Uuid, cx: &mut App) {
    if cx.global::<State>().content_panel.busy {
        return;
    }
    set_busy(cx, true);
    let job = cx
        .background_executor()
        .spawn(async move { prepare_export(instance, kind, id) });
    cx.spawn(async move |cx| {
        let outcome: Result<Option<String>> = async {
            let (_stage, source, filename) = job.await?;
            let receiver =
                cx.update(|cx| cx.export_document(&source, &filename, "application/octet-stream"))?;
            receiver.await?
        }
        .await;
        let _ = cx.update(|cx| {
            set_busy(cx, false);
            match outcome {
                Ok(Some(name)) => {
                    toast::success(cx, t!("Android.content_exported", name = name));
                }
                Ok(None) => {}
                Err(error) => {
                    tracing::warn!(%error, "export Android instance content");
                    toast::error(cx, t!("Android.content_failed", error = error.to_string()));
                }
            }
        });
    })
    .detach();
}

fn type_label(kind: ContentKind) -> SharedString {
    match kind {
        ContentKind::World => t!("ManagePage.tabs.maps"),
        ContentKind::NativeMod => t!("Android.native_mod_import"),
        ContentKind::ResourcePack => t!("ManagePage.tabs.resource"),
        ContentKind::BehaviorPack => t!("AssetManager.pack_behavior_short"),
    }
}

pub(super) fn render(
    instance: Uuid,
    manage: &super::super::ManagePageState,
    colors: &ThemeColors,
    search: Option<&Entity<super::super::InputState>>,
    compact: bool,
    cx: &mut Context<super::super::ManagePageView>,
) -> Div {
    use super::super::{ManagePackSubtype, ManageTab, layout, shared};
    let worlds = manage.tab == ManageTab::Map;
    let subtype = manage.pack_subtype;
    let mods = manage.tab == ManageTab::Mod;
    let scope: Vec<_> = (!worlds && !mods)
        .then(|| layout::render_pack_subtype_switch(colors, manage, cx))
        .into_iter()
        .collect();
    let panel = &cx.global::<State>().content_panel;
    let (import_kind, import_label) = if mods {
        (Upload::NativeMod, t!("Android.native_mod_import"))
    } else if worlds {
        (Upload::Bedrock(ImportKind::World), t!("Android.content_import_world"))
    } else {
        (Upload::Bedrock(ImportKind::Pack), t!("Android.content_import_pack"))
    };
    let query = manage.asset_search_query.to_lowercase();
    let rows: Vec<_> = panel
        .rows
        .iter()
        .filter(|entry| {
            let show = match entry.kind {
                ContentKind::World => worlds,
                ContentKind::NativeMod => mods,
                ContentKind::ResourcePack => !worlds && !mods && subtype == ManagePackSubtype::Resource,
                ContentKind::BehaviorPack => !worlds && !mods && subtype == ManagePackSubtype::Behavior,
            };
            show && entry.name.to_lowercase().contains(query.trim())
        })
        .collect();
    let busy = panel.busy;
    let loading = panel.loading || panel.target != Some(instance);
    let count = if loading {
        "…".to_owned()
    } else {
        rows.len().to_string()
    };
    let (scope, stacked_scope) = if compact {
        (Vec::new(), scope)
    } else {
        (scope, Vec::new())
    };
    let toolbar = layout::asset_toolbar(
        colors,
        scope,
        search,
        &count,
        [shared::compact_icon_button(
            colors,
            "android-instance-content-import",
            lucide_gpui::icon!(file_up),
        )
        .when(!busy, |button| {
            button.on_click(move |_, window, cx| import(instance, import_kind, window, cx))
        })
        .when(busy, |button| button.opacity(0.55))
        .into_any_element()],
    );
    let toolbar = div()
        .flex()
        .flex_col()
        .gap(px(6.))
        .children(stacked_scope)
        .child(toolbar);
    let view = cx.entity().downgrade();
    let list = div()
        .id("android-instance-content-list")
        .flex_1()
        .min_h(px(0.))
        .min_w(px(0.))
        .overflow_y_scroll()
        .flex()
        .flex_col()
        .gap(px(shared::MANAGE_ASSET_ROW_GAP_PX))
        .children(rows.iter().filter(|_| !loading).map(|entry| {
            let kind = entry.kind;
            let id = entry.id;
            let icon = match kind {
                ContentKind::World => lucide_gpui::icon!(map),
                ContentKind::ResourcePack | ContentKind::BehaviorPack | ContentKind::NativeMod => {
                    lucide_gpui::icon!(package)
                }
            };
            layout::asset_row_frame(
                colors,
                SharedString::from(format!("android-content-{id}")),
                false,
                layout::asset_row_background(colors, false),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(10.))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .flex()
                            .gap(px(12.))
                            .items_center()
                            .child(layout::asset_row_icon(colors, icon))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.))
                                    .flex()
                                    .flex_col()
                                    .gap(px(3.))
                                    .child(
                                        div()
                                            .truncate()
                                            .text_size(px(13.))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(colors.text_primary)
                                            .child(entry.name.clone()),
                                    )
                                    .child(
                                        div()
                                            .truncate()
                                            .text_size(px(11.))
                                            .text_color(colors.text_secondary)
                                            .child(match entry.abi {
                                                Some(abi) => SharedString::from(abi.name()),
                                                None => type_label(kind),
                                            }),
                                    ),
                            ),
                    )
                    .when(kind == ContentKind::World, |row| {
                        let view = view.clone();
                        let name: SharedString = entry.name.clone().into();
                        row.child(
                            shared::compact_icon_button(
                                colors,
                                SharedString::from(format!("android-world-edit-{id}")),
                                lucide_gpui::icon!(file_pen_line),
                            )
                            .when(!busy, |button| {
                                button.on_click(move |_, window, cx| {
                                    let _ = view.update(cx, |this, cx| {
                                        this.open_android_level_dat_editor(instance, id, name.clone(), window, cx);
                                    });
                                })
                            })
                            .when(busy, |button| button.opacity(0.55)),
                        )
                    })
                    .child(
                        shared::compact_icon_button(
                            colors,
                            SharedString::from(format!("android-content-export-{id}")),
                            lucide_gpui::icon!(download),
                        )
                        .when(!busy, |button| {
                            button.on_click(move |_, _, cx| export(instance, kind, id, cx))
                        })
                        .when(busy, |button| button.opacity(0.55)),
                    ),
            )
        }));
    div()
        .flex_1()
        .min_h(px(0.))
        .min_w(px(0.))
        .px(px(18.))
        .py(px(12.))
        .flex()
        .flex_col()
        .gap(px(10.))
        .child(toolbar)
        .when(mods, |panel| panel.child(div().text_size(px(12.))
            .text_color(colors.text_secondary).child(t!("Android.native_mod_archival"))))
        .when(busy, |panel| panel.child(t!("common.loading")))
        .when(panel.failed, |panel| {
            panel.child(t!("Android.content_read_failed"))
        })
        .when(!loading && !panel.failed && rows.is_empty(), |panel| {
            if crate::ui::components::page_shell::compact_ui() {
                panel.child(
                    div()
                        .text_size(px(12.))
                        .text_color(colors.text_secondary)
                        .truncate()
                        .child(t!("Android.content_empty")),
                )
            } else {
                panel.child(super::super::empty_state(
                    colors,
                    "images/manage/empty.svg",
                    t!("Android.content_empty"),
                    import_label,
                ))
            }
        })
        .child(list)
}
