//! Combine consecutive constant-buffer patches into one full native update.

use super::*;

impl Buffer {
    fn write_range(&mut self, offset: u64, data: &[u8]) -> Result<()> {
        if offset
            .checked_add(data.len() as u64)
            .is_none_or(|end| end > self.desc.size)
        {
            return Err(Error::InvalidInput(
                "D3D11 buffer write out of range".into(),
            ));
        }
        if !data.is_empty() && self.desc.usage.contains(BufferUsage::UNIFORM) {
            // The first partial write has the same zero-filled gaps and padding as eager allocation.
            self.uniform_bytes.resize(self.native_size as usize, 0);
            let offset = offset as usize;
            self.uniform_bytes[offset..offset + data.len()].copy_from_slice(data);
        }
        Ok(())
    }

    fn upload(&self, context: &ID3D11DeviceContext1, offset: u64, data: &[u8]) -> u64 {
        let (region, bytes) = if self.uniform_bytes.is_empty() {
            (
                Some(D3D11_BOX {
                    left: offset as u32,
                    right: (offset + data.len() as u64) as u32,
                    top: 0,
                    bottom: 1,
                    front: 0,
                    back: 1,
                }),
                data,
            )
        } else {
            (None, self.uniform_bytes.as_slice())
        };
        // SAFETY: A validated range or the entire padded shadow covers the destination.
        // The immediate context copies the source before returning.
        unsafe {
            context.UpdateSubresource(
                &self.native,
                0,
                region.as_ref().map(std::ptr::from_ref),
                bytes.as_ptr().cast(),
                0,
                0,
            );
        }
        bytes.len() as u64
    }
}

impl Dx11Device {
    pub(super) fn upload_buffer(&mut self, id: BufferId, offset: u64, data: &[u8]) -> Result<()> {
        let buffer = self.buffers.get_mut(id)?;
        buffer.write_range(offset, data)?;
        if !data.is_empty() {
            buffer.upload(&self.context, offset, data);
        }
        Ok(())
    }

    pub(super) fn upload_buffer_batch<'a>(
        &mut self,
        writes: impl IntoIterator<Item = BufferWrite<'a>>,
    ) -> Result<BufferUploadStats> {
        let mut stats = BufferUploadStats::default();
        let mut pending = None;
        let result = (|| {
            for write in writes {
                if write.data.is_empty() {
                    continue;
                }
                let id = write.descriptor.buffer;
                if pending.is_some_and(|previous| previous != id) {
                    self.flush_uniform_upload(pending.take(), &mut stats)?;
                }
                let buffer = self.buffers.get_mut(id)?;
                let offset = write.descriptor.offset;
                buffer.write_range(offset, write.data)?;
                if !buffer.uniform_bytes.is_empty() {
                    pending = Some(id);
                } else {
                    stats.calls = stats.calls.saturating_add(1);
                    stats.bytes = stats.bytes.saturating_add(buffer.upload(
                        &self.context,
                        offset,
                        write.data,
                    ));
                }
            }
            Ok(())
        })();
        // Keep the native buffer consistent with accepted shadow patches even on partial failure.
        self.flush_uniform_upload(pending, &mut stats)?;
        result?;
        Ok(stats)
    }

    fn flush_uniform_upload(
        &self,
        id: Option<BufferId>,
        stats: &mut BufferUploadStats,
    ) -> Result<()> {
        if let Some(id) = id {
            let buffer = self.buffers.get(id)?;
            debug_assert!(!buffer.uniform_bytes.is_empty());
            stats.calls = stats.calls.saturating_add(1);
            stats.bytes = stats
                .bytes
                .saturating_add(buffer.upload(&self.context, 0, &[]));
        }
        Ok(())
    }
}
