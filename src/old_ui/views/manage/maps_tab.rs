use super::*;

impl ManagePageView {
    pub(super) fn backup_map_asset(&mut self, asset: ManageAssetEntry, cx: &mut Context<Self>) {
        let map_name = asset.display_name.to_string();
        let folder_path = asset.file_path.to_string();
        cx.spawn(async move |_handle, cx| {
            let result = crate::tasks::runtime::blocking::run(
                crate::tasks::runtime::BlockingTaskOptions::hidden("备份地图"),
                move || data::backup_map(&folder_path, &map_name),
            )
            .await;

            let _ = cx.update(|cx| match result {
                Ok(path) => {
                    let _i18n = cx.global::<I18n>();
                    toast::success(cx, t!("ManagePage.map_backup_created", path = path));
                }
                Err(error) => {
                    toast::error(cx, SharedString::from(error));
                }
            });
            Ok::<(), anyhow::Error>(())
        })
        .detach();
    }

    pub(super) fn export_map_asset(
        &mut self,
        asset: ManageAssetEntry,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        window.defer(cx, move |_window, cx| {
            let default_file_name = format!("{}.mcworld", asset.display_name);
            let Some(target) =
                pick_save_path("Minecraft World", &["mcworld"], &default_file_name)
            else {
                return;
            };

            let folder_path = asset.file_path.to_string();
            cx.spawn(async move |cx| {
                let result = crate::tasks::runtime::blocking::run(
                    crate::tasks::runtime::BlockingTaskOptions::hidden("导出地图"),
                    move || data::export_map(&folder_path, &target),
                )
                .await;

                cx.update(|cx| match result {
                    Ok(()) => {
                        let _i18n = cx.global::<I18n>();
                        toast::success(cx, t!("ManagePage.map_exported"));
                    }
                    Err(error) => {
                        toast::error(cx, SharedString::from(error));
                    }
                })?;
                Ok::<(), anyhow::Error>(())
            })
            .detach();
        });
    }
}

pub(super) fn append_map_asset_actions(
    actions: Div,
    colors: &ThemeColors,
    version: &ManagedVersionEntry,
    asset: &ManageAssetEntry,
    action_key: &SharedString,
    cx: &mut Context<ManagePageView>,
) -> Div {
    actions
        .child(
            compact_icon_button(
                colors,
                SharedString::from(format!("manage-map-preview-{}", asset.key)),
                lucide_gpui::icon!(eye),
            )
            .on_mouse_down(MouseButton::Left, {
                let version = version.clone();
                let key = action_key.clone();
                cx.listener(move |_this, _, window, cx| {
                    if let Some(asset) = resolve_asset_by_key(cx.global::<ManagePageState>(), &key) {
                        crate::ui::window::map_viewer::open(
                            Some(crate::ui::window::map_viewer::Init {
                                version: Some(version.clone()),
                                world_path: std::path::PathBuf::from(asset.file_path.as_ref()),
                                world_name: asset.display_name,
                                initial_mode: bedrock_map_render::RenderMode::SurfaceBlocks,
                            }),
                            window,
                            cx,
                        );
                    }
                })
            }),
        )
        .child(
            compact_icon_button(
                colors,
                SharedString::from(format!("manage-map-edit-{}", asset.key)),
                lucide_gpui::icon!(file_pen_line),
            )
            .on_mouse_down(MouseButton::Left, {
                let key = action_key.clone();
                cx.listener(move |this, _, window, cx| {
                    let asset = resolve_asset_by_key(cx.global::<ManagePageState>(), &key);
                    if let Some(asset) = asset {
                        this.open_level_dat_editor(asset, window, cx);
                    }
                })
            }),
        )
        .child(
            compact_icon_button(
                colors,
                SharedString::from(format!("manage-map-backup-{}", asset.key)),
                lucide_gpui::icon!(archive),
            )
            .on_mouse_down(MouseButton::Left, {
                let key = action_key.clone();
                cx.listener(move |this, _, _, cx| {
                    let asset = resolve_asset_by_key(cx.global::<ManagePageState>(), &key);
                    if let Some(asset) = asset {
                        this.backup_map_asset(asset, cx);
                    }
                })
            }),
        )
        .child(
            compact_icon_button(
                colors,
                SharedString::from(format!("manage-map-export-{}", asset.key)),
                lucide_gpui::icon!(share_2),
            )
            .on_mouse_down(MouseButton::Left, {
                let key = action_key.clone();
                cx.listener(move |this, _, window, cx| {
                    let asset = resolve_asset_by_key(cx.global::<ManagePageState>(), &key);
                    if let Some(asset) = asset {
                        this.export_map_asset(asset, window, cx);
                    }
                })
            }),
        )
        .child(
            compact_icon_button(
                colors,
                SharedString::from(format!("manage-map-launch-{}", asset.key)),
                lucide_gpui::icon!(play),
            )
            .on_mouse_down(MouseButton::Left, {
                let version = version.clone();
                let key = action_key.clone();
                cx.listener(move |_this, _, _, cx| {
                    let asset = resolve_asset_by_key(cx.global::<ManagePageState>(), &key);
                    if let Some(asset) = asset {
                        launch_map_version(&version, &asset, cx);
                    }
                })
            }),
        )
}
