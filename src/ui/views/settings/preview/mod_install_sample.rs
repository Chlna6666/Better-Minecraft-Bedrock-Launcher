//! Only the fixture values and actions differ from the actual installer.
use super::*;
use crate::ui::{
    components::{
        button::primary_button,
        dropdown::{Dropdown, DropdownOption},
    },
    views::download::mod_install_dialog as ui,
};

// The low bits record the selected instance, release and file respectively.
pub(super) const NATIVE: usize = 8;

pub(super) fn overlay(
    c: &ThemeColors,
    backdrop: Hsla,
    choice: Dialog,
    step: usize,
    viewport: (Pixels, Pixels),
) -> AnyElement {
    let layout = ui::Layout::new(size(viewport.0, viewport.1));
    let native = step & NATIVE != 0;
    let target = step & 1;
    let version = (step >> 1) & 1;
    let game = ["1.26.40", "1.26.60"][target];
    let loader = ["1.9.1", "1.10.0"][target];
    let icon = center()
        .size(px(42.))
        .flex_none()
        .rounded(px(12.))
        .bg(c.accent_wash)
        .child(themed_icon(
            if native {
                lucide_gpui::icon!(puzzle)
            } else {
                lucide_gpui::icon!(layers)
            },
            20.,
            c.accent_text,
        ));
    let header = layout.header(
        c,
        icon,
        "Example Mod",
        if native {
            t!("Catalog.native")
        } else {
            t!("DownloadPage.filter_levilamina")
        },
        "example/mod",
    );
    let select = |id: &'static str, labels: [&str; 2], bit: usize| {
        let index = usize::from(step & bit != 0);
        Dropdown::new(
            id,
            c,
            layout.field,
            labels[index].to_owned().into(),
            labels
                .map(|label| DropdownOption::from(SharedString::from(label.to_owned())))
                .to_vec(),
            index,
            true,
            move |index, _, cx| open(choice, (step & !bit) | (index * bit), cx),
        )
        .with_height(px(35.))
        .rounded(px(crate::ui::theme::tokens::radius::SM))
    };
    let mut form = ui::form(c).child(ui::row(
        c,
        t!("CurseForgeInstall.target_instance"),
        select(
            "preview-mod-instance",
            ["Minecraft 1.26.40", "Minecraft 1.26.60"],
            1,
        ),
        false,
    ));
    if native {
        form = form.child(ui::row(
            c,
            t!("NativeMods.select_file"),
            select("preview-mod-file", ["Example.dll", "Example-compat.dll"], 4),
            true,
        ));
    }
    form = form.child(ui::row(
        c,
        t!("NativeMods.select_version"),
        select("preview-mod-version", ["1.2.0", "1.1.0"], 2),
        true,
    ));
    let mut body = ui::body().child(form).child(ui::path(
        c,
        format!("BMCBL / versions / Minecraft {game}").into(),
    ));
    if !native {
        let manifest = t!("LeviLaminaMods.lip_manifest_format", format = 4);
        body = body
            .child(ui::fact(
                c,
                t!("LeviLaminaMods.installed_version"),
                t!("LeviLaminaMods.not_registered"),
            ))
            .child(ui::ReleaseDetails {
                id: "preview-mod-release-details".into(),
                colors: *c,
                game: game.into(),
                loader: loader.into(),
                variant: t!("LeviLaminaMods.default_variant"),
                manifest: Some(format!("{manifest} · win-x64").into()),
                dependencies: std::collections::HashMap::from([(
                    "LeviLamina".into(),
                    format!(">={}", if version == 0 { "1.9" } else { "1.8" }),
                )]),
            })
            .child(ui::note(c, t!("LeviLaminaMods.install_task_hint"), false));
    }
    let handle = modal::DismissHandle::new();
    let dismiss = handle.clone();
    let action = primary_button(
        &c.system_actions(),
        "preview-mod-install",
        if native {
            t!("DownloadPage.download_install_mod")
        } else {
            t!("common.install")
        },
    )
    .h(px(34.))
    .min_w(px(76.))
    .on_click(move |_, _, cx| {
        dismiss.dismiss(cx);
        crate::ui::components::toast::push(cx, t!("TopNav.preview_isolated"));
    });
    modal::dismissible_layer(
        layout.shell(c, handle.clone(), header, body, None, action),
        backdrop,
        Rc::new(close),
        modal::DismissOptions::default().with_handle(handle),
    )
}
