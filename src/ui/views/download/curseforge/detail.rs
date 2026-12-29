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
        let back = crate::ui::components::button::back_link(colors, "cf-project-back", back_label)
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
            DetailTab::Overview => overview(colors, i18n, state, project, compact, behavior, image_cache),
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
    image_cache:Option<&Entity<BoundedImageCache>>,
) -> Div {
    let document = &state.curseforge_mod_page_document;
    let summary = project.summary.as_ref().filter(|text| !text.trim().is_empty());
    let categories = category_labels(state, i18n, project);
    // Known metadata belongs above the document in every phase; neither the
    // category labels nor summary move when the description becomes available.
    let metadata = v_stack().gap(px(7.)).w_full().min_w(px(0.)).debug_selector(||"cf-overview-metadata".to_string())
        .when_some(summary, |area, text| {
            area.child(div().text_size(px(14.)).line_height(relative(1.5)).child(text.clone()))
        })
        .when(!categories.is_empty(), |area| {
            let tags = categories.iter().map(AsRef::as_ref).collect::<Vec<&str>>().join(" · ");
            area.child(div().text_size(px(12.)).text_color(colors.text_secondary).child(tags))
        });
    let about = v_stack().w_full().min_w(px(0.)).gap(px(18.))
        .child(metadata)
        .when(state.curseforge_mod_page_loading && document.blocks.is_empty(), |area| {
            area.child(description_skeleton(colors))
        })
        .when_some(state.curseforge_mod_page_error.as_ref(), |area, error| {
            area.child(v_stack().items_start().gap(px(6.))
                .child(div().text_size(px(13.)).text_color(colors.text_secondary)
                    .child(t!("CurseForgeMod.load_failed", message = error)))
                .child(inline_action(colors, "cf-description-retry", t!("common.retry"),
                    lucide_gpui::icon!(rotate_ccw)).on_click(|_,_,cx|modals::retry_description(cx))))
        })
        .when(!document.blocks.is_empty(), |area| {
            area.child(render_document(document, colors, i18n, None, image_cache).debug_selector(||"cf-description-content".to_string()))
        })
        .when(!state.curseforge_mod_page_loading && state.curseforge_mod_page_error.is_none()
            && document.blocks.is_empty(), |area| {
            area.child(div().text_size(px(13.)).text_color(colors.text_secondary)
                .child(t!("CurseForgeMod.no_detailed_description")))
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
        .when(latest.is_none() && state.curseforge_install_stage == CurseForgeInstallStage::LoadingFiles,
            |area| area.child(release_skeleton(colors)))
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

fn description_skeleton(colors:&ThemeColors)->Div {
    use crate::ui::components::skeleton::{skeleton_text,text_lines};
    v_stack().w_full().min_w(px(0.)).gap(px(16.)).debug_selector(||"cf-description-skeleton".to_string())
        .child(skeleton_text("cf-description-title".into(),text_lines(colors,&[(158.,18.)],px(9.))))
        .child(skeleton_text("cf-description-copy".into(),text_lines(colors,&[(560.,12.),(490.,12.),(340.,12.)],px(9.))))
}
fn release_skeleton(colors:&ThemeColors)->Div {
    use crate::ui::components::skeleton::{skeleton_text,text_lines};
    v_stack().gap(px(12.)).w_full()
        .child(skeleton_text("cf-release-title".into(),text_lines(colors,&[(124.,16.)],px(9.))))
        .child(skeleton_text("cf-release-version".into(),text_lines(colors,&[(76.,12.),(148.,20.)],px(7.))))
        .child(skeleton_text("cf-release-meta".into(),text_lines(colors,&[(160.,12.),(138.,12.)],px(14.))))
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
                file_list_skeleton(colors,compact).into_any_element()
            } else if let Some(error) = state.curseforge_install_error.as_ref() {
                v_stack().items_start().gap(px(8.)).pt(px(12.))
                    .child(div().text_size(px(13.)).text_color(colors.text_secondary)
                        .child(t!("CurseForgeInstall.file_list_failed", error = error)))
                    .child(inline_action(colors,"cf-files-retry",t!("common.retry"),
                        lucide_gpui::icon!(rotate_ccw)).on_click(|_,_,cx|modals::retry_files(cx)))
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

const FILE_ROW_HEIGHT:f32=76.;
const FILE_ROW_CONTENT_HEIGHT:f32=46.;
fn file_list_skeleton(colors:&ThemeColors,compact:bool)->Div {
    use crate::ui::components::skeleton::{static_block,skeleton_text,text_lines};
    let c=*colors;
    v_stack().w_full().min_w(px(0.)).children((0..5).map(move|index|{
        let block=|w,h,r|static_block(px(w),px(h),px(r),c.text_secondary,0.10);
        let pills=h_stack().gap(px(5.)).children((0..if compact{2}else{3}).map(|_|block(44.,20.,5.)));
        h_stack().w_full().min_w(px(0.)).items_center()
            .debug_selector(||format!("cf-file-skeleton-{index}"))
            .gap(px(if compact{8.}else{16.})).px(px(4.)).py(px(15.))
            .min_h(px(FILE_ROW_HEIGHT))
            .when(index>0,|r|r.border_t_1().border_color(c.border))
            .child(block(21.,25.,5.).flex_none())
            .child(v_stack().flex_1().min_w(px(0.)).gap(px(5.))
                .child(skeleton_text(format!("cf-file-skeleton-title-{index}").into(),
                    text_lines(&c,&[(if index%2==0{228.}else{172.},14.)],px(4.))))
                .when(compact,|v|v.child(block(94.,11.,4.)))
                .child(pills))
            .when(!compact,|r|r.child(v_stack().w(px(100.)).flex_none().items_start().gap(px(6.))
                .child(block(72.,12.,4.)).child(block(66.,11.,4.))))
            .child(center().size(px(36.)).flex_none().child(block(16.,16.,4.)))
            .child(block(64.,32.,16.).flex_none())
    }))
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
        .debug_selector(||format!("cf-file-row-{id}"))
        .w_full()
        .min_w(px(0.))
        .items_start()
        .gap(px(if compact { 8. } else { 16. }))
        .px(px(4.))
        .min_h(px(FILE_ROW_HEIGHT))
        .py(px(15.))
        .child(center().h(px(FILE_ROW_CONTENT_HEIGHT)).w(px(21.)).flex_none()
            .child(themed_icon(lucide_gpui::icon!(file_archive), 21., colors.text_primary)))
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
                    .h(px(FILE_ROW_CONTENT_HEIGHT))
                    .justify_center()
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
        .child(center().h(px(FILE_ROW_CONTENT_HEIGHT)).flex_none().child(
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
        ))
        .child(center().h(px(FILE_ROW_CONTENT_HEIGHT)).flex_none().child(
            command(colors, ("cf-project-file", id), false)
                .debug_selector(||format!("cf-file-install-{id}"))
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
        ))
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


#[cfg(test)]
mod layout_tests {
    use super::*;

    struct Probe {
        state:DownloadPageState,
        detail:DetailNavigation,
    }
    impl Render for Probe {
        fn render(&mut self,window:&mut Window,cx:&mut Context<Self>)->impl IntoElement{
            self.detail.render_shared(&ThemeColors::new(0.,None),cx.global::<I18n>(),
                &self.state,None,window,DetailBehavior::Preview {back:Rc::new(|_|{}),select:Rc::new(|_,_|{})})
        }
    }
    fn probe()->Probe{
        let mut state=DownloadPageState::default();
        state.curseforge_mod_page_open=true;
        state.curseforge_mod_page_mod=Some(CurseForgeModEntry {
            id:1, name:"Fixture".into(), summary:Some("Known project summary".into()),
            author_names:vec!["Fixture".into()], logo_url:None, download_count:1.,
            date_modified:"2026-12-01".into(), class_id:None, category_ids:vec![],
        });
        state.curseforge_mod_page_loading=true;
        state.curseforge_install_stage=CurseForgeInstallStage::LoadingFiles;
        Probe {state,detail:DetailNavigation::default()}
    }
    fn file()->CurseForgeFileEntry{
        CurseForgeFileEntry{id:7,display_name:"Sample file".into(),
            file_name:"sample.mcpack".into(),file_length:4096,download_url:None,
            game_versions:(20..40).map(|n|SharedString::from(format!("1.21.{n}"))).collect(),
            file_date:"2026-12-01".into()}
    }

    #[gpui::test]
    fn cold_document_metadata_and_warm_files_have_correct_layout_order(cx:&mut TestAppContext){
        cx.update(|cx|cx.set_global(I18n::new()));
        let (window,visual)=cx.add_window_view(|_,_|probe());
        visual.simulate_resize(size(px(1069.),px(660.)));
        let metadata=visual.debug_bounds("cf-overview-metadata").unwrap();
        let skeleton=visual.debug_bounds("cf-description-skeleton").unwrap();
        assert!(metadata.bottom()<=skeleton.top());
        visual.update(|_,cx| window.update(cx,|view,cx|{
            view.state.curseforge_mod_page_loading=false;
            view.state.set_mod_page_description("<p>Loaded description</p>".into());
            cx.notify();
        }));
        let loaded=visual.debug_bounds("cf-description-content").unwrap();
        assert!(metadata.bottom()<=loaded.top());
        assert_eq!(visual.debug_bounds("cf-overview-metadata").unwrap().top(),metadata.top());
        visual.update(|_,cx|window.update(cx,|view,cx|{view.detail.set_tab(DetailTab::Files);cx.notify();}));
        assert!(visual.debug_bounds("cf-file-skeleton-0").is_some());
        visual.update(|_,cx|window.update(cx,|view,cx|{view.state.curseforge_install_files=vec![file()];cx.notify();}));
        // A populated list must remain visible even during a revalidation.
        assert!(visual.debug_bounds("cf-file-skeleton-0").is_none());
        assert!(visual.debug_bounds("cf-file-row-7").is_some());
    }

    #[gpui::test]
    fn expanding_versions_keeps_primary_file_action_anchored(cx:&mut TestAppContext){
        cx.update(|cx|cx.set_global(I18n::new()));
        let (_window,visual)=cx.add_window_view(|_,_|{
            let mut v=probe();v.detail.set_tab(DetailTab::Files);
            v.state.curseforge_install_files=vec![file()];v.state.curseforge_install_stage=CurseForgeInstallStage::Idle;v
        });
        for width in [1069.,760.,420.] {
            visual.simulate_resize(size(px(width),px(660.)));
            let trigger=visual.debug_bounds("cf-compatibility-toggle").unwrap();
            let before=visual.debug_bounds("cf-file-install-7").unwrap();
            let row=visual.debug_bounds("cf-file-row-7").unwrap();
            visual.simulate_click(trigger.center(),Modifiers::default());
            let after=visual.debug_bounds("cf-file-install-7").unwrap();
            let expanded=visual.debug_bounds("cf-file-row-7").unwrap();
            assert_eq!(before.top(),after.top());
            assert_eq!(before.left(),after.left());
            assert!(expanded.size.height>row.size.height);
            visual.simulate_click(trigger.center(),Modifiers::default());
            assert_eq!(visual.debug_bounds("cf-file-row-7").unwrap().size.height,row.size.height);
        }
    }
}
