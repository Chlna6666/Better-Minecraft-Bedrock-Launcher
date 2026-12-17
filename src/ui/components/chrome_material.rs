//! Optional ordinary blur for title bar controls; no optical lens or pointer sampling.
use crate::config::settings::GlassMaterial;
use crate::ui::theme::ThemeColors;
use gpui::{BackdropBlurStyle, Styled, px};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct ChromeMaterial {
    pub(crate) mode: GlassMaterial,
    pub(crate) blur_px: u8,
}

pub(crate) fn apply<T: Styled>(
    element: T,
    colors: &ThemeColors,
    material: ChromeMaterial,
    highlighted: bool,
) -> T {
    let fill = if highlighted { colors.surface_hover } else { colors.paper };
    let Some(alpha) = blur_alpha(material.mode, highlighted, colors.paper.l < 0.5) else {
        return element.bg(fill);
    };
    let element = element.bg(fill.alpha(alpha));
    if material.blur_px == 0 {
        element
    } else {
        element.background_blur(BackdropBlurStyle::new(px(f32::from(material.blur_px))).auto_quality())
    }
}

fn blur_alpha(mode: GlassMaterial, highlighted: bool, dark: bool) -> Option<f32> {
    if mode == GlassMaterial::Off {
        return None;
    }
    Some(if highlighted { 0.83 } else if dark { 0.76 } else { 0.65 })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_has_no_backdrop_but_explicit_blur_keeps_theme_tint() {
        for dark in [false, true] {
            assert_eq!(blur_alpha(GlassMaterial::Off, false, dark), None);
            assert_eq!(blur_alpha(GlassMaterial::Off, true, dark), None);
            assert_eq!(blur_alpha(GlassMaterial::Blur, true, dark), Some(0.83));
        }
        assert_eq!(blur_alpha(GlassMaterial::Blur, false, false), Some(0.65));
        assert_eq!(blur_alpha(GlassMaterial::Blur, false, true), Some(0.76));
    }
}
