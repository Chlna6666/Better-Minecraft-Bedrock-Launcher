use crate::{
    BackdropBlurDamagePlan, Bounds, ScaledPixels, Scene, SceneAnimationCompletion,
    SceneAnimationId, SceneAnimationTimeline, SceneAnimationValue, TransitionProperty,
};
use collections::{FxHashMap, FxHashSet};
use futures::{StreamExt, channel::mpsc, stream::Stream};
use parking_lot::Mutex;
use smallvec::SmallVec;
use std::sync::Arc;
use std::time::Duration;
use std::time::Instant;

const MAX_DIRTY_RECTS: usize = 128;

#[derive(Debug, Copy, Clone, Eq, PartialEq, Default)]
pub(crate) enum UiCommitRequest {
    #[default]
    None,
    /// Run UI-owned timelines, rebuilding the scene only if they invalidate it.
    AnimationTick,
    Required,
}

#[derive(Debug, Copy, Clone, Eq, PartialEq, Default)]
pub(crate) enum PresentationRequest {
    #[default]
    None,
    /// A cadence request; if the animation tick produced no pixels, it may be dropped.
    AnimationTick,
    /// An independent WSI, user or renderer request that must not be dropped.
    Required,
}

/// One coalesced platform wake-up containing two independent work domains.
///
/// UI commit and presentation are intentionally represented as separate request types rather than
/// two rendering-policy booleans. The platform may transport them together today, but neither
/// domain is defined in terms of the other.
#[derive(Debug, Copy, Clone, Eq, PartialEq, Default)]
#[doc(hidden)]
pub struct PlatformFrameRequest {
    ui_commit: UiCommitRequest,
    presentation: PresentationRequest,
}

impl PlatformFrameRequest {
    /// Wake the UI animation owner without forcing render/layout of a clean scene.
    /// Native compositor continuations use `presentation()` instead.
    pub(crate) const fn animation_tick() -> Self {
        Self {
            ui_commit: UiCommitRequest::AnimationTick,
            presentation: PresentationRequest::AnimationTick,
        }
    }

    #[doc(hidden)]
    pub const fn ui_commit() -> Self {
        Self {
            ui_commit: UiCommitRequest::Required,
            presentation: PresentationRequest::None,
        }
    }

    #[doc(hidden)]
    pub const fn presentation() -> Self {
        Self {
            ui_commit: UiCommitRequest::None,
            presentation: PresentationRequest::Required,
        }
    }

    #[doc(hidden)]
    pub const fn ui_commit_and_presentation() -> Self {
        Self {
            ui_commit: UiCommitRequest::Required,
            presentation: PresentationRequest::Required,
        }
    }

    /// Whether the UI owner must process this wake before native presentation continues.
    /// Only `ui_rebuild_required()` forces rebuilding an otherwise clean scene.
    #[doc(hidden)]
    pub const fn ui_commit_required(self) -> bool {
        !matches!(self.ui_commit, UiCommitRequest::None)
    }

    /// Whether the caller explicitly requires a scene rebuild, rather than just a UI tick.
    #[doc(hidden)]
    pub const fn ui_rebuild_required(self) -> bool {
        matches!(self.ui_commit, UiCommitRequest::Required)
    }

    #[doc(hidden)]
    pub const fn presentation_required(self) -> bool {
        !matches!(self.presentation, PresentationRequest::None)
    }

    /// A pure animation cadence wake may update UI state without issuing a GPU frame.
    /// Never suppress an explicit/merged present: its source may be WSI exposure,
    /// an external renderer, or another untracked visual dependency.
    pub(crate) const fn resolve_animation_presentation(self, visual_changed: bool) -> Self {
        if visual_changed || !matches!(self.presentation, PresentationRequest::AnimationTick) {
            return self;
        }
        Self {
            ui_commit: self.ui_commit,
            presentation: PresentationRequest::None,
        }
    }

    #[doc(hidden)]
    pub const fn is_presentation_only(self) -> bool {
        self.presentation_required() && !self.ui_commit_required()
    }

    #[doc(hidden)]
    pub const fn requires_frame(self) -> bool {
        self.ui_commit_required() || self.presentation_required()
    }

    #[doc(hidden)]
    pub const fn merge(self, request: Self) -> Self {
        Self {
            ui_commit: if self.ui_rebuild_required() || request.ui_rebuild_required() {
                UiCommitRequest::Required
            } else if self.ui_commit_required() || request.ui_commit_required() {
                UiCommitRequest::AnimationTick
            } else {
                UiCommitRequest::None
            },
            presentation: if matches!(self.presentation, PresentationRequest::Required)
                || matches!(request.presentation, PresentationRequest::Required)
            {
                PresentationRequest::Required
            } else if self.presentation_required() || request.presentation_required() {
                PresentationRequest::AnimationTick
            } else {
                PresentationRequest::None
            },
        }
    }
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[doc(hidden)]
pub enum PlatformFrameResult {
    /// The platform submitted this packet to its renderer before returning.
    Submitted,
    /// The compositor accepted the packet for later presentation.
    Queued,
    Deferred,
}

/// A frame clock selects eligible rendering opportunities. GPU readiness is
/// intentionally separate: a swapchain credit alone is not a display tick.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[doc(hidden)]
pub enum FrameSource {
    #[cfg(any(target_os = "windows", test))]
    Compositor,
    #[cfg(any(target_os = "linux", target_os = "freebsd", test))]
    Wayland,
    #[cfg(any(target_os = "linux", target_os = "freebsd", test))]
    PresentMsc,
    #[cfg(any(target_os = "macos", test))]
    DisplayLink,
    TimerFallback,
}

#[derive(Clone, Copy, Debug)]
#[doc(hidden)]
pub struct FrameSignal {
    pub source: FrameSource,
    pub at: Instant,
}

/// Tracks a fixed-rate deadline while preserving phase on native display ticks.
#[derive(Clone, Copy, Debug, Default)]
#[doc(hidden)]
pub struct FrameCadence {
    pub(crate) interval: Option<Duration>,
    anchor: Option<Instant>,
}

impl FrameCadence {
    #[doc(hidden)]
    pub fn interval(self) -> Option<Duration> {
        self.interval
    }

    #[doc(hidden)]
    pub fn set_interval(&mut self, interval: Option<Duration>) {
        if self.interval != interval {
            self.interval = interval;
            self.anchor = None;
        }
    }

    #[doc(hidden)]
    pub fn deadline(self) -> Option<Instant> {
        self.interval
            .zip(self.anchor)
            .map(|(interval, anchor)| anchor + interval)
    }

    /// Select and advance a UI frame before layout. Geometry transactions may
    /// bypass pacing, and deliberately reset rather than accumulate phase.
    #[doc(hidden)]
    pub fn claim(&mut self, now: Instant, signal: FrameSignal, bypass: bool) -> bool {
        let tick = signal.at;
        let tolerance = match signal.source {
            #[cfg(any(target_os = "linux", target_os = "freebsd", test))]
            FrameSource::Wayland => Duration::from_millis(1),
            FrameSource::TimerFallback => Duration::from_micros(1),
            _ => Duration::from_micros(500),
        };
        let tolerance = self.interval.unwrap_or_default().min(tolerance * 8) / 8;
        if !bypass && self.deadline().is_some_and(|deadline| {
            deadline.saturating_duration_since(tick) > tolerance
        }) {
            return false;
        }
        *self = self.record(now, (!bypass).then_some(tick));
        true
    }

    #[doc(hidden)]
    pub fn is_due(self, now: Instant, display_tick: Option<Instant>) -> bool {
        self.deadline().is_none_or(|deadline| match display_tick {
            // Native callbacks are timestamped on wake, not at scanout. Permit
            // small dispatch jitter while retaining the deadline phase. Bound
            // tolerance relative to the requested cap to avoid accumulating lead.
            Some(tick) => {
                let tolerance = self.interval.unwrap_or_default() / 8;
                deadline.saturating_duration_since(tick)
                    <= tolerance.min(Duration::from_micros(500))
            }
            None => now >= deadline,
        })
    }

    #[doc(hidden)]
    pub fn record(self, now: Instant, display_tick: Option<Instant>) -> Self {
        let anchor = match display_tick {
            Some(tick) => self
                .deadline()
                .zip(self.interval)
                // Carry fractional refresh periods forward. After a stall,
                // start a new phase instead of catching up on missed frames.
                .filter(|&(deadline, interval)| tick.saturating_duration_since(deadline) < interval)
                .map_or(tick, |(deadline, _)| deadline),
            None => now,
        };
        Self {
            anchor: Some(anchor),
            ..self
        }
    }
}

impl PlatformFrameResult {
    #[doc(hidden)]
    pub const fn is_accepted(self) -> bool {
        matches!(self, Self::Submitted | Self::Queued)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct DirtyRect {
    pub(crate) bounds: Bounds<ScaledPixels>,
}

impl DirtyRect {
    pub(crate) fn new(bounds: Bounds<ScaledPixels>) -> Option<Self> {
        (!bounds.is_empty()).then_some(Self { bounds })
    }

    // Most pairs in a fragmented region are disjoint. Reject them using the
    // endpoints before constructing a clipped rectangle or splitting strips.
    #[inline]
    fn overlaps(&self, other: &Self) -> bool {
        let a = self.bounds;
        let b = other.bounds;
        a.origin.x.0 < b.right().0 && b.origin.x.0 < a.right().0
            && a.origin.y.0 < b.bottom().0 && b.origin.y.0 < a.bottom().0
    }

    pub(crate) fn area(&self) -> f32 {
        f64::from(self.bounds.size.width) as f32 * f64::from(self.bounds.size.height) as f32
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct DirtyRegion {
    rects: SmallVec<[DirtyRect; 8]>,
    full: bool,
}

impl DirtyRegion {
    pub(crate) fn empty() -> Self {
        Self::default()
    }

    #[allow(dead_code)]
    pub(crate) fn full(bounds: Bounds<ScaledPixels>) -> Self {
        let mut region = Self {
            rects: SmallVec::new(),
            full: true,
        };
        region.push(bounds);
        region
    }

    pub(crate) fn push(&mut self, bounds: Bounds<ScaledPixels>) {
        let Some(rect) = DirtyRect::new(bounds) else {
            return;
        };
        if self.full && !self.rects.is_empty() {
            let combined = self.union_bounds().unwrap().union(&rect.bounds);
            self.rects.clear();
            self.rects.push(DirtyRect { bounds: combined });
            return;
        }

        // A separate rectangle or one fully covered by a previous rectangle
        // needs no split storage. Preserve the exact disjoint union for partial overlap.
        let first_overlap = self.rects.iter().enumerate().find_map(|(index, existing)| {
            if !rect.overlaps(existing) {
                return None;
            }
            let overlap = rect.bounds.intersect(&existing.bounds);
            (!overlap.is_empty()).then_some((index, overlap))
        });
        match first_overlap {
            None => self.insert_disjoint(rect),
            Some((_, overlap)) if overlap == rect.bounds => return,
            Some((index, overlap)) => {
                let mut first = SmallVec::<[DirtyRect; 8]>::new();
                let mut second = SmallVec::<[DirtyRect; 8]>::new();
                let mut pending = &mut first;
                let mut next = &mut second;
                Self::append_uncovered(rect, overlap, pending);
                for existing in &self.rects[index + 1..] {
                    if pending.is_empty() {
                        break;
                    }
                    if !pending.iter().any(|candidate| candidate.overlaps(existing)) {
                        continue;
                    }
                    for candidate in pending.drain(..) {
                        let overlap = candidate.bounds.intersect(&existing.bounds);
                        Self::append_uncovered(candidate, overlap, next);
                    }
                    std::mem::swap(&mut pending, &mut next);
                }
                for strip in pending.drain(..) {
                    self.insert_disjoint(strip);
                }
            }
        }
        if self.rects.len() > MAX_DIRTY_RECTS
            && let Some(bounds) = self.union_bounds()
        {
            // The bounded fallback is conservative but never omits changed pixels.
            self.rects.clear();
            self.rects.push(DirtyRect { bounds });
        }
    }

    fn append_uncovered(
        rect: DirtyRect,
        overlap: Bounds<ScaledPixels>,
        strips: &mut SmallVec<[DirtyRect; 8]>,
    ) {
        if overlap.is_empty() {
            strips.push(rect);
            return;
        }
        let b = rect.bounds;
        let x0 = b.left().0;
        let y0 = b.top().0;
        let x1 = b.right().0;
        let y1 = b.bottom().0;
        let ox0 = overlap.left().0;
        let oy0 = overlap.top().0;
        let ox1 = overlap.right().0;
        let oy1 = overlap.bottom().0;
        // Horizontal strips above/below the overlap, then left/right strips
        // within its vertical interval. The four pieces remain disjoint.
        for (left, top, right, bottom) in [
            (x0, y0, x1, oy0),
            (x0, oy1, x1, y1),
            (x0, oy0, ox0, oy1),
            (ox1, oy0, x1, oy1),
        ] {
            if right > left && bottom > top {
                strips.push(DirtyRect {
                    bounds: Bounds::new(
                        crate::point(ScaledPixels(left), ScaledPixels(top)),
                        crate::size(ScaledPixels(right - left), ScaledPixels(bottom - top)),
                    ),
                });
            }
        }
    }

    fn insert_disjoint(&mut self, mut rect: DirtyRect) {
        // Only adjacencies involving the new rectangle can have changed.
        while let Some(index) = self.rects.iter().position(|other| {
            let a = rect.bounds;
            let b = other.bounds;
            (a.origin.y == b.origin.y && a.size.height == b.size.height
                && (a.right() == b.left() || b.right() == a.left()))
                || (a.origin.x == b.origin.x && a.size.width == b.size.width
                    && (a.bottom() == b.top() || b.bottom() == a.top()))
        }) {
            rect.bounds = rect.bounds.union(&self.rects.swap_remove(index).bounds);
        }
        self.rects.push(rect);
    }

    /// Accumulates damage from a presentation packet that has not reached the surface yet.
    pub(crate) fn merge_from(&mut self, previous: &Self) {
        self.full |= previous.full;
        for rect in &previous.rects {
            self.push(rect.bounds);
        }
    }

    pub(crate) fn mark_full(&mut self, bounds: Bounds<ScaledPixels>) {
        self.full = true;
        self.rects.clear();
        self.push(bounds);
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.rects.is_empty()
    }

    pub(crate) fn is_full(&self) -> bool {
        self.full
    }

    pub(crate) fn rects(&self) -> &[DirtyRect] {
        &self.rects
    }

    pub(crate) fn rect_count(&self) -> usize {
        self.rects.len()
    }

    pub(crate) fn union_bounds(&self) -> Option<Bounds<ScaledPixels>> {
        self.rects
            .iter()
            .map(|rect| rect.bounds)
            .reduce(|bounds, rect| bounds.union(&rect))
    }

    pub(crate) fn area(&self) -> f32 {
        self.rects.iter().map(DirtyRect::area).sum()
    }

    pub(crate) fn coalesce_if_large(
        &mut self,
        viewport: Bounds<ScaledPixels>,
        max_partial_area_ratio: f32,
    ) {
        if self.full || self.rects.is_empty() {
            return;
        }

        let viewport_area =
            f64::from(viewport.size.width) as f32 * f64::from(viewport.size.height) as f32;
        if viewport_area <= 0.0 || self.area() <= viewport_area * max_partial_area_ratio {
            return;
        }

        self.mark_full(viewport);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        AnimationDriver, AnimationEngine, AnimationSpec, Easing, ElementId, GlobalElementId, Point,
        TransitionProperty, bounds, size,
    };
    use std::time::Duration;

    fn geometry_packet_for_merge(extent: (u32, u32), epoch: u64, scale: f32) -> PresentationPacket {
        PresentationPacket::new(
            Arc::new(crate::window::Paint::new(
                crate::Scene::default(),
                crate::window::PaintGeometry {
                    layout_extent: Some(extent),
                    layout_epoch: epoch,
                    scale_factor: scale,
                },
            )),
            [],
            [],
            Instant::now(),
            DirtyRegion::empty(),
            BackdropBlurDamagePlan::default(),
            PartialPresentMode::Partial,
        )
    }

    #[test]
    fn superseding_pending_resize_uses_new_geometry_not_stale_damage_coordinates() {
        let mut old = geometry_packet_for_merge((400, 300), 7, 1.0);
        old.dirty_region.push(rect(390.0, 10.0));
        let mut new = geometry_packet_for_merge((800, 600), 8, 1.0);
        new.merge_pending_damage_from(&old);
        assert!(new.dirty_region.is_full());
        assert_eq!(new.dirty_region.area(), 800.0 * 600.0);
        assert_eq!(new.partial_present_mode, PartialPresentMode::FullRedraw);
        assert!(new.force_full_backdrop_blur_refresh);
        // A third UI generation must not accidentally replace the NEW full
        // extent with old layout-local rectangles when the GPU owner coalesces.
        let mut newest = geometry_packet_for_merge((900, 700), 9, 1.0);
        newest.merge_pending_damage_from(&new);
        assert!(newest.dirty_region.is_full());
        assert_eq!(newest.dirty_region.area(), 900.0 * 700.0);
    }

    #[test]
    fn same_extent_new_layout_epoch_preserves_partial_pending_damage() {
        let mut old = geometry_packet_for_merge((400, 300), 7, 1.0);
        old.dirty_region.push(rect(4.0, 11.0));
        let mut new = geometry_packet_for_merge((400, 300), 8, 1.0);
        new.merge_pending_damage_from(&old);
        assert!(!new.dirty_region.is_full());
        assert_eq!(new.dirty_region.area(), 110.0);
        assert!(!new.force_full_backdrop_blur_refresh);
        assert_eq!(new.partial_present_mode, PartialPresentMode::Partial);
    }

    #[test]
    fn superseded_full_present_barrier_survives_local_commit() {
        let mut previous = geometry_packet_for_merge((400, 300), 7, 1.0);
        previous.partial_present_mode = PartialPresentMode::FullRedraw;
        previous.dirty_region.push(rect(0.0, 10.0));
        let mut latest = geometry_packet_for_merge((400, 300), 8, 1.0);
        latest.dirty_region.push(rect(20.0, 10.0));
        latest.merge_pending_damage_from(&previous);
        assert_eq!(latest.partial_present_mode, PartialPresentMode::FullRedraw);
        assert_eq!(latest.dirty_region.area(), 200.0);
        assert!(!latest.dirty_region.is_full(), "native present and retained raster damage stay independent");
    }

    #[test]
    fn same_pixel_extent_dpi_change_requires_full_pending_refresh() {
        let mut old = geometry_packet_for_merge((400, 300), 7, 1.0);
        old.dirty_region.push(rect(2.0, 5.0));
        let mut new = geometry_packet_for_merge((400, 300), 8, 1.25);
        new.merge_pending_damage_from(&old);
        assert!(new.dirty_region.is_full());
        assert_eq!(new.dirty_region.area(), 400.0 * 300.0);
        assert!(new.force_full_backdrop_blur_refresh);
    }

    #[test]
    fn presentation_tick_candidate_shares_immutable_animation_dependencies() {
        let committed = PresentationPacket::new(
            Arc::new(crate::window::Paint::new(
                crate::Scene::default(),
                crate::window::PaintGeometry::default(),
            )),
            [],
            [],
            Instant::now(),
            DirtyRegion::empty(),
            BackdropBlurDamagePlan::default(),
            PartialPresentMode::FullRedraw,
        );
        let mut pending = committed.clone();
        assert!(Arc::ptr_eq(&committed.paint, &pending.paint));
        assert!(Arc::ptr_eq(
            &committed.grouped_visual_animation_ids,
            &pending.grouped_visual_animation_ids,
        ));
        assert!(Arc::ptr_eq(
            &committed.scene_animation_ids,
            &pending.scene_animation_ids,
        ));
        pending.dirty_region.push(rect(1.0, 5.0));
        assert!(committed.dirty_region.is_empty());
        assert!(!pending.dirty_region.is_empty());
    }

    fn rect(x: f32, width: f32) -> Bounds<ScaledPixels> {
        bounds(
            Point {
                x: ScaledPixels(x),
                y: ScaledPixels(0.0),
            },
            size(ScaledPixels(width), ScaledPixels(10.0)),
        )
    }

    #[test]
    fn unchanged_animation_cadence_does_not_force_a_swapchain_present() {
        let cadence = PlatformFrameRequest::animation_tick();
        assert!(cadence.ui_commit_required());
        assert!(cadence.presentation_required());
        let resolved = cadence.resolve_animation_presentation(false);
        assert!(
            resolved.ui_commit_required(),
            "the UI tick must still progress"
        );
        assert!(!resolved.presentation_required(), "no pixels changed");
        assert!(
            resolved.requires_frame(),
            "the UI callback was not discarded"
        );
    }

    #[test]
    fn merged_wsi_or_explicit_present_survives_idle_animation_cadence() {
        let wsi = PlatformFrameRequest::presentation();
        let merged = PlatformFrameRequest::animation_tick().merge(wsi);
        let resolved = merged.resolve_animation_presentation(false);
        assert!(
            resolved.presentation_required(),
            "explicit WSI present is mandatory"
        );
        assert!(resolved.ui_commit_required(), "the animation tick is not lost");
        assert!(
            wsi.resolve_animation_presentation(false)
                .presentation_required()
        );
        assert!(
            PlatformFrameRequest::ui_commit_and_presentation()
                .resolve_animation_presentation(false)
                .presentation_required()
        );
    }

    #[test]
    fn animation_with_damage_preserves_present_cadence() {
        let cadence = PlatformFrameRequest::animation_tick();
        let resolved = cadence.resolve_animation_presentation(true);
        assert!(resolved.presentation_required());
        assert!(resolved.ui_commit_required());
    }

    #[test]
    fn merges_transitively_connected_damage() {
        let mut region = DirtyRegion::empty();
        region.push(rect(0.0, 10.0));
        region.push(rect(20.0, 10.0));
        region.push(rect(5.0, 20.0));

        assert_eq!(region.rect_count(), 1);
        assert_eq!(region.union_bounds(), Some(rect(0.0, 30.0)));
    }

    #[test]
    fn overlapping_cross_damage_does_not_invalidate_bounding_box_corners() {
        let mut region = DirtyRegion::empty();
        region.push(bounds(
            Point {
                x: ScaledPixels(0.0),
                y: ScaledPixels(40.0),
            },
            size(ScaledPixels(100.0), ScaledPixels(20.0)),
        ));
        region.push(bounds(
            Point {
                x: ScaledPixels(40.0),
                y: ScaledPixels(0.0),
            },
            size(ScaledPixels(20.0), ScaledPixels(100.0)),
        ));

        assert_eq!(region.area(), 3600.0);
        assert_eq!(region.rect_count(), 3);
        assert_eq!(
            region.union_bounds(),
            Some(bounds(
                Point {
                    x: ScaledPixels(0.0),
                    y: ScaledPixels(0.0)
                },
                size(ScaledPixels(100.0), ScaledPixels(100.0)),
            ))
        );
    }

    #[test]
    fn repeated_identical_damage_is_not_double_counted() {
        let mut region = DirtyRegion::empty();
        region.push(rect(12.0, 16.0));
        region.push(rect(12.0, 16.0));
        assert_eq!(region.area(), 160.0);
        assert_eq!(region.rect_count(), 1);
    }

    #[test]
    fn coalesced_damage_keeps_earliest_request_until_first_submission() {
        use crate::diagnostics::gpu_owner::phases;
        let start = Instant::now();
        let mut earlier = empty_presentation_packet(start);
        earlier.dirty_started_at = Some(start);
        let mut newer = empty_presentation_packet(start);
        newer.dirty_started_at = Some(start + Duration::from_millis(1));
        newer.merge_pending_damage_from(&earlier);
        assert_eq!(newer.dirty_started_at, Some(start));
        phases::start(start);
        newer.consume_submitted_damage();
        assert!(phases::finish(Instant::now()).unwrap().dirty_to_submit_us.is_some());
        phases::start(Instant::now());
        newer.consume_submitted_damage();
        assert!(phases::finish(Instant::now()).unwrap().dirty_to_submit_us.is_none());
    }

    #[test]
    fn merging_queued_packet_damage_preserves_both_scenes() {
        let frame_time = Instant::now();
        let mut previous_damage = DirtyRegion::empty();
        previous_damage.push(rect(0.0, 10.0));
        let mut latest_damage = DirtyRegion::empty();
        latest_damage.push(rect(20.0, 10.0));
        let previous = PresentationPacket::new(
            std::sync::Arc::new(crate::window::Paint::new(
                crate::Scene::default(),
                crate::window::PaintGeometry {
                    scale_factor: 1.0,
                    ..Default::default()
                },
            )),
            [],
            [],
            frame_time,
            previous_damage,
            BackdropBlurDamagePlan::default(),
            PartialPresentMode::FullRedraw,
        );
        let mut latest = PresentationPacket::new(
            std::sync::Arc::new(crate::window::Paint::new(
                crate::Scene::default(),
                crate::window::PaintGeometry {
                    scale_factor: 1.0,
                    ..Default::default()
                },
            )),
            [],
            [],
            frame_time,
            latest_damage,
            BackdropBlurDamagePlan::default(),
            PartialPresentMode::FullRedraw,
        );

        latest.merge_pending_damage_from(&previous);

        assert_eq!(latest.dirty_region.union_bounds(), Some(rect(0.0, 30.0)));
    }

    fn empty_presentation_packet(now: Instant) -> PresentationPacket {
        PresentationPacket::new(
            std::sync::Arc::new(crate::window::Paint::new(
                crate::Scene::default(),
                crate::window::PaintGeometry {
                    scale_factor: 1.0,
                    ..Default::default()
                },
            )),
            [],
            [],
            now,
            DirtyRegion::empty(),
            BackdropBlurDamagePlan::default(),
            PartialPresentMode::FullRedraw,
        )
    }

    #[test]
    fn presentation_packet_deadline_tracks_successful_submission_and_frame_limit() {
        let now = Instant::now();
        let interval = Duration::from_millis(20);
        let mut packet = empty_presentation_packet(now);
        packet.set_frame_interval(Some(interval));
        assert_eq!(packet.presentation_deadline(), None);
        assert!(packet.presentation_is_due(now, None));
        packet.record_presentation(now);
        assert_eq!(packet.presentation_deadline(), Some(now + interval));
        assert!(!packet.presentation_is_due(now + interval - Duration::from_nanos(1), None));
        assert!(packet.presentation_is_due(now + interval, None));
        packet.set_frame_interval(None);
        assert_eq!(packet.presentation_deadline(), None);
        assert!(packet.presentation_is_due(now, None));
    }

    #[test]
    fn presentation_packet_keeps_120_fps_phase_on_a_165_hz_display() {
        let now = Instant::now();
        let interval = Duration::from_secs(1) / 120;
        let refresh = Duration::from_secs(1) / 165;
        let mut packet = empty_presentation_packet(now);
        packet.set_frame_interval(Some(interval));
        packet.record_presentation(now);

        let mut presented = 1;
        for refresh_index in 1..165 {
            let tick = now + refresh * refresh_index;
            if packet.presentation_is_due(tick, Some(tick)) {
                packet.record_display_presentation(tick);
                presented += 1;
            }
        }
        assert_eq!(presented, 120);

        let after_stall = now + Duration::from_secs(2);
        packet.record_display_presentation(after_stall);
        assert_eq!(packet.presentation_deadline(), Some(after_stall + interval));
    }

    #[test]
    fn all_native_frame_sources_share_pre_layout_selection() {
        let start = Instant::now();
        let refresh = Duration::from_secs(1) / 240;
        let cap = Duration::from_secs(1) / 120;
        for source in [FrameSource::Compositor, FrameSource::Wayland,
            FrameSource::PresentMsc, FrameSource::DisplayLink, FrameSource::TimerFallback] {
            let mut cadence = FrameCadence::default();
            cadence.set_interval(Some(cap));
            let mut accepted = 0;
            for n in 0..240 {
                let at = start + refresh * n;
                if cadence.claim(at, FrameSignal { source, at }, false) {
                    accepted += 1;
                }
            }
            // Timer slots also need a tiny tolerance for integer-ns rounding.
            assert_eq!(accepted, 120, "{source:?}");
            let at = start + refresh * 240;
            assert!(cadence.claim(at, FrameSignal { source, at }, true));
        }
    }

    #[test]
    fn changing_cap_discards_the_previous_phase() {
        let start = Instant::now();
        let mut cadence = FrameCadence::default();
        cadence.set_interval(Some(Duration::from_millis(100)));
        cadence = cadence.record(start, Some(start));
        assert!(!cadence.is_due(start, Some(start)));
        cadence.set_interval(Some(Duration::from_millis(10)));
        assert!(cadence.is_due(start, Some(start)));
        cadence = cadence.record(start, Some(start));
        cadence.set_interval(Some(Duration::from_millis(10)));
        assert!(!cadence.is_due(start, Some(start)));
        cadence.set_interval(None);
        assert!(cadence.deadline().is_none());
    }

    #[test]
    fn native_display_cadence_preserves_the_120_fps_cap_across_refresh_rates() {
        let start = Instant::now();
        let interval = Duration::from_nanos(1_000_000_000_u64.div_ceil(120));
        for refresh_rate in [60_u32, 120, 144, 165, 240] {
            let mut cadence = FrameCadence {
                interval: Some(interval),
                ..FrameCadence::default()
            };
            let mut accepted = 0;
            let mut previous = None;
            let refresh = Duration::from_secs_f64(1.0 / f64::from(refresh_rate));
            let max_gap = if refresh_rate <= 120 {
                refresh
            } else {
                interval + refresh
            };
            for index in 0..refresh_rate {
                let tick =
                    start + Duration::from_secs_f64(f64::from(index) / f64::from(refresh_rate));
                // Vary event delivery time enough to cross a display refresh.
                let now = tick + Duration::from_millis(u64::from(index % 6));
                if cadence.is_due(now, Some(tick)) {
                    if let Some(previous) = previous {
                        assert!(tick - previous <= max_gap + Duration::from_nanos(1));
                    }
                    cadence = cadence.record(now, Some(tick));
                    previous = Some(tick);
                    accepted += 1;
                }
            }
            assert_eq!(accepted, refresh_rate.min(120), "{refresh_rate} Hz");
        }
    }

    #[test]
    fn damage_crossing_several_rectangles_keeps_disjoint_coverage() {
        let at = |x, y, width, height| {
            Bounds::new(
                crate::point(ScaledPixels(x), ScaledPixels(y)),
                crate::size(ScaledPixels(width), ScaledPixels(height)),
            )
        };
        let mut region = DirtyRegion::empty();
        region.push(at(1.0, 0.0, 2.0, 8.0));
        region.push(at(5.0, 0.0, 2.0, 8.0));
        region.push(at(0.0, 3.0, 8.0, 2.0));
        for y in 0..8 {
            for x in 0..8 {
                let pixel = at(x as f32, y as f32, 1.0, 1.0);
                let covers = region.rects().iter().filter(|rect| rect.bounds.intersects(&pixel)).count();
                let expected = matches!(x, 1 | 2 | 5 | 6) || matches!(y, 3 | 4);
                assert_eq!(covers, usize::from(expected), "pixel ({x}, {y})");
            }
        }
    }

    #[test]
    fn bounds_fragmented_damage_metadata() {
        let mut region = DirtyRegion::empty();
        for index in 0..=MAX_DIRTY_RECTS {
            region.push(rect(index as f32 * 20.0, 5.0));
        }

        assert_eq!(region.rect_count(), 1);
        assert_eq!(
            region.union_bounds(),
            Some(rect(0.0, MAX_DIRTY_RECTS as f32 * 20.0 + 5.0))
        );
    }

    #[test]
    fn animation_tick_keeps_ui_ownership_without_forcing_rebuild() {
        let tick = PlatformFrameRequest::animation_tick();
        assert!(tick.ui_commit_required());
        assert!(!tick.ui_rebuild_required());
        assert!(!tick.is_presentation_only());
        let tick_with_present = PlatformFrameRequest {
            ui_commit: UiCommitRequest::AnimationTick,
            presentation: PresentationRequest::Required,
        };
        assert_eq!(
            tick.merge(PlatformFrameRequest::presentation()),
            tick_with_present,
        );
        assert_eq!(
            PlatformFrameRequest::presentation().merge(tick),
            tick_with_present,
        );
        let merged = tick.merge(PlatformFrameRequest::ui_commit());
        assert!(merged.ui_rebuild_required());
        assert!(merged.presentation_required());
        assert!(
            !merged
                .resolve_animation_presentation(false)
                .presentation_required()
        );
        assert_eq!(PlatformFrameRequest::ui_commit().merge(tick), merged);
    }

    #[test]
    fn empty_animation_tick_skips_only_implicit_gpu_presentation() {
        let tick = PlatformFrameRequest::animation_tick();
        assert!(
            !tick
                .resolve_animation_presentation(false)
                .presentation_required()
        );
        assert!(tick.resolve_animation_presentation(false).ui_commit_required());
        assert!(
            tick.resolve_animation_presentation(true)
                .presentation_required()
        );
        assert!(
            PlatformFrameRequest::presentation()
                .resolve_animation_presentation(false)
                .presentation_required()
        );
        assert!(
            PlatformFrameRequest::ui_commit_and_presentation()
                .resolve_animation_presentation(false)
                .presentation_required()
        );
        assert!(
            tick.merge(PlatformFrameRequest::presentation())
                .resolve_animation_presentation(false)
                .presentation_required()
        );
    }

    #[test]
    fn pending_frame_requests_coalesce_until_ui_owner_consumes_them() {
        let (sender, receiver) = PlatformFrameRequestSender::channel();
        let mut requests = Box::pin(receiver.into_stream());

        assert!(sender.request(PlatformFrameRequest::ui_commit()));
        assert!(sender.request(PlatformFrameRequest::presentation()));

        let request = futures::executor::block_on(requests.next())
            .expect("a submitted frame request should wake the UI owner");
        assert!(request.ui_commit_required());
        assert!(request.presentation_required());
    }

    #[test]
    fn presentation_packet_samples_visual_timeline_without_ui_state() {
        let started_at = Instant::now();
        let element_id = GlobalElementId::from_path(&[ElementId::from("packet-animation")]);
        let mut engine = AnimationEngine::new();
        engine.start_transition(
            &element_id,
            TransitionProperty::Opacity,
            AnimationSpec::new(Duration::from_secs(1))
                .ease(Easing::Linear)
                .driver(AnimationDriver::Gpu),
            started_at,
        );
        assert!(engine.bind_scene_animation(
            &element_id,
            TransitionProperty::Opacity,
            SceneAnimationId(103),
            [0.0; 4],
            [1.0, 0.0, 0.0, 0.0],
        ));
        assert!(engine.set_transition_bounds(
            &element_id,
            TransitionProperty::Opacity,
            bounds(Point::default(), size(crate::px(20.0), crate::px(20.0))),
        ));

        let mut packet = PresentationPacket::new(
            std::sync::Arc::new(crate::window::Paint::new(
                crate::Scene::default(),
                crate::window::PaintGeometry {
                    scale_factor: 1.0,
                    ..Default::default()
                },
            )),
            [],
            engine.presentation_timelines(),
            started_at,
            DirtyRegion::empty(),
            BackdropBlurDamagePlan::default(),
            PartialPresentMode::FullRedraw,
        );

        packet.sample_animations(started_at + Duration::from_millis(250));
        assert!(packet.sampled_active_presentation_animation);
        let first_progress = packet.presentation_animation_values[0].progress;
        packet.sample_animations(started_at + Duration::from_millis(750));
        let later_progress = packet.presentation_animation_values[0].progress;

        assert!((first_progress - 0.25).abs() < 0.001);
        assert!((later_progress - 0.75).abs() < 0.001);
        assert_eq!(engine.active_count(), 1);

        packet.consume_submitted_damage();
        assert_eq!(packet.partial_present_mode, PartialPresentMode::Partial);
        let completions = packet.sample_animations(started_at + Duration::from_secs(2));
        assert_eq!(completions.len(), 1);
        assert!(packet.presentation_animation_timelines.is_empty());
        // A deferred final draw must remain schedulable even after its timeline settles.
        assert!(packet.has_pending_presentation());
        packet.sample_animations(started_at + Duration::from_secs(3));
        assert!(packet.has_pending_presentation());
        packet.consume_submitted_damage();
        assert!(!packet.has_pending_presentation());
    }

    #[test]
    fn blinking_quad_samples_only_at_idle_cadence_and_damages_its_bounds() {
        let started_at = Instant::now();
        let element_id = GlobalElementId::from_path(&[ElementId::from("caret")]);
        let animation_id = SceneAnimationId(1 << 31);
        let mut engine = AnimationEngine::new();
        let half = Duration::from_millis(500);
        engine.start_transition(
            &element_id,
            TransitionProperty::Opacity,
            AnimationSpec::new(half * 2)
                .repeat(crate::RepeatMode::Forever)
                .ease(Easing::Custom(std::sync::Arc::new(|p| if p < 0.5 { 0. } else { 1. })))
                .presentation_interval(half)
                .driver(AnimationDriver::Paint),
            started_at,
        );
        assert!(engine.bind_scene_animation(
            &element_id, TransitionProperty::Opacity, animation_id,
            [1., 0., 0., 0.], [0.; 4],
        ));
        let local = bounds(
            crate::point(ScaledPixels(20.), ScaledPixels(20.)),
            size(ScaledPixels(2.), ScaledPixels(20.)),
        );
        let mut scene = crate::scene::Painter::default();
        scene.insert_animated_primitive(crate::Quad {
            bounds: local,
            content_mask: crate::ContentMask::new(local),
            ..Default::default()
        }, animation_id);
        let mut packet = PresentationPacket::new(
            std::sync::Arc::new(crate::window::Paint::new(
                scene.into_scene(),
                crate::window::PaintGeometry { scale_factor: 1., ..Default::default() },
            )),
            [], engine.presentation_timelines(), started_at,
            DirtyRegion::empty(), BackdropBlurDamagePlan::default(),
            PartialPresentMode::FullRedraw,
        );
        assert!(!packet.active_animation_presentation_is_due(started_at + half - Duration::from_millis(1), None));
        assert_eq!(packet.active_animation_presentation_deadline(), Some(started_at + half));
        assert!(packet.active_animation_presentation_is_due(started_at + half, None));
        packet.sample_animations(started_at + half);
        packet.consume_submitted_damage();
        packet.sample_animations(started_at + half * 2);
        assert_eq!(packet.dirty_region.union_bounds(), Some(local));
        packet.consume_submitted_damage();
        assert!(!packet.active_animation_presentation_is_due(started_at + half * 2, None));
        packet.dirty_region.push(local);
        assert!(packet.active_animation_presentation_is_due(started_at + half * 2, None));
        packet.consume_submitted_damage();

        // An unrelated UI sample before the next edge does not restart the phase.
        let unrelated = started_at + half * 2 + Duration::from_millis(200);
        packet.sample_animations(unrelated);
        packet.consume_submitted_damage();
        assert_eq!(
            packet.active_animation_presentation_deadline(),
            Some(started_at + half * 3),
        );

        // A late native tick must not shift the following edge.
        let late = started_at + half * 3 + Duration::from_millis(17);
        packet.sample_animations(late);
        packet.consume_submitted_damage();
        assert_eq!(
            packet.active_animation_presentation_deadline(),
            Some(started_at + half * 4),
        );
        assert!(!packet.active_animation_presentation_is_due(
            started_at + half * 4 - Duration::from_millis(1), None,
        ));
        assert!(packet.active_animation_presentation_is_due(started_at + half * 4, None));

        // Resume after a long suspension without replaying missed edges.
        packet.sample_animations(started_at + half * 100 + Duration::from_millis(31));
        packet.consume_submitted_damage();
        assert_eq!(
            packet.active_animation_presentation_deadline(),
            Some(started_at + half * 101),
        );
    }

    #[test]
    fn scene_bound_packet_animation_ignores_viewport_timeline_damage() {
        for property in [
            TransitionProperty::Opacity,
            TransitionProperty::HorizontalEdges,
            TransitionProperty::VerticalEdges,
        ] {
            let started_at = Instant::now();
            let element_id =
                GlobalElementId::from_path(&[ElementId::from("local-packet-animation")]);
            let animation_id = SceneAnimationId(1 << 31);
            let mut engine = AnimationEngine::new();
            engine.start_transition(
                &element_id,
                property,
                AnimationSpec::new(Duration::from_secs(1))
                    .ease(Easing::Linear)
                    .driver(AnimationDriver::Gpu),
                started_at,
            );
            assert!(engine.bind_scene_animation(
                &element_id,
                property,
                animation_id,
                [0.; 4],
                [1., 0., 0., 0.]
            ));
            assert!(engine.set_transition_bounds(
                &element_id,
                property,
                bounds(Point::default(), size(crate::px(640.), crate::px(480.)))
            ));
            let local = bounds(
                crate::point(ScaledPixels(20.), ScaledPixels(20.)),
                size(ScaledPixels(16.), ScaledPixels(16.)),
            );
            let mut scene = crate::scene::Painter::default();
            scene.insert_animated_primitive(
                crate::Quad {
                    bounds: local,
                    content_mask: crate::ContentMask::new(local),
                    ..Default::default()
                },
                animation_id,
            );
            let mut packet = PresentationPacket::new(
                std::sync::Arc::new(crate::window::Paint::new(
                    scene.into_scene(),
                    crate::window::PaintGeometry {
                        scale_factor: 1.,
                        ..Default::default()
                    },
                )),
                [],
                engine.presentation_timelines(),
                started_at,
                DirtyRegion::empty(),
                BackdropBlurDamagePlan::default(),
                PartialPresentMode::FullRedraw,
            );
            for elapsed in [250, 750] {
                packet.sample_animations(started_at + Duration::from_millis(elapsed));
                let expected = if property == TransitionProperty::Opacity {
                    local
                } else if property == TransitionProperty::VerticalEdges {
                    // First sample also clears the unanimated base. Later samples damage the
                    // old/new shape union, rather than the registered viewport fallback.
                    if elapsed == 250 {
                        local
                    } else {
                        bounds(
                            crate::point(ScaledPixels(20.), ScaledPixels(20.25)),
                            size(ScaledPixels(16.), ScaledPixels(15.75)),
                        )
                    }
                } else {
                    bounds(
                        Point::default(),
                        size(ScaledPixels(640.), ScaledPixels(480.)),
                    )
                };
                assert_eq!(packet.dirty_region.union_bounds(), Some(expected));
                packet.consume_submitted_damage();
            }
        }
    }

    #[test]
    fn submitted_animation_damage_does_not_accumulate_across_frames() {
        let started_at = Instant::now();
        let element_id = GlobalElementId::from_path(&[ElementId::from("blur-damage")]);
        let animation_id = SceneAnimationId(1 << 31);
        let mut engine = AnimationEngine::new();
        engine.start_transition(
            &element_id,
            TransitionProperty::Translation,
            AnimationSpec::new(Duration::from_secs(1))
                .ease(Easing::Linear)
                .driver(AnimationDriver::Gpu),
            started_at,
        );
        assert!(engine.bind_scene_animation(
            &element_id,
            TransitionProperty::Translation,
            animation_id,
            [0.0; 4],
            [100.0, 0.0, 0.0, 0.0]
        ));
        let viewport = rect(0.0, 500.0);
        let mut scene = crate::scene::Painter::default();
        scene.insert_animated_primitive(
            crate::Quad {
                bounds: rect(0.0, 10.0),
                content_mask: crate::ContentMask::new(viewport),
                ..Default::default()
            },
            animation_id,
        );
        scene.insert_primitive(crate::PaintBackdropBlur {
            order: 1,
            animation_id: None,
            bounds: viewport,
            content_mask: crate::ContentMask::new(viewport),
            corner_radii: Default::default(),
            radius: ScaledPixels(8.0),
            downsample: 2,
            levels: 3,
            recompute_overlap: false,
            lens: [0.0; 4],
            saturation: 1.0,
            opacity: 1.0,
            tint: None,
        });
        let mut packet = PresentationPacket::new(
            std::sync::Arc::new(crate::window::Paint::new(
                scene.into_scene(),
                crate::window::PaintGeometry {
                    scale_factor: 1.0,
                    ..Default::default()
                },
            )),
            [],
            engine.presentation_timelines(),
            started_at,
            DirtyRegion::empty(),
            BackdropBlurDamagePlan::default(),
            PartialPresentMode::FullRedraw,
        );
        for index in 1..=40 {
            packet.sample_animations(started_at + Duration::from_millis(index * 10));
            assert!(packet.backdrop_blur_damage.refresh_required());
            let (full, damage) = packet
                .backdrop_blur_damage
                .order_source_damage(0, u32::MAX);
            assert!(
                !full,
                "successfully submitted damage must not become sticky full refresh"
            );
            assert!(damage.count() <= 2);
            packet.consume_submitted_damage();
            assert!(packet.dirty_region.is_empty());
            assert!(packet.backdrop_blur_damage.is_empty());
        }
        // A deferred frame does not consume damage. Keep every swept region until submission.
        for index in 41..=60 {
            packet.sample_animations(started_at + Duration::from_millis(index * 10));
        }
        assert!(
            packet
                .backdrop_blur_damage
                .order_source_damage(0, u32::MAX)
                .0
        );
        packet.consume_submitted_damage();
        packet.sample_animations(started_at + Duration::from_millis(610));
        assert!(packet.backdrop_blur_damage.refresh_required());
        assert!(
            !packet
                .backdrop_blur_damage
                .order_source_damage(0, u32::MAX)
                .0
        );
    }

    #[test]
    fn presentation_packet_reports_completion_at_first_sample_after_endpoint() {
        let started_at = Instant::now();
        let element_id = GlobalElementId::from_path(&[ElementId::from("packet-completion")]);
        let mut engine = AnimationEngine::new();
        engine.start_transition(
            &element_id,
            TransitionProperty::Opacity,
            AnimationSpec::new(Duration::from_millis(1))
                .ease(Easing::Linear)
                .driver(AnimationDriver::Gpu),
            started_at,
        );
        assert!(engine.bind_scene_animation(
            &element_id,
            TransitionProperty::Opacity,
            SceneAnimationId(104),
            [0.0; 4],
            [1.0, 0.0, 0.0, 0.0],
        ));

        let mut packet = PresentationPacket::new(
            std::sync::Arc::new(crate::window::Paint::new(
                crate::Scene::default(),
                crate::window::PaintGeometry {
                    scale_factor: 1.0,
                    ..Default::default()
                },
            )),
            [],
            engine.presentation_timelines(),
            started_at,
            DirtyRegion::empty(),
            BackdropBlurDamagePlan::default(),
            PartialPresentMode::FullRedraw,
        );

        let completions = packet.sample_animations(started_at + Duration::from_millis(2));

        assert_eq!(completions.len(), 1);
        assert_eq!(completions[0].animation_id, SceneAnimationId(104));
        assert!(packet.presentation_animation_timelines.is_empty());
        assert!(packet.sampled_active_presentation_animation);
        assert_eq!(packet.presentation_animation_values[0].progress, 1.0);
        assert_eq!(engine.active_count(), 1);
    }

    #[test]
    fn presentation_packet_keeps_two_horizontal_springs_in_motion() {
        let now = Instant::now();
        let element_id = GlobalElementId::from_path(&[ElementId::from("pill-springs")]);
        let animation_id = SceneAnimationId(120);
        let mut engine = AnimationEngine::new();
        for (property, stiffness, damping) in [
            (TransitionProperty::HorizontalEdgeFirst, 341.5, 22.2),
            (TransitionProperty::HorizontalEdgeSecond, 223.8, 23.9),
        ] {
            engine.start_transition(
                &element_id,
                property,
                AnimationSpec::new(Duration::ZERO).driver(AnimationDriver::Paint),
                now,
            );
            assert!(engine.bind_scene_animation(
                &element_id,
                property,
                animation_id,
                [-205.0, 0.0, 0.0, 0.0],
                [0.0; 4]
            ));
            engine.set_transition_spring(
                &element_id,
                property,
                crate::Spring {
                    physics: crate::SpringPhysics {
                        stiffness,
                        damping,
                        mass: 1.0,
                    },
                    settle_position: 0.001,
                    settle_velocity: 0.001,
                },
            );
            assert!(engine.set_grouped_visual_scene_animation(
                &element_id,
                property,
                animation_id,
                true
            ));
        }
        let mut packet = PresentationPacket::new(
            std::sync::Arc::new(crate::window::Paint::new(
                crate::Scene::default(),
                crate::window::PaintGeometry {
                    scale_factor: 1.0,
                    ..Default::default()
                },
            )),
            engine.scene_values(now),
            engine.presentation_timelines(),
            now,
            DirtyRegion::empty(),
            BackdropBlurDamagePlan::default(),
            PartialPresentMode::FullRedraw,
        );
        packet.sample_animations(now + Duration::from_millis(90));
        assert_eq!(packet.presentation_animation_values.len(), 1);
        let early = packet.presentation_animation_values[0];
        assert_eq!(early.property, TransitionProperty::HorizontalEdges);
        assert!(early.from[0] < -1.0 && early.from[1] < -1.0);
        assert!((early.from[0] - early.from[1]).abs() > 1.0);
        packet.sample_animations(now + Duration::from_millis(180));
        let later = packet.presentation_animation_values[0];
        assert_ne!(early.from, later.from);
        assert!(!packet.presentation_animation_timelines.is_empty());
    }

    #[test]
    fn presentation_packet_packs_parallel_tracks_and_keeps_independent_progress() {
        let started_at = Instant::now();
        let element_id = GlobalElementId::from_path(&[ElementId::from("parallel-packet")]);
        let animation_id = SceneAnimationId(105);
        let mut engine = AnimationEngine::new();
        let tracks = [
            (
                TransitionProperty::Opacity,
                AnimationSpec::new(Duration::from_millis(200))
                    .ease(Easing::Linear)
                    .driver(AnimationDriver::Gpu),
                [0.0; 4],
                [1.0, 0.0, 0.0, 0.0],
            ),
            (
                TransitionProperty::Translation,
                AnimationSpec::new(Duration::from_millis(800))
                    .ease(Easing::Linear)
                    .driver(AnimationDriver::Gpu),
                [0.0; 4],
                [80.0, 40.0, 0.0, 0.0],
            ),
            (
                TransitionProperty::Scale,
                AnimationSpec::new(Duration::from_millis(1200))
                    .ease(Easing::Linear)
                    .driver(AnimationDriver::Gpu),
                [0.5, 0.0, 0.0, 0.0],
                [1.0, 0.0, 0.0, 0.0],
            ),
        ];

        for (property, spec, from, to) in tracks {
            engine.start_transition(&element_id, property, spec, started_at);
            assert!(engine.bind_scene_animation(&element_id, property, animation_id, from, to));
            assert!(engine.set_grouped_visual_scene_animation(
                &element_id,
                property,
                animation_id,
                true,
            ));
        }

        let mut packet = PresentationPacket::new(
            std::sync::Arc::new(crate::window::Paint::new(
                crate::Scene::default(),
                crate::window::PaintGeometry {
                    scale_factor: 1.0,
                    ..Default::default()
                },
            )),
            engine.scene_values(started_at),
            engine.presentation_timelines(),
            started_at,
            DirtyRegion::empty(),
            BackdropBlurDamagePlan::default(),
            PartialPresentMode::FullRedraw,
        );

        packet.sample_animations(started_at + Duration::from_millis(100));
        assert_eq!(packet.presentation_animation_values.len(), 1);
        let initial = packet.presentation_animation_values[0];
        assert_eq!(initial.property, TransitionProperty::VisualState);
        assert!((initial.from[0] - 10.0).abs() < 0.001);
        assert!((initial.from[1] - 5.0).abs() < 0.001);
        assert!((initial.from[2] - (0.5 + 0.5 * (100.0 / 1200.0))).abs() < 0.001);
        assert!((initial.from[3] - 0.5).abs() < 0.001);

        let completions = packet.sample_animations(started_at + Duration::from_millis(500));
        assert_eq!(completions.len(), 1);
        assert_eq!(completions[0].property, TransitionProperty::Opacity);
        engine
            .complete_scene_animation(&completions[0])
            .expect("the opacity completion must match its own track");
        assert!(
            !engine.scene_animation_track_is_active(animation_id, TransitionProperty::Opacity,)
        );
        assert!(engine.scene_animation_track_is_bound(animation_id, TransitionProperty::Opacity,));
        assert!(
            engine.scene_animation_track_is_active(animation_id, TransitionProperty::Translation,)
        );
        assert!(engine.scene_animation_track_is_active(animation_id, TransitionProperty::Scale,));
        assert_eq!(packet.presentation_animation_values.len(), 1);
        let later = packet.presentation_animation_values[0];
        assert_eq!(later.property, TransitionProperty::VisualState);
        assert_eq!(later.from[3], 1.0);
        assert!((later.from[0] - 50.0).abs() < 0.001);
        assert!((later.from[1] - 25.0).abs() < 0.001);
        assert!((later.from[2] - (0.5 + 0.5 * (500.0 / 1200.0))).abs() < 0.001);
    }

    #[test]
    fn completed_parallel_tracks_keep_one_packed_renderer_value() {
        let started_at = Instant::now();
        let element_id = GlobalElementId::from_path(&[ElementId::from("completed-parallel")]);
        let animation_id = SceneAnimationId(106);
        let mut engine = AnimationEngine::new();
        for (property, from, to) in [
            (
                TransitionProperty::Opacity,
                [1.0, 0.0, 0.0, 0.0],
                [0.25, 0.0, 0.0, 0.0],
            ),
            (
                TransitionProperty::Translation,
                [0.0; 4],
                [24.0, 12.0, 0.0, 0.0],
            ),
        ] {
            engine.start_transition(
                &element_id,
                property,
                AnimationSpec::new(Duration::from_millis(100))
                    .ease(Easing::Linear)
                    .driver(AnimationDriver::Gpu),
                started_at,
            );
            assert!(engine.bind_scene_animation(&element_id, property, animation_id, from, to));
            assert!(engine.set_grouped_visual_scene_animation(
                &element_id,
                property,
                animation_id,
                true,
            ));
        }

        let mut packet = PresentationPacket::new(
            std::sync::Arc::new(crate::window::Paint::new(
                crate::Scene::default(),
                crate::window::PaintGeometry {
                    scale_factor: 1.0,
                    ..Default::default()
                },
            )),
            [],
            engine.presentation_timelines(),
            started_at,
            DirtyRegion::empty(),
            BackdropBlurDamagePlan::default(),
            PartialPresentMode::FullRedraw,
        );
        let completions = packet.sample_animations(started_at + Duration::from_millis(150));
        assert_eq!(completions.len(), 2);
        for completion in &completions {
            engine
                .complete_scene_animation(completion)
                .expect("the matching compositor track should complete");
            assert!(
                engine
                    .scene_animation_track_is_bound(completion.animation_id, completion.property,)
            );
        }

        let completed_packet = PresentationPacket::new(
            std::sync::Arc::new(crate::window::Paint::new(
                crate::Scene::default(),
                crate::window::PaintGeometry {
                    scale_factor: 1.0,
                    ..Default::default()
                },
            )),
            engine.scene_values(started_at + Duration::from_millis(150)),
            engine.presentation_timelines(),
            started_at + Duration::from_millis(150),
            DirtyRegion::empty(),
            BackdropBlurDamagePlan::default(),
            PartialPresentMode::FullRedraw,
        );
        assert_eq!(completed_packet.presentation_animation_values.len(), 1);
        let completed = completed_packet.presentation_animation_values[0];
        assert_eq!(completed.property, TransitionProperty::VisualState);
        assert_eq!(completed.from, [24.0, 12.0, 1.0, 0.25]);
    }

    #[test]
    fn repeating_spring_restarts_from_its_settled_sample_on_presentation_owner() {
        let started_at = Instant::now();
        let element_id = GlobalElementId::from_path(&[ElementId::from("repeating-spring")]);
        let mut engine = AnimationEngine::new();
        engine.start_transition(
            &element_id,
            TransitionProperty::Opacity,
            AnimationSpec::new(Duration::ZERO)
                .repeat(crate::RepeatMode::Forever)
                .driver(AnimationDriver::Gpu),
            started_at,
        );
        engine.set_transition_spring(
            &element_id,
            TransitionProperty::Opacity,
            crate::Spring::default(),
        );
        assert!(engine.bind_scene_animation(
            &element_id,
            TransitionProperty::Opacity,
            SceneAnimationId(107),
            [0.0; 4],
            [1.0, 0.0, 0.0, 0.0],
        ));

        let mut packet = PresentationPacket::new(
            std::sync::Arc::new(crate::window::Paint::new(
                crate::Scene::default(),
                crate::window::PaintGeometry {
                    scale_factor: 1.0,
                    ..Default::default()
                },
            )),
            [],
            engine.presentation_timelines(),
            started_at,
            DirtyRegion::empty(),
            BackdropBlurDamagePlan::default(),
            PartialPresentMode::FullRedraw,
        );
        let settled_at = started_at + Duration::from_secs(20);
        let completions = packet.sample_animations(settled_at);
        assert!(completions.is_empty());
        assert_eq!(packet.presentation_animation_timelines.len(), 1);
        assert_eq!(packet.presentation_animation_values[0].progress, 1.0);

        packet.sample_animations(settled_at + Duration::from_millis(16));
        assert_eq!(packet.presentation_animation_timelines.len(), 1);
        assert_ne!(packet.presentation_animation_values[0].progress, 1.0);
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum PartialPresentMode {
    #[default]
    FullRedraw,
    Partial,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum RetainedResourceTrimPolicy {
    #[default]
    None,
    Light,
    Strong,
}

/// Lifetime-free payload submitted from the UI commit domain to presentation.
///
/// One Arc<Paint> owns drawing data, paired retention proofs and layout provenance.
/// All frame-varying metadata is snapshotted by value.
/// The platform/renderer boundary therefore owns everything it needs to enqueue this packet
/// without borrowing Window state.
#[derive(Clone)]
#[doc(hidden)]
pub struct PresentationPacket {
    pub(crate) window_id: u64,
    pub(crate) paint: Arc<crate::window::Paint>,
    pub(crate) presentation_animation_values: SmallVec<[SceneAnimationValue; 4]>,
    pub(crate) sampled_active_presentation_animation: bool,
    previous_presentation_animation_values: SmallVec<[SceneAnimationValue; 4]>,
    presentation_animation_tracks: SmallVec<[SceneAnimationValue; 4]>,
    // Immutable animation dependencies are shared between Active and a due
    // compositor candidate; avoid rehashing these sets at 240Hz.
    grouped_visual_animation_ids: Arc<FxHashSet<SceneAnimationId>>,
    scene_animation_ids: Arc<FxHashSet<SceneAnimationId>>,
    timeline_track_keys: FxHashSet<(SceneAnimationId, TransitionProperty)>,
    packed_visual_samples: FxHashMap<SceneAnimationId, PackedVisualSample>,
    pub(crate) presentation_animation_timelines: SmallVec<[SceneAnimationTimeline; 4]>,
    pub(crate) frame_time: Instant,
    // Earliest UI invalidation still owed a successful submission.
    pub(crate) dirty_started_at: Option<Instant>,
    pub(crate) dirty_region: DirtyRegion,
    pub(crate) backdrop_blur_damage: BackdropBlurDamagePlan,
    pub(crate) partial_present_mode: PartialPresentMode,
    pub(crate) force_full_backdrop_blur_refresh: bool,
    presentation_cadence: FrameCadence,
}

#[derive(Clone, Copy)]
struct PackedVisualSample {
    value: [f32; 4],
    seen_properties: u8,
    supported: bool,
    emitted: bool,
}

impl PresentationPacket {
    #[doc(hidden)]
    pub fn layout_extent(&self) -> Option<(u32, u32)> {
        self.paint.geometry.layout_extent
    }

    #[doc(hidden)]
    pub fn layout_epoch(&self) -> u64 {
        self.paint.geometry.layout_epoch
    }

    #[doc(hidden)]
    pub fn set_frame_time(&mut self, frame_time: Instant) {
        self.frame_time = frame_time;
    }

    pub(crate) fn has_time_dependent_extensions(&self) -> bool {
        self.paint.scene.has_time_dependent_extensions()
    }
    /// Keep the final animation sample scheduled until its damage reaches the surface.
    #[doc(hidden)]
    pub fn has_pending_presentation(&self) -> bool {
        self.has_time_dependent_extensions()
            || !self.presentation_animation_timelines.is_empty()
            || !self.dirty_region.is_empty()
    }

    /// Consume damage only after the renderer has successfully submitted this sample.
    /// Deferred submissions keep accumulating damage until it reaches the surface.
    pub(crate) fn consume_submitted_damage(&mut self) {
        if let Some(start) = self.dirty_started_at.take() {
            crate::diagnostics::gpu_owner::phases::record_dirty_submission(start);
        }
        self.dirty_region = DirtyRegion::empty();
        self.backdrop_blur_damage = BackdropBlurDamagePlan::default();
        self.force_full_backdrop_blur_refresh = false;
        // FullRedraw describes the consumed damage, not a permanent surface policy. A retained
        // timeline's next sample has fresh local damage. Backend/alpha/backdrop safety gates still
        // decide whether that sample may use a native dirty-rect Present.
        self.partial_present_mode = PartialPresentMode::Partial;
    }

    /// Preserve unsent work when a newer UI scene supersedes a deferred one.
    /// DirtyRect and painter-order blur damage are expressed in the old Paint's
    /// physical coordinates. They cannot be merged across an actual client
    /// extent/DPI transition: capture/source indices and pixel positions may
    /// no longer name the same GPU content. Promote exactly this transition
    /// to a full NEW-extent refresh, not every layout_epoch increment.
    #[doc(hidden)]
    pub fn merge_pending_damage_from(&mut self, previous: &Self) {
        if let Some(start) = previous.dirty_started_at {
            self.dirty_started_at = Some(self.dirty_started_at.map_or(start, |own| own.min(start)));
        }
        let current_geometry = self.paint.geometry;
        let previous_geometry = previous.paint.geometry;
        let geometry_changed = current_geometry.layout_extent.is_some()
            && (current_geometry.layout_extent != previous_geometry.layout_extent
                || current_geometry.scale_factor.to_bits()
                    != previous_geometry.scale_factor.to_bits());
        if geometry_changed {
            let (width, height) = current_geometry.layout_extent.expect("checked new extent");
            let extent = crate::bounds(
                crate::point(ScaledPixels(0.0), ScaledPixels(0.0)),
                crate::size(ScaledPixels(width as f32), ScaledPixels(height as f32)),
            );
            self.dirty_region.mark_full(extent);
            self.backdrop_blur_damage = BackdropBlurDamagePlan::default();
            self.force_full_backdrop_blur_refresh = true;
            self.partial_present_mode = PartialPresentMode::FullRedraw;
            return;
        }
        self.dirty_region.merge_from(&previous.dirty_region);
        // Full presentation is a pending obligation, not a property of the
        // newest UI commit. A later local update must not weaken that barrier.
        if previous.partial_present_mode == PartialPresentMode::FullRedraw {
            self.partial_present_mode = PartialPresentMode::FullRedraw;
        }
        self.backdrop_blur_damage
            .merge_from(&previous.backdrop_blur_damage);
        self.force_full_backdrop_blur_refresh |= previous.force_full_backdrop_blur_refresh;
    }

    pub(crate) fn new(
        paint: Arc<crate::window::Paint>,
        presentation_animation_values: impl IntoIterator<Item = SceneAnimationValue>,
        presentation_animation_timelines: impl IntoIterator<Item = SceneAnimationTimeline>,
        frame_time: Instant,
        dirty_region: DirtyRegion,
        backdrop_blur_damage: BackdropBlurDamagePlan,
        partial_present_mode: PartialPresentMode,
    ) -> Self {
        let presentation_animation_tracks: SmallVec<[SceneAnimationValue; 4]> =
            presentation_animation_values.into_iter().collect();
        let presentation_animation_timelines = presentation_animation_timelines
            .into_iter()
            .collect::<SmallVec<[SceneAnimationTimeline; 4]>>();
        let mut grouped_visual_animation_ids: FxHashSet<SceneAnimationId> =
            presentation_animation_timelines
                .iter()
                .filter(|timeline| timeline.is_grouped_visual())
                .map(SceneAnimationTimeline::animation_id)
                .collect();
        let mut completed_track_properties = FxHashMap::<SceneAnimationId, u8>::default();
        for track in &presentation_animation_tracks {
            let property_bit = visual_property_bit(track.property);
            if property_bit == 0 {
                continue;
            }
            let seen_properties = completed_track_properties
                .entry(track.animation_id)
                .or_default();
            if *seen_properties != 0 && *seen_properties & property_bit == 0 {
                grouped_visual_animation_ids.insert(track.animation_id);
            }
            *seen_properties |= property_bit;
        }
        let mut presentation_animation_values = SmallVec::new();
        let mut packed_visual_samples = FxHashMap::default();
        coalesce_visual_animation_tracks(
            &presentation_animation_tracks,
            &grouped_visual_animation_ids,
            &mut packed_visual_samples,
            &mut presentation_animation_values,
        );
        let scene_animation_ids = paint.scene.animation_ids();
        Self {
            window_id: 0,
            dirty_started_at: None,
            paint,
            presentation_animation_values,
            sampled_active_presentation_animation: false,
            previous_presentation_animation_values: SmallVec::new(),
            presentation_animation_tracks,
            grouped_visual_animation_ids: Arc::new(grouped_visual_animation_ids),
            scene_animation_ids: Arc::new(scene_animation_ids),
            timeline_track_keys: FxHashSet::default(),
            packed_visual_samples,
            presentation_animation_timelines,
            frame_time,
            dirty_region,
            backdrop_blur_damage,
            partial_present_mode,
            force_full_backdrop_blur_refresh: false,
            presentation_cadence: FrameCadence::default(),
        }
    }

    pub(crate) fn set_frame_interval(&mut self, frame_interval: Option<Duration>) {
        self.presentation_cadence.set_interval(frame_interval);
    }

    // This is a cadence ceiling for autonomous animation-only work,
    // never a delay for damage, explicit UI commits or new drawable epochs.
    pub(crate) fn animation_sample_deadline(&self) -> Option<Instant> {
        if !self.dirty_region.is_empty() || self.has_time_dependent_extensions()
            || self.presentation_animation_timelines.is_empty()
        { return None; }
        let mut deadline = None::<Instant>;
        for timeline in &self.presentation_animation_timelines {
            let next = timeline.presentation_deadline(self.frame_time)?;
            deadline = Some(deadline.map_or(next, |current| current.min(next)));
        }
        deadline
    }

    pub(crate) fn presentation_is_due(&self, now: Instant, display_tick: Option<Instant>) -> bool {
        self.presentation_cadence.is_due(now, display_tick)
    }

    pub(crate) fn active_animation_presentation_is_due(&self, now: Instant, display_tick: Option<Instant>) -> bool {
        self.presentation_is_due(now, display_tick)
            && self.animation_sample_deadline().is_none_or(|deadline| now >= deadline)
    }

    #[cfg(any(test, not(target_os = "windows")))]
    pub(crate) fn presentation_deadline(&self) -> Option<Instant> {
        self.presentation_cadence.deadline()
    }

    #[cfg(any(test, not(target_os = "windows")))]
    pub(crate) fn active_animation_presentation_deadline(&self) -> Option<Instant> {
        match (self.presentation_deadline(), self.animation_sample_deadline()) {
            (Some(platform), Some(animation)) => Some(platform.max(animation)),
            (platform, animation) => platform.or(animation),
        }
    }

    pub(crate) fn record_presentation(&mut self, presented_at: Instant) {
        self.presentation_cadence = self.presentation_cadence.record(presented_at, None);
    }

    /// Advance the limit on its own phase when a display tick arrives late.
    /// Restarting from every rounded-up vblank would make 120 FPS on a
    /// 165 Hz display wait two refreshes on every frame.
    pub(crate) fn record_display_presentation(&mut self, tick: Instant) {
        self.presentation_cadence = self.presentation_cadence.record(tick, Some(tick));
    }

    /// Sample scene-owned visual timelines without consulting mutable UI state.
    pub(crate) fn sample_animations(
        &mut self,
        now: Instant,
    ) -> SmallVec<[SceneAnimationCompletion; 4]> {
        self.frame_time = now;
        let dirty = &mut self.dirty_region;
        let refresh_blurs = &mut self.force_full_backdrop_blur_refresh;
        let has_backdrops = self.paint.scene.has_backdrop_blurs();
        self.paint
            .scene
            .for_each_time_dependent_extension_bounds(|bounds| {
                dirty.push(bounds);
                *refresh_blurs |= has_backdrops;
            });
        self.sampled_active_presentation_animation =
            !self.presentation_animation_timelines.is_empty();
        if self.presentation_animation_timelines.is_empty() {
            return SmallVec::new();
        }

        std::mem::swap(
            &mut self.presentation_animation_values,
            &mut self.previous_presentation_animation_values,
        );
        self.presentation_animation_values.clear();

        self.timeline_track_keys.clear();
        self.timeline_track_keys.extend(
            self.presentation_animation_timelines
                .iter()
                .map(SceneAnimationTimeline::track_key),
        );
        let timeline_track_keys = &self.timeline_track_keys;
        self.presentation_animation_tracks
            .retain(|value| !timeline_track_keys.contains(&(value.animation_id, value.property)));
        let mut completion_events = SmallVec::new();
        let scale_factor = self.paint.geometry.scale_factor;
        let scene_animation_ids = &self.scene_animation_ids;
        let timelines = &mut self.presentation_animation_timelines;
        let tracks = &mut self.presentation_animation_tracks;
        let dirty_region = &mut self.dirty_region;
        timelines.retain_mut(|timeline| {
            let sample = timeline.sample_at(now);
            if let Some(value) = sample.value {
                tracks.push(value);
            }
            if let Some(completion) = sample.completion {
                completion_events.push(completion);
            }
            let (animation_id, property) = timeline.track_key();
            let scene_damage_covers_property = scene_animation_ids.contains(&animation_id)
                && matches!(
                    property,
                    TransitionProperty::Opacity
                        | TransitionProperty::Translation
                        | TransitionProperty::Scale
                        | TransitionProperty::Transform
                        | TransitionProperty::VisualState
                        | TransitionProperty::Rotation
                        | TransitionProperty::ClipReveal
                        | TransitionProperty::VerticalEdges
                );
            if !scene_damage_covers_property && let Some(bounds) = timeline.bounds() {
                dirty_region.push(bounds.scale(scale_factor));
            }
            !sample.done
        });

        coalesce_visual_animation_tracks(
            &self.presentation_animation_tracks,
            &self.grouped_visual_animation_ids,
            &mut self.packed_visual_samples,
            &mut self.presentation_animation_values,
        );
        // Registered timeline bounds can cover a viewport for translation.
        // Scene-bound tracks instead damage the actual old/new pixels, including
        // nested composites and geometry entering a fixed ancestor clip.
        for bounds in crate::paint::gpu_sample_damage(
            &self.paint.scene,
            &self.previous_presentation_animation_values,
            &self.presentation_animation_values,
        ) {
            self.dirty_region.push(bounds);
        }
        let animation_damage = crate::paint::compute_backdrop_blur_animation_damage(
            &self.paint.scene,
            &self.previous_presentation_animation_values,
            &self.presentation_animation_values,
        );
        self.backdrop_blur_damage.merge_from(&animation_damage);
        for bounds in crate::paint::backdrop_blur_output_damage(
            &self.paint.scene,
            &self.backdrop_blur_damage,
        ) {
            self.dirty_region.push(bounds);
        }

        completion_events
    }
}

fn coalesce_visual_animation_tracks(
    tracks: &[SceneAnimationValue],
    grouped_ids: &FxHashSet<SceneAnimationId>,
    packed: &mut FxHashMap<SceneAnimationId, PackedVisualSample>,
    values: &mut SmallVec<[SceneAnimationValue; 4]>,
) {
    values.clear();
    packed.clear();
    if grouped_ids.is_empty() {
        values.extend_from_slice(tracks);
        return;
    }

    for track in tracks
        .iter()
        .filter(|track| grouped_ids.contains(&track.animation_id))
    {
        let entry = packed
            .entry(track.animation_id)
            .or_insert(PackedVisualSample {
                value: [0.0, 0.0, 1.0, 1.0],
                seen_properties: 0,
                supported: true,
                emitted: false,
            });
        let property_bit = visual_property_bit(track.property);
        if property_bit == 0 || entry.seen_properties & property_bit != 0 {
            entry.supported = false;
            continue;
        }
        entry.seen_properties |= property_bit;
        let progress = if track.progress.is_finite() {
            track.progress
        } else {
            0.0
        };
        let sampled = std::array::from_fn::<_, 4, _>(|index| {
            track.from[index] + (track.to[index] - track.from[index]) * progress
        });
        match track.property {
            TransitionProperty::HorizontalEdgeFirst => entry.value[0] = finite_or(sampled[0], 0.0),
            TransitionProperty::HorizontalEdgeSecond => entry.value[1] = finite_or(sampled[0], 0.0),
            TransitionProperty::Opacity => {
                entry.value[3] = finite_or(sampled[0], 1.0).clamp(0.0, 1.0);
            }
            TransitionProperty::Translation if track.from[3] != 1.0 && track.to[3] != 1.0 => {
                entry.value[0] = finite_or(sampled[0], 0.0);
                entry.value[1] = finite_or(sampled[1], 0.0);
            }
            TransitionProperty::Scale => entry.value[2] = finite_or(sampled[0], 1.0).max(0.0),
            _ => entry.supported = false,
        }
    }

    for track in tracks {
        let Some(sample) = packed.get_mut(&track.animation_id) else {
            values.push(*track);
            continue;
        };
        if !sample.supported {
            values.push(*track);
            continue;
        }
        if sample.emitted {
            continue;
        }
        sample.emitted = true;
        // A group with one currently applicable property is still composed. This matters while
        // sibling tracks are delayed or have a non-forwards fill mode.
        values.push(SceneAnimationValue {
            animation_id: track.animation_id,
            property: if sample.seen_properties & 24 != 0 {
                TransitionProperty::HorizontalEdges
            } else {
                TransitionProperty::VisualState
            },
            progress: 1.0,
            from: sample.value,
            to: sample.value,
        });
    }
}

fn finite_or(value: f32, fallback: f32) -> f32 {
    if value.is_finite() { value } else { fallback }
}

fn visual_property_bit(property: TransitionProperty) -> u8 {
    match property {
        TransitionProperty::Opacity => 1,
        TransitionProperty::Translation => 2,
        TransitionProperty::Scale => 4,
        TransitionProperty::HorizontalEdgeFirst => 8,
        TransitionProperty::HorizontalEdgeSecond => 16,
        _ => 0,
    }
}

/// Coalesces native frame wakeups before they cross into the UI owner.
#[derive(Clone)]
#[doc(hidden)]
pub struct PlatformFrameRequestSender {
    pending: Arc<Mutex<Option<PlatformFrameRequest>>>,
    wakeups: mpsc::UnboundedSender<()>,
}

pub(crate) struct PlatformFrameRequestReceiver {
    pending: Arc<Mutex<Option<PlatformFrameRequest>>>,
    wakeups: mpsc::UnboundedReceiver<()>,
}

impl PlatformFrameRequestSender {
    pub(crate) fn channel() -> (Self, PlatformFrameRequestReceiver) {
        let pending = Arc::new(Mutex::new(None));
        let (wakeups, wakeup_receiver) = mpsc::unbounded();
        (
            Self {
                pending: pending.clone(),
                wakeups,
            },
            PlatformFrameRequestReceiver {
                pending,
                wakeups: wakeup_receiver,
            },
        )
    }

    /// Merge requests while the UI owner is busy and wake it only once per pending batch.
    #[doc(hidden)]
    pub fn request(&self, request: PlatformFrameRequest) -> bool {
        let should_wake = {
            let mut pending = self.pending.lock();
            match *pending {
                Some(previous) => {
                    *pending = Some(previous.merge(request));
                    false
                }
                None => {
                    *pending = Some(request);
                    true
                }
            }
        };

        !should_wake || self.wakeups.unbounded_send(()).is_ok()
    }
}

impl PlatformFrameRequestReceiver {
    pub(crate) fn into_stream(self) -> impl Stream<Item = PlatformFrameRequest> + 'static {
        futures::stream::unfold(self, |mut receiver| async move {
            receiver.wakeups.next().await?;
            let request = receiver.pending.lock().take()?;
            Some((request, receiver))
        })
    }
}

#[doc(hidden)]
pub struct ActivePresentationFrame {
    pub continues: bool,
    pub completed_animations: SmallVec<[SceneAnimationCompletion; 4]>,
}

/// Scheduling context for an active presentation initiated by a paced platform event.
#[derive(Clone, Copy, Debug)]
#[doc(hidden)]
pub struct ActivePresentationTiming {
    /// Display event timestamp, absent on timer, readiness and unpaced wakes.
    pub(crate) display_tick_at: Option<Instant>,
    pub(crate) frame_pacing_wait: Duration,
    pub(crate) vsync_event_queue_delay: Duration,
    pub(crate) window_dispatch_delay: Duration,
    pub(crate) frame_started_at: Instant,
    pub(crate) renderer_scene_prepare: Duration,
    pub(crate) renderer_extension_prepare: Duration,
    pub(crate) submission_prepare: Duration,
    pub(crate) retained_resource_prepare: Duration,
    pub(crate) frame_prepare_upload: Duration,
    pub(crate) command_prepare: Duration,
    pub(crate) buffer_upload: Duration,
    pub(crate) atlas_upload: Duration,
    pub(crate) offscreen_render: Duration,
    pub(crate) backend_present: Duration,
    pub(crate) renderer_post_present: Duration,
}

impl ActivePresentationTiming {
    #[doc(hidden)]
    pub fn with_native_timing(
        mut self,
        display_tick_at: Option<Instant>,
        frame_pacing_wait: Duration,
        vsync_event_queue_delay: Duration,
        window_dispatch_delay: Duration,
    ) -> Self {
        self.display_tick_at = display_tick_at;
        self.frame_pacing_wait = frame_pacing_wait;
        self.vsync_event_queue_delay = vsync_event_queue_delay;
        self.window_dispatch_delay = window_dispatch_delay;
        self
    }

    #[doc(hidden)]
    pub fn from_frame_start(frame_started_at: Instant) -> Self {
        Self {
            display_tick_at: None,
            frame_pacing_wait: Duration::ZERO,
            vsync_event_queue_delay: Duration::ZERO,
            window_dispatch_delay: Duration::ZERO,
            frame_started_at,
            renderer_scene_prepare: Duration::ZERO,
            renderer_extension_prepare: Duration::ZERO,
            submission_prepare: Duration::ZERO,
            retained_resource_prepare: Duration::ZERO,
            frame_prepare_upload: Duration::ZERO,
            command_prepare: Duration::ZERO,
            buffer_upload: Duration::ZERO,
            atlas_upload: Duration::ZERO,
            offscreen_render: Duration::ZERO,
            backend_present: Duration::ZERO,
            renderer_post_present: Duration::ZERO,
        }
    }
}

#[doc(hidden)]
pub type SceneAnimationCompletionSender =
    futures::channel::mpsc::UnboundedSender<SceneAnimationCompletion>;

// On Windows/Linux/FreeBSD the entire presentation payload must be movable to a renderer thread.
// macOS Scene still contains CoreVideo surface attachments, so that backend is intentionally not
// included in this contract until those platform-local attachments are split from Scene.
#[cfg(not(target_os = "macos"))]
#[allow(dead_code)]
fn assert_presentation_packet_is_send_sync() {
    fn assert_send_sync<T: Send + Sync>() {}
    fn assert_send<T: Send>() {}
    assert_send_sync::<Scene>();
    assert_send_sync::<PresentationPacket>();
    assert_send_sync::<PlatformFrameRequestSender>();
    assert_send::<SceneAnimationCompletion>();
    assert_send::<SceneAnimationCompletionSender>();
    assert_send::<crate::PlatformInput>();
    assert_send::<crate::WindowParams>();
    assert_send::<crate::RendererOptions>();
    assert_send::<crate::ImagePipelineConfig>();
    assert_send::<crate::DefaultFontConfig>();
    assert_send::<crate::WindowIconSource>();
    assert_send::<crate::AnimationEngine>();
    assert_send::<crate::AnimationTick>();
}
