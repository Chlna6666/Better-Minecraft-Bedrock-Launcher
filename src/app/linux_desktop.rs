use gpui::{Application, WindowIconSource};

include!(concat!(env!("OUT_DIR"), "/linux-desktop/window_icons.rs"));

/// On Wayland the installed desktop ID selects the native icon theme. X11
/// receives the exact same precompiled physical-size PNGs without resampling.
pub(super) fn configure(app: Application) -> Application {
    let app = app.with_default_window_app_id("io.github.chlna6666.BMCBL");
    if gpui_platform::guess_compositor() != "X11" {
        return app;
    }
    let icons = LAUNCHER_ICON_PNGS
        .iter()
        .filter_map(|&(size, png)| {
            let pixels = image::load_from_memory_with_format(png, image::ImageFormat::Png)
                .ok()?
                .into_rgba8();
            WindowIconSource::from_rgba(size, size, pixels.into_raw()).ok()
        })
        .collect();
    app.with_default_window_icons(icons)
}
