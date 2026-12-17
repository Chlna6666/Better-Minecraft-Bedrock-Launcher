use super::*;
use crate::ui::components::button::{ghost_button, primary_button};
use std::{cell::Cell, rc::Rc};

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Section {
    #[default]
    Overview,
    Releases,
    Dependencies,
}

#[derive(Default)]
pub(super) struct ProjectPage {
    request: Option<u64>,
    section: Rc<Cell<Section>>,
    release_index: Rc<Cell<usize>>,
    release_scroll: ScrollHandle,
    dependency_scroll: ScrollHandle,
}

impl ProjectPage {
    pub fn render(
        &mut self,
        colors: &ThemeColors,
        cx: &App,
        window: &mut Window,
        state: &DownloadPageState,
        entry: &LeviLaminaModEntry,
        images: &Entity<BoundedImageCache>,
    ) -> Div {
        let request_id = state.levilauncher_install_targets_request_id;
        if self.request != Some(request_id) {
            *self = Self {
                request: Some(request_id),
                ..Self::default()
            };
        }
        let active = self.section.get();
        let compact = window.viewport_size().width <= px(760.);
        let owner = window.current_view();
        let back = ghost_button(colors, "mod-project-back", "")
            .child(themed_icon(
                lucide_gpui::icon!(arrow_left),
                17.,
                colors.text_primary,
            ))
            .child(t!("CurseForge.back_to_list"))
            .on_click(move |_, _, cx| {
                if project_is_current(cx, request_id) {
                    super::super::mod_install::dismiss_modal(cx);
                }
            });
        let mut page = v_stack()
            .size_full()
            .min_w(px(0.))
            .min_h(px(0.))
            .pt(px(6.))
            .gap(px(10.))
            .child(h_stack().flex_none().items_center().child(back));
        let mut lead = project_lead(
            colors, compact,
            render_avatar(colors, &entry.avatar_url, Some(images), px(if compact { 48. } else { 58. })),
            &entry.name, &entry.author,
        );
        if state.levilauncher_detail_state == ModDetailState::Ready {
            lead = lead.child(
                primary_button(
                    &colors.system_actions(),
                    "mod-project-prepare-install",
                    t!("LeviLaminaMods.prepare_install"),
                )
                .rounded_full()
                .on_click(move |_, _, cx| {
                    if project_is_current(cx, request_id) {
                        super::super::mod_install::prepare_targets(cx);
                    }
                }),
            );
        }

        // Keep the action and tabs fixed. Project metadata belongs with the
        // overview, not above every release and dependency list.
        page = page.child(lead);
        match state.levilauncher_detail_state {
            ModDetailState::Loading | ModDetailState::Idle => {
                return page.child(super::super::common::document_skeleton(
                    colors,
                    t!("common.loading"),
                ));
            }
            ModDetailState::Error => {
                return page
                    .child(status_notice(
                        colors,
                        state
                            .levilauncher_install_error
                            .clone()
                            .unwrap_or_else(|| t!("LeviLaminaMods.load_failed")),
                        true,
                    ))
                    .child(
                        secondary_button(colors, "mod-project-retry", t!("common.retry")).on_click(
                            move |_, _, cx| {
                                if !project_is_current(cx, request_id) {
                                    return;
                                }
                                let entry = cx
                                    .global::<DownloadPageState>()
                                    .levilauncher_selected_mod
                                    .clone();
                                if let Some(entry) = entry {
                                    super::super::mod_install::open_modal(entry, false, cx);
                                }
                            },
                        ),
                    );
            }
            ModDetailState::Ready => {}
        }

        let tabs = [
            (
                "overview",
                t!("CurseForge.project_overview"),
                Section::Overview,
            ),
            ("releases", t!("common.all_versions"), Section::Releases),
            (
                "dependencies",
                t!("AboutSection.dependencies.title"),
                Section::Dependencies,
            ),
        ]
        .into_iter()
        .map(|(key, label, section)| {
            let selection = self.section.clone();
            TabItem::new(key, label, active == section, move |_, cx| {
                if project_is_current(cx, request_id) && selection.get() != section {
                    selection.set(section);
                    cx.notify(owner);
                }
            })
        })
        .collect::<Vec<_>>();
        let entrance = crate::ui::animation::section_entrance(
            window, "mod-project-section-slide", active as usize,
            crate::ui::animation::SectionMotion {
                travel: 6., from_opacity: 0.84, duration: std::time::Duration::from_millis(175),
            },
        );
        let content = match active {
            Section::Overview => {
                // Only fade in a resolved document. Never enqueue motion per
                // virtualized row or reset the reader's scroll position.
                let resolved = matches!(&state.levilauncher_readme, ModReadmeState::Ready { .. });
                let reveal = crate::ui::animation::section_entrance(
                    window, "mod-readme-phase", usize::from(resolved),
                    crate::ui::animation::SectionMotion {
                        travel: 0., from_opacity: if resolved { 0.78 } else { 1. },
                        duration: std::time::Duration::from_millis(150),
                    },
                );
                v_stack().flex_1().min_h(px(0.)).min_w(px(0.))
                    .child(reveal(render_project(colors, state, entry, request_id).into_any_element()))
            }
            Section::Releases => {
                scroll_detail(colors, &self.release_scroll, render_releases(colors, entry))
            }
            Section::Dependencies => scroll_detail(
                colors,
                &self.dependency_scroll,
                render_release_dependencies(
                    colors,
                    entry,
                    &self.release_index,
                    &self.dependency_scroll,
                    owner,
                    cx.global::<I18n>(),
                ),
            ),
        };
        page.child(
            Tabs::new("mod-project-tabs", &colors.system_actions(), tabs)
                .section_tabs()
                .height(px(39.)),
        )
        .child(
            entrance(v_stack()
                .flex_1()
                .min_h(px(0.))
                .relative()
                .child(content)
                .into_any_element()),
        )
    }
}

fn project_is_current(cx: &App, request_id: u64) -> bool {
    let state = cx.global::<DownloadPageState>();
    project_open(state)
        && !state.levilauncher_targets_started
        && state.levilauncher_install_targets_request_id == request_id
}

fn releases(entry: &LeviLaminaModEntry) -> Vec<&str> {
    let mut versions = entry
        .client_versions
        .iter()
        .map(String::as_str)
        .filter(|version| !version.trim().is_empty())
        .collect::<Vec<_>>();
    versions.sort_unstable_by(|left, right| {
        crate::core::levilamina::compare_version_desc(left, right).then_with(|| right.cmp(left))
    });
    versions.dedup();
    versions
}

fn render_releases(colors: &ThemeColors, entry: &LeviLaminaModEntry) -> Div {
    let releases = releases(entry);
    if releases.is_empty() {
        return status_notice(colors, t!("LeviLaminaMods.no_compatible_version"), false);
    }
    v_stack()
        .w_full()
        .min_w(px(0.))
        .children(releases.into_iter().enumerate().map(|(index, version)| {
            let variants = entry
                .client_variants
                .get(version)
                .map(Vec::as_slice)
                .unwrap_or_default();
            let format = entry
                .release_formats
                .get(version)
                .map(|format| t!("LeviLaminaMods.lip_manifest_format", format = format));
            h_stack()
                .items_center()
                .gap(px(12.))
                .py(px(12.))
                .when(index > 0, |row| {
                    row.border_t_1().border_color(colors.border)
                })
                .child(themed_icon(
                    lucide_gpui::icon!(package),
                    18.,
                    colors.text_secondary,
                ))
                .child(
                    v_stack()
                        .flex_1()
                        .min_w(px(0.))
                        .gap(px(3.))
                        .child(
                            div()
                                .text_size(px(14.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(version.to_owned()),
                        )
                        .children(format.map(|format| {
                            div()
                                .text_size(px(12.))
                                .text_color(colors.text_secondary)
                                .child(format)
                        })),
                )
                .children((!variants.is_empty()).then(|| {
                    overview_tags(
                        colors,
                        variants
                            .iter()
                            .map(|variant| variant.label.as_str())
                            .filter(|label| !label.is_empty()),
                    )
                }))
        }))
}

fn render_release_dependencies(
    colors: &ThemeColors,
    entry: &LeviLaminaModEntry,
    release_index: &Rc<Cell<usize>>,
    scroll: &ScrollHandle,
    owner: EntityId,
    i18n: &I18n,
) -> Div {
    let releases = releases(entry);
    let Some(version) = releases
        .get(release_index.get())
        .or_else(|| releases.first())
        .copied()
    else {
        return status_notice(colors, t!("LeviLaminaMods.no_compatible_version"), false);
    };
    let index = release_index.get().min(releases.len() - 1);
    let options = releases
        .iter()
        .map(|&release| DropdownOption::from(SharedString::from(release.to_owned())))
        .collect();
    let selection = release_index.clone();
    let scroll = scroll.clone();
    let version_select = Dropdown::new(
        "mod-project-dependency-release",
        colors,
        px(210.),
        version.to_owned().into(),
        options,
        index,
        releases.len() > 1,
        move |index, _, cx| {
            selection.set(index);
            scroll.set_offset(point(px(0.), px(0.)));
            cx.notify(owner);
        },
    );
    let mut view = v_stack().w_full().min_w(px(0.)).gap(px(14.)).child(
        h_stack()
            .flex_wrap()
            .items_center()
            .gap(px(12.))
            .child(section_title(colors, t!("LeviLaminaMods.target_release")))
            .child(version_select),
    );
    let mut found = false;
    if let Some(variants) = entry.client_variants.get(version) {
        for variant in variants {
            found = true;
            let label = if variant.label.is_empty() {
                t!("LeviLaminaMods.default_variant")
            } else {
                variant.label.clone().into()
            };
            view = view.child(
                v_stack()
                    .min_w(px(0.))
                    .gap(px(6.))
                    .child(section_title(colors, label))
                    .child(render_dependencies_list(
                        colors,
                        &variant.dependencies,
                        i18n,
                    )),
            );
        }
    }
    if !found {
        view = if let Some(deps) = entry.version_dependencies.get(version) {
            view.child(render_dependencies_list(colors, deps, i18n))
        } else {
            view.child(status_notice(
                colors,
                t!("LeviLaminaMods.no_dependencies"),
                false,
            ))
        };
    }
    view.child(
        div()
            .text_size(px(12.))
            .text_color(colors.text_secondary)
            .child(t!("LeviLaminaMods.direct_dependencies_hint")),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn project_releases_use_client_entries_without_duplicates() {
        let entry = LeviLaminaModEntry {
            client_versions: vec!["1.9.0".into(), "1.10.0".into(), "1.9.0".into(), "".into()],
            all_versions: vec!["2.0.0".into()],
            ..Default::default()
        };
        assert_eq!(releases(&entry), ["1.10.0", "1.9.0"]);
    }
}
