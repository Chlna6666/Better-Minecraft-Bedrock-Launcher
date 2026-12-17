use super::*;
use crate::core::version::icons;
use crate::ui::components::{button::command, icon::themed_icon, modal};
use crate::ui::hooks::local_versions::{self, VersionRefresh, icon};
use crate::ui::views::manage::state::ManagedVersionEntry;
use std::{path::PathBuf, sync::Arc};

const ICON_DIALOG_WIDTH: Pixels = px(472.);
const BODY_GUTTER: Pixels = px(24.);
const OUTER_GUTTER: Pixels = px(16.);

#[derive(Clone, Copy)]
struct IconGrid {
    columns: usize,
    gap: Pixels,
    cell: Pixels,
    image: Pixels,
}

fn icon_grid(viewport: Pixels) -> IconGrid {
    let narrow = viewport <= px(440.);
    let (columns, gap) = if narrow { (6, px(5.)) } else { (8, px(8.)) };
    let dialog_width = (viewport - 2. * OUTER_GUTTER).clamp(px(0.), ICON_DIALOG_WIDTH);
    let cell = ((dialog_width - 2. * BODY_GUTTER - gap * (columns - 1) as f32) / columns as f32)
        .max(px(0.));
    IconGrid {
        columns,
        gap,
        cell,
        image: (cell - px(12.)).max(px(0.)),
    }
}

struct Preset {
    path: &'static str,
    bytes: &'static [u8],
    key: &'static str,
    fallback: &'static str,
}

macro_rules! preset {
    ($dir:literal, $file:literal, $name:literal) => {
        Preset {
            path: concat!("images/", $dir, "/", $file, ".png"),
            bytes: include_bytes!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/assets/images/",
                $dir,
                "/",
                $file,
                ".png"
            )),
            key: concat!("TopNav.icon_preset.", $file),
            fallback: $name,
        }
    };
}

const BUILTIN: [Preset; 24] = [
    preset!("minecraft", "Release", "Grass block"),
    preset!("minecraft", "Preview", "Dirt"),
    preset!("minecraft", "EducationEdition", "Bookshelf"),
    preset!("minecraft", "EducationEditionPreview", "Old bookshelf"),
    preset!("map/entity", "tnt", "TNT"),
    preset!("map/entity", "pig", "Pig"),
    preset!("map/entity", "creeper", "Creeper"),
    preset!("map/entity", "slime", "Slime"),
    preset!("map/entity", "player", "Player"),
    preset!("map/entity", "fox", "Fox"),
    preset!("map/entity", "panda", "Panda"),
    preset!("map/entity", "wolf", "Wolf"),
    preset!("map/entity", "cat", "Cat"),
    preset!("map/entity", "cow", "Cow"),
    preset!("map/entity", "sheep", "Sheep"),
    preset!("map/entity", "chicken", "Chicken"),
    preset!("map/entity", "bee", "Bee"),
    preset!("map/entity", "allay", "Allay"),
    preset!("map/entity", "axolotl", "Axolotl"),
    preset!("map/entity", "frog", "Frog"),
    preset!("map/entity", "parrot", "Parrot"),
    preset!("map/entity", "ender_pearl", "Ender pearl"),
    preset!("map/entity", "enderman", "Enderman"),
    preset!("map/entity", "warden", "Warden"),
];

fn preset_name(preset: &Preset, cx: &App) -> SharedString {
    cx.global::<I18n>()
        .lookup(preset.key)
        .unwrap_or_else(|| preset.fallback.into())
}

enum Choice {
    Keep,
    Default,
    Builtin(usize),
    Imported {
        bytes: Arc<[u8]>,
        preview: EncodedImageBytes,
    },
}

pub(super) struct IconEditor {
    entry: ManagedVersionEntry,
    choice: Choice,
    ticket: uuid::Uuid,
    busy: bool,
    error: Option<SharedString>,
}

impl IconEditor {
    pub(super) fn new(entry: ManagedVersionEntry) -> Self {
        Self {
            entry,
            choice: Choice::Keep,
            ticket: uuid::Uuid::new_v4(),
            busy: false,
            error: None,
        }
    }

    fn preview(&self) -> ImageSource {
        match &self.choice {
            Choice::Keep => icon(self.entry.icon_path.as_deref(), &self.entry.name).into(),
            Choice::Default => icon(None, &self.entry.name).into(),
            Choice::Builtin(i) => BUILTIN[*i].path.to_owned().into(),
            Choice::Imported { preview, .. } => preview.clone().into(),
        }
    }

    fn active_preset(&self) -> Option<usize> {
        match &self.choice {
            Choice::Builtin(index) => Some(*index),
            Choice::Keep if self.entry.icon_path.is_some() => None,
            Choice::Imported { .. } => None,
            Choice::Keep | Choice::Default => {
                let local_versions::LaunchVersionIcon::Embedded(path) =
                    icon(None, &self.entry.name)
                else {
                    return None;
                };
                BUILTIN.iter().position(|preset| preset.path == path)
            }
        }
    }
}

impl AppChromeView {
    fn load_icon(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        let Some(editor) = self.icon_editor.as_mut().filter(|state| !state.busy) else {
            return;
        };
        let ticket = editor.ticket;
        editor.busy = true;
        editor.error = None;
        cx.notify();
        cx.spawn(async move |view, cx| {
            let result = crate::tasks::runtime::blocking::run_io(move || {
                icons::prepare_custom_icon(&path).map_err(|err| err.to_string())
            })
            .await
            .and_then(std::convert::identity);
            let _ = view.update(cx, |view, cx| {
                let Some(editor) = view
                    .icon_editor
                    .as_mut()
                    .filter(|editor| editor.ticket == ticket)
                else {
                    return;
                };
                editor.busy = false;
                match result {
                    Ok(bytes) => {
                        let bytes: Arc<[u8]> = bytes.into();
                        let preview = EncodedImageBytes::new(ImageFormat::Png, bytes.clone());
                        editor.choice = Choice::Imported { bytes, preview };
                    }
                    Err(error) => editor.error = Some(error.into()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn save_icon(&mut self, cx: &mut Context<Self>) {
        let Some(editor) = self.icon_editor.as_mut().filter(|state| !state.busy) else {
            return;
        };
        let bytes = match &editor.choice {
            Choice::Keep => {
                // Done on an untouched draft merely closes the editor.
                chrome::show(Panel::Closed, cx);
                return;
            }
            Choice::Default => None,
            Choice::Builtin(i) => Some(Arc::<[u8]>::from(BUILTIN[*i].bytes)),
            Choice::Imported { bytes, .. } => Some(bytes.clone()),
        };
        let ticket = editor.ticket;
        let directory = PathBuf::from(editor.entry.path.as_ref());
        editor.busy = true;
        editor.error = None;
        cx.notify();
        cx.spawn(async move |view, cx| {
            let result = crate::tasks::runtime::blocking::run_io(move || {
                icons::write_custom_icon(&directory, bytes.as_deref())
                    .map_err(|err| err.to_string())
            })
            .await
            .and_then(std::convert::identity);
            let _ = view.update(cx, |view, cx| {
                match result {
                    Ok(icon_path) => {
                        ImageSource::from(icon_path).remove_asset(cx);
                        local_versions::ensure_loaded(VersionRefresh::Force, cx);
                        if view
                            .icon_editor
                            .as_ref()
                            .is_some_and(|state| state.ticket == ticket)
                        {
                            chrome::show(Panel::Closed, cx);
                        }
                    }
                    Err(error) => {
                        if let Some(editor) = view
                            .icon_editor
                            .as_mut()
                            .filter(|state| state.ticket == ticket)
                        {
                            editor.busy = false;
                            editor.error = Some(error.into());
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn choose_icon(&mut self, choice: Choice, cx: &mut Context<Self>) {
        if let Some(editor) = self.icon_editor.as_mut().filter(|state| !state.busy) {
            editor.choice = choice;
            editor.error = None;
            cx.notify();
        }
    }

    pub(super) fn icon_panel(
        &self,
        c: &ThemeColors,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        use crate::ui::components::{dialog, scroll::ScrollableElement, tooltip::Tooltip};

        let editor = self.icon_editor.as_ref()?;
        let idle = !editor.busy;
        let viewport = window.viewport_size().width;
        let factor = cx.global::<ThemeState>().factor(window.animation_time());
        // This is a semantic selection/affirmative control, not the personal accent swatch.
        let blue = ThemeColors::new(factor, None);
        let tint = blue.accent.alpha(0.11 + 0.07 * factor);
        let selected_preset = editor.active_preset();
        let current_choice = if let Some(index) = selected_preset {
            preset_name(&BUILTIN[index], cx)
        } else {
            match &editor.choice {
                Choice::Imported { .. } => t!("TopNav.icon_local_image"),
                Choice::Keep if editor.entry.icon_path.is_some() => t!("TopNav.icon_current"),
                _ => t!("TopNav.icon_default_preview"),
            }
        };
        let neutral_button = |id, height| {
            command(&blue, id, false)
                .rounded(px(10.))
                .h(px(height))
                .border_color(transparent_black())
                .font_weight(FontWeight::NORMAL)
                .text_size(px(13.))
        };
        let browse = neutral_button("instance-icon-browse", 32.)
            .px(px(11.))
            .gap(px(7.))
            .child(themed_icon(lucide_gpui::icon!(upload), 15., c.text_primary))
            .child(t!("TopNav.icon_local_image"))
            .when(idle, |button| {
                button.on_click(cx.listener(|this, _, w, cx| {
                    if let Some(path) = crate::utils::file_picker::pick_file_path(
                        Some(w),
                        "PNG, JPEG, WebP",
                        &["png", "jpg", "jpeg", "webp"],
                    ) {
                        this.load_icon(path.into(), cx);
                    }
                }))
            })
            .when(!idle, |button| button.opacity(0.50));
        let narrow = viewport <= px(440.);
        let (preview_frame, preview_art, preview_gap) = if narrow {
            (83., 67., 14.)
        } else {
            (98., 80., 22.)
        };
        let preview = h_stack()
            .gap(px(preview_gap))
            .items_center()
            .mt(px(1.))
            .mb(px(17.))
            .child(
                center().size(px(preview_frame)).flex_none().child(
                    div()
                        .size(px(preview_art))
                        .rounded(px(preview_art * 0.21))
                        .overflow_hidden()
                        .when(selected_preset.is_some_and(|index| index < 4), |art| {
                            art.shadow(vec![
                                BoxShadow {
                                    color: rgba(0x1426391a).into(),
                                    blur_radius: px(8.),
                                    spread_radius: px(0.),
                                    offset: point(px(0.), px(8.)),
                                },
                                BoxShadow {
                                    color: rgba(0x1426390a).into(),
                                    blur_radius: px(2.),
                                    spread_radius: px(0.),
                                    offset: point(px(0.), px(2.)),
                                },
                            ])
                        })
                        .child(
                            img(editor.preview())
                                .size_full()
                                .object_fit(ObjectFit::Contain),
                        ),
                ),
            )
            .child(
                v_stack()
                    .flex_1()
                    .min_w(px(0.))
                    .child(
                        div()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_size(px(16.))
                            .line_height(px(22.))
                            .truncate()
                            .child(editor.entry.display_name()),
                    )
                    .child(
                        div()
                            .text_size(px(13.))
                            .line_height(px(18.))
                            .text_color(c.text_secondary)
                            .truncate()
                            .child(current_choice),
                    )
                    .child(h_stack().pt(px(9.)).child(browse)),
            );
        let spec = icon_grid(viewport);
        let gallery =
            v_stack()
                .gap(spec.gap)
                .children(
                    BUILTIN
                        .chunks(spec.columns)
                        .enumerate()
                        .map(|(row, presets)| {
                            h_stack()
                                .gap(spec.gap)
                                .children(presets.iter().enumerate().map(|(column, preset)| {
                                    let i = row * spec.columns + column;
                                    let selected = selected_preset == Some(i);
                                    Tooltip::new(preset_name(preset, cx)).attach(
                                        div()
                                            .id(("instance-icon-choice", i))
                                            .size(spec.cell)
                                            .flex_none()
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .rounded(px(12.))
                                            .border_2()
                                            .border_color(if selected {
                                                blue.accent
                                            } else {
                                                transparent_black()
                                            })
                                            .bg(if selected { tint } else { transparent_black() })
                                            .hover(|style| {
                                                style.bg(if selected {
                                                    tint
                                                } else {
                                                    c.surface_hover
                                                })
                                            })
                                            .focus_visible(|style| {
                                                style.border_color(blue.accent_text)
                                            })
                                            .child(
                                                img(preset.path)
                                                    .size(spec.image)
                                                    .object_fit(ObjectFit::Contain),
                                            )
                                            .when(idle, |button| {
                                                button.tab_index(0).cursor_pointer().on_click(
                                                    cx.listener(move |this, _, _, cx| {
                                                        this.choose_icon(Choice::Builtin(i), cx)
                                                    }),
                                                )
                                            }),
                                    )
                                }))
                        }),
                );
        let done_label = if idle {
            t!("TopNav.icon_done")
        } else {
            t!("common.loading")
        };
        let footer = h_stack()
            .items_center()
            .flex_wrap()
            .gap(px(9.))
            .px(px(22.))
            .py(px(15.))
            .flex_none()
            .border_t_1()
            .border_color(c.border)
            .child(
                neutral_button("instance-icon-default", 34.)
                    .px(px(5.))
                    .bg(transparent_black())
                    .text_color(blue.accent_text)
                    .when(idle, |button| {
                        button.on_click(
                            cx.listener(|this, _, _, cx| this.choose_icon(Choice::Default, cx)),
                        )
                    }),
            )
            .child(div().flex_1())
            .child(
                neutral_button("instance-icon-close", 34.)
                    .min_w(px(76.))
                    .child(t!("common.cancel"))
                    .on_click(|_, _, cx| chrome::show(Panel::Closed, cx)),
            )
            .child(
                command(&blue, "instance-icon-save", true)
                    .rounded(px(10.))
                    .h(px(34.))
                    .min_w(px(76.))
                    .font_weight(FontWeight::MEDIUM)
                    .text_size(px(13.))
                    .child(done_label)
                    .when(idle, |button| {
                        button.on_click(cx.listener(|this, _, _, cx| this.save_icon(cx)))
                    })
                    .when(!idle, |button| button.opacity(0.50)),
            );
        let content = v_stack()
            .min_h(px(0.))
            .px(BODY_GUTTER)
            .pt(px(6.))
            .pb(px(18.))
            .child(preview)
            .child(
                h_stack()
                    .items_center()
                    .justify_between()
                    .border_t_1()
                    .border_color(c.border)
                    .pt(px(17.))
                    .pb(px(12.))
                    .child(
                        div()
                            .text_size(px(14.))
                            .line_height(px(18.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(t!("TopNav.icon_builtin")),
                    )
                    .child(
                        div()
                            .text_size(px(12.))
                            .line_height(px(16.))
                            .text_color(c.text_secondary)
                            .child(t!("TopNav.icon_count", count = BUILTIN.len())),
                    ),
            )
            .child(gallery)
            .child(
                div()
                    .mt(px(14.))
                    .text_size(px(12.))
                    .line_height(px(17.))
                    .text_color(c.text_secondary)
                    .child(t!("TopNav.icon_drop")),
            )
            .when_some(editor.error.clone(), |body, error| {
                body.child(
                    div()
                        .mt(px(5.))
                        .text_color(c.danger)
                        .text_size(px(12.))
                        .child(error),
                )
            });
        let dialog = dialog::container(c, ICON_DIALOG_WIDTH)
            .occlude()
            .on_drop(cx.listener(|this, paths: &ExternalPaths, _, cx| {
                if let Some(path) = paths.paths().first() {
                    this.load_icon(path.clone(), cx);
                    cx.stop_propagation();
                }
            }))
            .child(dialog::title_bar(c, t!("TopNav.edit_icon"), |cx| {
                chrome::show(Panel::Closed, cx)
            }))
            .child(div().min_h(px(0.)).overflow_y_scrollbar().child(content))
            .child(footer);
        Some(
            self.layer(modal::backdrop_surface(c.backdrop))
                .flex()
                .items_center()
                .justify_center()
                .px(OUTER_GUTTER)
                .child(dialog),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn icon_picker_matches_reference_grid_at_standard_and_narrow_widths() {
        let standard = icon_grid(px(1069.));
        assert_eq!(
            (standard.columns, standard.cell, standard.image),
            (8, px(46.), px(34.))
        );
        let narrow = icon_grid(px(420.));
        assert_eq!((narrow.columns, narrow.gap), (6, px(5.)));
        assert_eq!(narrow.cell * 6. + narrow.gap * 5., px(340.));
        assert_eq!(BUILTIN.len(), 24);
    }
}
