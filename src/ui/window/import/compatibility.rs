use gpui::prelude::FluentBuilder as _;
use gpui::{Hsla, ParentElement, SharedString, Styled, div, px};

use crate::core::minecraft::import::compatibility::{Compatibility, Requirements, Version};
use crate::core::minecraft::paths::Edition;
use crate::core::version::launch_versions::LaunchVersionEntry;
use crate::ui::hooks::local_versions::edition;
use crate::ui::hooks::local_versions::enable_isolation;
use crate::ui::theme::ThemeColors;

pub(super) fn game_version(instance: &LaunchVersionEntry) -> Option<Version> {
    Version::installed(&instance.version, &instance.manifest_version)
}

pub(super) fn is_preview(instance: &LaunchVersionEntry) -> bool {
    edition(instance) == Edition::Preview
}

pub(super) fn ordered_instances(
    requirements: Requirements,
    versions: &[LaunchVersionEntry],
) -> Vec<&LaunchVersionEntry> {
    let mut versions = versions.iter().collect::<Vec<_>>();
    versions.sort_by_cached_key(|version| {
        requirements.order_key(
            game_version(version),
            enable_isolation(version),
            is_preview(version),
        )
    });
    versions
}

pub(super) fn render(
    requirements: Requirements,
    instance: Option<&LaunchVersionEntry>,
    fallback_version: Option<&str>,
    colors: &ThemeColors,
) -> impl gpui::IntoElement {
    let version = match instance {
        Some(instance) => game_version(instance),
        None => fallback_version.and_then(|version| Version::installed(version, "")),
    };
    let status = requirements.assess(version);
    let message = match status {
        Compatibility::SameWorldVersion => t!("Import.compatibility.world_match"),
        Compatibility::MeetsRequirements => t!("Import.compatibility.meets_requirements"),
        Compatibility::NewerThanMinimum => t!("Import.compatibility.newer_content"),
        Compatibility::NewerThanWorld => t!("Import.compatibility.newer_world"),
        Compatibility::OlderThanWorld => t!("Import.compatibility.older_world"),
        Compatibility::Unknown => t!("Import.compatibility.unknown"),
        Compatibility::BelowMinimum
            if version < requirements.minimum_client.max(requirements.template_base) =>
        {
            t!("Import.compatibility.below_world_minimum")
        }
        Compatibility::BelowMinimum => t!("Import.compatibility.below_engine_minimum"),
    };
    let color = match status {
        Compatibility::BelowMinimum => colors.danger,
        Compatibility::OlderThanWorld
        | Compatibility::NewerThanWorld
        | Compatibility::NewerThanMinimum => colors.stat_orange_text,
        Compatibility::SameWorldVersion | Compatibility::MeetsRequirements => {
            colors.stat_green_text
        }
        Compatibility::Unknown => colors.text_secondary,
    };
    let details = [
        (
            t!("Import.compatibility.last_opened"),
            requirements.last_opened,
        ),
        (
            t!("Import.compatibility.minimum_client"),
            requirements.minimum_client,
        ),
        (
            t!("Import.compatibility.template_base"),
            requirements.template_base,
        ),
        (
            t!("Import.compatibility.minimum_engine"),
            requirements.minimum_engine,
        ),
    ];

    div()
        .w_full()
        .rounded(px(8.))
        .p(px(10.))
        .flex()
        .flex_col()
        .gap(px(5.))
        .text_size(px(11.))
        .text_color(colors.text_secondary)
        .bg(Hsla { a: 0.08, ..color })
        .when(instance.is_some() || fallback_version.is_some(), |panel| {
            panel.child(div().text_color(color).child(message))
        })
        .children(details.into_iter().filter_map(|(label, version)| {
            Some(
                div()
                    .flex()
                    .items_start()
                    .justify_between()
                    .gap(px(8.))
                    .child(div().min_w(px(0.)).child(label))
                    .child(
                        div()
                            .flex_shrink_0()
                            .child(SharedString::from(version?.to_string())),
                    ),
            )
        }))
        .when(instance.is_some_and(is_preview), |panel| {
            panel.child(div().child(t!("Import.compatibility.preview")))
        })
}
