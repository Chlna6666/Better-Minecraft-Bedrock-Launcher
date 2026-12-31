use gpui::{Hsla, Rgba, rgb, rgba};
use std::sync::LazyLock;

pub fn parse_hex_color(input: &str) -> Option<Hsla> {
    let hex = input.trim().trim_start_matches('#');
    if !matches!(hex.len(), 6 | 8) || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let value = u32::from_str_radix(hex, 16).ok()?;
    Some(
        if hex.len() == 6 {
            rgb(value)
        } else {
            rgba(value)
        }
        .into(),
    )
}

// Each pair is RRGGBBAA. All windows interpolate from the same two palettes.
macro_rules! palette {
    ($($field:ident: $light:literal, $dark:literal;)*) => {
        #[derive(Clone, Copy, PartialEq)]
        pub struct ThemeColors { $(pub $field: Hsla,)* }

        static LIGHT: LazyLock<ThemeColors> = LazyLock::new(|| ThemeColors { $($field: rgba($light).into(),)* });
        static DARK: LazyLock<ThemeColors> = LazyLock::new(|| ThemeColors { $($field: rgba($dark).into(),)* });

        fn mix(a: &ThemeColors, b: &ThemeColors, t: f32) -> ThemeColors {
            if t <= 0. { return *a; }
            if t >= 1. { return *b; }
            ThemeColors { $($field: interpolate(a.$field,b.$field,t),)* }
        }
    };
}

palette! {
    // Final HTML uses separate canvas, panel and control surfaces. Keep the
    // defaults neutral without flattening the dark dialog/background hierarchy.
    bg:                    0xffffffff, 0x17181bff;
    text_primary:          0x191b20ff, 0xf5f5f7ff;
    text_secondary:        0x70757fff, 0xa8abb3ff;
    text_muted:            0x747983ff, 0xa8abb3ff;
    accent:                0x0877ecff, 0x409cffff;
    accent_hover:          0x076fddff, 0x398feaff;
    accent_wash:           0xe4f0fdff, 0x24304aff;
    accent_text:           0x0067d6ff, 0x7bb9ffff;
    accent_glow:           0x0877ec52, 0x409cff52;
    danger:                0xc82e29ff, 0xff716bff;
    destructive_action:    0xde3d38ff, 0xff716bff;
    round_action_hover:    0x0000000b, 0xffffff13;
    version_preview:       0xa6480eff, 0xffad76ff;
    border:                0x171c2716, 0xffffff1c;
    paper:                 0xffffffff, 0x222328ff;
    surface:               0xf4f5f7ff, 0x28292dff;
    // The HTML field tint is 14 / 255 white over the dark canvas, not paper.
    canvas_field:          0xf4f5f7ff, 0x242528ff;
    surface_hover:         0xededeeff, 0x303136ff;
    backdrop:              0x11182036, 0x11182036;
    glass_edge:            0xffffff99, 0xffffff22;
    progress_track:        0xf4f5f7ff, 0x303136ff;
    progress_fill:         0x0877ecff, 0x409cffff;
    storage_game:          0x4795efff, 0x5ca9ffff;
    storage_worlds:        0x39b589ff, 0x51cf9fff;
    storage_packs:         0x9977deff, 0xb595ffff;
    storage_downloads:     0xf2a33eff, 0xffb859ff;
    badge_beta_bg:         0xecedf5ff, 0x292b32ff;
    badge_beta_text:       0x535a69ff, 0xbdc0d1ff;
    btn_primary_text:      0xffffffff, 0x17181bff;
    stat_blue_bg:          0xe4f0fdff, 0x24304aff;
    stat_blue_text:        0x285b9eff, 0xa8caffff;
    stat_orange_bg:        0xffeddcff, 0x443025ff;
    stat_orange_text:      0x94420cff, 0xffbd8fff;
    stat_green_bg:         0xe4f4ebff, 0x34443eff;
    stat_green_text:       0x32664aff, 0xa0d9b6ff;
}

fn interpolate(a: Hsla, b: Hsla, t: f32) -> Hsla {
    let (a, b) = (Rgba::from(a), Rgba::from(b));
    a.blend(b.alpha(t)).alpha(a.a + (b.a - a.a) * t).into()
}

fn luminance(c: Rgba) -> f32 {
    let linear = |v: f32| {
        if v <= 0.04045 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * linear(c.r) + 0.7152 * linear(c.g) + 0.0722 * linear(c.b)
}

impl ThemeColors {
    /// System-style affordances use the reference blue without overwriting the
    /// accent selected by the user for the wider app or its materials.
    pub(crate) fn system_actions(&self) -> Self {
        let light = LIGHT.paper.l;
        let dark = DARK.paper.l;
        let reference = mix(
            &LIGHT,
            &DARK,
            ((light - self.paper.l) / (light - dark)).clamp(0., 1.),
        );
        Self {
            accent: reference.accent,
            accent_hover: reference.accent_hover,
            accent_text: reference.accent_text,
            accent_wash: reference.accent_wash,
            btn_primary_text: reference.btn_primary_text,
            ..*self
        }
    }

    pub fn new(factor: f32, custom: Option<Hsla>) -> Self {
        let t = factor.clamp(0., 1.);
        let mut colors = mix(&LIGHT, &DARK, t);
        let Some(accent) = custom.map(|c| c.alpha(1.)) else {
            return colors;
        };
        if accent == LIGHT.accent {
            return colors;
        }
        colors.accent = accent;
        colors.accent_hover = accent.blend(Hsla::black().alpha(0.06));
        colors.accent_glow = accent.alpha(0.32);
        colors.accent_wash = colors.paper.blend(accent.alpha(0.28 - 0.04 * t));
        colors.progress_fill = accent;
        let light = luminance(accent.into()) > 0.179;
        colors.btn_primary_text = if light { rgb(0x12161c) } else { rgb(0xffffff) }.into();
        colors.accent_text = if light == (t < 0.5) {
            accent.blend(colors.text_primary.alpha(0.68))
        } else {
            accent
        };
        colors
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[::core::prelude::v1::test]
    fn final_reference_keeps_canvas_and_modal_distinct_in_dark_mode() {
        let light = ThemeColors::new(0., None);
        let dark = ThemeColors::new(1., None);
        assert_eq!(light.bg, rgb(0xffffff).into());
        assert_eq!(dark.bg, rgb(0x17181b).into());
        assert_eq!(dark.paper, rgb(0x222328).into());
        assert_ne!(dark.paper, dark.bg);
        assert_eq!(light.accent, rgb(0x0877ec).into());
        assert_eq!(dark.accent, rgb(0x409cff).into());
    }

    #[test]
    fn colors_follow_the_selected_swatch_and_keep_text_legible() {
        let mint = parse_hex_color("#a0d9b6").unwrap();
        for t in [0., 1.] {
            let c = ThemeColors::new(t, Some(mint));
            assert_eq!(c.accent, mint);
            assert_eq!(c.btn_primary_text, rgb(0x12161c).into());
            assert_eq!(
                ThemeColors::new(t, Some(Hsla::black())).btn_primary_text,
                Hsla::white()
            );
        }
        assert!(parse_hex_color("12345雪").is_none());
    }
}
