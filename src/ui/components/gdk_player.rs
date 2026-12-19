//! Shared labels and picker for Minecraft Bedrock GDK player directories.
use gpui::{
    AnyElement, App, InteractiveElement as _, IntoElement as _, ParentElement as _, Pixels,
    SharedString, Styled as _, div,
};

use crate::core::minecraft::player_directory::{self, AccountIndex, Evidence, Identity};
use crate::ui::components::{
    dropdown::{Dropdown, DropdownOption},
    tooltip::Tooltip,
};
use crate::ui::state::bedrock_auth::BedrockAuthState;
use crate::ui::theme::ThemeColors;

pub(crate) fn active_xuid(cx: &App) -> Option<u64> {
    let id = cx.try_global::<BedrockAuthState>()?.snapshot.active_account_id.as_deref()?;
    if crate::core::bedrock_auth::is_system_local_account(id) {
        crate::core::bedrock_auth::system_player_identity().map(|(id, _)| id)
    } else {
        id.parse().ok().filter(|id| *id != 0)
    }
}

pub(crate) fn index(cx: &App) -> Option<&AccountIndex<SharedString>> {
    cx.try_global::<BedrockAuthState>()
        .map(|state| &state.player_directories)
}

pub(crate) fn directory(
    index: Option<&AccountIndex<SharedString>>,
    folder: &str,
    evidence: Evidence,
) -> DirectoryLabel {
    let identity = index.map_or_else(|| evidence.identity(), |index| index.resolve(evidence));
    let title = match identity {
        Identity::Shared => "Shared".into(),
        Identity::Xbox(xuid) => index
            .and_then(|index| index.name(xuid))
            .cloned()
            .unwrap_or_else(|| t!("ManagePage.unknown_player")),
        Identity::Unknown | Identity::Conflict => t!("ManagePage.unknown_player"),
    };
    DirectoryLabel {
        folder: folder.into(),
        title,
    }
}

pub(crate) struct DirectoryLabel {
    folder: SharedString,
    title: SharedString,
}

impl DirectoryLabel {
    pub(crate) fn compact(&self) -> SharedString {
        self.title.clone()
    }

    fn menu_option(&self) -> DropdownOption {
        DropdownOption {
            label: self.title.clone(),
            detail: (!player_directory::is_shared(self.folder.as_ref()))
                .then(|| self.folder.clone()),
        }
    }
}

/// The selected value and callback use the literal directory key, never the
/// label, XUID or dropdown position. Callers keep ownership of data routing.
pub(crate) fn picker(
    colors: &ThemeColors,
    width: Pixels,
    rows: Vec<DirectoryLabel>,
    selected_folder: Option<&str>,
    enabled: bool,
    on_open: impl Fn(&mut App) + 'static,
    on_select: impl Fn(SharedString, &mut App) + 'static,
) -> AnyElement {
    let selected = rows
        .iter()
        .position(|row| Some(row.folder.as_ref()) == selected_folder);
    let label = selected
        .map(|index| rows[index].compact())
        .unwrap_or_else(|| t!("ManagePage.user_directory"));
    let tooltip = label.clone();
    let options = rows.iter().map(DirectoryLabel::menu_option).collect();
    let dropdown = Dropdown::new(
        "gdk-player-directory-picker",
        colors,
        width,
        label,
        options,
        selected.unwrap_or(usize::MAX),
        enabled,
        move |index, _, cx| {
            if let Some(row) = rows.get(index) {
                on_select(row.folder.clone(), cx);
            }
        },
    )
    .with_height(gpui::px(34.))
    .fit_trigger_label()
    .on_open(move |_, cx| on_open(cx));
    Tooltip::new(tooltip)
        .attach(
            div()
                .id("gdk-player-directory-label")
                .flex_none()
                .child(dropdown),
        )
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;
    use player_directory::{RecordedXuid, folder_id};

    #[test]
    fn only_expanded_options_show_the_directory_id() {
        let names = AccountIndex::new([(11, "Same Name".into()), (22, "Same Name".into())]);
        let label = |xuid, recorded| {
            let folder = folder_id(xuid).to_string();
            directory(Some(&names), &folder, Evidence::new(&folder, recorded))
        };
        let first = label(11, RecordedXuid::Missing);
        let second = label(22, RecordedXuid::Value(22));
        assert_eq!(first.compact().as_ref(), "Same Name");
        assert_eq!(second.compact().as_ref(), "Same Name");
        assert_ne!(first.folder, second.folder);
        assert_eq!(first.menu_option().detail.as_ref(), Some(&first.folder));
        assert_eq!(second.menu_option().detail.as_ref(), Some(&second.folder));
        let other = label(33, RecordedXuid::Value(33));
        assert_eq!(other.menu_option().detail.as_ref(), Some(&other.folder));
        assert_ne!(other.compact(), other.folder);
        assert!(
            directory(
                Some(&names),
                "Shared",
                Evidence::new("Shared", RecordedXuid::Missing)
            )
            .menu_option()
            .detail
            .is_none()
        );
    }
}
