// SPDX-FileCopyrightText: 2026 Chlna6666 and BMCBL contributors
// SPDX-License-Identifier: GPL-3.0-only
use crate::core::minecraft::launcher::bloader::{self, UpdateOffer};
use crate::old_ui::components::{button, dialog, modal};
use crate::old_ui::theme::ThemeColors;
use gpui::prelude::FluentBuilder as _;
use gpui::*;

pub(crate) fn can_present(startup_ready: bool, other_modal: bool, has_offers: bool) -> bool {
    startup_ready && !other_modal && has_offers
}

pub(crate) fn render(colors: &ThemeColors, offers: &[UpdateOffer]) -> AnyElement {
    let later = offers.to_vec();
    let install = offers.to_vec();
    let surface = dialog::container(colors, px(420.))
        .child(dialog::header(colors, t!("BLoaderRuntime.offerTitle"),
            Some(t!("BLoaderRuntime.offerDescription"))))
        .child(div().mx(px(22.)).mb(px(16.)).rounded(px(8.)).bg(colors.surface).children(
            offers.iter().enumerate().map(|(index, offer)| {
                h_stack().items_center().gap(px(12.)).px(px(12.)).py(px(10.))
                    .when(index != 0, |row| row.border_t_1().border_color(colors.border))
                    .child(div().flex_none().text_size(px(13.)).font_weight(FontWeight::SEMIBOLD)
                        .text_color(colors.text_primary).child(offer.architecture.label()))
                    .child(div().flex_1().min_w(px(0.)).text_right().text_size(px(13.))
                        .text_color(colors.text_secondary).child(t!("BLoaderRuntime.offerVersion",
                            current = &offer.current_version, available = &offer.available_version)))
            }),
        ))
        .child(dialog::actions(colors,
            button::secondary_button(colors, "legacy-bloader-update-later", t!("UpdateModal.later"))
                .on_click(move |_, _, _| bloader::dismiss_updates(&later)),
            button::primary_button(colors, "legacy-bloader-update-now", t!("UpdateModal.update_now"))
                .on_click(move |_, _, _| bloader::install_updates(install.clone())),
        ));
    modal::layer(surface, colors.backdrop)
}

#[cfg(test)]
mod tests {
    use super::can_present;

    #[test]
    fn startup_and_existing_modal_gate_retains_offer_until_clear() {
        assert!(!can_present(false, false, true));
        assert!(!can_present(true, true, true));
        assert!(!can_present(true, false, false));
        assert!(can_present(true, false, true));
    }
}
