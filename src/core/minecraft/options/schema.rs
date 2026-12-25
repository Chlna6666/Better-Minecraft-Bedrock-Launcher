//! Selected game options with independently documented meanings; never infer a bool from "0".
//! https://minecraft.wiki/w/Options.txt_(Bedrock_Edition)
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) struct Version(Option<[u32; 3]>);
impl Version {
    pub(crate) fn parse(s: &str) -> Self {
        let mut v = s.split('.').map(|n| n.parse::<u32>().ok());
        Self((|| {
            let a = v.next()??;
            let b = v.next()??;
            if a >= 26 {
                Some([1, a, b])
            } else {
                Some([a, b, v.next().flatten().unwrap_or(0)])
            }
        })())
    }
}
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    Flag,
    Unit,
    Calibration,
    Range(i32, i32),
    Int(i32, i32),
    Choice(&'static [&'static str]),
    Lang,
}
pub(crate) const AA: &[&str] = &["1", "2", "4", "8", "16"];
pub(crate) const UI: &[&str] = &["0", "1"];
impl Kind {
    pub(crate) fn valid(self, v: &str) -> bool {
        match self {
            Self::Flag => matches!(v, "0" | "1"),
            Self::Choice(items) => items.contains(&v),
            Self::Unit => v.parse::<f64>().is_ok_and(|n| (0.0..=1.0).contains(&n)),
            Self::Calibration => v.parse::<f64>().is_ok_and(|n| (0.25..=1.5).contains(&n)),
            Self::Range(a, b) => v
                .parse::<f64>()
                .is_ok_and(|n| (f64::from(a)..=f64::from(b)).contains(&n)),
            Self::Int(a, b) => v.parse::<i32>().is_ok_and(|n| (a..=b).contains(&n)),
            Self::Lang => {
                v.is_empty()
                    || v.split_once('_').is_some_and(|(a, b)| {
                        matches!(a.len(), 2 | 3)
                            && a.bytes().all(|c| c.is_ascii_lowercase())
                            && b.len() == 2
                            && b.bytes().all(|c| c.is_ascii_uppercase())
                    })
            }
        }
    }
}
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Group {
    Video,
    Interface,
    Audio,
    Input,
}
pub(crate) struct Field {
    pub key: &'static str,
    pub group: Group,
    pub kind: Kind,
    pub min: [u32; 3],
}
impl Field {
    pub(crate) fn available(&self, v: Version) -> bool {
        self.min == [0, 0, 0] || v.0.is_some_and(|ver| ver >= self.min)
    }
}
use Group::*;
use Kind::*;
const THREE: &[&str] = &["0", "1", "2"];
const FOUR: &[&str] = &["0", "1", "2", "3"];
const FIVE: &[&str] = &["0", "1", "2", "3", "4"];
macro_rules! entry {
    ($key:literal, $group:expr, $kind:expr, $min:expr) => {
        Field {
            key: $key,
            group: $group,
            kind: $kind,
            min: $min,
        }
    };
}
pub(crate) static FIELDS: &[Field] = &[
    Field {
        key: "gfx_vsync",
        group: Video,
        kind: Flag,
        min: [1, 9, 0],
    },
    Field {
        key: "gfx_fullscreen",
        group: Video,
        kind: Flag,
        min: [0, 0, 0],
    },
    Field {
        key: "gfx_gamma",
        group: Video,
        kind: Unit,
        min: [0, 0, 0],
    },
    Field {
        key: "gfx_viewdistance",
        group: Video,
        kind: Int(80, 1536),
        min: [0, 0, 0],
    },
    Field {
        key: "gfx_renderdistance_new",
        group: Video,
        kind: Int(16, 1536),
        min: [0, 0, 0],
    },
    Field {
        key: "gfx_field_of_view",
        group: Video,
        kind: Range(30, 110),
        min: [0, 0, 0],
    },
    Field {
        key: "gfx_field_of_view_toggle",
        group: Video,
        kind: Flag,
        min: [0, 0, 0],
    },
    Field {
        key: "gfx_max_framerate",
        group: Video,
        kind: Int(0, 250),
        min: [0, 0, 0],
    },
    Field {
        key: "gfx_viewbobbing",
        group: Video,
        kind: Flag,
        min: [0, 0, 0],
    },
    Field {
        key: "gfx_damagebobbing",
        group: Video,
        kind: Unit,
        min: [1, 21, 130],
    },
    Field {
        key: "gfx_msaa",
        group: Video,
        kind: Choice(AA),
        min: [0, 0, 0],
    },
    Field {
        key: "gfx_transparentleaves",
        group: Video,
        kind: Flag,
        min: [0, 0, 0],
    },
    Field {
        key: "gfx_smoothlighting",
        group: Video,
        kind: Flag,
        min: [0, 0, 0],
    },
    Field {
        key: "gfx_fancyskies",
        group: Video,
        kind: Flag,
        min: [0, 0, 0],
    },
    Field {
        key: "gfx_toggleclouds",
        group: Video,
        kind: Flag,
        min: [0, 0, 0],
    },
    Field {
        key: "gfx_ui_profile",
        group: Interface,
        kind: Choice(UI),
        min: [0, 0, 0],
    },
    Field {
        key: "gfx_hidehud",
        group: Interface,
        kind: Flag,
        min: [0, 0, 0],
    },
    Field {
        key: "gfx_hidehand",
        group: Interface,
        kind: Flag,
        min: [0, 0, 0],
    },
    Field {
        key: "gfx_hidepaperdoll",
        group: Interface,
        kind: Flag,
        min: [0, 0, 0],
    },
    Field {
        key: "gfx_showautosaveicon",
        group: Interface,
        kind: Flag,
        min: [0, 0, 0],
    },
    Field {
        key: "gfx_interface_opacity",
        group: Interface,
        kind: Unit,
        min: [0, 0, 0],
    },
    Field {
        key: "gfx_chat_background_opacity",
        group: Interface,
        kind: Unit,
        min: [0, 0, 0],
    },
    Field {
        key: "gfx_guiscale_offset",
        group: Interface,
        kind: Int(-1, 2),
        min: [0, 0, 0],
    },
    Field {
        key: "gfx_guiscale",
        group: Interface,
        kind: Int(-1, 2),
        min: [0, 0, 0],
    },
    Field {
        key: "game_language",
        group: Interface,
        kind: Lang,
        min: [0, 0, 0],
    },
    Field {
        key: "enable_gameplay_subtitles",
        group: Interface,
        kind: Flag,
        min: [1, 26, 0],
    },
    Field {
        key: "audio_main",
        group: Audio,
        kind: Unit,
        min: [1, 16, 200],
    },
    Field {
        key: "audio_sound",
        group: Audio,
        kind: Unit,
        min: [0, 0, 0],
    },
    Field {
        key: "audio_music",
        group: Audio,
        kind: Unit,
        min: [0, 0, 0],
    },
    Field {
        key: "audio_ambient",
        group: Audio,
        kind: Unit,
        min: [1, 16, 200],
    },
    Field {
        key: "audio_block",
        group: Audio,
        kind: Unit,
        min: [1, 16, 200],
    },
    Field {
        key: "audio_hostile",
        group: Audio,
        kind: Unit,
        min: [1, 16, 200],
    },
    Field {
        key: "audio_neutral",
        group: Audio,
        kind: Unit,
        min: [1, 16, 200],
    },
    Field {
        key: "audio_record",
        group: Audio,
        kind: Unit,
        min: [1, 16, 200],
    },
    Field {
        key: "audio_player",
        group: Audio,
        kind: Unit,
        min: [1, 16, 200],
    },
    Field {
        key: "audio_weather",
        group: Audio,
        kind: Unit,
        min: [1, 16, 200],
    },
    Field {
        key: "audio_texttospeech",
        group: Audio,
        kind: Unit,
        min: [1, 16, 210],
    },
    Field {
        key: "ctrl_sensitivity",
        group: Input,
        kind: Unit,
        min: [0, 0, 0],
    },
    Field {
        key: "ctrl_sensitivity2_mouse",
        group: Input,
        kind: Unit,
        min: [0, 0, 0],
    },
    Field {
        key: "ctrl_sensitivity2_touch",
        group: Input,
        kind: Unit,
        min: [0, 0, 0],
    },
    Field {
        key: "ctrl_sensitivity2_gamepad",
        group: Input,
        kind: Unit,
        min: [0, 0, 0],
    },
    Field {
        key: "ctrl_invertmouse",
        group: Input,
        kind: Flag,
        min: [0, 0, 0],
    },
    Field {
        key: "ctrl_invertmouse_mouse",
        group: Input,
        kind: Flag,
        min: [0, 0, 0],
    },
    Field {
        key: "ctrl_invertmouse_gamepad",
        group: Input,
        kind: Flag,
        min: [0, 0, 0],
    },
    Field {
        key: "ctrl_autojump",
        group: Input,
        kind: Flag,
        min: [0, 0, 0],
    },
    Field {
        key: "ctrl_autojump_mouse",
        group: Input,
        kind: Flag,
        min: [0, 0, 0],
    },
    Field {
        key: "ctrl_autojump_gamepad",
        group: Input,
        kind: Flag,
        min: [0, 0, 0],
    },
    Field {
        key: "ctrl_autojump_touch",
        group: Input,
        kind: Flag,
        min: [0, 0, 0],
    },
    Field {
        key: "ctrl_islefthanded",
        group: Input,
        kind: Flag,
        min: [0, 0, 0],
    },
    Field {
        key: "ctrl_fullkeyboardgameplay",
        group: Input,
        kind: Flag,
        min: [0, 0, 0],
    },
    Field {
        key: "ctrl_swapjumpandsneak",
        group: Input,
        kind: Flag,
        min: [0, 0, 0],
    },
    entry!("graphics_api", Video, Choice(UI), [1, 21, 120]),
    entry!("graphics_mode", Video, Choice(FOUR), [1, 21, 80]),
    entry!("graphics_mode_switch", Video, Flag, [1, 21, 90]),
    entry!(
        "graphics_quality_preset_mode",
        Video,
        Choice(THREE),
        [1, 21, 60]
    ),
    entry!("shadow_quality", Video, Choice(FOUR), [1, 20, 30]),
    entry!("cloud_quality", Video, Choice(FOUR), [1, 21, 100]),
    entry!("block_light_quality", Video, Choice(FIVE), [1, 20, 30]),
    entry!("volumetric_fog_quality", Video, Choice(FIVE), [1, 20, 60]),
    entry!("reflections_quality", Video, Choice(FIVE), [1, 21, 20]),
    entry!("bloom_strength", Video, Unit, [1, 20, 30]),
    entry!("raytracing_viewdistance", Video, Int(0, 128), [1, 16, 200]),
    entry!("deferred_viewdistance", Video, Int(0, 128), [1, 20, 30]),
    entry!("gfx_texture_streaming", Video, Flag, [1, 26, 10]),
    entry!("enable_dithering_blocks", Video, Flag, [1, 21, 120]),
    entry!("enable_dithering_mobs", Video, Flag, [1, 21, 120]),
    entry!("gfx_bubble_particles", Video, Flag, [1, 5, 0]),
    entry!("camera_shake", Video, Flag, [1, 16, 100]),
    entry!("darkness_effect_modifier", Video, Unit, [0, 0, 0]),
    entry!("screen_distortion", Video, Unit, [1, 26, 40]),
    entry!("glint_strength", Video, Unit, [1, 19, 80]),
    entry!("glint_speed", Video, Unit, [1, 19, 80]),
    entry!("gfx_classic_box_selection", Video, Flag, [0, 0, 0]),
    entry!("gfx_ingame_player_names", Interface, Flag, [0, 0, 0]),
    entry!(
        "gfx_splitscreen_ingame_player_names",
        Interface,
        Flag,
        [0, 0, 0]
    ),
    entry!("gfx_hud_background_opacity", Interface, Unit, [1, 16, 0]),
    entry!(
        "gfx_actionbar_background_opacity",
        Interface,
        Unit,
        [1, 16, 0]
    ),
    entry!("gfx_safe_zone_x", Interface, Unit, [1, 2, 9]),
    entry!("gfx_safe_zone_y", Interface, Unit, [1, 2, 9]),
    entry!("gfx_safe_zone_all", Interface, Unit, [0, 0, 0]),
    entry!("screen_animations", Interface, Flag, [1, 2, 13]),
    entry!("panorama_scroll_speed", Interface, Unit, [1, 26, 30]),
    entry!("gameplay_tips_enabled", Interface, Flag, [1, 9, 0]),
    entry!("game_tips_animation_enabled", Interface, Flag, [0, 0, 0]),
    entry!("pause_feature_enabled", Interface, Flag, [1, 21, 60]),
    entry!("content_log_file", Interface, Flag, [1, 12, 0]),
    entry!("content_log_gui", Interface, Flag, [1, 12, 0]),
    entry!("content_log_gui_show_on_errors", Interface, Flag, [0, 0, 0]),
    entry!("content_log_gui_level", Interface, Choice(FIVE), [0, 0, 0]),
    entry!(
        "playScreenWorldLayoutMode",
        Interface,
        Choice(&["1", "2"]),
        [1, 20, 30]
    ),
    entry!("game_thirdperson", Video, Choice(THREE), [0, 7, 0]),
    entry!(
        "toast_notification_duration",
        Interface,
        Choice(THREE),
        [0, 0, 0]
    ),
    entry!("chat_message_duration", Interface, Choice(THREE), [0, 0, 0]),
    entry!("online_audio_enabled", Audio, Flag, [1, 26, 70]),
    entry!("hide_own_gameplay_subtitles", Audio, Flag, [1, 26, 20]),
    entry!("hide_ambient_gameplay_subtitles", Audio, Flag, [1, 26, 20]),
    entry!("chat_text_to_speech", Audio, Flag, [1, 0, 0]),
    entry!("ui_text_to_speech", Audio, Flag, [1, 11, 0]),
    entry!("monitor_platform_text_to_speech", Audio, Flag, [1, 13, 0]),
    entry!("ctrl_interactionModel", Input, Choice(THREE), [0, 11, 0]),
    entry!("ctrl_top_button_scale", Input, Choice(THREE), [1, 21, 130]),
    entry!("ctrl_staticJoystick", Input, Flag, [0, 0, 0]),
    entry!("ctrl_moveStickVisible", Input, Flag, [0, 0, 0]),
    entry!("ctrl_sprintonmovement", Input, Flag, [0, 0, 0]),
    entry!("ctrl_creativeDelayedBlockBreaking", Input, Flag, [0, 0, 0]),
    entry!("gfx_gamepad_cursor", Input, Flag, [0, 0, 0]),
    entry!("gfx_gamepad_cursor_sensitivity", Input, Unit, [1, 2, 10]),
    entry!("gfx_thumbstickopacity", Input, Unit, [0, 0, 0]),
    entry!("gfx_hotbarScale", Input, Unit, [0, 0, 0]),
    entry!("gfx_resizableui", Input, Flag, [0, 0, 0]),
    entry!("gfx_showActionButton", Input, Flag, [0, 0, 0]),
    entry!("gfx_showBlockSelectButton", Input, Flag, [0, 0, 0]),
    entry!(
        "gfx_showToggleCameraPerspectiveButton",
        Input,
        Flag,
        [1, 21, 70]
    ),
    entry!("ctrl_clear_hotbar", Input, Flag, [1, 17, 30]),
    entry!("ctrl_togglecrouch_mouse", Input, Flag, [0, 0, 0]),
    entry!("ctrl_togglecrouch_touch", Input, Flag, [0, 0, 0]),
    entry!("ctrl_togglecrouch_gamepad", Input, Flag, [0, 0, 0]),
    entry!(
        "ctrl_togglecrouch_gamepadandmouse",
        Input,
        Flag,
        [1, 26, 70]
    ),
    entry!(
        "ctrl_swap_gamepad_ab_buttons_mouse",
        Input,
        Flag,
        [1, 26, 70]
    ),
    entry!(
        "ctrl_swap_gamepad_ab_buttons_touch",
        Input,
        Flag,
        [1, 26, 70]
    ),
    entry!(
        "ctrl_swap_gamepad_ab_buttons_gamepad",
        Input,
        Flag,
        [1, 26, 70]
    ),
    entry!(
        "ctrl_swap_gamepad_ab_buttons_gamepadandmouse",
        Input,
        Flag,
        [1, 26, 70]
    ),
    entry!("ctrl_swap_gamepad_xy_mouse", Input, Flag, [1, 26, 70]),
    entry!("ctrl_swap_gamepad_xy_touch", Input, Flag, [1, 26, 70]),
    entry!("ctrl_swap_gamepad_xy_gamepad", Input, Flag, [1, 26, 70]),
    entry!(
        "ctrl_swap_gamepad_xy_gamepadandmouse",
        Input,
        Flag,
        [1, 26, 70]
    ),
    entry!("feedback_destroy_vibration_mouse", Input, Flag, [0, 0, 0]),
    entry!("feedback_destroy_vibration_touch", Input, Flag, [0, 0, 0]),
    entry!("feedback_destroy_vibration_gamepad", Input, Flag, [0, 0, 0]),
    entry!("feedback_split_vibration_mouse", Input, Flag, [0, 0, 0]),
    entry!("feedback_split_vibration_touch", Input, Flag, [0, 0, 0]),
    entry!("feedback_split_vibration_gamepad", Input, Flag, [0, 0, 0]),
    entry!(
        "feedback_split_vibration_gamepadandmouse",
        Input,
        Flag,
        [1, 26, 70]
    ),
    entry!("ctrl_invertmouse_touch", Input, Flag, [0, 0, 0]),
    entry!("ctrl_invertmouse_gamepadandmouse", Input, Flag, [1, 26, 70]),
    entry!(
        "ctrl_sensitivity2_gamepadandmouse",
        Input,
        Unit,
        [1, 26, 70]
    ),
    entry!("ctrl_autojump_gamepadandmouse", Input, Flag, [1, 26, 70]),
    entry!("gfx_moveStickX", Input, Unit, [0, 0, 0]),
    entry!("gfx_moveStickY", Input, Unit, [0, 0, 0]),
    entry!("gfx_altStickX", Input, Unit, [1, 21, 130]),
    entry!("gfx_altStickY", Input, Unit, [1, 21, 130]),
    entry!("gfx_touchDpadX", Input, Unit, [0, 0, 0]),
    entry!("gfx_touchDpadY", Input, Unit, [0, 0, 0]),
    entry!("gfx_touchDpadOpacity", Input, Unit, [0, 0, 0]),
    entry!("gfx_touchButton1X", Input, Unit, [0, 0, 0]),
    entry!("gfx_touchButton1Y", Input, Unit, [0, 0, 0]),
    entry!("gfx_touchButton1Opacity", Input, Unit, [0, 0, 0]),
    entry!("gfx_touchButton2X", Input, Unit, [0, 0, 0]),
    entry!("gfx_touchButton2Y", Input, Unit, [0, 0, 0]),
    entry!("gfx_touchButton2Opacity", Input, Unit, [0, 0, 0]),
    entry!("gfx_touchButton3X", Input, Unit, [0, 0, 0]),
    entry!("gfx_touchButton3Y", Input, Unit, [0, 0, 0]),
    entry!("gfx_touchButton3Opacity", Input, Unit, [0, 0, 0]),
    entry!("gfx_touchButton4X", Input, Unit, [0, 0, 0]),
    entry!("gfx_touchButton4Y", Input, Unit, [0, 0, 0]),
    entry!("gfx_touchButton4Opacity", Input, Unit, [0, 0, 0]),
    entry!("gfx_touchButton5X", Input, Unit, [0, 0, 0]),
    entry!("gfx_touchButton5Y", Input, Unit, [0, 0, 0]),
    entry!("gfx_touchButton5Opacity", Input, Unit, [0, 0, 0]),
    entry!("gfx_touchButton6X", Input, Unit, [0, 0, 0]),
    entry!("gfx_touchButton6Y", Input, Unit, [0, 0, 0]),
    entry!("gfx_touchButton6Opacity", Input, Unit, [0, 0, 0]),
    entry!("gfx_touchButton7X", Input, Unit, [1, 26, 70]),
    entry!("gfx_touchButton7Y", Input, Unit, [1, 26, 70]),
    entry!("gfx_touchButton7Opacity", Input, Unit, [1, 26, 70]),
    entry!("gfx_classicButton1X", Input, Unit, [0, 0, 0]),
    entry!("gfx_classicButton1Y", Input, Unit, [0, 0, 0]),
    entry!("gfx_classicButton1Opacity", Input, Unit, [0, 0, 0]),
    entry!("gfx_classicButton2X", Input, Unit, [0, 0, 0]),
    entry!("gfx_classicButton2Y", Input, Unit, [0, 0, 0]),
    entry!("gfx_classicButton2Opacity", Input, Unit, [0, 0, 0]),
    entry!("gfx_classicButton3X", Input, Unit, [0, 0, 0]),
    entry!("gfx_classicButton3Y", Input, Unit, [0, 0, 0]),
    entry!("gfx_classicButton3Opacity", Input, Unit, [0, 0, 0]),
    entry!("gfx_classicButton4X", Input, Unit, [0, 0, 0]),
    entry!("gfx_classicButton4Y", Input, Unit, [0, 0, 0]),
    entry!("gfx_classicButton4Opacity", Input, Unit, [0, 0, 0]),
    entry!("gfx_classicButton5X", Input, Unit, [1, 26, 70]),
    entry!("gfx_classicButton5Y", Input, Unit, [1, 26, 70]),
    entry!("gfx_classicButton5Opacity", Input, Unit, [1, 26, 70]),
    entry!("upscaling_percentage", Video, Range(0, 100), [1, 21, 40]),
    entry!("upscaling_mode", Video, Choice(UI), [1, 21, 60]),
    entry!("gfx_upscaling", Video, Flag, [1, 16, 200]),
    entry!("gamma_calibration", Video, Calibration, [1, 21, 20]),
    entry!("subtitle_duration", Audio, Int(1000, 4000), [1, 26, 20]),
    entry!("frame_pacing_enabled", Video, Flag, [1, 21, 90]),
];
