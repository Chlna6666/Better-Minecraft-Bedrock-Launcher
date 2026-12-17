//! Routes chosen by a guide lesson, without executing the action it describes.

use crate::ui::navigation::{self, AppRoute, RouteTarget};
use crate::ui::views::{
    download::{self, state::DownloadTab},
    manage::state::{ManagePageState, ManageTab},
    settings::state::{SettingsPageState, SettingsTab},
};
use gpui::{App, BorrowAppContext as _, Window};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Destination {
    Account,
    ExploreGame,
    ExploreMods,
    Library,
    Toolbox,
    Appearance,
    InstallDirectory,
}

impl Destination {
    pub(super) fn open(self, window: &mut Window, cx: &mut App) {
        match self {
            Self::Account => navigation::navigate_to(cx, AppRoute::Account),
            Self::ExploreGame | Self::ExploreMods => {
                let tab = if self == Self::ExploreGame {
                    DownloadTab::Game
                } else {
                    DownloadTab::Mod
                };
                navigation::navigate_to(cx, AppRoute::Download);
                // Keep the same per-tab search and loading behavior as the actual catalog.
                download::select_tab(tab, window, cx);
            }
            Self::Library => {
                // Enter the library overview just like clicking its title-bar destination.
                cx.update_global(|state: &mut ManagePageState, _| {
                    state.enter_from_home = false;
                    state.select_tab(ManageTab::Overview);
                });
                navigation::navigate_to(cx, AppRoute::Manage);
            }
            Self::Toolbox => navigation::navigate_target(cx, RouteTarget::Tools),
            Self::Appearance | Self::InstallDirectory => {
                cx.update_global(|settings: &mut SettingsPageState, _| {
                    settings.tab = if self == Self::Appearance {
                        SettingsTab::Customization
                    } else {
                        SettingsTab::Game
                    };
                });
                navigation::navigate_to(cx, AppRoute::Settings);
            }
        }
    }
}
