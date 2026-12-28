use crate::ui::components::icon::themed_icon;
use crate::ui::theme::ThemeColors;
use gpui::prelude::FluentBuilder as _;
use gpui::*;
use std::{cell::RefCell, rc::Rc};

pub(crate) fn selection_motion(from: Pixels) -> AnimationGroup {
    use crate::ui::animation::apple_spring;
    AnimationGroup::horizontal_edges(
        from,
        px(0.),
        apple_spring(0.34, 0.60),
        apple_spring(0.42, 0.80),
    )
}

#[derive(Clone)]
pub struct TabItem {
    id: SharedString,
    label: SharedString,
    icon_path: Option<&'static str>,
    guide_target: Option<crate::ui::onboarding::targets::Target>,
    active: bool,
    on_select: Rc<dyn Fn(&mut Window, &mut App)>,
}

impl TabItem {
    pub fn new(
        id: impl Into<SharedString>,
        label: impl Into<SharedString>,
        active: bool,
        on_select: impl Fn(&mut Window, &mut App) + 'static,
    ) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            icon_path: None,
            guide_target: None,
            active,
            on_select: Rc::new(on_select),
        }
    }

    pub(crate) fn guide_target(mut self, target: Option<crate::ui::onboarding::targets::Target>) -> Self {
        self.guide_target = target;
        self
    }

    pub fn icon(mut self, icon_path: &'static str) -> Self {
        self.icon_path = Some(icon_path);
        self
    }
}

#[derive(Clone, Copy)]
enum SectionGap {
    Fixed(Pixels),
    Library,
}

#[derive(Clone, Copy)]
struct SectionSpacing {
    gap: SectionGap,
    height: Pixels,
}

/// Extra horizontal padding inside a standard page_frame, matching the HTML
/// content rail without changing the title bar or the independently centered Settings panes.
pub(crate) fn section_content_inset(viewport: Pixels) -> Pixels {
    use crate::ui::components::page_shell::{PAGE_INSET_X, PAGE_MAX_WIDTH};
    let viewport_px = viewport / px(1.);
    let reference_gutter = if viewport_px <= 760. {
        px(18.)
    } else {
        px((viewport_px * 0.031).clamp(24., 64.))
    };
    let reference_left = ((viewport - PAGE_MAX_WIDTH) / 2.).max(px(0.));
    (reference_left + reference_gutter - reference_left.max(PAGE_INSET_X)).max(px(0.))
}

/// Neutral segmented selection used by the new library detail and statistics controls.
pub(crate) fn segmented_colors(c: &ThemeColors) -> ThemeColors {
    ThemeColors {
        paper: c.surface,
        accent_wash: c.paper,
        ..*c
    }
}

#[derive(IntoElement)]
pub struct Tabs {
    id: SharedString,
    colors: ThemeColors,
    items: Vec<TabItem>,
    height: Pixels,
    width: Option<Pixels>,
    section_tabs: bool,
    section_spacing: Option<SectionSpacing>,
    interruptible_indicator: bool,
    hover_fill: bool,
    embedded: bool,
    reference_segment: bool,
}

impl Tabs {
    pub fn new(id: impl Into<SharedString>, c: &ThemeColors, items: Vec<TabItem>) -> Self {
        Self {
            id: id.into(),
            colors: *c,
            items,
            height: px(44.),
            width: None,
            section_tabs: false,
            section_spacing: None,
            interruptible_indicator: false,
            hover_fill: true,
            embedded: false,
            reference_segment: false,
        }
    }
    pub fn height(mut self, h: Pixels) -> Self {
        self.height = h;
        self
    }
    pub fn item_width(mut self, w: Pixels) -> Self {
        self.width = Some(w);
        self
    }
    pub fn without_hover_fill(mut self) -> Self {
        self.hover_fill = false;
        self
    }
    pub(crate) fn embedded(mut self) -> Self {
        self.embedded = true;
        self
    }
    pub(crate) fn reference_segment(mut self) -> Self {
        self.reference_segment = true;
        self
    }

    pub(crate) fn interruptible_indicator(mut self) -> Self {
        self.interruptible_indicator = true;
        self
    }

    pub fn section_tabs(mut self) -> Self {
        self.section_tabs = true;
        self
    }

    pub(crate) fn section_spacing(mut self, gap: Pixels, height: Pixels) -> Self {
        self.section_spacing = Some(SectionSpacing {
            gap: SectionGap::Fixed(gap),
            height,
        });
        self
    }

    pub(crate) fn library_section_spacing(mut self) -> Self {
        self.section_spacing = Some(SectionSpacing {
            gap: SectionGap::Library,
            height: px(44.),
        });
        self
    }
}

impl RenderOnce for Tabs {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let c = self.colors;
        let items = Rc::new(self.items);
        let active = items.iter().position(|item| item.active);
        let section_spacing = if self.section_tabs {
            self.section_spacing
        } else {
            None
        };
        let gap = match section_spacing.map(|spacing| spacing.gap) {
            Some(SectionGap::Fixed(gap)) => gap,
            Some(SectionGap::Library) => {
                px((window.viewport_size().width / px(1.) * 0.031).clamp(18., 40.))
            }
            None => px(if self.reference_segment { 0. } else { 2. }),
        };
        let hit_slop = if self.section_tabs
            && matches!(section_spacing.map(|spacing| spacing.gap), Some(SectionGap::Library))
        {
            px(7.)
        } else {
            px(0.)
        };
        let label_padding = if section_spacing.is_some() {
            2.
        } else if self.section_tabs {
            18.
        } else {
            16.
        };
        let item_height = section_spacing.map_or(
            self.height - px(if self.reference_segment { 6. } else { 8. }),
            |spacing| spacing.height - px(1.),
        );
        let reference_segment = self.reference_segment;
        let font_size = if reference_segment { 13. } else { 14. };
        let inactive_segment_hover: Hsla = if c.accent_wash.l < 0.5 {
            Rgba::from(c.paper).blend(rgba(0xffffff13)).into()
        } else {
            Rgba::from(c.paper).blend(rgba(0x0000000b)).into()
        };
        let owner_view = window.current_view();
        // Keep a press paired to the same semantic tab even if the retained rail is
        // replaced between down and up. The transition itself owns no input state.
        let press = self.interruptible_indicator.then(|| {
            window.use_keyed_state(
                (ElementId::from(self.id.clone()), "section-press"),
                cx,
                |_, _| Rc::new(RefCell::new(None::<SharedString>)),
            ).read(cx).clone()
        });
        let animate_indicator =
            self.interruptible_indicator && !crate::core::ui_prefs::reduced_motion();
        let now = window.animation_time();
        let hovered = self.section_tabs.then(|| {
            window.use_keyed_state(
                (ElementId::from(self.id.clone()), "section-hover"),
                cx,
                |_, _| None::<usize>,
            )
        });
        let hovered_index = hovered.as_ref().and_then(|state| *state.read(cx));
        let mut style = window.text_style();
        style.font_weight = FontWeight::SEMIBOLD;
        let widths = items
            .iter()
            .map(|item| {
                let label = &item.label;
                let measured = window
                    .text_system()
                    .shape_line(
                        label.clone(),
                        px(font_size),
                        &[style.to_run(label.len())],
                        None,
                    )
                    .width;
                let icon = if item.icon_path.is_some() {
                    px(20.)
                } else {
                    px(0.)
                };
                (measured + px(label_padding) + icon).max(self.width.unwrap_or(px(0.)))
            })
            .collect::<Vec<_>>();
        let mut bar = h_stack()
            .id(self.id.clone())
            .relative()
            .min_w(px(0.))
            .max_w_full()
            .flex_none()
            .gap(gap)
            .items_center()
            .when(self.section_tabs, |bar| {
                bar.w_full().flex_wrap().border_b_1().border_color(c.border)
            })
            .when(!self.section_tabs, |bar| {
                bar.h(self.height)
                    .p(px(3.))
                    .rounded(px(if self.reference_segment { 10. } else { 13. }))
                    .bg(c.paper)
                    .border_1()
                    .border_color(if self.embedded {
                        transparent_black()
                    } else {
                        c.border
                    })
                    .overflow_x_scroll()
            });
        let focus = Rc::new(
            items
                .iter()
                .enumerate()
                .map(|(i, item)| {
                    window
                        .use_keyed_state(
                            (ElementId::from(self.id.clone()), item.id.clone()),
                            cx,
                            |_, cx| cx.focus_handle(),
                        )
                        .read(cx)
                        .clone()
                        .tab_stop(Some(i) == active.or(Some(0)))
                })
                .collect::<Vec<_>>(),
        );
        for (i, item) in items.iter().enumerate() {
            let ink = if item.active && self.section_tabs {
                c.accent_text
            } else if item.active || hovered_index == Some(i) {
                c.text_primary
            } else {
                c.text_secondary
            };
            let select = item.on_select.clone();
            let choices = items.clone();
            let focus = focus.clone();
            let hover = hovered.clone();
            let indicator = self.interruptible_indicator.then(|| {
                let target = if item.active { 1. } else { 0. };
                window.with_global_id(
                    (ElementId::from(self.id.clone()), item.id.clone()).into(),
                    |id, window| {
                        window.with_element_state(id, |old: Option<crate::ui::animation::SpringValue>, _| {
                            let mut motion = old.unwrap_or_else(|| indicator_motion(target));
                            if animate_indicator {
                                motion.retarget(target, now);
                            } else {
                                motion.snap_to(target);
                            }
                            (motion.sample(now), motion)
                        })
                    },
                )
            });
            let select_key = select.clone();
            let handles_pointer = press.is_some();
            let semantic_id = item.id.clone();
            let tab = div()
                .id(item.id.clone())
                .cursor_pointer()
                .active(|s| s.opacity(0.82))
                .track_focus(&focus[i])
                .h(item_height)
                .w(widths[i] + hit_slop * 2.)
                .mx(-hit_slop)
                .flex_none()
                .flex()
                .gap(px(5.))
                .items_center()
                .justify_center()
                .relative()
                .rounded(px(if self.section_tabs {
                    6.
                } else if self.reference_segment {
                    8.
                } else {
                    9.
                }))
                .when(item.active && !self.section_tabs, |tab| {
                    tab.bg(c.accent_wash).when(self.reference_segment, |tab| {
                        tab.shadow(vec![BoxShadow {
                            color: rgba(0x00000022).into(),
                            blur_radius: px(5.),
                            spread_radius: px(0.),
                            offset: point(px(0.), px(1.)),
                        }])
                    })
                })
                .when(self.section_tabs && (item.active || indicator.is_some_and(|sample| !sample.done)), |tab| {
                    // Each line is anchored to its own label, even on wrapped rails.
                    // Retarget its alpha instead of remounting the line at zero.
                    let edge = if section_spacing.is_some() {
                        px(0.)
                    } else {
                        px(9.)
                    };
                    let underline = div()
                        .absolute()
                        .left(edge + hit_slop)
                        .right(edge + hit_slop)
                        .bottom(px(0.))
                        .h(px(if section_spacing.is_some() { 3. } else { 2. }))
                        .rounded(px(2.))
                        .bg(c.accent_text);
                    if let Some(sample) = indicator {
                        tab.child(underline.with_stable_sampled_animation(
                            "section-tab-indicator",
                            AnimationProperty::opacity(0., 1.),
                            sample.value.clamp(0., 1.),
                            !sample.done,
                        ))
                    } else {
                        tab.child(underline)
                    }
                })
                .whitespace_nowrap()
                .text_size(px(font_size))
                .text_color(ink)
                .font_weight(
                    if (!self.section_tabs && !self.reference_segment) || item.active {
                        FontWeight::SEMIBOLD
                    } else {
                        if self.reference_segment {
                            FontWeight::NORMAL
                        } else {
                            FontWeight::MEDIUM
                        }
                    },
                )
                .when(!self.section_tabs && !item.active && self.hover_fill, |s| {
                    s.hover(move |s| {
                        s.bg(if reference_segment {
                            inactive_segment_hover
                        } else {
                            c.surface_hover
                        })
                    })
                })
                .when_some(hover, |tab, hover| {
                    tab.on_hover(move |over, _, cx| {
                        let current = *hover.read(cx);
                        let next = if *over {
                            Some(i)
                        } else if current == Some(i) {
                            None
                        } else {
                            current
                        };
                        if next != current {
                            hover.update(cx, |selected, _| *selected = next);
                            // The BMCBL retained text scene needs notification from the
                            // owning view, not just a paint-only style refinement.
                            cx.notify(owner_view);
                        }
                    })
                })
                .focus_visible(|s| s.underline().text_color(c.accent_text))
                .when_some(item.icon_path, |s, path| {
                    s.child(themed_icon(path, 15., ink))
                })
                .child(item.label.clone())
                .when_some(item.guide_target, |tab, target| {
                    tab.child(crate::ui::onboarding::targets::observe(target))
                })
                .when_some(press.clone(), |tab, press| {
                    let down = press.clone();
                    let outside = press.clone();
                    let pressed_id = semantic_id.clone();
                    let outside_id = semantic_id.clone();
                    tab.on_mouse_down(MouseButton::Left, move |_, _, _| {
                        down.replace(Some(pressed_id.clone()));
                    })
                    .on_mouse_up_out(MouseButton::Left, move |_, _, _| {
                        if outside.borrow().as_ref() == Some(&outside_id) {
                            outside.replace(None);
                        }
                    })
                    .on_mouse_up(MouseButton::Left, move |_, w, cx| {
                        if press.borrow().as_ref() == Some(&semantic_id) {
                            press.replace(None);
                            select(w, cx);
                        }
                    })
                })
                .on_click(move |event, w, cx| {
                    if !handles_pointer || matches!(event, ClickEvent::Keyboard(_)) {
                        select_key(w, cx);
                    }
                })
                .on_key_down(move |e, w, cx| {
                    let n = choices.len();
                    let next = match e.keystroke.key.as_str() {
                        "left" => (i + n - 1) % n,
                        "right" => (i + 1) % n,
                        "home" => 0,
                        "end" => n - 1,
                        _ => return,
                    };
                    cx.stop_propagation();
                    w.focus(&focus[next], cx);
                    (choices[next].on_select)(w, cx);
                });
            bar = bar.child(tab);
        }
        bar
    }
}

fn indicator_motion(alpha: f32) -> crate::ui::animation::SpringValue {
    crate::ui::animation::SpringValue::new(alpha)
        .with_spring(crate::ui::animation::apple_spring(0.20, 1.0))
}

#[cfg(test)]
mod section_spacing_tests {
    #[test]
    fn indicator_reverses_from_the_current_visual_value() {
        use std::time::{Duration, Instant};
        let start = Instant::now();
        let mut motion = super::indicator_motion(0.);
        motion.retarget(1., start);
        let middle = start + Duration::from_millis(45);
        let before = motion.sample(middle);
        assert!(before.value > 0. && before.value < 1.);
        motion.retarget(0., middle);
        assert!((motion.sample(middle).value - before.value).abs() < 0.0001);
        assert_eq!(motion.sample(start + Duration::from_secs(1)).value, 0.);
    }

    use super::{TabItem, Tabs, ThemeColors, section_content_inset};
    use gpui::{Context, IntoElement, Modifiers, MouseButton, Render, TestAppContext, Window, point};
    use gpui::px;

    #[derive(Default)]
    struct TabProbe {
        active: usize,
        selections: Vec<usize>,
    }

    impl Render for TabProbe {
        fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let items = ["One", "Two", "Three"].into_iter().enumerate().map(|(i, name)| {
                let view = cx.entity().downgrade();
                TabItem::new(name, name, i == self.active, move |_, cx| {
                    let _ = view.update(cx, |probe, cx| {
                        probe.active = i;
                        probe.selections.push(i);
                        cx.notify();
                    });
                })
            }).collect();
            Tabs::new("probe-tabs", &ThemeColors::new(0., None), items)
                .section_tabs()
                .item_width(px(50.))
                .section_spacing(px(10.), px(44.))
                .interruptible_indicator()
        }
    }

    #[gpui::test]
    fn section_tabs_commit_each_quick_release_and_cancel_release_outside(cx: &mut TestAppContext) {
        let (probe, visual) = cx.add_window_view(|_, _| TabProbe::default());
        let modifiers = Modifiers::none();
        let first = point(px(25.), px(20.));
        let second = point(px(85.), px(20.));
        let third = point(px(145.), px(20.));
        visual.simulate_mouse_down(second, MouseButton::Left, modifiers);
        visual.simulate_mouse_up(third, MouseButton::Left, modifiers);
        visual.update(|_, cx| assert!(probe.read(cx).selections.is_empty()));
        for target in [second, third, second, first, third] {
            visual.simulate_click(target, modifiers);
        }
        visual.update(|_, cx| {
            let probe = probe.read(cx);
            assert_eq!(probe.selections, [1, 2, 1, 0, 2]);
            assert_eq!(probe.active, 2);
        });
    }

    #[test]
    fn reference_gutters_adjust_inside_the_existing_page_frame() {
        assert_eq!(section_content_inset(px(760.)), px(2.));
        assert!((section_content_inset(px(1069.)) - px(17.139)).abs() < px(0.01));
        assert!((section_content_inset(px(1366.)) - px(42.346)).abs() < px(0.01));
    }
}
