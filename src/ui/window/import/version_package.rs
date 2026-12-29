use crate::config::settings;
use crate::core::minecraft::local_package::{self, LOCAL_GAME_PACKAGE_EXTENSIONS};
use crate::ui::components::{
    button, dialog,
    dropdown::{Dropdown, DropdownOption, DropdownOverlayState},
    icon::themed_icon,
    modal,
    scroll::ScrollableElement as _,
    toast,
};
use crate::ui::state::{import::ImportOverlayState, theme::ThemeState};
use gpui::prelude::FluentBuilder as _;
use gpui::*;
use std::{fs, io::Read, path::PathBuf};

const MAX_LOCAL_PACKAGES: usize = 24;

#[derive(Clone)]
pub(crate) struct PackageSheet {
    pub(crate) view: Entity<PackageImportView>,
    pub(crate) dismiss: modal::DismissHandle,
    pub(crate) owner_window_id: u64,
}

pub(crate) fn open_version_package_sheet(window: &Window, cx: &mut App) {
    open_version_package_sheet_with_paths(window, Vec::new(), cx);
}

pub(crate) fn open_version_package_sheet_with_paths(
    window: &Window,
    paths: Vec<PathBuf>,
    cx: &mut App,
) {
    let owner_window_id = window.window_handle().window_id().as_u64();
    let dismiss = modal::DismissHandle::new();
    let state = cx.global::<ImportOverlayState>();
    if let Some(existing) = state
        .version
        .as_ref()
        .filter(|e| e.owner_window_id == owner_window_id)
    {
        let view = existing.view.clone();
        view.update(cx, |view, cx| view.stage(paths, cx));
        return;
    }
    if state.plugin.is_some() || state.entity_in(owner_window_id).is_some() {
        return;
    }
    cx.update_global(|state: &mut DropdownOverlayState, _| state.clear_for_window(owner_window_id));
    let close = dismiss.clone();
    let game = settings::read()
        .map(|config| config.game)
        .unwrap_or_default();
    let default_label = if game.install_directory.is_none() {
        t!("Import.version_builtin_library")
    } else {
        t!("Import.version_default_location")
    };
    let folders = game.install_directories;
    let view = cx.new(|cx| {
        let mut locations = vec![(default_label, None)];
        locations.extend(
            folders
                .into_iter()
                .map(|folder| (folder.name.into(), Some(folder.path))),
        );
        let mut view = PackageImportView {
            dismiss: close,
            locations,
            selected_root: 0,
            files: Vec::new(),
            pending: false,
        };
        if !paths.is_empty() {
            view.stage(paths, cx);
        }
        view
    });
    cx.update_global(|state: &mut ImportOverlayState, _| {
        state.active = None;
        state.version = Some(PackageSheet {
            view,
            dismiss,
            owner_window_id,
        });
    });
}

struct PackageFile {
    path: PathBuf,
    name: SharedString,
    size: Option<u64>,
}

impl PackageFile {
    fn inspect(path: PathBuf) -> Self {
        let valid_size = || {
            let info = fs::symlink_metadata(&path).ok()?;
            if !info.is_file() || info.len() == 0 {
                return None;
            }
            let extension = path.extension()?.to_str()?;
            if extension.eq_ignore_ascii_case("appx") || extension.eq_ignore_ascii_case("zip") {
                let mut header = [0_u8; 4];
                fs::File::open(&path).ok()?.read_exact(&mut header).ok()?;
                if &header != b"PK\x03\x04" {
                    return None;
                }
            } else if !extension.eq_ignore_ascii_case("msixvc") {
                return None;
            }
            Some(info.len())
        };
        let name = SharedString::from(
            path.file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned(),
        );
        let size = valid_size();
        Self { path, name, size }
    }
}

pub(crate) struct PackageImportView {
    dismiss: modal::DismissHandle,
    locations: Vec<(SharedString, Option<PathBuf>)>,
    selected_root: usize,
    files: Vec<PackageFile>,
    pending: bool,
}

impl PackageImportView {
    fn pick(&self, window: &mut Window, cx: &mut Context<Self>) {
        let handle = cx.entity().downgrade();
        window.defer(cx, move |window, cx| {
            let paths = crate::utils::file_picker::pick_file_paths(
                window,
                "Minecraft packages",
                LOCAL_GAME_PACKAGE_EXTENSIONS,
            );
            let _ = handle.update(cx, |view, cx| {
                view.stage(paths.into_iter().map(PathBuf::from).collect(), cx);
            });
        });
    }

    fn stage(&mut self, mut paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        if self.pending {
            return;
        }
        paths.retain(|p| !self.files.iter().any(|f| f.path == *p));
        paths.sort();
        paths.dedup();
        paths.truncate(MAX_LOCAL_PACKAGES.saturating_sub(self.files.len()));
        if paths.is_empty() {
            return;
        }
        self.pending = true;
        cx.notify();
        cx.spawn(async move |view, cx| {
            let results = crate::tasks::runtime::blocking::run_io(move || {
                paths
                    .into_iter()
                    .map(PackageFile::inspect)
                    .collect::<Vec<_>>()
            })
            .await;
            let _ = view.update(cx, |this, cx| {
                this.pending = false;
                match results {
                    Ok(files) => this.files.extend(files),
                    Err(_) => {
                        toast::error(cx, t!("Import.version_invalid_package"));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn submit(&mut self, cx: &mut Context<Self>) {
        if self.pending
            || self.files.is_empty()
            || self.files.iter().any(|entry| entry.size.is_none())
        {
            return;
        }
        let parent = self
            .locations
            .get(self.selected_root)
            .and_then(|(_, path)| path.clone());
        let paths = self
            .files
            .iter()
            .map(|entry| entry.path.clone())
            .collect::<Vec<_>>();
        #[cfg(target_os = "windows")]
        if paths.iter().any(|path| {
            path.extension()
                .and_then(|v| v.to_str())
                .is_some_and(|ext| {
                    ext.eq_ignore_ascii_case("appx") || ext.eq_ignore_ascii_case("zip")
                })
        }) {
            crate::ui::onboarding::uwp_safety::request_import(cx);
        }
        self.dismiss.dismiss(cx);
        cx.spawn(async move |_, cx| {
            for path in paths {
                let result = local_package::start_import_into(path, parent.clone()).await;
                let _ = cx.update(|cx| match result {
                    Ok(_task) => toast::push(cx, t!("Import.game_import_started")),
                    Err(error) => toast::error(cx, SharedString::from(error)),
                });
            }
        })
        .detach();
    }
}

impl Render for PackageImportView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let c = cx.global::<ThemeState>().colors(window.animation_time());
        let system = c.system_actions();
        let narrow = window.viewport_size().width <= px(760.);
        let x = self.dismiss.clone();
        let done = self.dismiss.clone();
        let ready = !self.files.is_empty()
            && self.files.iter().all(|file| file.size.is_some())
            && !self.pending;
        let options = self
            .locations
            .iter()
            .map(|(label, _)| DropdownOption::from(label.clone()))
            .collect();
        let label = self.locations[self.selected_root].0.clone();
        let weak = cx.entity().downgrade();
        let select = Dropdown::new(
            "local-version-import-root",
            &c,
            px(168.),
            label,
            options,
            self.selected_root,
            !self.pending,
            move |i, _, cx| {
                let _ = weak.update(cx, |view, cx| {
                    if i < view.locations.len() {
                        view.selected_root = i;
                        cx.notify();
                    }
                });
            },
        )
        .with_height(px(38.))
        .fit_trigger_label()
        .align_menu_end();
        let choose = super::file_drop_surface(&c, "local-version-choose-files", px(164.))
            .child(
                v_stack()
                    .items_center()
                    .gap(px(7.))
                    .child(themed_icon(lucide_gpui::icon!(upload), 28., system.accent))
                    .child(
                        div()
                            .text_size(px(13.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(system.accent)
                            .child(t!("Import.version_drop_prompt")),
                    )
                    .when(self.files.is_empty(), |field| {
                        field.child(
                            div()
                                .text_size(px(12.))
                                .text_color(c.text_secondary)
                                .child(".appx · .msixvc · .zip"),
                        )
                    }),
            )
            .tab_stop(!self.pending)
            .when(!self.pending, |button| {
                button
                    .on_click(cx.listener(|view, _, window, cx| view.pick(window, cx)))
                    .on_drop(cx.listener(|view, paths: &ExternalPaths, _, cx| {
                        view.stage(paths.paths().to_vec(), cx)
                    }))
            });
        let pane = v_stack()
            .id("local-version-import-content")
            .flex_1()
            .min_h(px(0.))
            .overflow_y_scrollbar()
            .px(px(if narrow { 16. } else { 24. }))
            .pt(px(if narrow { 3. } else { 15. }))
            .pb(px(14.))
            .gap(px(12.))
            .child(choose)
            .when(self.pending, |pane| {
                pane.child(
                    div()
                        .text_size(px(13.))
                        .text_color(c.text_muted)
                        .child(t!("Import.version_inspecting")),
                )
            })
            .children(self.files.iter().enumerate().map(|(index, entry)| {
                let metadata = entry
                    .size
                    .map(crate::utils::format_bytes::compact)
                    .map(SharedString::from)
                    .unwrap_or_else(|| t!("Import.version_invalid_package"));
                h_stack()
                    .min_h(px(54.))
                    .min_w(px(0.))
                    .gap(px(12.))
                    .items_center()
                    .border_b_1()
                    .border_color(c.border)
                    .child(themed_icon(
                        lucide_gpui::icon!(archive),
                        18.,
                        c.text_primary,
                    ))
                    .child(
                        v_stack()
                            .min_w(px(0.))
                            .flex_1()
                            .gap(px(3.))
                            .child(
                                div()
                                    .text_size(px(13.))
                                    .truncate()
                                    .child(entry.name.clone()),
                            )
                            .child(
                                div()
                                    .text_size(px(12.))
                                    .text_color(if entry.size.is_some() {
                                        c.text_secondary
                                    } else {
                                        c.danger
                                    })
                                    .child(metadata),
                            ),
                    )
                    .child(
                        button::icon_action(
                            &c,
                            ("local-version-remove-file", index),
                            lucide_gpui::icon!(x),
                        )
                        .size(px(28.))
                        .when(!self.pending, |button| {
                            button.on_click(cx.listener(move |view, _, _, cx| {
                                if index < view.files.len() {
                                    view.files.remove(index);
                                    cx.notify();
                                }
                            }))
                        }),
                    )
            }))
            .child(
                h_stack()
                    .mt(px(22.))
                    .min_h(px(64.))
                    .gap(px(10.))
                    .px(px(18.))
                    .items_center()
                    .justify_between()
                    .rounded(px(16.))
                    .border_1()
                    .border_color(c.border)
                    .child(
                        div()
                            .min_w(px(0.))
                            .child(t!("Import.version_install_location")),
                    )
                    .child(select),
            );
        v_stack()
            .size_full()
            .min_h(px(0.))
            .child(
                div()
                    .flex_none()
                    .pt(px(if narrow { 4. } else { 8. }))
                    .child(dialog::title_bar(
                        &c,
                        t!("Import.version_title"),
                        move |cx| {
                            x.dismiss(cx);
                        },
                    )),
            )
            .child(pane)
            .child(dialog::actions(
                &c,
                button::secondary_button(
                    &system,
                    "local-version-import-cancel",
                    t!("common.cancel"),
                )
                .h(px(34.))
                .on_click(move |_, _, cx| {
                    done.dismiss(cx);
                }),
                button::primary_button(
                    &system,
                    "local-version-import-submit",
                    t!("Import.version_submit"),
                )
                .h(px(34.))
                .tab_stop(ready)
                .when(!ready, |button| button.opacity(0.52))
                .when(ready, |button| {
                    button.on_click(cx.listener(|view, event: &ClickEvent, _, cx| {
                        if event.standard_click() {
                            view.submit(cx);
                        }
                    }))
                }),
            ))
    }
}
