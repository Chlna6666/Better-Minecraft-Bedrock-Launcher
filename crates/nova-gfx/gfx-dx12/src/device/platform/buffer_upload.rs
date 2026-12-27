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
