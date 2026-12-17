use crate::ui::animation::{is_running, raw_progress};
use gpui::{App, BorrowAppContext, Global, Hsla, SharedString, WindowAppearance};
use crate::config::settings::{THEME_MODE_DARK, THEME_MODE_LIGHT, THEME_MODE_SYSTEM, normalize_theme_mode};
use crate::ui::theme::ThemeColors;
use std::time::{Duration, Instant};

pub struct ThemeState {
    pub target_dark: bool,
    pub follow_system: bool,
    pub from: f32,
    pub to: f32,
    pub started_at: Option<Instant>,
    pub duration: Duration,
    // Accent overrides derived from config `custom_style.theme_color` (hex).
    pub accent_hex: SharedString,
    pub accent: Option<Hsla>,
    palettes: [ThemeColors; 2],
    pending_mode_write: Option<String>,
    mode_writer_running: bool,
}

impl Global for ThemeState {}

impl Default for ThemeState {
    fn default() -> Self {
        Self {
            target_dark: false,
            follow_system: false,
            from: 0.0,
            to: 0.0,
            started_at: None,
            duration: Duration::from_millis(260),
            accent_hex: SharedString::from(""),
            accent: None,
            palettes: [ThemeColors::new(0., None), ThemeColors::new(1., None)],
            pending_mode_write: None,
            mode_writer_running: false,
        }
    }
}

impl ThemeState {
    pub fn sync_component_theme(_dark: bool, _cx: &mut App) {}

    pub fn apply_startup_config(theme_color_hex: &str, theme_mode: &str, cx: &mut App) {
        let mode = normalize_theme_mode(theme_mode);
        let follow_system = mode == THEME_MODE_SYSTEM;
        let target_dark = mode == THEME_MODE_DARK || (follow_system && Self::os_dark(cx.window_appearance()));
        let accent = crate::ui::theme::parse_hex_color(theme_color_hex);
        cx.update_global(|theme: &mut ThemeState, cx| {
            theme.target_dark = target_dark;
            theme.follow_system = follow_system;
            theme.from = if target_dark { 1.0 } else { 0.0 };
            theme.to = theme.from;
            theme.started_at = None;
            theme.accent_hex = SharedString::from(theme_color_hex.to_string());
            theme.accent = accent;
            theme.palettes = [ThemeColors::new(0., accent), ThemeColors::new(1., accent)];
            Self::sync_component_theme(target_dark, cx);
        });
    }

    pub fn set_accent_hex(hex: &str, cx: &mut App) {
        let accent = crate::ui::theme::parse_hex_color(hex);
        let theme = cx.global::<ThemeState>();
        if theme.accent_hex.as_ref() == hex && theme.accent == accent {
            return;
        }
        cx.update_global(|theme: &mut ThemeState, _cx| {
            theme.accent_hex = SharedString::from(hex.to_string());
            theme.accent = accent;
            theme.palettes = [ThemeColors::new(0., accent), ThemeColors::new(1., accent)];
        });
    }

    fn os_dark(appearance: WindowAppearance) -> bool {
        matches!(appearance, WindowAppearance::Dark | WindowAppearance::VibrantDark)
    }

    pub fn toggle_global(cx: &mut App) {
        let mode = if cx.global::<Self>().target_dark { THEME_MODE_LIGHT } else { THEME_MODE_DARK };
        Self::set_mode_global(mode, cx);
    }

    pub(crate) fn set_mode_global(mode: &str, cx: &mut App) {
        let mode = normalize_theme_mode(mode);
        let follow_system = mode == THEME_MODE_SYSTEM;
        let target_dark = mode == THEME_MODE_DARK || (follow_system && Self::os_dark(cx.window_appearance()));
        let theme = cx.global::<ThemeState>();
        if theme.follow_system == follow_system && theme.target_dark == target_dark { return; }
        cx.update_global(|theme: &mut ThemeState, cx| {
            theme.follow_system = follow_system;
            theme.retarget(target_dark, Instant::now());
            Self::sync_component_theme(target_dark, cx);
        });
        Self::persist_theme_mode(mode, cx);
    }

    pub(crate) fn system_appearance_changed(appearance: WindowAppearance, cx: &mut App) {
        let theme = cx.global::<Self>();
        let dark = Self::os_dark(appearance);
        if !theme.follow_system || theme.target_dark == dark { return; }
        cx.update_global(|theme: &mut ThemeState, cx| {
            theme.retarget(dark, Instant::now());
            Self::sync_component_theme(dark, cx);
        });
    }

    pub fn colors(&self, now: Instant) -> ThemeColors {
        match self.factor(now) {
            0. => self.palettes[0],
            1. => self.palettes[1],
            t => ThemeColors::new(t, self.accent),
        }
    }

    pub fn factor(&self, now: Instant) -> f32 {
        let Some(t0) = self.started_at else {
            return if self.target_dark { 1.0 } else { 0.0 };
        };
        let t = raw_progress(now, t0, self.duration);

        // easeInOutQuad
        let eased = if t < 0.5 {
            2.0 * t * t
        } else {
            1.0 - (-2.0 * t + 2.0).powi(2) / 2.0
        };

        (self.from + (self.to - self.from) * eased).clamp(0.0, 1.0)
    }

    pub fn is_animating(&self, now: Instant) -> bool {
        is_running(now, self.started_at, self.duration)
    }

    fn retarget(&mut self, target_dark: bool, now: Instant) {
        if self.target_dark == target_dark { return; }
        let current = self.factor(now);
        self.target_dark = target_dark;
        self.to = f32::from(target_dark);
        if crate::core::ui_prefs::reduced_motion() {
            self.from = self.to;
            self.started_at = None;
        } else {
            self.from = current;
            self.started_at = Some(now);
        }
    }

    fn persist_theme_mode(theme_mode: String, cx: &mut App) {
        let start_writer = cx.update_global(|theme: &mut ThemeState, _| {
            theme.pending_mode_write = Some(theme_mode);
            if theme.mode_writer_running {
                return false;
            }
            theme.mode_writer_running = true;
            true
        });
        if !start_writer {
            return;
        }
        cx.spawn(async move |cx| {
            loop {
                let Ok(Some(mode)) = cx.update(|cx| {
                    cx.update_global(|theme: &mut ThemeState, _| {
                        let next = theme.pending_mode_write.take();
                        if next.is_none() {
                            theme.mode_writer_running = false;
                        }
                        next
                    })
                }) else {
                    return;
                };
                let result = crate::tasks::runtime::blocking::run_io(move || {
                    crate::config::settings::update(|config| {
                        config.custom_style.theme_mode = mode;
                    })
                })
                .await;
                match result {
                    Err(error) => tracing::warn!("persist theme mode join error: {error}"),
                    Ok(Err(error)) => tracing::warn!("persist theme mode failed: {error}"),
                    Ok(Ok(())) => {}
                }
            }
        })
        .detach();
    }
}
