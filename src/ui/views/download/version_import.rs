use gpui::{App, SharedString, Window};

use crate::core::minecraft::local_package::{
    LOCAL_GAME_PACKAGE_EXTENSIONS, start_import,
};
use crate::ui::components::toast;
use crate::utils::file_picker;

pub(super) fn pick_and_import_local_version(window: &Window, cx: &mut App) {
    let file_filter = t!("DownloadPage.game_package_filter");
    let Some(selection) = file_picker::prompt_for_file(
        Some(window), file_filter.as_ref(), LOCAL_GAME_PACKAGE_EXTENSIONS, cx,
    ) else {
        return;
    };
    window.spawn(cx, async move |cx| {
        let result = selection.await;
        let _ = cx.update(|_, cx| match result {
            Ok(Some(path)) => start_local_import(path.to_string_lossy().into_owned(), cx),
            Ok(None) => {}
            Err(error) => file_picker::report_failure(cx, error),
        });
    }).detach();
}

fn start_local_import(path: String, cx: &mut App) {

    #[cfg(target_os = "windows")]
    {
        let is_uwp = std::path::Path::new(&path)
            .extension()
            .and_then(|value| value.to_str())
            .is_some_and(|extension| {
                extension.eq_ignore_ascii_case("appx") || extension.eq_ignore_ascii_case("zip")
            });
        if is_uwp {
            crate::ui::onboarding::uwp_safety::request_import(cx);
        }
    }

    cx.spawn(async move |cx| {
        let result = start_import(path).await;
        cx.update(|cx| match result {
            Ok(_) => toast::push(cx, t!("Import.game_import_started")),
            Err(error) => toast::error(cx, SharedString::from(error)),
        })
    })
    .detach();
}
