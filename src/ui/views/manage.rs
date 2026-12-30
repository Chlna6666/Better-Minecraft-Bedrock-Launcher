use crate::core::minecraft::local_package::LOCAL_GAME_PACKAGE_EXTENSIONS;
use crate::core::version::api::{start_delete_version_task, start_rename_version_task};
use crate::tasks::task_manager;
use crate::ui::components::code_editor::{CodeEditorEvent, CodeEditorLanguage};
use crate::ui::components::dropdown::{Dropdown, DropdownOption};
use crate::ui::components::input::{Input, InputEvent, InputSize, InputState};
use crate::ui::components::minecraft_text::MinecraftFormattedText;
use crate::ui::components::modal;
use crate::ui::components::scroll::ScrollableElement as _;
use crate::ui::components::tabs::{TabItem, Tabs};
use crate::ui::components::toast;
use crate::ui::hooks::local_versions::{VersionRefresh, ensure_loaded};
use crate::ui::navigation::AppRoute;
use crate::ui::state::i18n::I18n;
use crate::ui::state::import::AssetChangeState;
use crate::ui::state::theme::ThemeState;
use crate::ui::theme::ThemeColors;
use crate::ui::views::manage::common::{
    empty_state, ghost_button, icon_action, page_shell, panel_shell, primary_button,
    subtle_badge,
};
use crate::ui::views::manage::state::{
    ManageAssetEntry, ManageAssetSortKey, ManagePackSubtype, ManagePageState,
    ManageScreenshotEntry, ManageServerEntry, ManageServerMotdStatus, ManageServerMotdTarget,
    ManageTab, ManageVersionConfig, ManagedInstanceRevision, ManagedVersionEntry,
    preferred_gdk_user,
};
use crate::utils::file_picker::{pick_file_path, pick_file_paths, pick_save_path};
use gpui::prelude::FluentBuilder as _;
use gpui::*;
use std::collections::{HashMap, HashSet, VecDeque};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Instant;
use tracing::warn;
use url::form_urlencoded::byte_serialize;

mod actions;
mod assets_tab;
mod common;
pub(crate) mod data;
mod dialogs;
mod imports;
pub(crate) use imports::pick_version_package;
mod layout;
mod library;
mod locations;
mod level_dat_bridge;
pub(crate) mod level_dat_editor;
mod level_dat_schema;
mod lifecycle;
mod maps_tab;
mod world_account;
mod transfer;
mod options_editor;
#[cfg(all(windows, debug_assertions))]
pub(crate) use transfer::native_transfer_fixture;
mod mod_tab;
mod mod_updates;
mod screenshots_tab;
mod servers_tab;
mod shared;
mod skin_pack_data;
pub(crate) mod snapshots;
pub mod state;
mod statistics_tab;
#[cfg(all(windows, debug_assertions))]
pub(crate) use statistics_tab::native_statistics_fixture;
mod tab_body;
mod thumbnail;
mod version_settings;
mod view;

use assets_tab::*;
use dialogs::*;
use imports::*;
use layout::*;
use level_dat_bridge::*;
use lifecycle::*;
use maps_tab::*;
use screenshots_tab::*;
use servers_tab::*;
use shared::*;
use skin_pack_data::*;
use statistics_tab::*;
use tab_body::ManageTabBodyView;
use thumbnail::*;

pub use dialogs::render_manage_overlay;
pub use view::ManagePageView;
