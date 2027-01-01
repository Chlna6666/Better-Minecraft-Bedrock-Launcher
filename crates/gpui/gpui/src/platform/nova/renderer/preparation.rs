use super::*;

impl NovaRenderer {
    /// Prepares the shared device and BGRA renderer core on their GPU owner without a window.
    ///
    /// # Errors
    ///
    /// Returns device or pipeline initialization errors. Only successful cache entries are
    /// retained, so regular window initialization can retry an unfinished preparation.
    pub(crate) fn prepare_renderer(options: &RendererOptions) -> Result<()> {
        let result = Self::prepare_shared_core(options);
        #[cfg(target_os = "linux")]
        if result.is_err() {
            // Drop only unowned partial state; do not invalidate devices of active windows.
            discard_unused_device(options.backend, options, None);
        }
        result
    }

    fn prepare_shared_core(options: &RendererOptions) -> Result<()> {
        let started_at = Instant::now();
        let backend = shared_device(options.backend, options)?;
        let device_elapsed = started_at.elapsed();
        let mut backend = lock_backend(&backend);
        // Core pipelines use dynamic viewport/scissor; only the attachment format is keyed.
        // Window-sized textures and buffers are deliberately left to window initialization.
        let config = SurfaceConfig::new(1, 1, Format::Bgra8Unorm)?;
        let key = DeviceKey {
            backend: options.backend,
            adapter_name: options.adapter_name.clone(),
            power_preference: power_preference(options),
            pipeline_cache_dir: options.pipeline_cache_dir.clone(),
            native_display: None,
        };
        let core_started_at = Instant::now();
        match &mut *backend {
            #[cfg(all(target_os = "windows", feature = "nova-gfx-opengl"))]
            NovaBackend::OpenGl(device) => {
                shared_renderer_core(key, config.format, || {
                    create_renderer_core(
                        device,
                        config,
                        "gpui nova opengl",
                        cached_opengl_shader_binaries()?,
                    )
                })?;
            }
            #[cfg(all(target_os = "windows", feature = "nova-gfx-dx11"))]
            NovaBackend::Dx11(device) => {
                shared_renderer_core(key, config.format, || {
                    create_renderer_core(
                        device,
                        config,
                        "gpui nova dx11",
                        cached_dx11_shader_binaries()?,
                    )
                })?;
            }
            #[cfg(all(target_os = "windows", feature = "nova-gfx-dx12"))]
            NovaBackend::Dx12(device) => {
                shared_renderer_core(key, config.format, || {
                    create_renderer_core(
                        device,
                        config,
                        "gpui nova dx12",
                        cached_dx12_shader_binaries()?,
                    )
                })?;
            }
            #[cfg(feature = "nova-gfx-vulkan")]
            NovaBackend::Vulkan(device) => {
                shared_renderer_core(key, config.format, || {
                    create_renderer_core(
                        device,
                        config,
                        "gpui nova vulkan",
                        cached_vulkan_shader_binaries()?,
                    )
                })?;
            }
            #[allow(unreachable_patterns)]
            _ => anyhow::bail!("{} cannot prepare a window-independent renderer", options.backend),
        }
        log::info!(
            "GPUI renderer preparation: backend={} total_ms={} device_ms={} core_ms={}",
            options.backend,
            started_at.elapsed().as_millis(),
            device_elapsed.as_millis(),
            core_started_at.elapsed().as_millis(),
        );
        Ok(())
    }
}
