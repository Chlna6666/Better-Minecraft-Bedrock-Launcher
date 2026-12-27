//! Pass-local GPU base offsets for Naga's b13 ABI.

use crate::{
    device::{backend, required},
    registry::Registry,
    resources::Buffer,
};
use gfx_core::{BufferId, BufferUsage, Error, MemoryTrimLevel, RenderCommand, Result};
use windows::Win32::Graphics::Direct3D11::*;

const PAGE_BYTES: u32 = 64 * 1024;
const SLOT_BYTES: u32 = 256;
const SLOTS_PER_PAGE: usize = (PAGE_BYTES / SLOT_BYTES) as usize;

/// Buffer and byte range for the two Naga b13 base offsets. Native indirect
/// records end with (first_vertex, first_instance) for non-indexed draws,
/// and (base_vertex, first_instance) for indexed draws.
pub(crate) fn constant_source(command: &RenderCommand) -> Option<(BufferId, u64, u64)> {
    match command {
        RenderCommand::DrawIndirect(draw) => Some((draw.arguments, draw.offset, 16)),
        RenderCommand::DrawIndexedIndirect(draw) => Some((draw.arguments, draw.offset, 20)),
        _ => None,
    }
}

pub(crate) struct IndirectConstants {
    pages: Vec<Option<ID3D11Buffer>>,
    linear_pages: Vec<Option<ID3D11Buffer>>,
    linear: bool,
    supports_offsets: bool,
    active: bool,
}

impl IndirectConstants {
    pub(crate) fn new(device: &ID3D11Device) -> Self {
        let mut options = D3D11_FEATURE_DATA_D3D11_OPTIONS::default();
        // SAFETY: options is the initialized output structure for this feature query.
        let supports_offsets = unsafe {
            device.CheckFeatureSupport(
                D3D11_FEATURE_D3D11_OPTIONS,
                (&mut options as *mut D3D11_FEATURE_DATA_D3D11_OPTIONS).cast(),
                std::mem::size_of_val(&options) as u32,
            )
        }
        .is_ok()
            && options.ConstantBufferOffsetting.as_bool();
        Self {
            pages: Vec::new(),
            linear_pages: Vec::new(),
            linear: false,
            supports_offsets,
            active: false,
        }
    }

    pub(crate) fn stage(
        &mut self,
        device: &ID3D11Device,
        context: &ID3D11DeviceContext1,
        buffers: &Registry<Buffer>,
        commands: &[RenderCommand],
    ) -> Result<()> {
        self.active = false;
        if !self.supports_offsets {
            return Ok(());
        }
        let mut count = 0usize;
        let mut linear = true;
        let mut rows = 0;
        for command in commands {
            if let Some((buffer_id, offset, bytes)) = constant_source(command) {
                let buffer = buffers.get(buffer_id)?;
                if !buffer.desc.usage.contains(BufferUsage::INDIRECT)
                    || offset % 4 != 0
                    || offset
                        .checked_add(bytes)
                        .is_none_or(|end| end > buffer.desc.size)
                {
                    return Err(Error::InvalidInput(
                        "indirect argument range/usage mismatch".into(),
                    ));
                }
                count += 1;
                linear &= offset % 16 == 0
                    && buffer
                        .desc
                        .usage
                        .contains(BufferUsage::INDIRECT_LINEAR_INSTANCES);
                rows = rows.max(offset / 16 + 1);
            }
        }
        if count == 0 {
            return Ok(());
        }
        // Naga reads the two base offsets from b13. For linear records the
        // constants depend only on the source offset, even after reordering.
        // Limit the shared immutable pool to 64 MiB. Sparse high offsets and
        // arbitrary GPU-authored bases still use the pass-local copy path.
        self.linear = linear && rows <= (64 * 1024 * 1024 / SLOT_BYTES) as u64;
        if self.linear {
            while self.linear_pages.len() < (rows as usize).div_ceil(SLOTS_PER_PAGE) {
                let words = linear_page(self.linear_pages.len());
                let mut page = None;
                // SAFETY: CreateBuffer copies the full initialized page synchronously.
                unsafe {
                    device.CreateBuffer(
                        &D3D11_BUFFER_DESC {
                            ByteWidth: PAGE_BYTES,
                            Usage: D3D11_USAGE_IMMUTABLE,
                            BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
                            ..Default::default()
                        },
                        Some(&D3D11_SUBRESOURCE_DATA {
                            pSysMem: words.as_ptr().cast(),
                            ..Default::default()
                        }),
                        Some(&mut page),
                    )
                }
                .map_err(backend)?;
                self.linear_pages.push(Some(required(page)?));
            }
            self.active = true;
            return Ok(());
        }
        while self.pages.len() < count.div_ceil(SLOTS_PER_PAGE) {
            let mut page = None;
            // SAFETY: the descriptor is initialized and no initial data is read.
            unsafe {
                device.CreateBuffer(
                    &D3D11_BUFFER_DESC {
                        ByteWidth: PAGE_BYTES,
                        Usage: D3D11_USAGE_DEFAULT,
                        BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
                        ..Default::default()
                    },
                    None,
                    Some(&mut page),
                )
            }
            .map_err(backend)?;
            self.pages.push(Some(required(page)?));
        }
        let mut index = 0;
        for command in commands {
            let Some((buffer_id, argument_offset, argument_bytes)) = constant_source(command)
            else {
                continue;
            };
            let source = buffers.get(buffer_id)?;
            let (page, offset) = slot(index);
            let region = D3D11_BOX {
                left: (argument_offset + argument_bytes - 8) as u32,
                right: (argument_offset + argument_bytes) as u32,
                top: 0,
                bottom: 1,
                front: 0,
                back: 1,
            };
            // SAFETY: every source range was validated above; each destination owns a
            // distinct aligned slot. All writes precede this pass's first graphics draw.
            unsafe {
                context.CopySubresourceRegion(
                    self.pages[page].as_ref().expect("initialized constant page"),
                    0,
                    offset,
                    0,
                    0,
                    &source.native,
                    0,
                    Some(&region),
                );
            }
            index += 1;
        }
        self.active = true;
        Ok(())
    }

    pub(crate) fn is_active(&self) -> bool {
        self.active
    }

    pub(crate) fn bind(
        &self,
        context: &ID3D11DeviceContext1,
        command: &RenderCommand,
        index: usize,
    ) -> Result<()> {
        let (pages, index) = if self.linear {
            let (_, offset, _) = constant_source(command)
                .ok_or_else(|| Error::InvalidInput("linear constants require an indirect draw".into()))?;
            (&self.linear_pages, (offset / 16) as usize)
        } else {
            (&self.pages, index)
        };
        let (page, offset) = slot(index);
        let buffer = pages
            .get(page)
            .ok_or_else(|| Error::InvalidInput("indirect constants were not staged".into()))?;
        // The native ABI borrows an array of optional buffers. Pass the retained
        // slot directly, avoiding a COM AddRef/Release pair for every draw.
        let first = offset / 16;
        let count = SLOT_BYTES / 16;
        // SAFETY: the page is retained; offset and count are multiples of 16 constants,
        // and the range lies within its 64 KiB allocation. The b13 ABI is unchanged.
        unsafe {
            context.VSSetConstantBuffers1(13, 1, Some(std::ptr::from_ref(buffer)), Some(&first), Some(&count));
        }
        Ok(())
    }

    pub(crate) fn trim(&mut self, level: MemoryTrimLevel) {
        self.active = false;
        self.linear_pages.clear();
        self.linear_pages.shrink_to_fit();
        self.pages
            .truncate(usize::from(level != MemoryTrimLevel::Aggressive));
        self.pages.shrink_to_fit();
    }
}

fn linear_page(page: usize) -> Vec<u32> {
    let mut words = vec![0; PAGE_BYTES as usize / 4];
    for (index, record) in words.chunks_exact_mut(SLOT_BYTES as usize / 4).enumerate() {
        record[1] = (page * SLOTS_PER_PAGE + index) as u32;
    }
    words
}

fn slot(index: usize) -> (usize, u32) {
    (
        index / SLOTS_PER_PAGE,
        (index % SLOTS_PER_PAGE) as u32 * SLOT_BYTES,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn linear_constants_follow_argument_offsets_across_page_boundaries() {
        for row in [512, 255, 256, 0, 123457] {
            let (page, offset) = slot(row);
            let words = linear_page(page);
            let start = offset as usize / 4;
            assert_eq!(&words[start..start + 4], &[0, row as u32, 0, 0]);
        }
    }
    #[test]
    fn indexed_and_nonindexed_constants_use_distinct_native_offsets() {
        use gfx_core::*;
        let buffer = ResourceId::new(3);
        let simple = RenderCommand::DrawIndirect(DrawIndirectCommand {
            pipeline: ResourceId::new(1),
            bind_groups: bind_group_list_empty(),
            arguments: buffer,
            offset: 32,
            scissor: None,
        });
        let indexed = RenderCommand::DrawIndexedIndirect(DrawIndexedIndirectCommand {
            pipeline: ResourceId::new(1),
            bind_groups: bind_group_list_empty(),
            arguments: buffer,
            offset: 64,
            index_buffer: IndexBufferBinding {
                buffer: ResourceId::new(2),
                format: IndexFormat::Uint16,
                offset: 0,
            },
            scissor: None,
        });
        assert_eq!(constant_source(&simple), Some((buffer, 32, 16)));
        assert_eq!(constant_source(&indexed), Some((buffer, 64, 20)));
        assert_eq!(32 + 16 - 8, 40);
        assert_eq!(64 + 20 - 8, 76);
    }

    #[test]
    fn slots_are_aligned_and_cross_pages_without_overlap() {
        assert_eq!(slot(0), (0, 0));
        assert_eq!(slot(255), (0, PAGE_BYTES - SLOT_BYTES));
        assert_eq!(slot(256), (1, 0));
        assert_eq!(slot(257), (1, SLOT_BYTES));
    }

    #[test]
    #[ignore = "requires Windows D3D11 hardware; no window is created"]
    fn native_staging_reuses_pages_and_keeps_legacy_fallback() {
        use gfx_core::*;
        let mut device = crate::Dx11Device::new(&DeviceDescriptor::default()).unwrap();
        eprintln!(
            "indirect constant offset support={}",
            device.indirect_constants.supports_offsets
        );
        assert!(device.indirect_constants.supports_offsets);
        let arguments = device
            .create_buffer(&BufferDescriptor {
                label: None,
                size: 16,
                usage: BufferUsage::INDIRECT | BufferUsage::COPY_DST,
                memory_location: MemoryLocation::GpuOnly,
            })
            .unwrap();
        device.write_buffer(arguments, 0, &[0; 16]).unwrap();
        let command = RenderCommand::DrawIndirect(DrawIndirectCommand {
            pipeline: RenderPipelineId::from_parts(1, 1),
            bind_groups: bind_group_list_empty(),
            arguments,
            offset: 0,
            scissor: None,
        });
        let commands = vec![command; SLOTS_PER_PAGE + 1];
        for _ in 0..2 {
            device
                .indirect_constants
                .stage(&device.native, &device.context, &device.buffers, &commands)
                .unwrap();
            assert!(device.indirect_constants.is_active());
            assert_eq!(device.indirect_constants.pages.len(), 2);
        }
        let linear = device
            .create_buffer(&BufferDescriptor {
                label: None,
                size: 16 * (SLOTS_PER_PAGE + 1) as u64,
                usage: BufferUsage::INDIRECT
                    | BufferUsage::INDIRECT_LINEAR_INSTANCES
                    | BufferUsage::COPY_DST,
                memory_location: MemoryLocation::GpuOnly,
            })
            .unwrap();
        let mut reordered = commands[..2].to_vec();
        for (command, row) in reordered.iter_mut().zip([SLOTS_PER_PAGE, 1]) {
            let RenderCommand::DrawIndirect(draw) = command else {
                unreachable!()
            };
            draw.arguments = linear;
            draw.offset = row as u64 * 16;
            let record = [3_u32, 1, 0, row as u32].map(u32::to_le_bytes);
            device
                .write_buffer(linear, draw.offset, record.as_flattened())
                .unwrap();
        }
        let indexed = [6u32, 1, 0, 0, 2].map(u32::to_le_bytes);
        device.write_buffer(linear, 32, indexed.as_flattened()).unwrap();
        reordered.push(RenderCommand::DrawIndexedIndirect(DrawIndexedIndirectCommand {
            pipeline: ResourceId::new(1),
            bind_groups: bind_group_list_empty(),
            arguments: linear,
            offset: 32,
            index_buffer: IndexBufferBinding {
                buffer: ResourceId::new(2),
                format: IndexFormat::Uint32,
                offset: 0,
            },
            scissor: None,
        }));
        device
            .indirect_constants
            .stage(&device.native, &device.context, &device.buffers, &reordered)
            .unwrap();
        assert!(device.indirect_constants.linear);
        assert_eq!(device.indirect_constants.linear_pages.len(), 2);
        for (index, command) in reordered.iter().enumerate() {
            device
                .indirect_constants
                .bind(&device.context, command, index)
                .unwrap();
        }
        reordered.push(commands[0].clone());
        device
            .indirect_constants
            .stage(&device.native, &device.context, &device.buffers, &reordered)
            .unwrap();
        assert!(!device.indirect_constants.linear);
        device.wait_queue_idle().unwrap();
        device.destroy_buffer(linear).unwrap();
        device.indirect_constants.trim(MemoryTrimLevel::Moderate);
        assert_eq!(device.indirect_constants.pages.len(), 1);
        assert!(device.indirect_constants.linear_pages.is_empty());
        device.indirect_constants.supports_offsets = false;
        device
            .indirect_constants
            .stage(&device.native, &device.context, &device.buffers, &commands)
            .unwrap();
        assert!(!device.indirect_constants.is_active());
        device.indirect_constants.trim(MemoryTrimLevel::Aggressive);
        assert!(device.indirect_constants.pages.is_empty());
        device.destroy_buffer(arguments).unwrap();
    }
}
