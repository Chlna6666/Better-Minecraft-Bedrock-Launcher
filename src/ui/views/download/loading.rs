use crate::ui::theme::ThemeColors;
use crate::ui::views::download::state::{DownloadPageState, DownloadTab};
use gpui::*;
pub(super) fn should_render_loading(s: &DownloadPageState) -> bool {
    s.tab == DownloadTab::Mod
        && if s.levilauncher_selected_loader == "native" {
            !s.native_mods_loaded && s.native_mods_error.is_none()
        } else {
            !s.levilauncher_loaded && s.levilauncher_error.is_none()
        }
}

#[cfg(test)]
mod tests {
    use super::{DownloadPageState, DownloadTab, should_render_loading};

    #[test]
    fn loading_follows_the_selected_mod_source() {
        let mut s = DownloadPageState::default();
        s.tab = DownloadTab::Mod;
        assert_eq!(s.levilauncher_selected_loader.as_ref(), "All");
        assert!(should_render_loading(&s));
        s.levilauncher_loaded = true;
        assert!(!should_render_loading(&s));

        s.levilauncher_selected_loader = "native".into();
        s.reset_mod_pagination();
        assert!(should_render_loading(&s));
        s.native_mods_loaded = true;
        assert!(!should_render_loading(&s));

        s.levilauncher_selected_loader = Default::default();
        s.levilauncher_loaded = false;
        assert!(should_render_loading(&s));
    }
}

/// Non-disruptive failure notice outside the retained scrolling list.
pub(super) fn refresh_error(colors: &ThemeColors, message: SharedString) -> Div {
    div()
        .w_full()
        .flex_none()
        .px(px(14.))
        .py(px(7.))
        .bg(Hsla {
            a: 0.08,
            ..colors.danger
        })
        .text_color(colors.danger)
        .text_size(px(12.))
        .overflow_hidden()
        .text_ellipsis()
        .child(message)
}
