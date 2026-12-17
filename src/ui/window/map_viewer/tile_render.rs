pub(super) use super::tile_render_composite::*;

use super::prelude::*;
use super::{tile_render_composite, tile_render_core};
use bedrock_map_render::RenderLayout;

pub(super) const fn tile_texture_render_layout(
    world_layout: RenderLayout,
    _viewport_scale: f32,
) -> RenderLayout {
    RenderLayout {
        chunks_per_tile: world_layout.chunks_per_tile,
        blocks_per_pixel: 1,
        pixels_per_block: 1,
    }
}

pub(super) fn render_viewport_composite(
    request: ViewportCompositeRequest,
    event_sender: UnboundedSender<ViewportCompositeEvent>,
) -> Result<(), String> {
    let render_cancel = request.render_cancel.clone();
    let (buffered_sender, mut buffered_receiver) = unbounded();
    let render_result =
        tile_render_composite::render_viewport_composite_stream(request, buffered_sender);

    // The stable compositor emits short-lived dirty-region images while it is building the
    // final viewport. Publishing those images to GPUI makes every preview a separate GPU image.
    // The lifecycle then replaces the snapshot and drops images that are still referenced by
    // the next snapshot, which invalidates the retained frame and exposes transparent regions.
    // Keep previews on the CPU side and publish exactly one complete viewport image instead.
    let mut complete_event = None;
    let mut discarded_preview_frames = 0usize;
    loop {
        match buffered_receiver.try_recv() {
            Ok(ViewportCompositeEvent::Tile { .. }) => {
                discarded_preview_frames = discarded_preview_frames.saturating_add(1);
            }
            Ok(event @ ViewportCompositeEvent::Complete { .. }) => {
                complete_event = Some(event);
            }
            Err(futures::channel::mpsc::TryRecvError::Closed) => break,
            Err(error) => {
                return Err(
                    t!(
                        "MapViewer.render.tile_render.composite_event_buffer_read_failed",
                        error = error,
                    )
                    .to_string(),
                );
            }
        }
    }

    render_result?;
    let complete_event = complete_event.ok_or_else(|| {
        t!("MapViewer.render.tile_render.composite_missing_complete_event").to_string()
    })?;
    if discarded_preview_frames > 0 {
        tracing::debug!(
            discarded_preview_frames,
            "map_viewer viewport_composite_preview_frames_coalesced"
        );
    }
    tile_render_core::send_composite_event_or_cancel(&event_sender, &render_cancel, complete_event)
        .map_err(|error| {
            t!(
                "MapViewer.render.tile_render.composite_complete_event_send_failed",
                error = error,
            )
            .to_string()
        })?;
    Ok(())
}
