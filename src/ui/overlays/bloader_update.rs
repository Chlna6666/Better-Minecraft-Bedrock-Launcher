// SPDX-FileCopyrightText: 2026 Chlna6666 and BMCBL contributors
// SPDX-License-Identifier: GPL-3.0-only
use crate::core::minecraft::launcher::bloader::{self, UpdateOffer};
use crate::ui::components::{button, dialog, modal};
use crate::ui::theme::ThemeColors;
use gpui::prelude::FluentBuilder as _;
use gpui::*;

pub(crate) fn render(colors: &ThemeColors, offers: &[UpdateOffer]) -> AnyElement {
    if offers.is_empty() {
        return Empty.into_any_element();
    }
    let dismiss = offers.to_vec();
    let later = offers.to_vec();
    let install = offers.to_vec();

    let surface = dialog::container(colors, px(420.))
        .rounded(px(14.))
        .id("bloader-update-dialog")
        .child(dialog::title_bar(
            colors,
            t!("BLoaderRuntime.offerTitle"),
            move |_| bloader::dismiss_updates(&dismiss),
        ))
        .child(
            v_stack()
                .px(px(24.))
                .pb(px(18.))
                .gap(px(12.))
                .child(
                    div()
                        .text_color(colors.text_secondary)
                        .text_size(px(13.))
                        .line_height(px(20.))
                        .child(t!("BLoaderRuntime.offerDescription")),
                )
                .child(v_stack().rounded(px(8.)).bg(colors.surface).children(
                    offers.iter().enumerate().map(|(index, offer)| {
                        h_stack()
                            .items_center()
                            .gap(px(12.))
                            .px(px(12.))
                            .py(px(10.))
                            .min_h(px(42.))
                            .when(index != 0, |row| {
                                row.border_t_1().border_color(colors.border)
                            })
                            .child(
                                div()
                                    .flex_none()
                                    .text_size(px(13.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(offer.architecture.label()),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.))
                                    .text_right()
                                    .text_size(px(13.))
                                    .line_height(px(20.))
                                    .child(t!(
                                        "BLoaderRuntime.offerVersion",
                                        current = &offer.current_version,
                                        available = &offer.available_version
                                    )),
                            )
                    }),
                )),
        )
        .child(
            h_stack()
                .justify_end()
                .items_center()
                .gap(px(8.))
                .px(px(24.))
                .pb(px(20.))
                .child(
                    button::secondary_button(
                        colors,
                        "bloader-update-later",
                        t!("UpdateModal.later"),
                    )
                    .on_click(move |_, _, _| bloader::dismiss_updates(&later)),
                )
                .child(
                    button::primary_button(
                        colors,
                        "bloader-update-now",
                        t!("UpdateModal.update_now"),
                    )
                    .on_click(move |_, _, _| bloader::install_updates(install.clone())),
                ),
        );
    modal::layer(surface, colors.backdrop)
}
