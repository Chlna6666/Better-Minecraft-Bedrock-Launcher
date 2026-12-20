//! Buffer batches retain staging and commands under one submission fence.

use super::*;

#[cfg(test)]
mod tests;

impl VulkanDevice {
    pub(super) fn upload_buffer_batch<'a>(
        &mut self,
        writes: impl IntoIterator<Item = BufferWrite<'a>>,
    ) -> Result<BufferUploadStats> {
        self.upload_buffer_batch_profiled(writes, None)
    }

    pub(super) fn upload_buffer_batch_profiled<'a>(
        &mut self,
        writes: impl IntoIterator<Item = BufferWrite<'a>>,
        tag: Option<gfx_core::GpuTimestampTag>,
    ) -> Result<BufferUploadStats> {
        let mut stats = BufferUploadStats::default();
        let mut copies = Vec::new();
        for write in writes {
            if write.data.is_empty() {
                continue;
            }
            let buffer = self.buffers.get_mut(write.descriptor.buffer)?;
            write.validate_range(buffer.desc.size)?;
            if buffer.desc.memory_location == MemoryLocation::CpuToGpu {
                let mapped = buffer.allocation.mapped_slice_mut()
                    .ok_or_else(|| Error::Backend("buffer memory is not CPU visible".into()))?;
                let offset = usize::try_from(write.descriptor.offset)
                    .map_err(|error| Error::InvalidInput(format!("offset overflow: {error}")))?;
                let target = mapped.get_mut(offset..)
                    .and_then(|tail| tail.get_mut(..write.data.len()))
                    .ok_or_else(|| Error::InvalidInput("buffer write range is out of bounds".into()))?;
                target.copy_from_slice(write.data);
            } else {
                copies.push((write, buffer.buffer));
            }
            stats.calls = stats.calls.saturating_add(1);
            stats.bytes = stats.bytes.saturating_add(write.data.len() as u64);
        }
        if copies.is_empty() {
            return Ok(stats);
        }
        self.poll_cleanup();
        let staged = match self.stage_buffer_copies(copies) {
            Ok(staged) => staged,
            Err(error) => {
                self.upload_ring.discard_unsubmitted();
                return Err(error);
            }
        };
        let (commands, retirement) = match self.submit_buffer_copies(&staged, tag) {
            Ok(submission) => submission,
            Err(error) => {
                self.upload_ring.discard_unsubmitted();
                return Err(error);
            }
        };
        self.enqueue_deferred_upload(commands, retirement);
        self.poll_cleanup();
        Ok(stats)
    }

    fn stage_buffer_copies<'a>(
        &mut self,
        copies: Vec<(BufferWrite<'a>, vk::Buffer)>,
    ) -> Result<Vec<StagedBufferCopy<'a>>> {
        let sizes: Vec<_> = copies
            .iter()
            .map(|(write, _)| write.data.len() as u64)
            .collect();
        let allocations = self.upload_ring.allocate_batch(&sizes)?;
        let mut staged = Vec::with_capacity(copies.len());
        for ((write, destination), allocation) in copies.into_iter().zip(allocations) {
            self.stage_upload_data(write.data, allocation)?;
            staged.push(StagedBufferCopy {
                write,
                destination,
                source: self.upload_page_buffer(allocation.page_index)?,
                allocation,
            });
        }
        Ok(staged)
    }

    fn submit_buffer_copies(
        &mut self,
        staged: &[StagedBufferCopy<'_>],
        tag: Option<gfx_core::GpuTimestampTag>,
    ) -> Result<(VulkanUploadCommands, CleanupPoint)> {
        let timed = tag.is_some() && self.timestamp_clock.is_some();
        let mut commands = if let Some(index) = self
            .upload_command_pool
            .iter()
            .position(|commands| commands.timestamp_queries.is_some() == timed)
        {
            let commands = self.upload_command_pool.swap_remove(index);
            // SAFETY: command pools are recycled only after their upload fence completes.
            if let Err(error) = unsafe {
                self.device
                    .reset_command_pool(commands.command_pool, vk::CommandPoolResetFlags::empty())
            } {
                destroy_upload_commands(&self.device, &commands);
                return Err(VulkanError::from(error).into());
            }
            commands
        } else {
            create_upload_commands(&self.device, self.graphics_queue_family_index, timed)?
        };
        commands.gpu_work_tag = tag.filter(|_| timed);
        if let Err(error) = begin_one_time_commands(&self.device, commands.command_buffer) {
            destroy_upload_commands(&self.device, &commands);
            return Err(error);
        }
        if let Some(query) = commands.timestamp_queries.filter(|_| timed) {
            // SAFETY: An idle, fence-complete upload pool owns two writable query slots.
            unsafe {
                if self.host_query_reset {
                    self.device.reset_query_pool(query, 0, 2);
                } else {
                    self.device.cmd_reset_query_pool(commands.command_buffer, query, 0, 2);
                }
                self.device.cmd_write_timestamp2(
                    commands.command_buffer,
                    vk::PipelineStageFlags2::TOP_OF_PIPE,
                    query,
                    0,
                );
            }
        }
        // Order earlier shader/indirect reads and writes before reusing destinations.
        let mut unique = std::collections::HashSet::new();
        let destinations = staged
            .iter()
            .filter(|copy| unique.insert(copy.destination))
            .map(|copy| {
                vk::BufferMemoryBarrier2::default()
                .src_stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS)
                .dst_stage_mask(vk::PipelineStageFlags2::TRANSFER)
                    .src_access_mask(vk::AccessFlags2::MEMORY_READ | vk::AccessFlags2::MEMORY_WRITE)
                    .dst_access_mask(vk::AccessFlags2::TRANSFER_WRITE)
                    .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                    .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                    .buffer(copy.destination)
                    .offset(0)
                    .size(vk::WHOLE_SIZE)
            })
            .collect::<Vec<_>>();
        // SAFETY: destinations are live buffers on this same ordered graphics queue.
        unsafe {
            self.device.cmd_pipeline_barrier2(
                commands.command_buffer,
                &vk::DependencyInfo::default().dependency_flags(vk::DependencyFlags::empty())
                    .memory_barriers(&[]).buffer_memory_barriers(&destinations).image_memory_barriers(&[]),
            );
        }
        let mut synchronized = 0;
        for (index, copy) in staged.iter().enumerate() {
            let StagedBufferCopy {
                write,
                destination,
                source,
                allocation,
            } = copy;
            if staged[synchronized..index]
                .iter()
                .any(|previous| writes_overlap(&previous.write, write))
            {
                let barrier = vk::MemoryBarrier2::default()
                .src_stage_mask(vk::PipelineStageFlags2::TRANSFER)
                .dst_stage_mask(vk::PipelineStageFlags2::TRANSFER)
                    .src_access_mask(vk::AccessFlags2::TRANSFER_WRITE)
                    .dst_access_mask(vk::AccessFlags2::TRANSFER_WRITE);
                // SAFETY: The list is recording; order overlapping destinations in caller order.
                unsafe {
                    self.device.cmd_pipeline_barrier2(
                commands.command_buffer,
                &vk::DependencyInfo::default().dependency_flags(vk::DependencyFlags::empty())
                    .memory_barriers(&[barrier]).buffer_memory_barriers(&[]).image_memory_barriers(&[]),
            );
                }
                synchronized = index;
            }
            let region = vk::BufferCopy::default()
                .src_offset(allocation.offset)
                .dst_offset(write.descriptor.offset)
                .size(allocation.size);
            // SAFETY: Source staging and validated destinations remain live through the fence.
            unsafe {
                self.device.cmd_copy_buffer(
                    commands.command_buffer,
                    *source,
                    *destination,
                    &[region],
                );
            }
        }
        let barrier = vk::MemoryBarrier2::default()
                .src_stage_mask(vk::PipelineStageFlags2::TRANSFER)
                .dst_stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS)
            .src_access_mask(vk::AccessFlags2::TRANSFER_WRITE)
            .dst_access_mask(vk::AccessFlags2::MEMORY_READ);
        // SAFETY: Make completed transfer writes available to subsequent graphics consumers.
        unsafe {
            self.device.cmd_pipeline_barrier2(
                commands.command_buffer,
                &vk::DependencyInfo::default().dependency_flags(vk::DependencyFlags::empty())
                    .memory_barriers(&[barrier]).buffer_memory_barriers(&[]).image_memory_barriers(&[]),
            );
        }
        if let Some(query) = commands.timestamp_queries.filter(|_| timed) {
            // SAFETY: The query pool remains owned until the native upload fence completes.
            unsafe {
                self.device.cmd_write_timestamp2(
                    commands.command_buffer,
                    vk::PipelineStageFlags2::BOTTOM_OF_PIPE,
                    query,
                    1,
                );
            }
        }
        let retirement =
            match self.end_submit_upload(commands.command_buffer) {
                Ok(retirement) => retirement,
                Err(error) => {
                    destroy_upload_commands(&self.device, &commands);
                    return Err(error);
                }
            };
        Ok((commands, retirement))
    }
}

struct StagedBufferCopy<'a> {
    write: BufferWrite<'a>,
    destination: vk::Buffer,
    source: vk::Buffer,
    allocation: UploadAllocation,
}

fn writes_overlap(first: &BufferWrite<'_>, second: &BufferWrite<'_>) -> bool {
    first.descriptor.buffer == second.descriptor.buffer
        && first.descriptor.offset < second.descriptor.offset + second.data.len() as u64
        && second.descriptor.offset < first.descriptor.offset + first.data.len() as u64
}
