use gpui::{App, Window};

pub(super) fn pick_and_import_local_version(window: &Window, cx: &mut App) {
    crate::ui::window::import::open_version_package_sheet(window, cx);
}
