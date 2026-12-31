use super::{
    BLOADER_LEGACY_ORIGINAL_DEBUG_CONSOLE_KEY, BLOADER_LEGACY_STDIO_WORKAROUND_KEY,
    BLOADER_PROCESS_CAPTURE_BLOCKER_MARKER, BLOADER_PROCESS_CAPTURE_DIRECTORY,
    BLOADER_PROCESS_STDOUT_CAPTURE_NAME, LaunchRequest, classify_runner_failure,
    configure_bloader_data_directory, configure_stdout_capture_blocker,
    install_roundmcdev_bloader_mod, normalize_runner_output_line, prefix_requires_backup,
    proton_game_input_is_ready, proton_wine_prefix_path, remove_legacy_roundmcdev_preload,
    request_uses_preview_data, roundmcdev_prefix_is_ready, runner_supports_managed_xuser,
    sanitize_instance_folder_name, wine_z_path, winegdk_prerequisites_present,
};
use crate::core::linux_runtime::RunnerKind;
use std::path::{Path, PathBuf};

fn temporary_test_directory(name: &str) -> PathBuf {
    std::env::temp_dir().join(format!("bmcbl-{name}-{}", uuid::Uuid::new_v4()))
}

#[test]
fn instance_folder_name_cannot_escape_prefix_root() {
    assert_eq!(sanitize_instance_folder_name("."), "default");
    assert_eq!(sanitize_instance_folder_name(".."), "default");
    assert_eq!(sanitize_instance_folder_name("../preview"), ".._preview");
    assert_eq!(sanitize_instance_folder_name("folder/name"), "folder_name");
}

#[test]
fn instance_folder_name_preserves_safe_ascii_names() {
    assert_eq!(
        sanitize_instance_folder_name("1.21_preview-2"),
        "1.21_preview-2"
    );
    assert_eq!(sanitize_instance_folder_name(""), "default");
}

#[test]
fn absolute_linux_path_is_converted_to_wine_z_drive() {
    let converted = wine_z_path(Path::new("/home/user/GameInputRedist.msi"));
    assert_eq!(
        converted.ok().and_then(|path| path.into_string().ok()),
        Some(r"Z:\home\user\GameInputRedist.msi".to_string())
    );
}

#[test]
fn relative_path_is_rejected_for_wine_z_drive() {
    assert!(wine_z_path(Path::new("GameInputRedist.msi")).is_err());
}

#[test]
fn wine_z_drive_root_is_absolute() {
    assert_eq!(wine_z_path(Path::new("/")).unwrap(), r"Z:\");
}

#[test]
fn bloader_data_directory_tracks_instance_and_custom_settings() {
    use crate::core::version::settings::{VersionConfig, read_json_object};
    use serde_json::json;

    let sandbox = tempfile::tempdir().unwrap();
    let instance = sandbox.path().join("instance");
    let game_directory = instance.join("Content");
    std::fs::create_dir_all(&game_directory).unwrap();
    let root = instance.join("Minecraft Bedrock");
    let world = root.join("Users/123/games/com.mojang/minecraftWorlds/World");
    std::fs::create_dir_all(&world).unwrap();
    let level = world.join("level.dat");
    std::fs::write(&level, b"world").unwrap();

    let custom = sandbox.path().join("自定义 数据");
    let config_path = game_directory.join("config.json");
    std::fs::write(
        &config_path,
        json!({
            "redirection_root": "stale",
            "enable_redirection": true,
            "game_data_directory": custom,
            "other_setting": {"preserved": true}
        })
        .to_string(),
    )
    .unwrap();

    let mut settings = VersionConfig {
        enable_redirection: true,
        ..Default::default()
    };
    for (enabled, directory, expected) in [
        (true, None, Some(root)),
        (true, Some(custom.clone()), Some(custom.clone())),
        (false, Some(custom.clone()), None),
    ] {
        settings.enable_redirection = enabled;
        settings.game_data_directory = directory;
        configure_bloader_data_directory(&instance, &game_directory, &settings).unwrap();
        let config = read_json_object(&config_path).unwrap();
        assert_eq!(config["enable_redirection"], json!(enabled));
        let expected_path = expected
            .as_deref()
            .map(|path| wine_z_path(path).unwrap().into_string().unwrap())
            .unwrap_or_default();
        assert_eq!(config["redirection_root"], json!(expected_path));
        assert_eq!(config["game_data_directory"], json!(custom));
        assert_eq!(config["other_setting"], json!({"preserved": true}));
        if let Some(path) = expected {
            assert!(path.is_dir());
        }
        assert_eq!(std::fs::read(&level).unwrap(), b"world");
    }
}

#[test]
fn bloader_data_directory_rejects_unrepresentable_paths_without_config_changes() {
    use crate::core::version::settings::VersionConfig;

    let sandbox = tempfile::tempdir().unwrap();
    let instance = sandbox.path();
    let config_path = instance.join("config.json");
    let original = br#"{"enable_redirection":true,"redirection_root":"old","other_setting":123}"#;
    std::fs::write(&config_path, original).unwrap();
    for invalid in [
        PathBuf::from("relative"),
        instance.join("../unsafe"),
        instance.join(r"folder\name"),
    ] {
        let settings = VersionConfig {
            enable_redirection: true,
            game_data_directory: Some(invalid),
            ..Default::default()
        };
        assert!(configure_bloader_data_directory(instance, instance, &settings).is_err());
        assert_eq!(std::fs::read(&config_path).unwrap(), original);
    }
}

#[test]
fn bloader_data_directory_creates_loader_config_for_fresh_instance() {
    use crate::core::version::settings::{VersionConfig, read_json_object};

    let sandbox = tempfile::tempdir().unwrap();
    let instance = sandbox.path();
    let settings = VersionConfig {
        enable_redirection: true,
        ..Default::default()
    };
    configure_bloader_data_directory(instance, instance, &settings).unwrap();
    let root = instance.join("Minecraft Bedrock");
    assert!(root.is_dir());
    let config = read_json_object(&instance.join("config.json")).unwrap();
    assert_eq!(config["enable_redirection"], true);
    assert_eq!(
        config["redirection_root"],
        wine_z_path(&root).unwrap().into_string().unwrap()
    );
}

#[test]
fn missing_i386_loader_is_reported_as_actionable_runner_failure() {
    let failure = classify_runner_failure("/lib/ld-linux.so.2: could not open");
    assert!(
        failure
            .as_deref()
            .is_some_and(|message| message.contains("WoW64 runner"))
    );
}

#[test]
fn unimplemented_combase_api_recommends_compatible_runner() {
    let failure = classify_runner_failure(
        "wine: Call to unimplemented function combase.dll.RoOriginateErrorW, aborting",
    );
    assert!(
        failure
            .as_deref()
            .is_some_and(|message| message.contains("RoundMCDev"))
    );
}

#[test]
fn unrelated_runner_output_is_not_a_fatal_failure() {
    assert!(classify_runner_failure("fsync: up and running.").is_none());
}

#[test]
fn protonfixes_external_launcher_warning_is_not_reported_as_unit_test() {
    assert_eq!(
        normalize_runner_output_line(
            "ProtonFixes[1] WARN: Skipping fix execution. We are probably running a unit test."
        ),
        "ProtonFixes: 外部启动器模式，跳过游戏专用 fixes"
    );
}

#[test]
fn preview_launch_request_uses_preview_gdk_data_root() {
    let request = LaunchRequest::new(
        "1.21-preview",
        "Minecraft Preview",
        "1.21.0",
        "/games/MinecraftWindowsBeta",
    );

    assert!(request_uses_preview_data(&request));
}

#[test]
fn release_launch_request_uses_release_gdk_data_root() {
    let request = LaunchRequest::new("1.21-release", "Minecraft", "1.21.0", "/games/Minecraft");

    assert!(!request_uses_preview_data(&request));
}

#[test]
fn only_roundmcdev_umu_runner_uses_managed_xuser() {
    assert!(runner_supports_managed_xuser(RunnerKind::Umu));
    assert!(!runner_supports_managed_xuser(RunnerKind::Proton));
    assert!(!runner_supports_managed_xuser(RunnerKind::Wine));
}

#[test]
fn proton_compatibility_data_uses_pfx_as_wine_prefix() {
    let compatibility_path = Path::new("/data/bmcbl/prefixes/26.33");

    assert_eq!(
        proton_wine_prefix_path(compatibility_path),
        compatibility_path.join("pfx")
    );
}

#[test]
fn wine_created_prefix_without_proton_metadata_requires_backup()
-> Result<(), Box<dyn std::error::Error>> {
    let prefix = temporary_test_directory("wine-prefix");
    std::fs::create_dir_all(prefix.join("pfx"))?;
    std::fs::write(prefix.join("pfx/system.reg"), b"WINE REGISTRY Version 2\n")?;

    assert!(prefix_requires_backup(&prefix));

    std::fs::remove_dir_all(prefix)?;
    Ok(())
}

#[test]
fn proton_managed_prefix_does_not_require_backup() -> Result<(), Box<dyn std::error::Error>> {
    let prefix = temporary_test_directory("proton-prefix");
    std::fs::create_dir_all(prefix.join("pfx"))?;
    std::fs::write(prefix.join("pfx/system.reg"), b"WINE REGISTRY Version 2\n")?;
    std::fs::write(prefix.join("version"), b"10-32\n")?;

    assert!(!prefix_requires_backup(&prefix));

    std::fs::remove_dir_all(prefix)?;
    Ok(())
}

#[test]
fn roundmcdev_prefix_is_ready_only_after_wineboot_files_are_present()
-> Result<(), Box<dyn std::error::Error>> {
    let prefix = temporary_test_directory("roundmcdev-prefix-ready");
    std::fs::create_dir_all(&prefix)?;

    assert!(!roundmcdev_prefix_is_ready(&prefix));

    std::fs::create_dir_all(prefix.join("drive_c/windows/system32"))?;
    std::fs::write(prefix.join("system.reg"), b"WINE REGISTRY Version 2\n")?;
    std::fs::write(prefix.join("user.reg"), b"WINE REGISTRY Version 2\n")?;

    assert!(roundmcdev_prefix_is_ready(&prefix));

    std::fs::remove_dir_all(prefix)?;
    Ok(())
}

#[test]
fn roundmcdev_prefix_rejects_invalid_wine_registry() -> Result<(), Box<dyn std::error::Error>> {
    let prefix = temporary_test_directory("roundmcdev-prefix-invalid-registry");
    std::fs::create_dir_all(prefix.join("drive_c/windows/system32"))?;
    std::fs::write(prefix.join("system.reg"), b"not a Wine registry")?;
    std::fs::write(prefix.join("user.reg"), b"WINE REGISTRY Version 2\n")?;

    assert!(!roundmcdev_prefix_is_ready(&prefix));

    std::fs::remove_dir_all(prefix)?;
    Ok(())
}

#[tokio::test]
async fn game_input_requires_native_files_and_registry() -> Result<(), Box<dyn std::error::Error>> {
    let prefix = temporary_test_directory("game-input");
    let native_directory = prefix.join("pfx/drive_c/Program Files/Microsoft GameInput/x64");
    std::fs::create_dir_all(&native_directory)?;
    std::fs::write(
        native_directory.join("GameInputRedist.dll"),
        b"native game input",
    )?;
    std::fs::write(
        native_directory.join("GameInputRedistService.exe"),
        b"native game input service",
    )?;
    std::fs::write(prefix.join("pfx/system.reg"), b"WINE REGISTRY Version 2\n")?;

    assert!(!proton_game_input_is_ready(&prefix).await?);

    std::fs::write(
        prefix.join("pfx/system.reg"),
        b"WINE REGISTRY Version 2\nGameInput Redist Service\n",
    )?;
    assert!(proton_game_input_is_ready(&prefix).await?);

    std::fs::remove_dir_all(prefix)?;
    Ok(())
}

#[test]
fn roundmcdev_game_patch_uses_bloader_native_manifest() -> Result<(), Box<dyn std::error::Error>> {
    let game_directory = temporary_test_directory("roundmcdev-native-mod");
    let source_dll = game_directory.join("source-mcpatcher_core.dll");
    std::fs::create_dir_all(&game_directory)?;
    std::fs::write(&source_dll, b"patch")?;

    install_roundmcdev_bloader_mod(&game_directory, &source_dll, "Release10-32")?;

    let manifest_path = game_directory.join("mods/roundmcdev-game-patch/manifest.json");
    let manifest: serde_json::Value = serde_json::from_slice(&std::fs::read(manifest_path)?)?;
    assert_eq!(manifest["entry"], "mcpatcher_core.dll");
    assert_eq!(manifest["type"], "native");
    assert_eq!(manifest["version"], "Release10-32");
    assert_eq!(manifest["required"], true);
    assert_eq!(manifest["notify_success"], false);
    assert_eq!(
        std::fs::read(game_directory.join("mods/roundmcdev-game-patch/mcpatcher_core.dll"))?,
        b"patch"
    );

    std::fs::remove_dir_all(game_directory)?;
    Ok(())
}

#[test]
fn roundmcdev_game_patch_removes_legacy_preload_copy() -> Result<(), Box<dyn std::error::Error>> {
    let game_directory = temporary_test_directory("roundmcdev-legacy-preload");
    let legacy_path = game_directory.join("preload/mcpatcher_core.dll");
    std::fs::create_dir_all(
        legacy_path
            .parent()
            .ok_or("legacy preload path should have a parent")?,
    )?;
    std::fs::write(&legacy_path, b"old patch version")?;

    remove_legacy_roundmcdev_preload(&game_directory)?;

    assert!(!legacy_path.exists());
    std::fs::remove_dir_all(game_directory)?;
    Ok(())
}

#[test]
fn bloader_0_2_11_without_console_blocks_recursive_capture()
-> Result<(), Box<dyn std::error::Error>> {
    let game_directory = temporary_test_directory("bloader-stdio-workaround");
    std::fs::create_dir_all(&game_directory)?;
    std::fs::write(
        game_directory.join("config.json"),
        br#"{"enable_debug_console":false,"default_locale":"zh_CN"}"#,
    )?;

    assert!(configure_stdout_capture_blocker(
        &game_directory,
        "0.2.11.0"
    )?);

    let config: serde_json::Value =
        serde_json::from_slice(&std::fs::read(game_directory.join("config.json"))?)?;
    assert_eq!(config["enable_debug_console"], false);
    assert_eq!(config["default_locale"], "zh_CN");
    let capture_path = game_directory
        .join(BLOADER_PROCESS_CAPTURE_DIRECTORY)
        .join(BLOADER_PROCESS_STDOUT_CAPTURE_NAME);
    assert!(capture_path.is_dir());
    assert!(
        capture_path
            .join(BLOADER_PROCESS_CAPTURE_BLOCKER_MARKER)
            .is_file()
    );

    std::fs::remove_dir_all(game_directory)?;
    Ok(())
}

#[test]
fn bloader_0_2_11_restores_debug_console_after_legacy_workaround()
-> Result<(), Box<dyn std::error::Error>> {
    let game_directory = temporary_test_directory("bloader-stdio-restore");
    std::fs::create_dir_all(&game_directory)?;
    std::fs::write(
        game_directory.join("config.json"),
        format!(
            r#"{{"enable_debug_console":true,"{BLOADER_LEGACY_STDIO_WORKAROUND_KEY}":true,"{BLOADER_LEGACY_ORIGINAL_DEBUG_CONSOLE_KEY}":false}}"#
        ),
    )?;

    assert!(configure_stdout_capture_blocker(
        &game_directory,
        "0.2.11.0"
    )?);

    let config: serde_json::Value =
        serde_json::from_slice(&std::fs::read(game_directory.join("config.json"))?)?;
    assert_eq!(config["enable_debug_console"], false);
    assert!(config.get(BLOADER_LEGACY_STDIO_WORKAROUND_KEY).is_none());
    assert!(
        config
            .get(BLOADER_LEGACY_ORIGINAL_DEBUG_CONSOLE_KEY)
            .is_none()
    );

    std::fs::remove_dir_all(game_directory)?;
    Ok(())
}

#[test]
fn bloader_0_2_11_with_console_keeps_native_capture_enabled()
-> Result<(), Box<dyn std::error::Error>> {
    let game_directory = temporary_test_directory("bloader-stdio-console");
    std::fs::create_dir_all(&game_directory)?;
    std::fs::write(
        game_directory.join("config.json"),
        br#"{"enable_debug_console":true}"#,
    )?;

    assert!(!configure_stdout_capture_blocker(
        &game_directory,
        "0.2.11.0"
    )?);
    let capture_path = game_directory
        .join(BLOADER_PROCESS_CAPTURE_DIRECTORY)
        .join(BLOADER_PROCESS_STDOUT_CAPTURE_NAME);
    assert!(!capture_path.exists());

    std::fs::remove_dir_all(game_directory)?;
    Ok(())
}

#[test]
fn fixed_bloader_removes_linux_process_capture_blocker() -> Result<(), Box<dyn std::error::Error>> {
    let game_directory = temporary_test_directory("bloader-stdio-fixed");
    std::fs::create_dir_all(&game_directory)?;
    std::fs::write(
        game_directory.join("config.json"),
        br#"{"enable_debug_console":false}"#,
    )?;
    assert!(configure_stdout_capture_blocker(
        &game_directory,
        "0.2.11.0"
    )?);

    assert!(!configure_stdout_capture_blocker(
        &game_directory,
        "0.2.12.0"
    )?);
    let capture_path = game_directory
        .join(BLOADER_PROCESS_CAPTURE_DIRECTORY)
        .join(BLOADER_PROCESS_STDOUT_CAPTURE_NAME);
    assert!(!capture_path.exists());

    std::fs::remove_dir_all(game_directory)?;
    Ok(())
}

#[test]
fn detects_roundmcdev_winegdk_prerequisites_in_prefix_registry()
-> Result<(), Box<dyn std::error::Error>> {
    let prefix = temporary_test_directory("winegdk-prereqs");
    std::fs::create_dir_all(&prefix)?;
    std::fs::write(
        prefix.join("system.reg"),
        r#"[Software\\Microsoft\\Windows NT\\CurrentVersion\\OEM] 1
"ConsoleMode"=dword:00000008

[Software\\Microsoft\\WindowsRuntime\\ActivatableClassId\\Microsoft.Windows.Storage.Pickers.FileOpenPicker] 1
"DllPath"="C:\\windows\\system32\\windows.storage.dll"

[Software\\Microsoft\\Windows\\CurrentVersion\\Internet Settings\\WinHttp] 1
"DefaultSecureProtocols"=dword:00000a00

[Software\\Microsoft\\SchannelTLS\\Protocols\\TLS 1.3\\Client] 1
"DisabledByDefault"=dword:00000001
"#,
    )?;
    std::fs::write(
        prefix.join("user.reg"),
        r#"[Environment] 1
"MICROSOFT_WINDOWSAPPRUNTIME_BOOTSTRAP_INITIALIZE_SHOWUI"="0"
"MICROSOFT_WINDOWSAPPRUNTIME_BOOTSTRAP_INITIALIZE_FAILFAST"="0"
"MICROSOFT_WINDOWSAPPRUNTIME_DEPLOYMENT_INITIALIZE_ONERRORSHOWUI"="0"
"#,
    )?;
    assert!(winegdk_prerequisites_present(&prefix));

    std::fs::write(
        prefix.join("system.reg"),
        r#"[Software\\Microsoft\\SchannelTLS\\Protocols\\TLS 1.3\\Client] 1
"DisabledByDefault"=dword:00000000
"#,
    )?;
    assert!(!winegdk_prerequisites_present(&prefix));
    std::fs::remove_dir_all(prefix)?;
    Ok(())
}
