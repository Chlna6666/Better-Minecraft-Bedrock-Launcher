use super::model::*;
use super::prelude::*;
use super::tile_render::prefetch_radius;
use super::viewport::*;

struct Input {
    viewport: MapViewport,
    layout: RenderLayout,
    is_interacting: bool,
    drag: Option<DragState>,
}

/// Only the inclusive rectangle and center determine the traversal. Never
/// cache readiness, occupancy, or an image here: those change between batches.
#[derive(Default)]
pub(super) struct VisibleTileOrder {
    key: Option<(TileBounds, (i32, i32))>,
    coords: Arc<Vec<(i32, i32)>>,
    // A sub-tile pan alternates between a handful of clipped ring shapes.
    // Retain at most four relative walks (64 KiB), never a second image cache.
    walks: Vec<(TileBounds, Vec<(i32, i32)>)>,
}

impl VisibleTileOrder {
    pub(super) fn for_view(
        &mut self,
        bounds: Option<TileBounds>,
        center: (i32, i32),
    ) -> Arc<Vec<(i32, i32)>> {
        let key = bounds.map(|bounds| (bounds, center));
        if key != self.key {
            self.coords = Arc::new(match bounds {
                Some(rect) if rect.contains(center) && tile_bounds_count(rect) <= 2048 => {
                    let relative = TileBounds {
                        min_x: rect.min_x - center.0, max_x: rect.max_x - center.0,
                        min_z: rect.min_z - center.1, max_z: rect.max_z - center.1,
                    };
                    if let Some(index) = self.walks.iter().position(|w| w.0 == relative) {
                        self.walks.swap(0, index);
                    } else {
                        if self.walks.len() == 4 { self.walks.pop(); }
                        self.walks.insert(0, (relative, center_first_coords(relative, (0, 0))));
                    }
                    self.walks[0].1.iter().map(|&(x, z)| (x + center.0, z + center.1)).collect()
                }
                Some(rect) => center_first_coords(rect, center),
                None => Vec::new(),
            });
            self.key = key;
        }
        Arc::clone(&self.coords)
    }
}

pub(super) struct TileWork {
    pub(super) visible: Arc<Vec<(i32, i32)>>,
    pub(super) visible_bounds: Option<TileBounds>,
    pub(super) prefetch: Vec<(i32, i32)>,
    pub(super) retain_filter: Option<RetainedTileFilter>,
    pub(super) center: (i32, i32),
    pub(super) mode: TileWorkMode,
    pub(super) prefetch_radius: i32,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum TileWorkMode {
    Steady,
    Dragging,
}

fn build(input: Input, order: &mut VisibleTileOrder) -> TileWork {
    let center = input.viewport.center_tile(input.layout);
    let visible_bounds = visible_tile_bounds(input.viewport, input.layout, center);
    let visible = order.for_view(visible_bounds, center);

    let actively_dragging = input.drag.is_some();
    // Wheel zoom is also a camera interaction. Keep a wider retained border while it is
    // active, but do not classify it as a drag for the foreground registration limit.
    let retain_radius = if input.is_interacting {
        INTERACTION_RETAIN_RADIUS
    } else {
        RETAIN_RADIUS
    };
    let canvas_budget = canvas_tile_image_budget(input.viewport, input.layout);
    let retain_filter = visible_bounds
        .map(|bounds| filter_retained_bounds(bounds, center, retain_radius, canvas_budget));

    let prefetch_radius = if actively_dragging {
        0
    } else {
        prefetch_radius()
    };
    let prefetch = if prefetch_radius > 0 {
        visible_bounds
            .map(|bounds| coords_within_radius(bounds, prefetch_radius, center, canvas_budget))
            .unwrap_or_default()
    } else {
        Vec::new()
    };

    TileWork {
        visible,
        visible_bounds,
        prefetch,
        retain_filter,
        center,
        // Only an actual pointer drag should use the interaction admission path. Wheel zoom
        // registers every visible tile so quickly changing zoom levels cannot leave
        // coordinates that were never admitted to the render queue.
        mode: if actively_dragging {
            TileWorkMode::Dragging
        } else {
            TileWorkMode::Steady
        },
        prefetch_radius,
    }
}

impl View {
    pub(super) fn tile_work(&mut self) -> TileWork {
        let input = Input {
            viewport: self.viewport,
            layout: self.active_layout,
            is_interacting: self.viewport_interaction_active(),
            drag: self.drag,
        };
        build(input, &mut self.visible_tile_order)
    }

    pub(super) fn visible_coords(&mut self) -> Arc<Vec<(i32, i32)>> {
        let center = self.viewport.center_tile(self.active_layout);
        let visible = visible_tile_bounds(self.viewport, self.active_layout, center);
        self.visible_tile_order.for_view(visible, center)
    }
}

pub(super) fn retained_filter(
    viewport: MapViewport,
    layout: RenderLayout,
    radius: i32,
) -> Option<RetainedTileFilter> {
    let center = viewport.center_tile(layout);
    let visible = visible_tile_bounds(viewport, layout, center)?;
    Some(filter_retained_bounds(
        visible,
        center,
        radius,
        canvas_tile_image_budget(viewport, layout),
    ))
}

fn filter_retained_bounds(
    visible: TileBounds,
    center: (i32, i32),
    radius: i32,
    max_tiles: usize,
) -> RetainedTileFilter {
    let mut retained = visible.expand(radius);
    clamp_tile_span(&mut retained.min_x, &mut retained.max_x, center.0);
    clamp_tile_span(&mut retained.min_z, &mut retained.max_z, center.1);
    if tile_bounds_count(retained) > max_tiles && tile_bounds_count(visible) <= max_tiles {
        retained = visible;
    } else {
        clamp_tile_count(&mut retained, center, max_tiles);
    }
    RetainedTileFilter::new(visible, retained, radius)
}

fn coords_within_radius(
    visible: TileBounds,
    radius: i32,
    center: (i32, i32),
    max_tiles: usize,
) -> Vec<(i32, i32)> {
    let mut expanded = visible.expand(radius);
    clamp_tile_span(&mut expanded.min_x, &mut expanded.max_x, center.0);
    clamp_tile_span(&mut expanded.min_z, &mut expanded.max_z, center.1);
    if tile_bounds_count(expanded) > max_tiles && tile_bounds_count(visible) <= max_tiles {
        expanded = visible;
    } else {
        clamp_tile_count(&mut expanded, center, max_tiles);
    }
    collect_circular_tile_coords(visible, expanded, radius, center)
}

pub(super) fn center_first_coords(bounds: TileBounds, center: (i32, i32)) -> Vec<(i32, i32)> {
    // The shared clockwise walk yields exactly tile_distance_sort_key order.
    collect_circular_tile_coords(bounds, bounds, 0, center)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    #[::core::prelude::v1::test]
    fn translated_walk_preserves_order_and_bounds_while_panning() {
        let mut order = VisibleTileOrder::default();
        for x in [-1_000, -12, -1, 0, 1, 80, 8_888] {
            for z in [-3, 0, 5] {
                for n in 0..7 {
                    let rect = TileBounds { min_x: x - n, max_x: x + 4,
                        min_z: z - 2, max_z: z + n };
                    let expected = center_first_coords(rect, (x,z));
                    assert_eq!(*order.for_view(Some(rect), (x,z)), expected);
                    assert!(order.walks.len() <= 4);
                }
            }
        }
        // Absolute i32 extrema are valid if the *relative* walk is small.
        let edge = TileBounds { min_x: i32::MIN, max_x: i32::MIN + 2,
            min_z: i32::MAX - 1, max_z: i32::MAX };
        let coords = order.for_view(Some(edge), (i32::MIN, i32::MAX));
        assert_eq!(coords.len(), 6);
        assert!(coords.iter().all(|&p| edge.contains(p)));
    }

    #[::core::prelude::v1::test]
    fn order_reuses_only_the_same_bounds_and_center() {
        let mut order = VisibleTileOrder::default();
        let bounds = TileBounds {
            min_x: -2,
            max_x: 2,
            min_z: -1,
            max_z: 1,
        };
        let first = order.for_view(Some(bounds), (0, 0));
        let next = order.for_view(Some(bounds), (0, 0));
        assert!(Arc::ptr_eq(&first, &next));

        let moved = order.for_view(Some(bounds), (1, 0));
        assert_eq!(*moved, center_first_coords(bounds, (1, 0)));
        assert_eq!(first.first(), Some(&(0, 0)));
        assert_eq!(moved.first(), Some(&(1, 0)));

        let enlarged = order.for_view(Some(bounds.expand(1)), (1, 0));
        assert_eq!(*enlarged, center_first_coords(bounds.expand(1), (1, 0)));
        assert!(order.for_view(None, (1, 0)).is_empty());
    }

    #[::core::prelude::v1::test]
    fn visible_tiles_are_globally_center_first_across_old_cluster_edges() {
        let bounds = TileBounds {
            min_x: -5,
            max_x: 6,
            min_z: -5,
            max_z: 6,
        };
        let center = (3, 3);
        let coords = center_first_coords(bounds, center);

        assert_eq!(coords.first().copied(), Some(center));
        assert_eq!(coords.len(), tile_bounds_count(bounds));
        assert_eq!(
            coords.iter().copied().collect::<BTreeSet<_>>().len(),
            coords.len()
        );
        assert!(coords.windows(2).all(|window| {
            tile_distance_sort_key(window[0], center) <= tile_distance_sort_key(window[1], center)
        }));
    }

    #[::core::prelude::v1::test]
    fn visible_tiles_handle_center_outside_bounds() {
        let bounds = TileBounds {
            min_x: 10,
            max_x: 12,
            min_z: 20,
            max_z: 22,
        };
        let center = (0, 0);
        let coords = center_first_coords(bounds, center);

        assert_eq!(coords.len(), 9);
        assert!(coords.windows(2).all(|window| {
            tile_distance_sort_key(window[0], center) <= tile_distance_sort_key(window[1], center)
        }));
    }
}
