use super::buffer_upload::{FrameBufferUpload, upload_frame_buffers};
use super::commands::{PreparedBackdropBlurGroup, PreparedColorLayer};
use super::filters::FilterRegistry;
use super::frame_graph::{FrameGraphPlan, Pass as GraphPass};
use super::*;
use crate::diagnostics::gpu_owner::phases::{self, Phase};
use std::time::Duration;
#[cfg(test)]
mod extension_tests;

#[derive(Default)]
struct SidecarBridgeCpuTrace {
    window_start: Option<Instant>,
    producer_calls: u64,
    producer_passes: u64,
    producer_us: u128,
    producer_max_us: u128,
    independent_calls: u64,
    native_producer_calls: u64,
    native_producer_us: u128,
    consumer_calls: u64,
    consumer_commands: u64,
    consumer_us: u128,
    consumer_max_us: u128,
    linked_consumers: u64,
    max_pending: usize,
}

enum SidecarBridgeCpuPhase {
    Producer {
        passes: usize,
        independent: bool,
    },
    NativeProducer {
        producers: usize,
    },
    Consumer {
        commands: usize,
        has_predecessor: bool,
    },
}

/// Submission *call* duration is CPU time, not time executing the queued
/// GPU commands. Native DrawIndirect timestamps and host fence-wait metrics
/// remain separate; do not present these values as GPU compositor latency.
// Native bridge samples must be explicitly requested, never activated by
// debug_assertions: ordinary GPUI frames use the same consumer path.
const SIDECAR_BRIDGE_REPORT_INTERVAL: Duration = Duration::from_secs(5);

#[cfg(any(debug_assertions, test))]
fn explicit_sidecar_bridge_trace(value: Option<&str>) -> bool {
    matches!(value, Some("1" | "true"))
}

fn sidecar_bridge_trace_enabled() -> bool {
    #[cfg(debug_assertions)]
    {
        static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *ENABLED.get_or_init(|| {
            explicit_sidecar_bridge_trace(std::env::var("GPUI_3D_TRACE_TIMINGS").ok().as_deref())
        })
    }
    #[cfg(not(debug_assertions))]
    {
        false
    }
}

impl SidecarBridgeCpuTrace {
    // A GUI consumer without a native offscreen producer is not 3D activity.
    fn has_offscreen_activity(&self) -> bool {
        self.producer_passes != 0 || self.native_producer_calls != 0 || self.linked_consumers != 0
    }
}

fn record_sidecar_bridge_cpu(phase: SidecarBridgeCpuPhase, elapsed: Duration, pending: usize) {
    if !sidecar_bridge_trace_enabled() {
        return;
    }
    std::thread_local! {
        static TRACE: std::cell::RefCell<SidecarBridgeCpuTrace> =
            std::cell::RefCell::new(SidecarBridgeCpuTrace::default());
    }
    TRACE.with(|cell| {
        let mut trace = cell.borrow_mut();
        let micros = elapsed.as_micros();
        trace.max_pending = trace.max_pending.max(pending);
        match phase {
            SidecarBridgeCpuPhase::Producer { passes, independent } => {
                trace.producer_calls += 1;
                trace.producer_passes += passes as u64;
                trace.producer_us = trace.producer_us.saturating_add(micros);
                trace.producer_max_us = trace.producer_max_us.max(micros);
                trace.independent_calls += u64::from(independent);
            }
            SidecarBridgeCpuPhase::NativeProducer { producers } => {
                trace.native_producer_calls += producers as u64;
                trace.native_producer_us = trace.native_producer_us
                    .saturating_add(micros);
            }
            SidecarBridgeCpuPhase::Consumer { commands, has_predecessor } => {
                trace.consumer_calls += 1;
                trace.consumer_commands += commands as u64;
                trace.consumer_us = trace.consumer_us.saturating_add(micros);
                trace.consumer_max_us = trace.consumer_max_us.max(micros);
                trace.linked_consumers += u64::from(has_predecessor);
            }
        }
        let now = Instant::now();
        let window_start = trace.window_start.get_or_insert(now);
        if now.saturating_duration_since(*window_start) < SIDECAR_BRIDGE_REPORT_INTERVAL {
            return;
        }
        if !trace.has_offscreen_activity() {
            // Do not generate repeated zero-producer reports while only GPUI
            // paints the normal 2D window. Reset the sampling window too.
            *trace = SidecarBridgeCpuTrace {
                window_start: Some(now),
                ..SidecarBridgeCpuTrace::default()
            };
            return;
        }
        log::info!(
            target: "gpui::platform::nova::renderer::present",
            "native_bridge_cpu producer_calls={} producer_passes={} independent_calls={} producer_avg_us={:.1} producer_max_us={} native_producer_calls={} native_producer_host_avg_us={:.1} consumer_calls={} consumer_commands={} linked_consumers={} consumer_avg_us={:.1} consumer_max_us={} pending_peak={} gpu_execution_time=not_measured_by_cpu_trace",
            trace.producer_calls,
            trace.producer_passes,
            trace.independent_calls,
            trace.producer_us as f64 / trace.producer_calls.max(1) as f64,
            trace.producer_max_us,
            trace.native_producer_calls,
            trace.native_producer_us as f64 / trace.native_producer_calls.max(1) as f64,
            trace.consumer_calls,
            trace.consumer_commands,
            trace.linked_consumers,
            trace.consumer_us as f64 / trace.consumer_calls.max(1) as f64,
            trace.consumer_max_us,
            trace.max_pending,
        );
        *trace = SidecarBridgeCpuTrace {
            window_start: Some(now),
            ..SidecarBridgeCpuTrace::default()
        };
    });
}

struct MainPresentDescriptor<'a> {
    extension_submission: Option<SubmissionId>,
    submission_mode: GpuSubmissionMode,
    async_capabilities: AsyncCapabilities,
    pending_submissions: &'a mut Vec<PendingSubmission>,
    frame_resource_index: usize,
    swapchain: SwapchainId,
    render_pass: RenderPassId,
    depth_attachment: DepthAttachment,
    damage: Option<ScissorRect>,
}

fn main_frame<D>(
    device: &mut D,
    descriptor: MainPresentDescriptor<'_>,
    commands: &[RenderCommand],
) -> Result<gfx_core::PresentOutcome>
where
    D: PresentationDevice + CommandDevice + SubmissionDevice + ResourceDevice,
{
    let predecessor = descriptor.extension_submission;
    let pending_before = descriptor.pending_submissions.len();
    let cpu_started = sidecar_bridge_trace_enabled().then(Instant::now);
    let result = NovaRenderer::submit_present_frame(
        descriptor.submission_mode,
        descriptor.async_capabilities,
        descriptor.pending_submissions,
        device,
        descriptor.swapchain,
        descriptor.render_pass,
        commands,
        clear_color(),
        Some(descriptor.depth_attachment),
        descriptor.frame_resource_index,
        descriptor.damage,
    );
    if let Some(started) = cpu_started {
        record_sidecar_bridge_cpu(
            SidecarBridgeCpuPhase::Consumer {
                commands: commands.len(),
                has_predecessor: predecessor.is_some(),
            },
            started.elapsed(),
            descriptor.pending_submissions.len(),
        );
    }
    if descriptor.pending_submissions.len() > pending_before {
        attach_extension_submission(descriptor.pending_submissions, predecessor);
    }
    result
}

// Keep a submitted producer tracked even if a later offscreen consumer fails.
struct ExtensionSubmission<'a> {
    registry: &'a mut super::extensions::RendererRegistry,
    pending: &'a mut Vec<PendingSubmission>,
    frame_resource_index: usize,
}
impl ExtensionSubmission<'_> {
    /// Submit one contiguous graphics run and retain its native completion
    /// handle immediately. In a mixed sequence earlier runs may already have
    /// been submitted when a later Compute/Graphics stage fails.
    fn submit_graphics<D: PresentationDevice>(
        &mut self,
        device: &mut D,
        range: std::ops::Range<usize>,
        independent: bool,
    ) -> Result<Option<SubmissionId>> {
        if range.is_empty() {
            return Ok(None);
        }
        self.registry.graphics_submission_started();
        let selected = &self.registry.passes()[range];
        let passes = selected
            .iter()
            .map(crate::RendererExtensionPass::commands)
            .collect::<Vec<_>>();
        let tags = selected
            .iter()
            .map(|pass| pass.gpu_work_tag)
            .collect::<Vec<_>>();
        let preference = if independent {
            gfx_core::OffscreenQueuePreference::IndependentGraphicsIfAvailable
        } else {
            gfx_core::OffscreenQueuePreference::OrderedGraphics
        };
        let has_tables = selected.iter().any(|pass| pass.sampled_table.is_some());
        let has_runs = selected.iter().any(|pass| pass.run_plan.is_some());
        let submission = if independent && !has_tables && !has_runs {
            device.render_to_textures_independent(&passes, &tags, preference)?
        } else {
            // Preserve producer Arc identity through the native ABI. Only
            // immutable ordered streams participate; independent submission
            // retains its existing queue and lifetime contract.
            let owners = selected.iter().map(|pass| pass.commands.clone()).collect::<Vec<_>>();
            let tables = if has_tables {
                selected.iter().map(|pass| pass.sampled_table).collect::<Vec<_>>()
            } else {
                Vec::new()
            };
            if has_runs {
                let plans = selected.iter().map(|pass| pass.run_plan.clone()).collect::<Vec<_>>();
                device.render_to_textures_runs_profiled(&passes, &owners, &plans, &tables, &tags)?
            } else {
                device.render_to_textures_owned_profiled(&passes, &owners, &tables, &tags)?
            }
        };
        if let Some(submission) = submission {
            self.pending.push(PendingSubmission {
                submission,
                predecessors: SmallVec::new(),
                frame_resource_index: self.frame_resource_index,
                publication: None,
            });
        }
        Ok(submission)
    }

    fn submit<D: PresentationDevice + ResourceDevice + PipelineDevice + SubmissionDevice>(
        mut self,
        device: &mut D,
    ) -> Result<Option<SubmissionId>> {
        // Generic 3D producers submit directly through gfx-core on this
        // device owner, independently of the GPUI 2D frame-graph plan.
        // Track each returned native fence immediately: a later graphics or
        // swapchain failure must never orphan an in-flight 3D allocation.
        let native_started = sidecar_bridge_trace_enabled().then(Instant::now);
        let mut last_native_submission = None;
        let frame_resource_index = self.frame_resource_index;
        let pending = &mut self.pending;
        let native_producer_count =
            self.registry
                .submit_native_offscreen(device, |submission| {
                    pending.push(PendingSubmission {
                        submission,
                        predecessors: SmallVec::new(),
                        frame_resource_index,
                        publication: None,
                    });
                    last_native_submission = Some(submission);
                })?;
        if let Some(start) = native_started
            && native_producer_count != 0
        {
            record_sidecar_bridge_cpu(
                SidecarBridgeCpuPhase::NativeProducer {
                    producers: native_producer_count,
                },
                start.elapsed(),
                self.pending.len(),
            );
        }
        let computes = self.registry.compute_passes().to_vec();
        let mixed = !computes.is_empty();
        if mixed && !device.ordered_mixed_graphics_compute_supported() {
            return Err(gfx_core::Error::Unavailable(
                "native mixed Graphics/Compute offscreen submission is unsupported".into(),
            )
            .into());
        }
        let count = self.registry.passes().len();
        // Reject invalid insertion points and workgroup dimensions before
        // submitting any graphics producer. A rejected plan must not leave
        // half of a frame recorded on the native device.
        let mut last_boundary = 0usize;
        for stage in &computes {
            if stage.after_graphics_pass >= count || stage.after_graphics_pass < last_boundary {
                return Err(gfx_core::Error::InvalidInput(
                    "mixed Compute boundary is outside the ordered graphics sequence".into(),
                )
                .into());
            }
            stage
                .dispatch
                .validate(ResourceDevice::compute_capabilities(device))?;
            last_boundary = stage.after_graphics_pass;
        }
        let independent = !mixed
            && self.registry.independent_producers_only()
            && !self.registry.passes().iter().any(|pass| pass.sampled_table.is_some() || pass.run_plan.is_some())
            && device.independent_graphics_queue_available();
        let cpu_started = (count > 0 && sidecar_bridge_trace_enabled()).then(Instant::now);
        let mut cursor = 0usize;
        let mut last = last_native_submission;
        for stage in computes {
            if let Some(submission) =
                self.submit_graphics(device, cursor..stage.after_graphics_pass, false)?
            {
                last = Some(submission);
            }
            // Dispatch on the same device/primary graphics queue. The backend
            // must transition the preceding attachments to shader-readable
            // states and make any Compute writes visible to the next Graphics
            // run. No CPU fence wait is permitted between these operations.
            let tagged;
            let dispatch = if stage.gpu_work_tag.is_some() && stage.dispatch.gpu_work_tag.is_none()
            {
                tagged = gfx_core::ComputeBindGroupDispatch {
                    gpu_work_tag: stage.gpu_work_tag,
                    ..stage.dispatch
                };
                &tagged
            } else {
                &stage.dispatch
            };
            ResourceDevice::dispatch_compute_bind_group(device, dispatch)?;
            cursor = stage.after_graphics_pass;
        }
        let final_graphics = self.submit_graphics(device, cursor..count, independent)?;
        if let Some(submission) = final_graphics {
            last = Some(submission);
        }
        if let Some(started) = cpu_started {
            record_sidecar_bridge_cpu(
                SidecarBridgeCpuPhase::Producer {
                    passes: count,
                    independent,
                },
                started.elapsed(),
                self.pending.len(),
            );
        }
        // Never substitute an unrelated native producer or a submission
        // preceding the last graphics run. Independent queues retain their
        // existing conservative completion contract.
        self.registry.render_passes_submitted(if independent { None } else { final_graphics });
        Ok(last)
    }
}
pub(super) fn attach_extension_submission(
    pending: &mut Vec<PendingSubmission>,
    predecessor: Option<SubmissionId>,
) {
    if let Some(predecessor) = predecessor
        && let Some(index) = pending
            .iter()
            .position(|entry| entry.submission == predecessor)
        && index + 1 < pending.len()
        && pending[index].publication.is_none()
        && pending.last().is_some_and(|frame| frame.frame_resource_index == pending[index].frame_resource_index)
    {
        let mut producer = pending.remove(index);
        producer.predecessors.push(predecessor);
        if let Some(frame) = pending.last_mut() {
            // Preserve transitive readers and their original completion order.
            // A producer can already own predecessors from an earlier handoff.
            producer.predecessors.append(&mut frame.predecessors);
            frame.predecessors = producer.predecessors;
        }
    }
}

fn render_backdrop_blur_groups<D>(
    device: &mut D,
    source_texture_view: TextureViewId,
    render_pass: RenderPassId,
    filter_render_pass: RenderPassId,
    depth_attachment: DepthAttachment,
    groups: &[PreparedBackdropBlurGroup],
    viewport: gfx_core::Viewport,
) -> Result<()>
where
    D: PresentationDevice,
{
    let pass_count = groups
        .iter()
        .enumerate()
        .map(|(index, group)| {
            usize::from(index == 0 || !group.source_steps.is_empty()) + group.filter_passes.len()
        })
        .sum();
    let mut passes = Vec::with_capacity(pass_count);
    for (group_index, group) in groups.iter().enumerate() {
        let first_group = group_index == 0;
        let source_load_op = if first_group {
            LoadOp::Clear(clear_color())
        } else {
            LoadOp::Load
        };
        let source_depth_attachment = DepthAttachment {
            target: depth_attachment.target,
            depth_load_op: if first_group {
                LoadOp::Clear(1.0)
            } else {
                LoadOp::Load
            },
            stencil_load_op: None,
        };
        // An empty continuation with Load/Load changes no pixels. Do not
        // submit a native offscreen render pass (and its layout transitions)
        // just to preserve the existing source. The first pass must still
        // clear the source even if it contains no geometry.
        if first_group || !group.source_steps.is_empty() {
            passes.push(gfx_core::RenderPassCommands {
                color_attachments: std::slice::from_ref(&source_texture_view),
                render_pass,
                commands: &group.source_steps,
                color_load_op: source_load_op,
                clear_region: if first_group {
                    group.source_clear_region
                } else {
                    None
                },
                depth_attachment: Some(source_depth_attachment),
                viewport: Some(viewport),
                resolve_target: None,
            });
        }
        let filter_load_op = if group.preserve_filtered_pixels {
            LoadOp::Load
        } else {
            LoadOp::Clear(clear_color())
        };
        for pass in &group.filter_passes {
            passes.push(gfx_core::RenderPassCommands {
                color_attachments: std::slice::from_ref(&pass.target_texture_view),
                render_pass: filter_render_pass,
                commands: std::slice::from_ref(&pass.step),
                color_load_op: filter_load_op,
                clear_region: None,
                depth_attachment: None,
                viewport: None,
                resolve_target: None,
            });
        }
    }
    device.render_to_textures(&passes)?;
    Ok(())
}

/// A preserved source with no draw steps has no render attachment work.
/// Ordinary isolated sources must still clear their first pass.
fn source_pass_required(first: bool, preserved: bool, has_steps: bool) -> bool {
    has_steps || (first && !preserved)
}

/// Builds the actual attachment descriptors submitted to the backend. Source
/// draws in every group share the first group's initialized depth footprint.
pub(super) fn color_layer_passes(
    render_pass: RenderPassId,
    filter_render_pass: RenderPassId,
    depth_attachment: DepthAttachment,
    layers: &[PreparedColorLayer],
    viewport: gfx_core::Viewport,
) -> Vec<gfx_core::RenderPassCommands<'_>> {
    let pass_count = layers
        .iter()
        .map(|layer| {
            layer
                .source_groups
                .iter()
                .enumerate()
                .map(|(index, group)| {
                    usize::from(source_pass_required(
                        index == 0,
                        layer.preserve_retained_source,
                        !group.source_steps.is_empty(),
                    )) + group.filter_passes.len()
                })
                .sum::<usize>()
                + layer.filter_passes.len()
        })
        .sum();
    let mut passes = Vec::with_capacity(pass_count);
    for layer in layers {
        for (group_index, group) in layer.source_groups.iter().enumerate() {
            let source_depth_attachment = DepthAttachment {
                target: depth_attachment.target,
                depth_load_op: if group_index == 0 {
                    LoadOp::Clear(1.0)
                } else {
                    LoadOp::Load
                },
                stencil_load_op: None,
            };
            if source_pass_required(
                group_index == 0,
                layer.preserve_retained_source,
                !group.source_steps.is_empty(),
            ) {
                passes.push(gfx_core::RenderPassCommands {
                    color_attachments: std::slice::from_ref(&layer.source_texture_view),
                    render_pass,
                    commands: &group.source_steps,
                    color_load_op: if group_index == 0 && !layer.preserve_retained_source {
                        LoadOp::Clear(clear_color())
                    } else {
                        LoadOp::Load
                    },
                    // A preserved color load keeps the previous texels outside damage, so its
                    // attachment clear (depth, plus the explicit retained-clear quad) is scoped to
                    // the same footprint as every source draw.
                    //
                    // A fresh source pass, however, must not inherit ANY previous texel: this frame
                    // only writes the damage footprint, while later frames composite the whole
                    // target again. Restricting the clear to the damage footprint leaves stale
                    // pixels outside it, which translucent layers then reveal as ghosts of the
                    // previous content. Clear the entire attachment instead.
                    clear_region: if group_index == 0 && layer.preserve_retained_source {
                        group.source_clear_region
                    } else {
                        None
                    },
                    depth_attachment: Some(source_depth_attachment),
                    viewport: Some(viewport),
                    resolve_target: None,
                });
            }
            let filter_load_op = if group.preserve_filtered_pixels {
                LoadOp::Load
            } else {
                LoadOp::Clear(clear_color())
            };
            for pass in &group.filter_passes {
                passes.push(gfx_core::RenderPassCommands {
                    color_attachments: std::slice::from_ref(&pass.target_texture_view),
                    render_pass: filter_render_pass,
                    commands: std::slice::from_ref(&pass.step),
                    color_load_op: filter_load_op,
                    clear_region: None,
                    depth_attachment: None,
                    viewport: None,
                    resolve_target: None,
                });
            }
        }
        let filter_load_op = if layer.preserve_filtered_pixels {
            LoadOp::Load
        } else {
            LoadOp::Clear(clear_color())
        };
        for pass in &layer.filter_passes {
            passes.push(gfx_core::RenderPassCommands {
                color_attachments: std::slice::from_ref(&pass.target_texture_view),
                render_pass: filter_render_pass,
                commands: std::slice::from_ref(&pass.step),
                color_load_op: filter_load_op,
                clear_region: None,
                depth_attachment: None,
                viewport: None,
                resolve_target: None,
            });
        }
    }
    passes
}

fn execute_frame_graph_offscreen<
    D: PresentationDevice + ResourceDevice + PipelineDevice + SubmissionDevice,
>(
    device: &mut D,
    graph: &FrameGraphPlan,
    render_pass: RenderPassId,
    filter_render_pass: RenderPassId,
    depth_attachment: DepthAttachment,
    path_texture_view: TextureViewId,
    path_steps: &[RenderCommand],
    path_mask_cpu_elapsed: &mut Duration,
    element_layers: &[PreparedColorLayer],
    root_layers: &[PreparedColorLayer],
    backdrop_source: Option<TextureViewId>,
    backdrop_groups: &[PreparedBackdropBlurGroup],
    viewport: gfx_core::Viewport,
    extensions: ExtensionSubmission<'_>,
) -> Result<Option<SubmissionId>> {
    // Producers precede every Root/Element/Backdrop consumer, not just the swapchain.
    let extension_submission = extensions.submit(device)?;
    let mut color_passes = Vec::new();
    for pass in graph.offscreen_passes() {
        match pass {
            GraphPass::PathMask => path_mask::render(
                device,
                path_mask::Pass {
                    texture_view: path_texture_view,
                    render_pass,
                    steps: path_steps,
                    depth_attachment,
                    viewport,
                },
                path_mask_cpu_elapsed,
            )?,
            GraphPass::ElementLayers => color_passes.extend(color_layer_passes(
                render_pass,
                filter_render_pass,
                depth_attachment,
                element_layers,
                viewport,
            )),
            GraphPass::RootColor => color_passes.extend(color_layer_passes(
                render_pass,
                filter_render_pass,
                depth_attachment,
                root_layers,
                viewport,
            )),
            GraphPass::BackdropBlur => {
                if !color_passes.is_empty() {
                    device.render_to_textures(&color_passes)?;
                    color_passes.clear();
                }
                if let Some(source_texture_view) = backdrop_source {
                    render_backdrop_blur_groups(
                        device,
                        source_texture_view,
                        render_pass,
                        filter_render_pass,
                        depth_attachment,
                        backdrop_groups,
                        viewport,
                    )?;
                }
            }
            GraphPass::MainPresent => unreachable!("swapchain Present is the graph sink"),
        }
    }
    if !color_passes.is_empty() {
        device.render_to_textures(&color_passes)?;
    }
    Ok(extension_submission)
}

pub(super) fn has_root_backdrop_blurs(frame_upload: &FrameUpload) -> bool {
    if frame_upload.root_color.is_some() {
        // Window backdrop barriers are executed inside the Root source pass.
        return false;
    }
    let mut element_depth = 0usize;
    for batch in &frame_upload.batches {
        match batch {
            UploadedBatch::BeginBlur { .. } => {
                element_depth = element_depth.saturating_add(1);
            }
            UploadedBatch::EndBlur { .. } => {
                element_depth = element_depth.saturating_sub(1);
            }
            UploadedBatch::BackdropBlurs { .. } if element_depth == 0 => return true,
            UploadedBatch::SolidQuads { .. }
            | UploadedBatch::Quads { .. }
            | UploadedBatch::Shadows { .. }
            | UploadedBatch::PathRasterization { .. }
            | UploadedBatch::Paths { .. }
            | UploadedBatch::MonoSprites { .. }
            | UploadedBatch::PolySprites { .. }
            | UploadedBatch::Underlines { .. }
            | UploadedBatch::BackdropBlurs { .. }
            | UploadedBatch::CompositeBlur { .. }
            | UploadedBatch::RendererExtensions { .. } => {}
        }
    }
    false
}

fn dirty_element_blur_indices(
    frame_upload: &FrameUpload,
    dirty_region: &crate::DirtyRegion,
    filters: &FilterRegistry,
    animation_values: &[crate::SceneAnimationValue],
    force_all: bool,
) -> Vec<u32> {
    let ranges = frame_upload.blur_content_ranges();
    if ranges.is_empty() {
        return Vec::new();
    }
    if force_all {
        return ranges.iter().map(|range| range.index).collect();
    }

    let mut dirty = Vec::new();
    for range in ranges {
        // Each captured Layer owns its dirty decision: the source may have a
        // different stable identity, content revision, clip, radius or animated
        // pixel values even when the outer window reports no spatial damage.
        // A composite-only transform leaves the captured source unchanged.
        if let Some(source) = frame_upload.element_blur_source(range.index) {
            if !filters.source_unchanged(range.index, source, animation_values) {
                dirty.push(range.index);
            }
            continue;
        }
        // The synthetic retained-root target has no isolated Scene source:
        // it must still be driven by window-level dirty pixels.
        if dirty_region.is_empty() {
            continue;
        }
        if dirty_region.is_full() {
            dirty.push(range.index);
            continue;
        }
        let Some(config) = frame_upload.blur_config_at(range.index) else {
            dirty.push(range.index);
            continue;
        };
        let [x, y, width, height] = config.bounds();
        if ![x, y, width, height].into_iter().all(f32::is_finite) {
            dirty.push(range.index);
            continue;
        }
        let effect_bounds = Bounds {
            origin: Point {
                x: crate::ScaledPixels(x),
                y: crate::ScaledPixels(y),
            },
            size: Size {
                width: crate::ScaledPixels(width.max(0.0)),
                height: crate::ScaledPixels(height.max(0.0)),
            },
        };
        if dirty_region
            .rects()
            .iter()
            .any(|rect| rect.bounds.intersects(&effect_bounds))
        {
            dirty.push(range.index);
        }
    }
    dirty
}

fn scissor_pixel_area(scissor: ScissorRect) -> usize {
    (scissor.width as usize).saturating_mul(scissor.height as usize)
}

fn render_step_scissor(step: &RenderCommand) -> Option<ScissorRect> {
    step.scissor()
}

impl NovaRenderer {
    fn drawable_pixels(&self) -> usize {
        (self.active_size.width as usize).saturating_mul(self.active_size.height as usize)
    }

    fn backdrop_blur_pixel_metrics(
        &self,
        backdrop_groups: &[PreparedBackdropBlurGroup],
        element_layers: &[PreparedColorLayer],
    ) -> (usize, [usize; 6]) {
        let drawable_pixels = self.drawable_pixels();
        let mut source_pixels = 0usize;
        let mut level_pixels = [0usize; 6];

        let mut record_group = |group: &PreparedBackdropBlurGroup| {
            if !group.source_steps.is_empty() {
                let mut source_scissor = None::<ScissorRect>;
                let mut unbounded = false;
                for step in &group.source_steps {
                    let Some(scissor) = render_step_scissor(step) else {
                        unbounded = true;
                        break;
                    };
                    if scissor.is_empty() {
                        continue;
                    }
                    source_scissor = Some(match source_scissor {
                        Some(current) => union_scissor_rects(current, scissor),
                        None => scissor,
                    });
                }
                source_pixels = source_pixels.saturating_add(if unbounded {
                    drawable_pixels
                } else {
                    source_scissor.map_or(0, scissor_pixel_area)
                });
            }
            for (pass_index, pass) in group.filter_passes.iter().enumerate() {
                let pixels = pass
                    .step
                    .scissor()
                    .map_or(drawable_pixels, scissor_pixel_area);
                let level = pass_index & 1;
                level_pixels[level] = level_pixels[level].saturating_add(pixels);
            }
        };

        for group in backdrop_groups {
            record_group(group);
        }
        for layer in element_layers {
            for group in &layer.source_groups {
                record_group(group);
            }
        }
        drop(record_group);
        for layer in element_layers {
            for (pass_index, pass) in layer.filter_passes.iter().enumerate() {
                let pixels = pass
                    .step
                    .scissor()
                    .map_or(drawable_pixels, scissor_pixel_area);
                let level = pass_index & 1;
                level_pixels[level] = level_pixels[level].saturating_add(pixels);
            }
        }

        (source_pixels, level_pixels)
    }

    fn backdrop_blur_full_target_pixels(&self) -> usize {
        let source_width = self.current_size.width as usize;
        let source_height = self.current_size.height as usize;
        self.frame_upload
            .backdrop_blur_configs()
            .iter()
            .fold(0usize, |total, config| {
                let factor = usize::from(config.downsample().max(1));
                let filtered_width = source_width.div_ceil(factor).max(1);
                let filtered_height = source_height.div_ceil(factor).max(1);
                total
                    .saturating_add(filtered_width.saturating_mul(source_height))
                    .saturating_add(filtered_width.saturating_mul(filtered_height))
            })
    }

    /// Reuse the ordinary extension producer submission chain for direct
    /// mixed roots. Native Graphics/Compute dependencies and retirement
    /// are not reimplemented by the scroll compositor.
    pub(super) fn submit_prepared_extensions<D: PresentationDevice + ResourceDevice + PipelineDevice + SubmissionDevice>(
        &mut self, device: &mut D, slot: usize,
    ) -> Result<Option<SubmissionId>> {
        ExtensionSubmission { registry: &mut self.renderer_registry,
            pending: &mut self.pending_submissions, frame_resource_index: slot }.submit(device)
    }

    pub(super) fn draw_present(
        &mut self,
        upload: FrameUploadSummary,
        packet: &mut PresentationPacket,
        logical_paint: Option<&crate::window::Paint>,
        backdrop_blur_quality: BackdropBlurQuality,
        presentation_timing: &mut Option<crate::platform::frame::ActivePresentationTiming>,
    ) -> Result<bool> {
        let result = self.record_and_submit_present(
            upload,
            packet,
            logical_paint,
            backdrop_blur_quality,
            presentation_timing,
        );
        // Failed/declined presentation can follow a partial write into a uniquely owned version.
        // Do not advertise its previous content token to another slot on the next scene switch.
        if !matches!(result, Ok(true)) {
            self.retained_upload
                .invalidate_slot(self.current_frame_resource_index);
            // Root is invalidated only when its source pass may write, in
            // record_and_submit_present before backend execution. A failed preflight
            // or a compositor-only Present cannot evict untouched root pixels.
        } else if let Err(error) = self.coalesce_idle_static_buffers() {
            // This frame is already submitted; a failed rebind retains the old idle version.
            phases::timed_log!(
                debug,
                "failed to coalesce idle nova static buffers: {error}"
            );
        }
        result
    }

    fn record_and_submit_present(
        &mut self,
        upload: FrameUploadSummary,
        packet: &mut PresentationPacket,
        logical_paint: Option<&crate::window::Paint>,
        backdrop_blur_quality: BackdropBlurQuality,
        presentation_timing: &mut Option<crate::platform::frame::ActivePresentationTiming>,
    ) -> Result<bool> {
        #[cfg(target_os = "windows")]
        let present_pipeline_started_at = Instant::now(); // Profiling, never a visual sample.
        if let Some(timing) = presentation_timing.as_mut() {
            timing.renderer_scene_prepare =
                Instant::now().saturating_duration_since(timing.frame_started_at);
        }
        let submission_prepare_started = Instant::now();
        self.prepare_frame_submission(packet.frame_time)?;
        if let Some(timing) = presentation_timing.as_mut() {
            timing.submission_prepare = submission_prepare_started.elapsed();
        }
        let retained_resource_prepare_started = Instant::now();
        if self.atlas.has_pending_removals() {
            // A retained Scene stores AtlasTile identities directly. Asset/cache eviction can queue
            // a removal after that Scene was built but before this submission starts, so never
            // deallocate a tile that the Scene about to be encoded still samples.
            let mut live_scene_tiles = FxHashSet::default();
            packet.paint.collect_atlas_tile_ids_into(&mut live_scene_tiles);
            if self.atlas.has_retirable_pending_removals(&live_scene_tiles) {
                self.wait_pending_submissions()?;
                self.atlas.apply_pending_removals_except(&live_scene_tiles);
            }
        }
        self.sync_atlas_textures_for_current_backend()?;
        self.ensure_quad_capacity()?;
        self.ensure_path_rasterization_capacity()?;
        if let Some(timing) = presentation_timing.as_mut() {
            timing.retained_resource_prepare = retained_resource_prepare_started.elapsed();
        }
        let frame_started = Instant::now();
        let backend_label = self.backend_info.label();
        let source_extent = self.active_size;
        if source_extent.width > self.current_size.width
            || source_extent.height > self.current_size.height
        {
            anyhow::bail!(
                "presentation source extent {}x{} exceeds retained target {}x{}",
                source_extent.width,
                source_extent.height,
                self.current_size.width,
                self.current_size.height,
            );
        }
        lock_backend(&self.backend).set_swapchain_source_extent(
            self.swapchain,
            Extent2d::new(source_extent.width, source_extent.height)?,
        )?;
        let render_viewport = gfx_core::Viewport {
            origin: gfx_core::SignedOrigin2d::ZERO,
            extent: Extent2d::new(source_extent.width, source_extent.height)?,
            reference_extent: Extent2d::new(self.current_size.width, self.current_size.height)?,
            mapping: gfx_core::ViewportMapping::Scaled,
        };
        let async_capabilities = lock_backend(&self.backend).async_capabilities();
        let native_partial_presentation = lock_backend(&self.backend)
            .surface_capabilities(self.swapchain)
            .partial_presentation;
        let submission_mode = self.presentation_submission_mode();
        let has_compositor_descriptors = self.has_compositor_descriptors();
        let has_filters = !self.frame_upload.backdrop_blur_configs().is_empty();
        let has_root_backdrop_blurs = has_root_backdrop_blurs(&self.frame_upload);
        let has_element_blurs = self.frame_upload.has_element_blurs();

        let backdrop_source_atlas_textures = if has_compositor_descriptors {
            self.frame_upload.backdrop_source_atlas_texture_ids()
        } else {
            Default::default()
        };
        let backdrop_source_atlas_tiles = if has_compositor_descriptors {
            self.frame_upload.backdrop_source_atlas_tiles()
        } else {
            Default::default()
        };
        let atlas = Arc::clone(&self.atlas);
        let atlas_upload = frame_upload::queue::AtlasUpload::new(&atlas);
        let atlas_content_generation = atlas_upload.content_generation();
        let atlas_generation_changed = self.filters.atlas_generation != atlas_content_generation;
        let text_raster = self.retained_upload.text_raster_token();
        let residency_paint = logical_paint.unwrap_or(&packet.paint);
        self.reconcile_scroll_residency(residency_paint);
        let no_scroll_layers = residency_paint.layers.frames.is_empty();
        if self.raster_tiles.bytes() != 0 && (no_scroll_layers || self.submitted_frames % 120 == 0) {
            // A root without scroll sources cannot reuse any old tile.
            // Retire only idle allocations; busy readers keep their native
            // ownership and are checked again on subsequent ordinary frames.
            let age = if no_scroll_layers { 0 } else { 120 };
            if let Err(error) = lock_backend(&self.backend).trim_raster_tiles(&mut self.raster_tiles, Some(age)) {
                log::debug!("failed to trim idle scroll tiles: {error}");
            }
        }
        if no_scroll_layers {
            self.scroll_outside_root = None;
            // This is nonblocking; the helper rejects outstanding native
            // users and must retire tile descriptors before slot buffers.
            if self.raster_tiles.bytes() == 0 {
                self.destroy_scroll_composite_slots();
            }
        }
        let text_raster_changed = self.submitted_text_raster != text_raster;
        if text_raster_changed {
            // Shader context can change cached glyph pixels even when the
            // Scene and atlas are identical, including in-place buffer writes.
            self.invalidate_backdrop_blur_cache();
            self.command_scratch.force_full_backdrop_blur_refresh = true;
            // Glyphs outside local UI damage can change as well. Native
            // presentation metadata must cover the newly rasterized context.
            packet.partial_present_mode = PartialPresentMode::FullRedraw;
        }
        let backdrop_source_atlas_dirty = has_compositor_descriptors
            && atlas_upload.touches_source_tiles(
                &backdrop_source_atlas_textures,
                &backdrop_source_atlas_tiles,
            );
        let shared_blur_cache_invalid =
            has_filters && self.filters.refresh_required(backdrop_blur_quality);
        let atlas_dirty_layers =
            if has_element_blurs && atlas_generation_changed && !shared_blur_cache_invalid {
                atlas_upload.touches_layers(&self.frame_upload)
            } else {
                SmallVec::new()
            };
        let atlas_source_dirty = backdrop_source_atlas_dirty || !atlas_dirty_layers.is_empty();
        if atlas_source_dirty {
            // Atlas-space writes can change pixels outside the UI dirty rect.
            // Until their output footprint has been proven in window space,
            // native presentation must not publish only that UI rectangle.
            packet.partial_present_mode = PartialPresentMode::FullRedraw;
        }
        // Atlas coordinates are independent of window damage. Repaint the
        // selected sources in full, including ancestors and later backdrops,
        // without invalidating unrelated retained filter textures.
        self.command_scratch.force_full_backdrop_blur_refresh |= atlas_source_dirty;
        let backdrop_blur_refresh_required = has_root_backdrop_blurs
            && (packet.force_full_backdrop_blur_refresh
                || packet.backdrop_blur_damage.refresh_required()
                || atlas_source_dirty
                || shared_blur_cache_invalid);
        let mut dirty_element_indices = dirty_element_blur_indices(
            &self.frame_upload,
            &packet.dirty_region,
            &self.filters,
            &self.frame_upload.sampled_animation_values,
            // Full drawable damage must also invalidate retained source scissors.
            // A cached source proof from the old viewport is not sufficient here.
            shared_blur_cache_invalid || packet.force_full_backdrop_blur_refresh,
        );
        for index in atlas_dirty_layers {
            if !dirty_element_indices.contains(&index) {
                dirty_element_indices.push(index);
            }
        }
        let element_blur_refresh_required = has_element_blurs && !dirty_element_indices.is_empty();
        let root_force_full = self.root_color.content_version().is_none()
            || packet.force_full_backdrop_blur_refresh
            || atlas_source_dirty
            || text_raster_changed;
        if let Some(root) = self.frame_upload.root_color
            && (root_force_full || !packet.dirty_region.is_empty() || shared_blur_cache_invalid)
        {
            dirty_element_indices.push(root.index);
        }
        if backdrop_blur_refresh_required || element_blur_refresh_required {
            self.filters.begin_refresh();
        }
        let present_damage = (native_partial_presentation
            && upload.unsupported_batches.total() == 0)
            .then(|| packet_scissor(packet, self.active_size))
            .flatten();
        let present_damage = present_damage.filter(|damage| {
            let drawable_pixels = self.drawable_pixels();
            drawable_pixels == 0
                || u64::from(damage.width)
                    * u64::from(damage.height)
                    * PARTIAL_PRESENT_MAX_DAMAGE_AREA_RECIPROCAL
                    <= drawable_pixels as u64
        });
        // Native dirty-rect presentation and retained scene-color damage are
        // independent. Vulkan cannot trust rotating backbuffer contents, but
        // it can still scissor the retained offscreen scene before a full present.
        let retained_partial = self.frame_upload.root_color.is_some()
            && !packet.dirty_region.is_full()
            && !packet.dirty_region.is_empty();
        if present_damage.is_some() || retained_partial {
            crate::diagnostics::performance_metrics::record_partial_redraw();
        } else if packet.partial_present_mode == PartialPresentMode::Partial {
            crate::diagnostics::performance_metrics::record_full_redraw_fallback();
        }

        self.prepare_commands(packet.paint.scene.revision);
        self.prepare_path_mask_draw_steps(packet.paint.scene.revision);
        let backdrop_blur_groups = if backdrop_blur_refresh_required {
            self.prepare_backdrop_blur_groups(true)
        } else {
            Vec::new()
        };
        let element_blur_layers =
            self.prepare_color_layers(&dirty_element_indices, root_force_full);
        let root_scene_color_cached = self.frame_upload.root_color.is_some();
        let root_scene_color_refreshes = element_blur_layers
            .iter()
            .filter(|layer| {
                Some(layer.index) == self.frame_upload.root_color.map(|root| root.index)
            })
            .count();
        // Unlike the main swapchain pass count, this measures actual root
        // source geometry replay after batch-level culling. Useful for
        // verifying that a small animation no longer replays static chrome.
        let retained_root_draw_steps: usize = element_blur_layers
            .iter()
            .filter(|layer| {
                Some(layer.index) == self.frame_upload.root_color.map(|root| root.index)
            })
            .flat_map(|layer| &layer.source_groups)
            .map(|group| group.source_steps.len())
            .sum();
        let filter_source_draw_steps: usize = backdrop_blur_groups
            .iter()
            .map(|group| group.source_steps.len())
            .sum::<usize>()
            .saturating_add(
                element_blur_layers
                    .iter()
                    .filter(|layer| {
                        Some(layer.index) != self.frame_upload.root_color.map(|root| root.index)
                    })
                    .flat_map(|layer| &layer.source_groups)
                    .map(|group| group.source_steps.len())
                    .sum::<usize>(),
            );
        let (blur_source_pixels, blur_level_pixels) =
            self.backdrop_blur_pixel_metrics(&backdrop_blur_groups, &element_blur_layers);
        let blur_target_pixels = blur_level_pixels.iter().copied().sum::<usize>();
        let blur_full_target_pixels = self.backdrop_blur_full_target_pixels();
        let command_count = self.command_scratch.commands().len();
        let command_cache_hit = self.command_scratch.command_cache_hit;
        let path_command_count = self.command_scratch.path_commands().len();
        let path_mask_cache_hit = self.command_scratch.path_mask_cache_hit;
        let path_draw_plan = path_mask::ordered_draw_plan_token(
            self.command_scratch.path_commands(),
            self.pipelines.path_rasterization,
            self.path_rasterization_bind_group,
            upload.path_vertex_count,
            self.frame_upload.path_rasterization_vertices.len(),
        );
        let path_mask_key = path_mask::Key {
            // The resident mask depends on BOTH packed vertex bytes and the exact
            // subset/order of path draw steps. A multi-batch scene can now reuse
            // its mask without trusting a stale result after a batch reorder.
            content: path_draw_plan.and_then(|_| self.retained_upload.path_mask_token()),
            draw_plan: path_draw_plan,
            texture_view: self.path_texture_view,
            target_size: self.path_texture_size,
            viewport: self.active_size,
            format: self.surface_format,
            pipeline: self.pipelines.path_rasterization,
        };
        let render_path_mask =
            path_command_count != 0 && self.path_mask_residency.begin(path_mask_key);
        let mut path_mask_cpu_elapsed = Duration::ZERO;
        let (root_color_layers, element_blur_layers): (Vec<_>, Vec<_>) =
            element_blur_layers.into_iter().partition(|layer| {
                Some(layer.index) == self.frame_upload.root_color.map(|root| root.index)
            });
        let root_access = if !root_scene_color_cached {
            super::frame_graph::RootColorAccess::Absent
        } else if root_color_layers.is_empty() {
            super::frame_graph::RootColorAccess::Resident
        } else {
            super::frame_graph::RootColorAccess::Refresh
        };
        let graph = FrameGraphPlan::compile(
            render_path_mask,
            element_blur_layers.len(),
            backdrop_blur_groups.len(),
            root_access,
            has_element_blurs,
        );
        let mask_pass_count = usize::from(graph.requires(GraphPass::PathMask));
        let main_pass_count = usize::from(graph.requires(GraphPass::MainPresent));
        if self.diagnostics.enabled {
            let versioned_layers = dirty_element_indices
                .iter()
                .filter(|index| self.filters.layer_content_version(**index).is_some())
                .count();
            phases::timed_log!(
                debug,
                "nova render graph: nodes={} logical_resources={} inferred_hazards={} refreshed_layer_targets={} previously_versioned_layers={} path_mask={} element_layers={} backdrop={} main_present={}",
                graph.node_count(),
                graph.resource_count(),
                graph.hazard_count(),
                element_blur_layers.len(),
                versioned_layers,
                graph.requires(GraphPass::PathMask),
                graph.requires(GraphPass::ElementLayers),
                graph.requires(GraphPass::BackdropBlur),
                graph.requires(GraphPass::MainPresent),
            );
        }
        let backdrop_blur_refreshed: bool;
        let element_blur_refreshed: bool;
        let blur_group_pass_count =
            backdrop_blur_groups
                .iter()
                .enumerate()
                .fold(0usize, |total, (index, group)| {
                    total.saturating_add(
                        usize::from(index == 0 || !group.source_steps.is_empty())
                            .saturating_add(group.filter_passes.len()),
                    )
                });
        let element_blur_pass_count =
            element_blur_layers
                .iter()
                .chain(&root_color_layers)
                .fold(0usize, |total, layer| {
                    let source_passes = layer.source_groups.iter().enumerate().fold(
                        0usize,
                        |total, (index, group)| {
                            total.saturating_add(
                                usize::from(source_pass_required(
                                    index == 0,
                                    layer.preserve_retained_source,
                                    !group.source_steps.is_empty(),
                                ))
                                .saturating_add(group.filter_passes.len()),
                            )
                        },
                    );
                    total
                        .saturating_add(source_passes)
                        .saturating_add(layer.filter_passes.len())
                });
        let composite_pass_count = blur_group_pass_count.saturating_add(element_blur_pass_count);
        crate::diagnostics::performance_metrics::record_gpu_pass_metrics(
            mask_pass_count,
            main_pass_count,
            composite_pass_count,
        );

        let unsupported = upload.unsupported_batches;
        let static_uploads = self
            .retained_upload
            .static_upload_mask(self.current_frame_resource_index);
        let quad_upload_plan = self.retained_upload.quad_upload_plan(
            self.current_frame_resource_index,
            self.frame_upload.quads.len(),
        );
        let mono_sprite_upload_plan = self.retained_upload.monochrome_sprite_upload_plan(
            self.current_frame_resource_index,
            self.frame_upload.mono_sprites.len(),
        );
        let upload_static = !static_uploads.is_empty();
        let animated_upload_bytes = self.frame_upload.animated_upload_bytes();
        let mut mapped_upload_bytes = if upload_static {
            static_uploads.mapped_upload_bytes(&self.frame_upload, has_compositor_descriptors)
        } else {
            animated_upload_bytes
        };
        if static_uploads.quad {
            mapped_upload_bytes = mapped_upload_bytes
                .saturating_sub(self.frame_upload.quads.len())
                .saturating_add(quad_upload_plan.uploaded_bytes(self.frame_upload.quads.len()));
        }
        if static_uploads.mono_sprite {
            mapped_upload_bytes = mapped_upload_bytes
                .saturating_sub(self.frame_upload.mono_sprites.len())
                .saturating_add(
                    mono_sprite_upload_plan.uploaded_bytes(self.frame_upload.mono_sprites.len()),
                );
        }
        let uploaded_bytes = mapped_upload_bytes;
        let breakdown = if upload_static {
            let mut breakdown = self.frame_upload.upload_breakdown();
            breakdown.quad_bytes = quad_upload_plan.uploaded_bytes(self.frame_upload.quads.len());
            breakdown.mono_sprite_bytes =
                mono_sprite_upload_plan.uploaded_bytes(self.frame_upload.mono_sprites.len());
            breakdown.animation_bytes = 0;
            breakdown
        } else {
            crate::diagnostics::performance_metrics::FrameUploadBreakdown {
                animation_bytes: mapped_upload_bytes,
                ..Default::default()
            }
        };
        crate::diagnostics::performance_metrics::record_frame_upload_breakdown(breakdown);
        crate::diagnostics::performance_metrics::record_backdrop_blur_primitive_count(
            upload.backdrop_blur_count as usize,
        );
        if self.diagnostics.should_warn_unsupported(unsupported) {
            phases::timed_log!(
                warn,
                concat!(
                    "nova-gfx unsupported or fallback batches: backend={} ",
                    "paths={} surfaces={} backdrop_blurs={} backdrop_blur_tint_fallbacks={} ",
                    "enable RendererOptions::frame_metrics for every-frame details"
                ),
                backend_label,
                unsupported.paths,
                unsupported.surfaces,
                unsupported.backdrop_blurs,
                unsupported.backdrop_blur_tint_fallbacks,
            );
        }
        if self.diagnostics.enabled {
            phases::timed_log!(
                debug,
                concat!(
                    "nova-gfx frame diagnostics: backend={} alpha_swapchain={:?} ",
                    "alpha_output={:?} premultiplied={} quads={} shadows={} paths={} ",
                    "path_vertices={} mono_sprites={} poly_sprites={} underlines={} ",
                    "commands={} command_cache_hit={} path_commands={} path_mask_cache_hit={} gpu_passes={} upload_bytes={} ",
                    "async_submission={} async_wait={} async_presentation={} ",
                    "native_partial_presentation={} retained_root={} ",
                    "retained_root_refreshes={} main_swapchain_steps={} ",
                    "retained_root_commands={} filter_source_commands={} ",
                    "present_damage={:?} dirty_mode={:?} dirty_full={} dirty_rects={} ",
                    "dirty_area={} backdrop_blur_refresh={} element_blur_refresh={} ",
                    "element_blur_dirty_layers={} blur_source_atlas_dirty={} ",
                    "blur_atlas_generation_changed={} blur_source_atlas_textures={} blur_groups={} ",
                    "blur_source_pixels={} blur_horizontal_pixels={} blur_final_pixels={} ",
                    "blur_target_pixels={} blur_full_target_pixels={} ",
                    "animation_bindings={} animation_values={} threading={:?}"
                ),
                backend_label,
                self.surface_alpha.swapchain_mode,
                self.surface_alpha.output_mode,
                self.surface_alpha.outputs_premultiplied_alpha(),
                upload.quad_count,
                upload.shadow_count,
                upload.path_sprite_count,
                upload.path_vertex_count,
                upload.mono_sprite_count,
                upload.poly_sprite_count,
                upload.underline_count,
                command_count,
                command_cache_hit,
                path_command_count,
                path_mask_cache_hit,
                mask_pass_count
                    .saturating_add(main_pass_count)
                    .saturating_add(composite_pass_count),
                uploaded_bytes,
                async_capabilities.async_submission,
                async_capabilities.async_wait,
                async_capabilities.async_presentation,
                native_partial_presentation,
                root_scene_color_cached,
                root_scene_color_refreshes,
                command_count,
                retained_root_draw_steps,
                filter_source_draw_steps,
                present_damage,
                packet.partial_present_mode,
                packet.dirty_region.is_full(),
                packet.dirty_region.rect_count(),
                packet.dirty_region.area(),
                backdrop_blur_refresh_required,
                element_blur_refresh_required,
                dirty_element_indices.len(),
                backdrop_source_atlas_dirty,
                atlas_generation_changed,
                backdrop_source_atlas_textures.len(),
                backdrop_blur_groups.len(),
                blur_source_pixels,
                blur_level_pixels[0],
                blur_level_pixels[1],
                blur_target_pixels,
                blur_full_target_pixels,
                upload.animation_binding_count,
                upload.animation_value_count,
                async_capabilities.threading_mode,
            );
        } else {
            phases::timed_log!(
                trace,
                concat!(
                    "nova-gfx frame upload: alpha_swapchain={:?} alpha_output={:?} ",
                    "quads={} shadows={} paths={} mono_sprites={} poly_sprites={} ",
                    "underlines={} commands={} path_commands={} gpu_passes={}"
                ),
                self.surface_alpha.swapchain_mode,
                self.surface_alpha.output_mode,
                upload.quad_count,
                upload.shadow_count,
                upload.path_sprite_count,
                upload.mono_sprite_count,
                upload.poly_sprite_count,
                upload.underline_count,
                command_count,
                path_command_count,
                mask_pass_count
                    .saturating_add(main_pass_count)
                    .saturating_add(composite_pass_count),
            );
        }

        let depth_attachment = self.depth_attachment();
        let frame_buffers = self.frame_buffer_targets();
        let backdrop_blur_source_texture_view = if has_root_backdrop_blurs {
            Some(
                self.filters
                    .targets
                    .as_ref()
                    .context("missing nova backdrop blur targets")?
                    .source
                    .context("missing nova root backdrop source")?
                    .texture_view,
            )
        } else {
            None
        };
        let atlas_texture_region_count: usize;
        let atlas_texture_upload_bytes: usize;
        let backend_work_started = Instant::now();
        let atlas_resource_descriptor = self.atlas_resource_descriptor();

        // Offscreen writes are not transactional with DXGI/WSI Present.
        // A backend can finish replacing retained color texels and then
        // report deferred/failed Present. Invalidate only the graph's actual
        // write targets before issuing any GPU command; their new versions
        // are published below only after successful native submission.
        // All retained targets skipped by the graph remain safely resident.
        self.filters
            .invalidate_inflight_layer_writes(element_blur_layers.iter().map(|layer| layer.index));
        if !root_color_layers.is_empty() {
            self.root_color.invalidate();
        }
        // Main Present is the fence whose completion certifies the frame's
        // versioned Root/Filter writes. Record this boundary before any backend
        // call; a previous frame's pending fence must never be stamped again.
        let pending_submission_count_before = self.pending_submissions.len();
        #[cfg(target_os = "windows")]
        let backend_submit_started_at = Instant::now(); // Includes encoding/offscreen/Present.
        let backend_scope = phases::enter(Phase::BackendSubmit);
        let render_result: Result<(bool, Option<gfx_core::PresentTimings>)> =
            match &mut *lock_backend(&self.backend) {
                #[cfg(all(
                    feature = "nova-gfx-opengl",
                    any(target_os = "windows", target_os = "linux", target_os = "android")
                ))]
                NovaBackend::OpenGl(device) => {
                    if let Some(timing) = presentation_timing.as_mut() {
                        timing.command_prepare =
                            backend_work_started.saturating_duration_since(frame_started);
                    }
                    let upload_started = Instant::now();
                    upload_frame_buffers(
                        device,
                        FrameBufferUpload {
                            buffers: frame_buffers,
                            source: &self.frame_upload,
                            has_compositor_descriptors,
                            static_uploads,
                            quad_upload_plan: &quad_upload_plan,
                            mono_sprite_upload_plan: &mono_sprite_upload_plan,
                        },
                    )?;
                    let buffer_upload_elapsed = upload_started.elapsed();
                    if let Some(timing) = presentation_timing.as_mut() {
                        timing.buffer_upload = buffer_upload_elapsed;
                    }
                    let buffer_upload_elapsed_ms = buffer_upload_elapsed.as_millis();
                    let atlas_started = Instant::now();
                    let atlas_stats = upload_pending_atlas(
                        atlas_upload,
                        device,
                        &mut self.gpu_atlas_textures,
                        &mut self.scroll_composite_slots,
                        backend_label,
                        &atlas_resource_descriptor,
                    )?;
                    let atlas_upload_elapsed = atlas_started.elapsed();
                    if let Some(timing) = presentation_timing.as_mut() {
                        timing.atlas_upload = atlas_upload_elapsed;
                    }
                    let atlas_upload_elapsed_ms = atlas_upload_elapsed.as_millis();
                    atlas_texture_region_count = atlas_stats.upload_count;
                    atlas_texture_upload_bytes = atlas_stats.uploaded_bytes;
                    record_nova_upload_metrics(mapped_upload_bytes, atlas_stats);
                    let offscreen_started = Instant::now();
                    let extension_submission = execute_frame_graph_offscreen(
                        device,
                        &graph,
                        self.render_pass,
                        self.pipelines.filter_render_pass,
                        depth_attachment,
                        self.path_texture_view,
                        self.command_scratch.path_commands(),
                        &mut path_mask_cpu_elapsed,
                        &element_blur_layers,
                        &root_color_layers,
                        backdrop_blur_source_texture_view,
                        &backdrop_blur_groups,
                        render_viewport,
                        ExtensionSubmission {
                            registry: &mut self.renderer_registry,
                            pending: &mut self.pending_submissions,
                            frame_resource_index: self.current_frame_resource_index,
                        },
                    )?;
                    backdrop_blur_refreshed = graph.requires(GraphPass::BackdropBlur);
                    element_blur_refreshed = graph.requires(GraphPass::ElementLayers);
                    let offscreen_elapsed = offscreen_started.elapsed();
                    if let Some(timing) = presentation_timing.as_mut() {
                        timing.offscreen_render = offscreen_elapsed;
                    }
                    let offscreen_elapsed_ms = offscreen_elapsed.as_millis();
                    let present_started = Instant::now();
                    if let Some(timing) = presentation_timing.as_mut() {
                        timing.frame_prepare_upload =
                            present_started.saturating_duration_since(frame_started);
                    }
                    let presentation_frame = main_frame(
                        device,
                        MainPresentDescriptor {
                            extension_submission,
                            submission_mode,
                            async_capabilities,
                            pending_submissions: &mut self.pending_submissions,
                            frame_resource_index: self.current_frame_resource_index,
                            swapchain: self.swapchain,
                            render_pass: self.render_pass,
                            depth_attachment,
                            damage: present_damage,
                        },
                        self.command_scratch.commands(),
                    )?;
                    if let Some(submission) = presentation_frame
                        .frame()
                        .and_then(|frame| frame.submission)
                    {
                        // The UI consumer is the last user of any old sidecar
                        // color/depth/placement resources retired this frame.
                        // Bind their retirement to this real native fence.
                        self.renderer_registry.gpu_submission_accepted(submission);
                        if submission_mode == GpuSubmissionMode::Synchronous
                            || !async_capabilities.async_presentation
                        {
                            // submit_present_frame already waited for this
                            // submission in the synchronous presentation path.
                            self.renderer_registry.gpu_submission_completed(submission);
                        }
                    }
                    let did_present = presentation_frame.was_presented();
                    let backend_presentation_timings =
                        presentation_frame.frame().and_then(|frame| frame.timings);
                    if let Some(timing) = presentation_timing.as_mut() {
                        timing.backend_present = present_started.elapsed();
                    }
                    let present_elapsed_ms = present_started.elapsed().as_millis();
                    let total_elapsed_ms = frame_started.elapsed().as_millis();
                    if self.diagnostics.should_warn_slow_frame(total_elapsed_ms) {
                        phases::timed_log!(
                            warn,
                            concat!(
                                "nova-gfx frame stages: backend={} total_ms={} ",
                                "buffer_upload_ms={} atlas_upload_ms={} offscreen_ms={} extension_prepare_us={} ",
                                "present_ms={} native_record_us={} native_present_us={} native_signal_us={} native_cleanup_us={} submission_mode={:?} atlas_uploads={} ",
                                "atlas_bytes={} blur_groups={} element_blur_layers={}"
                            ),
                            backend_label,
                            total_elapsed_ms,
                            buffer_upload_elapsed_ms,
                            atlas_upload_elapsed_ms,
                            offscreen_elapsed_ms,
                            presentation_timing
                                .as_ref()
                                .map_or(0, |timing| timing.renderer_extension_prepare.as_micros()),
                            present_elapsed_ms,
                            backend_presentation_timings
                                .map_or(0, |timing| timing.command_record.as_micros()),
                            backend_presentation_timings
                                .map_or(0, |timing| timing.queue_present.as_micros()),
                            backend_presentation_timings
                                .map_or(0, |timing| timing.queue_submit.as_micros()),
                            backend_presentation_timings
                                .map_or(0, |timing| timing.post_present_cleanup.as_micros()),
                            submission_mode,
                            atlas_stats.upload_count,
                            atlas_stats.uploaded_bytes,
                            backdrop_blur_groups.len(),
                            element_blur_layers.len(),
                        );
                    }
                    Ok((did_present, backend_presentation_timings))
                }
                #[cfg(all(feature = "nova-gfx-dx11", target_os = "windows"))]
                NovaBackend::Dx11(device) => {
                    if let Some(timing) = presentation_timing.as_mut() {
                        timing.command_prepare =
                            backend_work_started.saturating_duration_since(frame_started);
                    }
                    let upload_started = Instant::now();
                    upload_frame_buffers(
                        device,
                        FrameBufferUpload {
                            buffers: frame_buffers,
                            source: &self.frame_upload,
                            has_compositor_descriptors,
                            static_uploads,
                            quad_upload_plan: &quad_upload_plan,
                            mono_sprite_upload_plan: &mono_sprite_upload_plan,
                        },
                    )?;
                    let buffer_upload_elapsed = upload_started.elapsed();
                    if let Some(timing) = presentation_timing.as_mut() {
                        timing.buffer_upload = buffer_upload_elapsed;
                    }
                    let buffer_upload_elapsed_ms = buffer_upload_elapsed.as_millis();
                    let atlas_started = Instant::now();
                    let atlas_stats = upload_pending_atlas(
                        atlas_upload,
                        device,
                        &mut self.gpu_atlas_textures,
                        &mut self.scroll_composite_slots,
                        backend_label,
                        &atlas_resource_descriptor,
                    )?;
                    let atlas_upload_elapsed = atlas_started.elapsed();
                    if let Some(timing) = presentation_timing.as_mut() {
                        timing.atlas_upload = atlas_upload_elapsed;
                    }
                    let atlas_upload_elapsed_ms = atlas_upload_elapsed.as_millis();
                    atlas_texture_region_count = atlas_stats.upload_count;
                    atlas_texture_upload_bytes = atlas_stats.uploaded_bytes;
                    record_nova_upload_metrics(mapped_upload_bytes, atlas_stats);
                    let offscreen_started = Instant::now();
                    let extension_submission = execute_frame_graph_offscreen(
                        device,
                        &graph,
                        self.render_pass,
                        self.pipelines.filter_render_pass,
                        depth_attachment,
                        self.path_texture_view,
                        self.command_scratch.path_commands(),
                        &mut path_mask_cpu_elapsed,
                        &element_blur_layers,
                        &root_color_layers,
                        backdrop_blur_source_texture_view,
                        &backdrop_blur_groups,
                        render_viewport,
                        ExtensionSubmission {
                            registry: &mut self.renderer_registry,
                            pending: &mut self.pending_submissions,
                            frame_resource_index: self.current_frame_resource_index,
                        },
                    )?;
                    backdrop_blur_refreshed = graph.requires(GraphPass::BackdropBlur);
                    element_blur_refreshed = graph.requires(GraphPass::ElementLayers);
                    let offscreen_elapsed = offscreen_started.elapsed();
                    if let Some(timing) = presentation_timing.as_mut() {
                        timing.offscreen_render = offscreen_elapsed;
                    }
                    let offscreen_elapsed_ms = offscreen_elapsed.as_millis();
                    let present_started = Instant::now();
                    if let Some(timing) = presentation_timing.as_mut() {
                        timing.frame_prepare_upload =
                            present_started.saturating_duration_since(frame_started);
                    }
                    let presentation_frame = main_frame(
                        device,
                        MainPresentDescriptor {
                            extension_submission,
                            submission_mode,
                            async_capabilities,
                            pending_submissions: &mut self.pending_submissions,
                            frame_resource_index: self.current_frame_resource_index,
                            swapchain: self.swapchain,
                            render_pass: self.render_pass,
                            depth_attachment,
                            damage: present_damage,
                        },
                        self.command_scratch.commands(),
                    )?;
                    if let Some(submission) = presentation_frame
                        .frame()
                        .and_then(|frame| frame.submission)
                    {
                        // The UI consumer is the last user of any old sidecar
                        // color/depth/placement resources retired this frame.
                        // Bind their retirement to this real native fence.
                        self.renderer_registry.gpu_submission_accepted(submission);
                        if submission_mode == GpuSubmissionMode::Synchronous
                            || !async_capabilities.async_presentation
                        {
                            // submit_present_frame already waited for this
                            // submission in the synchronous presentation path.
                            self.renderer_registry.gpu_submission_completed(submission);
                        }
                    }
                    let did_present = presentation_frame.was_presented();
                    let backend_presentation_timings =
                        presentation_frame.frame().and_then(|frame| frame.timings);
                    if let Some(timing) = presentation_timing.as_mut() {
                        timing.backend_present = present_started.elapsed();
                    }
                    let present_elapsed_ms = present_started.elapsed().as_millis();
                    let total_elapsed_ms = frame_started.elapsed().as_millis();
                    if self.diagnostics.should_warn_slow_frame(total_elapsed_ms) {
                        phases::timed_log!(
                            warn,
                            concat!(
                                "nova-gfx frame stages: backend={} total_ms={} ",
                                "buffer_upload_ms={} atlas_upload_ms={} offscreen_ms={} extension_prepare_us={} ",
                                "present_ms={} native_record_us={} native_present_us={} native_signal_us={} native_cleanup_us={} submission_mode={:?} atlas_uploads={} ",
                                "atlas_bytes={} blur_groups={} element_blur_layers={}"
                            ),
                            backend_label,
                            total_elapsed_ms,
                            buffer_upload_elapsed_ms,
                            atlas_upload_elapsed_ms,
                            offscreen_elapsed_ms,
                            presentation_timing
                                .as_ref()
                                .map_or(0, |timing| timing.renderer_extension_prepare.as_micros()),
                            present_elapsed_ms,
                            backend_presentation_timings
                                .map_or(0, |timing| timing.command_record.as_micros()),
                            backend_presentation_timings
                                .map_or(0, |timing| timing.queue_present.as_micros()),
                            backend_presentation_timings
                                .map_or(0, |timing| timing.queue_submit.as_micros()),
                            backend_presentation_timings
                                .map_or(0, |timing| timing.post_present_cleanup.as_micros()),
                            submission_mode,
                            atlas_stats.upload_count,
                            atlas_stats.uploaded_bytes,
                            backdrop_blur_groups.len(),
                            element_blur_layers.len(),
                        );
                    }
                    Ok((did_present, backend_presentation_timings))
                }
                #[cfg(all(feature = "nova-gfx-dx12", target_os = "windows"))]
                NovaBackend::Dx12(device) => {
                    if let Some(timing) = presentation_timing.as_mut() {
                        timing.command_prepare =
                            backend_work_started.saturating_duration_since(frame_started);
                    }
                    let upload_started = Instant::now();
                    upload_frame_buffers(
                        device,
                        FrameBufferUpload {
                            buffers: frame_buffers,
                            source: &self.frame_upload,
                            has_compositor_descriptors,
                            static_uploads,
                            quad_upload_plan: &quad_upload_plan,
                            mono_sprite_upload_plan: &mono_sprite_upload_plan,
                        },
                    )?;
                    let buffer_upload_elapsed = upload_started.elapsed();
                    if let Some(timing) = presentation_timing.as_mut() {
                        timing.buffer_upload = buffer_upload_elapsed;
                    }
                    let buffer_upload_elapsed_ms = buffer_upload_elapsed.as_millis();
                    let atlas_started = Instant::now();
                    let atlas_stats = upload_pending_atlas(
                        atlas_upload,
                        device,
                        &mut self.gpu_atlas_textures,
                        &mut self.scroll_composite_slots,
                        backend_label,
                        &atlas_resource_descriptor,
                    )?;
                    let atlas_upload_elapsed = atlas_started.elapsed();
                    if let Some(timing) = presentation_timing.as_mut() {
                        timing.atlas_upload = atlas_upload_elapsed;
                    }
                    let atlas_upload_elapsed_ms = atlas_upload_elapsed.as_millis();
                    atlas_texture_region_count = atlas_stats.upload_count;
                    atlas_texture_upload_bytes = atlas_stats.uploaded_bytes;
                    record_nova_upload_metrics(mapped_upload_bytes, atlas_stats);
                    let offscreen_started = Instant::now();
                    let extension_submission = execute_frame_graph_offscreen(
                        device,
                        &graph,
                        self.render_pass,
                        self.pipelines.filter_render_pass,
                        depth_attachment,
                        self.path_texture_view,
                        self.command_scratch.path_commands(),
                        &mut path_mask_cpu_elapsed,
                        &element_blur_layers,
                        &root_color_layers,
                        backdrop_blur_source_texture_view,
                        &backdrop_blur_groups,
                        render_viewport,
                        ExtensionSubmission {
                            registry: &mut self.renderer_registry,
                            pending: &mut self.pending_submissions,
                            frame_resource_index: self.current_frame_resource_index,
                        },
                    )?;
                    backdrop_blur_refreshed = graph.requires(GraphPass::BackdropBlur);
                    element_blur_refreshed = graph.requires(GraphPass::ElementLayers);
                    let offscreen_elapsed = offscreen_started.elapsed();
                    if let Some(timing) = presentation_timing.as_mut() {
                        timing.offscreen_render = offscreen_elapsed;
                    }
                    let offscreen_elapsed_ms = offscreen_elapsed.as_millis();
                    let present_started = Instant::now();
                    if let Some(timing) = presentation_timing.as_mut() {
                        timing.frame_prepare_upload =
                            present_started.saturating_duration_since(frame_started);
                    }
                    let presentation_frame = main_frame(
                        device,
                        MainPresentDescriptor {
                            extension_submission,
                            submission_mode,
                            async_capabilities,
                            pending_submissions: &mut self.pending_submissions,
                            frame_resource_index: self.current_frame_resource_index,
                            swapchain: self.swapchain,
                            render_pass: self.render_pass,
                            depth_attachment,
                            damage: present_damage,
                        },
                        self.command_scratch.commands(),
                    )?;
                    if let Some(submission) = presentation_frame
                        .frame()
                        .and_then(|frame| frame.submission)
                    {
                        // The UI consumer is the last user of any old sidecar
                        // color/depth/placement resources retired this frame.
                        // Bind their retirement to this real native fence.
                        self.renderer_registry.gpu_submission_accepted(submission);
                        if submission_mode == GpuSubmissionMode::Synchronous
                            || !async_capabilities.async_presentation
                        {
                            // submit_present_frame already waited for this
                            // submission in the synchronous presentation path.
                            self.renderer_registry.gpu_submission_completed(submission);
                        }
                    }
                    let did_present = presentation_frame.was_presented();
                    let backend_presentation_timings =
                        presentation_frame.frame().and_then(|frame| frame.timings);
                    if let Some(timing) = presentation_timing.as_mut() {
                        timing.backend_present = present_started.elapsed();
                    }
                    let present_elapsed_ms = present_started.elapsed().as_millis();
                    let total_elapsed_ms = frame_started.elapsed().as_millis();
                    if self.diagnostics.should_warn_slow_frame(total_elapsed_ms) {
                        phases::timed_log!(
                            warn,
                            concat!(
                                "nova-gfx frame stages: backend={} total_ms={} ",
                                "buffer_upload_ms={} atlas_upload_ms={} offscreen_ms={} extension_prepare_us={} ",
                                "present_ms={} native_record_us={} native_present_us={} native_signal_us={} native_cleanup_us={} submission_mode={:?} atlas_uploads={} ",
                                "atlas_bytes={} blur_groups={} element_blur_layers={}"
                            ),
                            backend_label,
                            total_elapsed_ms,
                            buffer_upload_elapsed_ms,
                            atlas_upload_elapsed_ms,
                            offscreen_elapsed_ms,
                            presentation_timing
                                .as_ref()
                                .map_or(0, |timing| timing.renderer_extension_prepare.as_micros()),
                            present_elapsed_ms,
                            backend_presentation_timings
                                .map_or(0, |timing| timing.command_record.as_micros()),
                            backend_presentation_timings
                                .map_or(0, |timing| timing.queue_present.as_micros()),
                            backend_presentation_timings
                                .map_or(0, |timing| timing.queue_submit.as_micros()),
                            backend_presentation_timings
                                .map_or(0, |timing| timing.post_present_cleanup.as_micros()),
                            submission_mode,
                            atlas_stats.upload_count,
                            atlas_stats.uploaded_bytes,
                            backdrop_blur_groups.len(),
                            element_blur_layers.len(),
                        );
                    }
                    Ok((did_present, backend_presentation_timings))
                }
                #[cfg(all(feature = "nova-gfx-metal", target_os = "macos"))]
                NovaBackend::Metal(device) => {
                    if let Some(timing) = presentation_timing.as_mut() {
                        timing.command_prepare =
                            backend_work_started.saturating_duration_since(frame_started);
                    }
                    upload_frame_buffers(
                        device,
                        FrameBufferUpload {
                            buffers: frame_buffers,
                            source: &self.frame_upload,
                            has_compositor_descriptors,
                            static_uploads,
                            quad_upload_plan: &quad_upload_plan,
                            mono_sprite_upload_plan: &mono_sprite_upload_plan,
                        },
                    )?;
                    let atlas_stats = upload_pending_atlas(
                        atlas_upload,
                        device,
                        &mut self.gpu_atlas_textures,
                        &mut self.scroll_composite_slots,
                        backend_label,
                        &atlas_resource_descriptor,
                    )?;
                    atlas_texture_region_count = atlas_stats.upload_count;
                    atlas_texture_upload_bytes = atlas_stats.uploaded_bytes;
                    record_nova_upload_metrics(mapped_upload_bytes, atlas_stats);
                    let extension_submission = execute_frame_graph_offscreen(
                        device,
                        &graph,
                        self.render_pass,
                        self.pipelines.filter_render_pass,
                        depth_attachment,
                        self.path_texture_view,
                        self.command_scratch.path_commands(),
                        &mut path_mask_cpu_elapsed,
                        &element_blur_layers,
                        &root_color_layers,
                        backdrop_blur_source_texture_view,
                        &backdrop_blur_groups,
                        render_viewport,
                        ExtensionSubmission {
                            registry: &mut self.renderer_registry,
                            pending: &mut self.pending_submissions,
                            frame_resource_index: self.current_frame_resource_index,
                        },
                    )?;
                    backdrop_blur_refreshed = graph.requires(GraphPass::BackdropBlur);
                    element_blur_refreshed = graph.requires(GraphPass::ElementLayers);
                    let present_started = Instant::now();
                    if let Some(timing) = presentation_timing.as_mut() {
                        timing.frame_prepare_upload =
                            present_started.saturating_duration_since(frame_started);
                    }
                    let presentation_frame = main_frame(
                        device,
                        MainPresentDescriptor {
                            extension_submission,
                            submission_mode,
                            async_capabilities,
                            pending_submissions: &mut self.pending_submissions,
                            frame_resource_index: self.current_frame_resource_index,
                            swapchain: self.swapchain,
                            render_pass: self.render_pass,
                            depth_attachment,
                            damage: present_damage,
                        },
                        self.command_scratch.commands(),
                    )?;
                    if let Some(submission) = presentation_frame
                        .frame()
                        .and_then(|frame| frame.submission)
                    {
                        // The UI consumer is the last user of any old sidecar
                        // color/depth/placement resources retired this frame.
                        // Bind their retirement to this real native fence.
                        self.renderer_registry.gpu_submission_accepted(submission);
                        if submission_mode == GpuSubmissionMode::Synchronous
                            || !async_capabilities.async_presentation
                        {
                            // submit_present_frame already waited for this
                            // submission in the synchronous presentation path.
                            self.renderer_registry.gpu_submission_completed(submission);
                        }
                    }
                    let did_present = presentation_frame.was_presented();
                    let backend_presentation_timings =
                        presentation_frame.frame().and_then(|frame| frame.timings);
                    if let Some(timing) = presentation_timing.as_mut() {
                        timing.backend_present = present_started.elapsed();
                    }
                    Ok((did_present, backend_presentation_timings))
                }
                #[cfg(all(
                    feature = "nova-gfx-vulkan",
                    any(target_os = "windows", target_os = "linux", target_os = "freebsd", target_os = "android")
                ))]
                NovaBackend::Vulkan(device) => {
                    if let Some(timing) = presentation_timing.as_mut() {
                        timing.command_prepare =
                            backend_work_started.saturating_duration_since(frame_started);
                    }
                    let upload_started = Instant::now();
                    upload_frame_buffers(
                        device,
                        FrameBufferUpload {
                            buffers: frame_buffers,
                            source: &self.frame_upload,
                            has_compositor_descriptors,
                            static_uploads,
                            quad_upload_plan: &quad_upload_plan,
                            mono_sprite_upload_plan: &mono_sprite_upload_plan,
                        },
                    )?;
                    let buffer_upload_elapsed = upload_started.elapsed();
                    if let Some(timing) = presentation_timing.as_mut() {
                        timing.buffer_upload = buffer_upload_elapsed;
                    }
                    let buffer_upload_elapsed_ms = buffer_upload_elapsed.as_millis();
                    let atlas_started = Instant::now();
                    let atlas_stats = upload_pending_atlas(
                        atlas_upload,
                        device,
                        &mut self.gpu_atlas_textures,
                        &mut self.scroll_composite_slots,
                        backend_label,
                        &atlas_resource_descriptor,
                    )?;
                    let atlas_upload_elapsed = atlas_started.elapsed();
                    if let Some(timing) = presentation_timing.as_mut() {
                        timing.atlas_upload = atlas_upload_elapsed;
                    }
                    let atlas_upload_elapsed_ms = atlas_upload_elapsed.as_millis();
                    atlas_texture_region_count = atlas_stats.upload_count;
                    atlas_texture_upload_bytes = atlas_stats.uploaded_bytes;
                    record_nova_upload_metrics(mapped_upload_bytes, atlas_stats);
                    let offscreen_started = Instant::now();
                    let extension_submission = execute_frame_graph_offscreen(
                        device,
                        &graph,
                        self.render_pass,
                        self.pipelines.filter_render_pass,
                        depth_attachment,
                        self.path_texture_view,
                        self.command_scratch.path_commands(),
                        &mut path_mask_cpu_elapsed,
                        &element_blur_layers,
                        &root_color_layers,
                        backdrop_blur_source_texture_view,
                        &backdrop_blur_groups,
                        render_viewport,
                        ExtensionSubmission {
                            registry: &mut self.renderer_registry,
                            pending: &mut self.pending_submissions,
                            frame_resource_index: self.current_frame_resource_index,
                        },
                    )?;
                    backdrop_blur_refreshed = graph.requires(GraphPass::BackdropBlur);
                    element_blur_refreshed = graph.requires(GraphPass::ElementLayers);
                    let offscreen_elapsed = offscreen_started.elapsed();
                    if let Some(timing) = presentation_timing.as_mut() {
                        timing.offscreen_render = offscreen_elapsed;
                    }
                    let offscreen_elapsed_ms = offscreen_elapsed.as_millis();
                    let present_started = Instant::now();
                    if let Some(timing) = presentation_timing.as_mut() {
                        timing.frame_prepare_upload =
                            present_started.saturating_duration_since(frame_started);
                    }
                    let presentation_frame = main_frame(
                        device,
                        MainPresentDescriptor {
                            extension_submission,
                            submission_mode,
                            async_capabilities,
                            pending_submissions: &mut self.pending_submissions,
                            frame_resource_index: self.current_frame_resource_index,
                            swapchain: self.swapchain,
                            render_pass: self.render_pass,
                            depth_attachment,
                            damage: present_damage,
                        },
                        self.command_scratch.commands(),
                    )?;
                    if let Some(submission) = presentation_frame
                        .frame()
                        .and_then(|frame| frame.submission)
                    {
                        // The UI consumer is the last user of any old sidecar
                        // color/depth/placement resources retired this frame.
                        // Bind their retirement to this real native fence.
                        self.renderer_registry.gpu_submission_accepted(submission);
                        if submission_mode == GpuSubmissionMode::Synchronous
                            || !async_capabilities.async_presentation
                        {
                            // submit_present_frame already waited for this
                            // submission in the synchronous presentation path.
                            self.renderer_registry.gpu_submission_completed(submission);
                        }
                    }
                    let did_present = presentation_frame.was_presented();
                    let backend_presentation_timings =
                        presentation_frame.frame().and_then(|frame| frame.timings);
                    if let Some(timing) = presentation_timing.as_mut() {
                        timing.backend_present = present_started.elapsed();
                    }
                    let present_elapsed_ms = present_started.elapsed().as_millis();
                    let total_elapsed_ms = frame_started.elapsed().as_millis();
                    if self.diagnostics.should_warn_slow_frame(total_elapsed_ms) {
                        phases::timed_log!(
                            warn,
                            concat!(
                                "nova-gfx frame stages: backend={} total_ms={} ",
                                "buffer_upload_ms={} atlas_upload_ms={} offscreen_ms={} extension_prepare_us={} ",
                                "present_ms={} native_record_us={} native_present_us={} native_signal_us={} native_cleanup_us={} submission_mode={:?} atlas_uploads={} ",
                                "atlas_bytes={} blur_groups={} element_blur_layers={}"
                            ),
                            backend_label,
                            total_elapsed_ms,
                            buffer_upload_elapsed_ms,
                            atlas_upload_elapsed_ms,
                            offscreen_elapsed_ms,
                            presentation_timing
                                .as_ref()
                                .map_or(0, |timing| timing.renderer_extension_prepare.as_micros()),
                            present_elapsed_ms,
                            backend_presentation_timings
                                .map_or(0, |timing| timing.command_record.as_micros()),
                            backend_presentation_timings
                                .map_or(0, |timing| timing.queue_present.as_micros()),
                            backend_presentation_timings
                                .map_or(0, |timing| timing.queue_submit.as_micros()),
                            backend_presentation_timings
                                .map_or(0, |timing| timing.post_present_cleanup.as_micros()),
                            submission_mode,
                            atlas_stats.upload_count,
                            atlas_stats.uploaded_bytes,
                            backdrop_blur_groups.len(),
                            element_blur_layers.len(),
                        );
                    }
                    Ok((did_present, backend_presentation_timings))
                }
                #[cfg(not(any(
                    all(
                        feature = "nova-gfx-opengl",
                        any(target_os = "windows", target_os = "linux", target_os = "android")
                    ),
                    all(feature = "nova-gfx-dx11", target_os = "windows"),
                    all(feature = "nova-gfx-dx12", target_os = "windows"),
                    all(feature = "nova-gfx-metal", target_os = "macos"),
                    all(
                        feature = "nova-gfx-vulkan",
                        any(target_os = "windows", target_os = "linux", target_os = "freebsd", target_os = "android")
                    )
                )))]
                NovaBackend::Unavailable => {
                    anyhow::bail!("nova-gfx renderer requires an explicit nova-gfx backend feature")
                }
            };

        drop(backend_scope);
        let frame_elapsed_ms = frame_started.elapsed().as_millis();
        // OUT_OF_DATE is a normal swapchain transition, not a failed render.
        // Legacy/pre-submit errors may rebuild immediately; tracked WSI
        // rejection instead returns its GPU completion identity.
        // Preserve unsent damage and let the owner schedule the next frame.
        if render_result.as_ref().err().is_some_and(|error| {
            matches!(
                error.downcast_ref::<gfx_core::Error>(),
                Some(gfx_core::Error::SurfaceOutdated)
            )
        }) {
            self.path_mask_residency.invalidate();
            return Ok(false);
        }
        // Resource ownership is observable after the attempt even when a draw
        // fails or presentation is skipped. The backend guard is released here.
        if let Err(error) = &render_result {
            self.path_mask_residency.invalidate();
            phases::timed_log!(
                error,
                concat!(
                    "nova-gfx frame render failed: backend={} alpha_swapchain={:?} ",
                    "alpha_output={:?} quads={} shadows={} paths={} mono_sprites={} ",
                    "poly_sprites={} underlines={} commands={} path_commands={} ",
                    "upload_bytes={} elapsed_ms={} error={:#}"
                ),
                backend_label,
                self.surface_alpha.swapchain_mode,
                self.surface_alpha.output_mode,
                upload.quad_count,
                upload.shadow_count,
                upload.path_sprite_count,
                upload.mono_sprite_count,
                upload.poly_sprite_count,
                upload.underline_count,
                command_count,
                path_command_count,
                uploaded_bytes,
                frame_elapsed_ms,
                error,
            );
        }
        let (did_present, backend_presentation_timings) = render_result?;
        if !did_present {
            // A tracked rejection may already have written offscreen data.
            // Its slot and extension resources remain owned by the pending
            // submission, but nothing certifies this Scene as presented.
            self.retained_frame_valid = false;
            self.root_color.invalidate();
            self.filters.invalidate();
            self.path_mask_residency.invalidate();
            self.retained_upload.invalidate_slot(self.current_frame_resource_index);
            return Ok(false);
        }
        // Sample native feedback at a bounded cadence even without diagnostics.
        // CPU Present duration is never substituted for GPU or compositor completion.
        let sample_due = self.adaptive_pacing.presented(
            Instant::now(),
            pending_submission_count_before != 0,
            self.live_resize_active,
        );
        if sample_due || self.diagnostics.enabled {
            // Read the latest compositor sample at most once. A busy event
            // thread must not block the GPU owner; backend feedback remains a fallback.
            let external = {
                #[cfg(all(feature = "wayland", any(target_os = "linux", target_os = "freebsd")))]
                {
                    if sample_due {
                        self.external_presentation_feedback.as_ref()
                            .and_then(|mailbox| mailbox.try_lock())
                            .and_then(|mut sample| sample.take())
                    } else {
                        None
                    }
                }
                #[cfg(not(all(feature = "wayland", any(target_os = "linux", target_os = "freebsd"))))]
                { None }
            };
            let feedback = external.or_else(|| lock_backend(&self.backend).presentation_feedback(self.swapchain));
            if self.diagnostics.enabled && let Some(feedback) = feedback {
                log::debug!(target: "gpui_present_feedback",
                    "window={:?} native_feedback={feedback:?}", packet.window_id);
            }
            if sample_due && let Some(limit) = self.adaptive_pacing.observe(feedback) {
                // Native latency is a separate, optional actuator. GPU admission remains
                // fence-safe even if a platform cannot adjust its display queue.
                let native_result = lock_backend(&self.backend).set_frame_latency_limit(self.swapchain, limit as u32);
                match native_result {
                    Ok(native_limit) => log::debug!(target: "gpui_present_feedback",
                        "window={:?} gpu_frame_limit={} native_frame_limit={native_limit:?}", packet.window_id, limit),
                    Err(error) => {
                        self.adaptive_pacing.native_limit_failed();
                        log::debug!(target: "gpui_present_feedback",
                            "native frame latency adjustment failed: {error:#}");
                    }
                }
            }
        }
        // The backend's retained scene target now holds this frame: a later native
        // client growth can re-present it without rendering the Scene again.
        self.retained_frame_valid = true;
        self.submitted_text_raster = text_raster;
        #[cfg(test)]
        {
            self.command_scratch.submitted_present_damage = present_damage;
        }
        if path_command_count != 0 {
            self.path_mask_residency.commit(path_mask_key);
            crate::diagnostics::performance_metrics::record_path_mask(
                packet.window_id,
                render_path_mask,
                path_mask_cpu_elapsed,
            );
        }
        let presentation_finished_at = Instant::now();
        #[cfg(target_os = "windows")]
        if crate::diagnostics::gpu_owner::resize_trace_enabled() {
            phases::timed_log!(info,
                target: "gpui_resize_trace",
                "gpui_resize stage=present window_id={} target_capacity_px={}x{} scene_px={}x{} scene_revision={} scene_primitives={} dirty_full={} epoch={} prepare_us={} backend_submit_us={}",
                packet.window_id,
                self.current_size.width,
                self.current_size.height,
                self.active_size.width,
                self.active_size.height,
                packet.paint.scene.revision,
                packet.paint.scene.len(),
                packet.dirty_region.is_full(),
                packet.paint.geometry.layout_epoch,
                backend_submit_started_at
                    .saturating_duration_since(present_pipeline_started_at)
                    .as_micros(),
                presentation_finished_at
                    .saturating_duration_since(backend_submit_started_at)
                    .as_micros(),
            );
        }
        let publication_scope = phases::enter(Phase::Publication);
        self.retained_upload
            .mark_uploaded(self.current_frame_resource_index);
        if has_filters {
            self.filters.record_element_blur_inputs(
                &self.frame_upload.element_blur_inputs,
                &self.frame_upload.sampled_animation_values,
                element_blur_layers.iter().map(|layer| layer.index),
            );
            self.filters
                .record_submission(backdrop_blur_quality, atlas_content_generation);
        } else {
            self.invalidate_backdrop_blur_cache();
        }
        let native_root = root_scene_color_cached
            .then(|| self.root_color.identity())
            .flatten();
        self.root_color.record_present(
            native_root,
            root_scene_color_refreshes != 0,
            &self.frame_upload.sampled_animation_values,
        );
        // Published means GPU queue-ordered, NOT fence-completed. Keep exactly
        // the changed texture versions (never copy the complete filter registry)
        // on the native submission that protects them. Older fence callbacks
        // are unable to certify a different version or physical Root view.
        // Most compositor ticks update only swapchain presentation state. In
        // those frames keep the native Fence/FrameSlot but bypass the entire
        // Root/Filter publication and completion ledger. This removes one
        // empty record per no-op version transaction, including diagnostics.
        let refreshed_root = (root_scene_color_refreshes != 0)
            .then(|| {
                self.root_color
                    .identity()
                    .zip(self.root_color.content_version())
            })
            .flatten();
        if refreshed_root.is_some() || !element_blur_layers.is_empty() {
            let publication = SubmittedResourceVersions::new_if_written(
                packet.paint.geometry.layout_epoch,
                refreshed_root,
                element_blur_layers.iter().filter_map(|layer| {
                    self.filters
                        .layer_content_version(layer.index)
                        .map(|version| (layer.index, version))
                }),
            );
            if let Some(publication) = publication {
                if self.pending_submissions.len() > pending_submission_count_before {
                    phases::timed_log!(trace,
                        target: "gpui::diagnostics",
                        "nova resource publication submitted: geometry_epoch={} frame_slot={} root_version={:?} filter_writes={} fence_pending=true",
                        publication.geometry_epoch,
                        self.current_frame_resource_index,
                        publication.root.map(|(_, version)| version),
                        publication.filters.len(),
                    );

                    if let Some(submission) = self.pending_submissions.last_mut() {
                        submission.publication = Some(publication);
                    }
                } else if submission_mode == GpuSubmissionMode::Synchronous
                    || !async_capabilities.async_presentation
                {
                    // submit_present_frame already waited on a synchronous fence.
                    self.complete_gpu_submission(publication);
                }
            }
        }
        drop(publication_scope);
        let _post_present_scope = phases::enter(Phase::Diagnostics);
        phases::timed_log!(trace,
            target: "gpui::diagnostics",
            "GPUI root color residency: window={} native_texture={:?} native_view={:?} content_version={:?} completed_version={:?} refreshed={} retained_root={}",
            packet.window_id,
            native_root.map(|(texture, _)| texture),
            native_root.map(|(_, view)| view),
            self.root_color.content_version(),
            self.root_color.completed_content_version(),
            root_scene_color_refreshes != 0,
            root_scene_color_cached,
        );

        // This event is emitted AFTER a successful native submission, not when
        // a candidate static prefix was merely encoded. On compositor-only
        // frames the same resident content version must survive unchanged.
        // It is intentionally scoped to the existing opt-in frame diagnostics.
        if self.diagnostics.enabled {
            let auto_static_index =
                self.frame_upload
                    .element_blur_inputs
                    .iter()
                    .find_map(|(index, source)| {
                        matches!(source, FilterSource::AutoStatic { .. }).then_some(*index)
                    });
            let auto_static_dirty =
                auto_static_index.is_some_and(|index| dirty_element_indices.contains(&index));
            let auto_static_refreshes = element_blur_layers
                .iter()
                .filter(|layer| Some(layer.index) == auto_static_index)
                .count();
            let auto_static_source_draw_steps = element_blur_layers
                .iter()
                .filter(|layer| Some(layer.index) == auto_static_index)
                .flat_map(|layer| &layer.source_groups)
                .map(|group| group.source_steps.len())
                .sum::<usize>();
            let auto_static_view = auto_static_index.and_then(|index| {
                self.filters
                    .targets
                    .as_ref()
                    .and_then(|targets| targets.exclusive_zero_radius_capture_view(index))
            });
            let auto_static_content_version =
                auto_static_index.and_then(|index| self.filters.layer_content_version(index));
            phases::timed_log!(debug,
                target: "gpui::diagnostics",
                "GPUI AutoStatic submitted: window_id={} scene_revision={} source_index={:?} source_dirty={} refreshed_layers={} source_commands={} native_view={:?} content_version={:?} retained_root={} frame_animation_values={}",
                packet.window_id,
                packet.paint.scene.revision,
                auto_static_index,
                auto_static_dirty,
                auto_static_refreshes,
                auto_static_source_draw_steps,
                auto_static_view,
                auto_static_content_version,
                root_scene_color_cached,
                self.frame_upload.sampled_animation_values.len(),
            );
        }
        self.swapchain_warmup_frames = self.swapchain_warmup_frames.saturating_sub(1);
        if self.frame_upload.root_color.is_some() {
            let pixels = self.drawable_pixels();
            crate::diagnostics::performance_metrics::record_retained_present(
                pixels,
                pixels.saturating_mul(self.surface_format.bytes_per_pixel() as usize),
            );
        } else {
            crate::diagnostics::performance_metrics::record_direct_present();
        }
        crate::diagnostics::performance_metrics::record_backdrop_blur_frame(
            blur_source_pixels,
            blur_level_pixels,
        );
        crate::diagnostics::performance_metrics::record_present();
        if self.diagnostics.should_log_frame_details() {
            let offscreen_render_passes =
                blur_group_pass_count.saturating_add(element_blur_pass_count);
            let gaussian_filter_passes = backdrop_blur_groups
                .iter()
                .map(|group| group.filter_passes.len())
                .sum::<usize>()
                + element_blur_layers
                    .iter()
                    .chain(&root_color_layers)
                    .map(|layer| {
                        layer.filter_passes.len()
                            + layer
                                .source_groups
                                .iter()
                                .map(|group| group.filter_passes.len())
                                .sum::<usize>()
                    })
                    .sum::<usize>();
            phases::timed_log!(
                debug,
                concat!(
                    "nova-gfx copy attribution: backend={} frame={} window_id={} scene_revision={} ",
                    "explicit_upload_source={} atlas_texture_regions={} ",
                    "atlas_texture_bytes={} mapped_frame_upload_bytes={} ",
                    "mapped_frame_upload_is_gpu_copy=false static_uploads={:?} native_present_damage_regions={} ",
                    "path_mask_render_passes={} offscreen_render_passes={} gaussian_filter_passes={} root_color_refreshes={} blur_groups={} ",
                    "element_blur_layers={} backdrop_blur_refresh={} element_blur_refresh={} ",
                    "blur_source_atlas_dirty={} blur_atlas_generation_changed={} text_raster_changed={} ",
                    "blur_source_atlas_textures={} blur_source_pixels={} ",
                    "blur_horizontal_pixels={} blur_final_pixels={} blur_target_pixels={} ",
                    "blur_full_target_pixels={} ",
                    "blur_source_mode=damage-local-retained-filter main_render_passes=1 present_damage={:?} ",
                    "dirty_mode={:?} dirty_full={} dirty_rects={} dirty_area={}"
                ),
                backend_label,
                self.submitted_frames.saturating_add(1),
                packet.window_id,
                packet.paint.scene.revision,
                if atlas_texture_upload_bytes == 0 {
                    "none"
                } else {
                    "atlas_texture_upload"
                },
                atlas_texture_region_count,
                atlas_texture_upload_bytes,
                mapped_upload_bytes,
                static_uploads,
                usize::from(present_damage.is_some()),
                mask_pass_count,
                offscreen_render_passes,
                gaussian_filter_passes,
                root_scene_color_refreshes,
                backdrop_blur_groups.len(),
                element_blur_layers.len(),
                backdrop_blur_refreshed,
                element_blur_refreshed,
                backdrop_source_atlas_dirty,
                atlas_generation_changed,
                text_raster_changed,
                backdrop_source_atlas_textures.len(),
                blur_source_pixels,
                blur_level_pixels[0],
                blur_level_pixels[1],
                blur_target_pixels,
                blur_full_target_pixels,
                present_damage,
                packet.partial_present_mode,
                packet.dirty_region.is_full(),
                packet.dirty_region.rect_count(),
                packet.dirty_region.area(),
            );
        }
        if self.diagnostics.should_warn_slow_frame(frame_elapsed_ms) {
            phases::timed_log!(
                warn,
                concat!(
                    "nova-gfx frame completed: backend={} elapsed_ms={} ",
                    "alpha_swapchain={:?} alpha_output={:?} quads={} shadows={} paths={} ",
                    "mono_sprites={} poly_sprites={} underlines={} commands={} ",
                    "path_commands={} gpu_passes={} upload_bytes={}"
                ),
                backend_label,
                frame_elapsed_ms,
                self.surface_alpha.swapchain_mode,
                self.surface_alpha.output_mode,
                upload.quad_count,
                upload.shadow_count,
                upload.path_sprite_count,
                upload.mono_sprite_count,
                upload.poly_sprite_count,
                upload.underline_count,
                command_count,
                path_command_count,
                mask_pass_count
                    .saturating_add(main_pass_count)
                    .saturating_add(composite_pass_count),
                uploaded_bytes,
            );
        }
        self.submitted_frames = self.submitted_frames.saturating_add(1);
        if !self.first_frame_reported {
            self.first_frame_reported = true;
            phases::timed_log!(
                info,
                "GPUI nova-gfx first frame: renderer_path=nova-gfx phase=path-offscreen first_frame_time_ms={} submitted_frames={} quads={} paths={} mono_sprites={} thread={:?}",
                self.metrics_started_at.elapsed().as_millis(),
                self.submitted_frames,
                upload.quad_count,
                upload.path_sprite_count,
                upload.mono_sprite_count,
                std::thread::current().id()
            );
        }
        if packet.sampled_active_presentation_animation {
            if let Some(timing) = presentation_timing.as_mut() {
                timing.renderer_post_present = presentation_finished_at.elapsed();
            }
            crate::diagnostics::performance_metrics::record_presentation_animation_sample(
                packet.window_id,
                &packet.presentation_animation_values,
                *presentation_timing,
                backend_presentation_timings,
            );
        }
        let _ = (self.surface, self.atlas_sampler, self.path_texture);
        packet.consume_submitted_damage();
        Ok(true)
    }
}

#[cfg(test)]
mod per_layer_damage_tests {
    use super::{
        ColorContentRange, FilterRegistry, FilterSource, FrameUpload, TextureViewId, UploadedBatch,
        dirty_element_blur_indices, has_root_backdrop_blurs, source_pass_required,
    };

    #[test]
    fn auto_static_source_detects_changes_without_window_damage() {
        let mut frame = FrameUpload::default();
        frame.blur_content_ranges_cache.push(ColorContentRange {
            index: 2,
            depth: 0,
            content_start: 0,
            content_end: 0,
        });
        let bounds = crate::bounds(
            crate::point(crate::ScaledPixels(0.0), crate::ScaledPixels(0.0)),
            crate::size(crate::ScaledPixels(64.0), crate::ScaledPixels(64.0)),
        );
        let source = FilterSource::AutoStatic {
            bounds,
            content_mask: crate::ContentMask::new(bounds),
            content_hash: 123,
            content_bytes: 128,
        };
        frame.element_blur_inputs.push((2, source.clone()));
        let empty = crate::DirtyRegion::empty();
        let mut filters = FilterRegistry::new(None);
        assert_eq!(
            dirty_element_blur_indices(&frame, &empty, &filters, &[], false),
            vec![2]
        );
        filters.record_element_blur_inputs(&frame.element_blur_inputs, &[], [2]);
        assert!(dirty_element_blur_indices(&frame, &empty, &filters, &[], false).is_empty());
        frame.element_blur_inputs[0].1 = FilterSource::AutoStatic {
            bounds,
            content_mask: crate::ContentMask::new(bounds),
            content_hash: 124,
            content_bytes: 128,
        };
        assert_eq!(
            dirty_element_blur_indices(&frame, &empty, &filters, &[], false),
            vec![2],
            "content change must recapture even when the window has no dirty rect"
        );
    }

    #[test]
    fn auto_static_relocation_with_identical_native_view_skips_source_redraw() {
        let mut frame = FrameUpload::default();
        frame.blur_content_ranges_cache.push(ColorContentRange {
            index: 5,
            depth: 0,
            content_start: 0,
            content_end: 0,
        });
        let bounds = crate::bounds(
            crate::point(crate::ScaledPixels(0.0), crate::ScaledPixels(0.0)),
            crate::size(crate::ScaledPixels(256.0), crate::ScaledPixels(128.0)),
        );
        let source = FilterSource::AutoStatic {
            bounds,
            content_mask: crate::ContentMask::new(bounds),
            content_hash: 0x1234,
            content_bytes: 8192,
        };
        frame.element_blur_inputs.push((5, source.clone()));
        let view = TextureViewId::new(81);
        let mut filters = FilterRegistry::new(None);
        filters.record_element_blur_inputs(&[(2, source.clone())], &[], [2]);

        assert_eq!(
            filters.remap_identity_capture_sources(
                &[(2, view)],
                &[(5, view)],
                &frame.element_blur_inputs,
            ),
            1
        );
        assert!(
            dirty_element_blur_indices(&frame, &crate::DirtyRegion::empty(), &filters, &[], false)
                .is_empty(),
            "a successfully submitted AutoStatic texture must survive a popup index reorder",
        );
        assert_eq!(
            dirty_element_blur_indices(&frame, &crate::DirtyRegion::empty(), &filters, &[], true),
            vec![5],
            "explicit full invalidation must still recapture resident pixels",
        );

        // Same packed bytes alone cannot inherit a different GPU allocation.
        assert_eq!(
            filters.remap_identity_capture_sources(
                &[(5, view)],
                &[(3, TextureViewId::new(82))],
                &[(3, source)],
            ),
            0
        );
        frame.blur_content_ranges_cache[0].index = 3;
        frame.element_blur_inputs[0].0 = 3;
        assert_eq!(
            dirty_element_blur_indices(&frame, &crate::DirtyRegion::empty(), &filters, &[], false),
            vec![3],
        );
    }

    #[test]
    fn isolated_source_damage_does_not_depend_on_window_damage() {
        let mut frame = FrameUpload::default();
        frame.blur_content_ranges_cache.push(ColorContentRange {
            index: 7,
            depth: 0,
            content_start: 0,
            content_end: 0,
        });
        let source = crate::PaintBlur {
            order: 0,
            layer_id: None,
            animation_id: None,
            bounds: crate::Bounds::default(),
            content_mask: crate::ContentMask::default(),
            radius: crate::ScaledPixels(4.0),
            opacity: 1.0,
            content: std::sync::Arc::new(crate::Scene::default()),
        };
        frame
            .element_blur_inputs
            .push((7, FilterSource::Element(source.clone())));
        let empty = crate::DirtyRegion::empty();
        let mut filters = FilterRegistry::new(None);
        assert_eq!(
            dirty_element_blur_indices(&frame, &empty, &filters, &[], false),
            vec![7],
            "uninitialized layer must render even when window spatial dirty is empty"
        );
        filters.record_element_blur_inputs(&frame.element_blur_inputs, &[], [7]);
        assert!(dirty_element_blur_indices(&frame, &empty, &filters, &[], false).is_empty());
        let FilterSource::Element(blur) = &mut frame.element_blur_inputs[0].1 else {
            panic!("test source should be an element blur");
        };
        blur.radius = crate::ScaledPixels(5.0);
        assert_eq!(
            dirty_element_blur_indices(&frame, &empty, &filters, &[], false),
            vec![7],
            "changed source invalidates only its layer, independently of window dirty"
        );
    }
}

#[cfg(test)]
mod root_cached_source_pass_tests {
    use super::*;

    #[test]
    fn shared_source_is_required_only_for_root_backdrops() {
        let mut frame = FrameUpload::default();
        assert!(!has_root_backdrop_blurs(&frame));
        frame.batches.push(UploadedBatch::BeginBlur { index: 0 });
        frame
            .batches
            .push(UploadedBatch::BackdropBlurs { first: 1, count: 1 });
        assert!(
            !has_root_backdrop_blurs(&frame),
            "nested backdrops use the element source"
        );
        frame.batches.push(UploadedBatch::EndBlur { index: 0 });
        assert!(!has_root_backdrop_blurs(&frame));
        frame
            .batches
            .push(UploadedBatch::BackdropBlurs { first: 2, count: 1 });
        assert!(has_root_backdrop_blurs(&frame));
    }

    #[test]
    fn retained_root_without_new_pixels_does_not_submit_an_empty_load_pass() {
        assert!(!source_pass_required(true, true, false));
        assert!(!source_pass_required(false, true, false));
        assert!(source_pass_required(true, true, true));
        assert!(source_pass_required(true, false, false));
    }
}

#[cfg(test)]
mod attachment_clear_tests {
    use super::*;

    #[test]
    fn fresh_source_pass_clears_the_whole_attachment() {
        let scissor = ScissorRect {
            x: 4,
            y: 4,
            width: 16,
            height: 16,
        };
        let group = || PreparedBackdropBlurGroup {
            source_steps: Vec::new(),
            source_clear_region: Some(scissor),
            filter_passes: Vec::new(),
            preserve_filtered_pixels: false,
        };
        let layer = |preserve_retained_source| PreparedColorLayer {
            index: 0,
            source_texture_view: TextureViewId::new(1),
            source_groups: vec![group()],
            filter_passes: Vec::new(),
            preserve_filtered_pixels: false,
            preserve_retained_source,
        };
        let viewport = gfx_core::Viewport {
            origin: gfx_core::SignedOrigin2d::ZERO,
            extent: gfx_core::Extent2d::new(64, 64).expect("viewport extent"),
            reference_extent: gfx_core::Extent2d::new(64, 64).expect("reference extent"),
            mapping: gfx_core::ViewportMapping::Scaled,
        };
        let depth = DepthAttachment {
            target: TextureViewId::new(2),
            depth_load_op: LoadOp::Clear(1.0),
            stencil_load_op: None,
        };
        let layers = [layer(false)];
        let passes = color_layer_passes(
            RenderPassId::from_parts(1, 1),
            RenderPassId::from_parts(2, 1),
            depth,
            &layers,
            viewport,
        );
        assert_eq!(
            passes.len(),
            1,
            "a fresh source pass must initialize its target"
        );
        assert_eq!(passes[0].color_load_op, LoadOp::Clear(clear_color()));
        assert_eq!(
            passes[0].clear_region, None,
            "a non-preserved source must not inherit pixels outside its damage footprint"
        );
    }
}
