//! Prefer labels shipped by the selected game, never another installation's resource pack.
use std::{
    collections::HashMap,
    fs::{self, File},
    io::Read,
    path::Path,
};
const TERM_KEYS: &[(&str, &str)] = &[
    ("gfx_vsync", "options.vsync"),
    ("gfx_fullscreen", "options.fullscreen"),
    ("gfx_gamma", "options.gamma"),
    ("gfx_field_of_view", "options.fov"),
    ("gfx_field_of_view_toggle", "options.fov.toggle"),
    ("gfx_max_framerate", "options.framerateLimit"),
    ("gfx_viewbobbing", "options.viewBobbing"),
    ("gfx_damagebobbing", "options.damageBobbing"),
    ("gfx_msaa", "options.msaa"),
    ("gfx_transparentleaves", "options.transparentleaves"),
    ("gfx_smoothlighting", "options.smooth_lighting"),
    ("gfx_fancyskies", "options.fancyskies"),
    ("gfx_toggleclouds", "options.renderClouds"),
    ("graphics_mode", "options.graphicsMode"),
    ("graphics_mode.0", "options.graphicsMode.simple"),
    ("graphics_mode.1", "options.graphicsMode.fancy"),
    ("graphics_mode.2", "options.graphicsMode.deferred"),
    ("graphics_mode.3", "options.graphicsMode.rayTraced"),
    (
        "graphics_quality_preset_mode",
        "options.graphicsQualityPresetMode",
    ),
    ("shadow_quality", "options.shadowQuality"),
    ("block_light_quality", "options.blockLightQuality"),
    ("volumetric_fog_quality", "options.volumetricFogQuality"),
    ("reflections_quality", "options.reflectionsQuality"),
    ("cloud_quality", "options.cloudQuality"),
    ("upscaling_percentage", "options.upscalingPercentage"),
    ("upscaling_mode", "options.upscalingMode"),
    (
        "hide_own_gameplay_subtitles",
        "options.hideOwnGameplaySubtitles",
    ),
    (
        "hide_ambient_gameplay_subtitles",
        "options.hideAmbientGameplaySubtitles",
    ),
    ("screen_animations", "options.screenAnimations"),
    ("camera_shake", "options.screenShake"),
    ("glint_strength", "options.glintStrength"),
    ("glint_speed", "options.glintSpeed"),
    ("gfx_ui_profile", "options.uiprofile"),
    ("gfx_hidehud", "options.hidehud"),
    ("gfx_hidehand", "options.hidehand"),
    ("gfx_hidepaperdoll", "options.hidepaperdoll"),
    ("gfx_interface_opacity", "options.hudOpacity"),
    (
        "gfx_chat_background_opacity",
        "options.chatBackgroundOpacity",
    ),
    ("gfx_guiscale_offset", "options.guiScale.optionName"),
    ("game_language", "options.language"),
    (
        "enable_gameplay_subtitles",
        "options.enableGameplaySubtitles",
    ),
    ("ctrl_sensitivity", "options.sensitivity"),
    ("ctrl_sensitivity2_mouse", "options.sensitivity.Mouse.name"),
    ("ctrl_autojump", "options.autojump"),
    ("ctrl_fullkeyboardgameplay", "options.fullKeyboardGameplay"),
    ("audio_main", "soundCategory.main"),
    ("audio_sound", "soundCategory.sound"),
    ("audio_music", "soundCategory.music"),
    ("audio_ambient", "soundCategory.ambient"),
    ("audio_block", "soundCategory.block"),
    ("audio_hostile", "soundCategory.hostile"),
    ("audio_neutral", "soundCategory.neutral"),
    ("audio_record", "soundCategory.record"),
    ("audio_player", "soundCategory.player"),
    ("audio_weather", "soundCategory.weather"),
    ("audio_texttospeech", "soundCategory.texttospeech"),
];
#[derive(Default)]
pub(crate) struct Vocabulary {
    pub labels: HashMap<&'static str, String>,
    pub languages: Vec<String>,
}
fn bounded(path: &Path, max: u64) -> Option<String> {
    let m = fs::symlink_metadata(path).ok()?;
    if !m.is_file() || m.len() > max {
        return None;
    }
    let mut out = String::new();
    File::open(path)
        .ok()?
        .take(max + 1)
        .read_to_string(&mut out)
        .ok()?;
    (out.len() as u64 <= max).then_some(out)
}
pub(crate) fn load(instance: &Path, locale: &str) -> Vocabulary {
    let mut v = Vocabulary::default();
    for base in [
        "data/resource_packs/vanilla/texts",
        "resource_packs/vanilla/texts",
    ] {
        let dir = instance.join(base);
        let lang = locale.replace('-', "_");
        if !lang.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
            return v;
        }
        if let Some(s) = bounded(&dir.join("languages.json"), 128 * 1024)
            && let Ok(xs) = serde_json::from_str::<Vec<String>>(&s)
        {
            v.languages = xs
                .into_iter()
                .filter(|x| super::schema::Kind::Lang.valid(x) && !x.is_empty())
                .take(256)
                .collect();
        }
        if let Some(text) = bounded(&dir.join(format!("{lang}.lang")), 4 * 1024 * 1024) {
            let reverse: HashMap<_, _> = TERM_KEYS
                .iter()
                .map(|&(field, term)| (term, field))
                .collect();
            for l in text.lines() {
                if let Some((key, value)) = l.split_once('=')
                    && let Some(&field) = reverse.get(key)
                {
                    let val = value.split("##").next().unwrap_or("").trim();
                    if !val.is_empty() && val.len() < 256 {
                        v.labels.insert(field, val.to_owned());
                    }
                }
            }
            break;
        }
    }
    v
}
