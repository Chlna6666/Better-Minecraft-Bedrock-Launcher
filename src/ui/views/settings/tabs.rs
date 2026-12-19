use crate::ui::views::settings::state::{SettingsPageState, SettingsTab};
use gpui::*;

pub(super) fn refresh_gpu_adapters(cx: &mut App) {
    let should_refresh = cx.read_global(|state: &SettingsPageState, _cx| {
        state.tab == SettingsTab::Launcher && state.gpu_adapter_options.is_empty()
    });
    if !should_refresh {
        return;
    }

    let renderer_backend = cx.read_global(|state: &SettingsPageState, _cx| {
        crate::config::settings::normalize_renderer_backend(state.renderer_backend.as_ref())
    });
    refresh_gpu_adapters_for_backend(renderer_backend, cx);
}

pub(super) fn refresh_gpu_adapters_for_backend(renderer_backend: String, cx: &mut App) {
    cx.spawn(async move |cx| {
        let requested_renderer_backend = renderer_backend.clone();
        let adapters = crate::tasks::runtime::blocking::run_io(move || {
            #[cfg(target_os = "windows")]
            let backend = crate::app::renderer_backend_from_config(&renderer_backend);
            #[cfg(not(target_os = "windows"))]
            let backend = renderer_backend
                .parse::<gpui::RendererBackend>()
                .unwrap_or_default();
            gpui_platform::enumerate_gpu_adapters(backend)
                .into_iter()
                .map(|adapter| SharedString::from(adapter.name))
                .collect::<Vec<_>>()
        })
        .await
        .unwrap_or_default();

        let _ = cx.update_global(|state: &mut SettingsPageState, _cx| {
            let current_renderer_backend = crate::config::settings::normalize_renderer_backend(
                state.renderer_backend.as_ref(),
            );
            if current_renderer_backend != requested_renderer_backend {
                return;
            }
            state.gpu_adapter_options = adapters;
        });
    })
    .detach();
}

pub(super) fn title(tab: SettingsTab, credits: bool) -> SharedString {
    use SettingsTab::*;
    match tab {
        Overview => t!("Sidebar.settings"),
        Preview => t!("TopNav.interface_preview"),
        Game => t!("Settings.tabs.game"),
        Launcher => t!("Settings.tabs.launcher"),
        #[cfg(target_os = "linux")]
        ProtonGdk => "Proton-GDK".into(),
        Customization => t!("Settings.tabs.customization"),
        Storage => t!("Settings.tabs.storage"),
        CloudStorage => t!("CloudSaves.settings_title"),
        Plugins => t!("Settings.tabs.plugins"),
        About if credits => t!("AboutSection.thanks.title"),
        About => t!("Settings.tabs.about"),
    }
}

pub(super) fn select(tab: SettingsTab, cx: &mut App) {
    cx.update_global(|state: &mut SettingsPageState, cx| {
        if state.tab == tab {
            return;
        }
        state.tab = tab;
        state.preview_page = None;
        state.preview_dialog = None;
        state.launcher_panel = None;
        state.storage_directories_open = false;
        if tab == SettingsTab::About {
            state.credits = false;
        }
        super::common::commit_background_preview(state, cx);
    });
}
