use crate::ui::components::{button::selectable, icon::themed_icon};
use crate::ui::theme::ThemeColors;
use crate::ui::views::manage::state::{ManagePageState, ManagedVersionEntry};
use gpui::*;

pub(crate) const LAUNCHER_ROW_HEIGHT: Pixels = px(75.);

pub(crate) struct IconPreset {
    pub(crate) path: &'static str,
    key: &'static str,
    fallback: &'static str,
}

macro_rules! preset {
    ($dir:literal, $file:literal, $name:literal) => {
        IconPreset {
            path: concat!("images/", $dir, "/", $file, ".png"),
            key: concat!("TopNav.icon_preset.", $file),
            fallback: $name,
        }
    };
}

pub(crate) const BUILTIN_ICONS: [IconPreset; 24] = [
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

impl IconPreset {
    pub(crate) fn name(&self, i18n: &crate::ui::state::i18n::I18n) -> SharedString {
        i18n.lookup(self.key).unwrap_or_else(|| self.fallback.into())
    }
}

fn picker_subtitle(entry: &ManagedVersionEntry) -> SharedString {
    let edition = if entry.is_preview() {
        t!("common.preview")
    } else {
        t!("common.release")
    };
    let mut text = format!("{} · {edition}", entry.version);
    for loader in entry.mod_loaders.iter() {
        if !loader.name.is_empty() {
            text.push_str(" · ");
            text.push_str(loader.name.as_ref());
        }
    }
    text.into()
}

/// Shared image fit, fallback, and corner clipping for native instance surfaces.
pub(crate) fn art(entry: &ManagedVersionEntry, size: Pixels, radius: Pixels) -> Div {
    use crate::ui::hooks::local_versions::{LaunchVersionIcon, icon};
    let LaunchVersionIcon::Embedded(fallback) = icon(None, entry.name.as_ref()) else {
        unreachable!("default instance icon is a bundled resource");
    };
    let source = icon(entry.icon_path.as_deref(), entry.name.as_ref());
    div()
        .size(size)
        .flex_none()
        .rounded(radius)
        .overflow_hidden()
        .child(
            img(source)
                .size_full()
                .object_fit(ObjectFit::Contain)
                .with_fallback(move || {
                    img(fallback)
                        .size_full()
                        .object_fit(ObjectFit::Contain)
                        .into_any_element()
                }),
        )
}

pub(crate) fn switch_row(
    c: &ThemeColors,
    entry: &ManagedVersionEntry,
    selected: bool,
    separated: bool,
) -> Stateful<Div> {
    use crate::ui::components::{button::icon_action_with_hover, tooltip::Tooltip};
    let subtitle = picker_subtitle(entry);
    let folder = entry.folder.clone();
    let path = entry.path.clone();
    let edit_path = path.clone();
    let pencil = Tooltip::new(t!("TopNav.edit_icon")).attach(
        icon_action_with_hover(
            c,
            (ElementId::from("picker-edit-icon"), edit_path.clone()),
            lucide_gpui::icon!(pencil),
            Some(c.surface_hover),
        )
        .size(px(34.))
        .flex_none()
        .rounded_full()
        .bg(transparent_black())
        .border_color(transparent_black())
        .on_click(move |_, _, cx| {
            cx.stop_propagation();
            crate::ui::main_window::show_instance_icon_for(edit_path.clone(), cx);
        }),
    );
    Tooltip::new(format!("{} · {subtitle}", entry.display_name())).attach(
        selectable(c, (ElementId::from("picker-row"), path.clone()))
            .w_full()
            .h(LAUNCHER_ROW_HEIGHT)
            .min_w(px(0.))
            .flex_none()
            .flex()
            .items_center()
            .gap(px(12.))
            .px(px(8.))
            .border_color(c.border)
            .when(separated, |row| row.border_t_1())
            .child(art(entry, px(42.), px(9.)))
            .child(
                v_stack()
                    .min_w(px(0.))
                    .flex_1()
                    .gap(px(2.))
                    .child(
                        div()
                            .min_w(px(0.))
                            .truncate()
                            .text_size(px(14.))
                            .line_height(px(18.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(entry.display_name()),
                    )
                    .child(
                        div()
                            .min_w(px(0.))
                            .truncate()
                            .text_size(px(12.))
                            .line_height(px(16.))
                            .text_color(c.text_secondary)
                            .child(subtitle),
                    ),
            )
            .child(
                h_stack()
                    .items_center()
                    .gap(px(4.))
                    .flex_none()
                    .child(pencil)
                    .child(center().size(px(18.)).flex_none().child(themed_icon(
                        if selected {
                            lucide_gpui::icon!(check)
                        } else {
                            lucide_gpui::icon!(chevron_right)
                        },
                        16.,
                        if selected {
                            c.text_primary
                        } else {
                            c.text_secondary
                        },
                    ))),
            )
            .on_click(move |_, _, cx| {
                if cx.update_global(|s: &mut ManagePageState, _| s.select(&folder, &path)) {
                    crate::ui::main_window::finish_instance_switch(cx);
                }
            }),
    )
}
