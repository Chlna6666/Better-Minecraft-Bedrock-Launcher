#[cfg(any(feature = "inspector", debug_assertions))]
use crate::Inspector;
use crate::diagnostics::performance_metrics::record_visibility;
use crate::element::{ElementIdStack, GlobalIdCache};
use crate::fast::layout_key::WindowLayout;
use crate::{
    Action, AnimatedFrame, AnyDrag, AnyElement, AnyImageCache, AnyTooltip, AnyView, App,
    AppContext, Arena, Asset, AsyncApp, AsyncWindowContext, AtlasTile, AvailableSpace,
    BackdropBlurDamagePlan, BackdropBlurStyle, Background, BorderStyle, Bounds, BoxShadow,
    Capslock, Context, Corners, CursorStyle, DevicePixels, DirtyRegion, DispatchActionListener,
    DispatchNodeId, DispatchTree, DisplayId, Edges, Effect, Entity, EntityId, EventEmitter,
    FileDropEvent, FontId, FramePhaseMetrics, Global, GlobalElementId, GlyphId, GpuSpecs,
    GpuiMemoryTrimLevel, Hsla, ImageMemoryTrimLevel, ImagePipelineConfig, ImagePixelFormat,
    InputHandler, IsZero, KeyBinding, KeyContext, KeyDownEvent, KeyEvent, Keystroke,
    KeystrokeEvent, LayoutFrameMetrics, LayoutId, LineLayoutFrameMetrics, LineLayoutIndex,
    Modifiers, ModifiersChangedEvent, MonochromeSprite, MonochromeSpriteSampling, MouseButton,
    MouseDownEvent, MouseEvent, MouseExitEvent, MouseMoveEvent, MouseUpEvent, PartialPresentMode,
    Path, Pixels, PlatformAtlas, PlatformDisplay, PlatformFrameRequest, PlatformFrameResult,
    PlatformInput, PlatformInputHandler, PlatformWindow, Point, PolychromeSprite,
    PresentationPacket, Quad, Render, RenderGlyphParams, RenderImage, RenderImageParams,
    RenderSvgParams, Replay, RetainedResourceTrimPolicy, SMOOTH_SVG_SCALE_FACTOR,
    SUBPIXEL_VARIANTS_Y, ScaledPixels, Scene, SceneFrameMetrics, Shadow, SharedString,
    SingleSubscriberSet, Size, StrikethroughStyle, Style, Subscription, TaffyLayoutEngine, Task,
    TextStyle, TextStyleRefinement, TransformationMatrix, Underline, UnderlineStyle,
    FrameDisposition, WindowTab, WindowTabRegistry, WindowTextSystem, WindowActivity, WindowVisibility,
    animation::{
        AnimationDriver, AnimationEngine, AnimationGroupId, AnimationGroupSample,
        AnimationParallel, AnimationSequence, AnimationStagger, merge_requested_drivers,
    },
    point,
    prelude::*,
    px, record_coalesced_refresh, record_dirty_region_metrics, record_first_frame_build_time,
    record_first_frame_layout_time, record_first_frame_paint_time,
    record_first_frame_prepaint_time, record_first_frame_scene_finish_time, record_frame_decision,
    record_frame_phase_metrics, record_frame_retained_capacity, record_image_drop,
    record_inactive_present_skip, record_layout_cache_metrics, record_layout_frame_metrics,
    record_retained_frame_skip, record_scene_frame_metrics, record_skipped_pointer_frame,
    record_dirty_to_present, record_frame_disposition,
    record_layout_recompute, record_runtime_state, rems, size, transparent_black,
};
use anyhow::{Context as _, Result, anyhow};
use collections::{FxHashMap, FxHashSet};
use derive_more::{Deref, DerefMut};
use itertools::FoldWhile::{Continue, Done};
use itertools::Itertools;
use parking_lot::RwLock;
use slotmap::SlotMap;
use smallvec::SmallVec;
#[cfg(test)]
use std::cmp;
use std::{
    any::{Any, TypeId},
    borrow::Cow,
    cell::{Cell, RefCell},
    fmt::{Debug, Display},
    hash::{Hash, Hasher},
    marker::PhantomData,
    mem,
    ops::Range,
    rc::Rc,
    sync::{
        Arc, Weak,
        atomic::{AtomicUsize, Ordering::SeqCst},
    },
    time::{Duration, Instant},
};
use util::post_inc;
use util::{ResultExt, measure};
use uuid::Uuid;
use raw_window_handle::{HandleError, HasDisplayHandle, HasWindowHandle};

mod action_bindings;
mod client_frame;
mod composite_layer;
mod content_mask;
pub(crate) mod debug_visualization;
#[cfg(test)]
mod dirty_region_tests;
mod dispatch;
mod display;
mod draw;
#[doc(hidden)]
pub use draw::RetainedSceneOracle;
mod draw_reuse;
mod element_context;
mod element_id;
#[doc(hidden)]
pub mod element_work;
mod element_states;
mod elements;
mod focus;
mod frame;
pub(crate) use frame::native_directory::NativeDirectoryNode;
pub(crate) mod native_occurrences;
mod frame_clock;
mod frame_lifecycle;
mod frame_scheduling;
mod handle;
mod hitbox;
mod id;
mod input;
#[cfg(any(feature = "inspector", debug_assertions))]
mod inspector;
mod key_dispatch;
mod layout;
mod lifecycle;
mod map_atlas;
mod observers;
mod open;
mod options;
mod paint;
mod paint_resources;
mod platform_actions;
mod platform_events;
mod prompts;
mod properties;
#[cfg(feature = "visual-test-svg")]
mod svg_snapshot;
#[cfg(feature = "visual-test-svg")]
pub use svg_snapshot::{SvgLabels, SvgStep};
pub(crate) mod scroll_dependencies;
pub(crate) mod scroll_paint;
pub(crate) mod scroll_rows;
pub(crate) mod scroll_views;
mod state;
mod view_retention;
mod view_splice;
mod tab_stop;
#[cfg(test)]
mod tests;
mod titlebar;
mod tooltip;

pub use content_mask::ContentMask;
pub use debug_visualization::{DebugFrameOverlayMode, WindowDebugVisualization};
use dispatch::{log_timed_gpui_event, platform_input_name};
pub use element_id::ElementId;
pub(crate) use focus::{
    AnyWindowFocusListener, ElementArenaScope, FocusMap, WindowFocusEvent, with_element_arena,
};
pub use focus::{
    ArenaClearNeeded, DismissEvent, FocusHandle, FocusId, FocusOutEvent, Focusable, ManagedView,
    WeakFocusHandle,
};
use frame::{
    DIRTY_REGION_FULL_REDRAW_RATIO, WINDOW_LIGHT_TRIM_IDLE_FRAMES, WINDOW_STRONG_TRIM_IDLE_FRAMES,
};
pub(crate) use frame::{
    DeferredDraw, Frame, LayerFrame, Paint, PaintGeometry, PaintIndex, PrepaintStateIndex,
    RetainedPaintContext, RetainedSceneSegment, RecordSplicePlan, SpliceSource,
};
#[cfg(test)]
pub(crate) use frame::SceneLayers;
pub(crate) use view_splice::ViewSplice;
pub(crate) use view_retention::{
    RetainedViewRecord, StateAccessBlocks, ViewRebuild, ViewRetentionSlot,
};
pub use frame_clock::FrameClock;
use frame_clock::{FrameClockRequest, FrameClockState, ReceivedPlatformFrame};
#[cfg(test)]
use frame_lifecycle::FrameCompletion;
use frame_lifecycle::{FrameWatchdog, WindowFrameThrottle};
pub use handle::{AnyWindowHandle, WindowHandle};
pub(crate) use hitbox::{
    CursorStyleRequest, HitTest, MouseListener, TooltipBounds, TooltipRequest, TooltipTrigger,
};
pub use hitbox::{Hitbox, HitboxBehavior, HitboxId, TooltipId, WindowControlArea};
pub use id::WindowId;
pub use lifecycle::DispatchPhase;
pub(crate) use lifecycle::{
    AnyObserver, FrameCallback, WindowInvalidator, ignore_window_not_found,
};
#[doc(hidden)]
pub use open::DEFAULT_WINDOW_SIZE;
pub use options::*;
pub(crate) use paint::{GlyphPaintContext, GlyphPaintRequest};
pub use paint::{GlyphTransform, PaintQuad, ShapedGlyphPaint, fill, outline, quad};
pub use paint_resources::{ImagePaintProgress, ImagePaintRequest, ImageSampling};
pub use prompts::*;
pub use state::{DispatchEventResult, Window};
use state::{
    AnimatedImageSlotKey, DirtyFrameDiagnostics, FrameGenerationStats,
    ImagePaintTileCacheKey, LayoutCacheFrameMetrics, ModifierState, PendingInput,
};
pub(crate) use state::{DrawPhase, ViewBoundsFrame, ViewDirtyScope};
pub(crate) use tab_stop::*;
pub use titlebar::TitlebarGesture;
#[cfg(any(target_os = "linux", target_os = "freebsd"))]
#[doc(hidden)]
pub use titlebar::rasterize_platform_title;
use titlebar::{
    glyph_device_origin, resize_edge_cursor_style, resize_edge_hit_test, svg_paint_bounds,
    svg_raster_size,
};
