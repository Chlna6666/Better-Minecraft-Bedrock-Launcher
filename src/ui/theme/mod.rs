mod colors;
pub mod tokens;

pub use colors::{ThemeColors, parse_hex_color};

pub fn glass_backdrop_blur_style() -> gpui::BackdropBlurStyle {
    gpui::BackdropBlurStyle::new(gpui::px(24.)).auto_quality()
}
