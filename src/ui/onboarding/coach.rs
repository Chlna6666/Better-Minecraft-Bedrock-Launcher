use std::time::Duration;

use gpui::*;

use super::{
    destination::Destination,
    lesson_copy::Topic,
    presentation::text,
    state::OnboardingTourState,
    targets::{ActiveTarget, Target},
};
use crate::ui::{
    animation,
    components::{
        button::{command, ghost_button},
        icon::themed_icon,
    },
    navigation::{self, AppRoute, RouteTarget},
    state::i18n::I18n,
    theme::ThemeColors,
    views::{
        download::state::{DownloadPageState, DownloadTab},
        settings::state::{SettingsPageState, SettingsTab},
    },
};

impl Topic {
    const fn destination(self) -> Destination {
        match self {
            Self::Account => Destination::Account,
            Self::Game => Destination::ExploreGame,
            Self::Library => Destination::Library,
            Self::Mods | Self::LeviLamina => Destination::ExploreMods,
            Self::Tools => Destination::Toolbox,
            Self::Appearance => Destination::Appearance,
            Self::InstallDirectory => Destination::InstallDirectory,
        }
    }

    const fn target(self) -> Target {
        match self {
            Self::Account => Target::AccountAdd,
            Self::Game => Target::GameInstall,
            Self::Library => Target::LibraryInstances,
            Self::Mods | Self::LeviLamina => Target::ModCatalog,
            Self::Tools => Target::ToolboxDiagnostics,
            Self::Appearance => Target::AppearancePalette,
            Self::InstallDirectory => Target::InstallDirectoryAdd,
        }
    }

    fn matches_route(self, cx: &App) -> bool {
        let route = navigation::current_route_target(cx);
        match self {
            Self::Account => route == RouteTarget::Builtin(AppRoute::Account),
            Self::Game | Self::Mods | Self::LeviLamina => {
                route == RouteTarget::Builtin(AppRoute::Download)
                    && cx.try_global::<DownloadPageState>().is_some_and(|page| {
                        page.tab
                            == if self == Self::Game {
                                DownloadTab::Game
                            } else {
                                DownloadTab::Mod
                            }
                    })
            }
            Self::Library => route == RouteTarget::Builtin(AppRoute::Manage),
            Self::Tools => route == RouteTarget::Tools,
            Self::Appearance | Self::InstallDirectory => {
                route == RouteTarget::Builtin(AppRoute::Settings)
                    && cx.global::<SettingsPageState>().tab
                        == if self == Self::Appearance {
                            SettingsTab::Customization
                        } else {
                            SettingsTab::Game
                        }
            }
        }
    }
}

pub(super) fn begin(topic: Topic, window: &mut Window, cx: &mut App) {
    cx.update_default_global(|state: &mut ActiveTarget, _| state.set(Some(topic.target())));
    cx.update_global(|state: &mut OnboardingTourState, _| {
        state.coach = Some(topic);
        state.error = None;
    });
    topic.destination().open(window, cx);
    window.refresh();
}

fn back(cx: &mut App) {
    cx.update_default_global(|target: &mut ActiveTarget, _| target.set(None));
    cx.update_global(|state: &mut OnboardingTourState, _| {
        state.coach = None;
        state.start_at_topics = true;
        state.generation = state.generation.wrapping_add(1);
    });
}

pub(super) fn render(
    topic: Topic,
    colors: ThemeColors,
    window: &mut Window,
    cx: &App,
) -> AnyElement {
    let returns_to_directory = matches!(topic, Topic::Appearance | Topic::InstallDirectory);
    if returns_to_directory && topic.matches_route(cx) {
        let settings = cx.global::<SettingsPageState>();
        if settings.theme_color_picker_popup_open
            || settings.background_dialog_open
            || settings.directory_editor.is_some()
        {
            return div().into_any_element();
        }
    }
    if topic == Topic::Game && cx.global::<DownloadPageState>().game_dialog.is_some() {
        return div().into_any_element();
    }
    let locale = cx.global::<I18n>().locale();
    let viewport = window.viewport_size();
    let width = px(380.).min((viewport.width - px(28.)).max(px(0.)));
    let resolved = cx
        .try_global::<ActiveTarget>()
        .filter(|active| active.target() == Some(topic.target()) && topic.matches_route(cx))
        .and_then(|active| active.bounds(cx))
        .and_then(|(target, bounds)| {
            highlight_bounds(target, bounds, viewport).map(|area| (target, area))
        });
    let (highlight, anchor) = resolved.map_or((topic.target(), None), |(target, area)| {
        (target, Some(area))
    });
    let (radius, stroke, glow) = highlight_style(highlight);
    let position = match topic {
        // Keep the right-hand directory actions ("Add", "Set as default")
        // accessible both before and after the list gains a row.
        Topic::InstallDirectory if viewport.width >= width + px(250.) => {
            let min_y = px(14.);
            let max_y = (viewport.height - px(216.)).max(min_y);
            let y = anchor.map_or(max_y, |area| (area.bottom() + px(14.)).clamp(min_y, max_y));
            point(px(16.), y)
        }
        Topic::Appearance => palette_card_position(anchor, viewport, width),
        _ => card_position(anchor, viewport, width),
    };
    let message = if anchor.is_none() {
        text(locale, "coach_offscreen")
    } else {
        match topic {
            Topic::Game if highlight == Target::GameCatalog => text(locale, "coach_game_catalog"),
            Topic::Game => text(locale, "coach_game"),
            Topic::Mods => text(locale, "coach_mods"),
            Topic::LeviLamina => text(locale, "coach_loader"),
            Topic::InstallDirectory => topic.steps(locale)[1].1.into(),
            _ => topic.steps(locale)[0].1.into(),
        }
    };
    let card = v_stack()
        .absolute()
        .left(position.x)
        .top(position.y)
        .w(width)
        .min_w(px(0.))
        .gap(px(9.))
        .px(px(16.))
        .py(px(14.))
        .rounded(px(16.))
        .border_1()
        .border_color(colors.border)
        .bg(colors.paper)
        .text_color(colors.text_primary)
        .shadow(vec![BoxShadow {
            color: black().alpha(0.19),
            offset: point(px(0.), px(8.)),
            blur_radius: px(24.),
            spread_radius: px(-5.),
        }])
        .occlude()
        .child(
            h_stack()
                .justify_between()
                .items_center()
                .gap(px(7.))
                .child(
                    h_stack()
                        .gap(px(7.))
                        .items_center()
                        .child(themed_icon(
                            lucide_gpui::icon!(compass),
                            16.,
                            colors.accent_text,
                        ))
                        .child(
                            div()
                                .text_size(px(12.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(colors.accent_text)
                                .child(text(locale, "coach_live")),
                        ),
                )
                .child(
                    ghost_button(&colors, "coach-dismiss", "")
                        .size(px(30.))
                        .px(px(0.))
                        .rounded_full()
                        .child(themed_icon(lucide_gpui::icon!(x), 15., colors.text_muted))
                        .on_click(move |e, _, cx| {
                            if e.standard_click() {
                                back(cx);
                            }
                        }),
                ),
        )
        .child(
            div()
                .text_size(px(18.))
                .font_weight(FontWeight::SEMIBOLD)
                .child(topic.title(locale)),
        )
        .child(
            div()
                .text_size(px(13.))
                .line_height(px(19.))
                .text_color(colors.text_secondary)
                .child(message),
        )
        .child(
            h_stack()
                .w_full()
                .items_center()
                .justify_between()
                .gap(px(7.))
                .flex_wrap()
                .children(anchor.is_none().then(|| {
                    ghost_button(
                        &colors,
                        "coach-back-to-topics",
                        text(locale, "coach_catalog"),
                    )
                    .h(px(34.))
                    .on_click(|e, _, cx| {
                        if e.standard_click() {
                            back(cx);
                        }
                    })
                }))
                .child(
                    command(&colors, "coach-next", true)
                        .h(px(34.))
                        .child(if anchor.is_none() {
                            text(locale, "coach_retarget")
                        } else {
                            text(locale, "coach_catalog")
                        })
                        .on_click(move |e, window, cx| {
                            if !e.standard_click() {
                                return;
                            }
                            if anchor.is_none() {
                                begin(topic, window, cx);
                            } else {
                                back(cx);
                            }
                        }),
                ),
        );
    let card = if crate::core::ui_prefs::reduced_motion() {
        card.into_any_element()
    } else {
        card.with_visual_animation(
            ("coach-tip", topic as usize),
            animation::ease_out_cubic_motion(Duration::from_millis(200))
                .with_property(AnimationProperty::opacity(0.35, 1.0))
                .with_property(AnimationProperty::translation(
                    point(px(0.), px(7.)),
                    Point::default(),
                )),
        )
        .expect("tip entrance only changes presentation")
        .into_any_element()
    };
    div()
        .absolute()
        .inset_0()
        .children(anchor.map(|area| {
            let ring = div()
                .absolute()
                .top(area.top())
                .left(area.left())
                .w(area.size.width)
                .h(area.size.height)
                .rounded(radius.min(area.size.height / 2.))
                .when(stroke == px(1.), |ring| ring.border_1())
                .when(stroke == px(2.), |ring| ring.border_2())
                .border_color(colors.accent)
                .shadow(vec![BoxShadow {
                    color: colors.accent.alpha(glow),
                    blur_radius: px(7.),
                    offset: Point::default(),
                    spread_radius: px(0.),
                }]);
            if crate::core::ui_prefs::reduced_motion() {
                return ring.into_any_element();
            }
            ring.with_visual_animation(
                ("coach-ring", topic as usize),
                animation::ease_out_cubic_motion(Duration::from_millis(170))
                    .with_property(AnimationProperty::opacity(0.3, 1.0)),
            )
            .expect("ring fade is paint only")
            .into_any_element()
        }))
        .child(card)
        .into_any_element()
}

fn highlight_style(target: Target) -> (Pixels, Pixels, f32) {
    match target {
        Target::LibraryInstances | Target::ModCatalog | Target::GameCatalog => {
            (px(7.), px(1.), 0.17)
        }
        Target::AppearancePalette => (px(9.), px(1.), 0.13),
        Target::AccountAdd
        | Target::GameInstall
        | Target::ToolboxDiagnostics
        | Target::InstallDirectoryAdd => (px(11.), px(2.), 0.22),
    }
}

fn highlight_bounds(
    target: Target,
    bounds: Bounds<Pixels>,
    view: Size<Pixels>,
) -> Option<Bounds<Pixels>> {
    if bounds.left() < px(0.)
        || bounds.top() < px(0.)
        || bounds.right() > view.width
        || bounds.bottom() > view.height
    {
        return None;
    }
    // Tabs should follow the label and underline rather than the full tall hitbox.
    let tabs = matches!(
        target,
        Target::LibraryInstances | Target::ModCatalog | Target::GameCatalog
    );
    let horizontal = px(if tabs { 6. } else { 3. });
    let top = px(if tabs { -8. } else { 3. });
    let bottom_padding = px(if tabs { 1. } else { 3. });
    let x = (bounds.left() - horizontal).max(px(1.));
    let y = (bounds.top() - top).max(px(1.));
    let right = (bounds.right() + horizontal).min(view.width - px(1.));
    let bottom = (bounds.bottom() + bottom_padding).min(view.height - px(1.));
    Some(Bounds::new(point(x, y), size(right - x, bottom - y)))
}

fn palette_card_position(
    anchor: Option<Bounds<Pixels>>,
    view: Size<Pixels>,
    width: Pixels,
) -> Point<Pixels> {
    if let Some(area) = anchor {
        let left = area.left() - width - px(14.);
        if left >= px(14.) {
            // Reserve the right column for the theme controls and their real picker.
            let y = area
                .top()
                .clamp(px(14.), (view.height - px(204.)).max(px(14.)));
            return point(left, y);
        }
    }
    card_position(anchor, view, width)
}

fn card_position(
    anchor: Option<Bounds<Pixels>>,
    view: Size<Pixels>,
    width: Pixels,
) -> Point<Pixels> {
    let margin = px(14.);
    let gap = px(12.);
    let height = px(190.);
    let xmax = (view.width - width - margin).max(margin);
    let ymax = (view.height - height - margin).max(margin);
    let Some(anchor) = anchor else {
        return point(xmax, ymax);
    };
    let x = (anchor.left() + (anchor.size.width - width) / 2.).clamp(margin, xmax);
    let below = anchor.bottom() + gap;
    if below <= ymax {
        return point(x, below);
    }
    let above = anchor.top() - height - gap;
    if above >= margin {
        return point(x, above);
    }
    let right = anchor.right() + gap;
    if right <= xmax {
        return point(right, anchor.top().clamp(margin, ymax));
    }
    let left = anchor.left() - width - gap;
    if left >= margin {
        return point(left, anchor.top().clamp(margin, ymax));
    }
    point(xmax, if anchor.top() >= height { margin } else { ymax })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn card_switches_sides_when_the_highlight_is_near_the_bottom() {
        let screen = size(px(820.), px(560.));
        let area = Bounds::new(point(px(320.), px(465.)), size(px(110.), px(45.)));
        let card = card_position(Some(area), screen, px(380.));
        assert!(card.y + px(190.) < area.top());
        assert!(card.x >= px(14.));
    }
}
