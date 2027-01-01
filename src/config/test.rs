use super::settings::{
    merge_json_values, normalize_gpu_adapter_name, normalize_renderer_backend, normalize_theme_mode,
};
use serde_json::json;

fn clear_cache_for_test() -> std::sync::MutexGuard<'static, ()> {
    super::storage::clear_cache_for_test()
}
#[test]
fn missing_glass_effect_enabled_defaults_to_true() {
    let config: super::settings::Config = toml::from_str(
        r##"
        agreement_accepted = false

        [custom_style]
        theme_color = "#a0d9b6"
        background_option = "default"
        local_image_path = ""
        network_image_url = ""
        show_launch_animation = true

        [launcher]
        debug = false
        language = "auto"
        custom_appx_api = "https://data.mcappx.com/v2/bedrock.json"
        auto_check_updates = true
        check_on_start = false
        update_check_interval_minutes = 60

        [launcher.download]
        multi_thread = false
        max_threads = 8
        auto_thread_count = true

        [launcher.download.proxy]
        proxy_type = "none"
        http_proxy_url = ""
        socks_proxy_url = ""

        [game]
        launcher_visibility = "keep"
        keep_downloaded_game_package = false
        modify_appx_manifest = true
        uwp_minimize_fix = true
        "##,
    )
    .expect("legacy config should deserialize");

    assert!(config.custom_style.glass_effect_enabled);
    // A missing persisted preference follows the system default; explicitly
    // malformed theme strings still use the existing normalization fallback.
    assert_eq!(config.custom_style.theme_mode, super::defaults::default_theme_mode());
    assert_eq!(
        config.launcher.gpu_adapter_name,
        super::settings::default_gpu_adapter_name()
    );
    assert!(config.launcher.error_report_sentry_enabled);
    assert_eq!(
        config.launcher.error_report_sentry_dsn,
        super::settings::default_error_report_sentry_dsn()
    );
    assert_eq!(config.launcher.log_management.retention_days, 7);
    assert_eq!(
        config.launcher.download.github.source,
        super::settings::GithubSource::Auto
    );
    assert!(config.launcher.download.github.custom_mirror.is_empty());
}

#[test]
fn legacy_online_settings_are_discarded() {
    let mut old = toml::to_string(&super::settings::default_config()).unwrap();
    old.push_str("\n[online]\nbootstrap_peers = 'old.example'\nplayer_name = 'legacy'\ngame_ports = '7551'\ndisable_p2p = true\n");
    let config: super::settings::Config = toml::from_str(&old).unwrap();
    assert!(!toml::to_string(&config).unwrap().contains("[online]"));
}

#[test]
fn gpui_trace_is_disabled_by_default_and_compatible_with_legacy_settings() {
    let mut config = super::settings::default_config();
    assert!(!config.launcher.gpui_trace);
    assert!(!config.launcher.debug);

    // This setting is opt-in even when the old file lacks its key.
    let serialized = toml::to_string(&config).expect("default settings must serialize");
    let legacy = serialized.replace("gpui_trace = false\n", "");
    let restored_legacy: super::settings::Config =
        toml::from_str(&legacy).expect("existing settings must still deserialize");
    assert!(!restored_legacy.launcher.gpui_trace);

    // Enabling rendering diagnostics does not turn on the debug window.
    config.launcher.gpui_trace = true;
    let saved = toml::to_string(&config).expect("trace setting must serialize");
    assert!(saved.contains("gpui_trace = true"));
    let restored: super::settings::Config =
        toml::from_str(&saved).expect("trace setting must deserialize");
    assert!(restored.launcher.gpui_trace);
    assert!(!restored.launcher.debug);
}

#[test]
fn login_and_bedrock_auth_are_independent_config_sections() {
    let mut config = super::settings::default_config();
    config.login.provider = super::settings::LoginProvider::BedrockAuth;
    config.bedrock_auth.device_id = "{123e4567-e89b-12d3-a456-426614174000}".to_string();

    let content = toml::to_string(&config).expect("config should serialize");
    assert!(content.contains("[login]"));
    assert!(content.contains("provider = \"bedrock-auth\""));
    assert!(content.contains("[bedrock_auth]"));
    assert!(content.contains("device_id = \"{123e4567-e89b-12d3-a456-426614174000}\""));

    let restored: super::settings::Config = toml::from_str(&content).expect("config should parse");
    assert_eq!(
        restored.login.provider,
        super::settings::LoginProvider::BedrockAuth
    );
    assert_eq!(
        restored.bedrock_auth.device_id,
        config.bedrock_auth.device_id
    );
}

#[cfg(target_os = "linux")]
#[test]
fn default_proton_gdk_source_supports_game_login() {
    assert_eq!(
        super::settings::default_config().launcher.proton_gdk_source,
        "roundmcdev"
    );
}

#[test]
fn missing_log_management_uses_seven_day_retention() {
    let config: super::settings::LogManagementConfig =
        toml::from_str("").expect("log management defaults should deserialize");

    assert_eq!(config.retention_days, 7);
}

#[test]
fn obsolete_music_section_triggers_config_cleanup() {
    assert!(super::storage::has_obsolete_music_section(
        "config_version = 1\n\n  [music]  \nvolume = 0.5\n"
    ));
    assert!(!super::storage::has_obsolete_music_section(
        "# [music]\n[plugin.music]\nenabled = true\n"
    ));
}

#[test]
fn config_roundtrip_drops_obsolete_music_settings() {
    let mut content = toml::to_string(&super::settings::default_config())
        .expect("default config should serialize");
    content.push_str(
        "\n[music]\nauto_play_on_startup = true\nvolume = 0.5\nmuted = false\nplayback_mode = \"repeat\"\nlast_track_path = \"old.mp3\"\n",
    );

    let config: super::settings::Config =
        toml::from_str(&content).expect("legacy music settings should be ignored while loading");
    let rewritten = toml::to_string(&config).expect("migrated config should serialize");

    assert!(!rewritten.contains("[music]"));
    assert!(!rewritten.contains("last_track_path"));
}

#[test]
fn log_management_migration_clamps_unsafe_values() {
    let mut config = super::settings::default_config();
    config.launcher.log_management.retention_days = 0;
    config.launcher.log_management.active_file_size_mb = u32::MAX;
    config.launcher.log_management.max_archive_files = 0;
    config.launcher.log_management.max_total_size_mb = 1;
    config.launcher.log_management.compression_level = 99;

    let migrated = super::storage::normalize_log_management(&mut config, true);

    assert!(migrated);
    assert_eq!(config.launcher.log_management.retention_days, 1);
    assert_eq!(config.launcher.log_management.active_file_size_mb, 512);
    assert_eq!(config.launcher.log_management.max_archive_files, 1);
    assert_eq!(config.launcher.log_management.max_total_size_mb, 16);
    assert_eq!(config.launcher.log_management.compression_level, 9);
}

#[test]
fn merge_json_values_preserves_existing_nested_fields() {
    let mut current = json!({
        "launcher": {
            "debug": false,
            "download": {
                "max_threads": 8,
                "proxy": {
                    "proxy_type": "none",
                    "http_proxy_url": ""
                }
            }
        },
        "game": {
            "keep_downloaded_game_package": false
        }
    });
    let overlay = json!({
        "launcher": {
            "download": {
                "proxy": {
                    "proxy_type": "system"
                }
            }
        }
    });

    merge_json_values(&mut current, overlay);

    assert_eq!(current["launcher"]["debug"], false);
    assert_eq!(current["launcher"]["download"]["max_threads"], 8);
    assert_eq!(
        current["launcher"]["download"]["proxy"]["proxy_type"],
        "system"
    );
    assert_eq!(
        current["launcher"]["download"]["proxy"]["http_proxy_url"],
        ""
    );
    assert_eq!(current["game"]["keep_downloaded_game_package"], false);
}

#[test]
fn merge_json_values_inserts_new_fields() {
    let mut current = json!({
        "launcher": {
            "debug": false
        }
    });
    let overlay = json!({
        "custom_style": {
            "theme_color": "#a0d9b6"
        }
    });

    merge_json_values(&mut current, overlay);

    assert_eq!(current["launcher"]["debug"], false);
    assert_eq!(current["custom_style"]["theme_color"], "#a0d9b6");
}

#[test]
fn renderer_backend_normalization_preserves_dx11_on_windows() {
    #[cfg(target_os = "windows")]
    {
        assert_eq!(normalize_renderer_backend("dx11"), "dx11");
        assert_eq!(normalize_renderer_backend("directx11"), "dx11");
        assert_eq!(normalize_renderer_backend("nova-dx11"), "dx11");
    }
    #[cfg(not(target_os = "windows"))]
    {
        assert_eq!(normalize_renderer_backend("dx11"), "auto");
        assert_eq!(normalize_renderer_backend("directx11"), "auto");
    }
    assert_eq!(normalize_renderer_backend("vulkan"), "vulkan");
    assert_eq!(normalize_renderer_backend("nova-vulkan"), "vulkan");
    assert_eq!(
        normalize_renderer_backend("nova-dx12"),
        if cfg!(target_os = "linux") {
            "auto"
        } else {
            "dx12"
        }
    );
}

#[test]
fn gpu_adapter_name_normalization_keeps_real_device_names() {
    assert_eq!(normalize_gpu_adapter_name(""), "auto");
    assert_eq!(normalize_gpu_adapter_name(" auto "), "auto");
    assert_eq!(normalize_gpu_adapter_name("low-power"), "auto");
    assert_eq!(
        normalize_gpu_adapter_name(" NVIDIA GeForce RTX 4060 "),
        "NVIDIA GeForce RTX 4060"
    );
}

#[test]
fn theme_mode_normalization_defaults_to_light() {
    assert_eq!(normalize_theme_mode("dark"), "dark");
    assert_eq!(normalize_theme_mode("DARK"), "dark");
    assert_eq!(normalize_theme_mode("light"), "light");
    assert_eq!(normalize_theme_mode(""), "light");
    assert_eq!(normalize_theme_mode("system"), "system");
}

#[test]
fn resolved_error_report_sentry_dsn_uses_default_when_enabled() {
    let mut launcher = super::settings::default_config().launcher;
    launcher.error_report_sentry_dsn.clear();

    assert_eq!(
        super::settings::resolved_error_report_sentry_dsn(&launcher).as_deref(),
        Some(super::settings::DEFAULT_ERROR_REPORT_SENTRY_DSN)
    );
}

#[test]
fn resolved_error_report_sentry_dsn_is_none_when_disabled() {
    let mut launcher = super::settings::default_config().launcher;
    launcher.error_report_sentry_enabled = false;

    assert_eq!(
        super::settings::resolved_error_report_sentry_dsn(&launcher),
        None
    );
}

#[test]
fn error_report_sentry_auto_requires_enabled_reporting() {
    let mut launcher = super::settings::default_config().launcher;
    launcher.error_report_sentry_auto = true;
    assert!(super::settings::error_report_sentry_auto_enabled(&launcher));

    launcher.error_report_sentry_enabled = false;
    assert!(!super::settings::error_report_sentry_auto_enabled(
        &launcher
    ));
}

#[test]
fn legacy_check_on_start_migrates_to_auto_check_updates() {
    let mut config = super::settings::default_config();
    config.launcher.auto_check_updates = true;
    config.launcher.check_on_start = false;

    let migrated = super::storage::normalize_update_check_settings(&mut config, false, true);

    assert!(migrated);
    assert!(!config.launcher.auto_check_updates);
    assert!(!config.launcher.check_on_start);
}

#[test]
fn legacy_default_appx_api_migrates_to_accelerated_mirror() {
    let mut config = super::settings::default_config();
    config.launcher.custom_appx_api = super::settings::RETIRED_DEFAULT_APPX_API.to_string();

    assert!(super::storage::normalize_appx_api(&mut config));
    assert_eq!(
        config.launcher.custom_appx_api,
        super::settings::DEFAULT_APPX_API
    );
}

#[test]
fn incorrect_mirror_appx_api_migrates_to_mcappx_endpoint() {
    let mut config = super::settings::default_config();
    config.launcher.custom_appx_api = super::settings::INCORRECT_MIRROR_APPX_API.to_string();

    assert!(super::storage::normalize_appx_api(&mut config));
    assert_eq!(
        config.launcher.custom_appx_api,
        super::settings::DEFAULT_APPX_API
    );
}

#[test]
fn custom_appx_api_is_preserved_during_migration() {
    let mut config = super::settings::default_config();
    config.launcher.custom_appx_api = "https://example.invalid/versions.json".to_string();

    assert!(!super::storage::normalize_appx_api(&mut config));
    assert_eq!(
        config.launcher.custom_appx_api,
        "https://example.invalid/versions.json"
    );
}

#[test]
fn auto_check_updates_is_authoritative_when_both_fields_exist() {
    let mut config = super::settings::default_config();
    config.launcher.auto_check_updates = false;
    config.launcher.check_on_start = true;

    let migrated = super::storage::normalize_update_check_settings(&mut config, true, true);

    assert!(migrated);
    assert!(!config.launcher.auto_check_updates);
    assert!(!config.launcher.check_on_start);
}

#[test]
fn bloader_auto_update_defaults_on_and_preserves_explicit_choice() {
    assert!(super::settings::Launcher::default().bloader_auto_update);
    let mut config = super::settings::default_config();
    assert!(config.launcher.bloader_auto_update);
    let saved = toml::to_string(&config).unwrap();
    let legacy = saved.replace("bloader_auto_update = true\n", "");
    assert_ne!(saved, legacy);
    let loaded: super::settings::Config = toml::from_str(&legacy).unwrap();
    assert!(loaded.launcher.bloader_auto_update);
    for enabled in [false, true] {
        config.launcher.bloader_auto_update = enabled;
        let saved = toml::to_string(&config).unwrap();
        let loaded: super::settings::Config = toml::from_str(&saved).unwrap();
        assert_eq!(loaded.launcher.bloader_auto_update, enabled);
    }
}

#[test]
fn read_config_requires_startup_initialized_cache() {
    let _guard = clear_cache_for_test();

    let error = super::settings::read().expect_err("read should require cache init");

    assert!(error.to_string().contains("not initialized"));
    let error = super::settings::read_bloader_auto_update().expect_err("read should require cache init");
    assert!(error.to_string().contains("not initialized"));
    drop(_guard);
    let error = super::settings::persist_bloader_auto_update(false).expect_err("save should require cache init");
    assert!(error.to_string().contains("not initialized"));
}

#[test]
fn update_config_requires_startup_initialized_cache() {
    let guard = clear_cache_for_test();
    drop(guard);

    let error = super::settings::update(|config| {
        config.launcher.debug = true;
    })
    .expect_err("update should require cache init");

    assert!(error.to_string().contains("not initialized"));
}

#[test]
fn telemetry_requires_an_explicit_opt_in_and_preserves_saved_choices() {
    let mut config = super::settings::default_config();
    let saved = toml::to_string(&config).unwrap();
    let legacy = saved.replace("stats_upload = false\n", "");
    assert_ne!(saved, legacy);
    let legacy: super::settings::Config = toml::from_str(&legacy).unwrap();
    assert!(!legacy.launcher.stats_upload);
    for enabled in [false, true] {
        config.launcher.stats_upload = enabled;
        let saved = toml::to_string(&config).unwrap();
        let loaded: super::settings::Config = toml::from_str(&saved).unwrap();
        assert_eq!(loaded.launcher.stats_upload, enabled);
    }
}

#[test]
fn telemetry_defaults_and_resolvers() {
    let launcher = super::settings::default_config().launcher;
    assert!(!launcher.stats_upload);
    assert_eq!(
        launcher.telemetry_endpoint,
        super::settings::DEFAULT_TELEMETRY_ENDPOINT
    );
    assert_eq!(
        launcher.telemetry_key,
        super::settings::DEFAULT_TELEMETRY_KEY
    );
    assert_eq!(
        super::settings::resolved_telemetry_endpoint(&launcher),
        super::settings::DEFAULT_TELEMETRY_ENDPOINT
    );
    assert_eq!(
        super::settings::resolved_telemetry_key(&launcher),
        super::settings::DEFAULT_TELEMETRY_KEY
    );

    let mut custom_launcher = launcher;
    custom_launcher.telemetry_endpoint = "https://custom.telemetry.com".to_string();
    custom_launcher.telemetry_key = "custom_key_123".to_string();
    assert_eq!(
        super::settings::resolved_telemetry_endpoint(&custom_launcher),
        "https://custom.telemetry.com"
    );
    assert_eq!(
        super::settings::resolved_telemetry_key(&custom_launcher),
        "custom_key_123"
    );
}

#[test]
fn curseforge_source_migrates_legacy_default_and_preserves_pins() {
    use super::settings::{CurseForgeSource, DownloadConfig};
    let config = super::settings::default_config();
    assert_eq!(config.launcher.download.curseforge_api_source, CurseForgeSource::Auto);
    let saved = toml::to_string(&config.launcher.download).unwrap();
    assert!(saved.contains("curseforge_api_source = \"auto\""));
    for (raw, expected) in [
        ("mirror", CurseForgeSource::Auto),
        ("", CurseForgeSource::Auto),
        ("auto", CurseForgeSource::Auto),
        ("official", CurseForgeSource::Official),
        ("mirror_only", CurseForgeSource::MirrorOnly),
        (" CUSTOM ", CurseForgeSource::Custom),
    ] {
        let legacy = saved.replace("curseforge_api_source = \"auto\"", &format!("curseforge_api_source = \"{raw}\""));
        let restored: DownloadConfig = toml::from_str(&legacy).unwrap();
        assert_eq!(restored.curseforge_api_source, expected);
    }
    let missing = saved.replace("curseforge_api_source = \"auto\"", "");
    assert_eq!(toml::from_str::<DownloadConfig>(&missing).unwrap().curseforge_api_source, CurseForgeSource::Auto);
}

#[test]
fn api_credentials_roundtrip_without_debug_exposure() {
    let mut config = super::settings::default_config();
    assert!(config.launcher.download.github.api_token.is_empty());
    assert!(config.launcher.download.curseforge_api_key.is_empty());
    config.launcher.download.github.api_token = "github-private-test-token".into();
    config.launcher.download.curseforge_api_key = "curseforge-private-test-key".into();
    config.launcher.frame_rate_mode = "vsync".into();
    let saved = toml::to_string(&config).expect("API credentials must serialize");
    let restored: super::settings::Config = toml::from_str(&saved).expect("settings parse");
    assert_eq!(
        restored.launcher.download.github.api_token,
        "github-private-test-token"
    );
    assert_eq!(
        restored.launcher.download.curseforge_api_key,
        "curseforge-private-test-key"
    );
    assert_eq!(restored.launcher.frame_rate_mode, "vsync");

    let rendered = format!("{:?}", restored.launcher.download);
    assert!(!rendered.contains("github-private-test-token"));
    assert!(!rendered.contains("curseforge-private-test-key"));
    assert!(rendered.contains("api_token_configured"));

    // Old TOML without either credential must remain valid.
    let legacy = saved
        .replace("api_token = \"github-private-test-token\"\n", "")
        .replace("curseforge_api_key = \"curseforge-private-test-key\"\n", "");
    let old: super::settings::Config = toml::from_str(&legacy).unwrap();
    assert!(old.launcher.download.github.api_token.is_empty());
    assert!(old.launcher.download.curseforge_api_key.is_empty());
}

#[test]
fn chrome_material_disables_legacy_liquid_and_keeps_explicit_blur() {
    use super::settings::{Config, GlassMaterial};
    let mut cfg = super::defaults::default_config();
    cfg.custom_style.glass_effect_enabled = true;
    assert_eq!(cfg.custom_style.chrome_material(), GlassMaterial::Off);

    let base = toml::to_string(&cfg).unwrap();
    let legacy = base.replace(
        "[custom_style]\n",
        "[custom_style]\nglass_material = \"liquid\"\nliquid_tint_percent = 14\n",
    ).replace("[custom_style.chrome_blur]\n", "[custom_style.chrome_blur]\nliquid_px = 8\n");
    assert_ne!(legacy, base);
    let parsed: Config = toml::from_str(&legacy).unwrap();
    assert!(parsed.custom_style.glass_effect_enabled);
    assert_eq!(parsed.custom_style.glass_material, Some(GlassMaterial::Off));
    assert_eq!(parsed.custom_style.chrome_material(), GlassMaterial::Off);
    assert_eq!(parsed.custom_style.chrome_blur.standard_px, cfg.custom_style.chrome_blur.standard_px);
    assert_eq!(parsed.custom_style.background_blur, cfg.custom_style.background_blur);
    assert!(toml::to_string(&parsed).unwrap().contains("glass_material = \"off\""));

    cfg.custom_style.glass_material = Some(GlassMaterial::Blur);
    cfg.custom_style.chrome_blur.standard_px = 17;
    let parsed: Config = toml::from_str(&toml::to_string(&cfg).unwrap()).unwrap();
    assert_eq!(parsed.custom_style.chrome_material(), GlassMaterial::Blur);
    assert_eq!(parsed.custom_style.chrome_blur.standard_px, 17);
}

#[test]
fn background_opacity_is_optional_bounded_and_independent_of_blur() {
    use super::settings::{Config, clamp_background_opacity, default_background_opacity};

    let mut cfg = super::defaults::default_config();
    cfg.custom_style.background_blur = 7.5;
    cfg.custom_style.background_opacity = 0.0;
    let saved = toml::to_string(&cfg).unwrap();
    let restored: Config = toml::from_str(&saved).unwrap();
    assert_eq!(restored.custom_style.background_opacity, 0.0);
    assert_eq!(restored.custom_style.background_blur, 7.5);

    let legacy = saved
        .lines()
        .filter(|line| !line.starts_with("background_opacity ="))
        .collect::<Vec<_>>()
        .join("\n");
    let old: Config = toml::from_str(&legacy).unwrap();
    assert_eq!(old.custom_style.background_opacity, default_background_opacity());
    assert_eq!(old.custom_style.background_blur, 7.5);
    assert_eq!(clamp_background_opacity(-0.01), 0.0);
    assert_eq!(clamp_background_opacity(0.42), 0.42);
    assert_eq!(clamp_background_opacity(1.01), 1.0);
    for invalid in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        assert_eq!(clamp_background_opacity(invalid), default_background_opacity());
    }
}

#[test]
fn interface_on_first_run_upgrade_and_explicit_choices() {
    use super::settings::{AppStateConfig, Interface, default_config};
    assert_eq!(default_config().app_state.interface, Interface::Ui);
    let previous: AppStateConfig = toml::from_str(
        "agreement_accepted_version = 2\nonboarding_completed_version = 4"
    ).unwrap();
    assert_eq!(previous.interface, Interface::PendingUpgrade);
    assert!(previous.interface.is_old());
    for choice in [Interface::Ui, Interface::OldUi, Interface::PendingUpgrade] {
        let mut config = default_config();
        config.app_state.interface = choice;
        let encoded = toml::to_string(&config).unwrap();
        let decoded: super::settings::Config = toml::from_str(&encoded).unwrap();
        assert_eq!(decoded.app_state.interface, choice);
        assert_eq!(decoded.app_state.agreement_accepted_version, config.app_state.agreement_accepted_version);
    }
}
