use super::*;
use crate::ui::{
    components::{
        button::command,
        dropdown::{self, Dropdown, DropdownOption, DropdownOverlayState},
        icon::themed_icon,
        input::Input,
    },
    state::theme::ThemeState,
    theme::ThemeColors,
};
use gpui::prelude::FluentBuilder as _;

pub(super) fn reason(error: Failure) -> SharedString {
    match error {
        Failure::Network => t!("CloudSaves.network_error"),
        Failure::Authentication => t!("CloudSaves.login_error"),
        Failure::Endpoint => t!("CloudSaves.endpoint_error"),
        Failure::Response => t!("CloudSaves.response_error"),
        Failure::AlreadyExists => t!("CloudSaves.exists"),
        Failure::Storage => t!("CloudSaves.storage_error"),
        Failure::UnsafePath => t!("CloudSaves.path_error"),
        Failure::Busy => t!("CloudSaves.in_use"),
        Failure::InvalidWorld => t!("CloudSaves.world_error"),
        Failure::InvalidArchive | Failure::Integrity => t!("CloudSaves.invalid"),
        Failure::Limit => t!("CloudSaves.limit"),
        Failure::Changed => t!("CloudSaves.changed"),
        Failure::CopyChanged => t!("CloudSaves.copy_changed"),
        Failure::Profile => t!("CloudSaves.profile_error"),
        Failure::SnapshotName => t!("CloudSaves.snapshot_name_error"),
    }
}

pub(super) fn content(title: SharedString, detail: SharedString, c: &ThemeColors) -> Div {
    div()
        .flex()
        .flex_col()
        .flex_1()
        .min_w(px(0.))
        .gap(px(3.))
        .child(
            div()
                .truncate()
                .text_size(px(14.))
                .font_weight(FontWeight::MEDIUM)
                .child(title),
        )
        .child(
            div()
                .truncate()
                .text_size(px(12.))
                .text_color(c.text_secondary)
                .child(detail),
        )
}

impl Manager {
    fn storage_row(&self, c: &ThemeColors, cx: &Context<Self>) -> Div {
        let storage = cx.global::<StorageSessions>();
        let can_connect = self.profile.is_some() && storage.connection.is_none() && !storage.busy;
        let status = if storage.busy {
            t!("CloudSaves.working")
        } else if let Some(error) = storage.error {
            reason(error)
        } else if storage.connection.is_some() {
            t!("CloudSaves.ready")
        } else if self.profile.is_some() {
            t!("CloudSaves.disconnected")
        } else {
            t!("CloudSaves.setup_in_settings")
        };
        let title = self
            .profile
            .as_ref()
            .map(|profile| {
                format!(
                    "{} · {}",
                    profile.name,
                    storage_settings::provider(&profile.destination)
                )
                .into()
            })
            .unwrap_or_else(|| t!("CloudSaves.no_selection"));
        let (title, status) = if self.view == CloudView::Simulated && self.profile.is_none() {
            (
                t!("CloudSaves.simulated"),
                self.simulated_source.clone().unwrap_or(status),
            )
        } else {
            (title, status)
        };
        div()
            .flex()
            .items_center()
            .w_full()
            .gap(px(8.))
            .flex_none()
            .py(px(8.))
            .child(themed_icon(
                lucide_gpui::icon!(cloud),
                20.,
                c.text_secondary,
            ))
            .child(content(title, status, c))
            .when(can_connect, |row| {
                row.child(
                    command(c, "cloud-connect", true)
                        .child(t!("CloudSaves.connect"))
                        .when(!self.busy, |button| {
                            button.on_click(cx.listener(|_, _, w, cx| {
                                StorageSessions::connect(w, cx);
                            }))
                        }),
                )
            })
            .when(
                !can_connect
                    && self.view != CloudView::Local
                    && (self.connection(cx).is_some()
                        || self.view == CloudView::Simulated && self.profile.is_none()),
                |row| {
                    row.child(
                        command(c, "cloud-refresh", false)
                            .child(t!("common.refresh"))
                            .when(!self.busy && !storage.busy, |button| {
                                button.on_click(cx.listener(|s, _, w, cx| {
                                    s.refresh_view(w, cx);
                                }))
                            }),
                    )
                },
            )
            .child(
                command(c, "cloud-open-settings", false)
                    .child(themed_icon(
                        lucide_gpui::icon!(settings_2),
                        16.,
                        c.text_secondary,
                    ))
                    .child(t!("CloudSaves.settings_title"))
                    .on_click(cx.listener(|s, _, _, cx| {
                        s.pending = None;
                        let host = s.host;
                        cx.defer(move |cx| open_settings(host, cx));
                        cx.notify();
                    })),
            )
    }

    fn entries(&self, c: &ThemeColors, cx: &mut Context<Self>) -> AnyElement {
        let storage = cx.global::<StorageSessions>();
        let message = if self.gdk && self.target.user_id.is_none() {
            Some(t!("CloudSaves.select_player"))
        } else if self.view != CloudView::Local && storage.busy {
            Some(t!("CloudSaves.working"))
        } else if self.view != CloudView::Local
            && self.profile.is_some()
            && storage.connection.is_none()
        {
            Some(t!("CloudSaves.connect_hint"))
        } else if self.busy {
            self.status.clone()
        } else {
            self.error.map(reason)
        };
        if let Some(message) = message.filter(|_| match self.view {
            CloudView::Local => self.worlds.is_empty(),
            CloudView::Remote => self.history.is_empty(),
            CloudView::Simulated => self.simulated_worlds.is_empty(),
            CloudView::Xbox => self.xbox_worlds.is_empty(),
        }) {
            return div()
                .flex_1()
                .flex()
                .items_center()
                .justify_center()
                .text_color(c.text_secondary)
                .child(message)
                .into_any_element();
        }
        if self.view == CloudView::Xbox {
            return self.xbox_entries(c, cx);
        }
        if self.view == CloudView::Simulated {
            return self.simulated_entries(c, cx);
        }
        let remote = self.view == CloudView::Remote;
        let count = if remote {
            self.history.len()
        } else {
            self.worlds.len()
        };
        if count == 0 {
            let msg = if remote {
                if self.connection(cx).is_none() {
                    t!("CloudSaves.setup_in_settings")
                } else if !self.history_loaded {
                    t!("CloudSaves.history_unloaded")
                } else {
                    t!("CloudSaves.empty")
                }
            } else if self.gdk && self.target.user_id.is_none() {
                t!("CloudSaves.select_player")
            } else {
                t!("AssetManager.empty_map")
            };
            return div()
                .flex_1()
                .flex()
                .items_center()
                .justify_center()
                .text_color(c.text_secondary)
                .flex_col()
                .gap(px(12.))
                .child(themed_icon(
                    lucide_gpui::icon!(folder_open),
                    32.,
                    c.text_secondary,
                ))
                .child(msg)
                .into_any_element();
        }
        let c = *c;
        let row_height = px(if remote { 72. } else { 62. });
        let enabled = self.connection(cx).is_some() && !self.busy;
        uniform_list(
            if remote {
                "cloud-remote"
            } else {
                "cloud-local"
            },
            count,
            cx.processor(move |s, range: std::ops::Range<usize>, _, cx| {
                range
                    .filter_map(|index| {
                        let (title, description, stats_line, action) = if remote {
                            let entry = s.history.get(index)?;
                            let (label, stats_line, action) = if let Some(stats) =
                                &entry.incremental
                            {
                                let delta = stats.delta.map(|d| {
                                    let sign = if d > 0 {
                                        "+"
                                    } else if d < 0 {
                                        "−"
                                    } else {
                                        ""
                                    };
                                    format!("{sign}{}", format_bytes(d.unsigned_abs()))
                                });
                                let size = t!(
                                    "CloudSaves.snapshot_size",
                                    size = format_bytes(stats.bytes)
                                );
                                let delta = delta
                                    .map(|d| t!("CloudSaves.snapshot_delta", amount = d))
                                    .unwrap_or_else(|| t!("CloudSaves.snapshot_first"));
                                let amount = format_bytes(stats.transferred);
                                let transfer = if matches!(
                                    s.profile.as_ref().map(|p| &p.destination),
                                    Some(Destination::Folder(_))
                                ) {
                                    t!("CloudSaves.snapshot_local", amount = amount)
                                } else {
                                    t!("CloudSaves.snapshot_transfer", amount = amount)
                                };
                                (
                                    entry.date.clone(),
                                    Some(SharedString::from(format!(
                                        "{size}  ·  {delta}  ·  {transfer}"
                                    ))),
                                    t!("CloudSaves.restore_directory"),
                                )
                            } else {
                                let checksum = entry.sha256.chars().take(12).collect::<String>();
                                (
                                    format!("{}  ·  MCWORLD  ·  SHA-256  {checksum}…", entry.date),
                                    None,
                                    t!("CloudSaves.save_copy"),
                                )
                            };
                            (
                                entry.title.clone().into(),
                                SharedString::from(label),
                                stats_line,
                                action,
                            )
                        } else {
                            let world = s.worlds.get(index)?;
                            let label = world.date.clone().unwrap_or_else(|| {
                                world
                                    .path
                                    .file_name()
                                    .unwrap_or_default()
                                    .to_string_lossy()
                                    .to_string()
                                    .into()
                            });
                            (world.title.clone(), label, None, t!("CloudSaves.back_up"))
                        };
                        let mut button = command(&c, ("cloud-item", index), false)
                            .h(px(32.))
                            .child(action);
                        if enabled {
                            button = button.on_click(cx.listener(move |s, _, window, cx| {
                                if s.busy
                                    || s.connection(cx).is_none()
                                    || remote != (s.view == CloudView::Remote)
                                {
                                    return;
                                }
                                if remote {
                                    if let Some(row) = s.history.get(index).cloned() {
                                        s.choose_copy_folder(row, window, cx);
                                    }
                                } else {
                                    s.open_backup(index, window, cx);
                                }
                            }));
                        } else {
                            button = button.opacity(0.42).tab_stop(false).cursor_default();
                        }
                        Some(
                            div()
                                .flex()
                                .items_center()
                                .w_full()
                                .h(row_height)
                                .gap(px(12.))
                                .pr(px(10.))
                                .border_b_1()
                                .border_color(c.border)
                                .child(themed_icon(
                                    if remote {
                                        lucide_gpui::icon!(archive)
                                    } else {
                                        lucide_gpui::icon!(map)
                                    },
                                    18.,
                                    c.text_secondary,
                                ))
                                .child(content(title, description, &c).when_some(
                                    stats_line,
                                    |col, line| {
                                        col.child(
                                            div()
                                                .truncate()
                                                .text_size(px(12.))
                                                .text_color(c.text_secondary)
                                                .child(line),
                                        )
                                    },
                                ))
                                .child(button),
                        )
                    })
                    .collect()
            }),
        )
        .with_item_height(row_height)
        .with_sizing_behavior(ListSizingBehavior::Auto)
        .flex_1()
        .min_h(px(0.))
        .w_full()
        .into_any_element()
    }

    fn xbox_entries(&self, c: &ThemeColors, cx: &mut Context<Self>) -> AnyElement {
        let count = self.xbox_worlds.len();
        if count == 0 {
            let msg = if self.xbox_loaded {
                t!("CloudSaves.xbox_empty")
            } else {
                t!("CloudSaves.xbox_loading")
            };
            return div()
                .flex_1()
                .flex()
                .items_center()
                .justify_center()
                .text_color(c.text_secondary)
                .flex_col()
                .gap(px(12.))
                .child(themed_icon(
                    lucide_gpui::icon!(folder_open),
                    32.,
                    c.text_secondary,
                ))
                .child(msg)
                .into_any_element();
        }
        let c = *c;
        let row_height = px(86.);
        let idle = !self.busy;
        let connected = self.connection(cx).is_some();
        uniform_list(
            "cloud-xbox",
            count,
            cx.processor(move |s, range: std::ops::Range<usize>, _, cx| {
                range
                    .filter_map(|index| {
                        let world = s.xbox_worlds.get(index)?.clone();
                        let detail = format!("{}  ·  {}", world.date(), world.world_id);
                        let stats = t!(
                            "CloudSaves.xbox_stats",
                            size = format_bytes(world.size),
                            files = world.blobs
                        );
                        let mut import = command(&c, ("xbox-import", index), false)
                            .h(px(32.))
                            .child(t!("CloudSaves.xbox_import"));
                        if idle {
                            import = import.on_click(cx.listener(move |s, _, window, cx| {
                                if s.busy || s.view != CloudView::Xbox {
                                    return;
                                }
                                if let Some(world) = s.xbox_worlds.get(index).cloned() {
                                    s.run(Job::XboxImport(world), window, cx);
                                }
                            }));
                        } else {
                            import = import.opacity(0.42).tab_stop(false).cursor_default();
                        }
                        let mut backup = command(&c, ("xbox-backup", index), false)
                            .h(px(32.))
                            .child(t!("CloudSaves.xbox_backup"));
                        if idle && connected {
                            backup = backup.on_click(cx.listener(move |s, _, window, cx| {
                                if s.busy || s.view != CloudView::Xbox {
                                    return;
                                }
                                if let Some(world) = s.xbox_worlds.get(index).cloned()
                                    && let Some(conn) = s.connection(cx).cloned()
                                {
                                    s.run(Job::XboxBackup(conn, world), window, cx);
                                }
                            }));
                        } else {
                            backup = backup.opacity(0.42).tab_stop(false).cursor_default();
                        }
                        let mut export = command(&c, ("xbox-export", index), false)
                            .h(px(32.))
                            .child(t!("CloudSaves.xbox_export"));
                        if idle {
                            export = export.on_click(cx.listener(move |s, _, window, cx| {
                                if s.busy || s.view != CloudView::Xbox {
                                    return;
                                }
                                if let Some(world) = s.xbox_worlds.get(index).cloned() {
                                    s.choose_export_folder(world, window, cx);
                                }
                            }));
                        } else {
                            export = export.opacity(0.42).tab_stop(false).cursor_default();
                        }
                        Some(
                            div()
                                .flex()
                                .items_center()
                                .w_full()
                                .h(row_height)
                                .gap(px(12.))
                                .pr(px(10.))
                                .border_b_1()
                                .border_color(c.border)
                                .child(themed_icon(
                                    lucide_gpui::icon!(cloud),
                                    18.,
                                    c.text_secondary,
                                ))
                                .child(
                                    content(world.title.clone().into(), detail.into(), &c).child(
                                        div()
                                            .truncate()
                                            .text_size(px(12.))
                                            .text_color(c.text_secondary)
                                            .child(stats),
                                    ),
                                )
                                .child(
                                    h_stack()
                                        .flex_none()
                                        .gap(px(6.))
                                        .child(import)
                                        .child(backup)
                                        .child(export),
                                ),
                        )
                    })
                    .collect()
            }),
        )
        .with_item_height(row_height)
        .with_sizing_behavior(ListSizingBehavior::Auto)
        .flex_1()
        .min_h(px(0.))
        .w_full()
        .into_any_element()
    }

    fn simulated_entries(&self, c: &ThemeColors, cx: &mut Context<Self>) -> AnyElement {
        let count = self.simulated_worlds.len();
        if count == 0 {
            let msg = if self.simulated_loaded {
                t!("CloudSaves.simulated_empty")
            } else {
                t!("CloudSaves.simulated_loading")
            };
            return div()
                .flex_1()
                .flex()
                .items_center()
                .justify_center()
                .text_color(c.text_secondary)
                .flex_col()
                .gap(px(12.))
                .child(themed_icon(
                    lucide_gpui::icon!(folder_open),
                    32.,
                    c.text_secondary,
                ))
                .child(msg)
                .into_any_element();
        }
        let c = *c;
        let row_height = px(86.);
        let idle = !self.busy;
        let connected = self.connection(cx).is_some();
        uniform_list(
            "cloud-simulated",
            count,
            cx.processor(move |s, range: std::ops::Range<usize>, _, cx| {
                range
                    .filter_map(|index| {
                        let world = s.simulated_worlds.get(index)?.clone();
                        let detail = format!("{}  ·  {}", world.date(), world.world_id);
                        let stats = t!(
                            "CloudSaves.xbox_stats",
                            size = format_bytes(world.size),
                            files = world.blobs
                        );
                        let mut import = command(&c, ("simulated-import", index), false)
                            .h(px(32.))
                            .child(t!("CloudSaves.simulated_import"));
                        if idle {
                            import = import.on_click(cx.listener(move |s, _, window, cx| {
                                if s.busy || s.view != CloudView::Simulated {
                                    return;
                                }
                                if let Some(world) = s.simulated_worlds.get(index).cloned() {
                                    s.run(Job::SimulatedImport(world), window, cx);
                                }
                            }));
                        } else {
                            import = import.opacity(0.42).tab_stop(false).cursor_default();
                        }
                        let mut backup = command(&c, ("simulated-backup", index), false)
                            .h(px(32.))
                            .child(t!("CloudSaves.simulated_backup"));
                        if idle && connected {
                            backup = backup.on_click(cx.listener(move |s, _, window, cx| {
                                if s.busy || s.view != CloudView::Simulated {
                                    return;
                                }
                                if let Some(world) = s.simulated_worlds.get(index).cloned()
                                    && let Some(conn) = s.connection(cx).cloned()
                                {
                                    s.run(Job::SimulatedBackup(conn, world), window, cx);
                                }
                            }));
                        } else {
                            backup = backup.opacity(0.42).tab_stop(false).cursor_default();
                        }
                        let mut export = command(&c, ("simulated-export", index), false)
                            .h(px(32.))
                            .child(t!("CloudSaves.simulated_export"));
                        if idle {
                            export = export.on_click(cx.listener(move |s, _, window, cx| {
                                if s.busy || s.view != CloudView::Simulated {
                                    return;
                                }
                                if let Some(world) = s.simulated_worlds.get(index).cloned() {
                                    s.choose_simulated_export_folder(world, window, cx);
                                }
                            }));
                        } else {
                            export = export.opacity(0.42).tab_stop(false).cursor_default();
                        }
                        Some(
                            div()
                                .flex()
                                .items_center()
                                .w_full()
                                .h(row_height)
                                .gap(px(12.))
                                .pr(px(10.))
                                .border_b_1()
                                .border_color(c.border)
                                .child(themed_icon(
                                    lucide_gpui::icon!(cloud),
                                    18.,
                                    c.text_secondary,
                                ))
                                .child(
                                    content(world.title.clone().into(), detail.into(), &c).child(
                                        div()
                                            .truncate()
                                            .text_size(px(12.))
                                            .text_color(c.text_secondary)
                                            .child(stats),
                                    ),
                                )
                                .child(
                                    h_stack()
                                        .flex_none()
                                        .gap(px(6.))
                                        .child(import)
                                        .child(backup)
                                        .child(export),
                                ),
                        )
                    })
                    .collect()
            }),
        )
        .with_item_height(row_height)
        .with_sizing_behavior(ListSizingBehavior::Auto)
        .flex_1()
        .min_h(px(0.))
        .w_full()
        .into_any_element()
    }

    fn player_picker(&self, c: &ThemeColors, cx: &Context<Self>) -> impl IntoElement {
        let selected = self
            .players
            .iter()
            .position(|player| self.target.user_id.as_ref() == Some(&player.folder));
        let label = selected
            .map(|index| self.players[index].label.clone())
            .unwrap_or_else(|| t!("CloudSaves.select_player"));
        let options = self
            .players
            .iter()
            .map(|p| DropdownOption {
                label: p.label.clone(),
                detail: (!p.folder.eq_ignore_ascii_case("shared")).then(|| p.folder.clone()),
            })
            .collect::<Vec<_>>();
        let folders = self
            .players
            .iter()
            .map(|p| p.folder.clone())
            .collect::<Vec<_>>();
        let weak = cx.entity().downgrade();
        Dropdown::new(
            "cloud-local-player",
            c,
            px(188.),
            label,
            options,
            selected.unwrap_or(usize::MAX),
            !self.busy
                && !cx.global::<StorageSessions>().busy
                && !self.players.is_empty()
                && self.root.is_some(),
            move |index, window, cx| {
                if let Some(id) = folders.get(index) {
                    let _ = weak.update(cx, |manager, cx| manager.select_player(id, window, cx));
                }
            },
        )
        .align_menu_end()
        .with_height(px(32.))
    }

    fn footer(&self, c: &ThemeColors, cx: &mut Context<Self>) -> Div {
        let footer = div()
            .flex_none()
            .w_full()
            .flex()
            .items_center()
            .gap(px(10.))
            .min_h(px(48.))
            .pt(px(10.))
            .border_t_1()
            .border_color(c.border);
        if let Some(backup) = &self.pending {
            return footer
                .flex_col()
                .items_stretch()
                .child(content(
                    t!("CloudSaves.confirm", name = &backup.world.title),
                    t!(
                        "CloudSaves.backup_target",
                        name = self.profile.as_ref().map_or("", |p| p.name.as_str())
                    ),
                    c,
                ))
                .child(
                    h_stack()
                        .items_center()
                        .gap(px(8.))
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.))
                                .child(Input::new(&backup.label).w_full().h(px(36.))),
                        )
                        .child(
                            command(c, "cloud-cancel", false)
                                .child(t!("common.cancel"))
                                .on_click(cx.listener(|s, _, _, cx| {
                                    s.pending = None;
                                    s.error = None;
                                    cx.notify();
                                })),
                        )
                        .child(
                            command(c, "cloud-confirm", true)
                                .child(t!("CloudSaves.confirm_button"))
                                .when(self.connection(cx).is_some(), |button| {
                                    button.on_click(
                                        cx.listener(|s, _, w, cx| s.confirm_backup(w, cx)),
                                    )
                                }),
                        ),
                )
                .when_some(self.error.map(reason), |footer, error| {
                    footer.child(div().text_size(px(12.)).text_color(c.danger).child(error))
                });
        }
        let message = self
            .error
            .map(reason)
            .or_else(|| self.status.clone())
            .unwrap_or_else(|| {
                if self.view == CloudView::Xbox {
                    t!("CloudSaves.xbox_tip")
                } else if self.view == CloudView::Simulated {
                    t!("CloudSaves.simulated_tip")
                } else if self.connection(cx).is_none() {
                    t!("CloudSaves.setup_in_settings")
                } else if self.view == CloudView::Remote {
                    t!("CloudSaves.restore_tip")
                } else {
                    t!("CloudSaves.backup_tip")
                }
            });
        footer
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .text_size(px(12.))
                    .text_color(if self.error.is_some() {
                        c.danger
                    } else {
                        c.text_secondary
                    })
                    .child(message),
            )
            .when(
                self.downloaded.is_some()
                    && self.error.is_none()
                    && !self.busy
                    && self.connection(cx).is_some(),
                |d| {
                    d.child(
                        command(c, "cloud-preview", true)
                            .child(t!("CloudSaves.preview"))
                            .on_click(cx.listener(|s, _, window, cx| {
                                if let Some((entry, path)) = s.downloaded.clone() {
                                    s.run(Job::Preview(entry, path), window, cx);
                                }
                            })),
                    )
                },
            )
    }
}

impl Render for Manager {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.busy && !cx.global::<StorageSessions>().busy {
            if let Some(id) = self.next_player.take() {
                self.select_player(&id, window, cx);
            }
            if !self.busy && std::mem::take(&mut self.refresh_requested) {
                self.refresh_view(window, cx);
            }
        }
        let c = cx.global::<ThemeState>().colors(window.animation_time());
        let tab = |view: CloudView, label: SharedString, n: usize| {
            let id = match view {
                CloudView::Local => "cloud-worlds-tab",
                CloudView::Remote => "cloud-history-tab",
                CloudView::Xbox => "cloud-xbox-tab",
                CloudView::Simulated => "cloud-simulated-tab",
            };
            let active = view == self.view;
            let loaded = match view {
                CloudView::Local => true,
                CloudView::Remote => self.history_loaded,
                CloudView::Simulated => self.simulated_loaded,
                CloudView::Xbox => self.xbox_loaded,
            };
            div()
                .id(id)
                .flex()
                .items_center()
                .h(px(36.))
                .px(px(4.))
                .border_b_2()
                .border_color(if active {
                    c.accent
                } else {
                    transparent_black()
                })
                .text_color(if active { c.accent } else { c.text_secondary })
                .font_weight(if active {
                    FontWeight::SEMIBOLD
                } else {
                    FontWeight::NORMAL
                })
                .child(if loaded {
                    format!("{label}  {n}")
                } else {
                    label.to_string()
                })
                .when(!self.busy && !active, |button| {
                    button
                        .cursor_pointer()
                        .on_click(cx.listener(move |s, _, _, cx| {
                            s.view = view;
                            s.pending = None;
                            s.downloaded = None;
                            s.status = None;
                            s.error = None;
                            s.refresh_requested = !loaded;
                            cx.notify();
                        }))
                })
        };
        let root = div()
            .relative()
            .flex()
            .flex_col()
            .size_full()
            .min_h(px(0.))
            .bg(c.bg)
            .text_color(c.text_primary)
            .text_size(px(13.))
            .px(px(24.))
            .py(px(16.))
            .gap(px(12.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .flex_none()
                    .gap(px(9.))
                    .child(
                        div()
                            .text_size(px(20.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(t!("CloudSaves.title")),
                    )
                    .child(
                        div()
                            .flex_1()
                            .truncate()
                            .text_color(c.text_secondary)
                            .child(self.target.instance_name.clone().unwrap_or_default()),
                    )
                    .when(self.gdk, |row| {
                        row.child(
                            div()
                                .text_color(c.text_secondary)
                                .child(t!("CloudSaves.player")),
                        )
                        .child(self.player_picker(&c, cx))
                    }),
            )
            .child(
                self.storage_row(&c, cx)
                    .opacity(if self.busy { 0.6 } else { 1. }),
            )
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(20.))
                    .border_b_1()
                    .border_color(c.border)
                    .child(tab(
                        CloudView::Local,
                        t!("CloudSaves.local"),
                        self.worlds.len(),
                    ))
                    .child(tab(
                        CloudView::Remote,
                        t!("CloudSaves.history"),
                        self.history.len(),
                    ))
                    .when(self.gdk, |row| {
                        row.child(tab(
                            CloudView::Simulated,
                            t!("CloudSaves.simulated"),
                            self.simulated_worlds.len(),
                        ))
                    }),
            )
            .child(self.entries(&c, cx))
            .child(self.footer(&c, cx));
        let menu = cx.global::<DropdownOverlayState>();
        let root = if dropdown::has_interactive_overlay(window, menu) {
            root.child(
                div()
                    .absolute()
                    .inset_0()
                    .child(dropdown::render_overlay(window, menu)),
            )
        } else {
            root
        };
        root.child(crate::ui::components::toast::window_layer(window, cx))
    }
}

fn format_bytes(bytes: u64) -> String {
    const UNITS: [(u64, &str); 4] = [
        (1 << 40, "TiB"),
        (1 << 30, "GiB"),
        (1 << 20, "MiB"),
        (1 << 10, "KiB"),
    ];
    for (scale, label) in UNITS {
        if bytes >= scale {
            return format!("{:.1} {label}", bytes as f64 / scale as f64);
        }
    }
    format!("{bytes} B")
}
