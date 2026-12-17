use crate::old_ui::theme::ThemeColors;
use crate::old_ui::views::download::state::{DownloadPageState, DownloadTab};
use gpui::*;
use crate::old_ui::components::skeleton::{skeleton_text, static_block, text_lines};

const MOD_CARD_HEIGHT: f32 = 160.0;

pub(super) fn should_render_loading(state: &DownloadPageState, tab: DownloadTab) -> bool {
    match tab {
        DownloadTab::Plugin | DownloadTab::Game | DownloadTab::ResourcePack => false,
        // LeviLamina owns its list skeleton; only the native card catalog
        // uses this legacy card-shaped placeholder.
        DownloadTab::Mod => state.levilauncher_selected_loader == "native"
            && !state.native_mods_loaded && state.native_mods_error.is_none(),
    }
}

fn visible_count(viewport_height: Pixels, pitch: f32, min: usize, max: usize) -> usize {
    let height = (viewport_height / px(1.0)).max(pitch);
    ((height / pitch).ceil() as usize).clamp(min, max)
}

#[cfg(test)]
mod tests {
    use super::{should_render_loading, DownloadPageState, DownloadTab};

    #[test]
    fn levilamina_uses_its_own_list_skeleton_not_native_cards() {
        let mut state = DownloadPageState::default();
        assert!(!should_render_loading(&state, DownloadTab::Mod));
        state.levilauncher_selected_loader = gpui::SharedString::from("native");
        assert!(should_render_loading(&state, DownloadTab::Mod));
    }

}

fn render_mod_loading(colors: &ThemeColors, viewport_height: Pixels) -> Div {
    let rows = visible_count(viewport_height, MOD_CARD_HEIGHT + 16.0, 2, 4);
    let card_count = (rows * 3).clamp(6, 12);
    let cards = (0..card_count).map(|card| {
        use crate::old_ui::theme::tokens::radius;
        let block = |width, height, radius| {
            static_block(px(width), px(height), px(radius), colors.text_secondary, 0.10)
        };
        div().w(px(320.)).flex_grow().min_h(px(MOD_CARD_HEIGHT))
            .rounded(px(radius::MD))
            .border_1().border_color(Hsla { a: 0.18, ..colors.border })
            .bg(Hsla { a: 0.45, ..colors.surface })
            .p(px(14.)).flex().flex_col().justify_between().gap(px(12.))
            .child(div().flex().items_start().gap(px(12.))
                .child(block(48., 48., radius::SM).flex_none())
                .child(div().flex_1().min_w(px(0.)).child(skeleton_text(
                    SharedString::from(format!("native-mod-skeleton-text-{card}")),
                    text_lines(colors, &[(168., 14.), (118., 10.), (250., 10.), (205., 10.)], px(6.)),
                ))))
            .child(div().pt(px(8.)).border_t_1().border_color(Hsla { a: 0.06, ..colors.border })
                .flex().items_center().justify_between()
                .child(div().flex().items_center().gap(px(8.))
                    .child(block(54., 18., radius::XS))
                    .child(block(42., 10., radius::FULL)))
                .child(block(68., 28., radius::SM)))
    });

    div()
        .size_full()
        .min_h(px(0.0))
        .min_w(px(0.0))
        .overflow_hidden()
        .flex()
        .flex_col()
        .child(
            div()
                .w_full()
                .px(px(20.0))
                .py(px(10.0))
                .border_b_1()
                .border_color(Hsla {
                    a: 0.08,
                    ..colors.border
                })
                .flex()
                .items_center()
                .justify_between()
                .child(static_block(
                    px(180.0),
                    px(18.0),
                    px(crate::old_ui::theme::tokens::radius::SM),
                    colors.text_secondary,
                    0.06,
                ))
                .child(static_block(
                    px(230.0),
                    px(10.0),
                    px(crate::old_ui::theme::tokens::radius::FULL),
                    colors.text_secondary,
                    0.045,
                )),
        )
        .child(
            div()
                .flex_1()
                .min_h(px(0.0))
                .overflow_hidden()
                .p(px(20.0))
                .flex()
                .flex_wrap()
                .gap(px(16.0))
                .items_stretch()
                .children(cards),
        )
}

#[derive(IntoElement)]
struct DownloadLoadingPlaceholder {
    colors: ThemeColors,
    viewport_height: Pixels,
}

impl RenderOnce for DownloadLoadingPlaceholder {
    fn render(self, _window: &mut Window, _cx: &mut App) -> impl IntoElement {
        render_mod_loading(&self.colors, self.viewport_height)
    }
}

pub(super) fn render_loading_placeholder(
    colors: &ThemeColors,
    viewport_height: Pixels,
) -> impl IntoElement {
    DownloadLoadingPlaceholder {
        colors: colors.clone(),
        viewport_height,
    }
}

/// Non-disruptive failure notice outside the retained scrolling list.
pub(super) fn refresh_error(colors: &ThemeColors, message: SharedString) -> Div {
    div().w_full().flex_none().px(px(14.)).py(px(7.))
        .bg(Hsla { a: 0.08, ..colors.danger })
        .text_color(colors.danger).text_size(px(12.))
        .overflow_hidden().text_ellipsis().child(message)
}
