//! Native plugin review used by the catalog and the isolated settings preview.
//! Only the permission body scrolls and crossfades. Identity and actions stay put.
use gpui::*;

use super::{dialog, icon::themed_icon, scroll::ScrollableElement as _, tooltip::Tooltip};
use crate::ui::theme::ThemeColors;

pub(crate) struct Header {
    pub title: SharedString,
    pub icon: AnyElement,
    pub name: SharedString,
    pub metadata: SharedString,
}

pub(crate) fn capability_name(capability: &crate::plugins::manifest::PluginCapability) -> SharedString {
    use crate::plugins::manifest::PluginCapability::*;
    match capability {
        UiPage => t!("PluginSettings.capability.ui_page"),
        UiWindow => t!("PluginSettings.capability.ui_window"),
        UiHook => t!("PluginSettings.capability.ui_hook"),
        EventGlobal => t!("PluginSettings.capability.event_global"),
        Toast => t!("PluginSettings.capability.toast"),
        NetworkHttp => t!("PluginSettings.capability.network_http"),
        ClipboardRead => t!("PluginSettings.capability.clipboard_read"),
        ClipboardWrite => t!("PluginSettings.capability.clipboard_write"),
        ExternalOpen => t!("PluginSettings.capability.external_open"),
        ResourceRead => t!("PluginSettings.capability.resource_read"),
        StorageKv => t!("PluginSettings.capability.storage_kv"),
        TaskProgress => t!("PluginSettings.capability.task_progress"),
        ConfigRead => t!("PluginSettings.capability.config_read"),
        ConfigWrite => t!("PluginSettings.capability.config_write"),
        DownloadStart => t!("PluginSettings.capability.download_start"),
        GameModCall => t!("PluginSettings.capability.game_mod_call"),
    }
}

pub(crate) fn permission_summary(colors: &ThemeColors, manifest: Option<&crate::plugins::manifest::PluginManifest>) -> Div {
    use super::skeleton;

    let explanation = if manifest.is_some() {
        t!("PluginSettings.review_note")
    } else {
        t!("PluginSettings.review_loading")
    };
    let value = |id: &'static str, text: Option<String>| -> AnyElement {
        match text {
            None => skeleton::skeleton_text(
                SharedString::from(format!("plugin-review-placeholder-{id}")),
                div().h(px(20.)).w_full().flex().items_center().child(
                    skeleton::static_block(px(0.), px(9.), px(4.), colors.text_secondary, 0.10)
                        .w(relative(0.63)).max_w(px(196.)),
                ),
            ),
            Some(text) if text.is_empty() => {
                notice(colors, t!("PluginSettings.project_none")).into_any_element()
            }
            Some(text) => {
                let label = notice(colors, text.into()).text_color(colors.text_primary);
                if id == "capabilities" && let Some(manifest) = manifest {
                    let ids = manifest.capabilities.iter().map(|cap| cap.as_str()).collect::<Vec<_>>().join(" · ");
                    return Tooltip::new(ids).attach(label.id("plugin-review-capabilities")).into_any_element();
                }
                label.into_any_element()
            }
        }
    };
    let capabilities = manifest.map(|m| m.capabilities.iter()
        .map(|cap| capability_name(cap).to_string()).collect::<Vec<_>>().join(" · "));
    let mut rows = permissions(colors, t!("PluginSettings.review_required"), explanation)
        .child(permission_row(colors, lucide_gpui::icon!(shield_check),
            t!("PluginSettings.review_capabilities"), value("capabilities", capabilities)))
        .child(permission_row(colors, lucide_gpui::icon!(network),
            t!("PluginSettings.project_network"), value("network", manifest.map(|m| m.permissions.network_allow.join("\n")))))
        .child(permission_row(colors, lucide_gpui::icon!(folder_open),
            t!("PluginSettings.project_resources"), value("resource", manifest.map(|m| m.permissions.resource_allow.join("\n")))))
        .child(permission_row(colors, lucide_gpui::icon!(external_link),
            t!("PluginSettings.project_external"), value("external", manifest.map(|m| m.permissions.external_allow.join("\n")))));
    if let Some(manifest) = manifest && !manifest.dependencies.is_empty() {
        let requirements = manifest.dependencies.iter().map(|(id, constraint)| format!("{id}  {constraint}"))
            .collect::<Vec<_>>().join("\n");
        rows = rows.child(permission_row(colors, lucide_gpui::icon!(blocks),
            t!("PluginSettings.review_dependencies"), value("dependencies", Some(requirements))));
    }
    rows
}

fn identity(colors: &ThemeColors, header: Header) -> Div {
    let name = Tooltip::new(header.name.clone()).attach(
        div()
            .id("plugin-review-name")
            .truncate()
            .text_size(px(16.))
            .line_height(px(21.))
            .font_weight(FontWeight::SEMIBOLD)
            .child(header.name),
    );
    let metadata = Tooltip::new(header.metadata.clone()).attach(
        div()
            .id("plugin-review-publisher")
            .truncate()
            .text_size(px(13.))
            .line_height(px(18.))
            .text_color(colors.text_secondary)
            .child(header.metadata),
    );
    h_stack()
        .min_w(px(0.))
        .flex_none()
        .items_center()
        .gap(px(12.))
        .pb(px(16.))
        .child(header.icon)
        .child(
            v_stack()
                .flex_1()
                .min_w(px(0.))
                .gap(px(2.))
                .child(name)
                .child(metadata),
        )
}

pub(crate) fn permissions(
    colors: &ThemeColors,
    heading: SharedString,
    explanation: SharedString,
) -> Div {
    v_stack().w_full().min_w(px(0.)).flex_none().child(
        v_stack()
            .w_full()
            .min_w(px(0.))
            .gap(px(4.))
            .pb(px(12.))
            .child(
                div()
                    .text_size(px(14.))
                    .line_height(px(19.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(heading),
            )
            .child(notice(colors, explanation)),
    )
}

pub(crate) fn permission_row(
    colors: &ThemeColors,
    icon: &'static str,
    label: SharedString,
    value: impl IntoElement,
) -> Div {
    // Wrap the *whole* value below the label when two readable columns no
    // longer fit. Rules and hostnames are never truncated or hidden in a badge.
    h_stack()
        .w_full()
        .min_w(px(0.))
        .flex_none()
        .min_h(px(44.))
        .py(px(10.))
        .flex_wrap()
        .gap(px(6.))
        .items_start()
        .border_t_1()
        .border_color(colors.border)
        .child(
            h_stack()
                .w(px(164.))
                .max_w_full()
                .min_w(px(0.))
                .items_start()
                .gap(px(9.))
                .child(div().mt(px(2.)).flex_none().child(themed_icon(
                    icon,
                    16.,
                    colors.text_secondary,
                )))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .text_size(px(13.))
                        .line_height(px(20.))
                        .font_weight(FontWeight::MEDIUM)
                        .child(label),
                ),
        )
        .child(
            div()
                .flex_grow()
                .flex_basis(px(180.))
                .min_w(px(0.))
                .max_w_full()
                .child(value),
        )
}

pub(crate) fn notice(colors: &ThemeColors, text: SharedString) -> Div {
    div()
        .w_full()
        .min_w(px(0.))
        .whitespace_normal()
        .text_size(px(13.))
        .line_height(px(19.))
        .text_color(colors.text_secondary)
        .child(text)
}

pub(crate) fn failure(colors: &ThemeColors, message: SharedString, reason: String) -> Div {
    h_stack()
        .w_full()
        .min_w(px(0.))
        .gap(px(10.))
        .pt(px(14.))
        .pb(px(8.))
        .items_start()
        .border_t_1()
        .border_color(colors.border)
        .child(div().mt(px(1.)).flex_none().child(themed_icon(
            lucide_gpui::icon!(shield_alert),
            18.,
            colors.danger,
        )))
        .child(
            v_stack()
                .flex_1()
                .min_w(px(0.))
                .gap(px(6.))
                .child(
                    div()
                        .text_size(px(14.))
                        .line_height(px(20.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(colors.danger)
                        .child(message),
                )
                .child(notice(colors, reason.into())),
        )
}

pub(crate) fn shell(
    colors: &ThemeColors,
    viewport: Size<Pixels>,
    header: Header,
    body: impl IntoElement,
    cancel: impl IntoElement,
    confirm: impl IntoElement,
    close: impl Fn(&mut App) + 'static,
) -> Div {
    let inset = px(if viewport.width < px(500.) { 16. } else { 24. });
    let width = px(528.).min((viewport.width - px(32.)).max(px(0.)));
    dialog::container(colors, width)
        .max_h(viewport.height * 0.90)
        .child(dialog::title_bar(colors, header.title.clone(), close).pl(inset))
        .child(identity(colors, header).px(inset))
        .child(
            div()
                .id("plugin-review-scroll")
                .min_h(px(0.))
                .min_w(px(0.))
                .flex_shrink()
                .px(inset)
                .pb(px(10.))
                .overflow_y_scrollbar()
                .child(body),
        )
        .child(dialog::actions(colors, cancel, confirm).px(inset))
}
