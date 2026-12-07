use crate::{
    android::{editions, instances::ArchiveSigner, packages},
    ui::{components::toast, theme::ThemeColors},
    utils::file_picker,
};
use gpui::{prelude::*, *};

mod content;

#[derive(Default)]
pub(crate) struct State {
    picking: bool,
    archiving_installed: bool,
    checking: bool,
    installed: Option<packages::Installed>,
    inspected: Vec<Inspected>,
    instances: Vec<crate::android::instances::Instance>,
    instance_lookup_failed: bool,
    catalog_revision: u64,
    content_panel: content::Panel,
    detail_open: bool,
    selected: Option<Selection>,
    lookup_failed: bool,
    launching: bool,
    runtime_check: Option<(uuid::Uuid, RuntimeCheck)>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Selection {
    Installed,
    Archive(usize),
    Instance(uuid::Uuid),
}

struct Inspected {
    name: SharedString,
    detail: SharedString,
    version: SharedString,
}

impl Global for State {}

pub(crate) fn pick(window: &Window, cx: &mut App) {
    if cx.global::<State>().picking {
        return;
    }
    let title = t!("Android.package_import");
    let Some(selection) =
        file_picker::prompt_for_files(Some(window), title.as_ref(), packages::EXTENSIONS, true, cx)
    else {
        return;
    };
    cx.update_global(|state: &mut State, _| state.picking = true);
    cx.spawn(async move |cx| {
        let result = selection.await;
        let result = match result {
            Ok(paths) if paths.is_empty() => Ok(None),
            Ok(paths) => Ok(Some(
                cx.background_executor()
                    .spawn(async move {
                        paths
                            .into_iter()
                            .map(|path| {
                                let name = path
                                    .file_name()
                                    .unwrap_or_default()
                                    .to_string_lossy()
                                    .into_owned();
                                (name, packages::import(&path))
                            })
                            .collect::<Vec<_>>()
                    })
                    .await,
            )),
            Err(error) => Err(error),
        };
        let _ = cx.update(|cx| {
            cx.update_global(|state: &mut State, _| state.picking = false);
            match result {
                Ok(Some(rows)) => {
                    let mut imported = Vec::new();
                    let mut rejected = Vec::new();
                    for (name, result) in rows {
                        let (detail, version) = match result {
                            Ok(packages::Import::Archived(instance)) => {
                                imported.push(instance);
                                continue;
                            }
                            Ok(packages::Import::Inspected(info)) => {
                                let signer = if info.signer.is_empty() {
                                    t!("Android.package_no_signer")
                                } else {
                                    t!("Android.package_other_signer")
                                };
                                (
                                    t!(
                                        "Android.package_inspected",
                                        version = &info.version,
                                        parts = info.parts.to_string(),
                                        signer = signer
                                    ),
                                    info.version.into(),
                                )
                            }
                            Ok(packages::Import::Unreadable) => {
                                (t!("Android.package_unreadable"), SharedString::default())
                            }
                            Err(error) => {
                                tracing::warn!(%error, "Android game package import failed");
                                (t!("Android.package_import_failed"), SharedString::default())
                            }
                        };
                        rejected.push(Inspected {
                            name: name.into(),
                            detail,
                            version,
                        });
                    }
                    let imported_count = imported.len();
                    let third_party_count = imported.iter().filter(|instance| {
                        instance.archived_package().is_some_and(|archive| archive.signer == ArchiveSigner::ThirdParty)
                    }).count();
                    let unverified_count = imported.iter().filter(|instance| {
                        instance.archived_package().is_some_and(|archive| archive.signer == ArchiveSigner::Unverified)
                    }).count();
                    let rejected_count = rejected.len();
                    cx.update_global(|state: &mut State, _| {
                        let first = imported
                            .first()
                            .map(|instance| Selection::Instance(instance.id()));
                        state.inspected = rejected;
                        if first.is_some() {
                            state.catalog_revision = state.catalog_revision.wrapping_add(1);
                            state.instances.extend(imported);
                            state.instances.sort_unstable_by(|a, b| {
                                b.game()
                                    .version_code
                                    .cmp(&a.game().version_code)
                                    .then_with(|| a.id().cmp(&b.id()))
                            });
                        }
                        state.selected = first.or_else(|| {
                            (!state.inspected.is_empty()).then_some(Selection::Archive(0))
                        });
                        state.detail_open = state.selected.is_some();
                    });
                    content::refresh(cx);
                    if imported_count > 0 {
                        toast::success(
                            cx,
                            t!(
                                "Android.package_import_done",
                                count = imported_count.to_string()
                            ),
                        );
                    }
                    if third_party_count > 0 {
                        toast::push(cx, t!("Android.package_import_third_party",
                            count = third_party_count.to_string()));
                    }
                    if unverified_count > 0 {
                        toast::push(cx, t!("Android.package_import_unverified",
                            count = unverified_count.to_string()));
                    }
                    if rejected_count > 0 {
                        toast::error(
                            cx,
                            t!(
                                "Android.package_import_rejected",
                                count = rejected_count.to_string()
                            ),
                        );
                    }
                }
                Ok(None) => {}
                Err(error) => file_picker::report_failure(cx, error),
            }
        });
    })
    .detach();
}

pub(crate) fn download_state(cx: &App) -> (Option<packages::Installed>, bool, bool, bool) {
    let state = cx.global::<State>();
    (
        state.installed.clone(),
        state.checking,
        state.lookup_failed,
        state.picking || state.archiving_installed,
    )
}

pub(crate) fn archive_installed(expected_version: i64, cx: &mut App) {
    let state = cx.global::<State>();
    if state.archiving_installed || state.picking || state.checking || state.lookup_failed
        || !state.installed.as_ref().is_some_and(|game| {
            game.version_code == expected_version && expected_version > 0 && game.has_known_signer()
        })
    {
        return;
    }
    cx.update_global(|state: &mut State, _| state.archiving_installed = true);
    let job = cx.background_executor().spawn(async move {
        packages::archive_installed(expected_version)
    });
    cx.spawn(async move |cx| {
        let result = job.await;
        let _ = cx.update(|cx| {
            cx.update_global(|state: &mut State, _| state.archiving_installed = false);
            match result {
                Ok(instance) => {
                    let id = instance.id();
                    cx.update_global(|state: &mut State, _| {
                        if !state.instances.iter().any(|entry| entry.id() == id) {
                            state.instances.insert(0, instance);
                            state.catalog_revision = state.catalog_revision.wrapping_add(1);
                        }
                    });
                    toast::push(cx, t!("Android.game_download_reuse_done"));
                }
                Err(error) => {
                    tracing::warn!(%error, "Could not archive official installed game");
                    toast::error(cx, t!("Android.package_import_failed"));
                }
            }
        });
    }).detach();
}

pub(crate) fn refresh(cx: &mut App) {
    if cx.global::<State>().checking {
        return;
    }
    let catalog_revision = cx.global::<State>().catalog_revision;
    cx.update_global(|state: &mut State, _| state.checking = true);
    let query = cx.background_executor().spawn(async {
        (
            packages::installed(),
            crate::android::instance_store().and_then(|store| store.list()),
        )
    });
    cx.spawn(async move |cx| {
        let (installed, instances) = query.await;
        let _ = cx.update(|cx| {
            cx.update_global(|state: &mut State, _| {
                state.checking = false;
                state.lookup_failed = installed.is_err();
                match installed {
                    Ok(game) => state.installed = game,
                    Err(error) => tracing::warn!(%error, "Android installed Minecraft lookup failed"),
                }
                match instances {
                    Ok(catalog) if state.catalog_revision == catalog_revision => {
                        state.instance_lookup_failed = !catalog.unavailable.is_empty();
                        for unavailable in catalog.unavailable {
                            tracing::warn!(id = %unavailable.id, error = %unavailable.error, "Android instance unavailable");
                        }
                        state.instances = catalog.instances;
                    }
                    Ok(_) => {}
                    Err(error) => {
                        state.instance_lookup_failed = true;
                        tracing::warn!(%error, "Android instance catalog unavailable");
                    }
                }
                let present = match state.selected {
                    Some(Selection::Installed) => state.installed.is_some(),
                    Some(Selection::Archive(index)) => index < state.inspected.len(),
                    Some(Selection::Instance(id)) => state.instances.iter().any(|entry| entry.id() == id),
                    None => false,
                };
                if !present {
                    state.selected = state.instances.first().map(|entry| Selection::Instance(entry.id()))
                        .or_else(|| state.installed.as_ref().map(|_| Selection::Installed))
                        .or_else(|| (!state.inspected.is_empty()).then_some(Selection::Archive(0)));
                }
            });
            content::refresh(cx);
        });
    })
    .detach();
}

pub(crate) fn launch(expected: Option<i64>, cx: &mut App) {
    use crate::{core::bedrock_auth::AuthPhase, ui::state::bedrock_auth::BedrockAuthState};
    let account = &cx.global::<BedrockAuthState>().snapshot;
    if !matches!(
        account.phase,
        AuthPhase::SignedOut | AuthPhase::SignedIn | AuthPhase::Error
    ) {
        toast::push(cx, t!("Android.xbox_wait_before_launch"));
        return;
    }
    if account.retry_account().is_some() {
        toast::error(cx, t!("Android.xbox_handoff_unavailable"));
        return;
    }
    if cx.global::<State>().launching {
        return;
    }
    cx.update_global(|state: &mut State, _| state.launching = true);
    let job = cx
        .background_executor()
        .spawn(async move { packages::launch_installed(expected) });
    cx.spawn(async move |cx| {
        let result = job.await;
        let _ = cx.update(|cx| {
            cx.update_global(|state: &mut State, _| state.launching = false);
            let error = match result {
                Ok(packages::LaunchOutcome::HandedOff) => {
                    tracing::info!("Minecraft launch handed off to Android");
                    None
                }
                Ok(packages::LaunchOutcome::Missing) => Some(t!("Android.minecraft_not_installed")),
                Ok(packages::LaunchOutcome::Changed) => {
                    refresh(cx);
                    Some(t!("Android.launch_version_changed"))
                }
                Ok(packages::LaunchOutcome::UnknownSigner) => Some(t!("Android.launch_unverified")),
                Ok(packages::LaunchOutcome::Denied) => Some(t!("Android.launch_denied")),
                Ok(packages::LaunchOutcome::Unavailable) => Some(t!("Android.launch_unavailable")),
                Err(error) => {
                    tracing::warn!(%error, "Android Minecraft handoff failed");
                    Some(t!("Android.launch_unavailable"))
                }
            };
            if let Some(error) = error {
                toast::error(cx, error);
            }
        });
    })
    .detach();
}

/// One read-only projection for the two UIs; keys never refer to a filesystem path.
#[derive(Clone)]
pub(crate) struct VersionRow {
    pub id: Selection,
    pub name: SharedString,
    pub version: SharedString,
    pub caption: SharedString,
    pub can_launch: bool,
    pub signer_warning: bool,
}

impl VersionRow {
    pub fn icon(&self) -> crate::ui::hooks::local_versions::LaunchVersionIcon {
        crate::ui::hooks::local_versions::icon(None, self.name.as_ref())
    }
}

impl Selection {
    pub fn key(self) -> SharedString {
        match self {
            Self::Installed => "installed".into(),
            Self::Archive(index) => format!("archive-{index}").into(),
            Self::Instance(id) => format!("instance-{id}").into(),
        }
    }
}

pub(crate) fn version_count(cx: &App) -> usize {
    let state = cx.global::<State>();
    state.instances.len() + usize::from(state.installed.is_some()) + state.inspected.len()
}

pub(crate) fn loading(cx: &App) -> bool {
    cx.global::<State>().checking
}

pub(super) fn detail_open(cx: &App) -> bool {
    let state = cx.global::<State>();
    state.detail_open && state.selected.is_some()
}

pub(crate) fn selected(cx: &App) -> Option<Selection> {
    cx.global::<State>().selected
}

pub(crate) fn select(id: Selection, cx: &mut App) {
    cx.update_global(|state: &mut State, _| {
        state.selected = Some(id);
        state.detail_open = true;
    });
    content::refresh(cx);
}

pub(crate) fn version_at(cx: &App, index: usize) -> Option<VersionRow> {
    let state = cx.global::<State>();
    if let Some(instance) = state.instances.get(index) {
        return version(cx, Selection::Instance(instance.id()));
    }
    let remaining = index - state.instances.len();
    if state.installed.is_some() && remaining == 0 {
        version(cx, Selection::Installed)
    } else {
        version(
            cx,
            Selection::Archive(remaining - usize::from(state.installed.is_some())),
        )
    }
}

fn channel_caption(status: SharedString, version: &str, code: u64, signer: ArchiveSigner) -> SharedString {
    let channel = match editions::channel(version, code) {
        editions::Channel::Release => t!("Android.channel_release"),
        editions::Channel::Preview => t!("Android.channel_preview"),
        editions::Channel::Unknown => t!("Android.channel_unknown"),
    };
    let warning = match signer {
        ArchiveSigner::ThirdParty => Some(t!("Android.signer_third_party")),
        ArchiveSigner::Unverified => Some(t!("Android.signer_unverified")),
        ArchiveSigner::Mojang | ArchiveSigner::NotRecorded => None,
    };
    match warning {
        Some(warning) => format!("{status} · {channel} · {warning}").into(),
        None => format!("{status} · {channel}").into(),
    }
}

pub(crate) fn version(cx: &App, id: Selection) -> Option<VersionRow> {
    let state = cx.global::<State>();
    match id {
        Selection::Installed => {
            let installed = state.installed.as_ref()?;
            Some(VersionRow {
                id,
                name: format!("Minecraft {}", installed.version).into(),
                version: installed.version.clone().into(),
                caption: channel_caption(
                    t!("Android.system_install"), &installed.version,
                    u64::try_from(installed.version_code).unwrap_or_default(),
                    if !installed.signer.is_empty() && !installed.has_known_signer() {
                        ArchiveSigner::ThirdParty
                    } else {
                        ArchiveSigner::NotRecorded
                    },
                ),
                signer_warning: !installed.signer.is_empty() && !installed.has_known_signer(),
                can_launch: installed.has_known_signer() && installed.version_code > 0,
            })
        }
        Selection::Instance(instance_id) => {
            let instance = state
                .instances
                .iter()
                .find(|entry| entry.id() == instance_id)?;
            let signer = instance.archived_package().map_or(ArchiveSigner::NotRecorded, |archive| archive.signer);
            Some(VersionRow {
                id,
                name: instance
                    .display_name()
                    .map(SharedString::from)
                    .unwrap_or_else(|| {
                        format!(
                            "Minecraft {} · {}",
                            instance.game().version_name,
                            &instance_id.simple().to_string()[..8]
                        )
                        .into()
                    }),
                version: instance.game().version_name.clone().into(),
                caption: channel_caption(t!("Android.isolated_instance"),
                    &instance.game().version_name, instance.game().version_code, signer),
                signer_warning: matches!(signer, ArchiveSigner::ThirdParty | ArchiveSigner::Unverified),
                can_launch: false,
            })
        }
        Selection::Archive(index) => {
            let row = state.inspected.get(index)?;
            Some(VersionRow {
                id,
                name: row.name.clone(),
                version: row.version.clone(),
                caption: if row.version.is_empty() {
                    t!("Android.package_unreadable")
                } else {
                    t!("Android.package_not_imported")
                },
                signer_warning: false,
                can_launch: false,
            })
        }
    }
}

pub(crate) fn activate_selection(cx: &mut App) {
    let state = cx.global::<State>();
    match state.selected {
        Some(Selection::Installed) => match state.installed.as_ref() {
            Some(game) if game.has_known_signer() && game.version_code > 0 => {
                launch(Some(game.version_code), cx);
            }
            Some(_) => open_manage(cx),
            None => refresh(cx),
        },
        Some(Selection::Archive(_) | Selection::Instance(_)) => open_manage(cx),
        None if !state.checking => {
            cx.open_url("https://play.google.com/store/apps/details?id=com.mojang.minecraftpe");
        }
        None => {}
    }
}

fn open_manage(cx: &mut App) {
    cx.update_global(|state: &mut State, _| state.detail_open = state.selected.is_some());
    cx.update_global(|state: &mut super::ManagePageState, _| {
        state.tab = super::ManageTab::Statistics;
        state.tab_anim_started_at = None;
    });
    crate::ui::navigation::navigate_to(cx, crate::ui::navigation::AppRoute::Manage);
}

fn version_row(colors: &ThemeColors, row: VersionRow, active: bool) -> Div {
    use super::layout::{VersionRowContent, version_badge, version_row_frame};
    let id = row.id;
    let image = row.icon();
    let (background, foreground) = if id == Selection::Installed {
        (
            Hsla {
                a: 0.15,
                ..colors.text_secondary
            },
            colors.text_secondary,
        )
    } else if matches!(id, Selection::Instance(_)) {
        (
            Hsla {
                a: 0.14,
                ..colors.accent
            },
            colors.accent,
        )
    } else {
        (
            Hsla {
                a: 0.13,
                ..colors.danger
            },
            colors.danger,
        )
    };
    version_row_frame(
        super::layout::version_row(
            colors,
            VersionRowContent {
                id: ElementId::from((ElementId::from("android-game-version"), id.key())),
                name: row.name,
                version: row.version,
                icon: image.into(),
                loaders: Vec::new(),
                badges: vec![version_badge(row.caption, background, foreground)],
                selected: active,
            },
        )
        .on_click(move |_, _, cx| select(id, cx)),
    )
}

pub(super) fn instance_renamed(instance: crate::android::instances::Instance, cx: &mut App) {
    cx.update_global(|state: &mut State, _| {
        state.catalog_revision = state.catalog_revision.wrapping_add(1);
        if let Some(entry) = state
            .instances
            .iter_mut()
            .find(|row| row.id() == instance.id())
        {
            *entry = instance;
        }
    });
}

pub(super) fn render_sidebar(
    colors: &ThemeColors,
    scroll: ScrollHandle,
    compact: bool,
    cx: &mut Context<super::ManagePageView>,
) -> Div {
    let state = cx.global::<State>();
    let checking = state.checking;
    let lookup_failed = state.lookup_failed;
    let catalog_failed = state.instance_lookup_failed;
    let selected = state.selected;
    let manage = cx.global::<super::ManagePageState>();
    let query = manage.search_query.trim().to_lowercase();
    let rows: Vec<_> = (0..version_count(cx))
        .filter_map(|i| version_at(cx, i))
        .filter(|row| {
            row.name.to_lowercase().contains(&query) || row.version.to_lowercase().contains(&query)
        })
        .collect();
    let count = rows.len();
    let row_colors = *colors;
    let edge_scroll = scroll.clone();
    let list = uniform_list(
        "manage-version-list",
        count,
        cx.processor(move |_, range: std::ops::Range<usize>, _, _| {
            range
                .map(|index| {
                    let row = &rows[index];
                    version_row(&row_colors, row.clone(), selected == Some(row.id))
                })
                .collect()
        }),
    )
    .with_sizing_behavior(ListSizingBehavior::Auto)
    .with_item_height(px(super::shared::MANAGE_VERSION_ROW_PITCH_PX))
    .track_scroll(UniformListScrollHandle::with_base_handle(scroll))
    .flex_1()
    .min_h(px(0.))
    .min_w(px(0.))
    .on_scroll_wheel(move |event, window, cx| {
        super::shared::clamp_scroll_at_edges(&edge_scroll, event, window, cx)
    });

    use super::shared::sidebar_icon_button;
    let input = cx
        .global::<super::ManagePageState>()
        .search_input
        .as_ref()
        .map_or_else(
            || div().h(px(32.)).into_any_element(),
            |input| super::layout::render_toolbar_search_input(input, colors),
        );
    let tools = super::layout::version_toolbar(
        input,
        [
            sidebar_icon_button("manage-import-version", lucide_gpui::icon!(plus), colors)
                .on_click(|_, window, cx| pick(window, cx))
                .into_any_element(),
            sidebar_icon_button(
                "manage-refresh-version",
                lucide_gpui::icon!(refresh_cw),
                colors,
            )
            .on_click(|_, _, cx| refresh(cx))
            .into_any_element(),
        ],
    );
    crate::ui::components::page_shell::split_sidebar_panel(colors)
        .when(compact, |panel| panel.w_full())
        .p(px(10.))
        .flex()
        .flex_col()
        .gap(px(8.))
        .child(tools)
        .when(checking && count == 0, |panel| {
            panel.child(super::shared::render_version_loading_rows(colors, 6))
        })
        .when(lookup_failed, |div| {
            div.child(t!("Android.launch_unavailable"))
        })
        .when(catalog_failed, |panel| {
            panel.child(
                div()
                    .text_size(px(12.))
                    .text_color(colors.danger)
                    .child(t!("Android.instance_catalog_unavailable")),
            )
        })
        .when(count == 0 && !checking, |div| {
            div.child(
                super::empty_state(
                    colors,
                    "images/manage/empty.svg",
                    t!("ManagePage.no_versions"),
                    t!("Android.package_hint"),
                )
                .h(px(200.)),
            )
        })
        .when(count > 0, |panel| panel.child(list))
}

#[derive(Debug)]
enum RuntimeCheck {
    Checking,
    Inspected(crate::android::instances::runtime::Inputs),
    Failed,
}

fn check_runtime(id: uuid::Uuid, cx: &mut App) {
    if cx.global::<State>().runtime_check.as_ref().is_some_and(|(_, state)| {
        matches!(state, RuntimeCheck::Checking)
    }) {
        return;
    }
    cx.update_global(|state: &mut State, _| state.runtime_check = Some((id, RuntimeCheck::Checking)));
    let job = cx.background_executor().spawn(async move {
        use crate::android::instances::{Abi, runtime};
        let abi = match std::env::consts::ARCH {
            "aarch64" => Abi::Arm64V8a,
            "arm" => Abi::ArmeabiV7a,
            "x86_64" => Abi::X86_64,
            "x86" => Abi::X86,
            _ => anyhow::bail!("unsupported Android architecture"),
        };
        runtime::inspect(&crate::android::instance_store()?.load(id)?, abi)
    });
    cx.spawn(async move |cx| {
        let state = match job.await {
            Ok(inputs) => RuntimeCheck::Inspected(inputs),
            Err(error) => {
                tracing::warn!(%error, "inspect Android game host inputs");
                RuntimeCheck::Failed
            }
        };
        let _ = cx.update(|cx| cx.update_global(|global: &mut State, _| {
            global.runtime_check = Some((id, state));
        }));
    }).detach();
}

pub(super) fn render_details(
    colors: &ThemeColors,
    manage: &super::ManagePageState,
    tabs: AnyElement,
    asset_search: Option<&Entity<crate::ui::components::input::InputState>>,
    compact: bool,
    cx: &mut Context<super::ManagePageView>,
) -> Div {
    let state = cx.global::<State>();
    let selected = state.selected.and_then(|id| version(cx, id));
    let mut shell = crate::ui::components::page_shell::split_content_panel(colors);
    let tab = manage.tab;
    if let Some(row) = selected {
        let launch_code = state
            .installed
            .as_ref()
            .and_then(|installed| row.can_launch.then_some(installed.version_code))
            .filter(|_| !state.launching);
        let rename = if let Selection::Instance(id) = row.id {
            Some(
                super::shared::toolbar_glyph_button(
                    "manage-rename-version-btn",
                    lucide_gpui::icon!(file_pen_line),
                    colors,
                )
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.open_android_rename_dialog(id, window, cx);
                }))
                .into_any_element(),
            )
        } else {
            None
        };
        let status_badge = if row.signer_warning {
            super::common::tonal_badge(colors, row.caption, colors.danger)
        } else if matches!(row.id, Selection::Instance(_)) {
            super::common::tonal_badge(colors, row.caption, colors.stat_green_text)
        } else {
            super::common::subtle_badge(colors, row.caption)
        };
        let meta = div()
            .flex()
            .items_center()
            .gap(px(6.))
            .flex_shrink_0()
            .when(!row.version.is_empty(), |d| {
                d.child(super::common::subtle_badge(colors, row.version))
            })
            .child(status_badge);
        let actions = div()
            .flex()
            .items_center()
            .gap(px(12.))
            .when_some(launch_code, |d, code| {
                d.child(
                    super::shared::toolbar_glyph_button(
                        "android-version-launch",
                        lucide_gpui::icon!(play),
                        colors,
                    )
                    .on_click(move |_, _, cx| launch(Some(code), cx)),
                )
            });
        let (heading_meta, stacked_meta) = if compact {
            (div(), Some(meta))
        } else {
            (meta, None)
        };
        let heading = super::layout::version_heading(colors, row.name, rename, heading_meta, stacked_meta);
        let heading = if compact {
            div().flex_1().min_w(px(0.)).flex().items_center().gap(px(10.))
                .child(div().flex_none().child(
                    super::common::secondary_button(colors, "android-manage-back", t!("common.back"))
                        .on_click(|_, _, cx| {
                            cx.update_global(|state: &mut State, _| state.detail_open = false);
                        }),
                ))
                .child(heading)
        } else {
            heading
        };
        shell = shell.child(super::layout::version_heading_row(heading, actions));
    }
    let state = cx.global::<State>();
    let shell = shell.child(super::layout::tab_bar_row(tabs));
    if let Some(Selection::Instance(id)) = state.selected
        && matches!(tab, super::ManageTab::Map | super::ManageTab::ResourcePack | super::ManageTab::Mod)
    {
        return shell.child(content::render(id, manage, colors, asset_search, compact, cx));
    }
    if state.selected == Some(Selection::Installed) && tab == super::ManageTab::Map {
        return shell.child(
            div()
                .id("android-installed-worlds-access")
                .flex_1().min_h(px(0.)).overflow_y_scroll().p(px(16.))
                .flex().flex_col().gap(px(8.))
                .child(super::common::card_title(colors, t!("Android.installed_worlds_title")))
                .child(div().text_size(px(13.)).whitespace_normal()
                    .text_color(colors.text_secondary).child(t!("Android.installed_worlds_restricted")))
                .child(div().flex().child(
                    super::common::secondary_button(colors, "android-installed-worlds-help", t!("Android.installed_worlds_help"))
                        .on_click(|_, _, cx| cx.open_url(
                            "https://help.minecraft.net/hc/en-us/articles/26883028637965-Save-a-Backup-of-Minecraft-Bedrock-Edition-Worlds-on-Android",
                        )),
                )),
        );
    }
    if tab != super::ManageTab::Statistics {
        return shell.child(
            div()
                .flex_1()
                .min_h(px(0.))
                .px(px(16.))
                .child(super::empty_state(
                    colors,
                    "images/manage/empty.svg",
                    t!("Android.manage_assets_title"),
                    if matches!(state.selected, Some(Selection::Instance(_))) {
                        t!("Android.instance_runtime_unavailable")
                    } else {
                        t!("Android.manage_assets_unavailable")
                    },
                )),
        );
    }

    let (status, error) = match state.selected {
        Some(Selection::Installed) => {
            let known = state
                .installed
                .as_ref()
                .is_some_and(packages::Installed::has_known_signer);
            if known {
                (t!("Android.package_known_signer"), false)
            } else {
                (t!("Android.launch_unverified"), true)
            }
        }
        Some(Selection::Archive(index)) => state.inspected.get(index).map_or_else(
            || (t!("Android.package_unreadable"), true),
            |row| (row.detail.clone(), row.version.is_empty()),
        ),
        Some(Selection::Instance(id)) => {
            let archive = state
                .instances
                .iter()
                .find(|entry| entry.id() == id)
                .and_then(|entry| entry.archived_package());
            match archive {
                Some(archive) => {
                    let stored = t!("Android.package_stored",
                        name = &archive.source_name, parts = archive.parts.to_string());
                    match archive.signer {
                        ArchiveSigner::ThirdParty => (
                            format!("{stored} · {}", t!("Android.package_third_party_warning")).into(), true,
                        ),
                        ArchiveSigner::Unverified => (
                            format!("{stored} · {}", t!("Android.package_unverified_warning")).into(), true,
                        ),
                        ArchiveSigner::NotRecorded => (
                            format!("{stored} · {}", t!("Android.package_signer_not_recorded")).into(), false,
                        ),
                        ArchiveSigner::Mojang => (stored, false),
                    }
                }
                None => (t!("Android.instance_runtime_unavailable"), false),
            }
        }
        None => (t!("Android.package_hint"), false),
    };

    let runtime_instance = match state.selected {
        Some(Selection::Instance(id)) => state.instances.iter()
            .any(|entry| entry.id() == id && entry.archived_package().is_some()).then_some(id),
        _ => None,
    };
    let runtime_busy = state.runtime_check.as_ref().is_some_and(|(_, state)| matches!(state, RuntimeCheck::Checking));
    let runtime_panel = runtime_instance.map(|id| {
        let status = state.runtime_check.as_ref().filter(|(target, _)| *target == id)
            .map(|(_, current)| match current {
                RuntimeCheck::Checking => t!("common.loading"),
                RuntimeCheck::Inspected(inputs) => t!("Android.runtime_check_result",
                    abi = inputs.abi.name(), parts = inputs.parts.to_string(),
                    resources = inputs.resource_parts.to_string(), engine = inputs.engine_part.as_str()),
                RuntimeCheck::Failed => t!("Android.runtime_check_failed"),
            });
        div().flex().flex_col().gap(px(8.)).child(
            div().flex().child(
                super::common::secondary_button(colors, "android-runtime-check", t!("Android.runtime_check"))
                    .when(!runtime_busy, |button| button.on_click(move |_, _, cx| check_runtime(id, cx)))
                    .when(runtime_busy, |button| button.opacity(0.55)),
            )
        ).when_some(status, |panel, status| {
            panel.child(div().text_size(px(13.)).whitespace_normal()
                .text_color(colors.text_secondary).child(status))
        })
    });
    shell.child(
        div()
            .id("android-version-details")
            .flex_1()
            .min_h(px(0.))
            .min_w(px(0.))
            .overflow_y_scroll()
            .px(px(18.))
            .py(px(12.))
            .flex()
            .flex_col()
            .gap(px(12.))
            .child(
                crate::ui::components::page_shell::glass_card(colors)
                    .flex_shrink_0()
                    .p(px(14.))
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .child(super::common::card_title(colors, t!("Android.package_title")))
                    .child(
                        div()
                            .text_size(px(13.))
                            .text_color(if error { colors.danger } else { colors.text_secondary })
                            .whitespace_normal()
                            .child(status),
                    )
                    .children(runtime_panel),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap(px(8.))
                    .child(
                        super::common::secondary_button(
                            colors,
                            "android-package-pick",
                            if state.picking {
                                t!("Android.package_checking")
                            } else {
                                t!("Android.package_import")
                            },
                        )
                        .on_click(|_, window, cx| pick(window, cx)),
                    )
                    .child(
                        super::common::secondary_button(
                            colors,
                            "android-package-play",
                            t!("Android.get_minecraft"),
                        )
                        .on_click(|_, _, cx| {
                            cx.open_url(
                                "https://play.google.com/store/apps/details?id=com.mojang.minecraftpe",
                            )
                        }),
                    ),
            ),
    )
}

/// Re-resolves labels for the currently selected instance after a locale change.
pub(crate) fn refresh_content_locale(cx: &mut App) {
    content::refresh(cx);
}
