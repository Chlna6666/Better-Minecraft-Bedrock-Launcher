use super::super::{
    BuildType, Edition, GameDataRoot, GameTargetDir, system_data_directory, user_com_mojang_dir,
};
use super::*;

fn registry(profile: &str) -> String {
    format!(
        r#"WINE REGISTRY Version 2
[Unrelated]
"AppData"="C:\\users\\not-the-owner\\AppData\\Roaming"
[Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\Shell Folders] 123
"AppData"="C:\\Users\\{profile}\\AppData\\Roaming"
"Local AppData"="C:\\Users\\{profile}\\AppData\\Local"
[Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\User Shell Folders] 123
"AppData"=str(2):"%USERPROFILE%\\AppData\\Roaming"
"#
    )
}

#[test]
fn active_profile_drives_the_same_account_scoped_library_for_all_targets() {
    use GameTargetDir::*;
    let temp = tempfile::tempdir().unwrap();
    let prefix = temp.path().join("pfx");
    let profiles = prefix.join("drive_c/users");
    let targets = [
        MinecraftWorlds,
        ResourcePacks,
        BehaviorPacks,
        SkinPacks,
        Capes,
        Screenshots,
        MinecraftPe,
    ];
    for profile in ["steamuser", "实际用户"] {
        let roaming = profiles.join(profile).join("AppData/Roaming");
        for edition in [Edition::Release, Edition::Preview] {
            let root = roaming.join(edition.data_folder());
            for user in ["1001", "1002", "Shared"] {
                for target in targets {
                    fs::create_dir_all(user_com_mojang_dir(&root, user).join(target.name()))
                        .unwrap();
                }
            }
        }
    }
    let owner = profiles.join("实际用户/AppData/Roaming/Minecraft Bedrock");
    for user in ["1001", "1002", "Shared"] {
        let content = user_com_mojang_dir(&owner, user);
        for kind in ["resource_packs", "behavior_packs", "skin_packs"] {
            let pack = content.join(kind).join(user);
            fs::create_dir(&pack).unwrap();
            fs::write(
                pack.join("manifest.json"),
                r#"{"format_version":2,"header":{"name":"test","version":[1,0,0]}}"#,
            )
            .unwrap();
        }
        fs::write(
            content.join("Screenshots").join(format!("{user}.png")),
            b"marker",
        )
        .unwrap();
    }
    let world = user_com_mojang_dir(&owner, "1001").join("minecraftWorlds/world1");
    fs::create_dir(&world).unwrap();
    fs::write(world.join("level.dat"), []).unwrap();
    fs::write(world.join("levelname.txt"), "My World").unwrap();
    for active in ["实际用户", "steamuser"] {
        fs::write(prefix.join("user.reg"), registry(active)).unwrap();
        let folders = folders(&prefix);
        let roaming = folders.roaming.unwrap();
        assert_eq!(roaming, profiles.join(active).join("AppData/Roaming"));
        assert_eq!(
            folders.local.unwrap(),
            profiles.join(active).join("AppData/Local")
        );
        for edition in [Edition::Release, Edition::Preview] {
            let base = system_data_directory(&roaming, BuildType::Gdk, edition);
            let root = GameDataRoot {
                path: base.clone().into(),
                build_type: BuildType::Gdk,
                edition,
            };
            for target in targets {
                let mut expected = vec![user_com_mojang_dir(&base, "1001").join(target.name())];
                if target.should_include_shared() {
                    expected.push(user_com_mojang_dir(&base, "Shared").join(target.name()));
                }
                assert_eq!(root.scan_dirs(target, Some("1001")), expected);
            }
            use crate::core::minecraft::{resource_packs, screenshots, skin_packs};
            let expected: Vec<String> = if active == "实际用户" && edition == Edition::Release {
                vec!["1001".into(), "Shared".into()]
            } else {
                vec![]
            };
            for kind in ["resource_packs", "behavior_packs"] {
                let mut packs: Vec<_> =
                    resource_packs::read_packs_standard(kind, "en_US", &root, Some("1001"))
                        .unwrap()
                        .into_iter()
                        .map(|p| p.folder_name)
                        .collect();
                packs.sort();
                assert_eq!(packs, expected);
            }
            let mut skins: Vec<_> =
                skin_packs::read_skin_packs_standard("en_US", &root, Some("1001"))
                    .unwrap()
                    .into_iter()
                    .map(|p| p.folder_name)
                    .collect();
            skins.sort();
            assert_eq!(skins, expected);
            let shots = screenshots::list_screenshots_standard(&root, Some("1001")).unwrap();
            if expected.is_empty() {
                assert!(shots.is_empty());
            } else {
                assert_eq!(shots.len(), 1);
                assert_eq!(shots[0].file_name, "1001.png");
            }
            let worlds = crate::core::minecraft::worlds::list(&root, Some("1001"), false).unwrap();
            if active == "实际用户" && edition == Edition::Release {
                assert_eq!(worlds.len(), 1);
                assert_eq!(worlds[0].level_name.as_deref(), Some("My World"));
            } else {
                assert!(worlds.is_empty());
            }
            assert!(
                crate::core::minecraft::worlds::list(&root, Some("1002"), false)
                    .unwrap()
                    .is_empty()
            );
        }
    }
}

#[test]
fn unidentified_profile_never_silently_selects_another_player() {
    let tmp = tempfile::tempdir().unwrap();
    let prefix = tmp.path();
    fs::create_dir_all(prefix.join("drive_c/users/steamuser/AppData/Roaming")).unwrap();
    assert!(folders(prefix).roaming.is_none());
    fs::write(
        prefix.join("user.reg"),
        "[Unrelated]\n\"AppData\"=\"C:\\\\users\\\\other\"",
    )
    .unwrap();
    assert!(folders(prefix).roaming.is_none());
    assert!(host_path(prefix, r"C:\\users\\..\\other").is_none());
    assert!(host_path(prefix, r"\\server\\share").is_none());
    assert!(host_path(prefix, r"Q:\\unmapped").is_none());
}

// Opt-in diagnostic for a live prefix. Only reads the known folder and performs
// the normal file-list scan (no LevelDB open, launch, write, or account access).
#[test]
#[ignore = "set BMCBL_TEST_WINE_PREFIX, BMCBL_TEST_PLAYER and BMCBL_TEST_WORLD_COUNT"]
fn live_world_list() {
    let prefix = std::env::var_os("BMCBL_TEST_WINE_PREFIX").unwrap();
    let player = std::env::var("BMCBL_TEST_PLAYER").unwrap();
    let count: usize = std::env::var("BMCBL_TEST_WORLD_COUNT")
        .unwrap()
        .parse()
        .unwrap();
    let roaming = folders(Path::new(&prefix)).roaming.unwrap();
    let path = system_data_directory(&roaming, BuildType::Gdk, Edition::Release);
    let root = GameDataRoot {
        path: path.into(),
        build_type: BuildType::Gdk,
        edition: Edition::Release,
    };
    let worlds = crate::core::minecraft::worlds::list(&root, Some(&player), false).unwrap();
    assert_eq!(worlds.len(), count);
    assert!(
        worlds
            .iter()
            .all(|w| w.gdk_user.as_deref() == Some(&player))
    );
}
