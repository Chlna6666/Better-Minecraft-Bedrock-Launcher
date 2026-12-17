use std::collections::HashSet;

use gpui::prelude::FluentBuilder as _;
use gpui::{Hsla, ParentElement, SharedString, Styled, div, px};

use crate::ui::components::icon::themed_icon;

use crate::core::minecraft::import::compatibility::{Compatibility, Requirements, Version};
use crate::core::minecraft::paths::Edition;
use crate::core::version::launch_versions::{LaunchVersionEntry, folder_matches};
use crate::ui::hooks::local_versions::{edition, enable_isolation, target_root_path};
use crate::ui::theme::ThemeColors;

pub(super) fn game_version(instance: &LaunchVersionEntry) -> Option<Version> {
    Version::installed(&instance.version, &instance.manifest_version)
}

pub(super) fn is_preview(instance: &LaunchVersionEntry) -> bool {
    edition(instance) == Edition::Preview
}

pub(super) fn public_root(instance: &LaunchVersionEntry) -> Option<SharedString> {
    target_root_path(instance).filter(|_| !enable_isolation(instance))
}

pub(super) fn ordered_instances<'a>(
    requirements: Requirements,
    instances: &'a [LaunchVersionEntry],
) -> Vec<&'a LaunchVersionEntry> {
    let mut ordered = instances.iter().collect::<Vec<_>>();
    ordered.sort_by_cached_key(|instance| {
        requirements.order_key(
            game_version(instance),
            public_root(instance).is_none(),
            is_preview(instance),
        )
    });
    let mut seen = HashSet::new();
    ordered.retain(|instance| public_root(instance).is_none_or(|path| seen.insert(path)));
    ordered
}

pub(super) fn same_target(left: &LaunchVersionEntry, right: &LaunchVersionEntry) -> bool {
    folder_matches(&left.folder, &right.folder)
        || public_root(left).is_some_and(|path| public_root(right).as_ref() == Some(&path))
}

pub(super) fn render(
    requirements: Requirements,
    instance: Option<&LaunchVersionEntry>,
    fallback_version: Option<Version>,
    colors: &ThemeColors,
) -> impl gpui::IntoElement {
    let version = match instance {
        Some(instance) => game_version(instance),
        None => fallback_version,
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
    let (symbol, color, caution) = match status {
        Compatibility::BelowMinimum => (lucide_gpui::icon!(circle_alert), colors.danger, true),
        Compatibility::OlderThanWorld
        | Compatibility::NewerThanWorld
        | Compatibility::NewerThanMinimum => (
            lucide_gpui::icon!(triangle_alert),
            colors.stat_orange_text,
            true,
        ),
        Compatibility::SameWorldVersion | Compatibility::MeetsRequirements => (
            lucide_gpui::icon!(circle_check),
            colors.stat_green_text,
            false,
        ),
        Compatibility::Unknown => (lucide_gpui::icon!(info), colors.text_secondary, false),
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

    let resolved = instance.is_some() || fallback_version.is_some();
    let has_details = details.iter().any(|(_, version)| version.is_some());
    let preview = instance.is_some_and(is_preview);
    if !resolved && !has_details {
        return div();
    }

    div()
        .w_full()
        .rounded(px(10.))
        .border_1()
        .border_color(if caution {
            Hsla { a: 0.25, ..color }
        } else {
            colors.border
        })
        .bg(if caution {
            Hsla { a: 0.06, ..color }
        } else {
            colors.surface
        })
        .px(px(12.))
        .py(px(9.))
        .flex()
        .flex_col()
        .gap(px(6.))
        .text_size(px(12.))
        .text_color(colors.text_secondary)
        .when(resolved, |panel| {
            panel.child(
                div()
                    .flex()
                    .items_start()
                    .gap(px(7.))
                    .child(
                        div()
                            .mt(px(2.))
                            .flex_none()
                            .child(themed_icon(symbol, 14., color)),
                    )
                    .child(
                        div()
                            .min_w(px(0.))
                            .font_weight(gpui::FontWeight::MEDIUM)
                            .text_color(if caution {
                                colors.text_primary
                            } else {
                                colors.text_secondary
                            })
                            .child(message),
                    ),
            )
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
                            .text_color(colors.text_primary)
                            .child(SharedString::from(version?.to_string())),
                    ),
            )
        }))
        .when(preview, |panel| {
            panel.child(
                div()
                    .when(has_details, |note| {
                        note.pt(px(5.)).border_t_1().border_color(colors.border)
                    })
                    .child(t!("Import.compatibility.preview")),
            )
        })
}
