use gpui::*;

use crate::old_ui::components::{button, dialog, modal, scroll::ScrollableElement as _};
use crate::old_ui::state::theme::ThemeState;
use crate::old_ui::theme::{DarkColors, LightColors, ThemeColors, lerp_theme_colors};
use crate::utils::file_ops::windows::{MigrationProgress, StorageMigration};

pub(crate) struct StorageMigrationState {
    migration: Option<StorageMigration>,
    phase: Phase,
}

impl Global for StorageMigrationState {}

enum Phase {
    Ready(Option<String>),
    Working(MigrationProgress),
    Restart,
}

impl StorageMigrationState {
    pub(crate) fn new(migration: Option<StorageMigration>) -> Self {
        Self {
            migration,
            phase: Phase::Ready(None),
        }
    }
}

pub(crate) fn visible(cx: &App) -> bool {
    cx.try_global::<StorageMigrationState>()
        .is_some_and(|state| state.migration.is_some())
}

pub(crate) fn working(cx: &App) -> bool {
    cx.try_global::<StorageMigrationState>()
        .is_some_and(|state| matches!(state.phase, Phase::Working(_)))
}

#[derive(Clone, Copy)]
enum Choice {
    Migrate,
    Portable,
}

fn dismiss(cx: &mut App) {
    cx.update_global(|state: &mut StorageMigrationState, _| state.migration = None);
    if let Ok(config) = crate::config::settings::read() {
        crate::startup::start_main_services(&config);
    }
    crate::app::start_services_when_visible(cx);
}

fn apply(choice: Choice, cx: &mut App) {
    let state = cx.global::<StorageMigrationState>();
    let Some(migration) = state.migration.clone() else {
        return;
    };
    if !matches!(state.phase, Phase::Ready(_)) {
        return;
    }
    let initial = match choice {
        Choice::Migrate => MigrationProgress::Scanning,
        Choice::Portable => MigrationProgress::Finishing,
    };
    let (updates, mut progress) = tokio::sync::watch::channel(initial);
    cx.update_global(|state: &mut StorageMigrationState, _| state.phase = Phase::Working(initial));
    cx.spawn(async move |cx| {
        while progress.changed().await.is_ok() {
            let next = *progress.borrow_and_update();
            if cx
                .update(|cx| {
                    cx.update_global(|state: &mut StorageMigrationState, _| {
                        if matches!(state.phase, Phase::Working(_)) {
                            state.phase = Phase::Working(next);
                        }
                    });
                })
                .is_err()
            {
                break;
            }
        }
    })
    .detach();
    cx.spawn(async move |cx| {
        let result = crate::tasks::runtime::blocking::run_io(move || match choice {
            Choice::Migrate => {
                crate::config::settings::flush_now();
                migration.migrate(|next| {
                    updates.send_if_modified(|current| {
                        let changed = std::mem::discriminant(current)
                            != std::mem::discriminant(&next)
                            || current.percent() != next.percent();
                        if changed {
                            *current = next;
                        }
                        changed
                    });
                })
            }
            Choice::Portable => migration.keep_portable(),
        })
        .await
        .and_then(|result| result.map_err(|error| format!("{error:#}")));
        cx.update(|cx| match result {
            Ok(()) if matches!(choice, Choice::Migrate) => {
                cx.update_global(|state: &mut StorageMigrationState, _| {
                    state.phase = Phase::Restart
                });
                cx.restart();
            }
            Ok(()) => dismiss(cx),
            Err(error) => cx.update_global(|state: &mut StorageMigrationState, _| {
                state.phase = Phase::Ready(Some(error));
            }),
        })
    })
    .detach();
}

pub(crate) fn render(window: &Window, cx: &App) -> Option<AnyElement> {
    let state = cx.try_global::<StorageMigrationState>()?;
    let migration = state.migration.as_ref()?;
    let theme = cx.global::<ThemeState>();
    let colors = lerp_theme_colors(
        &LightColors::theme(),
        &DarkColors::theme(),
        theme.factor(window.animation_time()),
        theme.accent,
    );
    Some(modal::layer(
        modal_card(migration, &state.phase, &colors),
        colors.backdrop,
    ))
}

fn modal_card(migration: &StorageMigration, phase: &Phase, colors: &ThemeColors) -> Div {
    let description = if migration.uses_existing_destination {
        t!("StorageMigration.existing_description")
    } else {
        t!("StorageMigration.description")
    };
    let body = div()
        .flex_1()
        .min_h(px(0.))
        .overflow_y_scrollbar()
        .child(dialog::header(
            colors,
            t!("StorageMigration.title"),
            Some(description),
        ))
        .child(
            div()
                .px(px(22.))
                .pb(px(16.))
                .flex()
                .flex_col()
                .gap(px(10.))
                .child(path_row(
                    colors,
                    t!("StorageMigration.from"),
                    &migration.source,
                ))
                .child(path_row(
                    colors,
                    t!("StorageMigration.to"),
                    &migration.destination,
                ))
                .children(match phase {
                    Phase::Ready(Some(error)) => Some(
                        div()
                            .text_size(px(13.))
                            .text_color(colors.danger)
                            .child(t!("StorageMigration.failed", error = error)),
                    ),
                    _ => None,
                }),
        );
    dialog::container(colors, px(560.))
        .child(body)
        .child(actions(migration.uses_existing_destination, phase, colors))
}

fn path_row(colors: &ThemeColors, label: SharedString, path: &std::path::Path) -> Div {
    div()
        .flex()
        .flex_col()
        .gap(px(4.))
        .min_w(px(0.))
        .child(
            div()
                .text_size(px(12.))
                .text_color(colors.text_secondary)
                .child(label),
        )
        .child(
            div()
                .text_size(px(13.))
                .text_color(colors.text_primary)
                .child(path.display().to_string()),
        )
}

fn actions(existing: bool, phase: &Phase, colors: &ThemeColors) -> Div {
    match phase {
        Phase::Ready(_) => {
            let confirm = if existing {
                t!("StorageMigration.use_existing")
            } else {
                t!("StorageMigration.migrate")
            };
            dialog::actions(
                colors,
                div()
                    .flex()
                    .flex_wrap()
                    .gap(px(8.))
                    .child(
                        button::ghost_button(colors, "storage-later", t!("StorageMigration.later"))
                            .on_click(|_, _, cx| dismiss(cx)),
                    )
                    .child(
                        button::secondary_button(
                            colors,
                            "storage-portable",
                            t!("StorageMigration.portable"),
                        )
                        .on_click(|_, _, cx| apply(Choice::Portable, cx)),
                    ),
                button::primary_button(colors, "storage-migrate", confirm)
                    .on_click(|_, _, cx| apply(Choice::Migrate, cx)),
            )
            .flex_wrap()
        }
        Phase::Working(progress) => render_progress(colors, *progress),
        Phase::Restart => dialog::actions(
            colors,
            div()
                .text_size(px(13.))
                .text_color(colors.text_secondary)
                .child(t!("StorageMigration.restarting")),
            button::primary_button(colors, "storage-restart", t!("StorageMigration.restart"))
                .on_click(|_, _, cx| cx.restart()),
        ),
    }
}

fn render_progress(colors: &ThemeColors, progress: MigrationProgress) -> Div {
    let label = match progress {
        MigrationProgress::Scanning => t!("StorageMigration.scanning"),
        MigrationProgress::Copying { .. } => t!("StorageMigration.copying"),
        MigrationProgress::Finishing => t!("StorageMigration.finishing"),
    };
    let percent = progress.percent();
    div()
        .flex()
        .flex_col()
        .gap(px(8.))
        .px(px(22.))
        .pb(px(22.))
        .child(
            div()
                .flex()
                .justify_between()
                .text_size(px(13.))
                .child(label)
                .when(!matches!(progress, MigrationProgress::Scanning), |view| {
                    view.child(format!("{percent}%"))
                }),
        )
        .child(
            div()
                .w_full()
                .h(px(6.))
                .rounded(px(3.))
                .overflow_hidden()
                .bg(colors.progress_track)
                .child(
                    div()
                        .h_full()
                        .w(relative(f32::from(percent) / 100.))
                        .bg(colors.accent),
                ),
        )
        .child(
            div()
                .text_size(px(12.))
                .text_color(colors.text_secondary)
                .child(t!("StorageMigration.keep_open")),
        )
}
