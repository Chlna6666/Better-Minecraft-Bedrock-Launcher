use super::*;
use crate::ui::components::dropdown::{Dropdown, DropdownOption};

const SERVER_ROW_PITCH_PX: f32 = 77.;

#[derive(Clone, PartialEq, Eq)]
pub(super) struct ServerListSignature {
    pub(super) servers_ptr: usize,
    pub(super) servers_len: usize,
    pub(super) selected_gdk_user: Option<SharedString>,
    pub(super) query: SharedString,
}

#[derive(Default)]
pub(super) struct ServerListRenderCache {
    pub(super) signature: Option<ServerListSignature>,
    filtered_indices: Rc<[usize]>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ServerField {
    Name,
    Address,
    Port,
}

impl ServerField {
    fn is_valid(self, value: &str) -> bool {
        match self {
            Self::Name | Self::Address => !value.trim().is_empty(),
            Self::Port => value.trim().parse::<u16>().is_ok_and(|port| port != 0),
        }
    }
}

#[derive(Clone)]
pub(super) struct ServerEditorDialogState {
    pub(super) version: ManagedVersionEntry,
    pub(super) config: ManageVersionConfig,
    pub(super) selected_gdk_user: Option<SharedString>,
    pub(super) editing_key: Option<SharedString>,
    pub(super) name_input: Entity<InputState>,
    pub(super) address_input: Entity<InputState>,
    pub(super) port_input: Entity<InputState>,
    pub(super) pending: bool,
    validation: Option<(ServerField, SharedString)>,
    _input_subscriptions: Rc<[Subscription; 3]>,
}

impl ManagePageView {
    pub(super) fn refresh_servers(&mut self, cx: &mut Context<Self>) {
        data::invalidate_server_motds(&cx.global::<ManagePageState>().servers);
        self.refresh_snapshot(snapshots::Kind::Server, cx);
    }
    pub(super) fn request_delete_server(
        &mut self,
        entry: ManageServerEntry,
        cx: &mut Context<Self>,
    ) {
        let state = cx.global::<ManagePageState>();
        let Some(version) = state.selected().cloned() else {
            return;
        };
        let _i18n = cx.global::<I18n>().clone();
        self.confirm_dialog = Some(ConfirmDialogState {
            title: t!("ManagePage.server_delete"),
            description: t!(
                "ManagePage.server_delete_confirm",
                name = &entry.name,
                address = &entry.address
            ),
            confirm_label: t!("ManagePage.server_delete"),
            danger: true,
            pending: false,
            action: ConfirmAction::DeleteServer {
                version,
                config: state.version_config.clone(),
                selected_gdk_user: state.selected_gdk_user.clone(),
                entry,
            },
        });
        cx.notify();
    }

    pub(super) fn open_add_server_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (version, config, selected_gdk_user) = {
            let state = cx.global::<ManagePageState>();
            let Some(version) = state.selected().cloned() else {
                return;
            };
            (
                version,
                state.version_config.clone(),
                state.selected_gdk_user.clone(),
            )
        };
        let Some(name_input) =
            create_text_input(window, cx, t!("ManagePage.server_name").as_ref(), "")
        else {
            return;
        };
        let Some(address_input) =
            create_text_input(window, cx, t!("ManagePage.server_address_placeholder").as_ref(), "")
        else {
            return;
        };
        let Some(port_input) =
            create_text_input(window, cx, t!("ManagePage.server_port").as_ref(), "19132")
        else {
            return;
        };
        let input_subscriptions = Rc::new([
            Self::observe_server_validation(cx, &name_input, ServerField::Name),
            Self::observe_server_validation(cx, &address_input, ServerField::Address),
            Self::observe_server_validation(cx, &port_input, ServerField::Port),
        ]);
        self.server_editor_dialog = Some(ServerEditorDialogState {
            version,
            config,
            selected_gdk_user,
            editing_key: None,
            name_input,
            address_input,
            port_input,
            pending: false,
            validation: None,
            _input_subscriptions: input_subscriptions,
        });
        cx.notify();
    }

    pub(super) fn open_edit_server_dialog(
        &mut self,
        entry: ManageServerEntry,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (version, config, selected_gdk_user) = {
            let state = cx.global::<ManagePageState>();
            let Some(version) = state.selected().cloned() else {
                return;
            };
            (
                version,
                state.version_config.clone(),
                state.selected_gdk_user.clone(),
            )
        };
        let Some(name_input) = create_text_input(
            window,
            cx,
            t!("ManagePage.server_name").as_ref(),
            entry.name.as_ref(),
        ) else {
            return;
        };
        let Some(address_input) = create_text_input(
            window,
            cx,
            t!("ManagePage.server_address").as_ref(),
            entry.address.as_ref(),
        ) else {
            return;
        };
        let Some(port_input) = create_text_input(
            window,
            cx,
            t!("ManagePage.server_port").as_ref(),
            &entry.port.to_string(),
        ) else {
            return;
        };
        let input_subscriptions = Rc::new([
            Self::observe_server_validation(cx, &name_input, ServerField::Name),
            Self::observe_server_validation(cx, &address_input, ServerField::Address),
            Self::observe_server_validation(cx, &port_input, ServerField::Port),
        ]);
        self.server_editor_dialog = Some(ServerEditorDialogState {
            version,
            config,
            selected_gdk_user,
            editing_key: Some(entry.key),
            name_input,
            address_input,
            port_input,
            pending: false,
            validation: None,
            _input_subscriptions: input_subscriptions,
        });
        cx.notify();
    }

    fn observe_server_validation(
        cx: &mut Context<Self>,
        input: &Entity<InputState>,
        field: ServerField,
    ) -> Subscription {
        cx.subscribe(input, move |this, input, event: &InputEvent, cx| {
            if !matches!(event, InputEvent::Change)
                || !field.is_valid(input.read(cx).value().as_ref())
            {
                return;
            }
            let Some(dialog) = this.server_editor_dialog.as_mut() else {
                return;
            };
            let current = match field {
                ServerField::Name => &dialog.name_input,
                ServerField::Address => &dialog.address_input,
                ServerField::Port => &dialog.port_input,
            };
            if *current == input
                && dialog
                    .validation
                    .as_ref()
                    .is_some_and(|(invalid, _)| *invalid == field)
            {
                dialog.validation = None;
                cx.notify();
            }
        })
    }

    pub(super) fn close_server_editor_dialog(&mut self, cx: &mut Context<Self>) {
        self.server_editor_dialog = None;
        cx.notify();
    }

    pub(super) fn save_server_editor_dialog(&mut self, cx: &mut Context<Self>) {
        let _i18n = cx.global::<I18n>().clone();
        let Some(dialog) = self.server_editor_dialog.as_mut() else {
            return;
        };
        if dialog.pending {
            return;
        }

        let name = dialog.name_input.read(cx).value().to_string();
        let address = dialog.address_input.read(cx).value().to_string();
        if name.trim().is_empty() {
            dialog.validation = Some((ServerField::Name, t!("ManagePage.server_name_required")));
            cx.notify();
            return;
        }
        if address.trim().is_empty() {
            dialog.validation = Some((
                ServerField::Address,
                t!("ManagePage.server_address_required"),
            ));
            cx.notify();
            return;
        }
        let port_text = dialog.port_input.read(cx).value().to_string();
        let port = match port_text.trim().parse::<u16>() {
            Ok(port) if port != 0 => port,
            Ok(_) => {
                dialog.validation =
                    Some((ServerField::Port, t!("ManagePage.server_port_positive")));
                cx.notify();
                return;
            }
            Err(error) => {
                dialog.validation = Some((
                    ServerField::Port,
                    t!("ManagePage.server_port_invalid", error = &error),
                ));
                cx.notify();
                return;
            }
        };

        dialog.validation = None;
        let version = dialog.version.clone();
        let config = dialog.config.clone();
        let selected_gdk_user = dialog.selected_gdk_user.clone();
        let editing_key = dialog.editing_key.clone();
        let editing = editing_key.is_some();
        let task_result = if let Some(key) = editing_key {
            data::start_update_server(
                &version,
                &config,
                selected_gdk_user.as_ref().map(SharedString::as_ref),
                key.to_string(),
                name,
                address,
                port,
            )
        } else {
            data::start_add_server(
                &version,
                &config,
                selected_gdk_user.as_ref().map(SharedString::as_ref),
                name,
                address,
                port,
            )
        };

        match task_result {
            Ok((task_id, path)) => {
                self.server_editor_dialog = None;
                watch_resource_mutation(
                    task_id,
                    if editing {
                        t!("ManagePage.server_saved")
                    } else {
                        t!("ManagePage.server_added")
                    },
                    ResourceChange::Server {
                        key: self.last_servers_signature.clone(),
                        path,
                    },
                    cx,
                );
            }
            Err(error) => {
                if let Some(dialog) = self.server_editor_dialog.as_mut() {
                    dialog.pending = false;
                }
                toast::error(cx, SharedString::from(error));
            }
        }
        cx.notify();
    }
}

impl ServerListSignature {
    pub(super) fn from_state(state: &ManagePageState) -> Self {
        Self {
            servers_ptr: state.servers.as_ref().as_ptr() as usize,
            servers_len: state.servers.len(),
            selected_gdk_user: state.selected_gdk_user.clone(),
            query: SharedString::from(state.server_search_query.trim().to_string()),
        }
    }
}

impl ServerListRenderCache {
    pub(super) fn clear(&mut self) {
        self.signature = None;
        self.filtered_indices = Rc::from([]);
    }

    pub(super) fn refresh(&mut self, state: &ManagePageState) -> bool {
        let signature = ServerListSignature::from_state(state);
        if self.signature.as_ref() == Some(&signature) {
            return false;
        }
        self.filtered_indices = build_filtered_server_indices(state, &signature).into();
        self.signature = Some(signature);
        true
    }

    pub(super) fn filtered_indices(&self) -> Rc<[usize]> {
        Rc::clone(&self.filtered_indices)
    }
}

fn cmp_ascii_case_insensitive(left: &str, right: &str) -> std::cmp::Ordering {
    left.bytes()
        .map(|byte| byte.to_ascii_lowercase())
        .cmp(right.bytes().map(|byte| byte.to_ascii_lowercase()))
}

pub(super) fn build_filtered_server_indices(
    state: &ManagePageState,
    signature: &ServerListSignature,
) -> Vec<usize> {
    let query = signature.query.as_ref();
    let mut indices = Vec::with_capacity(state.servers.len());
    for (index, server) in state.servers.iter().enumerate() {
        if query.is_empty()
            || text_contains_query(&server.name, &query)
            || text_contains_query(&server.address, &query)
        {
            indices.push(index);
        }
    }
    indices.sort_by(|left, right| {
        let left = &state.servers[*left];
        let right = &state.servers[*right];
        cmp_ascii_case_insensitive(left.name.as_ref(), right.name.as_ref())
            .then_with(|| left.address.as_ref().cmp(right.address.as_ref()))
            .then_with(|| left.port.cmp(&right.port))
    });
    indices
}
pub(super) fn render_server_list(
    colors: &ThemeColors,
    version: &ManagedVersionEntry,
    state: &ManagePageState,
    filtered_indices: Rc<[usize]>,
    scroll_handle: &ScrollHandle,
    window: &mut Window,
    cx: &mut Context<ManagePageView>,
) -> AnyElement {
    if state.gdk_users_loading && state.gdk_users.is_empty() && version.is_gdk() {
        return empty_state(
            colors,
            "images/manage/empty.svg",
            t!("AssetManager.user_scan_title"),
            t!("AssetManager.user_scan_hint"),
        )
        .into_any_element();
    }

    if version.is_gdk() && state.selected_gdk_user.is_none() {
        return empty_state(
            colors,
            "images/manage/empty.svg",
            t!("AssetManager.user_scan_empty_title"),
            t!("AssetManager.user_scan_empty_hint"),
        )
        .into_any_element();
    }

    if state.servers_loading && state.servers.is_empty() {
        use crate::ui::components::skeleton::{static_block, text_lines, skeleton_text};
        let c = *colors;
        return loading_viewport(
            "manage-server-loading-reference",
            window.viewport_size().height,
            SERVER_ROW_PITCH_PX,
            cx,
            move |index| {
                h_stack().h(px(SERVER_ROW_PITCH_PX)).w_full().items_center()
                    .px(px(19.)).gap(px(15.)).border_b_1().border_color(c.border)
                    .child(static_block(px(38.), px(38.), px(9.), c.text_secondary, 0.1))
                    .child(div().flex_1().child(skeleton_text(
                        format!("server-preview-{index}").into(),
                        text_lines(&c, &[(112., 12.), (160., 10.)], px(8.)),
                    )))
                    .child(static_block(px(30.), px(21.), px(8.), c.text_secondary, 0.1))
            },
        ).into_any_element();
    }

    if let Some(error) = state.servers_error.clone() {
        return error_panel(colors, error);
    }

    if filtered_indices.is_empty() {
        return empty_state(
            colors,
            "images/manage/empty.svg",
            t!("AssetManager.empty_server"),
            t!("AssetManager.empty_server_hint"),
        )
        .into_any_element();
    }

    let colors = colors.clone();
    let entries = state.servers.clone();
    let motds = state.server_motd.clone();
    let count = filtered_indices.len();
    let handle = UniformListScrollHandle::with_base_handle(scroll_handle.clone());
    let scroll_handle_for_event = scroll_handle.clone();
    let border = colors.border;
    let paper = colors.paper;

    // GPUI supplies the materialization range from the current viewport.
    // The factory owns only the immutable data it actually needs.
    let list = uniform_list(
        "manage-server-list-scroll",
        count,
        cx.processor(move |_, range: std::ops::Range<usize>, _, cx| {
            range
                .map(|virtual_index| {
                    let entry = &entries[filtered_indices[virtual_index]];
                    div()
                        .w_full()
                        .h(px(SERVER_ROW_PITCH_PX))
                        .flex_none()
                        .child(render_server_row(&colors, entry, motds.get(&entry.key), virtual_index != 0, cx))
                        .into_any_element()
                })
                .collect()
        }),
    )
    .with_sizing_behavior(ListSizingBehavior::Auto)
    .with_item_height(px(SERVER_ROW_PITCH_PX))
    .track_scroll(handle)
    .w_full()
    .h_full()
    .min_h(px(0.))
    .min_w(px(0.))
    .on_scroll_wheel(move |event, window, cx| {
        clamp_scroll_at_edges(&scroll_handle_for_event, event, window, cx);
    });

    div().w_full().min_w(px(0.)).min_h(px(0.))
        .flex_1()
        .max_h(px(SERVER_ROW_PITCH_PX * count as f32 + 2.))
        .rounded(px(16.)).overflow_hidden()
        .border_1().border_color(border).bg(paper)
        .child(list).into_any_element()
}
pub(super) fn render_server_row(
    colors: &ThemeColors,
    entry: &ManageServerEntry,
    motd_status: Option<&ManageServerMotdStatus>,
    separated: bool,
    cx: &mut Context<ManagePageView>,
) -> Stateful<Div> {
    let _i18n = cx.global::<I18n>();
    let key = entry.key.clone();
    let mut badges = div()
        .flex()
        .items_center()
        .gap(px(6.))
        .overflow_hidden()
        .flex_shrink_0();
    let mut error_text = None;

    let motd_line = match motd_status {
        Some(ManageServerMotdStatus::Online(motd)) => {
            if let Some(version) = motd.version.clone() {
                badges = badges.child(subtle_badge(colors, version));
            }
            if let (Some(online), Some(max)) = (motd.players_online, motd.players_max) {
                badges = badges.child(subtle_badge(colors, format!("{online}/{max}")));
            }
            if let Some(latency) = motd.latency_ms {
                badges = badges.child(subtle_badge(
                    colors,
                    t!("ManagePage.server_latency", latency = latency),
                ));
            }
            Some(if let Some(line_2) = motd.line_2.clone() {
                SharedString::from(format!("{} {}", motd.line_1, line_2))
            } else {
                motd.line_1.clone()
            })
        }
        Some(ManageServerMotdStatus::Loading) => {
            badges = badges.child(subtle_badge(colors, t!("ManagePage.server_querying")));
            None
        }
        Some(ManageServerMotdStatus::Offline(error)) => {
            badges = badges.child(subtle_badge(colors, t!("ManagePage.server_offline")));
            error_text = Some(error.clone());
            None
        }
        None => {
            badges = badges.child(subtle_badge(colors, t!("ManagePage.server_not_queried")));
            None
        }
    };

    let row_owner = cx.entity().downgrade();
    let actions = Dropdown::with_trigger(
        SharedString::from(format!("manage-server-more-{}", entry.key)),
        colors,
        px(34.),
        px(34.),
        t!("Library.more"),
        vec![
            DropdownOption::from(t!("ManagePage.server_edit")),
            DropdownOption::from(t!("common.refresh")),
            DropdownOption::from(t!("ManagePage.server_delete")),
        ],
        usize::MAX,
        true,
        |c, _, _, _, _, _| {
            div().size_full().rounded(px(10.)).flex().items_center().justify_center()
                .hover(|this| this.bg(c.surface_hover))
                .child(crate::ui::components::icon::themed_icon(lucide_gpui::icon!(ellipsis), 16., c.text_primary))
                .into_any_element()
        },
        move |choice, window, cx| {
            let entry = resolve_server_by_key(cx.global::<ManagePageState>(), &key);
            if let Some(entry) = entry {
                let _ = row_owner.update(cx, |this, cx| match choice {
                    0 => this.open_edit_server_dialog(entry, window, cx),
                    1 => this.request_server_motds(vec![ManageServerMotdTarget::from(&entry)], cx),
                    2 => this.request_delete_server(entry, cx),
                    _ => {}
                });
            }
        },
    );
    let title = div()
        .flex_1()
        .min_w(px(0.))
        .overflow_hidden()
        .whitespace_nowrap()
        .text_ellipsis()
        .text_size(px(13.))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(colors.text_primary)
        .child(entry.name.clone());
    let address = if entry.address.contains(':') {
        format!(
            "[{}]:{}",
            entry.address.trim_matches(['[', ']']),
            entry.port
        )
    } else if entry.port == 19132 {
        entry.address.to_string()
    } else {
        format!("{}:{}", entry.address, entry.port)
    };
    let has_motd_line = motd_line.is_some();

    div().id(SharedString::from(format!("manage-server-row-{}", entry.key)))
        .w_full().h(px(SERVER_ROW_PITCH_PX)).flex_none()
        .when(separated, |row| row.border_t_1().border_color(colors.border))
        .px(px(19.))
        .flex()
        .items_center()
        .gap(px(15.))
        .child(
            div()
                .w(px(38.))
                .h(px(38.))
                .rounded(px(crate::ui::theme::tokens::radius::MD))
                .bg(colors.surface_hover)
                .flex()
                .items_center()
                .justify_center()
                .child(
                    svg()
                        .path(lucide_gpui::icon!(server))
                        .w(px(16.))
                        .h(px(16.))
                        .text_color(colors.text_secondary),
                ),
        )
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .flex()
                .flex_col()
                .gap(px(4.))
                .child(title)
                .child(
                    div()
                        .truncate()
                        .text_size(px(12.))
                        .text_color(colors.text_secondary)
                        .child(address),
                )
                .child(
                    div()
                        .overflow_hidden()
                        .when_some(motd_line, |this, text| {
                            this.child(
                                MinecraftFormattedText::new(text, colors)
                                    .text_size(px(11.))
                                    .line_height(relative(1.2))
                                    .color(colors.text_secondary)
                                    .wrap(false),
                            )
                        })
                        .when(!has_motd_line, |this| {
                            this.when_some(error_text, |this, error| {
                                this.child(
                                    div()
                                        .whitespace_nowrap()
                                        .text_ellipsis()
                                        .text_size(px(11.))
                                        .text_color(colors.danger)
                                        .child(error),
                                )
                            })
                        }),
                ),
        )
        .child(badges)
        .child(actions)
}
pub(super) fn render_server_editor_dialog(
    dialog: &ServerEditorDialogState,
    colors: &ThemeColors,
    _i18n: &I18n,
    view_handle: WeakEntity<ManagePageView>,
    body_inset: Pixels,
) -> AnyElement {
    let editing = dialog.editing_key.is_some();
    let dismiss_handle = view_handle.clone();
    let dismiss = Rc::new(move |cx: &mut App| {
        let _ = dismiss_handle.update(cx, |this, cx| {
            if this
                .server_editor_dialog
                .as_ref()
                .is_some_and(|dialog| dialog.pending)
            {
                return;
            }
            this.close_server_editor_dialog(cx);
        });
    });

    let input_row = |label: SharedString, input: &Entity<InputState>, last: bool| {
        h_stack()
            .min_h(px(if last { 58. } else { 59. }))
            .items_center()
            .justify_between()
            .gap(px(12.))
            .when(!last, |row| row.border_b_1().border_color(colors.border))
            .child(div().min_w(px(0.)).text_size(px(13.)).child(label))
            .child(
                Input::new(input)
                    .neutral_shell()
                    .w(px(210.))
                    .max_w(relative(0.56)),
            )
    };

    let title = if editing {
        t!("ManagePage.server_edit")
    } else {
        t!("ManagePage.server_add")
    };
    let close = dismiss.clone();
    let save = view_handle;
    let waiting = dialog.pending;
    let actions = colors.system_actions();
    let panel = crate::ui::components::dialog::container(colors, px(472.))
        .child(crate::ui::components::dialog::title_bar(
            colors,
            title,
            move |cx| close(cx),
        ).when(body_inset == px(16.), |header| header.h(px(61.))))
        .child(
            v_stack()
                .px(body_inset)
                .pt(px(6.))
                .pb(px(18.))
                .child(input_row(
                    t!("ManagePage.server_label_name"),
                    &dialog.name_input,
                    false,
                ))
                .child(input_row(
                    t!("ManagePage.server_label_address"),
                    &dialog.address_input,
                    false,
                ))
                .child(input_row(
                    t!("ManagePage.server_port"),
                    &dialog.port_input,
                    true,
                ))
                .when_some(dialog.validation.as_ref(), |body, (_, message)| {
                    body.child(
                        div()
                            .pt(px(6.))
                            .text_size(px(13.))
                            .text_color(colors.danger)
                            .whitespace_normal()
                            .child(message.clone()),
                    )
                }),
        )
        .child(crate::ui::components::dialog::actions(
            colors,
            Empty,
            primary_button(
                &actions,
                "manage-server-editor-save",
                if waiting {
                    t!("ManagePage.server_saving")
                } else {
                    t!("common.save")
                },
            )
            .min_w(px(76.))
            .h(px(34.))
            .tab_stop(!waiting)
            .opacity(if waiting { 0.65 } else { 1. })
            .when(!waiting, |button| {
                button.on_click(move |_, _, cx| {
                    let _ = save.update(cx, |this, cx| this.save_server_editor_dialog(cx));
                })
            }),
        ).when(body_inset == px(16.), |footer| footer.py(px(12.)).min_h(px(59.))));
    modal::dismissible_layer(
        panel,
        colors.backdrop,
        dismiss,
        modal::DismissOptions::default(),
    )
}

#[cfg(test)]
mod form_validation_tests {
    use super::ServerField;

    #[test]
    fn required_fields_and_port_range_match_save_validation() {
        assert!(!ServerField::Name.is_valid(" "));
        assert!(!ServerField::Address.is_valid(""));
        assert!(ServerField::Address.is_valid("::1"));
        for invalid in ["", "0", "-1", "65536", "19132.0", "abc"] {
            assert!(!ServerField::Port.is_valid(invalid));
        }
        for valid in ["1", "19132", " 65535 "] {
            assert!(ServerField::Port.is_valid(valid));
        }
    }
}
