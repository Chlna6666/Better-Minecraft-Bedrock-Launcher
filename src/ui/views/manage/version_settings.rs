use super::ManagePageView;
use crate::ui::components::toggle_switch::ToggleSwitch;
use crate::ui::components::{
    button::command,
    dropdown::{Dropdown, DropdownOption},
    icon::themed_icon,
    scroll::ScrollableElement as _,
};
use crate::ui::theme::ThemeColors;
use crate::ui::views::manage::common::{ghost_button, primary_button};
use crate::ui::views::manage::state::{ManageVersionConfig, ManagedVersionEntry};
use gpui::prelude::FluentBuilder as _;
use gpui::*;

mod compatibility;
mod icon;
mod levilamina;

pub(super) use levilamina::render_dialog as render_loader_dialog;

const HOTKEY_OPTIONS: [&str; 5] = ["ALT", "CTRL", "SHIFT", "LWIN", "RWIN"];

#[derive(Clone)]
pub struct VersionSettingsModalState {
    pub version: ManagedVersionEntry,
    pub config: ManageVersionConfig,
    pub custom_cloud_enabled: bool,
    pub custom_cloud_isolate: bool,
    pub icon_source_path: Option<SharedString>,
    pub saving: bool,
    pub levilamina_loading: bool,
    pub levilamina_busy: bool,
    pub levilamina_error: Option<SharedString>,
    pub levilamina_versions: Vec<SharedString>,
    pub selected_levilamina_version: SharedString,
    pub levilamina_installation: crate::core::levilamina::LeviLaminaInstallation,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum VersionSettingsToggle {
    DebugConsole,
    EditorMode,
    DisableModLoading,
    EnableCosmetics,
    LockMouseOnLaunch,
    ShortcutSilentLaunch,
    CustomCloudEnabled,
    CustomCloudIsolate,
}

const TWO_COLUMN_BREAKPOINT: Pixels = px(940.);
pub(super) const PAGE_BOTTOM_INSET: Pixels = px(7.);
const ACTION_BAR_HEIGHT: Pixels = px(42.);

// Match the loading and live layouts without adding a second divider below
// the grouped controls. The scroll viewport never draws behind the actions.
fn settings_action_bar() -> Div {
    h_stack()
        .w_full()
        .h(ACTION_BAR_HEIGHT)
        .flex_none()
        .items_center()
        .gap(px(8.))
        .justify_end()
}

pub(super) fn render_page(
    state: &VersionSettingsModalState,
    colors: &ThemeColors,
    window: &mut Window,
    cx: &mut Context<ManagePageView>,
) -> AnyElement {
    use crate::core::version::platform::{BloaderSupport, bloader_support};
    use crate::ui::views::manage::state::ManagePageState;

    let view_handle = cx.entity().downgrade();
    let wide = window.viewport_size().width > TWO_COLUMN_BREAKPOINT;
    let is_gdk = state.version.is_gdk();
    let detected_version = if state.version.manifest_version.is_empty() {
        state.version.version.as_ref()
    } else {
        state.version.manifest_version.as_ref()
    };
    let physical_bloader = cfg!(windows)
        && !is_gdk
        && bloader_support(detected_version) == BloaderSupport::PhysicalModOnly;
    use crate::core::version::settings::LoaderMode;
    let use_bloader = state.config.loader_mode == LoaderMode::BLoader;
    let busy = state.saving || state.levilamina_busy;
    let different_draft = state.config != cx.global::<ManagePageState>().version_config;
    let mut instance = Vec::with_capacity(3);
    let rename = view_handle.clone();
    let rename_path = state.version.path.clone();
    let name = state.version.display_name();
    let name_button = command(&colors.system_actions(), "instance-settings-rename", false)
        .max_w(relative(0.58))
        .h(px(34.))
        .px(px(7.))
        .bg(transparent_black())
        .border_color(transparent_black())
        .text_color(colors.system_actions().accent_text)
        .child(div().min_w(px(0.)).truncate().child(name))
        .child(themed_icon(
            lucide_gpui::icon!(chevron_right),
            14.,
            colors.text_secondary,
        ))
        .tab_stop(!busy && !different_draft)
        .opacity(if busy || different_draft { 0.55 } else { 1. })
        .when(!busy && !different_draft, |button| {
            button.on_click(move |_, window, cx| {
                if cx
                    .global::<ManagePageState>()
                    .selected()
                    .is_some_and(|entry| entry.path == rename_path)
                {
                    let _ =
                        rename.update(cx, |this, cx| this.open_rename_version_dialog(window, cx));
                }
            })
        });
    instance.push(row(colors, t!("Catalog.name"), None, name_button).into_any_element());
    let live = cx
        .global::<ManagePageState>()
        .selected()
        .filter(|entry| entry.path == state.version.path)
        .unwrap_or(&state.version);
    instance.push(icon::render_row(state, live, colors, !busy).into_any_element());
    let files = view_handle.clone();
    let path = state.version.path.clone();
    instance.push(
        row(
            colors,
            t!("Library.path"),
            None,
            link_action(colors, "instance-settings-files", t!("Html.open")).on_click(
                move |_, _, cx| {
                    let _ = files.update(cx, |this, cx| {
                        this.show_locations(&path, cx);
                    });
                },
            ),
        )
        .into_any_element(),
    );

    if is_gdk {
        let state = cx.global::<ManagePageState>().clone();
        instance.push(
            row(
                colors,
                t!("GameOptions.account"),
                None,
                super::layout::render_gdk_dropdown(colors, &state, cx),
            )
            .into_any_element(),
        );
    }
    let edit = view_handle.clone();
    instance.push(
        row(
            colors,
            t!("GameOptions.title"),
            Some("options.txt".into()),
            link_action(colors, "game-options-open", t!("GameOptions.edit"))
                .on_click(move |_, window, cx| {
                    let _ = edit.update(cx, |this, cx| this.open_options(window, cx));
                }),
        )
        .into_any_element(),
    );
    let mut launch = Vec::new();
    if cfg!(any(windows, target_os = "linux")) && is_gdk && use_bloader {
        launch.extend(compatibility::data_rows(
            state,
            colors,
            view_handle.clone(),
            !busy,
        ));
    }
    if cfg!(windows) && is_gdk && use_bloader {
        launch.push(
            toggle_row(
                "settings-debug-console",
                colors,
                t!("InstanceSettings.debug_console"),
                state.config.enable_debug_console,
                VersionSettingsToggle::DebugConsole,
                view_handle.clone(),
                !busy,
            )
            .into_any_element(),
        );
    }
    if cfg!(windows) && supports_editor_mode(&state.version) {
        launch.push(
            toggle_row(
                "settings-editor-mode",
                colors,
                t!("VersionSettingsModal.editor_label"),
                state.config.editor_mode,
                VersionSettingsToggle::EditorMode,
                view_handle.clone(),
                !busy,
            )
            .into_any_element(),
        );
    }
    launch.push(
        toggle_row(
            "settings-shortcut-silent-launch",
            colors,
            t!("VersionSettingsModal.shortcut_silent_launch_label"),
            state.config.shortcut_silent_launch,
            VersionSettingsToggle::ShortcutSilentLaunch,
            view_handle.clone(),
            !busy,
        )
        .into_any_element(),
    );

    let mut loader = Vec::new();
    if cfg!(windows) && is_gdk {
        let owner = view_handle.clone();
        let path = state.version.path.clone();
        let installed = &state.levilamina_installation;
        let direct = installed.loader_version.is_some() && installed.preloader_version.is_some();
        let picker = crate::ui::components::game_install::loader_picker(
            colors, px(166.), state.config.loader_mode, direct, !busy,
            move |mode, cx| {
                let _ = owner.update(cx, |view, cx| {
                    let Some(draft) = view.version_settings_modal.as_mut()
                        .filter(|draft| draft.version.path == path && !draft.saving && !draft.levilamina_busy)
                    else { return };
                    draft.config.loader_mode = mode;
                    if mode != LoaderMode::BLoader {
                        draft.config.enable_redirection = false;
                    } else {
                        let saved = &cx.global::<ManagePageState>().version_config;
                        draft.config.enable_redirection = saved.enable_redirection;
                    }
                    cx.notify();
                });
            },
        );
        loader.push(row(colors, t!("LoaderMode.title"), Some(t!("LoaderMode.next_launch")), picker).into_any_element());
        loader.push(crate::ui::components::game_install::loader_notice(
            colors, state.config.loader_mode,
        ).into_any_element());
    }
    #[cfg(any(windows, target_os = "linux"))]
    if is_gdk && use_bloader
        && cx.global::<ManagePageState>().version_config.loader_mode == LoaderMode::BLoader
        && !busy
    {
        let instance = std::path::PathBuf::from(state.version.path.as_ref());
        loader.push(row(
            colors,
            t!("BLoaderRuntime.updateTask"),
            None,
            link_action(colors, "instance-bloader-check-update", t!("BLoaderRuntime.checkUpdate"))
                .on_click(move |_, _, _| {
                    crate::core::minecraft::launcher::bloader_checks::schedule_instance(instance.clone(), true);
                }),
        ).into_any_element());
    }
    if (is_gdk && use_bloader) || physical_bloader {
        loader.push(
            toggle_row(
                "settings-disable-mod-loading",
                colors,
                t!("VersionSettingsModal.disable_mod_loading_label"),
                state.config.disable_mod_loading,
                VersionSettingsToggle::DisableModLoading,
                view_handle.clone(),
                !busy,
            )
            .into_any_element(),
        );
        if cfg!(windows) && supports_capes(&state.version) {
            loader.push(
                toggle_row(
                    "settings-enable-cosmetics",
                    colors,
                    t!("VersionSettingsModal.enable_cosmetics_label"),
                    state.config.enable_cosmetics,
                    VersionSettingsToggle::EnableCosmetics,
                    view_handle.clone(),
                    !busy,
                )
                .into_any_element(),
            );
        }
    }
    if is_gdk && use_bloader {
        loader.push(
            toggle_row(
                "settings-custom-cloud-enabled",
                colors,
                t!("VersionSettingsModal.custom_cloud_enabled_label"),
                state.custom_cloud_enabled,
                VersionSettingsToggle::CustomCloudEnabled,
                view_handle.clone(),
                !busy,
            )
            .into_any_element(),
        );
        loader.push(
            toggle_row(
                "settings-custom-cloud-isolate",
                colors,
                t!("VersionSettingsModal.custom_cloud_isolate_label"),
                state.custom_cloud_isolate,
                VersionSettingsToggle::CustomCloudIsolate,
                view_handle.clone(),
                !busy,
            )
            .into_any_element(),
        );
    }
    if is_gdk {
        loader
            .push(levilamina::settings_row(state, colors, view_handle.clone()).into_any_element());
    }

    let left = v_stack()
        .w_full()
        .min_w(px(0.))
        .gap(px(24.))
        .child(group(
            colors,
            t!("InstanceSettings.group_instance"),
            instance,
        ))
        .when(cfg!(windows), |column| {
            column.child(group(
                colors,
                t!("InstanceSettings.group_mouse"),
                mouse_rows(state, colors, view_handle.clone(), !busy),
            ))
        });
    let right = v_stack()
        .w_full()
        .min_w(px(0.))
        .gap(px(24.))
        .child(group(colors, t!("InstanceSettings.group_launch"), launch))
        .when(!loader.is_empty(), |column| {
            column.child(group(
                colors,
                if is_gdk {
                    t!("InstanceSettings.group_loader")
                } else {
                    "BLoader".into()
                },
                loader,
            ))
        });
    let content = columns(left, right, wide);
    let cancel = view_handle.clone();
    let save = view_handle.clone();
    let dirty = different_draft || state.icon_source_path.is_some();
    let actions = settings_action_bar()
        .when(dirty && !state.saving, |bar| {
            bar.child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .truncate()
                    .text_size(px(12.))
                    .text_color(colors.text_secondary)
                    .child(t!("VersionSettingsModal.unsaved_changes")),
            )
        })
        .child(
            ghost_button(colors, "instance-settings-cancel", t!("common.cancel"))
                .tab_stop(!busy)
                .when(!busy, |button| {
                    button.on_click(move |_, _, cx| {
                        let _ = cancel.update(cx, |this, cx| this.close_version_settings(cx));
                    })
                }),
        )
        .child(
            primary_button(
                &colors.system_actions(),
                "instance-settings-save",
                if state.saving {
                    t!("common.saving")
                } else {
                    t!("VersionSettingsModal.save_changes")
                },
            )
            .tab_stop(!busy)
            .opacity(if busy { 0.65 } else { 1. })
            .when(!busy, |button| {
                button.on_click(move |_, _, cx| {
                    let _ = save.update(cx, |this, cx| this.save_version_settings(cx));
                })
            }),
        );
    v_stack()
        .size_full()
        .min_h(px(0.))
        .child(
            div()
                .id("instance-settings-page-scroll")
                .flex_1()
                .min_h(px(0.))
                .overflow_y_scrollbar()
                .child(content),
        )
        .child(actions)
        .into_any_element()
}

fn columns(left: Div, right: Div, wide: bool) -> Div {
    div()
        .w_full()
        .min_w(px(0.))
        .flex()
        .items_start()
        .gap(px(24.))
        .pb(px(22.))
        .when(!wide, |grid| grid.flex_col())
        .child(left.when(wide, |column| column.flex_1().w(px(0.))))
        .child(right.when(wide, |column| column.flex_1().w(px(0.))))
}

pub(super) fn render_loading(
    version: &ManagedVersionEntry,
    c: &ThemeColors,
    viewport: Size<Pixels>,
) -> AnyElement {
    use crate::core::version::platform::{BloaderSupport, bloader_support};
    use crate::ui::components::skeleton::{skeleton_text, static_block, text_lines};

    let platform = version.is_gdk();
    let version_text = if version.manifest_version.is_empty() {
        version.version.as_ref()
    } else {
        version.manifest_version.as_ref()
    };
    let has_native_loader = platform
        || (cfg!(windows) && bloader_support(version_text) == BloaderSupport::PhysicalModOnly);
    let make_row = |key: &'static str, index: usize, control_width: f32| {
        h_stack()
            .w_full()
            .min_w(px(0.))
            .min_h(px(61.))
            .items_center()
            .justify_between()
            .gap(px(12.))
            .px(px(19.))
            .py(px(9.))
            .child(skeleton_text(
                format!("instance-config-{key}-{index}").into(),
                text_lines(c, &[(88. + (index % 3) as f32 * 17., 10.)], px(0.)),
            ))
            .child(static_block(
                px(control_width),
                px(24.),
                px(9.),
                c.text_secondary,
                0.08,
            ))
            .into_any_element()
    };
    let rows = |key: &'static str, widths: &[f32]| {
        widths
            .iter()
            .enumerate()
            .map(|(i, width)| make_row(key, i, *width))
            .collect::<Vec<_>>()
    };
    let left = v_stack()
        .w_full()
        .min_w(px(0.))
        .gap(px(24.))
        .child(group(
            c,
            t!("InstanceSettings.group_instance"),
            rows("instance", &[78., 120., 56.]),
        ))
        .when(cfg!(windows), |column| {
            column.child(group(
                c,
                t!("InstanceSettings.group_mouse"),
                rows("mouse", &[42., 120., 120.]),
            ))
        });
    let mut launch = Vec::new();
    if cfg!(any(windows, target_os = "linux")) && platform {
        launch.extend([140., 164.]);
    }
    if cfg!(windows) && platform {
        launch.push(42.);
    }
    if cfg!(windows) && supports_editor_mode(version) {
        launch.push(42.);
    }
    launch.push(42.);
    let mut loader = Vec::new();
    if cfg!(windows) && platform {
        loader.push(166.);
    }
    if has_native_loader {
        loader.push(42.);
        if cfg!(windows) && supports_capes(version) {
            loader.push(42.);
        }
    }
    if platform {
        loader.push(104.);
    }
    let right = v_stack()
        .w_full()
        .min_w(px(0.))
        .gap(px(24.))
        .child(group(
            c,
            t!("InstanceSettings.group_launch"),
            rows("launch", &launch),
        ))
        .when(!loader.is_empty(), |column| {
            column.child(group(
                c,
                if platform {
                    t!("InstanceSettings.group_loader")
                } else {
                    "BLoader".into()
                },
                rows("loader", &loader),
            ))
        });
    v_stack()
        .size_full()
        .min_h(px(0.))
        .child(
            div()
                .flex_1()
                .min_h(px(0.))
                .overflow_hidden()
                .child(columns(left, right, viewport.width > TWO_COLUMN_BREAKPOINT)),
        )
        .child(
            settings_action_bar()
                .child(static_block(
                    px(58.),
                    px(34.),
                    px(10.),
                    c.text_secondary,
                    0.08,
                ))
                .child(static_block(
                    px(76.),
                    px(34.),
                    px(10.),
                    c.text_secondary,
                    0.12,
                )),
        )
        .into_any_element()
}

fn group(c: &ThemeColors, title: SharedString, rows: Vec<AnyElement>) -> Div {
    v_stack()
        .w_full()
        .min_w(px(0.))
        .gap(px(11.))
        .child(
            div()
                .text_size(px(17.))
                .line_height(px(23.))
                .font_weight(FontWeight::SEMIBOLD)
                .child(title),
        )
        .child(
            v_stack()
                .w_full()
                .min_w(px(0.))
                .rounded(px(16.))
                .border_1()
                .border_color(c.border)
                .bg(c.paper)
                .children(rows.into_iter().enumerate().map(|(index, row)| {
                    div()
                        .w_full()
                        .min_w(px(0.))
                        .when(index > 0, |line| line.border_t_1().border_color(c.border))
                        .child(row)
                })),
        )
}

fn row(
    c: &ThemeColors,
    title: SharedString,
    description: Option<SharedString>,
    control: impl IntoElement,
) -> Div {
    h_stack()
        .w_full()
        .min_w(px(0.))
        .min_h(px(61.))
        .items_center()
        .gap(px(12.))
        .px(px(19.))
        .py(px(9.))
        .child(
            v_stack()
                .flex_1()
                .min_w(px(0.))
                .gap(px(2.))
                .child(
                    div()
                        .min_w(px(0.))
                        .text_size(px(14.))
                        .line_height(px(19.))
                        .child(title),
                )
                .when_some(description, |label, description| {
                    label.child(
                        div()
                            .min_w(px(0.))
                            .truncate()
                            .text_size(px(12.))
                            .line_height(px(16.))
                            .text_color(c.text_secondary)
                            .child(description),
                    )
                }),
        )
        .child(control)
}

fn link_action(c: &ThemeColors, id: &'static str, label: SharedString) -> Stateful<Div> {
    command(&c.system_actions(), id, false)
        .h(px(34.))
        .px(px(7.))
        .rounded(px(8.))
        .bg(transparent_black())
        .border_color(transparent_black())
        .text_color(c.system_actions().accent_text)
        .child(label)
        .child(themed_icon(
            lucide_gpui::icon!(chevron_right),
            14.,
            c.text_secondary,
        ))
}

fn toggle_row(
    id: &'static str,
    c: &ThemeColors,
    title: SharedString,
    checked: bool,
    field: VersionSettingsToggle,
    view: WeakEntity<ManagePageView>,
    editable: bool,
) -> Div {
    row(
        c,
        title,
        None,
        ToggleSwitch::new(id, c, checked, move |cx| {
            if editable {
                let _ = view.update(cx, |this, cx| this.toggle_version_setting(field, cx));
            }
        }),
    )
}

fn mouse_rows(
    state: &VersionSettingsModalState,
    c: &ThemeColors,
    view: WeakEntity<ManagePageView>,
    editable: bool,
) -> Vec<AnyElement> {
    let current = HOTKEY_OPTIONS
        .iter()
        .position(|key| *key == state.config.unlock_mouse_hotkey.as_ref())
        .unwrap_or(0);
    let select = view.clone();
    let picker = Dropdown::new(
        "instance-settings-unlock-hotkey",
        c,
        px(116.),
        SharedString::from(HOTKEY_OPTIONS[current]),
        HOTKEY_OPTIONS
            .into_iter()
            .map(|key| DropdownOption::from(SharedString::from(key)))
            .collect(),
        current,
        editable,
        move |index, _, cx| {
            if let Some(key) = HOTKEY_OPTIONS.get(index) {
                let _ = select.update(cx, |this, cx| {
                    this.set_version_hotkey(SharedString::from(*key), cx)
                });
            }
        },
    )
    .with_height(px(34.));
    vec![
        toggle_row(
            "toggle-lock-mouse",
            c,
            t!("InstanceSettings.lock_mouse"),
            state.config.lock_mouse_on_launch,
            VersionSettingsToggle::LockMouseOnLaunch,
            view.clone(),
            editable,
        )
        .into_any_element(),
        row(
            c,
            t!("VersionSettingsModal.mouse_lock_hotkey_label"),
            None,
            picker,
        )
        .into_any_element(),
        row(
            c,
            t!("ManagePage.reduce_pixels"),
            None,
            link_action(
                c,
                "manage-settings-reduce-pixels",
                format!("{} px", state.config.reduce_pixels).into(),
            )
            .tab_stop(editable)
            .when(editable, |button| {
                button.on_click(move |_, window, cx| {
                    let _ = view.update(cx, |this, cx| this.open_reduce_pixels_prompt(window, cx));
                })
            }),
        )
        .into_any_element(),
    ]
}

pub fn supports_editor_mode(version: &ManagedVersionEntry) -> bool {
    is_version_at_least(version.version.as_ref(), "1.19.80.20")
}

pub fn supports_capes(version: &ManagedVersionEntry) -> bool {
    version.build_type() == crate::core::minecraft::paths::BuildType::Gdk
        || is_version_at_least(version.version.as_ref(), "1.21.0.0")
}

fn is_version_at_least(current: &str, baseline: &str) -> bool {
    let mut current_parts = current
        .split('.')
        .map(|part| part.parse::<u64>().unwrap_or(0));
    let mut baseline_parts = baseline
        .split('.')
        .map(|part| part.parse::<u64>().unwrap_or(0));

    for _ in 0..5 {
        let left = current_parts.next().unwrap_or(0);
        let right = baseline_parts.next().unwrap_or(0);
        match left.cmp(&right) {
            std::cmp::Ordering::Greater => return true,
            std::cmp::Ordering::Less => return false,
            std::cmp::Ordering::Equal => {}
        }
    }

    true
}
