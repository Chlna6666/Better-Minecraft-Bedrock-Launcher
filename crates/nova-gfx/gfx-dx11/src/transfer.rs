use crate::device::{Dx11Device, backend, required};
use gfx_core::*;
use windows::Win32::Graphics::Direct3D11::*;
use windows::core::Interface as _;

impl Dx11Device {
    pub(crate) fn readback(&mut self, id: TextureId) -> Result<TextureReadback> {
        let texture = self.textures.get(id)?;
        if !texture.desc.usage.contains(TextureUsage::COPY_SRC) {
            return Err(Error::InvalidInput("readback requires COPY_SRC".into()));
        }
        let mut staging = None;
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        // COPY_SRC is only exposed for 2D images; a volume never reaches
        // this cast. Keep the owned native resource generic for D2 and D3.
        let source: ID3D11Texture2D = texture.native.cast().map_err(backend)?;
        unsafe {
            source.GetDesc(&mut desc);
        }
        desc.MipLevels = 1;
        desc.BindFlags = 0;
        desc.MiscFlags = 0;
        desc.Usage = D3D11_USAGE_STAGING;
        desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
        // SAFETY: staging descriptor has no bind flags and permits CPU readback.
        unsafe { self.native.CreateTexture2D(&desc, None, Some(&mut staging)) }.map_err(backend)?;
        let staging = required(staging)?;
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        // SAFETY: both textures belong to the immediate context; Map waits for copy completion.
        unsafe {
            self.context
                .CopySubresourceRegion(&staging, 0, 0, 0, 0, &texture.native, 0, None);
            self.context
                .Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
        }
        .map_err(backend)?;
        let row_bytes = texture.desc.size.width() * texture.desc.format.bytes_per_pixel();
        let row = row_bytes as usize;
        let height = texture.desc.size.height() as usize;
        let pitch = mapped.RowPitch as usize;
        let source = mapped.pData.cast::<u8>();
        let bytes = if pitch == row {
            // SAFETY: tightly packed mapped rows are contiguous and initialized.
            unsafe { std::slice::from_raw_parts(source, row * height) }.to_vec()
        } else {
            let mut bytes = Vec::with_capacity(row * height);
            for index in 0..height {
                // SAFETY: each mapped row covers its pixel bytes; never copy padding.
                let pixels = unsafe { std::slice::from_raw_parts(source.add(index * pitch), row) };
                bytes.extend_from_slice(pixels);
            }
            bytes
        };
        // SAFETY: successful Map above is paired with exactly one Unmap.
        unsafe {
            self.context.Unmap(&staging, 0);
        }
        Ok(TextureReadback {
            format: texture.desc.format,
            size: texture.desc.size,
            bytes_per_row: row_bytes,
            bytes,
        })
    }
}
