//! Shared measurements for the 972 × 600 desktop layout. See DESIGN.md.
pub mod radius {
    pub const XS: f32 = 5.;
    pub const SM: f32 = 8.;
    pub const MD: f32 = 12.;
    pub const LG: f32 = 16.;
    pub const XL: f32 = 22.;
    pub const SHEET: f32 = 24.;
    pub const FULL: f32 = 999.;
}

pub mod space {
    pub const XS: f32 = 4.;
    pub const SM: f32 = 8.;
    pub const MD: f32 = 12.;
    pub const LG: f32 = 16.;
    pub const XL: f32 = 20.;
    pub const XXL: f32 = 24.;
}

pub mod font {
    pub const CAPTION: f32 = 11.;
    pub const FOOTNOTE: f32 = 12.;
    pub const SUBHEAD: f32 = 13.;
    pub const BODY: f32 = 14.;
    pub const HEADLINE: f32 = 16.;
    pub const TITLE: f32 = 19.;
}

pub mod motion {
    use std::time::Duration;
    pub const ENTRANCE_OFFSET: f32 = 6.;
    pub const STAGGER_STEP: Duration = Duration::from_millis(18);
    pub const SMOOTH_WINDOW: Duration = Duration::from_millis(420);
    pub const BOUNCY_WINDOW: Duration = Duration::from_millis(520);
    pub const PRESS_SCALE: f32 = 0.96;
    pub const POPOVER_RESPONSE: f32 = 0.16;
    pub const FEEDBACK_RESPONSE: f32 = 0.12;
    pub const POPOVER_SCALE: f32 = 0.97;
}
