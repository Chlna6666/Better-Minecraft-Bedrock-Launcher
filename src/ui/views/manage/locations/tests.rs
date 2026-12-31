use super::*;
use crate::core::minecraft::paths::{Edition, com_mojang_dir, user_com_mojang_dir};
use crate::ui::views::manage::{
    render_manage_overlay,
    state::{ManageTab, ManagedVersionEntry},
};
use crate::ui::{
    components::dropdown::DropdownOverlayState,
    state::{
        bedrock_auth::BedrockAuthState, i18n::I18n, import::AssetChangeState, theme::ThemeState,
    },
    theme::ThemeColors,
};
use gpui::{
    AppContext as _, Entity, Global, IntoElement, Modifiers, ParentElement as _, Render,
    Styled as _, Subscription, TestAppContext, Window, div, px, size,
};
use std::{fs, sync::Mutex};

#[derive(Clone, Default)]
pub(super) struct OpenProbe(pub Arc<Mutex<Vec<String>>>);
impl Global for OpenProbe {}

fn create(path: &Path) -> PathBuf {
    fs::create_dir_all(path).unwrap();
    path.to_owned()
}

fn options(build_type: BuildType, user: Option<&str>) -> GamePathOptions {
    GamePathOptions {
        build_type,
        edition: Edition::Release,
        version_name: "26.70".into(),
        enable_isolation: false,
        user_id: user.map(str::to_owned),
        allow_shared_fallback: false,
    }
}

#[test]
fn gdk_respects_redirect_and_player_and_exposes_every_existing_mod_root() {
    let t = tempfile::tempdir().unwrap();
    let instance = create(&t.path().join("instance"));
    let custom = t.path().join("custom");
    fs::write(
        instance.join("config.json"),
        serde_json::json!({"enable_redirection":true, "game_data_directory":custom}).to_string(),
    )
    .unwrap();
    for user in ["111", "222", "Shared"] {
        for dir in [
            "resource_packs",
            "behavior_packs",
            "minecraftWorlds",
            "skin_packs",
            "Screenshots",
        ] {
            create(&user_com_mojang_dir(&custom, user).join(dir));
        }
    }
    create(&instance.join("mods"));
    create(&instance.join("BLoader/mods"));
    let rows = directories(&instance, options(BuildType::Gdk, Some("222")));
    for (i, expected) in [(0, "minecraftWorlds"), (4, "Screenshots")] {
        assert_eq!(rows[i].len(), 1);
        assert_eq!(
            rows[i][0].path,
            user_com_mojang_dir(&custom, "222").join(expected)
        );
    }
    for (index, name) in [
        (1, "resource_packs"),
        (2, "behavior_packs"),
        (3, "skin_packs"),
    ] {
        assert_eq!(
            rows[index].iter().map(|d| &d.path).collect::<Vec<_>>(),
            [
                &user_com_mojang_dir(&custom, "222").join(name),
                &user_com_mojang_dir(&custom, "Shared").join(name)
            ]
        );
    }
    assert_eq!(
        rows[5].iter().map(|d| &d.path).collect::<Vec<_>>(),
        [&instance.join("BLoader/mods"), &instance.join("mods")]
    );
    let all = directories(&instance, options(BuildType::Gdk, None));
    assert_eq!(all[0].len(), 3);
    assert_ne!(all[0][0].detail, all[0][1].detail);
    let missing_user = directories(&instance, options(BuildType::Gdk, Some("999")));
    assert!(missing_user[0].is_empty() && missing_user[4].is_empty());
    assert!(!custom.join("Users/999").exists());
}

#[test]
fn uwp_uses_flat_layout_and_never_creates_missing_folders() {
    let t = tempfile::tempdir().unwrap();
    let instance = t.path();
    let game = instance.join("Minecraft Bedrock");
    fs::write(
        instance.join("config.json"),
        r#"{"enable_redirection":true}"#,
    )
    .unwrap();
    let worlds = create(&com_mojang_dir(&game).join("minecraftWorlds"));
    fs::write(com_mojang_dir(&game).join("skin_packs"), b"not a directory").unwrap();
    let rows = directories(instance, options(BuildType::Uwp, Some("222")));
    assert_eq!(rows[0][0].path, worlds);
    assert!(rows[1..].iter().all(Vec::is_empty));
    assert!(!instance.join("mods").exists());
}

#[test]
fn malformed_config_or_user_does_not_open_a_fallback_folder() {
    let t = tempfile::tempdir().unwrap();
    let cfg = t.path().join("config.json");
    create(
        &t.path()
            .join("Minecraft Bedrock/Users/222/games/com.mojang/minecraftWorlds"),
    );
    for blob in [
        "{",
        r#"{"enable_redirection":true,"game_data_directory":"relative"}"#,
    ] {
        fs::write(&cfg, blob).unwrap();
        assert!(directories(t.path(), options(BuildType::Gdk, Some("222")))[0].is_empty());
    }
    fs::write(&cfg, r#"{"enable_redirection":true}"#).unwrap();
    for bad in ["..", "../222", "x/../222", "x\\..\\222", "C:222", ""] {
        assert!(directories(t.path(), options(BuildType::Gdk, Some(bad)))[0].is_empty());
    }
    assert!(
        directories(Path::new("."), options(BuildType::Gdk, None))
            .iter()
            .all(Vec::is_empty)
    );
}

#[test]
fn activation_rejects_vanished_directory_replaced_by_a_file() {
    let t = tempfile::tempdir().unwrap();
    let path = create(&t.path().join("changed"));
    fs::remove_dir(&path).unwrap();
    fs::write(&path, b"not a directory").unwrap();
    assert!(
        futures::executor::block_on(open_directory(&path, |_| async {
            panic!("must not pass a file to the system shell")
        }))
        .is_err()
    );
}

struct WindowProbe {
    view: Entity<ManagePageView>,
    _subscription: Subscription,
}
impl Render for WindowProbe {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div().size_full().relative().children(render_manage_overlay(
            &ThemeColors::new(0., None),
            cx.global::<I18n>(),
            &self.view,
            window.viewport_size(),
            cx,
        ))
    }
}

#[gpui::test]
fn clicking_each_location_requests_its_native_folder_without_changing_tabs(
    cx: &mut TestAppContext,
) {
    let t = tempfile::tempdir().unwrap();
    let instance = t.path();
    fs::write(
        instance.join("config.json"),
        r#"{"enable_redirection":true}"#,
    )
    .unwrap();
    let game = instance.join("Minecraft Bedrock");
    let names = [
        "minecraftWorlds",
        "resource_packs",
        "behavior_packs",
        "skin_packs",
        "Screenshots",
        "mods",
    ];
    let expected: Vec<_> = names
        .iter()
        .map(|n| {
            let parent = if *n == "mods" {
                instance.to_owned()
            } else {
                user_com_mojang_dir(&game, "222")
            };
            create(&parent.join(n)).to_str().unwrap().to_owned()
        })
        .collect();
    let path: SharedString = instance.to_str().unwrap().to_owned().into();
    let version = ManagedVersionEntry {
        folder: "fixture".into(),
        name: "fixture".into(),
        version: "26.70".into(),
        manifest_version: "1.26.70.3".into(),
        path: path.clone(),
        kind: "gdk".into(),
        icon_path: None,
        mod_loaders: Arc::from([]),
        game_info: Default::default(),
    };
    let opens = OpenProbe::default();
    cx.update(|cx| {
        cx.set_global(ManagePageState {
            versions: Arc::from([version]),
            selected_folder: Some("fixture".into()),
            selected_gdk_user: Some("222".into()),
            tab: ManageTab::Server,
            ..Default::default()
        });
        cx.set_global(I18n::new());
        cx.set_global(ThemeState::default());
        cx.set_global(opens.clone());
        cx.default_global::<BedrockAuthState>();
        cx.default_global::<AssetChangeState>();
        cx.default_global::<toast::ToastState>();
        cx.default_global::<DropdownOverlayState>();
    });
    let (probe, visual) = cx.add_window_view(|_, cx| {
        let view = cx.new(ManagePageView::new);
        view.update(cx, |v, cx| {
            v.last_selected_instance_revision =
                cx.global::<ManagePageState>().selected_instance_revision();
            v.show_locations(&path, cx);
        });
        let sub = cx.observe(&view, |_, _, cx| cx.notify());
        WindowProbe {
            view,
            _subscription: sub,
        }
    });
    visual.simulate_resize(size(px(1069.), px(660.)));
    visual.run_until_parked();
    visual.update(|_, cx| {
        let view = probe.read(cx).view.read(cx);
        let Some(InstanceMenu::Locations(sheet)) = &view.instance_menu else {
            panic!("expected the file locations sheet");
        };
        let rows = sheet.rows();
        assert_eq!(rows.len(), names.len());
        for ((row, name), destination) in rows.iter().zip(names).zip(&expected) {
            assert_eq!(row.detail.as_ref(), name);
            assert_eq!(row.tooltip.as_ref(), destination.as_str());
        }
    });
    for key in [
        "instance-location-minecraftWorlds-0",
        "instance-location-resource_packs-0",
        "instance-location-behavior_packs-0",
        "instance-location-skin_packs-0",
        "instance-location-Screenshots-0",
        "instance-location-mods-0",
    ] {
        let bounds = visual.debug_bounds(key).expect("location row mounted");
        visual.simulate_click(bounds.center(), Modifiers::default());
        visual.run_until_parked();
    }
    assert_eq!(*opens.0.lock().unwrap(), expected);
    visual.update(|_, cx| assert_eq!(cx.global::<ManagePageState>().tab, ManageTab::Server));
}
