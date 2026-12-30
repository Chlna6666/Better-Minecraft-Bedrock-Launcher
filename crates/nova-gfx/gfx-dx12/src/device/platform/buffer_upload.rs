//! Ordered buffer batches retain staging and commands until their submission fence completes.

use std::collections::HashSet;

use super::*;

#[cfg(test)]
mod tests;

impl Dx12Device {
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
        let mut staging_size = 0_u64;
        let mut fresh = None;
        let mut fresh_bytes = 0;
        let mut fresh_end = 0;
        let mut ordered = true;
        for write in writes {
            if write.data.is_empty() {
                continue;
            }
            let id = write.descriptor.buffer;
            let buffer = self.buffers.get_mut(id)?;
            let length = write.data.len() as u64;
            write.validate_range(buffer.desc.size)?;
            let resource = buffer
                .resource
                .as_ref()
                .ok_or_else(|| Error::Backend("DX12 buffer has no native resource".into()))?;
            match buffer.desc.memory_location {
                MemoryLocation::CpuToGpu => {
                    let upload = match &mut buffer.upload {
                        Some(upload) => upload,
                        slot => slot.insert(Dx12UploadPage::new(resource.clone(), buffer.desc.size)?),
                    };
                    let offset = usize::try_from(write.descriptor.offset).map_err(|error| {
                        Error::InvalidInput(format!("offset overflow: {error}"))
                    })?;
                    upload.write(offset, write.data)?;
                }
                MemoryLocation::GpuToCpu => {
                    return Err(Error::Unavailable(
                        "DX12 readback buffers are written by the GPU, not the CPU".into(),
                    ));
                }
                MemoryLocation::GpuOnly => {
                    // Select one new, read-only resource per batch. All
                    // writes to it must be disjoint and in ascending order.
                    if self.async_transfer.is_some()
                        && buffer.creation_fence == self.next_fence_value
                        && buffer.state == D3D12_RESOURCE_STATE_COMMON
                        && buffer.desc.usage == (BufferUsage::STORAGE | BufferUsage::COPY_DST)
                        && *fresh.get_or_insert(id) == id
                    {
                        ordered &= write.descriptor.offset >= fresh_end;
                        fresh_end = write.descriptor.offset + length;
                        fresh_bytes += length;
                    }
                    copies.push((write, resource.clone(), buffer.state, staging_size));
                    staging_size = staging_size.checked_add(length).ok_or_else(|| {
                        Error::InvalidInput("buffer staging size overflow".into())
                    })?;
                }
            }
            stats.calls = stats.calls.saturating_add(1);
            stats.bytes = stats.bytes.saturating_add(length);
        }
        if copies.is_empty() {
            return Ok(stats);
        }
        self.poll_cleanup();
        let result = (|| {
            // Amortize the extra queue submission. Use a separate staging
            // allocation so a failed DIRECT batch cannot release COPY bytes.
            // poll_cleanup just retired completed lists. Splitting a mixed
            // batch on an idle DIRECT queue would add a signal and a wait
            // without any work to overlap. A pure COPY still needs one list.
            if ordered && fresh_bytes >= 64 * 1024
                && (fresh_bytes == staging_size || self.deferred_command_encoders.iter().any(|pending| {
                    pending._encoder.command_type == D3D12_COMMAND_LIST_TYPE_DIRECT
                }))
                && let Some(id) = fresh
            {
                let allocation = self.upload_ring.allocate(fresh_bytes)?;
                self.ensure_upload_page(allocation.page_index)?;
                let page = self.upload_pages[allocation.page_index].as_ref()
                    .ok_or_else(|| Error::Backend("missing DX12 fresh upload page".into()))?;
                let mut source = allocation.offset;
                for (write, _, _, _) in &copies {
                    if write.descriptor.buffer == id {
                        page.write(source as usize, write.data)?;
                        source += write.data.len() as u64;
                    }
                }
                let staging = self.upload_page_resource(allocation.page_index)?;
                let target = self.buffers.get(id)?.resource.as_ref()
                    .ok_or_else(|| Error::Backend("missing DX12 fresh destination".into()))?.clone();
                self.upload_fresh(tag, |commands, owners| {
                    let mut source = allocation.offset;
                    for (write, _, _, _) in &copies {
                        if write.descriptor.buffer == id {
                            let bytes = write.data.len() as u64;
                            // SAFETY: validated disjoint spans on a new COMMON
                            // resource. Both resources are held through the join.
                            unsafe {
                                commands.CopyBufferRegion(&target, write.descriptor.offset, &staging, source, bytes);
                            }
                            source += bytes;
                        }
                    }
                    owners.extend([staging, target]);
                })?;
                staging_size = 0;
                copies.retain_mut(|(write, _, _, offset)| {
                    if write.descriptor.buffer == id { return false; }
                    *offset = staging_size;
                    staging_size += write.data.len() as u64;
                    true
                });
                if copies.is_empty() { return Ok(()); }
            }
            let allocation = self.upload_ring.allocate(staging_size)?;
            self.ensure_upload_page(allocation.page_index)?;
            let page = self
                .upload_pages
                .get(allocation.page_index)
                .and_then(Option::as_ref)
                .ok_or_else(|| Error::Backend("missing DX12 buffer upload page".into()))?;
            for (write, _, _, offset) in &copies {
                let offset = usize::try_from(allocation.offset + offset).map_err(|error| {
                    Error::InvalidInput(format!("buffer upload offset overflow: {error}"))
                })?;
                page.write(offset, write.data)?;
            }
            let staging = self.upload_page_resource(allocation.page_index)?;
            let timed = tag.is_some() && self.timestamp_frequency.is_some();
            let (allocator, commands, timestamps) = if let Some(index) = self
                .upload_command_pool
                .iter()
                .position(|commands| commands.timestamps.is_some() == timed)
            {
                let recycled = self.upload_command_pool.swap_remove(index);
                // SAFETY: upload commands enter the pool only after their fence completes.
                unsafe {
                    recycled
                        .allocator
                        .Reset()
                        .map_err(|e| Error::Backend(e.to_string()))?;
                    recycled
                        .graphics_command_list
                        .Reset(&recycled.allocator, None)
                        .map_err(|e| Error::Backend(e.to_string()))?;
                }
                (
                    recycled.allocator,
                    recycled.graphics_command_list,
                    recycled.timestamps,
                )
            } else {
                let allocator = create_command_allocator(&self.device)?;
                let commands = create_command_list(&self.device, &allocator)?;
                let timestamps = if timed {
                    Some(create_dx12_timestamp_queries(
                        &self.device,
                        "nova-gfx DX12 resident buffer upload timestamps",
                    )?)
                } else {
                    None
                };
                (allocator, commands, timestamps)
            };
            if let Some(queries) = &timestamps {
                // SAFETY: This command list is recording and the two query slots are exclusive.
                unsafe { commands.EndQuery(&queries.heap, D3D12_QUERY_TYPE_TIMESTAMP, 0) };
            }
            let mut touched = HashSet::new();
            let mut remaining = copies.as_slice();
            while let Some((write, destination, initial_state, _)) = remaining.first() {
                let state = if touched.insert(write.descriptor.buffer) {
                    *initial_state
                } else {
                    D3D12_RESOURCE_STATE_GENERIC_READ
                };
                if state != D3D12_RESOURCE_STATE_COPY_DEST {
                    record_transition_barrier(
                        &commands,
                        destination,
                        state,
                        D3D12_RESOURCE_STATE_COPY_DEST,
                    );
                }
                // Keep disjoint, ascending patches in COPY_DEST together.
                // Break at any overlap or reversal so the transition below
                // still orders dependent copies exactly as submitted.
                let id = write.descriptor.buffer;
                let mut end = 0;
                while let Some((patch, _, _, source_offset)) = remaining.first() {
                    if patch.descriptor.buffer != id || patch.descriptor.offset < end {
                        break;
                    }
                    let offset = patch.descriptor.offset;
                    let start = *source_offset;
                    end = offset + patch.data.len() as u64;
                    remaining = &remaining[1..];
                    // The upload ring packs source bytes in the same order.
                    while let Some((next, _, _, _)) = remaining.first() {
                        if next.descriptor.buffer != id || next.descriptor.offset != end {
                            break;
                        }
                        end += next.data.len() as u64;
                        remaining = &remaining[1..];
                    }
                    // SAFETY: Every subrange was validated before staging and
                    // both resources remain live until the upload fence retires.
                    unsafe {
                        commands.CopyBufferRegion(
                            destination, offset, &staging, allocation.offset + start, end - offset,
                        );
                    }
                }
                // This transition also orders overlapping writes to the same destination.
                record_transition_barrier(
                    &commands,
                    destination,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                    D3D12_RESOURCE_STATE_GENERIC_READ,
                );
            }
            if let Some(queries) = &timestamps {
                // SAFETY: GPU transfers precede this query and its readback resolve.
                unsafe {
                    commands.EndQuery(&queries.heap, D3D12_QUERY_TYPE_TIMESTAMP, 1);
                    commands.ResolveQueryData(
                        &queries.heap,
                        D3D12_QUERY_TYPE_TIMESTAMP,
                        0,
                        2,
                        &queries.readback,
                        0,
                    );
                }
            }
            // SAFETY: The list is recording and all resource dependencies are live.
            unsafe { commands.Close() }.map_err(|error| Error::Backend(error.to_string()))?;
            let executable: ID3D12CommandList = commands
                .cast()
                .map_err(|error| Error::Backend(error.to_string()))?;
            let fence_value = self.next_fence_value;
            // Own submitted resources before Execute/Signal, including a failed queue signal.
            self.upload_ring.retire_used_pages(fence_value);
            self.pending_texture_uploads.retire(
                fence_value,
                Dx12SubmittedCommandList {
                    commands: Dx12UploadCommands {
                        allocator,
                        graphics_command_list: commands,
                        timestamps,
                    },
                    _command_list: executable.clone(),
                    gpu_work_tag: tag.filter(|_| timed),
                },
            );
            // SAFETY: The closed list and its resources are retained until this fence completes.
            unsafe { self.graphics_queue.ExecuteCommandLists(&[Some(executable)]) };
            for id in touched {
                self.buffers.get_mut(id)?.state = D3D12_RESOURCE_STATE_GENERIC_READ;
            }
            self.signal_frame()?;
            self.poll_cleanup();
            Ok(())
        })();
        if result.is_err() {
            self.upload_ring.discard_unsubmitted();
        }
        result.map(|()| stats)
    }
}
