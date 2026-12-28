//! Native frame submission and diagnostic pass timing for the ignored world fixture.
use super::*;
use gpui::{RendererExtensionPass, RendererExtensionRenderer};

pub(super) struct Attachment {
    pub(super) texture: TextureId,
    pub(super) view: TextureViewId,
}
impl Attachment {
    pub(super) fn new<D: Device>(device: &mut D, size: Extent2d, format: Format) -> Self {
        let usage = if format == Format::Depth32Float {
            TextureUsage::DEPTH_ATTACHMENT
        } else {
            TextureUsage::COLOR_ATTACHMENT | TextureUsage::COPY_SRC
        };
        let texture = ResourceDevice::create_texture(
            device,
            &TextureDescriptor {
                label: None,
                size,
                mip_level_count: 1,
                format,
                usage,
                memory_location: MemoryLocation::GpuOnly,
                dimension: TextureDimension::D2,
                sample_count: 1,
            },
        )
        .unwrap();
        let view = ResourceDevice::create_texture_view(
            device,
            &TextureViewDescriptor {
                label: None,
                texture,
                base_mip_level: 0,
                mip_level_count: 1,
                format,
            },
        )
        .unwrap();
        Self { texture, view }
    }
    pub(super) fn destroy<D: Device>(self, device: &mut D) {
        ResourceDevice::destroy_texture_view(device, self.view).unwrap();
        ResourceDevice::destroy_texture(device, self.texture).unwrap();
    }
}

pub(super) fn frame<D: Device + TextureTransferDevice>(
    device: &mut D,
    renderer: &mut dyn RendererExtensionRenderer,
    view: &SceneView,
    context: RendererExtensionContext,
    color: &Attachment,
    depth: &Attachment,
) -> (f64, f64, f64, usize, usize) {
    // Each fixture iteration represents a new owner frame, not another view
    // inside the same frame. The world fixture always uses a full target.
    let context = RendererExtensionContext::for_target(
        context.backend_kind(),
        context.render_pass(),
        context.color_format(),
        context.viewport(),
    );
    frame_at(device, renderer, view, context, color, depth)
}

pub(super) fn frame_at<D: Device + TextureTransferDevice>(
    device: &mut D,
    renderer: &mut dyn RendererExtensionRenderer,
    view: &SceneView,
    context: RendererExtensionContext,
    color: &Attachment,
    depth: &Attachment,
) -> (f64, f64, f64, usize, usize) {
    let start = Instant::now();
    let mut commands = Vec::new();
    renderer
        .render(view, device, context.clone(), &mut commands)
        .unwrap();
    let mut owned = Vec::new();
    renderer.drain_render_passes(&mut owned);
    let encode = start.elapsed().as_secs_f64() * 1000.;
    // Use an independent probe run. Draining here bypasses the next
    // frame's adaptive timing feedback, so ordinary benchmarks leave it off.
    let profile = std::env::var("GPUI_3D_GPU_TIMESTAMPS").as_deref() == Ok("1");
    const PASS: u64 = 1 << 63;
    if profile {
        for (index, pass) in owned.iter_mut().enumerate() {
            if !pass.commands.is_empty() {
                pass.gpu_work_tag = Some(GpuTimestampTag {
                    batch_id: PASS | index as u64,
                    stage: GpuTimestampStage::Raster,
                });
            }
        }
    }
    let mut passes = owned
        .iter()
        .map(RendererExtensionPass::commands)
        .collect::<Vec<_>>();
    passes.push(RenderPassCommands {
        color_attachments: std::slice::from_ref(&color.view),
        render_pass: context.render_pass(),
        commands: &commands,
        color_load_op: LoadOp::Clear(ClearColor::default()),
        depth_attachment: Some(DepthAttachment {
            target: depth.view,
            depth_load_op: LoadOp::Clear(1.),
            stencil_load_op: None,
        }),
        clear_region: None,
        viewport: None,
        resolve_target: None,
    });
    if std::env::var_os("GPUI_3D_TRACE_TIMINGS").is_some() {
        let command_count: usize = passes.iter().map(|pass| pass.commands.len()).sum();
        let indirect = passes
            .iter()
            .flat_map(|pass| pass.commands)
            .filter(|c| matches!(c, RenderCommand::DrawIndirect(_) | RenderCommand::DrawIndexedIndirect(_)))
            .count();
        eprintln!(
            "world3d frame_commands passes={} commands={} indirect={} path={:?}",
            passes.len(),
            command_count,
            indirect,
            device.compute_capabilities().voxel_execution_path(),
        );
    }
    // Separate stress probe: a fresh, independent array can be uploaded
    // behind the submitted world draw. Never inject it into the A/B runs.
    let upload = (profile && std::env::var("BMCBL_WORLD3D_TEST_COPY_OVERLAP").as_deref() == Ok("1"))
        .then(|| vec![0x7fu8; 512 * 512 * 4]);
    let submitted = Instant::now();
    let native = submit_native(renderer, device);
    let submission = RendererExtensionPass::submit_batch(device, &owned, &passes[owned.len()..]).unwrap();
    let record = submitted.elapsed().as_secs_f64() * 1000.;
    // Create the resource after the draw submission. Allocating it before
    // submit would advance its creation fence and select the resident patch path.
    let overlap = upload.map(|bytes| {
        let extent = Extent2d::new(512, 512).unwrap();
        let texture = ResourceDevice::create_texture(device, &TextureDescriptor {
            label: None,
            size: extent,
            mip_level_count: 1,
            format: Format::Rgba8Unorm,
            usage: TextureUsage::SAMPLED | TextureUsage::COPY_DST,
            memory_location: MemoryLocation::GpuOnly,
            dimension: TextureDimension::D2Array { layers: 2 },
            sample_count: 1,
        }).unwrap();
        let writes = [0, 1].map(|layer| TextureArrayLayerWriteDescriptor {
            texture,
            upload: TextureArrayLayerUpload {
                layer, mip_level: 0, origin: Origin2d { x: 0, y: 0 }, extent,
                layout: TextureDataLayout::new(0, 2048, 512).unwrap(),
            },
        });
        ResourceDevice::write_texture_array_batch(device, &[
            (writes[0], &bytes), (writes[1], &bytes),
        ]).unwrap();
        texture
    });
    let waiting = Instant::now();
    complete_frame(renderer, device, submission, native);
    if let Some(texture) = overlap {
        // The texture upload has its own join, later than the draw fence.
        SubmissionDevice::wait_queue_idle(device).unwrap();
        ResourceDevice::destroy_texture(device, texture).unwrap();
    }
    let wait = waiting.elapsed().as_secs_f64() * 1000.;
    if profile {
        let mut samples = Vec::new();
        ResourceDevice::drain_gpu_work_timestamps(device, &mut samples).unwrap();
        for sample in samples {
            let Some(elapsed) = sample.duration() else { continue };
            let index = sample.tag.batch_id & !PASS;
            let kind = if sample.tag.stage == GpuTimestampStage::Raster && sample.tag.batch_id & PASS != 0 {
                let pass = &owned[index as usize];
                if pass.color_attachments.len() == 3 {
                    "geometry"
                } else if matches!(pass.commands.first(), Some(RenderCommand::DrawIndirect(_) | RenderCommand::DrawIndexedIndirect(_))) {
                    "shadow"
                } else {
                    "post"
                }
            } else {
                "native"
            };
            eprintln!(
                "world3d gpu stage={:?} kind={kind} id={index} ticks={} hz={} us={:.3}",
                sample.tag.stage, sample.duration_ticks, sample.frequency_hz,
                elapsed.as_secs_f64() * 1e6,
            );
        }
        eprintln!("world3d gpu_end");
    }
    // Outside the timing interval. With a combined G-buffer the only
    // remaining indirect geometry passes in this fixture are shadow maps.
    let combined = owned.iter().filter(|p| p.color_attachments.len() == 3).count();
    let shadows = if combined == 0 { 0 } else {
        owned.iter().filter(|p| p.color_attachments.len() < 2
            && matches!(p.commands.first(), Some(RenderCommand::DrawIndirect(_) | RenderCommand::DrawIndexedIndirect(_)))).count()
    };
    (encode, record, wait, combined, shadows)
}

pub(super) fn inspect_passes<D: Device>(
    device: &mut D,
    renderer: &mut dyn RendererExtensionRenderer,
    view: &SceneView,
    context: RendererExtensionContext,
    color: &Attachment,
    depth: &Attachment,
) {
    let context = RendererExtensionContext::for_target(
        context.backend_kind(),
        context.render_pass(),
        context.color_format(),
        context.viewport(),
    );
    let mut commands = Vec::new();
    renderer
        .render(view, device, context.clone(), &mut commands)
        .unwrap();
    let mut native = submit_native(renderer, device);
    let mut owned = Vec::new();
    renderer.drain_render_passes(&mut owned);
    // Diagnostic-only drains separate queued compute from graphics; never used by the editor.
    let start = Instant::now();
    SubmissionDevice::wait_queue_idle(device).unwrap();
    eprintln!(
        "world3d isolated queued_compute_wait_ms={:.3}",
        start.elapsed().as_secs_f64() * 1000.
    );
    let mut passes = owned
        .iter()
        .map(RendererExtensionPass::commands)
        .collect::<Vec<_>>();
    passes.push(RenderPassCommands {
        color_attachments: std::slice::from_ref(&color.view),
        render_pass: context.render_pass(),
        commands: &commands,
        color_load_op: LoadOp::Clear(ClearColor::default()),
        depth_attachment: Some(DepthAttachment {
            target: depth.view,
            depth_load_op: LoadOp::Clear(1.),
            stencil_load_op: None,
        }),
        clear_region: None,
        viewport: None,
        resolve_target: None,
    });
    for (index, pass) in passes.iter().enumerate() {
        let start = Instant::now();
        let submission = if let Some(plan) = owned.get(index) {
            RendererExtensionPass::submit_batch(device, std::slice::from_ref(plan), &[]).unwrap()
        } else {
            PresentationDevice::render_to_textures(device, std::slice::from_ref(pass)).unwrap()
        };
        let record = start.elapsed().as_secs_f64() * 1000.;
        let waiting = Instant::now();
        complete_frame(renderer, device, submission, std::mem::take(&mut native));
        eprintln!(
            "world3d isolated pass={index} commands={} record_ms={:.3} fence_wait_ms={:.3}",
            pass.commands.len(),
            record,
            waiting.elapsed().as_secs_f64() * 1000.
        );
    }
    renderer.render_passes_submitted();
}

// Follow nova's native producer -> GUI consumer order. Merely draining the
// compatibility passes does not submit SceneView's native 3D commands.
fn submit_native<D: Device>(
    renderer: &mut dyn RendererExtensionRenderer,
    device: &mut D,
) -> Vec<SubmissionId> {
    let mut accepted = Vec::new();
    renderer.drain_accepted_native_submissions(&mut accepted);
    if renderer.has_native_offscreen_work() {
        if let Some(submission) = renderer.submit_native_offscreen(device).unwrap() {
            if !accepted.contains(&submission) {
                accepted.push(submission);
            }
        }
        renderer.render_passes_submitted();
    }
    accepted
}

fn complete_frame<D: Device>(
    renderer: &mut dyn RendererExtensionRenderer,
    device: &mut D,
    submission: Option<SubmissionId>,
    native: Vec<SubmissionId>,
) {
    if let Some(submission) = submission {
        renderer.gpu_submission_accepted(submission);
        SubmissionDevice::wait_submission(device, submission).unwrap();
        renderer.gpu_submission_completed(submission);
    } else {
        SubmissionDevice::wait_queue_idle(device).unwrap();
        renderer.gpu_work_completed();
    }
    for producer in native {
        SubmissionDevice::wait_submission(device, producer).unwrap();
        renderer.gpu_submission_completed(producer);
    }
    renderer.render_passes_submitted();
}

#[expect(
    unsafe_code,
    reason = "WGL owns its private bootstrap window; only OS-owned raw display handles are borrowed"
)]
pub(super) fn opengl_device(descriptor: &DeviceDescriptor) -> gfx_opengl::OpenGlDevice {
    use raw_window_handle::{
        RawDisplayHandle, RawWindowHandle, Win32WindowHandle, WindowsDisplayHandle,
    };
    // SAFETY: the desktop HWND is OS-owned and remains valid. WGL creates
    // its own hidden bootstrap window and never renders into this handle.
    unsafe {
        let hwnd = windows::Win32::UI::WindowsAndMessaging::GetDesktopWindow();
        gfx_opengl::OpenGlDevice::new(
            descriptor,
            RawDisplayHandle::Windows(WindowsDisplayHandle::new()),
            RawWindowHandle::Win32(Win32WindowHandle::new(
                std::num::NonZeroIsize::new(hwnd.0 as isize).expect("desktop handle"),
            )),
        )
        .expect("OpenGL fixture device")
    }
}
