use crate::ui::components::{button, dialog, modal, scroll::ScrollableElement as _};
use crate::ui::navigation::{self, RouteTarget};
use crate::ui::state::diagnostics::{ConsoleSnapshot, DiagnosticsState};
use crate::ui::theme::ThemeColors;
use gpui::*;
use std::rc::Rc;

const CONSOLE_TAIL_BYTES: usize = 32 * 1024;
const CONSOLE_LINES: usize = 48;

pub(super) fn open_console(cx: &mut App) {
    let generation = cx.update_global(|state: &mut DiagnosticsState, _| {
        state.tools_console_generation = state.tools_console_generation.wrapping_add(1);
        let generation = state.tools_console_generation;
        state.tools_console = Some(ConsoleSnapshot {
            generation,
            tail: None,
            scroll: ScrollHandle::new(),
        });
        generation
    });
    cx.spawn(async move |cx| {
        let load = crate::tasks::runtime::blocking::run_io(move || {
            let path = crate::utils::file_ops::logs_dir().join("latest.log");
            crate::utils::diagnostics::read_sanitized_log_tail_bounded(&path, CONSOLE_TAIL_BYTES)
                .map(|tail| {
                    let offset = tail
                        .rmatch_indices('\n')
                        .nth(CONSOLE_LINES - 1)
                        .map_or(0, |(index, _)| index + 1);
                    SharedString::from(tail[offset..].to_owned())
                })
                .map_err(|_| ())
        })
        .await;
        let result = load.unwrap_or(Err(()));
        let _ = cx.update(|cx| {
            if cx
                .global::<DiagnosticsState>()
                .tools_console
                .as_ref()
                .is_some_and(|console| console.generation == generation)
            {
                cx.update_global(|state: &mut DiagnosticsState, _| {
                    if let Some(console) = state.tools_console.as_mut() {
                        console.tail = Some(result);
                        console.scroll.scroll_to_bottom();
                    }
                });
            }
        });
    })
    .detach();
}

pub(crate) fn close_console(cx: &mut App) {
    if cx.global::<DiagnosticsState>().tools_console.is_some() {
        cx.update_global(|state: &mut DiagnosticsState, _| state.tools_console = None);
    }
}

pub(crate) fn render_console(c: &ThemeColors, width: Pixels, cx: &App) -> Option<AnyElement> {
    let state = cx.global::<DiagnosticsState>().tools_console.as_ref()?;
    let handle = modal::DismissHandle::new();
    let x = handle.clone();
    let system = c.system_actions();
    let message = match &state.tail {
        None => t!("Diagnostics.console_loading"),
        Some(Err(())) => t!("Diagnostics.console_read_failed"),
        Some(Ok(tail)) if tail.is_empty() => t!("Diagnostics.console_empty"),
        Some(Ok(tail)) => tail.clone(),
    };
    let narrow = width <= px(760.);
    let log = div()
        .id("diagnostics-preview-console-log")
        .w_full()
        .min_h(px(0.))
        .h(px(110.5))
        .overflow_y_scrollbar()
        .track_scroll(&state.scroll)
        .rounded(px(10.))
        .border_1()
        .border_color(c.border)
        .bg(c.surface)
        .p(px(12.))
        .text_size(px(13.))
        .line_height(px(21.))
        .text_color(c.text_secondary)
        .font_family("Consolas")
        .child(
            v_stack().children(
                message
                    .lines()
                    .map(|line| div().child(SharedString::from(line.to_owned()))),
            ),
        );
    let card = dialog::container(c, px(472.))
        .child(dialog::title_bar(
            c,
            t!("TopNav.tools_console"),
            move |cx| x.dismiss(cx),
        ))
        .child(
            div()
                .min_h(px(0.))
                .flex_shrink()
                .px(px(if narrow { 16. } else { 24. }))
                .pt(px(if narrow { 19. } else { 17. }))
                .pb(px(if narrow { 25. } else { 31. }))
                .child(log),
        )
        .child(dialog::actions(
            c,
            button::secondary_button(
                &system,
                "diagnostics-advanced-console",
                t!("Diagnostics.console_advanced"),
            )
            .h(px(34.))
            .on_click(|event, _, cx| {
                if event.standard_click() {
                    close_console(cx);
                    crate::app::open_debug_window(cx);
                }
            }),
            button::primary_button(
                &system,
                "diagnostics-console-log-settings",
                t!("Diagnostics.console_settings"),
            )
            .h(px(34.))
            .on_click(|event, _, cx| {
                if event.standard_click() {
                    close_console(cx);
                    if navigation::current_route_target(cx) == RouteTarget::Tools {
                        cx.update_global(|state: &mut DiagnosticsState, _| {
                            state.tools_console_logs_here = true;
                        });
                    }
                    crate::ui::views::settings::open_diagnostics_logs(cx);
                }
            }),
        ));
    Some(modal::dismissible_layer(
        card,
        c.backdrop,
        Rc::new(close_console),
        modal::DismissOptions::default().with_handle(handle),
    ))
}
