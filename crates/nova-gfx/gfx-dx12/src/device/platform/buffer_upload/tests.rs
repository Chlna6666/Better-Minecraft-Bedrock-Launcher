use super::*;
use gfx_core::BufferWriteDescriptor;

#[test]
#[ignore = "requires D3D12 hardware with a COPY queue"]
fn fresh_storage_and_resident_patches_join_before_readback() {
    let mut device = Dx12Device::new(&gfx_core::DeviceDescriptor::default()).unwrap();
    let resident = buffer(&mut device, MemoryLocation::GpuOnly);
    let desc = BufferDescriptor {
        label: None,
        size: 65536,
        usage: BufferUsage::STORAGE | BufferUsage::COPY_DST,
        memory_location: MemoryLocation::GpuOnly,
    };
    let input = device.create_buffer(&desc).unwrap();
    let transfer = device.async_transfer.as_ref().unwrap().next_fence_value;
    let bytes = vec![5; 32768];
    device.upload_buffer_batch([
        write(input, 0, &bytes), write(resident, 0, &[9; 16]), write(input, 32768, &bytes),
    ]).unwrap();
    // Idle mixed writes stay on one DIRECT list.
    assert_eq!(device.async_transfer.as_ref().unwrap().next_fence_value, transfer);
    assert_eq!(read(&mut device, input), [5; 16]);
    assert_eq!(read(&mut device, resident), [9; 16]);
    // A fresh single-resource batch still runs on COPY. Retire it and
    // exercise the same path again with different data and a DIRECT patch.
    for step in 1..=2 {
        let input = device.create_buffer(&desc).unwrap();
        let value = step as u8;
        device.upload_buffer_batch([write(input, 0, &vec![value; 65536])]).unwrap();
        device.upload_buffer_batch([write(input, 8, &[7; 8])]).unwrap();
        assert_eq!(device.async_transfer.as_ref().unwrap().next_fence_value, transfer + step);
        assert_eq!(read(&mut device, input), [[value; 8], [7; 8]].concat());
        device.poll_cleanup();
        assert!(device.free_upload_copy.is_some());
    }
}

#[test]
#[ignore = "requires D3D12 hardware with a COPY queue"]
fn fresh_array_batch_joins_once_and_resident_patches_stay_ordered() {
    let mut device = Dx12Device::new(&gfx_core::DeviceDescriptor::default()).unwrap();
    let extent = gfx_core::Extent2d::new(2, 2).unwrap();
    let texture = device.create_texture(&TextureDescriptor {
        label: None,
        size: extent,
        mip_level_count: 1,
        format: gfx_core::Format::Rgba8Unorm,
        usage: TextureUsage::SAMPLED | TextureUsage::COPY_DST,
        memory_location: MemoryLocation::GpuOnly,
        dimension: TextureDimension::D2Array { layers: 2 },
        sample_count: 1,
    }).unwrap();
    let upload = |layer| gfx_core::TextureArrayLayerWriteDescriptor {
        texture,
        upload: gfx_core::TextureArrayLayerUpload {
            layer,
            mip_level: 0,
            origin: gfx_core::Origin2d { x: 0, y: 0 },
            extent,
            layout: gfx_core::TextureDataLayout::new(0, 8, 2).unwrap(),
        },
    };
    let transfer = device.async_transfer.as_ref().unwrap().next_fence_value;
    let primary = device.next_fence_value;
    device.write_texture_array_batch(&[(upload(0), &[1; 16]), (upload(1), &[2; 16])]).unwrap();
    assert_eq!(device.next_fence_value, primary + 1);
    assert_eq!(device.async_transfer.as_ref().unwrap().next_fence_value, transfer + 1);
    // A subsequent patch to the same SRV cannot race the initial COPY.
    device.write_texture_array_layer(upload(1), &[3; 16]).unwrap();
    assert_eq!(device.async_transfer.as_ref().unwrap().next_fence_value, transfer + 1);
    assert_eq!(device.next_fence_value, primary + 2);
    gfx_core::SubmissionDevice::wait_queue_idle(&mut device).unwrap();
    device.poll_cleanup();
    assert_eq!(device.textures.get(texture).unwrap().state, D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE);
}

#[test]
#[ignore = "requires D3D12 hardware; verifies upload reuse and explicit memory trimming"]
fn native_buffer_upload_reuses_completed_pages_and_commands() {
    let mut device = Dx12Device::new(&gfx_core::DeviceDescriptor::default()).unwrap();
    let target = buffer(&mut device, MemoryLocation::GpuOnly);
    ResourceDevice::write_buffer_batch(&mut device, [write(target, 0, &[1; 16])]).unwrap();
    gfx_core::SubmissionDevice::wait_queue_idle(&mut device).unwrap();
    device.poll_cleanup();
    assert_eq!(
        device.resource_stats().upload_capacity_bytes,
        D3D12_DEFAULT_RESOURCE_PLACEMENT_ALIGNMENT as u64
    );
    let page = windows::core::Interface::as_raw(&device.upload_pages[0].as_ref().unwrap().resource);
    let command = windows::core::Interface::as_raw(
        &device
            .upload_command_pool
            .iter()
            .find(|command| command.timestamps.is_none())
            .unwrap()
            .graphics_command_list,
    );
    for value in 2..8 {
        ResourceDevice::write_buffer_batch(&mut device, [write(target, 0, &[value; 16])]).unwrap();
        gfx_core::SubmissionDevice::wait_queue_idle(&mut device).unwrap();
        device.poll_cleanup();
        assert_eq!(
            windows::core::Interface::as_raw(&device.upload_pages[0].as_ref().unwrap().resource),
            page
        );
        assert!(
            device
                .upload_command_pool
                .iter()
                .any(
                    |entry| windows::core::Interface::as_raw(&entry.graphics_command_list)
                        == command
                )
        );
    }
    assert_eq!(read(&mut device, target), [7; 16]);
    device
        .trim_memory(gfx_core::MemoryTrimLevel::Aggressive)
        .unwrap();
    assert_eq!(device.upload_ring.stats().reserved_bytes, 0);
    assert!(device.upload_command_pool.is_empty());
}

#[test]
#[ignore = "requires D3D12 hardware; checks persistent CPU upload mapping and handle reuse"]
fn native_cpu_writes_share_one_mapping_until_retirement() {
    let mut device = Dx12Device::new(&gfx_core::DeviceDescriptor::default()).unwrap();
    let id = buffer(&mut device, MemoryLocation::CpuToGpu);
    assert!(device.buffers.get(id).unwrap().upload.is_none());
    device.write_buffer(id, 0, &[1; 16]).unwrap();
    let address = device.buffers.get(id).unwrap().upload.as_ref().unwrap().mapped;
    ResourceDevice::write_buffer_batch(&mut device, [write(id, 4, &[2; 8]), write(id, 8, &[3; 4])]).unwrap();
    assert_eq!(device.buffers.get(id).unwrap().upload.as_ref().unwrap().mapped, address);
    assert!(device.write_buffer(id, 15, &[4; 2]).is_err());
    assert_eq!(read(&mut device, id), [1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 1, 1, 1, 1]);
    device.destroy_buffer(id).unwrap();
    let next = buffer(&mut device, MemoryLocation::CpuToGpu);
    assert!(device.buffers.get(next).unwrap().upload.is_none());
    assert!(device.write_buffer(id, 0, &[9]).is_err());
    device.write_buffer(next, 0, &[7; 16]).unwrap();
    assert_eq!(read(&mut device, next), [7; 16]);
    device.destroy_buffer(next).unwrap();
}

#[test]
fn native_batch_preserves_overlap_and_signals_once() {
    let mut device = match Dx12Device::new(&gfx_core::DeviceDescriptor::default()) {
        Ok(device) => device,
        Err(Error::Unavailable(reason)) => {
            eprintln!("NOVA_GFX_SKIP=dx12 unavailable: {reason}");
            return;
        }
        Err(error) => panic!("DX12 initialization failed: {error}"),
    };
    let first = buffer(&mut device, MemoryLocation::GpuOnly);
    let second = buffer(&mut device, MemoryLocation::GpuOnly);
    let before = device.next_fence_value;
    let stats = ResourceDevice::write_buffer_batch(
        &mut device,
        [
            write(first, 0, &[1; 16]),
            write(second, 0, &[4; 16]),
            write(first, 4, &[2; 8]),
            write(first, 8, &[3; 4]),
        ],
    )
    .expect("native batch");
    assert_eq!(
        device.next_fence_value,
        before + 1,
        "one signal for the complete batch"
    );
    assert_eq!(
        stats,
        BufferUploadStats {
            calls: 4,
            bytes: 44
        }
    );
    assert_eq!(
        read(&mut device, first),
        [1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 1, 1, 1, 1]
    );
    assert_eq!(read(&mut device, second), [4; 16]);
    let before = device.next_fence_value;
    assert!(ResourceDevice::write_buffer_batch(&mut device, [write(first, 15, &[9; 2])]).is_err());
    assert_eq!(device.next_fence_value, before);
    assert_eq!(
        ResourceDevice::write_buffer_batch(&mut device, []).expect("empty batch"),
        BufferUploadStats::default()
    );
}

#[test]
#[ignore = "requires D3D12 hardware; verifies that a recycled empty encoder cannot replay a copy"]
fn retired_direct_encoder_is_empty_on_public_acquisition() {
    let mut device = Dx12Device::new(&gfx_core::DeviceDescriptor::default()).unwrap();
    let source = buffer(&mut device, MemoryLocation::CpuToGpu);
    let target = buffer(&mut device, MemoryLocation::GpuToCpu);
    let src = device.buffers.get(source).unwrap().resource.clone().unwrap();
    let dst = device.buffers.get(target).unwrap().resource.clone().unwrap();
    for (value, empty, expected) in [(1, false, 1), (2, true, 1), (3, false, 3)] {
        ResourceDevice::write_buffer_batch(&mut device, [write(source, 0, &[value; 16])]).unwrap();
        let encoder = if empty {
            device.create_command_encoder(&CommandEncoderDescriptor { label: None }).unwrap()
        } else {
            let id = device.acquire_direct_encoder(false).unwrap();
            device.begin_texture_command_encoder(id, None).unwrap();
            let encoder = device.command_encoders.get(id).unwrap();
            let list = encoder.command_list.as_ref().unwrap();
            // SAFETY: Both allocations contain 16 bytes and stay alive through the fence.
            unsafe { list.CopyBufferRegion(&dst, 0, &src, 0, 16) };
            device.finish_texture_command_encoder(id).unwrap();
            id
        };
        let submission = device.submit_deferred(encoder).unwrap();
        device.wait_submission(submission).unwrap();
        device.poll_cleanup();
        assert_eq!(device.free_command_encoders.len(), 1);
        assert_eq!(read_bytes(&dst), [expected; 16]);
    }
    device.destroy_buffer(source).unwrap();
    device.destroy_buffer(target).unwrap();
}

fn write(buffer: BufferId, offset: u64, data: &[u8]) -> BufferWrite<'_> {
    BufferWrite {
        descriptor: BufferWriteDescriptor { buffer, offset },
        data,
    }
}

fn buffer(device: &mut Dx12Device, memory_location: MemoryLocation) -> BufferId {
    device
        .create_buffer(&BufferDescriptor {
            label: Some("buffer batch fixture".into()),
            size: 16,
            usage: BufferUsage::COPY_SRC | BufferUsage::COPY_DST,
            memory_location,
        })
        .expect("fixture buffer")
}

fn read(device: &mut Dx12Device, id: BufferId) -> Vec<u8> {
    let readback = buffer(device, MemoryLocation::GpuToCpu);
    let source = device
        .buffers
        .get(id)
        .expect("source")
        .resource
        .clone()
        .expect("source native");
    let target = device
        .buffers
        .get(readback)
        .expect("readback")
        .resource
        .clone()
        .expect("readback native");
    device
        .copy_buffer_region(BufferRegionCopy {
            source: &source,
            source_state: D3D12_RESOURCE_STATE_GENERIC_READ,
            source_offset: 0,
            destination: &target,
            destination_state: D3D12_RESOURCE_STATE_COPY_DEST,
            destination_final_state: D3D12_RESOURCE_STATE_COPY_DEST,
            destination_offset: 0,
            len: 16,
        })
        .expect("readback copy");
    let bytes = read_bytes(&target);
    device.destroy_buffer(readback).expect("release readback");
    bytes
}

fn read_bytes(target: &ID3D12Resource) -> Vec<u8> {
    let mut pointer = ptr::null_mut();
    // SAFETY: The readback copy completed, and the range covers this sixteen-byte buffer.
    unsafe {
        target.Map(
            0,
            Some(&D3D12_RANGE { Begin: 0, End: 16 }),
            Some(&raw mut pointer),
        )
    }
    .expect("readback map");
    // SAFETY: The mapped allocation contains the sixteen copied bytes.
    let bytes = unsafe { std::slice::from_raw_parts(pointer.cast::<u8>(), 16) }.to_vec();
    // SAFETY: Balance the successful Map without declaring CPU writes.
    unsafe { target.Unmap(0, Some(&D3D12_RANGE { Begin: 0, End: 0 })) };
    bytes
}
