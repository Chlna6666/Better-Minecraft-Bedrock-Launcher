use super::detail::{DetailBehavior, DetailNavigation};
use crate::ui::{
    state::i18n::I18n,
    theme::ThemeColors,
    views::download::state::{
        CurseForgeCategoryEntry, CurseForgeFileEntry, CurseForgeModEntry, DownloadPageState,
    },
};
use gpui::*;
use std::rc::Rc;

pub(crate) struct PreviewProject {
    colors: ThemeColors,
    fixture: DownloadPageState,
    detail: DetailNavigation,
    back: Rc<dyn Fn(&mut App)>,
    pub(crate) focus: FocusHandle,
}

impl PreviewProject {
    pub(crate) fn new(
        colors: ThemeColors,
        back: Rc<dyn Fn(&mut App)>,
        cx: &mut Context<Self>,
    ) -> Self {
        Self {
            colors,
            fixture: naturalist_fixture(),
            detail: DetailNavigation::default(),
            back,
            focus: cx.focus_handle(),
        }
    }
}

impl Render for PreviewProject {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let owner = cx.entity().downgrade();
        let select = Rc::new(move |tab, cx: &mut App| {
            let _ = owner.update(cx, |view, cx| {
                view.detail.set_tab(tab);
                cx.notify();
            });
        });
        let back_key = self.back.clone();
        let content = self.detail.render_shared(
            &self.colors,
            cx.global::<I18n>(),
            &self.fixture,
            None,
            window,
            DetailBehavior::Preview {
                back: self.back.clone(),
                select,
            },
        );
        div()
            .id("cf-isolated-project-page")
            .size_full()
            .bg(self.colors.bg)
            .text_color(self.colors.text_primary)
            .min_h(px(0.))
            .track_focus(&self.focus)
            .on_key_down(move |event: &KeyDownEvent, _, cx| {
                if event.keystroke.key == "escape" {
                    back_key(cx);
                    cx.stop_propagation();
                }
            })
            .child(content)
    }
}

fn naturalist_fixture() -> DownloadPageState {
    let mut data = DownloadPageState::default();
    data.curseforge_mod_page_open = true;
    data.curseforge_mod_page_mod = Some(CurseForgeModEntry {
        id: 1_032_401,
        name: "Naturalist".into(),
        summary: Some("在森林、海岸和草原寻找有独立习性的野生动物。".into()),
        author_names: vec!["Starfish Studios".into()],
        logo_url: None,
        download_count: 83_542.,
        date_modified: "2026-12-12".into(),
        class_id: Some(1),
        category_ids: vec![1, 2, 3, 4],
    });
    data.curseforge_categories = [
        (1, "附加组件", "addons"),
        (2, "生物", "wildlife"),
        (3, "原版增强", "vanilla-plus"),
        (4, "生存", "survival"),
    ]
    .into_iter()
    .map(|(id, name, slug)| CurseForgeCategoryEntry {
        id,
        name: name.into(),
        slug: slug.into(),
        icon_url: None,
        is_class: id == 1,
        class_id: (id > 1).then_some(1),
        parent_category_id: (id > 1).then_some(1),
    })
    .collect();
    data.curseforge_install_files = [
        (
            1,
            "2.4.0",
            &["1.21.132", "1.21.130", "1.21.120"][..],
            6_400_000,
            "2026-12-12",
        ),
        (
            2,
            "1.2.0",
            &["1.21.120", "1.21.100"][..],
            5_900_000,
            "2026-07-18",
        ),
        (
            3,
            "1.0.0",
            &["1.21.90", "1.20.80"][..],
            5_400_000,
            "2026-04-21",
        ),
    ]
    .into_iter()
    .map(|(id, ver, versions, file_length, file_date)| {
        let name: SharedString = format!("Naturalist-{ver}.mcaddon").into();
        CurseForgeFileEntry {
            id,
            display_name: name.clone(),
            file_name: name,
            file_length,
            download_url: None,
            game_versions: versions.iter().copied().map(SharedString::from).collect(),
            file_date: file_date.into(),
        }
    })
    .collect();
    data.set_mod_page_description(concat!(
        "<h3>关于 Naturalist</h3>",
        "<p>跟随足迹找到动物的栖息地。白天在河岸观察水豚，夜里回到森林寻找猫头鹰。不同群系有独立的生成规则。</p>\n",
        "<h3>如何使用</h3>\n<p>在世界设置中激活行为包和对应的资源包。</p>",
    ).into());
    data
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn fixture_has_no_network_urls_or_install_targets() {
        let fixture = naturalist_fixture();
        let entry = fixture.curseforge_mod_page_mod.as_ref().unwrap();
        assert!(entry.logo_url.is_none());
        assert_eq!(fixture.curseforge_install_files.len(), 3);
        assert!(
            fixture
                .curseforge_install_files
                .iter()
                .all(|file| file.download_url.is_none())
        );
        assert!(fixture.curseforge_install_target_folder.is_none());
        assert!(!fixture.curseforge_mod_page_document.blocks.is_empty());
    }
}
