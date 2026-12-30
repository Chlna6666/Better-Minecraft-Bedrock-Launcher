//! GPU-only screen effects and their bounded quality budget.
use crate::{TextureAssetId, Vec3};
/// Shared effect-frame ABI, including three cascades and the native depth sample position.
pub(super) const FRAME_BYTES: u64 = 576;
pub(super) const SHADOW_CASCADE_COUNT: usize = 3;

/// Uniformly timed square frames laid out vertically in one immutable texture.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FlipbookTexture {
    /// Image in the SceneView texture table. Its height must be a multiple of its width.
    pub texture: TextureAssetId,
    /// Positive finite duration of each frame, in seconds.
    pub seconds_per_frame: f32,
}

/// Compositing used for transparent surfaces in the screen-effects renderer.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum ScreenTransparency {
    /// Resolve screen-space refraction and water animation at the nearest surface.
    #[default]
    Transmission,
    /// Composite all transparent materials back-to-front against opaque depth.
    AlphaBlend,
}

/// Application-owned shader stages using the screen pass bindings and frame layout.
/// Each provider type must return immutable artifacts for its lifetime.
pub trait ScreenShader: 'static {
    /// In layered MRT, opt into the front transparent sample in the albedo
    /// attachment. Negative R stores eye distance, GB the octahedral normal
    /// (G + 4 for glass). Ordered HDR blending and opaque depth are unchanged.
    const LAYERED_SURFACES: bool = false;

    /// Resolve fs_effects (including _ms, _froxel and _froxel_ms) and cs_froxel_inject.
    fn lookup(backend: gfx_core::BackendKind, entry: &str) -> Option<gfx_core::EmbeddedShader>;
}

/// Identifies a precompiled screen program in the renderer cache.
#[derive(Clone, Copy, Debug)]
pub struct ScreenProgram {
    pub(super) id: std::any::TypeId,
    pub(super) layered_id: std::any::TypeId,
    pub(super) layered_surfaces: bool,
    pub(super) parameters: [f32; 2],
    lookup: fn(gfx_core::BackendKind, &str) -> Option<gfx_core::EmbeddedShader>,
}

impl ScreenProgram {
    /// Scope the renderer and its pipelines to a single shader provider.
    pub fn new<S: ScreenShader>() -> Self {
        Self {
            id: std::any::TypeId::of::<(EffectsRenderer, S)>(),
            layered_id: std::any::TypeId::of::<(EffectsRenderer, S, ScreenTransparency)>(),
            layered_surfaces: S::LAYERED_SURFACES,
            parameters: [0.; 2],
            lookup: S::lookup,
        }
    }

    /// Application constants in the last two lanes of depth_sample_position.
    pub fn with_parameters(mut self, values: [f32; 2]) -> Self {
        self.parameters = values;
        self
    }

    fn binary(
        self,
        context: &gpui::RendererExtensionContext,
        stage: gfx_core::ShaderStage,
        entry: &str,
    ) -> gpui::Result<gfx_core::ShaderBinary> {
        let backend = context.backend_kind();
        let shader = (self.lookup)(backend, entry)
            .ok_or_else(|| anyhow::anyhow!("missing screen shader {entry} for {backend:?}"))?;
        Ok(shader.to_binary(stage, entry)?)
    }
}

impl PartialEq for ScreenProgram {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id && self.parameters == other.parameters
    }
}

/// Screen-space and atmospheric options. Disabled by default on ordinary SceneViews.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ScreenEffects {
    /// Optional application resolve. None uses the built-in environment and tone curve.
    pub shader: Option<ScreenProgram>,
    /// Enables screen-space reflections and their sky/environment fallback.
    pub reflections: bool,
    /// Enables water refraction, absorption, Fresnel reflection and animated wave normals.
    pub water: bool,
    /// Selects layered alpha blending or nearest-surface transmission.
    pub transparency: ScreenTransparency,
    /// Enables height-dependent participating-media integration.
    pub volumetric_fog: bool,
    /// Enables material-driven cloud volumes; requires a cloud texture.
    pub clouds: bool,
    /// Optional density/coverage material. Its alpha channel defines cloud coverage.
    pub cloud_texture: Option<TextureAssetId>,
    /// Optional animated water albedo. Sampling occurs in the screen resolve, not scene capture.
    pub water_texture: Option<FlipbookTexture>,
    /// Optional side/flow water albedo; falls back to `water_texture`.
    pub water_flow_texture: Option<FlipbookTexture>,
    /// Optional linear RGB background, replacing the analytic sky and celestial disk.
    pub background_color: Option<[f32; 3]>,
    /// Internal scene resolution relative to the element, in 0.25..=1.
    pub resolution_scale: f32,
    /// Linear exposure before tone mapping.
    pub exposure: f32,
    /// Atmospheric extinction per world unit, in 0..=1.
    pub fog_density: f32,
    /// Cloud layer base height in world units.
    pub cloud_height: f32,
    /// Absolute origin for origin-rebased scenes.
    pub world_origin: Vec3,
    /// Whether the camera is submerged in water.
    pub underwater: bool,
}
impl Default for ScreenEffects {
    fn default() -> Self {
        Self {
            shader: None,
            reflections: true,
            water: true,
            transparency: ScreenTransparency::Transmission,
            volumetric_fog: true,
            clouds: true,
            cloud_texture: None,
            water_texture: None,
            water_flow_texture: None,
            background_color: None,
            resolution_scale: 0.75,
            exposure: 1.,
            fog_density: 0.004,
            cloud_height: 192.33,
            world_origin: Vec3::ZERO,
            underwater: false,
        }
    }
}
impl ScreenEffects {
    pub(super) fn layered_surfaces(self) -> bool {
        self.transparency == ScreenTransparency::AlphaBlend
            && self.shader.is_some_and(|s| s.layered_surfaces)
    }

    pub(super) fn uses_water_effects(self) -> bool {
        self.water && (self.transparency == ScreenTransparency::Transmission || self.layered_surfaces())
    }

    pub(super) fn water_flipbooks(self) -> [Option<FlipbookTexture>; 2] {
        if self.transparency == ScreenTransparency::AlphaBlend && !self.layered_surfaces() {
            return [None; 2];
        }
        [
            self.water_texture.or(self.water_flow_texture),
            self.water_flow_texture.or(self.water_texture),
        ]
    }
    pub(super) fn has_water_animation(self) -> bool {
        self.uses_water_effects() && self.water_flipbooks()[0].is_some()
    }
    pub(super) fn texture_ids(self) -> [Option<TextureAssetId>; 3] {
        [
            self.cloud_texture,
            self.water_flipbooks()[0].map(|v| v.texture),
            self.water_flipbooks()[1].map(|v| v.texture),
        ]
    }
    pub(super) fn validate(self) -> gpui::Result<()> {
        if !self.resolution_scale.is_finite()
            || !(0.25..=1.).contains(&self.resolution_scale)
            || !self.exposure.is_finite()
            || self.exposure <= 0.
            || !self.fog_density.is_finite()
            || !(0. ..=1.).contains(&self.fog_density)
            || !self.cloud_height.is_finite()
            || !self.world_origin.length_squared().is_finite()
            || [self.water_texture, self.water_flow_texture]
                .into_iter()
                .flatten()
                .any(|strip| !strip.seconds_per_frame.is_finite() || strip.seconds_per_frame <= 0.)
            || self.background_color.is_some_and(|color| {
                color
                    .into_iter()
                    .any(|value| !value.is_finite() || value < 0.)
            })
        {
            anyhow::bail!(
                "screen effects require finite parameters and a normalized resolution scale"
            );
        }
        Ok(())
    }
}

mod compositor;
mod construction;
#[allow(dead_code)] // 3D resource-creation ABI is pending; layout/tests stay compiled.
mod froxel;
mod light_tiles;
mod renderer;
mod scene;
mod ssr_hiz;
mod targets;
mod textures;
pub(super) use renderer::EffectsRenderer;
