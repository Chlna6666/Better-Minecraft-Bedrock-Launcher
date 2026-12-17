use super::{VersionSettingsModalState, link_action, row};
use crate::ui::hooks::local_versions::{LaunchVersionIcon, icon};
use crate::ui::theme::ThemeColors;
use crate::ui::views::manage::state::ManagedVersionEntry;
use gpui::prelude::FluentBuilder as _;
use gpui::*;

pub(super) fn render_row(
    state: &VersionSettingsModalState,
    live: &ManagedVersionEntry,
    c: &ThemeColors,
    editable: bool,
) -> Div {
    let target = live.path.clone();
    let cover_target = live.path.clone();
    let art = img(preview_icon_path(
        state.icon_source_path.as_deref(),
        live.icon_path.as_deref(),
        live.name.as_ref(),
    ))
    .size(px(24.))
    .rounded(px(5.))
    .object_fit(ObjectFit::Contain);
    row(
        c,
        t!("InstanceSettings.icon_and_background"),
        None,
        h_stack()
            .flex_none()
            .items_center()
            .gap(px(5.))
            .child(art)
            .child(
                link_action(
                    c,
                    "manage-settings-version-icon",
                    t!("InstanceSettings.change_icon"),
                )
                .tab_stop(editable)
                .when(editable, |button| {
                    button.on_click(move |_, _, cx| {
                        crate::ui::main_window::show_instance_icon_for(target.clone(), cx);
                    })
                }),
            )
            .child(
                crate::ui::components::button::secondary_button(
                    &c.system_actions(), "manage-settings-home-cover", t!("InstanceSettings.cover"),
                )
                .tab_stop(editable)
                .when(editable, |button| {
                    button.on_click(move |_, _, cx| {
                        crate::ui::main_window::show_instance_cover_for(cover_target.clone(), cx);
                    })
                }),
            ),
    )
}

fn preview_icon_path(
    selected_icon_path: Option<&str>,
    saved_icon_path: Option<&str>,
    version_name: &str,
) -> LaunchVersionIcon {
    icon(selected_icon_path.or(saved_icon_path), version_name)
}

#[cfg(test)]
mod tests {
    use super::preview_icon_path;
    use crate::ui::hooks::local_versions::LaunchVersionIcon;
    use std::path::PathBuf;

    #[test]
    fn preview_icon_path_prefers_the_unsaved_selection() {
        assert_eq!(
            preview_icon_path(
                Some("C:\\Images\\selected.png"),
                Some("C:\\Games\\version\\icon.png"),
                "26.21",
            ),
            LaunchVersionIcon::Local(PathBuf::from("C:\\Images\\selected.png")),
        );
    }

    #[test]
    fn preview_icon_path_uses_the_saved_icon_without_a_new_selection() {
        assert_eq!(
            preview_icon_path(None, Some("C:\\Games\\version\\icon.png"), "26.21"),
            LaunchVersionIcon::Local(PathBuf::from("C:\\Games\\version\\icon.png")),
        );
    }
}
