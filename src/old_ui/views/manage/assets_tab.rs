use super::*;
use crate::old_ui::animation::{
    settled_animation, tab_list_item_motion, tab_list_stagger_active, tab_stale_content_motion,
};

#[derive(Clone, PartialEq, Eq)]
pub(super) struct AssetListSignature {
    pub(super) assets_ptr: usize,
    pub(super) assets_len: usize,
    pub(super) tab: ManageTab,
    pub(super) pack_subtype: ManagePackSubtype,
    pub(super) selected_gdk_user: Option<SharedString>,
    pub(super) query: SharedString,
    pub(super) sort_key: ManageAssetSortKey,
    pub(super) sort_desc: bool,
}

#[derive(Default)]
pub(super) struct AssetListRenderCache {
    pub(super) signature: Option<AssetListSignature>,
    pub(super) filtered_indices: Vec<usize>,
}

pub(super) struct AssetSortEntry {
    pub(super) index: usize,
    pub(super) display_name_lower: String,
    pub(super) folder_name_lower: String,
}

impl ManagePageView {
    pub(super) fn open_skin_preview_asset(&mut self, asset: ManageAssetEntry, cx: &mut App) {
        let skins = asset
            .skin_previews
            .as_ref()
            .map(|skins| {
                skins
                    .iter()
                    .map(|skin| crate::old_ui::window::skin_pack::SkinPreviewWindowSkin {
                        display_name: skin.display_name.clone(),
                        texture_path: skin.full_texture_path.clone(),
                        model_label: Some(skin.model_label.clone()),
                        preview_path: skin.preview_path.clone(),
                        geometry_path: skin.geometry_path.clone(),
                        geometry_identifier: skin.geometry_identifier.clone(),
                        cape_texture_path: None,
                        cape_elytra_texture_path: None,
                    })
                    .collect::<Vec<_>>()
            })
            .filter(|skins| !skins.is_empty())
            .or_else(|| {
                asset
                    .first_skin_full_texture_path
                    .clone()
                    .map(|texture_path| {
                        vec![crate::old_ui::window::skin_pack::SkinPreviewWindowSkin {
                            display_name: asset.display_name.clone(),
                            texture_path,
                            model_label: asset.first_skin_model_label.clone(),
                            preview_path: asset.icon_path.clone(),
                            geometry_path: None,
                            geometry_identifier: None,
                            cape_texture_path: None,
                            cape_elytra_texture_path: None,
                        }]
                    })
            });
        let Some(skins) = skins else {
            toast::error(cx, t!("AssetManager.skin_preview_unavailable"));
            return;
        };

        crate::old_ui::window::skin_pack::open_skin_preview_window(
            crate::old_ui::window::skin_pack::SkinPreviewWindowInit {
                title: asset.display_name,
                skins: Arc::from(skins.into_boxed_slice()),
                selected_index: 0,
            },
            cx,
        );
    }

    pub(super) fn open_cape_preview_asset(&mut self, asset: ManageAssetEntry, cx: &mut App) {
        let Some(capes) = asset.cape_previews.as_ref() else {
            toast::error(cx, t!("AssetManager.cape_preview_unavailable"));
            return;
        };
        let dummy_path = self.selected_version(cx.global::<ManagePageState>())
            .map(|version| {
                let path = std::path::Path::new(version.path.as_ref())
                    .join(crate::core::minecraft::capes::DUMMY_TEXTURE);
                SharedString::from(path.to_string_lossy().into_owned())
            })
            .unwrap_or_default();
        let skins = capes
            .iter()
            .map(|cape| crate::old_ui::window::skin_pack::SkinPreviewWindowSkin {
                display_name: cape.display_name.clone(),
                texture_path: dummy_path.clone(),
                model_label: None,
                preview_path: Some(cape.preview_path.clone()),
                geometry_path: None,
                geometry_identifier: None,
                cape_texture_path: Some(cape.texture_path.clone()),
                cape_elytra_texture_path: cape.elytra_texture_path.clone(),
            })
            .collect::<Vec<_>>();
        crate::old_ui::window::skin_pack::open_skin_preview_window(
            crate::old_ui::window::skin_pack::SkinPreviewWindowInit {
                title: asset.display_name,
                skins: Arc::from(skins),
                selected_index: 0,
            },
            cx,
        );
    }

    pub(super) fn set_pack_subtype(
        &mut self,
        pack_subtype: ManagePackSubtype,
        cx: &mut Context<Self>,
    ) {
        let started_at = Instant::now();
        let changed = cx.update_global(|state: &mut ManagePageState, _cx| {
            if state.pack_subtype == pack_subtype {
                return false;
            }
            state.pack_subtype_anim_from = state.pack_subtype;
            state.pack_subtype = pack_subtype;
            state.pack_subtype_anim_seq = state.pack_subtype_anim_seq.wrapping_add(1);
            state.pack_subtype_anim_started_at = Some(started_at);
            state.selected_asset_keys.clear();
            true
        });
        if !changed {
            return;
        }
        self.sync_data_requests(cx);
        cx.notify();
    }

    pub(super) fn set_asset_sort(&mut self, key: ManageAssetSortKey, cx: &mut Context<Self>) {
        cx.update_global(|state: &mut ManagePageState, _cx| {
            if state.asset_sort_key == key {
                state.asset_sort_desc = !state.asset_sort_desc;
            } else {
                state.asset_sort_key = key;
                state.asset_sort_desc = !matches!(key, ManageAssetSortKey::Name);
            }
        });
        self.reset_asset_list_view();
        cx.notify();
    }

    pub(super) fn toggle_asset_selection(&mut self, key: SharedString, cx: &mut Context<Self>) {
        cx.update_global(|state: &mut ManagePageState, _cx| {
            if let Some(index) = state
                .selected_asset_keys
                .iter()
                .position(|item| *item == key)
            {
                state.selected_asset_keys.remove(index);
            } else {
                state.selected_asset_keys.push(key);
            }
        });
        cx.notify();
    }

    pub(super) fn select_asset_only(&mut self, key: SharedString, cx: &mut Context<Self>) {
        cx.update_global(|state: &mut ManagePageState, _cx| {
            state.selected_asset_keys.clear();
            state.selected_asset_keys.push(key);
        });
        cx.notify();
    }
    pub(super) fn request_delete_selected_assets(&mut self, cx: &mut Context<Self>) {
        let state = cx.global::<ManagePageState>();
        let Some(version) = self.selected_version(state).cloned() else {
            return;
        };
        let folder_names = selected_asset_folder_names(state);
        if folder_names.is_empty() {
            return;
        }
        let _i18n = cx.global::<I18n>().clone();
        let count = folder_names.len().to_string();
        self.confirm_dialog = Some(ConfirmDialogState {
            title: t!("AssetManager.delete_title_bulk"),
            description: t!("AssetManager.delete_confirm", count = &count),
            confirm_label: t!("AssetManager.delete_with_count", count = &count),
            danger: true,
            pending: false,
            action: ConfirmAction::DeleteAssets {
                version,
                config: state.version_config.clone(),
                tab: state.tab,
                pack_subtype: state.pack_subtype,
                selected_gdk_user: state.selected_gdk_user.clone(),
                folder_names,
            },
        });
        cx.notify();
    }

    pub(super) fn open_asset_folder(&mut self, path: SharedString, cx: &mut Context<Self>) {
        cx.spawn(async move |_handle, cx| {
            if let Err(error) = crate::utils::open_path::open(path.to_string()).await {
                let _ = cx.update(|cx| {
                    toast::error(cx, SharedString::from(error));
                });
            }
            Ok::<(), anyhow::Error>(())
        })
        .detach();
    }
}

fn append_skin_pack_asset_actions(
    actions: Div,
    colors: &ThemeColors,
    asset: &ManageAssetEntry,
    action_key: &SharedString,
    is_default: bool,
    supports_redirection: bool,
    cx: &mut Context<ManagePageView>,
) -> Div {
    let actions = if !supports_redirection {
        actions
    } else if is_default {
        actions.child(
            skin_default_action_button(
                colors,
                SharedString::from(format!("manage-clear-default-skin-{}", asset.key)),
                true,
            )
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.clear_vanilla_skin_pack_redirect(cx);
                }),
            ),
        )
    } else {
        actions.child(
            skin_default_action_button(
                colors,
                SharedString::from(format!("manage-set-default-skin-{}", asset.key)),
                false,
            )
            .on_mouse_down(MouseButton::Left, {
                let key = action_key.clone();
                cx.listener(move |this, _, _, cx| {
                    this.set_skin_pack_as_default(key.clone(), cx);
                })
            }),
        )
    };

    actions.child(
        compact_icon_button(
            colors,
            SharedString::from(format!("manage-skin-preview-{}", asset.key)),
            lucide_gpui::icon!(box),
        )
        .on_mouse_down(MouseButton::Left, {
            let key = action_key.clone();
            cx.listener(move |this, _, _, cx| {
                let asset = resolve_asset_by_key(cx.global::<ManagePageState>(), &key);
                if let Some(asset) = asset {
                    this.open_skin_preview_asset(asset, cx);
                }
            })
        }),
    )
}

fn skin_default_action_button(
    colors: &ThemeColors,
    id: impl Into<ElementId>,
    active: bool,
) -> Stateful<Div> {
    let icon_color = if active {
        colors.accent
    } else {
        colors.text_secondary
    };

    div()
        .id(id)
        .w(px(28.))
        .h(px(28.))
        .rounded(px(crate::old_ui::theme::tokens::radius::MD))
        .flex()
        .items_center()
        .justify_center()
        .bg(if active {
            Hsla {
                a: 0.12,
                ..colors.accent
            }
        } else {
            colors.surface
        })
        .border_1()
        .border_color(if active {
            Hsla {
                a: 0.20,
                ..colors.accent
            }
        } else {
            colors.border
        })
        .cursor_pointer()
        .child(
            svg()
                .path(lucide_gpui::icon!(star))
                .w(px(13.))
                .h(px(13.))
                .text_color(icon_color),
        )
}

fn is_default_skin_pack_asset(state: &ManagePageState, asset: &ManageAssetEntry) -> bool {
    state
        .version_config
        .vanilla_skin_pack_redirect
        .as_ref()
        .is_some_and(|target| asset_path_matches(&asset.open_path, target))
}

fn asset_path_matches(left: &SharedString, right: &SharedString) -> bool {
    normalize_asset_path(left.as_ref()) == normalize_asset_path(right.as_ref())
}

fn normalize_asset_path(path: &str) -> String {
    path.trim().replace('/', "\\").to_ascii_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(super) fn test_asset(
        key: &str,
        display_name: &str,
        folder_name: &str,
        detail: Option<&str>,
        description: Option<&str>,
        source: Option<&str>,
        size_bytes: Option<u64>,
        modified_iso: Option<&str>,
    ) -> ManageAssetEntry {
        ManageAssetEntry {
            key: SharedString::from(key.to_string()),
            folder_name: SharedString::from(folder_name.to_string()),
            display_name: SharedString::from(display_name.to_string()),
            detail: detail.map(|value| SharedString::from(value.to_string())),
            description: description.map(|value| SharedString::from(value.to_string())),
            file_path: SharedString::from(folder_name.to_string()),
            open_path: SharedString::from(folder_name.to_string()),
            icon_path: None,
            modified_iso: modified_iso.map(|value| SharedString::from(value.to_string())),
            modified_label: None,
            size_bytes,
            size_label: None,
            source: source.map(|value| SharedString::from(value.to_string())),
            edition: None,
            gdk_user: None,
            enabled: None,
            mod_type: None,
            inject_delay_ms: None,
            resource_pack_count: None,
            behavior_pack_count: None,
            skin_count: None,
            first_skin_full_texture_path: None,
            first_skin_model_label: None,
            skin_previews: None,
            cape_previews: None,
            kind: state::ManageAssetKind::ResourcePack,
        }
    }

    pub(super) fn test_state(assets: Vec<ManageAssetEntry>) -> ManagePageState {
        ManagePageState {
            assets: Arc::from(assets),
            ..ManagePageState::default()
        }
    }

    #[::core::prelude::v1::test]
    pub(super) fn asset_filter_matches_metadata_fields() {
        let mut state = test_state(vec![
            test_asset(
                "asset:alpha",
                "Alpha",
                "alpha-folder",
                Some("graphics"),
                Some("Bright shader pack"),
                Some("Marketplace"),
                Some(32),
                Some("2024-02-01"),
            ),
            test_asset(
                "asset:beta",
                "Beta",
                "beta-folder",
                Some("world"),
                Some("Survival map"),
                None,
                Some(12),
                Some("2024-01-01"),
            ),
        ]);

        state.asset_search_query = SharedString::from("survival");
        let signature = AssetListSignature::from_state(&state);
        let indices = build_filtered_asset_indices(&state, &signature);
        assert_eq!(indices, vec![1]);

        state.asset_search_query = SharedString::from("market");
        let signature = AssetListSignature::from_state(&state);
        let indices = build_filtered_asset_indices(&state, &signature);
        assert_eq!(indices, vec![0]);
    }

    #[::core::prelude::v1::test]
    pub(super) fn asset_sort_cache_reuses_signature_and_sorts_size() {
        let mut state = test_state(vec![
            test_asset(
                "asset:large",
                "Large",
                "large-folder",
                None,
                None,
                None,
                Some(64),
                Some("2024-02-01"),
            ),
            test_asset(
                "asset:small",
                "Small",
                "small-folder",
                None,
                None,
                None,
                Some(8),
                Some("2024-01-01"),
            ),
        ]);
        state.asset_sort_key = ManageAssetSortKey::Size;
        state.asset_sort_desc = false;

        let mut cache = AssetListRenderCache::default();
        assert!(cache.refresh(&state));
        assert_eq!(cache.filtered_indices(), &[1, 0]);
        assert!(!cache.refresh(&state));

        state.asset_sort_desc = true;
        assert!(cache.refresh(&state));
        assert_eq!(cache.filtered_indices(), &[0, 1]);
    }

    struct AssetListResizeProbe {
        manager: Entity<ManagePageView>,
        state: ManagePageState,
        version: ManagedVersionEntry,
        indices: Vec<usize>,
        scroll: ScrollHandle,
        height: f32,
    }

    impl Render for AssetListResizeProbe {
        fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            div()
                .w(px(900.))
                .h(px(self.height))
                .child(self.manager.update(cx, |_, cx| {
                    render_asset_list(
                        &LightColors::theme(),
                        &self.version,
                        &self.state,
                        &self.indices,
                        &self.scroll,
                        window,
                        cx,
                    )
                }))
        }
    }

    #[gpui::test]
    fn asset_list_uses_current_viewport_through_grow_shrink_and_scroll(cx: &mut TestAppContext) {
        let mut state = test_state(
            (0..100)
                .map(|index| {
                    test_asset(
                        &format!("asset:{index}"),
                        "Asset",
                        "folder",
                        None,
                        None,
                        None,
                        None,
                        None,
                    )
                })
                .collect(),
        );
        state.assets_loaded = true;
        state.tab = ManageTab::ResourcePack;
        state.tab_anim_from = state.tab;
        let manager = cx.update(|cx| {
            cx.set_global(state.clone());
            cx.set_global(I18n::new());
            cx.new(ManagePageView::new)
        });
        let version = ManagedVersionEntry {
            folder: "test".into(),
            name: "Test".into(),
            version: "1".into(),
            manifest_version: "1".into(),
            path: "test".into(),
            kind: "uwp".into(),
            icon_path: None,
            mod_loaders: Arc::from([]),
            game_info: Default::default(),
        };
        let indices = (0..state.assets.len()).collect::<Vec<_>>();
        let scroll = ScrollHandle::new();
        let (probe, visual) = cx.add_window_view(|_, _| AssetListResizeProbe {
            manager,
            state,
            version,
            indices,
            scroll: scroll.clone(),
            height: 340.,
        });
        for height in [340., 680., 136., 476., 204.] {
            probe.update(visual, |probe, cx| {
                probe.height = height;
                cx.notify();
            });
            assert_eq!(scroll.bounds().size.height, px(height));
            assert_eq!(
                scroll.max_offset().height,
                px(100. * MANAGE_ASSET_ROW_PITCH_PX - height)
            );
            scroll.set_offset(point(px(0.), -scroll.max_offset().height));
        }
        // A shorter filtered list must clamp an old bottom offset immediately.
        probe.update(visual, |probe, cx| {
            probe.indices.truncate(2);
            probe.height = 340.;
            cx.notify();
        });
        assert_eq!(scroll.offset().y, px(0.));
        assert_eq!(scroll.max_offset().height, px(0.));
    }
}
impl AssetListSignature {
    pub(super) fn from_state(state: &ManagePageState) -> Self {
        Self {
            assets_ptr: state.assets.as_ref().as_ptr() as usize,
            assets_len: state.assets.len(),
            tab: state.tab,
            pack_subtype: state.pack_subtype,
            selected_gdk_user: state.selected_gdk_user.clone(),
            query: SharedString::from(state.asset_search_query.trim().to_string()),
            sort_key: state.asset_sort_key,
            sort_desc: state.asset_sort_desc,
        }
    }
}

impl AssetListRenderCache {
    pub(super) fn clear(&mut self) {
        self.signature = None;
        self.filtered_indices.clear();
    }

    pub(super) fn refresh(&mut self, state: &ManagePageState) -> bool {
        let signature = AssetListSignature::from_state(state);
        if self.signature.as_ref() == Some(&signature) {
            return false;
        }

        let started_at = Instant::now();
        self.filtered_indices = build_filtered_asset_indices(state, &signature);
        let elapsed_ms = started_at.elapsed().as_secs_f64() * 1000.0;
        if elapsed_ms >= 4.0 {
            tracing::debug!(
                "manage asset list cache refresh slow: elapsed_ms={elapsed_ms:.3} assets={} filtered={} query_len={} sort_key={:?} sort_desc={}",
                state.assets.len(),
                self.filtered_indices.len(),
                signature.query.as_ref().len(),
                signature.sort_key,
                signature.sort_desc
            );
        }

        self.signature = Some(signature);
        true
    }

    pub(super) fn filtered_indices(&self) -> &[usize] {
        &self.filtered_indices
    }
}

pub(super) fn build_filtered_asset_indices(
    state: &ManagePageState,
    signature: &AssetListSignature,
) -> Vec<usize> {
    let query = signature.query.as_ref();
    let mut entries = Vec::with_capacity(state.assets.len());

    for (index, asset) in state.assets.iter().enumerate() {
        if !asset_matches_query(asset, &query) {
            continue;
        }

        entries.push(AssetSortEntry {
            index,
            display_name_lower: asset.display_name.as_ref().to_ascii_lowercase(),
            folder_name_lower: asset.folder_name.as_ref().to_ascii_lowercase(),
        });
    }

    entries.sort_by(|left, right| {
        let left_asset = &state.assets[left.index];
        let right_asset = &state.assets[right.index];
        let ordering = match signature.sort_key {
            ManageAssetSortKey::Name => left
                .display_name_lower
                .cmp(&right.display_name_lower)
                .then_with(|| left.folder_name_lower.cmp(&right.folder_name_lower)),
            ManageAssetSortKey::Date => left_asset
                .modified_iso
                .as_ref()
                .map(SharedString::as_ref)
                .unwrap_or("")
                .cmp(
                    &right_asset
                        .modified_iso
                        .as_ref()
                        .map(SharedString::as_ref)
                        .unwrap_or(""),
                )
                .then_with(|| left.display_name_lower.cmp(&right.display_name_lower)),
            ManageAssetSortKey::Size => left_asset
                .size_bytes
                .unwrap_or(0)
                .cmp(&right_asset.size_bytes.unwrap_or(0))
                .then_with(|| left.display_name_lower.cmp(&right.display_name_lower)),
        };

        if signature.sort_desc {
            ordering.reverse()
        } else {
            ordering
        }
    });

    entries.into_iter().map(|entry| entry.index).collect()
}

pub(super) fn asset_matches_query(asset: &ManageAssetEntry, query: &str) -> bool {
    query.is_empty()
        || text_contains_query(&asset.display_name, query)
        || text_contains_query(&asset.folder_name, query)
        || asset
            .detail
            .as_ref()
            .is_some_and(|detail| text_contains_query(detail, query))
        || asset
            .description
            .as_ref()
            .is_some_and(|description| text_contains_query(description, query))
        || asset
            .source
            .as_ref()
            .is_some_and(|source| text_contains_query(source, query))
}

pub(super) fn text_contains_query(text: &SharedString, query: &str) -> bool {
    if query.is_empty() {
        return true;
    }
    let haystack = text.as_ref().as_bytes();
    let needle = query.as_bytes();
    needle.len() <= haystack.len()
        && haystack
            .windows(needle.len())
            .any(|window| window.eq_ignore_ascii_case(needle))
}
pub(super) fn render_asset_list(
    colors: &ThemeColors,
    version: &ManagedVersionEntry,
    state: &ManagePageState,
    filtered_asset_indices: &[usize],
    asset_scroll_handle: &ScrollHandle,
    window: &mut Window,
    cx: &mut Context<ManagePageView>,
) -> AnyElement {
    let i18n = cx.global::<I18n>().clone();
    // Plugin-owned native modules are shown as ordinary Mod rows, not as a
    // separate section with its own enable button.
    let virtual_mods = if state.tab == ManageTab::Mod {
        super::mod_tab::virtual_mods_for_list(state, cx)
    } else {
        Vec::new()
    };
    let frame_now = window.animation_time();
    let reduced_motion = crate::core::ui_prefs::reduced_motion();
    let stale_transition = if !state.assets_loaded && !state.assets.is_empty() {
        if state.tab == ManageTab::ResourcePack
            && state.pack_subtype_anim_seq != 0
            && state.pack_subtype_anim_from != state.pack_subtype
        {
            Some((
                state.pack_subtype_anim_from.index(),
                state.pack_subtype.index(),
                state.pack_subtype_anim_seq,
                "manage-pack-subtype-stale",
                !reduced_motion && state.pack_subtype_animation_active(frame_now),
            ))
        } else if state.tab_anim_seq != 0
            && state.tab_anim_from != state.tab
            && is_asset_tab(state.tab_anim_from)
            && is_asset_tab(state.tab)
        {
            Some((
                state.tab_anim_from.index(),
                state.tab.index(),
                state.tab_anim_seq,
                "manage-asset-tab-stale",
                !reduced_motion && state.tab_animation_active(frame_now),
            ))
        } else {
            None
        }
    } else {
        None
    };
    let missing_gdk_user =
        version.is_gdk() && is_gdk_user_scoped_tab(state.tab) && state.selected_gdk_user.is_none();

    if state.gdk_users_loading
        && state.gdk_users.is_empty()
        && is_gdk_user_scoped_tab(state.tab)
        && version.is_gdk()
    {
        return empty_state(
            colors,
            "images/manage/empty.svg",
            t!("AssetManager.user_scan_title"),
            t!("AssetManager.user_scan_hint"),
        )
        .into_any_element();
    }

    if let Some(error) = state.gdk_users_error.clone() {
        if is_gdk_user_scoped_tab(state.tab) && version.is_gdk() {
            return div()
                .w_full()
                .h_full()
                .rounded(px(crate::old_ui::theme::tokens::radius::MD))
                .bg(Hsla {
                    a: 0.10,
                    ..colors.danger
                })
                .p(px(16.))
                .text_size(px(13.))
                .text_color(colors.danger)
                .child(error)
                .into_any_element();
        }
    }

    if missing_gdk_user {
        return empty_state(
            colors,
            "images/manage/empty.svg",
            t!("AssetManager.user_scan_empty_title"),
            t!("AssetManager.user_scan_empty_hint"),
        )
        .into_any_element();
    }

    if !state.assets_loaded && stale_transition.is_none() && state.assets_error.is_none() {
        return render_manage_loading_rows(colors, 6).into_any_element();
    }

    if let Some(error) = state.assets_error.clone() {
        return div()
            .w_full()
            .h_full()
            .rounded(px(crate::old_ui::theme::tokens::radius::MD))
            .bg(Hsla {
                a: 0.10,
                ..colors.danger
            })
            .p(px(16.))
            .text_size(px(13.))
            .line_height(relative(1.5))
            .text_color(colors.danger)
            .child(error)
            .into_any_element();
    }

    if filtered_asset_indices.is_empty() && virtual_mods.is_empty() {
        let (title, description) = match state.tab {
            ManageTab::Mod => (
                t!("AssetManager.empty_mod"),
                t!("AssetManager.empty_mod_hint"),
            ),
            ManageTab::ResourcePack => (
                t!("AssetManager.empty_resource_pack"),
                t!("AssetManager.empty_resource_pack_hint"),
            ),
            ManageTab::SkinPack => (
                t!("AssetManager.empty_skin_pack"),
                t!("AssetManager.empty_skin_pack_hint"),
            ),
            ManageTab::Cape => (
                t!("AssetManager.empty_cape_pack"),
                t!("AssetManager.empty_cape_pack_hint"),
            ),
            ManageTab::Map => (
                t!("AssetManager.empty_map"),
                t!("AssetManager.empty_map_hint"),
            ),
            ManageTab::Statistics => (
                t!("AssetManager.empty_statistics"),
                t!("AssetManager.empty_statistics_hint"),
            ),
            ManageTab::Screenshot => (
                t!("AssetManager.empty_screenshot"),
                t!("AssetManager.empty_screenshot_hint"),
            ),
            ManageTab::Server => (
                t!("AssetManager.empty_server"),
                t!("AssetManager.empty_server_hint"),
            ),
        };
        return empty_state(colors, "images/manage/empty.svg", title, description)
            .into_any_element();
    }

    let primary_rows_animating = state.assets_loaded
        && state.tab_anim_seq != 0
        && state.tab_anim_from != state.tab
        && !reduced_motion
        && tab_list_stagger_active(window.animation_time(), state.tab_anim_started_at);
    let subtype_rows_animating = state.assets_loaded
        && !primary_rows_animating
        && state.pack_subtype_anim_seq != 0
        && state.pack_subtype_anim_from != state.pack_subtype
        && !reduced_motion
        && tab_list_stagger_active(window.animation_time(), state.pack_subtype_anim_started_at);
    let (animate_rows, animation_from, animation_to) = if primary_rows_animating {
        (true, state.tab_anim_from.index(), state.tab.index())
    } else if subtype_rows_animating {
        (
            true,
            state.pack_subtype_anim_from.index(),
            state.pack_subtype.index(),
        )
    } else {
        (false, state.tab.index(), state.tab.index())
    };

    // Build rows from this frame's viewport during prepaint, rather than the previous
    // frame's ScrollHandle bounds. Offscreen rows do not enter the root flex layout.
    let colors = colors.clone();
    let version = version.clone();
    let state = state.clone();
    let indices = filtered_asset_indices.to_vec();
    let virtual_count = virtual_mods.len();
    let total_rows = virtual_count + indices.len();
    let selected_asset_keys = state
        .selected_asset_keys
        .iter()
        .cloned()
        .collect::<HashSet<_>>();
    let handle = UniformListScrollHandle::with_base_handle(asset_scroll_handle.clone());
    let scroll_handle = asset_scroll_handle.clone();
    let list = uniform_list(
        "manage-asset-list-scroll",
        total_rows,
        cx.processor(move |_, range: std::ops::Range<usize>, _window, cx| {
            let first_visible = range.start;
            let animate = |key: String, virtual_index: usize, row: Div| -> AnyElement {
                let direction = crate::old_ui::animation::tab_transition_direction(
                    animation_from,
                    animation_to,
                );
                row.with_visual_animation(
                    SharedString::from(key),
                    if animate_rows {
                        tab_list_item_motion(
                            animation_from,
                            animation_to,
                            virtual_index.saturating_sub(first_visible),
                        )
                        .with_property(AnimationProperty::clipped_translation(
                            point(px(12.0 * direction), px(0.0)),
                            Point::default(),
                        ))
                    } else {
                        settled_animation().with_property(AnimationProperty::translation(
                            Point::default(),
                            Point::default(),
                        ))
                    },
                )
                .expect("animation declares presentation properties")
                .into_any_element()
            };
            range
                .filter_map(|virtual_index| {
                    if virtual_index < virtual_count {
                        let game_mod = virtual_mods.get(virtual_index)?;
                        let row = div()
                            .w_full()
                            .h(px(MANAGE_ASSET_ROW_PITCH_PX))
                            .pb(px(MANAGE_ASSET_ROW_GAP_PX))
                            .flex_none()
                            .child(super::mod_tab::render_virtual_mod_row(
                                &colors,
                                &version,
                                &state,
                                game_mod,
                                cx,
                            ));
                        Some(animate(
                            format!(
                                "manage-virtual-mod-row-{}-{}-{}",
                                state.tab_anim_seq,
                                state.pack_subtype_anim_seq,
                                game_mod.key
                            ),
                            virtual_index,
                            row,
                        ))
                    } else {
                        let asset = state
                            .assets
                            .get(*indices.get(virtual_index - virtual_count)?)?;
                        let row = div()
                            .w_full()
                            .h(px(MANAGE_ASSET_ROW_PITCH_PX))
                            .pb(px(MANAGE_ASSET_ROW_GAP_PX))
                            .flex_none()
                            .child(render_asset_row(
                                &colors,
                                &state,
                                &version,
                                asset,
                                selected_asset_keys.contains(&asset.key),
                                true,
                                &i18n,
                                cx,
                            ));
                        Some(animate(
                            format!(
                                "manage-asset-row-{}-{}-{}",
                                state.tab_anim_seq,
                                state.pack_subtype_anim_seq,
                                asset.key.as_ref()
                            ),
                            virtual_index,
                            row,
                        ))
                    }
                })
                .collect()
        }),
    )
    .with_sizing_behavior(ListSizingBehavior::Auto)
    .with_item_height(px(MANAGE_ASSET_ROW_PITCH_PX))
    .track_scroll(handle)
    .w_full()
    .h_full()
    .min_h(px(0.))
    .min_w(px(0.))
    .on_scroll_wheel(move |event, window, cx| {
        let offset = scroll_handle.offset();
        let max_offset = scroll_handle.max_offset();
        let delta_y = scroll_event_delta_y(event);
        let at_bottom = offset.y <= -max_offset.height;
        let at_top = offset.y >= px(0.);
        if (at_bottom && delta_y < Pixels::ZERO) || (at_top && delta_y > Pixels::ZERO) {
            scroll_handle.set_offset(point(offset.x, offset.y.clamp(-max_offset.height, px(0.))));
            window.prevent_default();
            cx.stop_propagation();
        }
    });

    if let Some((from_index, to_index, sequence, scope, animating)) = stale_transition {
        let direction = crate::old_ui::animation::tab_transition_direction(from_index, to_index);
        let stale = if animating {
            list.with_visual_animation(
                SharedString::from(format!("{scope}-{sequence}")),
                tab_stale_content_motion(from_index, to_index).with_property(
                    AnimationProperty::clipped_translation(
                        Point::default(),
                        point(px(-4.0 * direction), px(0.0)),
                    ),
                ),
            )
            .expect("animation declares presentation properties")
            .into_any_element()
        } else {
            list.relative()
                .left(px(-4.0 * direction))
                .into_any_element()
        };

        div()
            .relative()
            .size_full()
            .child(stale)
            .child(div().absolute().inset_0().occlude())
            .into_any_element()
    } else {
        list.into_any_element()
    }
}
pub(super) fn render_asset_row(
    colors: &ThemeColors,
    state: &ManagePageState,
    version: &ManagedVersionEntry,
    asset: &ManageAssetEntry,
    is_selected: bool,
    render_heavy: bool,
    i18n: &I18n,
    cx: &mut Context<ManagePageView>,
) -> Stateful<Div> {
    let selection_key = asset.key.clone();
    let select_only_key = asset.key.clone();
    let action_key = asset.key.clone();
    let asset_for_folder = asset.open_path.clone();
    let row_background = if is_selected {
        Hsla {
            a: 0.12,
            ..colors.accent
        }
    } else {
        Hsla {
            a: 0.55,
            ..colors.surface
        }
    };
    let thumbnail_background = colors.surface.blend(row_background).alpha(1.0);

    let leading = if render_heavy {
        asset.icon_path.clone()
    } else {
        None
    }
    .map_or_else(
        || {
            let icon = match asset.kind {
                state::ManageAssetKind::Mod => lucide_gpui::icon!(layers),
                state::ManageAssetKind::ResourcePack => lucide_gpui::icon!(package),
                state::ManageAssetKind::SkinPack => lucide_gpui::icon!(user),
                state::ManageAssetKind::Cape => lucide_gpui::icon!(wind),
                state::ManageAssetKind::Map => lucide_gpui::icon!(map),
            };

            div()
                .w(px(32.))
                .h(px(32.))
                .rounded(px(MANAGE_LIST_THUMBNAIL_RADIUS_PX))
                .bg(Hsla {
                    a: 0.10,
                    ..colors.surface
                })
                .border_1()
                .border_color(colors.border)
                .flex()
                .items_center()
                .justify_center()
                .child(
                    svg()
                        .path(icon)
                        .w(px(16.))
                        .h(px(16.))
                        .text_color(colors.text_secondary),
                )
                .into_any_element()
        },
        |icon_path| {
            let icon = match asset.kind {
                state::ManageAssetKind::Mod => lucide_gpui::icon!(layers),
                state::ManageAssetKind::ResourcePack => lucide_gpui::icon!(package),
                state::ManageAssetKind::SkinPack => lucide_gpui::icon!(user),
                state::ManageAssetKind::Cape => lucide_gpui::icon!(wind),
                state::ManageAssetKind::Map => lucide_gpui::icon!(map),
            };
            rounded_manage_thumbnail(colors, &icon_path, icon.into(), thumbnail_background)
        },
    );

    let title = if render_heavy {
        formatted_single_line(
            asset.display_name.clone(),
            colors,
            px(13.),
            colors.text_primary,
        )
    } else {
        div()
            .overflow_hidden()
            .whitespace_nowrap()
            .text_ellipsis()
            .text_size(px(13.))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(colors.text_primary)
            .child(asset.display_name.clone())
            .into_any_element()
    };
    let is_default_skin_pack = matches!(asset.kind, state::ManageAssetKind::SkinPack)
        && is_default_skin_pack_asset(state, asset);

    let mut meta = div().flex().items_center().gap(px(8.)).overflow_hidden();
    if render_heavy && let Some(description) = asset.description.clone() {
        meta = meta.child(
            div().max_w(px(260.)).overflow_hidden().child(
                MinecraftFormattedText::new(description, colors)
                    .text_size(px(11.))
                    .line_height(relative(1.2))
                    .color(colors.text_muted)
                    .wrap(false),
            ),
        );
    }
    if let Some(detail) = asset.detail.clone() {
        meta = meta.child(
            div()
                .text_size(px(11.))
                .text_color(colors.text_secondary)
                .child(detail),
        );
    }
    if !matches!(asset.kind, state::ManageAssetKind::Map) {
        if let Some(size_label) = asset.size_label.clone() {
            meta = meta.child(
                div()
                    .text_size(px(11.))
                    .text_color(colors.text_secondary)
                    .child(size_label),
            );
        }
        if let Some(modified) = asset.modified_label.clone() {
            meta = meta.child(
                div()
                    .text_size(px(11.))
                    .text_color(colors.text_secondary)
                    .child(modified),
            );
        }
    }
    if let Some(resource_count) = asset.resource_pack_count {
        let count = resource_count.to_string();
        meta = meta.child(subtle_badge(
            colors,
            t!("AssetManager.resource_pack_count", count = &count),
        ));
    }
    if let Some(behavior_count) = asset.behavior_pack_count {
        let count = behavior_count.to_string();
        meta = meta.child(subtle_badge(
            colors,
            t!("AssetManager.behavior_pack_count", count = &count),
        ));
    }
    if let Some(skin_count) = asset.skin_count {
        let count = skin_count.to_string();
        meta = meta.child(subtle_badge(
            colors,
            t!("AssetManager.skin_count", count = &count),
        ));
    }
    if let Some(mod_type) = asset.mod_type.clone() {
        meta = meta.child(
            div()
                .text_size(px(11.))
                .text_color(colors.text_secondary)
                .child(mod_type_label(mod_type.as_ref(), i18n)),
        );
    }
    if let Some(enabled) = asset.enabled {
        meta = meta.child(
            div()
                .text_size(px(11.))
                .text_color(if enabled {
                    colors.stat_green_text
                } else {
                    colors.danger
                })
                .child(if enabled {
                    t!("AssetManager.status_enabled")
                } else {
                    t!("AssetManager.status_disabled")
                }),
        );
    }

    let mut actions = div().flex().items_center().justify_end().gap(px(6.)).child(
        compact_icon_button(
            colors,
            SharedString::from(format!("manage-open-asset-{}", asset.key)),
            lucide_gpui::icon!(folder_open),
        )
        .on_mouse_down(MouseButton::Left, {
            let path = asset_for_folder.clone();
            cx.listener(move |this, _, _, cx| {
                this.open_asset_folder(path.clone(), cx);
            })
        }),
    );

    actions = match asset.kind {
        state::ManageAssetKind::Mod => {
            append_mod_asset_actions(actions, colors, asset, &action_key, cx)
        }
        state::ManageAssetKind::ResourcePack => actions,
        state::ManageAssetKind::Cape => actions.child(
            compact_icon_button(
                colors,
                SharedString::from(format!("manage-cape-preview-{}", asset.key)),
                lucide_gpui::icon!(box),
            )
            .on_mouse_down(MouseButton::Left, {
                let key = action_key.clone();
                cx.listener(move |this, _, _, cx| {
                    if let Some(asset) = resolve_asset_by_key(cx.global::<ManagePageState>(), &key)
                    {
                        this.open_cape_preview_asset(asset, cx);
                    }
                })
            }),
        ),
        state::ManageAssetKind::SkinPack => append_skin_pack_asset_actions(
            actions,
            colors,
            asset,
            &action_key,
            is_default_skin_pack,
            version.is_gdk(),
            cx,
        ),
        state::ManageAssetKind::Map => {
            append_map_asset_actions(actions, colors, version, asset, &action_key, cx)
        }
    };

    div()
        .id(SharedString::from(format!(
            "manage-asset-row-{}",
            asset.key
        )))
        .w_full()
        .h(px(MANAGE_ASSET_ROW_HEIGHT_PX))
        .flex_none()
        .rounded(px(crate::old_ui::theme::tokens::radius::SM))
        .border_1()
        .border_color(if is_selected {
            Hsla {
                a: 0.55,
                ..colors.accent
            }
        } else {
            Hsla {
                a: 0.16,
                ..colors.border
            }
        })
        .bg(row_background)
        .px(px(10.))
        .py(px(8.))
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
                        .child(
                            div()
                                .w(px(18.))
                                .h(px(18.))
                                .rounded(px(crate::old_ui::theme::tokens::radius::MD))
                                .border_1()
                                .border_color(if is_selected {
                                    colors.accent
                                } else {
                                    colors.border
                                })
                                .bg(if is_selected {
                                    Hsla {
                                        a: 0.16,
                                        ..colors.accent
                                    }
                                } else {
                                    colors.surface
                                })
                                .flex()
                                .items_center()
                                .justify_center()
                                .cursor_pointer()
                                .when(is_selected, |this| {
                                    this.child(
                                        svg()
                                            .path(lucide_gpui::icon!(check))
                                            .w(px(11.))
                                            .h(px(11.))
                                            .text_color(colors.accent),
                                    )
                                })
                                .on_mouse_down(MouseButton::Left, {
                                    let key = selection_key.clone();
                                    cx.listener(move |this, _, _, cx| {
                                        this.toggle_asset_selection(key.clone(), cx);
                                    })
                                }),
                        )
                        .child(leading)
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.))
                                .flex()
                                .flex_col()
                                .gap(px(3.))
                                .cursor_pointer()
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap(px(6.))
                                        .min_w(px(0.))
                                        .child(div().flex_1().min_w(px(0.)).child(title))
                                        .when_some(asset.enabled, |this, enabled| {
                                            this.child(div().w(px(6.)).h(px(6.)).rounded_full().bg(
                                                if enabled {
                                                    colors.stat_green_text
                                                } else {
                                                    colors.danger
                                                },
                                            ))
                                        }),
                                )
                                .child(meta)
                                .on_mouse_down(MouseButton::Left, {
                                    let key = select_only_key.clone();
                                    cx.listener(move |this, _, _, cx| {
                                        this.select_asset_only(key.clone(), cx);
                                    })
                                }),
                        ),
                )
                .child(div().flex_shrink_0().child(actions)),
        )
}

/// Previous instance's visible metadata while the selected instance is being
/// resolved. These rows deliberately have no event handlers or mutable keys.
pub(super) fn render_pending_asset_rows(colors: &ThemeColors, assets: &[ManageAssetEntry], indices: &[usize]) -> Div {
    let rows = indices.iter().filter_map(|index| assets.get(*index)).map(|asset| {
        let icon = match asset.kind {
            state::ManageAssetKind::Mod => lucide_gpui::icon!(layers),
            state::ManageAssetKind::ResourcePack => lucide_gpui::icon!(package),
            state::ManageAssetKind::SkinPack => lucide_gpui::icon!(user),
            state::ManageAssetKind::Cape => lucide_gpui::icon!(wind),
            state::ManageAssetKind::Map => lucide_gpui::icon!(map),
        };
        let leading = asset.icon_path.as_ref().map_or_else(
            || div().size(px(32.)).flex_none().rounded(px(5.)).bg(colors.surface)
                .flex().items_center().justify_center()
                .child(svg().path(icon).size(px(16.)).text_color(colors.text_secondary)).into_any_element(),
            |path| rounded_manage_thumbnail(colors, path, icon.into(), colors.surface),
        );
        div().w_full().h(px(MANAGE_ASSET_ROW_PITCH_PX)).pb(px(MANAGE_ASSET_ROW_GAP_PX)).flex_none()
            .child(div().w_full().h(px(MANAGE_ASSET_ROW_HEIGHT_PX)).px(px(10.))
                .rounded(px(crate::old_ui::theme::tokens::radius::SM))
                .bg(Hsla { a: 0.55, ..colors.surface }).border_1()
                .border_color(Hsla { a: 0.16, ..colors.border })
                .flex().items_center().gap(px(12.))
                .child(div().size(px(18.)).flex_none().rounded(px(9.)).border_1().border_color(colors.border))
                .child(leading)
                .child(div().flex_1().min_w(px(0.)).flex().flex_col().gap(px(3.))
                    .child(div().text_size(px(13.)).text_ellipsis().child(asset.display_name.clone()))
                    .child(div().text_size(px(11.)).text_color(colors.text_secondary).text_ellipsis()
                        .child(asset.detail.clone().unwrap_or_default()))))
    });
    div().relative().size_full().overflow_hidden().child(div().size_full().flex().flex_col().children(rows))
        .child(div().absolute().top_0().right_0().px(px(10.)).py(px(5.)).rounded(px(6.))
            .bg(colors.surface).text_color(colors.text_secondary).text_size(px(12.)).child(t!("common.loading")))
}
