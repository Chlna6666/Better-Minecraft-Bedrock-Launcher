use super::buffer_upload::{record_empty_buffer_batch, upload_buffer_batch};
use super::*;
use gfx_core::BufferUploadBatch;

fn presentation_clock_snapshot(frame_time: Instant) -> [u8; 24] {
    let seconds = crate::animation::presentation_clock_seconds_at(frame_time);
    let tick_60hz = ((seconds as f64 * 60.0).floor() as u64 & u64::from(u32::MAX)) as u32;
    let mut clock = [0; 24];
    clock[16..20].copy_from_slice(&seconds.to_ne_bytes());
    clock[20..24].copy_from_slice(&tick_60hz.to_ne_bytes());
    clock
}

/// Static built-in Nova shaders depend on viewport/alpha but not the
/// presentation clock fields. Do not issue a native uniform-buffer update on
/// an exposure/refresh frame whose committed content is wholly static.
///
/// Dynamic Scenes, including retained custom renderer extensions, retain the
/// exact frame-owned clock sample even when they expose no CPU animation
/// primitives. Never decide this from the dirty region alone.
fn presentation_clock_upload_required(upload: &FrameUpload) -> bool {
    !upload.renderer_extensions.is_empty()
        || !upload.sampled_animation_values.is_empty()
        || !upload.gpu_indexed_animation_slots.is_empty()
        || !upload.animated_primitives.is_empty()
}

fn extension_ranges_can_be_reclaimed(pending_before: usize, pending_after: usize) -> bool {
    pending_before > 0 && pending_after == 0
}

fn should_poll_full_queue_before_pack(
    mode: GpuSubmissionMode, pending: usize, limit: usize, has_free_slot: bool,
) -> bool {
    mode != GpuSubmissionMode::Synchronous && (pending >= limit || !has_free_slot)
}

fn submit_presentation_buffers(
    backend: &SharedBackend,
    batch: &BufferUploadBatch<'_>,
) -> Result<()> {
    // A static frame has no presentation uniform or animation table updates.
    // The shared GPU owner must not take the backend lock for an empty batch.
    if batch.writes().len() == 0 {
        record_empty_buffer_batch(batch, Instant::now());
        return Ok(());
    }
    match &mut *lock_backend(backend) {
        #[cfg(all(
            feature = "nova-gfx-opengl",
            any(target_os = "windows", target_os = "linux", target_os = "android")
        ))]
        NovaBackend::OpenGl(device) => upload_buffer_batch(device, batch),
        #[cfg(all(feature = "nova-gfx-dx11", target_os = "windows"))]
        NovaBackend::Dx11(device) => upload_buffer_batch(device, batch),
        #[cfg(all(feature = "nova-gfx-dx12", target_os = "windows"))]
        NovaBackend::Dx12(device) => upload_buffer_batch(device, batch),
        #[cfg(all(feature = "nova-gfx-metal", target_os = "macos"))]
        NovaBackend::Metal(device) => upload_buffer_batch(device, batch),
        #[cfg(all(
            feature = "nova-gfx-vulkan",
            any(target_os = "windows", target_os = "linux", target_os = "freebsd", target_os = "android")
        ))]
        NovaBackend::Vulkan(device) => upload_buffer_batch(device, batch),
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
    }
}

/// A failed native fence is not a successful compositor publication. Keep
/// recovery damage in the latest Paint geometry, not a superseded swapchain
/// extent. The UI may have committed multiple Resize generations meanwhile.
fn mark_failed_submission_for_retry(
    packet: &mut PresentationPacket,
    committed_drawable: DrawableSize,
) {
    let size = packet_drawable_size(packet, committed_drawable);
    force_full_drawable_damage(packet, size);
}

impl NovaRenderer {
    /// Skip Scene packing when every deferred frame slot still has a GPU reader.
    /// The full preflight remains after packing because path and atlas barriers
    /// depend on the newly packed frame. Physical slots can be exhausted
    /// even while the adaptive logical limit has room.
    pub(super) fn defer_full_queue_before_pack(&mut self) -> Result<bool> {
        if !should_poll_full_queue_before_pack(
            self.presentation_submission_mode(),
            self.pending_submissions.len(),
            self.adaptive_pacing.limit(),
            self.next_available_frame_resource_index().is_ok(),
        ) {
            return Ok(false);
        }
        self.poll_pending_submissions()?;
        self.submission_retry_pending = self.pending_submissions.len() >= self.adaptive_pacing.limit()
            || self.next_available_frame_resource_index().is_err();
        if self.submission_retry_pending {
            self.adaptive_pacing.mark_gpu_pressure();
        }
        Ok(self.submission_retry_pending)
    }

    /// Preflight before any target rebind or upload. Pending GPU readers keep their resources;
    /// the owner retries this packet without occupying the shared thread in a fence wait.
    pub(super) fn frame_submission_is_ready(&mut self, paint: &crate::window::Paint) -> Result<bool> {
        self.submission_retry_pending = false;
        if self.presentation_submission_mode() == GpuSubmissionMode::Synchronous {
            return Ok(true);
        }
        self.poll_pending_submissions()?;
        let path_rebind = (!self.frame_upload.path_rasterization_vertices.is_empty()
            || !self.frame_upload.path_sprites.is_empty())
            && (self.path_texture_size.width() != self.current_size.width
                || self.path_texture_size.height() != self.current_size.height);
        let filter_rebind = !self.frame_upload.backdrop_blurs.is_empty()
            && self.filters.targets.as_ref().is_some_and(|targets| {
                !targets.is_layout_compatible(
                    self.frame_upload.backdrop_blur_configs(),
                    self.frame_upload.isolated_blur_source_indices(),
                    super::present::has_root_backdrop_blurs(&self.frame_upload),
                )
            });
        let atlas_retirement =
            if !self.pending_submissions.is_empty() && self.atlas.has_pending_removals() {
                let mut live_tiles = FxHashSet::default();
                paint.collect_atlas_tile_ids_into(&mut live_tiles);
                self.atlas.has_retirable_pending_removals(&live_tiles)
            } else {
                false
            };
        let queue_full = self.pending_submissions.len() >= self.adaptive_pacing.limit();
        if queue_full {
            self.adaptive_pacing.mark_gpu_pressure();
        }
        self.submission_retry_pending = queue_full
            || self.next_available_frame_resource_index().is_err()
            || atlas_retirement
            // Filter topology changes use fresh Texture/View/BindGroup IDs
            // and fence-tracked physical retirement. Only mutable Path Mask
            // target rebinding still needs the old-reader barrier.
            || (path_rebind && !self.pending_submissions.is_empty());
        if self.submission_retry_pending {
            log::trace!(target: "gpui::diagnostics",
                "Nova submission deferred: pending={} path_rebind={} filter_rebind={} atlas_retirement={}",
                self.pending_submissions.len(), path_rebind, filter_rebind, atlas_retirement);
        }
        Ok(!self.submission_retry_pending)
    }

    /// Wait on the precise oldest outstanding producer or frame identity.
    /// Re-evaluate all dependencies after the wake; never infer completion of
    /// another queue merely because this one signaled.
    pub(crate) fn request_resource_ready(
        &mut self, callback: Box<dyn FnOnce() + Send + 'static>,
    ) -> Result<bool> {
        let submission = self.pending_submissions.first().map(|pending| {
            pending.predecessors.first().copied().unwrap_or(pending.submission)
        }).or_else(|| self.auxiliary_submissions.first().copied());
        let Some(submission) = submission else { return Ok(false); };
        lock_backend(&self.backend).request_submission_ready(submission, callback)
    }

    pub(crate) fn has_submission_retry(&self) -> bool {
        self.submission_retry_pending
    }

    /// An idle compositor can still own retired physical targets waiting for
    /// older native GPU submissions. Poll those fences without emitting a
    /// synthetic Scene/Present or scheduling UI work.
    pub(crate) fn has_pollable_offscreen_retirements(&self) -> bool {
        !self.auxiliary_submissions.is_empty()
            || ((!self.retired_offscreen_targets.is_empty() || self.raster_tiles.has_pending_users() || !self.scroll_raster_resources.is_empty())
                && !self.pending_submissions.is_empty())
    }

    pub(crate) fn poll_offscreen_retirements(&mut self) -> Result<()> {
        if self.has_pollable_offscreen_retirements() {
            let retired = self.retired_offscreen_targets.len();
            self.poll_pending_submissions()?;
            if retired != self.retired_offscreen_targets.len() {
                // No new Present may follow an owner-only retirement.
                self.sample_memory(true, None);
            }
        }
        Ok(())
    }

    pub(super) fn prepare_frame_submission(&mut self, frame_time: Instant) -> Result<()> {
        if self.presentation_submission_mode() == GpuSubmissionMode::Synchronous {
            // Even a synchronous UI compositor must poll independent native
            // GPU producers without blocking on their Compute/COPY fences.
            self.poll_auxiliary_submissions()?;
            let had_pending_submissions = !self.pending_submissions.is_empty();
            let wait_started_at = Instant::now();
            self.wait_pending_submissions()?;
            if had_pending_submissions {
                crate::diagnostics::performance_metrics::record_frame_slot_wait(
                    wait_started_at.elapsed(),
                );
            }
            self.activate_frame_resources(0)?;
            self.upload_presentation_buffers(frame_time)?;
            return Ok(());
        }
        self.poll_pending_submissions()?;
        if self.pending_submissions.len() >= self.adaptive_pacing.limit() {
            anyhow::bail!("nova submission preflight must reserve a fence-safe frame slot");
        }
        let frame_resource_index = self.next_available_frame_resource_index()?;
        self.activate_frame_resources(frame_resource_index)?;
        self.upload_presentation_buffers(frame_time)?;
        Ok(())
    }

    /// Writes dynamic presentation state only after activating a fence-safe resource slot.
    fn upload_presentation_buffers(&mut self, frame_time: Instant) -> Result<()> {
        let plan_started = Instant::now(); // CPU upload planning, separate from frame_time.
        let dynamic_clock = presentation_clock_upload_required(&self.frame_upload);
        let clock = dynamic_clock.then(|| presentation_clock_snapshot(frame_time));
        if let Some(clock) = &clock
            && self.frame_upload.globals.len() >= clock.len()
        {
            self.frame_upload.globals[16..24].copy_from_slice(&clock[16..24]);
        }
        self.frame_upload.rebuild_indexed_animation_values();
        self.prepare_frame_buffers()?;
        let values = &self.frame_upload.gpu_indexed_animation_values;
        let mut batch = BufferUploadBatch::default();
        if let Some(clock) = &clock {
            batch.push(self.global_buffer, clock, 16..24)?;
        }
        batch.push(self.animation_value_buffer, values, 0..values.len())?;
        crate::diagnostics::performance_metrics::record_nova_buffer_upload_time(
            plan_started.elapsed(),
        );
        submit_presentation_buffers(&self.backend, &batch)
    }

    pub(super) fn poll_pending_submissions(&mut self) -> Result<()> {
        let _phase = crate::diagnostics::gpu_owner::phases::enter(
            crate::diagnostics::gpu_owner::phases::Phase::FencePoll,
        );
        let pending_before = self.pending_submissions.len();
        let mut index = 0;
        while index < self.pending_submissions.len() {
            while let Some(predecessor) = self.pending_submissions[index]
                .predecessors
                .first()
                .copied()
            {
                let status = lock_backend(&self.backend).poll_submission(predecessor)?;
                match status {
                    SubmissionStatus::Complete => {
                        self.pending_submissions[index].predecessors.remove(0);
                        // The producer's own native fence has completed even
                        // if the later UI sampler/Present has not. Notify 3D
                        // resident allocators now; texture consumer cohorts
                        // remain tied to their distinct actual UI fence.
                        self.on_offscreen_submission_complete(predecessor);
                        self.renderer_registry.gpu_submission_completed(predecessor);
                    }
                    SubmissionStatus::Pending => break,
                    SubmissionStatus::Failed(error) => {
                        self.invalidate_failed_gpu_submission();
                        return Err(gfx_core::Error::Backend(error).into());
                    }
                }
            }
            if !self.pending_submissions[index].predecessors.is_empty() {
                index += 1;
                continue;
            }
            let submission = self.pending_submissions[index].submission;
            let (status, frame_cost) = lock_backend(&self.backend)
                .poll_submission_with_frame_timestamps(submission)?;
            if let Some(cost) = frame_cost {
                self.adaptive_pacing.record_gpu_cost(cost);
            }
            match status {
                SubmissionStatus::Pending => index += 1,
                SubmissionStatus::Complete => {
                    let retired = self.pending_submissions.remove(index);
                    if let Some(publication) = retired.publication {
                        self.complete_gpu_submission(publication);
                    }
                    self.on_offscreen_submission_complete(submission);
                    // Notify each extension of this *exact* fence before the
                    // global idle path. Per-submission sidecar allocations may
                    // retire while unrelated GUI frames remain in flight.
                    self.renderer_registry.gpu_submission_completed(submission);
                }
                SubmissionStatus::Failed(error) => {
                    self.pending_submissions.remove(index);
                    self.invalidate_failed_gpu_submission();
                    return Err(gfx_core::Error::Backend(error).into());
                }
            }
        }
        // Auxiliary Compute/Transfer producers own different native fences.
        // Poll each explicitly; primary completion does not imply they finished.
        self.poll_auxiliary_submissions()?;
        // Only a fully completed primary tail AND no independent in-flight
        // submissions permits the legacy global-idle reclamation shortcut.
        if extension_ranges_can_be_reclaimed(pending_before, self.pending_submissions.len())
            && self.auxiliary_submissions.is_empty()
            && self.renderer_registry.needs_gpu_completion()
        {
            self.renderer_registry.gpu_work_completed();
        }
        Ok(())
    }

    /// Poll exact native Compute/COPY producer fences. This queue is not
    /// counted toward presentation frame-slot limits, and no CPU wait occurs.
    fn poll_auxiliary_submissions(&mut self) -> Result<()> {
        let mut index = 0;
        while index < self.auxiliary_submissions.len() {
            let id = self.auxiliary_submissions[index];
            let status = lock_backend(&self.backend).poll_submission(id)?;
            match status {
                SubmissionStatus::Pending => index += 1,
                SubmissionStatus::Complete => {
                    self.auxiliary_submissions.swap_remove(index);
                    self.raster_tiles.complete(id);
                    self.renderer_registry.gpu_submission_completed(id);
                }
                SubmissionStatus::Failed(error) => {
                    self.invalidate_failed_gpu_submission();
                    return Err(gfx_core::Error::Backend(error).into());
                }
            }
        }
        Ok(())
    }

    /// Explicit teardown/trim slow path only. Never called from a normal
    /// presentation frame; a CPU fence wait would stall all GPUI windows.
    pub(super) fn wait_auxiliary_submissions(&mut self) -> Result<()> {
        while let Some(&id) = self.auxiliary_submissions.last() {
            // Drop the native backend MutexGuard before mutating the GPU
            // owner's failure state. The guard temporary in an if-let
            // condition otherwise extends through the entire conditional
            // body and causes E0502 (and may unnecessarily retain the lock).
            let result = {
                let mut backend = lock_backend(&self.backend);
                backend.wait_submission(id)
            };
            if let Err(error) = result {
                self.invalidate_failed_gpu_submission();
                return Err(error.into());
            }
            self.auxiliary_submissions.pop();
            self.raster_tiles.complete(id);
            self.renderer_registry.gpu_submission_completed(id);
        }
        Ok(())
    }

    pub(super) fn wait_pending_submissions(&mut self) -> Result<()> {
        let _phase = crate::diagnostics::gpu_owner::phases::enter(
            crate::diagnostics::gpu_owner::phases::Phase::FenceWait,
        );
        let pending_before = self.pending_submissions.len();
        while let Some(submission) = self
            .pending_submissions
            .first()
            .map(|submission| submission.submission)
        {
            while let Some(predecessor) = self.pending_submissions[0].predecessors.first().copied()
            {
                let started_at = Instant::now();
                let result = lock_backend(&self.backend).wait_submission(predecessor);
                crate::diagnostics::performance_metrics::record_gpu_submission_wait(
                    started_at.elapsed(),
                );
                if let Err(error) = result {
                    self.invalidate_failed_gpu_submission();
                    return Err(error.into());
                }
                self.pending_submissions[0].predecessors.remove(0);
                // This explicit slow-path wait is used for trim/resize, not
                // per-frame CPU synchronization. It still proves the exact
                // native producer completed before its UI consumer.
                self.on_offscreen_submission_complete(predecessor);
                self.renderer_registry.gpu_submission_completed(predecessor);
            }
            let started_at = Instant::now();
            let result = lock_backend(&self.backend).wait_submission(submission);
            let waited = started_at.elapsed();
            crate::diagnostics::performance_metrics::record_gpu_submission_wait(waited);
            if waited >= std::time::Duration::from_millis(8) {
                // The GPU owner is shared across windows: a single long fence wait
                // delays every other window's queued work. Keep backend/time visible
                // without logging the usual sub-millisecond polling completions.
                log::warn!(
                    target: "gpui_gpu_stall",
                    "gpu_owner_submission_wait backend={} wait_us={} remaining_submissions={}",
                    self.backend_info.label(),
                    waited.as_micros(),
                    self.pending_submissions.len(),
                );
            }
            if let Err(error) = result {
                self.invalidate_failed_gpu_submission();
                return Err(error.into());
            }
            let retired = self.pending_submissions.remove(0);
            if let Some(publication) = retired.publication {
                self.complete_gpu_submission(publication);
            }
            self.on_offscreen_submission_complete(submission);
            self.renderer_registry.gpu_submission_completed(submission);
        }
        // A synchronous/resize/trim drain is the same completion proof as
        // a successful asynchronous poll. Without this notification, retired
        // SceneView attachments and GPU-resident slots stay queued until a
        // later polling frame, which may never arrive after a resize.
        // Never reclaim after a failed or partially drained submission.
        if extension_ranges_can_be_reclaimed(pending_before, self.pending_submissions.len())
            && self.auxiliary_submissions.is_empty()
            && self.renderer_registry.needs_gpu_completion()
        {
            self.renderer_registry.gpu_work_completed();
        }
        Ok(())
    }

    /// Fence completion only validates content stamped by that exact GPU
    /// submission. If a newer scene changed the version or physical allocation
    /// before this fence signaled, completion cannot certify the new texture.
    pub(super) fn complete_gpu_submission(&mut self, publication: SubmittedResourceVersions) {
        let root_version = publication.root.map(|(_, version)| version);
        let filter_count = publication.filters.len();
        if let Some((identity, version)) = publication.root {
            self.root_color.complete_submission(identity, version);
        }
        for (index, version) in publication.filters {
            self.filters.complete_submission(index, version);
        }
        log::trace!(
            target: "gpui::diagnostics",
            "nova resource fence complete: geometry_epoch={} root_version={:?} filter_versions={}",
            publication.geometry_epoch,
            root_version,
            filter_count,
        );
    }

    /// An asynchronous native submission may fail after CPU-side Scene and
    /// texture versions were published. The failed command stream (and any
    /// later queued submissions depending on it) cannot prove retained texels.
    /// Preserve the physical allocations for outstanding fences, invalidate
    /// the snapshots, and request complete redraw of the latest geometry.
    fn invalidate_failed_gpu_submission(&mut self) {
        // Failed native work is not a completion proof. Disable further
        // direct scroll submissions if one of their cohorts is quarantined.
        self.scroll_raster_failed |= !self.scroll_raster_resources.is_empty();
        self.raster_tiles.invalidate_all();
        self.root_color.invalidate();
        self.filters.invalidate();
        self.path_mask_residency.invalidate();
        self.invalidate_command_cache();
        for slot in 0..self.frame_resources.len() {
            self.retained_upload.invalidate_slot(slot);
        }
        for packet in self
            .active_presentation_packet
            .iter_mut()
            .chain(self.pending_presentation_packet.iter_mut())
        {
            mark_failed_submission_for_retry(packet, self.current_size);
        }
    }

    pub(super) fn prepare_resize(&mut self) -> Result<()> {
        self.wait_pending_submissions()
    }

    /// Attempts to apply the latest drawable size at a frame boundary without blocking the
    /// native resize event path.
    ///
    /// All backends first retire this renderer's submissions by polling. A pending
    /// resize prevents new old-size submissions, so animations cannot keep this
    /// check busy forever. Vulkan maintenance1 polls this chain's rendering and
    /// presentation fences; unsupported devices retain their native idle barrier.
    pub(crate) fn try_resize(&mut self, size: Size<DevicePixels>) -> Result<bool> {
        let requested = DrawableSize {
            width: size.width.0.max(1) as u32,
            height: size.height.0.max(1) as u32,
        };
        // Keep the committed swapchain and its render viewport in one pixel
        // coordinate system. Oversizing DXGI swapchains during WM_SIZE used to
        // leave a visibly black native client region even when Scene/Present
        // reported the latest geometry: source-size cropping is not a native
        // backbuffer resize. Reuse immutable GPU atlas/upload resources instead
        // of allocating a larger *presentation* surface.
        let width = requested.width;
        let height = requested.height;
        let size = crate::size(DevicePixels(width as i32), DevicePixels(height as i32));
        if self.current_size.width == width && self.current_size.height == height {
            // A live drag may return to its last committed extent before the
            // previously staged new-size resources were ever submitted.
            // Those speculative allocations have no GPU readers.
            if let Some(obsolete) = self.pending_offscreen_targets.take() {
                self.destroy_obsolete_pending_offscreen(obsolete);
            }
            self.discard_pending_surface_attachments();
            return Ok(true);
        }

        self.poll_pending_submissions()?;
        if !self.pending_submissions.is_empty() {
            // Independent GPU allocations can be prepared while the old
            // Root/Filter resources still have readers. A preparation failure
            // leaves Active untouched and falls back to the normal allocation
            // path after the fence completes.
            if let Err(error) = self.prepare_pending_offscreen(requested) {
                log::debug!(
                    target: "gpui::diagnostics",
                    "nova pending offscreen preparation deferred: backend={} size={}x{} error={error:#}",
                    self.backend_info.label(), width, height,
                );
            }
            if let Err(error) = self.prepare_pending_surface_attachments(requested) {
                log::debug!(
                    target: "gpui::diagnostics",
                    "nova pending depth/path preparation deferred: backend={} size={}x{} error={error:#}",
                    self.backend_info.label(), width, height,
                );
            }
            return Ok(false);
        }

        if lock_backend(&self.backend).check_resize_work(self.swapchain)? {
            return Ok(false);
        }

        self.resize(size)?;
        Ok(true)
    }

    pub(super) fn submit_present_frame<D>(
        submission_mode: GpuSubmissionMode,
        async_capabilities: AsyncCapabilities,
        pending_submissions: &mut Vec<PendingSubmission>,
        device: &mut D,
        swapchain: SwapchainId,
        render_pass: RenderPassId,
        steps: &[RenderCommand],
        clear_color: ClearColor,
        depth_attachment: Option<DepthAttachment>,
        frame_resource_index: usize,
        damage: Option<ScissorRect>,
    ) -> Result<gfx_core::PresentOutcome>
    where
        D: PresentationDevice + CommandDevice + SubmissionDevice,
    {
        let mut frame = device.render_and_present_tracked(&PresentFrameDescriptor {
            swapchain,
            render_pass,
            commands: steps,
            color_load_op: LoadOp::Clear(clear_color),
            depth_attachment,
            present_region: damage,
        })?;

        let use_deferred_submission = submission_mode != GpuSubmissionMode::Synchronous
            && async_capabilities.async_presentation;
        if !use_deferred_submission {
            if let Some(submission) = frame.frame().and_then(|frame| frame.submission) {
                let wait_started = Instant::now();
                let result = gfx_core::SubmissionDevice::wait_submission(device, submission);
                let elapsed = wait_started.elapsed();
                crate::diagnostics::gpu_owner::record_blocking_wait(elapsed);
                result?;
                if let Some(timings) = frame.frame_mut().and_then(|frame| frame.timings.as_mut()) {
                    timings.submission_wait = elapsed;
                }
            }
        } else {
            track_deferred_present(&frame, pending_submissions, frame_resource_index);
        }
        Ok(frame)
    }

    pub(super) fn presentation_submission_mode(&self) -> GpuSubmissionMode {
        self.submission_mode
    }

    pub(super) fn next_available_frame_resource_index(&self) -> Result<usize> {
        for index in 0..self.frame_resources.len() {
            if self
                .pending_submissions
                .iter()
                .all(|submission| submission.frame_resource_index != index)
            {
                return Ok(index);
            }
        }
        anyhow::bail!("no available nova frame resource slot")
    }
}

// Presentation success never determines whether a GPU frame slot is occupied.
fn track_deferred_present(
    outcome: &gfx_core::PresentOutcome,
    pending: &mut Vec<PendingSubmission>,
    frame_resource_index: usize,
) {
    if let Some(submission) = outcome.frame().and_then(|frame| frame.submission) {
        pending.push(PendingSubmission {
            predecessors: SmallVec::new(),
            submission,
            frame_resource_index,
            publication: None,
        });
    }
}

#[cfg(test)]
mod presentation_clock_upload_tests {
    use super::*;

    #[test]
    fn genuinely_static_present_has_no_gpu_clock_write() {
        let upload = FrameUpload::default();
        assert!(!presentation_clock_upload_required(&upload));
        assert!(upload.gpu_indexed_animation_values.is_empty());
    }

    #[test]
    fn gpu_indexed_slots_keep_clock_updates_during_inactive_samples() {
        let mut upload = FrameUpload::default();
        upload
            .gpu_indexed_animation_slots
            .insert(crate::SceneAnimationId(11), 0);
        assert!(
            presentation_clock_upload_required(&upload),
            "retained GPU timelines must not freeze just because values are absent"
        );
    }

    #[test]
    fn cpu_animation_sample_keeps_frame_owned_clock() {
        let upload = FrameUpload {
            sampled_animation_values: vec![crate::SceneAnimationValue {
                animation_id: crate::SceneAnimationId(12),
                property: crate::TransitionProperty::Opacity,
                progress: 0.5,
                from: [0.0; 4],
                to: [1.0; 4],
            }],
            ..Default::default()
        };
        assert!(presentation_clock_upload_required(&upload));
    }

    #[test]
    fn clock_timestamp_fields_use_the_provided_presentation_instant() {
        let time = Instant::now();
        assert_eq!(
            presentation_clock_snapshot(time),
            presentation_clock_snapshot(time)
        );
        let clock = presentation_clock_snapshot(time);
        assert_eq!(clock.len(), 24);
        assert!(clock[..16].iter().all(|value| *value == 0));
    }
}

#[cfg(test)]
mod resource_fence_recovery_tests {
    use super::*;

    #[test]
    fn full_deferred_queue_is_polled_before_scene_pack() {
        assert!(!should_poll_full_queue_before_pack(
            GpuSubmissionMode::Deferred,
            MAX_IN_FLIGHT_SUBMISSIONS - 1,
            MAX_IN_FLIGHT_SUBMISSIONS,
            true,
        ));
        assert!(should_poll_full_queue_before_pack(
            GpuSubmissionMode::Deferred,
            MAX_IN_FLIGHT_SUBMISSIONS,
            MAX_IN_FLIGHT_SUBMISSIONS,
            true,
        ));
        assert!(!should_poll_full_queue_before_pack(
            GpuSubmissionMode::Synchronous,
            MAX_IN_FLIGHT_SUBMISSIONS,
            MAX_IN_FLIGHT_SUBMISSIONS,
            true,
        ));
    }

    #[test]
    fn physical_slot_exhaustion_is_polled_before_scene_pack() {
        assert!(should_poll_full_queue_before_pack(GpuSubmissionMode::Deferred, 1, 2, false));
        assert!(!should_poll_full_queue_before_pack(GpuSubmissionMode::Synchronous, 1, 2, false));
    }

    #[test]
    fn outdated_present_retains_its_real_submission_and_frame_slot() {
        let submission = SubmissionId::from_parts(7, 1);
        let frame = gfx_core::PresentedFrame {
            submission: Some(submission),
            timings: None,
        };
        let mut pending = Vec::new();

        let skipped = gfx_core::PresentOutcome::Skipped;
        track_deferred_present(&skipped, &mut pending, 0);
        assert!(!skipped.was_presented());
        assert!(pending.is_empty());

        let rejected = gfx_core::PresentOutcome::SurfaceOutdated(frame);
        track_deferred_present(&rejected, &mut pending, 1);
        assert!(!rejected.was_presented());
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].submission, submission);
        assert_eq!(pending[0].frame_resource_index, 1);
        assert!(pending[0].publication.is_none());

        let presented = gfx_core::PresentOutcome::Presented(gfx_core::PresentedFrame {
            submission: Some(SubmissionId::from_parts(8, 1)),
            timings: None,
        });
        track_deferred_present(&presented, &mut pending, 2);
        assert!(presented.was_presented());
        assert_eq!(pending.len(), 2);
        assert_eq!(pending[1].frame_resource_index, 2);
    }

    #[test]
    fn extension_ranges_wait_for_all_tracked_submissions() {
        assert!(!extension_ranges_can_be_reclaimed(0, 0));
        assert!(!extension_ranges_can_be_reclaimed(2, 1));
        assert!(extension_ranges_can_be_reclaimed(2, 0));
    }

    #[test]
    fn failed_gpu_fence_requeues_complete_damage_in_latest_geometry() {
        let extent = (700, 500);
        let paint = std::sync::Arc::new(crate::window::Paint::new(
            crate::Scene::default(),
            crate::window::PaintGeometry {
                layout_extent: Some(extent),
                layout_epoch: 15,
                scale_factor: 1.0,
            },
        ));
        let mut packet = PresentationPacket::new(
            paint,
            [],
            [],
            Instant::now(),
            crate::DirtyRegion::empty(),
            crate::BackdropBlurDamagePlan::default(),
            PartialPresentMode::Partial,
        );
        // The native drawable can still be the old committed extent.
        mark_failed_submission_for_retry(
            &mut packet,
            DrawableSize {
                width: 400,
                height: 300,
            },
        );
        assert!(packet.dirty_region.is_full());
        assert_eq!(packet.dirty_region.area(), 700.0 * 500.0);
        assert!(packet.force_full_backdrop_blur_refresh);
        assert_eq!(packet.partial_present_mode, PartialPresentMode::FullRedraw);
    }
}
