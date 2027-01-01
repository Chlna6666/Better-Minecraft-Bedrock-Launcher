use gpui::*;
use std::{path::Path, rc::Rc};

use crate::ui::components::{
    button, dialog, modal, scroll::ScrollableElement as _, tooltip::Tooltip,
};
use crate::ui::state::theme::ThemeState;
use crate::ui::theme::ThemeColors;
use crate::utils::file_ops::windows::{ManualMigration, MigrationProgress, StorageMigration};

pub(crate) struct StorageMigrationState {
    migration: Option<StorageMigration>,
    manual: Option<ManualPrompt>,
    phase: Phase,
}

struct ManualPrompt {
    plan: ManualMigration,
    dismiss: modal::DismissHandle,
    busy: bool,
    error: Option<String>,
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
            manual: None,
            phase: Phase::Ready(None),
        }
    }
}

pub(crate) fn visible(cx: &App) -> bool {
    cx.try_global::<StorageMigrationState>()
        .is_some_and(|state| state.migration.is_some() || state.manual.is_some())
}

/// The initial storage decision must resolve before reading its instance root.
/// Opening the manual migration scheduler does not suspend normal refreshes.
pub(crate) fn startup_pending(cx: &App) -> bool {
    cx.try_global::<StorageMigrationState>()
        .is_some_and(|state| state.migration.is_some())
}

pub(crate) fn working(cx: &App) -> bool {
    cx.try_global::<StorageMigrationState>()
        .is_some_and(|state| matches!(state.phase, Phase::Working(_)))
}

/// Entry point from Settings / Tools. Opening or dismissing this view has no
/// persistent effects. Only its explicit schedule/cancel control writes a flag.
pub(crate) fn open_manual(cx: &mut App) {
    if visible(cx) {
        return;
    }
    cx.spawn(async move |cx| {
        let result = crate::tasks::runtime::blocking::run_io(ManualMigration::for_current_process)
            .await
            .and_then(|result| result.map_err(|error| format!("{error:#}")));
        let _ = cx.update(|cx| {
            if visible(cx) {
                return;
            }
            match result {
                Ok(plan) => cx.update_global(|state: &mut StorageMigrationState, _| {
                    state.manual = Some(ManualPrompt {
                        plan,
                        dismiss: modal::DismissHandle::new(),
                        busy: false,
                        error: None,
                    });
                }),
                Err(error) => {
                    crate::ui::components::toast::error(
                        cx,
                        t!("StorageMigration.manual_unavailable", error = &error),
                    );
                }
            }
        });
    })
    .detach();
}

fn apply_manual(cancel: bool, cx: &mut App) {
    let plan = cx.update_global(|state: &mut StorageMigrationState, _| {
        let prompt = state.manual.as_mut()?;
        if prompt.busy || prompt.plan.pending != cancel {
            return None;
        }
        prompt.busy = true;
        prompt.error = None;
        Some(prompt.plan.clone())
    });
    let Some(plan) = plan else {
        return;
    };
    cx.spawn(async move |cx| {
        let result = crate::tasks::runtime::blocking::run_io(move || {
            if cancel {
                plan.cancel()
            } else {
                plan.schedule()
            }
        })
        .await
        .and_then(|result| result.map_err(|error| format!("{error:#}")));
        let _ = cx.update(|cx| {
            let success = result.is_ok();
            cx.update_global(|state: &mut StorageMigrationState, _| {
                if let Some(prompt) = state.manual.as_mut() {
                    prompt.busy = false;
                    match result {
                        Ok(()) => prompt.plan.pending = !cancel,
                        Err(error) => prompt.error = Some(error),
                    }
                }
            });
            if success && !cancel {
                crate::ui::components::toast::success(cx, t!("StorageMigration.manual_scheduled"));
            }
        });
    })
    .detach();
}

fn render_manual(prompt: &ManualPrompt, colors: &ThemeColors) -> AnyElement {
    let handle = prompt.dismiss.clone();
    let close = handle.clone();
    let report = prompt.error.clone();
    let title = t!("StorageMigration.title");
    let label = if prompt.plan.pending {
        t!("StorageMigration.portable")
    } else {
        t!("StorageMigration.manual_schedule")
    };
    let cancel = prompt.plan.pending;
    let busy = prompt.busy;
    let card = dialog::container(colors, px(472.))
        .child(dialog::title_bar(colors, title, move |cx| {
            close.dismiss(cx)
        }))
        .child(
            v_stack()
                .w_full()
                .min_h(px(0.))
                .overflow_y_scrollbar()
                .px(px(22.))
                .py(px(14.))
                .gap(px(6.))
                .child(
                    div()
                        .text_size(px(13.))
                        .line_height(px(19.))
                        .text_color(colors.text_secondary)
                        .child(t!("StorageMigration.manual_description")),
                )
                .child(path_row(
                    colors,
                    "manual-migration-from",
                    t!("StorageMigration.from"),
                    &prompt.plan.source,
                ))
                .child(path_row(
                    colors,
                    "manual-migration-to",
                    t!("StorageMigration.to"),
                    &prompt.plan.destination,
                ))
                .when(cancel, |body| {
                    body.child(
                        div()
                            .text_size(px(13.))
                            .text_color(colors.text_secondary)
                            .child(t!("StorageMigration.manual_pending")),
                    )
                })
                .when_some(report, |body, error| {
                    body.child(
                        div()
                            .text_size(px(13.))
                            .text_color(colors.danger)
                            .child(t!("StorageMigration.failed", error = &error)),
                    )
                }),
        )
        .child(dialog::actions(
            colors,
            Empty,
            button::primary_button(colors, "manual-storage-migration-confirm", label)
                .h(px(34.))
                .opacity(if busy { 0.55 } else { 1. })
                .on_click(move |event, _, cx| {
                    if !busy && event.standard_click() {
                        apply_manual(cancel, cx);
                    }
                }),
        ));
    modal::dismissible_layer(
        card,
        colors.backdrop,
        Rc::new(|cx| {
            cx.update_global(|state: &mut StorageMigrationState, _| state.manual = None);
        }),
        modal::DismissOptions::default().with_handle(handle),
    )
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
    // Keeping portable storage or choosing "later" leaves this process
    // alive. Refresh now if the initial home load was deferred.
    crate::ui::hooks::local_versions::ensure_loaded(
        crate::ui::hooks::local_versions::VersionRefresh::IfNeeded,
        cx,
    );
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
    let theme = cx.global::<ThemeState>();
    let colors = theme.colors(window.animation_time());
    if let Some(prompt) = state.manual.as_ref() {
        return Some(render_manual(prompt, &colors));
    }
    let migration = state.migration.as_ref()?;
    Some(modal::layer(
        modal_card(
            &migration.source,
            &migration.destination,
            migration.uses_existing_destination,
            &state.phase,
            &colors,
            Actions {
                later: Rc::new(dismiss),
                portable: Rc::new(|cx| apply(Choice::Portable, cx)),
                migrate: Rc::new(|cx| apply(Choice::Migrate, cx)),
                restart: Rc::new(|cx| cx.restart()),
                preview: false,
            },
        ),
        colors.backdrop,
    ))
}

struct Actions {
    later: Rc<dyn Fn(&mut App)>,
    portable: Rc<dyn Fn(&mut App)>,
    migrate: Rc<dyn Fn(&mut App)>,
    restart: Rc<dyn Fn(&mut App)>,
    preview: bool,
}

pub(crate) fn preview(
    colors: &ThemeColors,
    step: usize,
    close: Rc<dyn Fn(&mut App)>,
    migrate: Rc<dyn Fn(&mut App)>,
) -> AnyElement {
    let phase = match step {
        0 => Phase::Ready(None),
        1 => Phase::Working(MigrationProgress::Scanning),
        2 => Phase::Working(MigrationProgress::Copying {
            copied: 42,
            total: 100,
        }),
        3 => Phase::Working(MigrationProgress::Finishing),
        _ => Phase::Restart,
    };
    let card = modal_card(
        Path::new(r"BMCBL\data"),
        Path::new(r"AppData\Roaming\BMCBL"),
        true,
        &phase,
        colors,
        Actions {
            later: close.clone(),
            portable: close.clone(),
            migrate,
            restart: close.clone(),
            preview: true,
        },
    );
    modal::dismissible_layer(
        card,
        colors.backdrop,
        close,
        modal::DismissOptions::default(),
    )
}

fn modal_card(
    source: &Path,
    destination: &Path,
    existing: bool,
    phase: &Phase,
    colors: &ThemeColors,
    callbacks: Actions,
) -> Div {
    let description = if callbacks.preview {
        t!("StorageMigration.description")
    } else if existing {
        t!("StorageMigration.existing_description")
    } else {
        t!("StorageMigration.description")
    };
    let title = t!("StorageMigration.title");
    let header = if callbacks.preview {
        let close = callbacks.later.clone();
        dialog::title_bar(colors, title, move |cx| close(cx))
    } else {
        h_stack()
            .h(px(59.))
            .flex_none()
            .px(px(24.))
            .items_center()
            .child(
                div()
                    .min_w(px(0.))
                    .truncate()
                    .text_size(px(18.))
                    .line_height(px(26.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(title),
            )
    }
    .border_b_1()
    .border_color(colors.border);
    let body = v_stack()
        .w_full()
        .min_h(px(0.))
        .overflow_y_scrollbar()
        .px(px(22.))
        .pt(px(14.))
        .pb(px(13.))
        .gap(px(4.))
        .child(
            div()
                .text_size(px(13.))
                .line_height(px(19.))
                .text_color(colors.text_secondary)
                .child(description),
        )
        .child(path_row(
            colors,
            "migration-from",
            t!("StorageMigration.from"),
            source,
        ))
        .child(path_row(
            colors,
            "migration-to",
            t!("StorageMigration.to"),
            destination,
        ))
        .when(existing, |body| {
            let launch = callbacks.migrate.clone();
            body.child(
                h_stack()
                    .min_h(px(44.))
                    .items_center()
                    .justify_between()
                    .gap(px(12.))
                    .text_size(px(14.))
                    .child(t!("StorageMigrationUi.existing"))
                    .when(
                        callbacks.preview && matches!(phase, Phase::Ready(_)),
                        |row| {
                            row.child(
                                button::ghost_button(
                                    colors,
                                    "storage-preview-existing",
                                    t!("StorageMigrationUi.continue_existing"),
                                )
                                .h(px(34.))
                                .on_click(move |_, _, cx| launch(cx)),
                            )
                        },
                    )
                    .when(!callbacks.preview, |row| {
                        row.child(
                            div()
                                .text_size(px(13.))
                                .text_color(colors.text_secondary)
                                .child(t!("StorageMigrationUi.continue_existing")),
                        )
                    }),
            )
        })
        .children(match phase {
            Phase::Ready(Some(error)) => Some(
                div()
                    .pt(px(4.))
                    .text_size(px(13.))
                    .text_color(colors.danger)
                    .child(t!("StorageMigration.failed", error = error)),
            ),
            _ => None,
        });
    dialog::container(colors, px(472.))
        .child(header)
        .child(body)
        .child(actions(existing, phase, colors, callbacks))
}

fn path_row(colors: &ThemeColors, id: &'static str, label: SharedString, path: &Path) -> Div {
    let path = SharedString::from(path.display().to_string());
    h_stack()
        .w_full()
        .min_w(px(0.))
        .min_h(px(44.))
        .py(px(7.))
        .gap(px(10.))
        .items_center()
        .justify_between()
        .border_b_1()
        .border_color(colors.border)
        .child(div().flex_1().min_w(px(0.)).text_size(px(14.)).child(label))
        .child(
            Tooltip::new(path.clone()).attach(
                div()
                    .id(id)
                    .max_w(relative(0.68))
                    .min_w(px(0.))
                    .truncate()
                    .text_size(px(13.))
                    .text_color(colors.text_secondary)
                    .child(path),
            ),
        )
}

fn actions(existing: bool, phase: &Phase, colors: &ThemeColors, callbacks: Actions) -> Div {
    let Actions {
        later,
        portable,
        migrate,
        restart,
        preview,
    } = callbacks;
    match phase {
        Phase::Ready(_) => {
            let confirm = if preview {
                t!("StorageMigrationUi.simulate")
            } else if existing {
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
                    .when(!preview, |row| {
                        row.child(
                            button::ghost_button(
                                colors,
                                "storage-later",
                                t!("StorageMigration.later"),
                            )
                            .h(px(34.))
                            .on_click(move |_, _, cx| later(cx)),
                        )
                    })
                    .child(
                        button::secondary_button(
                            colors,
                            "storage-portable",
                            t!("StorageMigration.portable"),
                        )
                        .h(px(34.))
                        .on_click(move |_, _, cx| portable(cx)),
                    ),
                button::primary_button(colors, "storage-migrate", confirm)
                    .h(px(34.))
                    .on_click(move |_, _, cx| migrate(cx)),
            )
            .flex_wrap()
        }
        Phase::Working(progress) => render_progress(colors, *progress),
        Phase::Restart => dialog::actions(
            colors,
            div()
                .text_size(px(13.))
                .text_color(colors.text_secondary)
                .child(if preview {
                    t!("StorageMigrationUi.preview_done")
                } else {
                    t!("StorageMigration.restarting")
                }),
            button::primary_button(
                colors,
                "storage-restart",
                if preview {
                    t!("AgreementUi.done")
                } else {
                    t!("StorageMigration.restart")
                },
            )
            .on_click(move |_, _, cx| restart(cx)),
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
