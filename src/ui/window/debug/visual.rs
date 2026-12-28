use crate::ui::components::toggle_switch::ToggleSwitch;
use crate::ui::theme::ThemeColors;
use gpui::*;

#[derive(Clone, Copy)]
pub(super) enum Mark {
    Surface,
    Layout,
    Element,
}
impl Mark {
    fn field(self, state: &mut WindowDebugVisualization) -> &mut bool {
        match self {
            Self::Surface => &mut state.flash_surface_updates,
            Self::Layout => &mut state.show_layout_bounds,
            Self::Element => &mut state.show_element_updates,
        }
    }
}

#[derive(Default)]
pub(super) struct VisualTools {
    pub(super) target: Option<AnyWindowHandle>,
    // Only restore fields this tool actually changed, and only if still at our value.
    changes: [Option<(bool, bool)>; 3],
}

impl VisualTools {
    pub(super) fn options(&self, cx: &mut App) -> Option<WindowDebugVisualization> {
        self.target?
            .update(cx, |_, window, cx| window.debug_visualization(cx))
            .ok()
    }

    fn flip(&mut self, mark: Mark, cx: &mut App) {
        let Some(target) = self.target else { return };
        let _ = target.update(cx, |_, window, cx| {
            let mut options = window.debug_visualization(cx);
            let field = mark.field(&mut options);
            let original = self.changes[mark as usize].map_or(*field, |(original, _)| original);
            *field = !*field;
            self.changes[mark as usize] = (original != *field).then_some((original, *field));
            window.set_debug_visualization(options, cx);
        });
    }

    pub(super) fn release(&self, cx: &mut App) {
        if self.changes.iter().all(Option::is_none) {
            return;
        }
        if let Some(target) = self.target {
            let _ = target.update(cx, |_, window, cx| {
                let options = window.debug_visualization(cx);
                let restored = self.restored(options);
                if options != restored {
                    window.set_debug_visualization(restored, cx);
                }
            });
        }
    }

    fn restored(&self, mut state: WindowDebugVisualization) -> WindowDebugVisualization {
        for mark in [Mark::Surface, Mark::Layout, Mark::Element] {
            if let Some((original, last)) = self.changes[mark as usize] {
                let field = mark.field(&mut state);
                if *field == last {
                    *field = original;
                }
            }
        }
        state
    }

    pub(super) fn toolbar(
        &self,
        colors: &ThemeColors,
        zh: bool,
        cx: &mut Context<super::DebugView>,
    ) -> Div {
        use crate::ui::components::tooltip::Tooltip;
        let options = self.options(cx);
        let controls = [
            (
                Mark::Surface,
                "debug-flash-surface-updates",
                if zh { "面更新" } else { "Surface" },
                t!("Debug.flash_surface_updates_desc"),
            ),
            (
                Mark::Layout,
                "debug-show-layout-bounds",
                if zh { "布局边界" } else { "Bounds" },
                t!("Debug.show_layout_bounds_desc"),
            ),
            (
                Mark::Element,
                "debug-show-element-updates",
                if zh { "元素刷新" } else { "Paint" },
                t!("Debug.show_element_updates_desc"),
            ),
        ];
        h_stack()
            .min_w(px(0.))
            .flex_wrap()
            .gap(px(15.))
            .items_center()
            .children(controls.into_iter().map(|(mark, id, label, desc)| {
                let handle = cx.weak_entity();
                let switch = if let Some(mut state) = options {
                    ToggleSwitch::new(id, colors, *mark.field(&mut state), move |cx| {
                        let _ = handle.update(cx, |view, cx| {
                            view.visual.flip(mark, cx);
                            cx.notify();
                        });
                    })
                    .into_any_element()
                } else {
                    div()
                        .text_color(colors.text_muted)
                        .child("—")
                        .into_any_element()
                };
                h_stack()
                    .flex_none()
                    .items_center()
                    .gap(px(6.))
                    .child(
                        Tooltip::new(desc).attach(
                            div()
                                .id(SharedString::from(format!("{id}-label")))
                                .text_size(px(12.))
                                .text_color(colors.text_secondary)
                                .child(label),
                        ),
                    )
                    .child(switch)
            }))
    }
}

#[cfg(test)]
mod tests {
    use super::VisualTools;
    use gpui::{DebugFrameOverlayMode, WindowDebugVisualization};
    #[test]
    fn closing_an_untouched_tool_preserves_the_main_window_overlay() {
        let state = WindowDebugVisualization {
            frame_time_overlay: DebugFrameOverlayMode::Full,
            show_layout_bounds: true,
            ..Default::default()
        };
        assert_eq!(VisualTools::default().restored(state), state);
    }
    #[test]
    fn restores_only_the_owned_field_and_preserves_third_party_edits() {
        let tools = VisualTools {
            changes: [Some((false, true)), None, Some((false, true))],
            ..Default::default()
        };
        let state = WindowDebugVisualization {
            frame_time_overlay: DebugFrameOverlayMode::Minimal,
            flash_surface_updates: true,
            show_layout_bounds: true,
            show_element_updates: false,
        };
        assert_eq!(
            tools.restored(state),
            WindowDebugVisualization {
                flash_surface_updates: false,
                ..state
            }
        );
    }
}
