//! Framework-owned exterior decoration for explicitly requested Linux CSD.
//!
//! Wayland does not guarantee a compositor shadow for client decorations.
//! Prefer an explicitly supported compositor extension, with a GPUI fallback.
//! Never introduce a second titlebar or count a framework shadow as native.
use super::*;
use crate::{ClientWindowShadow, Div, div};

const MARGIN: f32 = 12.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FrameState {
    Floating,
    MaximizedOrFullscreen,
    Plain,
}

impl FrameState {
    fn new(decorations: Decorations, maximized: bool, fullscreen: bool) -> Self {
        match decorations {
            Decorations::Client { .. } if maximized || fullscreen => Self::MaximizedOrFullscreen,
            Decorations::Client { tiling } if !tiling.is_tiled() => Self::Floating,
            _ => Self::Plain,
        }
    }

    fn inset(self) -> Pixels {
        // Platform backends exclude the margin on maximized/fullscreen edges.
        // Retain its nominal value for Wayland's first restored configure.
        px(if self == Self::Plain { 0. } else { MARGIN })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ShadowSource {
    None,
    Compositor,
    Framework,
}

impl ShadowSource {
    // A late compositor advertisement must not put a new native shadow over
    // a retained or deferred GPU frame. Pin fallback for this window lifetime.
    // New windows always re-evaluate the currently advertised capabilities.
    fn may_request_native(fallback_latched: bool, floating: bool) -> bool {
        floating && !fallback_latched
    }
}

pub(super) struct ManagedClientFrame {
    radius: Pixels,
    state: FrameState,
    appearance: WindowAppearance,
    shadow_source: ShadowSource,
    fallback_latched: bool,
}

impl ManagedClientFrame {
    pub(super) fn new(
        corner: WindowCornerPreference,
        decorations: Option<WindowDecorations>,
        background: WindowBackgroundAppearance,
        resizable: bool,
    ) -> Option<Self> {
        if !cfg!(target_os = "linux")
            || decorations != Some(WindowDecorations::Client)
            || background != WindowBackgroundAppearance::Transparent
            || !resizable
        {
            return None;
        }
        let radius = match corner {
            WindowCornerPreference::Rounded => px(12.),
            WindowCornerPreference::RoundedSmall => px(6.),
            _ => return None,
        };
        Some(Self {
            radius,
            state: FrameState::Plain,
            appearance: WindowAppearance::default(),
            shadow_source: ShadowSource::None,
            fallback_latched: false,
        })
    }

    pub(super) fn initial_inset(&self) -> Pixels {
        FrameState::Floating.inset()
    }

    fn shadow_spec(&self) -> ClientWindowShadow {
        ClientWindowShadow {
            radius: self.radius,
            margin: px(MARGIN),
            blur: px(3.25),
            offset: point(px(0.), px(2.)),
            opacity: 0.28,
        }
    }

    fn wrap(&self, content: Div) -> Div {
        if self.state != FrameState::Floating {
            return content;
        }
        let border = match self.appearance {
            WindowAppearance::Dark | WindowAppearance::VibrantDark => crate::rgba(0xffffff1c),
            _ => crate::rgba(0x171c2716),
        };
        let spec = self.shadow_spec();
        div().size_full().p(self.state.inset()).child(
            content
                .overflow_hidden()
                .rounded(self.radius)
                .border_1()
                .border_color(border)
                .when(self.shadow_source == ShadowSource::Framework, |content| {
                    content.shadow(vec![
                        BoxShadow::new(
                            spec.offset.x,
                            spec.offset.y,
                            crate::black().opacity(spec.opacity),
                        )
                        .blur_radius(spec.blur),
                    ])
                }),
        )
    }

    fn content_mask(&self, viewport: Size<Pixels>) -> Option<ContentMask<Pixels>> {
        if self.state != FrameState::Floating {
            return None;
        }
        let bounds = Bounds::new(Point::default(), viewport).inset(self.state.inset());
        Some(ContentMask {
            bounds,
            corner_bounds: bounds,
            corner_radii: Corners::from(self.radius),
        })
    }
}

impl Window {
    /// Synchronize native resize extents before retained scene/placement work.
    /// Chrome state changes invalidate even when the drawable size is identical.
    pub(super) fn sync_managed_client_frame(&mut self) -> bool {
        if self.managed_client_frame.is_none() {
            return false;
        }
        let state = if self.background_appearance() == WindowBackgroundAppearance::Transparent {
            FrameState::new(
                self.window_decorations(),
                self.is_maximized(),
                self.is_fullscreen(),
            )
        } else {
            FrameState::Plain
        };
        let appearance = self.appearance();
        let current = self.managed_client_frame.as_ref().unwrap();
        let floating = state == FrameState::Floating;
        let request = ShadowSource::may_request_native(current.fallback_latched, floating)
            .then(|| current.shadow_spec());
        let installed = self.platform_window.set_compositor_client_shadow(request);
        let source = match (floating, installed) {
            (false, _) => ShadowSource::None,
            (true, true) => ShadowSource::Compositor,
            (true, false) => ShadowSource::Framework,
        };
        let frame = self.managed_client_frame.as_mut().unwrap();
        let changed =
            frame.state != state || frame.appearance != appearance || frame.shadow_source != source;
        frame.state = state;
        frame.appearance = appearance;
        frame.shadow_source = source;
        frame.fallback_latched |= source == ShadowSource::Framework;
        // X11 also derives the effective extents from current native tiling.
        self.set_client_inset(state.inset());
        if changed {
            self.force_full_redraw.set(true);
            self.force_view_cache_refresh = true;
        }
        changed
    }

    pub(super) fn managed_client_root(&self, content: Div) -> Div {
        if let Some(frame) = &self.managed_client_frame {
            frame.wrap(content)
        } else {
            content
        }
    }

    pub(super) fn managed_client_mask(&self) -> Option<ContentMask<Pixels>> {
        self.managed_client_frame
            .as_ref()
            .and_then(|frame| frame.content_mask(self.viewport_size))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_floating_client_windows_paint_an_exterior_frame() {
        let client = Decorations::Client {
            tiling: Tiling::default(),
        };
        assert_eq!(FrameState::new(client, false, false), FrameState::Floating);
        assert_eq!(
            FrameState::new(Decorations::Server, false, false),
            FrameState::Plain
        );
        for tiling in [
            Tiling {
                left: true,
                ..Tiling::default()
            },
            Tiling {
                top: true,
                ..Tiling::default()
            },
            Tiling {
                right: true,
                ..Tiling::default()
            },
            Tiling {
                bottom: true,
                ..Tiling::default()
            },
        ] {
            assert_eq!(
                FrameState::new(Decorations::Client { tiling }, false, false),
                FrameState::Plain,
            );
        }
        let client = Decorations::Client {
            tiling: Tiling::tiled(),
        };
        for (maximized, fullscreen) in [(true, false), (false, true), (true, true)] {
            let state = FrameState::new(client, maximized, fullscreen);
            assert_eq!(state, FrameState::MaximizedOrFullscreen);
            assert_eq!(state.inset(), FrameState::Floating.inset());
        }
    }

    #[test]
    fn compositor_adoption_never_overlays_a_retained_framework_shadow() {
        assert!(ShadowSource::may_request_native(false, true));
        assert!(!ShadowSource::may_request_native(true, true));
        assert!(!ShadowSource::may_request_native(false, false));
        assert!(!ShadowSource::may_request_native(true, false));
    }
}
