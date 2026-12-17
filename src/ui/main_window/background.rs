use super::*;
use tracing::{info, instrument};

use crate::core::version::covers::{InstanceCover, PRESETS};
use crate::ui::views::manage::state::ManagePageState;

// This is only a safety ceiling for malformed/zero-delay animated media. Foreground pacing is
// owned by GPUI's platform presentation loop, so the background follows the actual display cadence
// instead of running a second application-level 12 FPS clock.
const BACKGROUND_ANIMATION_PRESENTATION_CEILING_FPS: f32 = 1_000.0;
const BACKGROUND_ANIMATION_INACTIVE_MAX_FPS: f32 = 24.0;
const BACKGROUND_GPU_BACKDROP_BLUR_ENABLED: bool = true;
const BACKGROUND_GPU_BLUR_MIN_PX: f32 = 0.75;
// Full-window animated backgrounds are bandwidth-bound: once the user asks for clearly visible
// blur, a 2x filter target preserves the soft background look while reducing Gaussian pixel work.
// Small blur stays native-resolution so subtle edge softness does not become blocky.
const BACKGROUND_GPU_BLUR_DOWNSAMPLE_THRESHOLD_PX: f32 = 4.0;
// Keep the contrast wash continuous across the viewport. Stronger photo
// settings still reveal more of the image, without exposing hard panel edges.
fn photo_contrast_alpha(opacity: f32) -> f32 {
    if opacity <= 0.22 {
        return 0.;
    }
    let protected_opacity = 0.22 + (opacity - 0.22) * 0.42;
    1. - protected_opacity / opacity
}

fn home_cover(cx: &App) -> Option<InstanceCover> {
    cx.global::<ManagePageState>()
        .selected()
        .and_then(|entry| entry.game_info.home_cover())
        .filter(|cover| match cover {
            InstanceCover::Preset(i) => usize::from(*i) < PRESETS.len(),
            InstanceCover::Local(_) => true,
        })
}

pub(crate) fn startup_trace_origin() -> Instant {
    static STARTUP_TRACE_ORIGIN: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    *STARTUP_TRACE_ORIGIN.get_or_init(Instant::now)
}

pub(crate) fn startup_trace_elapsed_ms() -> f64 {
    startup_trace_origin().elapsed().as_secs_f64() * 1000.0
}

pub(super) struct AppBackgroundView {
    bootstrap_background_option: SharedString,
    bootstrap_local_image_path: SharedString,
    bootstrap_network_image_url: SharedString,
    _subscriptions: Vec<Subscription>,
    last_background_settings: Option<BackgroundSettingsSnapshot>,
    cached_display_background: Option<BackgroundSource>,
    animation_suppressed: bool,
    startup_first_paint_logged: bool,
    preloaded_background_resource: Option<AssetLocation>,
    preloaded_background_preload: Option<CompressedImagePreload>,
}

impl AppBackgroundView {
    pub(super) fn new(
        bootstrap_background_option: SharedString,
        bootstrap_local_image_path: SharedString,
        bootstrap_network_image_url: SharedString,
        cx: &mut Context<Self>,
    ) -> Self {
        let _ = startup_trace_origin();
        let _subscriptions = vec![
            cx.observe_global::<gpui_router::RouterState>(|this: &mut Self, cx| {
                let home = crate::ui::navigation::current_route_target(cx)
                    == RouteTarget::Builtin(AppRoute::Home);
                if this.last_background_settings.as_ref().is_none_or(|s| s.home != home) {
                    cx.notify();
                }
            }),
            cx.observe_global::<ManagePageState>(|this, cx| {
                if this.last_background_settings.as_ref()
                    .is_some_and(|s| s.home && s.instance_cover != home_cover(cx))
                {
                    cx.notify();
                }
            }),
            cx.observe_global::<ThemeState>(|this, cx| {
                if this.last_background_settings.as_ref()
                    .is_some_and(|s| s.instance_cover.is_none() && photo_contrast_alpha(s.background_opacity) > 0.)
                {
                    cx.notify();
                }
            }),
            cx.observe_global::<crate::ui::views::settings::state::SettingsPageState>(
                |this, cx| {
                    let settings = this.read_background_settings_snapshot(cx);
                    if this.last_background_settings.as_ref() != Some(&settings) {
                        cx.notify();
                    }
                },
            ),
        ];
        Self {
            bootstrap_background_option,
            bootstrap_local_image_path,
            bootstrap_network_image_url,
            _subscriptions,
            last_background_settings: None,
            cached_display_background: None,
            animation_suppressed: false,
            startup_first_paint_logged: false,
            preloaded_background_resource: None,
            preloaded_background_preload: None,
        }
    }

    pub(super) fn set_animation_suppressed(&mut self, suppressed: bool) -> bool {
        let changed = animation_suppression_changed(self.animation_suppressed, suppressed);
        if !changed {
            return false;
        }

        self.animation_suppressed = suppressed;
        changed
    }

    fn read_background_settings_snapshot(&self, cx: &App) -> BackgroundSettingsSnapshot {
        let settings: &crate::ui::views::settings::state::SettingsPageState =
            cx.global::<crate::ui::views::settings::state::SettingsPageState>();

        let home = crate::ui::navigation::current_route_target(cx)
            == RouteTarget::Builtin(AppRoute::Home);
        BackgroundSettingsSnapshot {
            home,
            instance_cover: if home { home_cover(cx) } else { None },
            background_opacity: crate::config::settings::clamp_background_opacity(
                settings.background_opacity_preview,
            ),
            loaded: settings.loaded,
            background_option: settings.background_option.to_string(),
            local_image_path: settings.local_image_path.to_string(),
            network_image_url: settings.network_image_url.to_string(),
            background_blur: crate::config::settings::clamp_background_blur(
                settings.background_blur_preview,
            ),
            network_image_refresh_nonce: settings.network_image_refresh_nonce,
        }
    }

    fn animation_policy(&self, window: &Window) -> ImageAnimationPolicy {
        animation_policy(self.animation_suppressed, window.is_minimized())
    }

    fn render_background_layer(
        &self,
        source: &BackgroundSource,
        animation_policy: ImageAnimationPolicy,
    ) -> AnyElement {
        match source {
            BackgroundSource::None => div().absolute().inset_0().into_any_element(),
            BackgroundSource::FetchedImage(image) => img(image.clone())
                .animation_policy(animation_policy)
                .id("main-window-background-image")
                .size_full()
                .object_fit(ObjectFit::Cover)
                .object_position(point(0.5, 0.53))
                .into_any_element(),
            BackgroundSource::Embedded(_)
            | BackgroundSource::LocalPath(_)
            | BackgroundSource::NetworkUrl(_) => {
                let resource = background_resource(source)
                    .expect("resource background variants have an asset location");
                // Decode/cache by source, independently of the window viewport.
                // Cover adjusts GPU geometry without resampling/reuploading the bitmap.
                let image_source = ImageSource::from(move |window: &mut Window, cx: &mut App| {
                    window.use_asset::<ResourceImageLoader>(&resource, cx)
                });
                img(image_source)
                    .animation_policy(animation_policy)
                    .id("main-window-background-image")
                    .size_full()
                    .object_fit(ObjectFit::Cover)
                    .object_position(point(0.5, 0.53))
                    .into_any_element()
            }
        }
    }

    fn render_background_container(
        &self,
        source: &BackgroundSource,
        blur: f32,
        opacity: f32,
        animation_policy: ImageAnimationPolicy,
    ) -> Div {
        // The root theme is already opaque. Blend only the image into it, then
        // sample that composite before painting any text, controls or overlays.
        let photo = div().absolute().inset_0().opacity(opacity)
            .child(self.render_background_layer(source, animation_policy));
        let container = div().absolute().inset_0().overflow_hidden().child(photo);
        if uses_gpu_blur(blur) {
            container.child(div().absolute().inset_0().background_blur(backdrop_blur_style(blur)))
        } else {
            container
        }
    }

    fn update_cached_background_source(&mut self, settings: &BackgroundSettingsSnapshot) {
        let source_changed = self
            .last_background_settings
            .as_ref()
            .is_none_or(|previous| !previous.has_same_source(settings));
        if !source_changed && self.cached_display_background.is_some() {
            return;
        }

        let source = if let Some(cover) = &settings.instance_cover {
            match cover {
                InstanceCover::Preset(index) =>
                    BackgroundSource::Embedded(PRESETS[usize::from(*index)].into()),
                InstanceCover::Local(path) => BackgroundSource::LocalPath(path.clone()),
            }
        } else if settings.loaded {
            resolve_background_source(
                &settings.background_option,
                &settings.local_image_path,
                &settings.network_image_url,
                settings.network_image_refresh_nonce,
            )
        } else {
            resolve_background_source(
                self.bootstrap_background_option.as_ref(),
                self.bootstrap_local_image_path.as_ref(),
                self.bootstrap_network_image_url.as_ref(),
                0,
            )
        };
        self.cached_display_background = Some(source);
    }

    fn sync_preloaded_background_resource(
        &mut self,
        source: Option<&BackgroundSource>,
        cx: &mut App,
    ) {
        let next_resource = source.and_then(background_resource);
        if self.preloaded_background_resource == next_resource {
            return;
        }

        if let Some(previous_resource) = self.preloaded_background_resource.take() {
            self.preloaded_background_preload.take();
            if next_resource.as_ref() != Some(&previous_resource) {
                cx.remove_compressed_image_resource(&previous_resource);
            }
        }

        if let Some(resource) = next_resource {
            let task = cx
                .preload_compressed_image_resources([resource.clone()])
                .into_iter()
                .next();
            self.preloaded_background_resource = Some(resource);
            self.preloaded_background_preload = task;
        }
    }
}

fn uses_gpu_blur(blur: f32) -> bool {
    BACKGROUND_GPU_BACKDROP_BLUR_ENABLED && blur.is_finite() && blur >= BACKGROUND_GPU_BLUR_MIN_PX
}

fn backdrop_blur_style(blur: f32) -> BackdropBlurStyle {
    // This is a fullscreen image effect, unlike small UI glass. Preserve native sampling for low
    // blur values, then explicitly halve the filter resolution once the requested softness hides
    // individual source pixels. The final composite remains full-resolution and keeps the same
    // GPUI/presentation cadence.
    let downsample = if blur >= BACKGROUND_GPU_BLUR_DOWNSAMPLE_THRESHOLD_PX {
        2
    } else {
        1
    };
    BackdropBlurStyle::new(px(blur))
        .auto_quality()
        .downsample(downsample)
}

fn animation_policy(animation_suppressed: bool, window_minimized: bool) -> ImageAnimationPolicy {
    if animation_suppressed || window_minimized {
        ImageAnimationPolicy::paused()
    } else {
        ImageAnimationPolicy {
            play: true,
            max_fps: Some(BACKGROUND_ANIMATION_PRESENTATION_CEILING_FPS),
            inactive_max_fps: Some(BACKGROUND_ANIMATION_INACTIVE_MAX_FPS),
        }
    }
}

fn animation_suppression_changed(current: bool, next: bool) -> bool {
    current != next
}

impl Render for AppBackgroundView {
    #[instrument(name = "AppBackgroundView::render", skip_all)]
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let animation_policy = self.animation_policy(window);
        let settings = self.read_background_settings_snapshot(cx);
        self.update_cached_background_source(&settings);
        if !self.startup_first_paint_logged {
            self.startup_first_paint_logged = true;
            info!(
                "startup_trace: background_first_paint t={:.3}ms",
                startup_trace_elapsed_ms()
            );
        }

        // A per-instance cover is an explicit override, not a second translucent
        // photo. Preserve its former treatment until returning to the global image.
        let (opacity, blur) = if settings.instance_cover.is_some() {
            (0.10, 4.)
        } else {
            (settings.background_opacity, settings.background_blur)
        };
        self.last_background_settings = Some(settings);
        let source = self.cached_display_background.clone()
            .filter(|source| opacity > 0. && !matches!(source, BackgroundSource::None));
        self.sync_preloaded_background_resource(source.as_ref(), cx);
        let Some(source) = source else {
            return div().absolute().inset_0();
        };
        let photo = self.render_background_container(&source, blur, opacity, animation_policy);
        let alpha = photo_contrast_alpha(opacity);
        if alpha <= 0. {
            return photo;
        }

        // Paint one edge-to-edge, non-interactive layer above the photo and
        // its blur, but below all controls and text.
        let c = cx.global::<ThemeState>().colors(window.animation_time());
        photo.child(div().absolute().inset_0().bg(c.bg.alpha(alpha)))
    }
}

#[cfg(test)]
mod tests {
    use super::{
        BACKGROUND_ANIMATION_INACTIVE_MAX_FPS, BACKGROUND_ANIMATION_PRESENTATION_CEILING_FPS,
        BACKGROUND_GPU_BACKDROP_BLUR_ENABLED,
        BACKGROUND_GPU_BLUR_DOWNSAMPLE_THRESHOLD_PX, animation_policy,
        animation_suppression_changed, backdrop_blur_style, photo_contrast_alpha, uses_gpu_blur,
    };

    #[test]
    fn background_animation_policy_pauses_when_suppressed() {
        let policy = animation_policy(true, false);
        assert!(!policy.play);
    }

    #[test]
    fn background_animation_policy_pauses_when_window_minimized() {
        let policy = animation_policy(false, true);
        assert!(!policy.play);
    }

    #[test]
    fn background_animation_policy_uses_gpui_pacing_with_inactive_cap() {
        let policy = animation_policy(false, false);
        assert!(policy.play);
        assert_eq!(
            policy.max_fps,
            Some(BACKGROUND_ANIMATION_PRESENTATION_CEILING_FPS)
        );
        assert_eq!(
            policy.inactive_max_fps,
            Some(BACKGROUND_ANIMATION_INACTIVE_MAX_FPS)
        );
    }

    #[test]
    fn background_animation_suppression_change_reports_dirty() {
        assert!(animation_suppression_changed(true, false));
        assert!(!animation_suppression_changed(false, false));
    }

    #[test]
    fn subpixel_background_blur_skips_invisible_gpu_work() {
        assert!(BACKGROUND_GPU_BACKDROP_BLUR_ENABLED);
        assert!(!uses_gpu_blur(0.0));
        assert!(!uses_gpu_blur(0.1));
        assert!(!uses_gpu_blur(0.5));
        assert!(uses_gpu_blur(1.0));
        for radius in [1., 5., 10.] {
            let style = backdrop_blur_style(radius);
            assert_eq!(style.radius, gpui::px(radius));
            assert!(style.tint.is_none());
        }
    }

    #[test]
    fn contrast_wash_preserves_monotone_photo_visibility() {
        assert_eq!(photo_contrast_alpha(0.), 0.);
        assert_eq!(photo_contrast_alpha(0.22), 0.);
        let mut previous = 0.;
        for step in 1..=100 {
            let opacity = step as f32 / 100.;
            let protected = opacity * (1. - photo_contrast_alpha(opacity));
            assert!(protected > previous && protected <= 0.55);
            previous = protected;
        }
    }

    #[test]
    fn fullscreen_background_blur_downsamples_only_visible_strengths() {
        let below = (BACKGROUND_GPU_BLUR_DOWNSAMPLE_THRESHOLD_PX - 0.1).max(0.0);
        assert_eq!(backdrop_blur_style(below).downsample, 1);
        assert_eq!(
            backdrop_blur_style(BACKGROUND_GPU_BLUR_DOWNSAMPLE_THRESHOLD_PX).downsample,
            2
        );
        assert_eq!(backdrop_blur_style(10.0).downsample, 2);
    }
}
