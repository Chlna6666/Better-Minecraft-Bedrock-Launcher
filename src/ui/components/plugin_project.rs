use gpui::prelude::FluentBuilder as _;
use gpui::*;

use super::{
    button::{ghost_button, primary_button, secondary_button},
    icon::themed_icon,
    scroll::ScrollableElement as _,
    tabs::{TabItem, Tabs},
    tooltip::Tooltip,
};
use crate::ui::theme::ThemeColors;

pub(crate) type Fact = (SharedString, SharedString);

pub(crate) struct Info {
    pub facts: Vec<Fact>,
    pub downloads: Option<SharedString>,
    pub stars: Option<SharedString>,
}

pub(crate) fn cover_size(width: Pixels) -> Pixels {
    px(if width <= px(760.) { 48. } else { 56. })
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum Section {
    #[default]
    Overview,
    Permissions,
    Versions,
}

pub(crate) fn action(
    colors: &ThemeColors,
    label: SharedString,
    icon: &'static str,
    enabled: bool,
    perform: impl Fn(&mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    let palette = colors.system_actions();
    if enabled {
        primary_button(&palette, "plugin-project-action", "")
            .gap(px(7.))
            .h(px(36.))
            .px(px(23.))
            .rounded_full()
            .child(themed_icon(icon, 16., palette.btn_primary_text))
            .child(label)
            .on_click(move |event, window, cx| {
                if event.standard_click() {
                    perform(window, cx);
                }
            })
    } else {
        secondary_button(&palette, "plugin-project-action-disabled", label)
            .h(px(36.))
            .px(px(16.))
            .tab_stop(false)
            .opacity(0.52)
            .cursor_default()
    }
}

pub(crate) fn page(
    c: &ThemeColors,
    width: Pixels,
    name: SharedString,
    summary: SharedString,
    image: impl IntoElement,
    control: impl IntoElement,
    byline: SharedString,
    section: Section,
    body: impl IntoElement,
    back: impl IntoElement,
    specimen: Option<SharedString>,
    change: impl Fn(Section, &mut App) + 'static,
) -> Div {
    let narrow = width <= px(760.);
    // The publisher, release channel and version stay beside the action on
    // every tab. A long catalog description must not push the tab rail down.
    let title = div()
        .id("plugin-project-name")
        .text_size(px(if narrow { 20. } else { 23. }))
        .font_weight(FontWeight::BOLD)
        .line_height(relative(1.25))
        .child(name)
        .when(!summary.trim().is_empty(), |title| {
            Tooltip::new(summary).attach(title)
        });
    let hero = h_stack()
        .w_full()
        .min_w(px(0.))
        .items_center()
        .gap(px(if narrow { 12. } else { 15. }))
        .flex_wrap()
        .child(image)
        .child(
            v_stack()
                .min_w(px(120.))
                .flex_1()
                .gap(px(3.))
                .child(title)
                .child(
                    div()
                        .text_size(px(13.))
                        .text_color(c.text_secondary)
                        .line_height(relative(1.45))
                        .child(byline),
                ),
        )
        .child(control);
    let change = std::rc::Rc::new(change);
    let tabs = [
        (
            "overview",
            t!("CurseForge.project_overview"),
            Section::Overview,
        ),
        (
            "permissions",
            t!("PluginSettings.permissions"),
            Section::Permissions,
        ),
        (
            "versions",
            t!("PluginSettings.project_versions"),
            Section::Versions,
        ),
    ]
    .into_iter()
    .map(|(id, label, target)| {
        let change = change.clone();
        TabItem::new(id, label, section == target, move |_, cx| {
            change(target, cx)
        })
    })
    .collect::<Vec<_>>();
    // Keep the way back reachable even in a long README. The hero and the
    // remaining content use one scroll owner so short windows can always reach
    // the tabs. Only the section's contents take part in the local transition.
    let toolbar = h_stack()
        .w_full()
        .max_w(px(1000.))
        .h(px(40.))
        .flex_none()
        .items_center()
        .justify_between()
        .child(back)
        .when_some(specimen, |row, label| {
            row.child(
                div()
                    .text_size(px(13.))
                    .text_color(c.text_muted)
                    .child(label),
            )
        });
    let content = v_stack()
        .id("plugin-project")
        .w_full()
        .min_w(px(0.))
        .max_w(px(1000.))
        .pt(px(8.))
        .pb(px(24.))
        .child(hero)
        .child(
            div().mt(px(10.)).child(
                Tabs::new("plugin-project-tabs", &c.system_actions(), tabs)
                    .section_tabs()
                    .section_spacing(px(if narrow { 20. } else { 26. }), px(41.))
                    .interruptible_indicator(),
            ),
        )
        .child(
            div()
                .w_full()
                .min_w(px(0.))
                .debug_selector(|| "plugin-project-body".to_owned())
                .mt(px(if section == Section::Overview {
                    16.
                } else {
                    6.
                }))
                .child(ProjectBody {
                    section,
                    content: body.into_any_element(),
                }),
        );

    v_stack()
        .size_full()
        .min_h(px(0.))
        .min_w(px(0.))
        .debug_selector(|| "plugin-project".to_owned())
        .child(
            h_stack()
                .w_full()
                .flex_none()
                .justify_center()
                .child(toolbar),
        )
        .child(
            div()
                .id("plugin-project-scroll")
                .w_full()
                .flex_1()
                .min_h(px(0.))
                .overflow_y_scrollbar()
                .child(h_stack().w_full().justify_center().child(content)),
        )
}

#[derive(IntoElement)]
struct ProjectBody {
    section: Section,
    content: AnyElement,
}

impl RenderOnce for ProjectBody {
    fn render(self, window: &mut Window, _: &mut App) -> impl IntoElement {
        let enter = crate::ui::animation::section_entrance(
            window,
            "plugin-project-section",
            self.section as usize,
            crate::ui::animation::SectionMotion {
                travel: 8.,
                from_opacity: 0.88,
                duration: std::time::Duration::from_millis(180),
            },
        );
        enter(self.content)
    }
}

pub(crate) fn back(colors: &ThemeColors, label: SharedString) -> Stateful<Div> {
    ghost_button(colors, "plugin-project-back", "")
        .debug_selector(|| "plugin-project-back".to_owned())
        .h(px(34.))
        .px(px(0.))
        .gap(px(8.))
        .text_color(colors.text_muted)
        .child(themed_icon(
            lucide_gpui::icon!(chevron_left),
            16.,
            colors.text_muted,
        ))
        .child(label)
}

pub(crate) fn heading(label: SharedString) -> Div {
    div()
        .text_size(px(16.))
        .font_weight(FontWeight::SEMIBOLD)
        .line_height(px(23.))
        .child(label)
}

pub(crate) fn overview(
    c: &ThemeColors,
    width: Pixels,
    readme: impl IntoElement,
    tags: Vec<String>,
    info: Info,
    permissions: impl Fn(&mut App) + 'static,
) -> Div {
    let narrow = width <= px(760.);
    div()
        .w_full()
        .min_w(px(0.))
        .flex()
        .when(narrow, |row| row.flex_col().gap(px(20.)))
        .when(!narrow, |row| row.gap(relative(0.07)))
        .child(
            v_stack()
                .when(!narrow, |main| main.flex_grow().flex_basis(px(0.)))
                .when(narrow, |main| main.w_full().flex_none())
                .min_w(px(0.))
                .gap(px(10.))
                .child(readme)
                .children(super::plugin_tags::render(c, &tags)),
        )
        .child(
            v_stack()
                .min_w(px(0.))
                .when(!narrow, |side| side.w(relative(0.358)))
                .child(heading(t!("PluginSettings.market_information")))
                .children(
                    info.facts
                        .into_iter()
                        .map(|(label, value)| fact_row(c, label, value)),
                )
                .when(info.downloads.is_some() || info.stars.is_some(), |side| {
                    let count = |label: SharedString, value: SharedString| {
                        h_stack()
                            .items_center()
                            .gap(px(5.))
                            .child(label)
                            .child(value)
                    };
                    side.child(
                        h_stack()
                            .w_full()
                            .flex_wrap()
                            .gap(px(16.))
                            .mt(px(10.))
                            .text_size(px(12.))
                            .text_color(c.text_secondary)
                            .when_some(info.downloads, |row, value| {
                                row.child(count(t!("PluginSettings.market_downloads"), value))
                            })
                            .when_some(info.stars, |row, value| {
                                row.child(count(t!("PluginSettings.market_stars"), value))
                            }),
                    )
                })
                .child(
                    h_stack().w_full().mt(px(6.)).child(
                        ghost_button(
                            c,
                            "plugin-project-permissions-link",
                            t!("PluginSettings.market_view_permissions"),
                        )
                        .gap(px(4.))
                        .px(px(6.))
                        .text_color(c.accent_text)
                        .child(themed_icon(
                            lucide_gpui::icon!(chevron_right),
                            14.,
                            c.accent_text,
                        ))
                        .on_click(move |event, _, cx| {
                            if event.standard_click() {
                                permissions(cx);
                            }
                        }),
                    ),
                ),
        )
}

fn fact_row(c: &ThemeColors, label: SharedString, value: SharedString) -> Div {
    h_stack()
        .w_full()
        .min_w(px(0.))
        .min_h(px(38.))
        .py(px(8.))
        .gap(px(12.))
        .justify_between()
        .items_center()
        .border_b_1()
        .border_color(c.border)
        .child(
            div()
                .flex_none()
                .text_size(px(13.))
                .text_color(c.text_muted)
                .child(label),
        )
        .child(
            div()
                .min_w(px(0.))
                .text_right()
                .text_size(px(13.))
                .child(value),
        )
}

// Match labels and values in a single reading column. Long permission
// allowlists can wrap without displacing the following rows.
fn detail_row(
    c: &ThemeColors,
    icon: Option<&'static str>,
    label: SharedString,
    value: SharedString,
) -> Div {
    h_stack()
        .w_full()
        .min_w(px(0.))
        .min_h(px(44.))
        .py(px(11.))
        .gap(px(14.))
        .items_start()
        .border_b_1()
        .border_color(c.border)
        .text_size(px(13.))
        .line_height(px(21.))
        .child(
            h_stack()
                .w(relative(0.32))
                .max_w(px(200.))
                .min_w(px(0.))
                .gap(px(9.))
                .items_center()
                .text_color(c.text_secondary)
                .when_some(icon, |row, glyph| {
                    row.child(themed_icon(glyph, 16., c.text_secondary))
                })
                .child(div().min_w(px(0.)).child(label)),
        )
        .child(div().min_w(px(0.)).flex_1().child(value))
}

pub(crate) fn permission(
    c: &ThemeColors,
    icon: &'static str,
    label: SharedString,
    value: SharedString,
) -> Div {
    detail_row(c, Some(icon), label, value)
}

pub(crate) fn versions(c: &ThemeColors, facts: Vec<Fact>) -> Div {
    v_stack().w_full().min_w(px(0.)).children(
        facts
            .into_iter()
            .map(|(label, value)| detail_row(c, None, label, value)),
    )
}
