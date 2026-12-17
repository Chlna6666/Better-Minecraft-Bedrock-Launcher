use super::*;
use super::compatibility::{VersionDisclosure, inline_action};
use crate::ui::components::{
    button::{command, ghost_control},
    html_renderer::render_document,
    tabs::{TabItem, Tabs},
    tooltip::Tooltip,
};
use crate::ui::views::download::state::{
    CurseForgeFileEntry, CurseForgeInstallStage, CurseForgeModEntry,
};

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum DetailTab {
    #[default]
    Overview,
    Files,
}

#[derive(Clone)]
pub(super) enum DetailBehavior {
    Live {
        selected_folder: Option<SharedString>,
        local_versions: LocalVersionsSnapshot,
        owner: WeakEntity<ResourcePanelView>,
    },
    Preview {
        back: Rc<dyn Fn(&mut App)>,
        select: Rc<dyn Fn(DetailTab, &mut App)>,
    },
}

impl DetailBehavior {
    fn back(&self, cx: &mut App) {
        match self {
            Self::Live { .. } => modals::close_mod_page(cx),
            Self::Preview { back, .. } => back(cx),
        }
    }

    fn select(&self, tab: DetailTab, cx: &mut App) {
        match self {
            Self::Live { owner, .. } => switch_tab(owner, tab, cx),
            Self::Preview { select, .. } => select(tab, cx),
        }
    }

    fn perform_live(&self, cx: &mut App, action: impl FnOnce(&mut App)) {
        match self {
            Self::Live { .. } => action(cx),
            Self::Preview { .. } => preview_notice(cx),
        }
    }

    fn export_file(&self, file: &CurseForgeFileEntry, cx: &mut App) {
        if matches!(self, Self::Preview { .. }) {
            preview_notice(cx);
            return;
        }
        let Some(url) = file
            .download_url
            .as_ref()
            .filter(|url| crate::core::curseforge::export::can_export(url))
        else {
            return;
        };
        match crate::core::curseforge::export::start_managed(url.to_string(), &file.file_name) {
            Ok(_) => crate::ui::components::toast::success(cx, t!("CurseForge.export_queued")),
            Err(err) => crate::ui::components::toast::error(cx, SharedString::from(err)),
        };
    }

    fn install(
        &self,
        project: &CurseForgeModEntry,
        file: Option<&CurseForgeFileEntry>,
        cx: &mut App,
    ) {
        match self {
            Self::Live {
                selected_folder,
                local_versions,
                ..
            } => {
                if let Some(file) = file {
                    let target = modals::default_install_target_for_file(
                        file,
                        selected_folder.clone(),
                        local_versions,
                    );
                    modals::open_install_modal_for_file(project.clone(), file.id, target, cx);
                } else {
                    let target =
                        modals::default_install_target(selected_folder.clone(), local_versions);
                    modals::show_install_modal(project.clone(), target, cx);
                }
            }
            Self::Preview { .. } => preview_notice(cx),
        }
    }
}

fn preview_notice(cx: &mut App) {
    crate::ui::components::toast::push(cx, t!("TopNav.preview_isolated"));
}

#[derive(Default)]
pub(super) struct DetailNavigation {
    request: Option<u64>,
    active: DetailTab,
    files_scroll: ScrollHandle,
    tab_entered_at: Option<Instant>,
}

impl DetailNavigation {
    pub fn sync(&mut self, request: u64) {
        if self.request != Some(request) {
            *self = Self {
                request: Some(request),
                ..Self::default()
            };
        }
    }

    pub fn render(
        &self,
        colors: &ThemeColors,
        i18n: &I18n,
        state: &DownloadPageState,
        image_cache: &Entity<BoundedImageCache>,
        selected_folder: Option<SharedString>,
        local_versions: &LocalVersionsSnapshot,
        window: &Window,
        owner: WeakEntity<ResourcePanelView>,
    ) -> AnyElement {
        self.render_shared(
            colors,
            i18n,
            state,
            Some(image_cache),
            window,
            DetailBehavior::Live {
                selected_folder,
                local_versions: local_versions.clone(),
                owner,
            },
        )
    }

    pub(super) fn set_tab(&mut self, tab: DetailTab) {
        if self.active != tab {
            self.active = tab;
            self.tab_entered_at = Some(crate::ui::animation::tab_fade_anchor(self.tab_entered_at, Instant::now()));
        }
    }

    pub(super) fn render_shared(
        &self,
        colors: &ThemeColors,
        i18n: &I18n,
        state: &DownloadPageState,
        image_cache: Option<&Entity<BoundedImageCache>>,
        window: &Window,
        behavior: DetailBehavior,
    ) -> AnyElement {
        let detail_colors = colors.system_actions();
        let colors = &detail_colors;
        let compact = window.viewport_size().width <= px(760.);
        let isolated = matches!(behavior, DetailBehavior::Preview { .. });
        let back_label = if isolated {
            t!("TopNav.interface_preview")
        } else {
            "CurseForge".into()
        };
        let go_back = behavior.clone();
        let back = ghost_control(colors, "cf-project-back")
            .h(px(36.))
            .px(px(9.))
            .gap(px(7.))
            .rounded(px(10.))
            .text_color(colors.text_secondary)
            .child(themed_icon(
                lucide_gpui::icon!(chevron_left),
                14.,
                colors.text_secondary,
            ))
            .child(back_label)
            .on_click(move |_, _, cx| go_back.back(cx));
        let make_tab = |key, label, tab| {
            let action = behavior.clone();
            TabItem::new(key, label, self.active == tab, move |_, cx| action.select(tab, cx))
        };
        // Keep navigation accessible regardless of either section's scroll
        // position. Only the document underneath should change or animate.
        let shelf = h_stack().w_full().min_w(px(0.)).flex_none().items_center()
            .px(px(8.)).py(px(4.)).border_b_1().border_color(colors.border)
            .child(h_stack().flex_1().min_w(px(0.)).justify_start().child(back))
            .when(state.curseforge_mod_page_mod.is_some(), |bar| {
                bar.child(Tabs::new("cf-project-section", colors, vec![
                    make_tab("overview", t!("CurseForge.project_overview"), DetailTab::Overview),
                    make_tab("files", t!("CurseForge.files"), DetailTab::Files),
                ]).height(px(32.)).item_width(px(if compact { 73. } else { 93. })))
            })
            .child(h_stack().flex_1().min_w(px(0.)).justify_end().when_some(
                state.curseforge_mod_page_mod.as_ref(), |bar, project| {
                    let url = share_actions::project_url(project);
                    let open_action = behavior.clone();
                    bar.child(icon_command(colors, "cf-open-source", lucide_gpui::icon!(globe), t!("CurseForge.website"))
                        .on_click(move |_, _, cx| open_action.perform_live(cx, |cx| cx.open_url(url.as_ref()))))
                },
            ));
        let mut page = v_stack().w_full().min_w(px(0.)).gap(px(16.));
        let Some(project) = state.curseforge_mod_page_mod.as_ref() else {
            page = page.child(if state.curseforge_mod_page_loading {
                crate::ui::views::download::common::document_skeleton(
                    colors,
                    t!("CurseForgeMod.loading"),
                )
                .into_any_element()
            } else {
                let message = state.curseforge_mod_page_error.as_ref().map_or_else(
                    || t!("CurseForge.no_resource"),
                    |error| t!("CurseForgeMod.load_failed", message = error),
                );
                status_card(
                    colors,
                    &message,
                    state
                        .curseforge_mod_page_error
                        .as_ref()
                        .map(|_| colors.danger),
                )
                .into_any_element()
            });
            return detail_shell(shelf, detail_scroll(page, &state.curseforge_mod_page_scroll, self.active));
        };

        // The files tab is for choosing a particular release. Keep the project
        // recognizable, but don't compete with the install action on each row.
        let show_files = self.active == DetailTab::Files;
        let image_size = if show_files { 32. } else if compact { 50. } else { 60. };
        let project_tile = center()
            .size(px(image_size))
            .flex_none()
            .rounded(px(if show_files { 8. } else { 13. }))
            .bg(colors.surface)
            .overflow_hidden()
            .child(project.logo_url.clone().zip(image_cache).map_or_else(
                || {
                    if isolated {
                        img("images/map/entity/fox.png")
                            .size(px(image_size * 0.78))
                            .object_fit(ObjectFit::Contain)
                            .into_any_element()
                    } else {
                        themed_icon(lucide_gpui::icon!(package), image_size * 0.5, colors.text_secondary)
                            .into_any_element()
                    }
                },
                |(url, cache)| {
                    img(url)
                        .size_full()
                        .object_fit(ObjectFit::Cover)
                        .image_cache(cache)
                        .into_any_element()
                },
            ));
        let title = div()
            .min_w(px(0.))
            .text_size(px(if show_files { 16. } else if compact { 20. } else { 24. }))
            .line_height(relative(1.2))
            .font_weight(FontWeight::SEMIBOLD)
            .when(show_files, |title| title.truncate())
            .child(project.name.clone());
        let project_heading = h_stack()
            .min_w(px(0.))
            .flex_1()
            .items_center()
            .gap(px(if show_files { 10. } else { 14. }))
            .child(project_tile)
            .child(
                v_stack()
                    .flex_1()
                    .min_w(px(0.))
                    .gap(px(4.))
                    .child(title)
                    .when(!show_files, |heading| {
                        let author: SharedString = if project.author_names.is_empty() {
                            t!("CurseForge.unknown_author")
                        } else {
                            project.author_names.iter().map(AsRef::as_ref)
                                .collect::<Vec<&str>>().join(", ").into()
                        };
                        let mut byline = format!(
                            "{} · {} {}", author, t!("CurseForge.downloads"),
                            full_download_count(project.download_count)
                        );
                        if !project.date_modified.trim().is_empty() {
                            byline.push_str(&format!(" · {} {}", t!("CurseForge.updated_at"),
                                detail_date(project.date_modified.as_ref())));
                        }
                        heading.child(div().text_size(px(13.)).line_height(relative(1.4))
                            .text_color(colors.text_secondary).child(byline))
                    }),
            );

        let share_action = behavior.clone();
        let share_entry = project.clone();
        let actions = h_stack()
            .flex_none()
            .items_center()
            .gap(px(8.))
            .child(
                icon_command(
                    colors,
                    "cf-project-share",
                    lucide_gpui::icon!(share_2),
                    t!("CurseForge.project_share"),
                )
                .on_click(move |_, _, cx| {
                    share_action
                        .perform_live(cx, |cx| share_actions::copy_share_text(&share_entry, cx))
                }),
            )
            .when(!show_files, |actions| {
                let install_entry = project.clone();
                let install_action = behavior.clone();
                actions.child(
                    command(colors, "cf-project-install", true)
                        .rounded_full()
                        .px(px(21.))
                        .child(themed_icon(
                            lucide_gpui::icon!(download),
                            15.,
                            colors.btn_primary_text,
                        ))
                        .child(t!("common.install"))
                        .on_click(move |_, _, cx| install_action.install(&install_entry, None, cx)),
                )
            });
        let lead = h_stack()
            .w_full()
            .min_w(px(0.))
            .items_center()
            .gap(px(14.))
            .pb(px(if show_files { 9. } else { 16. }))
            .border_b_1()
            .border_color(colors.border)
            .child(project_heading)
            .child(actions);

        let body = match self.active {
            DetailTab::Overview => overview(colors, i18n, state, project, compact, behavior),
            DetailTab::Files => files(colors, state, project, compact, behavior),
        };
        let scroll = match self.active {
            DetailTab::Overview => &state.curseforge_mod_page_scroll,
            DetailTab::Files => &self.files_scroll,
        };
        let content = page.gap(px(if show_files { 0. } else { 18. })).child(lead).child(body);
        let content = crate::ui::animation::fade_tab_content(
            content, "cf-project-content-fade", self.tab_entered_at, window.animation_time(),
        );
        detail_shell(shelf, detail_scroll(div().w_full().min_w(px(0.)).child(content), scroll, self.active))
    }
}

fn switch_tab(owner: &WeakEntity<ResourcePanelView>, tab: DetailTab, cx: &mut App) {
    let _ = owner.update(cx, |view, cx| {
        if view.detail.active != tab {
            view.detail.set_tab(tab);
            cx.notify();
        }
    });
}

fn detail_shell(shelf: Div, content: AnyElement) -> AnyElement {
    v_stack().size_full().min_h(px(0.)).min_w(px(0.)).child(shelf)
        .child(div().flex_1().min_h(px(0.)).min_w(px(0.)).child(content))
        .into_any_element()
}

fn detail_scroll(content: Div, scroll: &ScrollHandle, tab: DetailTab) -> AnyElement {
    div()
        .id(match tab {
            DetailTab::Overview => "cf-project-overview-scroll",
            DetailTab::Files => "cf-project-files-scroll",
        })
        .size_full()
        .min_w(px(0.))
        .min_h(px(0.))
        .overflow_y_scroll()
        .track_scroll(scroll)
        .px(px(8.))
        .pt(px(if tab == DetailTab::Files { 8. } else { 15. }))
        .pb(px(28.))
        .child(
            h_stack()
                .w_full()
                .justify_center()
                .child(content.max_w(px(1000.))),
        )
        .into_any_element()
}

fn icon_command(
    colors: &ThemeColors,
    id: &'static str,
    glyph: &'static str,
    label: SharedString,
) -> Stateful<Div> {
    Tooltip::new(label).attach(
        crate::ui::components::button::icon_action(colors, id, glyph)
            .size(px(36.))
            .rounded_full(),
    )
}

fn category_labels(
    state: &DownloadPageState,
    i18n: &I18n,
    project: &CurseForgeModEntry,
) -> Vec<SharedString> {
    project
        .category_ids
        .iter()
        .filter_map(|id| {
            state
                .curseforge_categories
                .iter()
                .find(|entry| entry.id == *id)
        })
        .map(|entry| localize_tag(i18n, entry.name.as_ref(), Some(entry.slug.as_ref())))
        .collect()
}

fn overview(
    colors: &ThemeColors,
    i18n: &I18n,
    state: &DownloadPageState,
    project: &CurseForgeModEntry,
    compact: bool,
    behavior: DetailBehavior,
) -> Div {
    let document = &state.curseforge_mod_page_document;
    let summary = project.summary.as_ref().filter(|text| !text.trim().is_empty());
    let categories = category_labels(state, i18n, project);
    let about = v_stack()
        .w_full()
        .min_w(px(0.))
        .gap(px(14.))
        .when_some(summary, |area, text| {
            area.child(div().text_size(px(14.)).line_height(relative(1.5)).child(text.clone()))
        })
        .when(state.curseforge_mod_page_loading, |area| {
            area.child(crate::ui::views::download::common::document_skeleton(
                colors,
                t!("CurseForgeMod.loading"),
            ))
        })
        .when_some(state.curseforge_mod_page_error.as_ref(), |area, error| {
            area.child(status_card(
                colors,
                &t!("CurseForgeMod.load_failed", message = error),
                Some(colors.danger),
            ))
        })
        .when(
            !state.curseforge_mod_page_loading && state.curseforge_mod_page_error.is_none(),
            |area| {
                if !document.blocks.is_empty() {
                    area.child(render_document(document, colors, i18n, None))
                } else if summary.is_none() {
                    area.child(
                        div()
                            .text_size(px(14.))
                            .text_color(colors.text_secondary)
                            .child(t!("CurseForgeMod.no_detailed_description")),
                    )
                } else {
                    area
                }
            },
        )
        .when(!categories.is_empty(), |area| {
            let tags = categories.iter().map(AsRef::as_ref).collect::<Vec<&str>>().join(" · ");
            area.child(div().text_size(px(12.)).text_color(colors.text_secondary).child(tags))
        });
    let latest = state.curseforge_install_files.first();
    let id = project.id;
    let copy = behavior.clone();
    let project_id = ghost_control(colors, "cf-project-copy-id")
        .h(px(30.))
        .px(px(5.))
        .gap(px(6.))
        .rounded(px(6.))
        .text_size(px(12.))
        .text_color(colors.text_secondary)
        .child(format!("{} {id}", t!("CurseForge.project_id")))
        .child(themed_icon(lucide_gpui::icon!(copy), 13., colors.text_secondary))
        .on_click(move |_, _, cx| {
            copy.perform_live(cx, |cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(id.to_string()));
                crate::ui::components::toast::success(
                    cx, SharedString::from(format!("{} {id}", t!("CurseForge.project_id"))),
                );
            });
        });
    let release = v_stack()
        .w_full()
        .min_w(px(0.))
        .gap(px(6.))
        .when_some(latest, |area, file| {
            let latest = t!("CurseForge.detail_latest");
            let title = match file_release_hint(file) {
                Some(version) => SharedString::from(format!("{latest}  {version}")),
                None => latest,
            };
            let area = area.child(
                div().text_size(px(16.)).font_weight(FontWeight::SEMIBOLD).child(title),
            );
            let format_name = std::path::Path::new(file.file_name.as_ref())
                .extension()
                .and_then(|ext| ext.to_str())
                .map(|ext| ext.to_ascii_uppercase())
                .unwrap_or_else(|| "—".into());
            area.child(
                v_stack().w_full().min_w(px(0.)).gap(px(6.)).pb(px(9.))
                    .border_b_1().border_color(colors.border)
                    .child(div().text_size(px(13.)).text_color(colors.text_secondary)
                        .child(t!("CurseForge.compatible_game_versions")))
                    .child(VersionDisclosure::new(("cf-overview-compatibility", file.id as usize),
                        colors, file, 3)),
            )
            .child(key_value(
                colors,
                t!("CurseForge.detail_format"),
                format_name.into(),
            ))
            .child(key_value(
                colors,
                t!("CurseForge.detail_size"),
                detail_file_size(file.file_length).into(),
            ))
        })
        .child(h_stack().items_center().justify_start().child(
            inline_action(colors, "cf-project-see-files", t!("CurseForge.view_file_list"),
                lucide_gpui::icon!(chevron_right))
                .on_click(move |_, _, cx| behavior.select(DetailTab::Files, cx)),
        ))
        .child(h_stack().justify_start().child(project_id));
    // Keep compatibility and the files shortcut above long descriptions on
    // narrow windows. Both sections use the same document scroll owner.
    if compact {
        return v_stack().w_full().min_w(px(0.)).gap(px(20.)).child(release).child(about);
    }
    h_stack()
        .w_full()
        .min_w(px(0.))
        .items_start()
        .gap(px(32.))
        .child(div().flex_1().min_w(px(0.)).child(about))
        .child(div().w(relative(0.34)).min_w(px(0.)).child(release))
}

fn key_value(colors: &ThemeColors, key: SharedString, value: SharedString) -> Div {
    h_stack()
        .w_full()
        .items_center()
        .justify_between()
        .gap(px(10.))
        .py(px(7.))
        .border_b_1()
        .border_color(colors.border)
        .text_size(px(13.))
        .child(
            div()
                .flex_none()
                .text_color(colors.text_secondary)
                .child(key),
        )
        .child(
            div()
                .min_w(px(0.))
                .text_align(TextAlign::Right)
                .child(value),
        )
}

fn files(
    colors: &ThemeColors,
    state: &DownloadPageState,
    project: &CurseForgeModEntry,
    compact: bool,
    behavior: DetailBehavior,
) -> Div {
    let mut body = v_stack().w_full().min_w(px(0.));
    if state.curseforge_install_files.is_empty() {
        return body.child(
            if state.curseforge_install_stage == CurseForgeInstallStage::LoadingFiles {
                crate::ui::views::download::common::document_skeleton(
                    colors,
                    t!("CurseForgeInstall.loading_files"),
                )
                .into_any_element()
            } else if let Some(error) = state.curseforge_install_error.as_ref() {
                status_card(
                    colors,
                    &t!("CurseForgeInstall.file_list_failed", error = error),
                    Some(colors.danger),
                )
                .into_any_element()
            } else {
                status_card(colors, &t!("CurseForge.no_files"), None).into_any_element()
            },
        );
    }
    for (index, file) in state.curseforge_install_files.iter().enumerate() {
        body = body.child(
            file_row(colors, project, file, compact, behavior.clone())
                .when(index > 0, |row| {
                    row.border_t_1().border_color(colors.border)
                }),
        );
    }
    body
}

fn file_row(
    colors: &ThemeColors,
    project: &CurseForgeModEntry,
    file: &CurseForgeFileEntry,
    compact: bool,
    behavior: DetailBehavior,
) -> Div {
    let id = file.id as u64;
    let date = detail_date(file.file_date.as_ref());
    let bytes = detail_file_size(file.file_length);
    let available =
        file.download_url.is_some() || matches!(behavior, DetailBehavior::Preview { .. });
    let downloadable = file
        .download_url
        .as_ref()
        .is_some_and(|url| crate::core::curseforge::export::can_export(url))
        || matches!(behavior, DetailBehavior::Preview { .. });
    let install_file = file.clone();
    let export_file = file.clone();
    let install_behavior = behavior.clone();
    let project = project.clone();
    h_stack()
        .w_full()
        .min_w(px(0.))
        .items_center()
        .gap(px(if compact { 8. } else { 16. }))
        .px(px(4.))
        .min_h(px(76.))
        .py(px(15.))
        .child(themed_icon(lucide_gpui::icon!(file_archive), 21., colors.text_primary).flex_none())
        .child(
            v_stack()
                .flex_1()
                .min_w(px(0.))
                .gap(px(5.))
                .child(
                    div()
                        .truncate()
                        .text_size(px(14.))
                        .line_height(px(19.))
                        .font_weight(FontWeight::MEDIUM)
                        .child(file.display_name.clone()),
                )
                .when(compact, |meta| meta.child(
                    div().truncate().text_size(px(12.)).text_color(colors.text_secondary)
                        .child(format!("{bytes} · {date}"))))
                .child(VersionDisclosure::new(("cf-file-compatibility", id as usize),
                    colors, file, if compact { 2 } else { 3 })),
        )
        .when(!compact, |row| {
            row.child(
                v_stack()
                    .w(px(100.))
                    .flex_none()
                    .items_start()
                    .gap(px(4.))
                    .text_size(px(13.))
                    .child(div().child(bytes))
                    .child(
                        div()
                            .text_size(px(12.))
                            .text_color(colors.text_secondary)
                            .child(date),
                    ),
            )
        })
        .child(
            Tooltip::new(if downloadable {
                t!("TopNav.download_only")
            } else {
                t!("CurseForgeInstall.no_download_url")
            })
            .attach(
                ghost_control(colors, ("cf-file-export", id))
                    .size(px(36.))
                    .px_0()
                    .rounded_full()
                    .tab_stop(downloadable)
                    .when(!downloadable, |b| b.opacity(0.46).cursor_default())
                    .child(themed_icon(
                        lucide_gpui::icon!(arrow_down_to_line),
                        17.,
                        colors.text_primary,
                    ))
                    .on_click(move |_, _, cx| {
                        if downloadable {
                            behavior.export_file(&export_file, cx);
                        }
                    }),
            ),
        )
        .child(
            command(colors, ("cf-project-file", id), false)
                .rounded_full()
                .w(px(64.))
                .h(px(32.))
                .px_0()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(colors.accent_text)
                .tab_stop(available)
                .when(!available, |b| b.opacity(0.46).cursor_default())
                .child(t!("common.install"))
                .on_click(move |_, _, cx| {
                    if available {
                        install_behavior.install(&project, Some(&install_file), cx);
                    }
                }),
        )
}

fn detail_date(raw: &str) -> SharedString {
    let date = raw.trim();
    date.get(..10).unwrap_or(date).into()
}

fn full_download_count(value: f64) -> String {
    let value = format!("{:.0}", value.max(0.0));
    let mut grouped = String::with_capacity(value.len() + value.len() / 3);
    for (i, ch) in value.chars().enumerate() {
        if i > 0 && (value.len() - i) % 3 == 0 {
            grouped.push(',');
        }
        grouped.push(ch);
    }
    grouped
}

fn detail_file_size(bytes: u64) -> String {
    let (scale, unit) = match bytes {
        1_000_000_000.. => (1_000_000_000., "GB"),
        1_000_000.. => (1_000_000., "MB"),
        1_000.. => (1_000., "KB"),
        _ => return format!("{bytes} B"),
    };
    let amount = format!("{:.2}", bytes as f64 / scale);
    format!(
        "{} {unit}",
        amount.trim_end_matches('0').trim_end_matches('.')
    )
}

// CurseForge does not supply a project-level release version for every
// Bedrock project. Only show a tag actually present in the latest filename
// or display label, never substitute the supported game version.
pub(super) fn file_release_hint(file: &CurseForgeFileEntry) -> Option<String> {
    let name = std::path::Path::new(file.file_name.as_ref())
        .file_stem()?
        .to_str()?;
    let numeric = |digits: &str| {
        !digits.is_empty()
            && digits
                .split('.')
                .all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()))
            && !file
                .game_versions
                .iter()
                .any(|version| version.as_ref() == digits)
    };
    for label in [file.display_name.as_ref(), name] {
        if let Some(version) = label
            .strip_prefix('[')
            .and_then(|rest| rest.split_once(']'))
            .map(|(head, _)| head)
        {
            if version.contains('.') && numeric(version) {
                return Some(format!("v{version}"));
            }
        }
        for word in
            label.split(|ch: char| ch.is_whitespace() || matches!(ch, '-' | '_' | '(' | ')'))
        {
            if let Some(digits) = word.strip_prefix(['v', 'V']) {
                if numeric(digits) {
                    return Some(format!("v{digits}"));
                }
            }
        }
    }
    let suffix = name.rsplit(['-', '_']).next()?;
    (suffix.contains('.') && numeric(suffix)).then(|| format!("v{suffix}"))
}
