use std::{collections::BTreeSet, fs, path::Path};

#[path = "../build/linux_desktop.rs"]
mod desktop_assets;

#[test]
fn linux_desktop_assets_have_native_dpi_sizes() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let temp = tempfile::tempdir().unwrap();
    desktop_assets::generate(root, temp.path()).unwrap();

    let output = temp.path().join("linux-desktop");
    let manifest = fs::read_to_string(output.join("icon-files.txt")).unwrap();
    let listed: BTreeSet<_> = manifest.lines().map(str::to_owned).collect();
    let mut expected = BTreeSet::new();
    let master = image::open(root.join("assets/images/minecraft/Release.png"))
        .unwrap()
        .into_rgba8();
    let original_palette: BTreeSet<_> = master.pixels().map(|pixel| pixel.0).collect();
    let mut physical = BTreeSet::new();
    let mut timestamps = Vec::new();
    for (folder, edge) in desktop_assets::targets() {
        physical.insert(edge);
        for name in [desktop_assets::APP_ID, desktop_assets::GAME_ID] {
            let relative = format!("hicolor/{folder}/apps/{name}.png");
            expected.insert(relative.clone());
            let path = output.join(relative);
            let icon = image::open(&path).unwrap().into_rgba8();
            assert_eq!(icon.dimensions(), (edge, edge));
            if name == desktop_assets::GAME_ID {
                assert!(
                    icon.pixels()
                        .all(|pixel| original_palette.contains(&pixel.0))
                );
            }
            timestamps.push((
                path.clone(),
                fs::metadata(path).unwrap().modified().unwrap(),
            ));
        }
    }
    assert_eq!(listed, expected);
    assert_eq!(listed.len(), 50);
    assert_eq!(physical.len(), 16);
    let embedded = fs::read_to_string(output.join("window_icons.rs")).unwrap();
    assert_eq!(embedded.matches("include_bytes!").count(), physical.len());
    for edge in physical {
        assert!(embedded.contains(&format!("({edge}, include_bytes!")));
    }
    // 32 logical pixels at 2x must use exactly the same artwork as 64 at 1x.
    for name in [desktop_assets::APP_ID, desktop_assets::GAME_ID] {
        let path = |folder| output.join(format!("hicolor/{folder}/apps/{name}.png"));
        assert_eq!(
            fs::read(path("32x32@2")).unwrap(),
            fs::read(path("64x64")).unwrap()
        );
    }
    desktop_assets::generate(root, temp.path()).unwrap();
    for (path, before) in timestamps {
        assert_eq!(fs::metadata(path).unwrap().modified().unwrap(), before);
    }
}

#[test]
fn compiler_rejects_upscaling_a_low_resolution_source() {
    let temp = tempfile::tempdir().unwrap();
    fs::create_dir_all(temp.path().join("assets/images")).unwrap();
    image::RgbaImage::new(64, 64)
        .save(temp.path().join("assets/images/logo.png"))
        .unwrap();
    let error = desktop_assets::generate(temp.path(), &temp.path().join("out")).unwrap_err();
    assert_eq!(error.kind(), std::io::ErrorKind::InvalidData);
}

#[test]
fn linux_packaging_only_installs_compiled_assets() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let script = fs::read_to_string(root.join("scripts/package-linux.sh")).unwrap();
    assert!(script.contains("--desktop-assets"));
    assert!(script.contains("$DESKTOP_ASSETS/icon-files.txt"));
    assert!(script.contains("/usr/share/icons/hicolor/*/apps/$APP_ID.png"));
    assert!(script.contains("/usr/share/icons/hicolor/*/apps/$GAME_ID.png"));
    assert!(script.contains("/usr/share/pixmaps/$APP_ID.png"));
    assert!(!script.contains("python3"));
    let launcher = fs::read_to_string(root.join(format!(
        "packaging/linux/{}.desktop",
        desktop_assets::APP_ID
    )))
    .unwrap();
    let game = fs::read_to_string(root.join(format!(
        "packaging/linux/{}.desktop",
        desktop_assets::GAME_ID
    )))
    .unwrap();
    assert!(launcher.contains("Icon=io.github.chlna6666.BMCBL\n"));
    assert!(launcher.contains("StartupWMClass=io.github.chlna6666.BMCBL\n"));
    assert!(game.contains("StartupWMClass=minecraft.windows.exe\n"));
    assert!(game.contains("Icon=io.github.chlna6666.BMCBL.Game\n"));
    assert!(game.contains("NoDisplay=true\n"));
}
