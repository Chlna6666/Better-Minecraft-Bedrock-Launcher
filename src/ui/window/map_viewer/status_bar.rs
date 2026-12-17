use crate::tasks::TaskStage;
use super::model::*;
use super::panels::{compact_activity_label, panel_title};
use crate::ui::components::{icon::themed_icon, tooltip::Tooltip};
use super::prelude::*;

impl View {
    pub(super) fn set_chunk_transfer_progress(&mut self, progress: ChunkTransferProgress) {
        self.professional.last_chunk_transfer_progress = Some(progress.clone());
        self.professional.last_chunk_transfer_finished_at = None;
        self.professional.chunk_transfer_progress = Some(progress);
    }

    pub(super) fn finish_chunk_transfer_progress(&mut self) {
        if let Some(progress) = self.professional.chunk_transfer_progress.take() {
            self.professional.last_chunk_transfer_progress = Some(progress);
        }
        self.professional.last_chunk_transfer_finished_at = Some(Instant::now());
    }

    pub(super) fn complete_chunk_transfer_progress(&mut self) {
        if let Some(mut progress) = self.professional.chunk_transfer_progress.clone() {
            progress.completed = progress.total;
            self.professional.last_chunk_transfer_progress = Some(progress);
        }
        self.professional.chunk_transfer_progress = None;
        self.professional.last_chunk_transfer_finished_at = Some(Instant::now());
    }

    fn visible_chunk_transfer_progress(&self) -> Option<(&ChunkTransferProgress, bool)> {
        if let Some(progress) = self.professional.chunk_transfer_progress.as_ref() {
            return Some((progress, true));
        }
        let finished_at = self.professional.last_chunk_transfer_finished_at?;
        if finished_at.elapsed() <= CHUNK_TRANSFER_FINISHED_RETENTION {
            return self
                .professional
                .last_chunk_transfer_progress
                .as_ref()
                .map(|progress| (progress, false));
        }
        None
    }

    pub(super) fn spawn_task_updates(&mut self, cx: &mut Context<Self>) {
        let mut updates = task_manager::subscribe_task_updates();
        let task = cx.spawn(async move |handle, cx| {
            loop {
                let first_snapshot = match updates.recv().await {
                    Ok(snapshot) => snapshot,
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                        return Ok::<(), anyhow::Error>(());
                    }
                };

                let mut batch = FxHashMap::default();
                if is_map_window_task_snapshot(first_snapshot.as_ref()) {
                    batch.insert(first_snapshot.id.clone(), first_snapshot);
                }
                loop {
                    match updates.try_recv() {
                        Ok(snapshot) => {
                            if is_map_window_task_snapshot(snapshot.as_ref()) {
                                batch.insert(snapshot.id.clone(), snapshot);
                            }
                        }
                        Err(tokio::sync::broadcast::error::TryRecvError::Lagged(_)) => continue,
                        Err(tokio::sync::broadcast::error::TryRecvError::Empty) => break,
                        Err(tokio::sync::broadcast::error::TryRecvError::Closed) => {
                            return Ok::<(), anyhow::Error>(());
                        }
                    }
                }
                if batch.is_empty() {
                    continue;
                }
                let snapshots = batch.into_values().collect::<Vec<_>>();

                if handle
                    .update(cx, move |this, cx| {
                        this.task_snapshots
                            .retain(|_, snapshot| is_map_window_task_snapshot(snapshot.as_ref()));
                        for snapshot in snapshots {
                            let finished_map_preview = this.map_image.task_id()
                                == Some(snapshot.id.as_ref())
                                && snapshot.is_terminal();
                            this.accept_image_snapshot(snapshot.as_ref());
                            // Do not rewrite the input while the user is typing or while
                            // unrelated tasks are publishing frequent progress changes.
                            if finished_map_preview && this.map_image.options.auto_fit {
                                this.sync_grid_fields_if_pristine(cx);
                            }
                            this.accept_install_snapshot(snapshot.as_ref(), cx);
                            this.accept_generator_task_snapshot(snapshot.as_ref(), cx);
                            this.task_snapshots.insert(snapshot.id.clone(), snapshot);
                        }
                        cx.notify();
                    })
                    .is_err()
                {
                    return Ok::<(), anyhow::Error>(());
                }
            }
        });
        self.task_updates_task = Some(task);
    }

    pub(super) fn render_map_status_bar(
        &self,
        colors: &ThemeColors,
        cx: &mut Context<Self>,
    ) -> Div {
        let i18n = cx.global::<I18n>().clone();
        let c = colors;
        let local = self.visible_chunk_transfer_progress();
        // The closed tray needs a single running task, not two sorted copies
        // of the complete task history on each pan or hover.
        let task = self.task_snapshots.values()
            .filter(|task| !task.is_terminal())
            .max_by_key(|task| (task.started_at_unix, task.last_update_unix));
        let map = self.map_canvas_visible();
        let status = if self.import_active() && !self.import_has_source() {
            match self.ui_state.workspace() {
                Workspace::Model => t!("MapViewer.core.tool_stripe.model_to_blocks"),
                Workspace::Pixels => t!("MapViewer.core.tool_stripe.pixel_art"),
                _ => t!("MapViewer.core.tool_stripe.map_art"),
            }
        } else {
            self.status.clone()
        };
        let active = self.ui_state.bottom_panel_open.then_some(self.ui_state.active_bottom_tab);
        let entries = [
            ("tile-tree", lucide_gpui::icon!(layers), t!("MapViewer.chunk_tree"), MapViewerBottomTab::ChunkTree),
            ("details", lucide_gpui::icon!(info), t!("MapViewer.details"), MapViewerBottomTab::Details),
            ("history", lucide_gpui::icon!(history), t!("MapViewer.history"), MapViewerBottomTab::History),
            ("diagnostics", lucide_gpui::icon!(activity), t!("MapViewer.diagnostics"), MapViewerBottomTab::Diagnostics),
            ("tasks", lucide_gpui::icon!(list), t!("MapViewer.studio.tasks"), MapViewerBottomTab::Tasks),
        ];
        div().h(px(IDE_STATUS_BAR_HEIGHT)).flex_none().border_t_1().border_color(c.border)
            .bg(c.paper).px(px(10.)).flex().items_center().gap(px(4.))
            .text_size(px(12.)).text_color(c.text_secondary)
            .children(entries.into_iter().map(|(id, icon, title, tab)| {
                let selected = active == Some(tab);
                let running = tab == MapViewerBottomTab::Tasks && (task.is_some() || local.is_some_and(|(_,a)| a));
                let color = if selected || running { c.accent } else { c.text_secondary };
                div().id(id).flex().flex_none().items_center().gap(px(5.)).h(px(26.)).px(px(8.))
                    .cursor_pointer().text_color(color)
                    .when(selected, |button| button.bg(c.surface_hover).border_t_2().border_color(c.accent))
                    .when(!selected, |button| button.hover(|h| h.bg(c.surface_hover)))
                    .child(themed_icon(icon, 14., color))
                    .child(title)
                    .when(running, |button| button.child(div().size(px(5.)).rounded_full().bg(c.accent)))
                    .on_mouse_down(MouseButton::Left, cx.listener(move |this,_,_,cx| {
                        this.toggle_bottom_tab(tab, cx);
                        cx.stop_propagation();
                    }))
            }))
            .child(separator(c))
            .child(Tooltip::new(status.clone()).attach(div().id("world-status").flex_1().min_w(px(0.))
                .px(px(5.)).text_ellipsis().text_size(px(11.5)).child(status)))
            .when_some(local, |bar, (progress, active)| bar.child(local_progress_inline(c, progress, active)))
            .when(local.is_none(), |bar| {
                if let Some(task) = task {
                    bar.child(task_progress_inline(c, &i18n, task))
                } else if map {
                    let center = self.viewport.center_block(self.active_layout);
                    let hover = self.hover_chunk_pos();
                    let label = compact_activity_label(&i18n, self);
                    bar.child(div().flex_none().px(px(6.)).child(label))
                        .when(self.window_width >= 1130., |bar| {
                            bar.child(separator(c)).child(div().px(px(6.)).child(t!(
                                "MapViewer.studio.coords", x = hover.x, z = hover.z,
                                cx = center.0.div_euclid(16), cz = center.1.div_euclid(16)
                            )))
                        })
                } else { bar }
            })
            .when(active.is_some(), |bar| {
                bar.child(div().size(px(26.)).flex().items_center().justify_center().rounded(px(7.))
                    .cursor_pointer().hover(|h| h.bg(c.surface_hover))
                    .child(themed_icon(lucide_gpui::icon!(chevron_down), 15., c.text_primary))
                    .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| this.toggle_bottom_panel(cx))))
            })
    }

    pub(super) fn render_operation_progress_panel(
        &self,
        colors: &ThemeColors,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let i18n = cx.global::<I18n>().clone();
        let active_tasks = self.active_task_snapshots();
        let finished_tasks = self.finished_task_snapshots(3);

        div()
            .flex_1()
            .min_w(px(0.))
            .min_h(px(0.))
            .p(px(12.))
            .flex()
            .flex_col()
            .gap(px(10.0))
            .overflow_y_scrollbar()
            .child(panel_title(colors, t!("MapViewer.current_progress")))
            .when_some(
                self.visible_chunk_transfer_progress(),
                |this, (progress, active)| {
                    this.child(local_progress_card(colors, progress, active))
                },
            )
            .when(
                self.visible_chunk_transfer_progress().is_none() && active_tasks.is_empty(),
                |this| {
                    this.child(
                        div()
                            .min_w(px(0.))
                            .text_size(px(12.0))
                            .line_height(px(18.0))
                            .text_color(colors.text_muted)
                            .child(t!("MapViewer.no_running_tasks")),
                    )
                },
            )
            .children(
                active_tasks
                    .iter()
                    .map(|snapshot| task_progress_card(colors, &i18n, snapshot).into_any_element()),
            )
            .when(!finished_tasks.is_empty(), |this| {
                this.child(
                    div()
                        .pt(px(4.0))
                        .border_t_1()
                        .border_color(Hsla {
                            a: 0.18,
                            ..colors.border
                        })
                        .flex()
                        .flex_col()
                        .gap(px(6.0))
                        .child(
                            div()
                                .text_size(px(11.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(colors.text_muted)
                                .child(t!("MapViewer.recent_completed")),
                        )
                        .children(finished_tasks.iter().map(|snapshot| {
                            finished_task_row(colors, &i18n, snapshot).into_any_element()
                        })),
                )
            })
    }

    fn active_task_snapshots(&self) -> Vec<Arc<TaskSnapshot>> {
        let mut snapshots = self
            .task_snapshots
            .values()
            .filter(|snapshot| !snapshot.is_terminal())
            .cloned()
            .collect::<Vec<_>>();
        snapshots.sort_by(|left, right| {
            right
                .started_at_unix
                .cmp(&left.started_at_unix)
                .then_with(|| right.last_update_unix.cmp(&left.last_update_unix))
                .then_with(|| left.title.cmp(&right.title))
        });
        snapshots
    }

    fn finished_task_snapshots(&self, limit: usize) -> Vec<Arc<TaskSnapshot>> {
        let mut snapshots = self
            .task_snapshots
            .values()
            .filter(|snapshot| {
                matches!(
                    snapshot.status.as_ref(),
                    "completed" | "cancelled" | "error"
                )
            })
            .cloned()
            .collect::<Vec<_>>();
        snapshots.sort_by(|left, right| {
            right
                .last_update_unix
                .cmp(&left.last_update_unix)
                .then_with(|| right.sequence.cmp(&left.sequence))
        });
        snapshots.truncate(limit);
        snapshots
    }
}

fn is_map_window_task_snapshot(snapshot: &TaskSnapshot) -> bool {
    is_map_window_task_stage(&snapshot.stage)
}

fn is_map_window_task_stage(stage: &TaskStage) -> bool {
    stage.code().starts_with("map_")
}

#[cfg(test)]
mod task_filter_tests {
    use crate::tasks::TaskStage;
    use super::is_map_window_task_stage;

    #[test]
    fn keeps_all_generator_preview_stages_visible() {
        for stage in [
            TaskStage::MAP_DECODE_IMAGE,
            TaskStage::MAP_SCALE_AND_SLICE,
            TaskStage::MAP_GENERATE_MAPS,
            TaskStage::MAP_MERGE_PREVIEW,
            TaskStage::MAP_READ_SOURCE,
            TaskStage::MAP_MATCH_BLOCKS,
            TaskStage::MAP_VOXELIZE,
            TaskStage::MAP_SAVE_PREVIEW,
            TaskStage::MAP_CHECK_FRAME_AREA,
            TaskStage::MAP_PASTE,
            TaskStage::MAP_REFRESH,
            TaskStage::MAP_DELETE,
        ] {
            assert!(
                is_map_window_task_stage(&stage),
                "missing stage: {stage}"
            );
        }
    }
}

fn local_progress_inline(
    colors: &ThemeColors,
    progress: &ChunkTransferProgress,
    active: bool,
) -> Div {
    let progress_color = if active {
        colors.accent
    } else {
        colors.stat_green_text
    };
    div()
        .w(px(318.0))
        .flex_none()
        .h(px(22.0))
        .px(px(8.0))
        .rounded(px(crate::ui::theme::tokens::radius::SM))
        .border_1()
        .border_color(Hsla {
            a: CHROME_HAIRLINE_ALPHA,
            ..colors.border
        })
        .bg(Hsla {
            a: CHROME_ELEVATED_ALPHA,
            ..colors.surface_hover
        })
        .flex()
        .items_center()
        .gap(px(8.0))
        .overflow_hidden()
        .child(
            div()
                .w(px(104.0))
                .flex_none()
                .overflow_hidden()
                .text_ellipsis()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(if active {
                    colors.text_primary
                } else {
                    colors.stat_green_text
                })
                .child(progress.phase.label()),
        )
        .child(inline_progress_bar(
            colors,
            progress.ratio(),
            progress_color,
        ))
        .child(
            div()
                .w(px(92.0))
                .flex_none()
                .overflow_hidden()
                .text_ellipsis()
                .text_color(colors.text_secondary)
                .child(local_progress_numbers(progress)),
        )
}

fn task_progress_inline(colors: &ThemeColors, i18n: &I18n, snapshot: &TaskSnapshot) -> Div {
    let ratio = snapshot
        .percent
        .map_or(0.0, |percent| percent as f32 / 100.0);
    let color = task_status_color(colors, snapshot.status.as_ref());
    div()
        .w(px(318.0))
        .flex_none()
        .h(px(22.0))
        .px(px(8.0))
        .rounded(px(crate::ui::theme::tokens::radius::SM))
        .border_1()
        .border_color(Hsla {
            a: CHROME_HAIRLINE_ALPHA,
            ..colors.border
        })
        .bg(Hsla {
            a: CHROME_ELEVATED_ALPHA,
            ..colors.surface_hover
        })
        .flex()
        .items_center()
        .gap(px(8.0))
        .overflow_hidden()
        .child(
            div()
                .w(px(104.0))
                .flex_none()
                .overflow_hidden()
                .text_ellipsis()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(colors.text_primary)
                .child(task_stage_label(i18n, &snapshot.stage)),
        )
        .child(inline_progress_bar(colors, ratio, color))
        .child(
            div()
                .w(px(92.0))
                .flex_none()
                .overflow_hidden()
                .text_ellipsis()
                .text_color(colors.text_secondary)
                .child(task_progress_numbers(snapshot)),
        )
}

fn local_progress_card(
    colors: &ThemeColors,
    progress: &ChunkTransferProgress,
    active: bool,
) -> Div {
    let progress_color = if active {
        colors.accent
    } else {
        colors.stat_green_text
    };
    progress_card_shell(colors)
        .child(
            div()
                .text_size(px(12.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(if active {
                    colors.text_primary
                } else {
                    colors.stat_green_text
                })
                .child(progress.phase.label()),
        )
        .child(progress_bar(colors, progress.ratio(), progress_color))
        .child(
            div()
                .text_size(px(11.0))
                .text_color(colors.text_muted)
                .child(local_progress_numbers(progress)),
        )
}

fn task_progress_card(colors: &ThemeColors, i18n: &I18n, snapshot: &TaskSnapshot) -> Div {
    let ratio = snapshot.percent.map(|percent| percent as f32 / 100.0);
    progress_card_shell(colors)
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(8.0))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .overflow_hidden()
                        .text_ellipsis()
                        .text_size(px(12.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(colors.text_primary)
                        .child(snapshot.title.to_string()),
                )
                .child(
                    div()
                        .flex_none()
                        .text_size(px(10.0))
                        .text_color(task_status_color(colors, snapshot.status.as_ref()))
                        .child(task_status_label(i18n, snapshot.status.as_ref())),
                ),
        )
        .child(progress_bar(
            colors,
            ratio.unwrap_or(0.0),
            task_status_color(colors, snapshot.status.as_ref()),
        ))
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(8.0))
                .text_size(px(11.0))
                .text_color(colors.text_muted)
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .overflow_hidden()
                        .text_ellipsis()
                        .child(snapshot.detail.as_ref().map_or_else(
                            || task_stage_label(i18n, &snapshot.stage).to_string(),
                            |detail| {
                                format!(
                                    "{} · {}",
                                    task_stage_label(i18n, &snapshot.stage),
                                    detail
                                )
                            },
                        )),
                )
                .child(task_progress_numbers(snapshot)),
        )
}

fn finished_task_row(colors: &ThemeColors, i18n: &I18n, snapshot: &TaskSnapshot) -> Div {
    div()
        .flex()
        .items_center()
        .gap(px(8.0))
        .text_size(px(11.0))
        .text_color(colors.text_muted)
        .child(
            div()
                .w(px(50.0))
                .flex_none()
                .text_color(task_status_color(colors, snapshot.status.as_ref()))
                .child(task_status_label(i18n, snapshot.status.as_ref())),
        )
        .child(
            div()
                .flex_1()
                .min_w(px(0.0))
                .overflow_hidden()
                .text_ellipsis()
                .child(snapshot.title.to_string()),
        )
}

fn progress_card_shell(colors: &ThemeColors) -> Div {
    div()
        .rounded(px(crate::ui::theme::tokens::radius::SM))
        .border_1()
        .border_color(Hsla {
            a: 0.18,
            ..colors.border
        })
        .bg(Hsla {
            a: 0.32,
            ..colors.surface
        })
        .p(px(9.0))
        .flex()
        .flex_col()
        .gap(px(7.0))
}

fn progress_bar(colors: &ThemeColors, ratio: f32, color: Hsla) -> Div {
    div()
        .w_full()
        .h(px(5.0))
        .rounded_full()
        .bg(Hsla {
            a: 0.18,
            ..colors.border
        })
        .overflow_hidden()
        .child(
            div()
                .h_full()
                .w(relative(ratio.clamp(0.0, 1.0)))
                .rounded_full()
                .bg(color),
        )
}

fn inline_progress_bar(colors: &ThemeColors, ratio: f32, color: Hsla) -> Div {
    div()
        .flex_1()
        .min_w(px(72.0))
        .h(px(6.0))
        .rounded_full()
        .bg(colors.progress_track)
        .overflow_hidden()
        .child(
            div()
                .h_full()
                .w(relative(ratio.clamp(0.0, 1.0)))
                .rounded_full()
                .bg(color),
        )
}

fn local_progress_numbers(progress: &ChunkTransferProgress) -> String {
    let completed = progress.completed.min(progress.total);
    format!(
        "{completed}/{} · {:.0}%",
        progress.total,
        progress.ratio() * 100.0
    )
}

fn task_progress_numbers(snapshot: &TaskSnapshot) -> String {
    match (snapshot.percent, snapshot.total) {
        (Some(percent), Some(total)) => {
            format!("{percent:.0}% · {}/{}", snapshot.done, total)
        }
        (Some(percent), None) => format!("{percent:.0}%"),
        (None, Some(total)) => format!("{}/{}", snapshot.done, total),
        (None, None) => snapshot.done.to_string(),
    }
}

fn task_status_label(_i18n: &I18n, status: &str) -> SharedString {
    match status {
        "running" => t!("MapViewer.running"),
        "paused" => t!("MapViewer.paused"),
        "cancelling" => t!("MapViewer.cancelling"),
        "completed" => t!("MapViewer.completed"),
        "cancelled" => t!("MapViewer.cancelled"),
        "error" => t!("MapViewer.error"),
        _ => t!("MapViewer.task"),
    }
}

fn task_stage_label(i18n: &I18n, stage: &TaskStage) -> SharedString {
    if let Some(key) = stage.label_key() {
        return i18n
            .lookup(key)
            .unwrap_or_else(|| SharedString::from(stage.code().to_owned()));
    }
    let key = match stage.code() {
        "ready" | "queued" | "starting" => "InstallProgressBar.stage_ready",
        "downloading" | "reading_body" | "url_resolved" => "InstallProgressBar.stage_downloading",
        "resolving_url" | "resolving_runner" | "resolving_proton_gdk" => {
            "InstallProgressBar.stage_resolving"
        }
        "extracting" | "extracting_proton_gdk" | "decrypting" => {
            "InstallProgressBar.stage_extracting"
        }
        "verifying" => "InstallProgressBar.stage_verifying",
        "parsing" => "common.processing",
        _ => return SharedString::from(stage.code().to_owned()),
    };
    i18n.lookup(key)
        .unwrap_or_else(|| SharedString::from(stage.code().to_owned()))
}

fn task_status_color(colors: &ThemeColors, status: &str) -> Hsla {
    match status {
        "error" => colors.danger,
        "paused" | "cancelled" => colors.text_muted,
        "completed" => colors.stat_green_text,
        _ => colors.accent,
    }
}

fn separator(colors: &ThemeColors) -> Div {
    div().w(px(1.0)).h(px(16.0)).flex_none().bg(Hsla {
        a: CHROME_HAIRLINE_ALPHA,
        ..colors.border
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn local_progress_numbers_include_count_and_percent() {
        let progress = ChunkTransferProgress {
            phase: TransferPhase::EXPORT_IMAGE,
            completed: 91,
            total: 182,
        };

        assert_eq!(local_progress_numbers(&progress), "91/182 · 50%");
    }

    #[::core::prelude::v1::test]
    fn local_progress_numbers_clamp_completed_count() {
        let progress = ChunkTransferProgress {
            phase: TransferPhase::EXPORT_IMAGE,
            completed: 200,
            total: 182,
        };

        assert_eq!(local_progress_numbers(&progress), "182/182 · 100%");
    }
}
