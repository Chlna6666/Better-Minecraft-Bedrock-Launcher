use super::*;

pub(super) fn render_skin_pack_management(
    colors: &ThemeColors,
    version: &ManagedVersionEntry,
    state: &ManagePageState,
    filtered_asset_indices: &[usize],
    asset_scroll_handle: &ScrollHandle,
    window: &mut Window,
    cx: &mut Context<ManagePageView>,
) -> AnyElement {
    div()
        .size_full()
        .min_h(px(0.))
        .flex()
        .flex_col()
        .child(div().flex_1().min_h(px(0.)).child(render_asset_list(
            colors,
            version,
            state,
            filtered_asset_indices,
            asset_scroll_handle,
            window,
            cx,
        )))
        .into_any_element()
}

impl ManagePageView {
    pub(super) fn set_skin_pack_as_default(
        &mut self,
        asset_key: SharedString,
        cx: &mut Context<Self>,
    ) {
        let (version, config, asset) = {
            let state = cx.global::<ManagePageState>();
            let Some(version) = self.selected_version(state).cloned() else {
                return;
            };
            let Some(asset) = resolve_asset_by_key(state, &asset_key)
                .filter(|asset| asset.kind == state::ManageAssetKind::SkinPack)
            else {
                let _i18n = cx.global::<I18n>().clone();
                toast::error(cx, t!("ManagePage.skin_pack_missing"));
                return;
            };
            (version, state.version_config.clone(), asset)
        };

        cx.spawn(async move |handle, cx| {
            let saved_version = version.clone();
            let result = gpui_tokio::Tokio::spawn_result(cx, async move {
                data::set_vanilla_skin_pack_redirect(&version, &config, Some(&asset))
                    .await
                    .map_err(anyhow::Error::msg)
            })
            .await;
            let _ = handle.update(cx, |this, cx| {
                match result {
                    Ok(next_config) => {
                        let _i18n = cx.global::<I18n>().clone();
                        this.save_config_snapshot(&saved_version, next_config, cx);
                        toast::success(cx, t!("ManagePage.default_skin_updated"));
                    }
                    Err(error) => {
                        toast::error(cx, SharedString::from(error.to_string()));
                    }
                }
                cx.notify();
            });
            Ok::<(), anyhow::Error>(())
        })
        .detach();
    }

    pub(super) fn clear_vanilla_skin_pack_redirect(&mut self, cx: &mut Context<Self>) {
        let (version, config) = {
            let state = cx.global::<ManagePageState>();
            let Some(version) = self.selected_version(state).cloned() else {
                return;
            };
            (version, state.version_config.clone())
        };

        cx.spawn(async move |handle, cx| {
            let saved_version = version.clone();
            let result = gpui_tokio::Tokio::spawn_result(cx, async move {
                data::set_vanilla_skin_pack_redirect(&version, &config, None)
                    .await
                    .map_err(anyhow::Error::msg)
            })
            .await;
            let _ = handle.update(cx, |this, cx| {
                match result {
                    Ok(next_config) => {
                        let _i18n = cx.global::<I18n>().clone();
                        this.save_config_snapshot(&saved_version, next_config, cx);
                        toast::success(cx, t!("ManagePage.default_skin_cleared"));
                    }
                    Err(error) => {
                        toast::error(cx, SharedString::from(error.to_string()));
                    }
                }
                cx.notify();
            });
            Ok::<(), anyhow::Error>(())
        })
        .detach();
    }
}
