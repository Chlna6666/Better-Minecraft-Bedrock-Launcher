use super::*;
use crate::ExtensionDevice;
use gfx_core::SurfaceDevice as _;

pub(super) enum NovaBackend {
    #[cfg(all(
        feature = "nova-gfx-opengl",
        any(target_os = "windows", target_os = "linux", target_os = "android")
    ))]
    OpenGl(OpenGlDevice),
    #[cfg(all(feature = "nova-gfx-dx11", target_os = "windows"))]
    Dx11(Dx11Device),
    #[cfg(all(feature = "nova-gfx-dx12", target_os = "windows"))]
    Dx12(Dx12Device),
    #[cfg(all(feature = "nova-gfx-metal", target_os = "macos"))]
    Metal(MetalDevice),
    #[cfg(all(
        feature = "nova-gfx-vulkan",
        any(target_os = "windows", target_os = "linux", target_os = "freebsd", target_os = "android")
    ))]
    Vulkan(VulkanDevice),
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
    Unavailable,
}

/// Backend facts a renderer keeps once it no longer owns the device.
///
/// A renderer reports these in logs and GPU specs long after creation, so they are captured
/// up front instead of being re-derived from a device it may no longer hold.
#[derive(Clone, Debug)]
pub(super) struct NovaBackendInfo {
    label: &'static str,
    adapter_name: String,
    kind: Option<gfx_core::BackendKind>,
}

impl NovaBackendInfo {
    /// Returns the backend label used in logs, such as `nova-dx12`.
    pub(super) fn label(&self) -> &'static str {
        self.label
    }

    /// Returns the adapter name the device reported when it was created.
    pub(super) fn adapter_name(&self) -> &str {
        &self.adapter_name
    }

    /// Returns the `gfx-core` backend kind.
    ///
    /// # Errors
    ///
    /// Returns an error when this build has no usable nova-gfx backend.
    pub(super) fn kind(&self) -> Result<gfx_core::BackendKind> {
        self.kind
            .ok_or_else(|| anyhow::anyhow!("nova-gfx backend is unavailable"))
    }
}

impl NovaBackend {
    /// Waits for proven queue completion before allowing extension suballocation reuse.
    pub(super) fn wait_extension_gpu_completion(&mut self) -> Result<bool> {
        match self {
            #[cfg(all(feature = "nova-gfx-dx11", target_os = "windows"))]
            Self::Dx11(device) => {
                gfx_core::SubmissionDevice::wait_queue_idle(device)?;
                Ok(true)
            }
            #[cfg(all(feature = "nova-gfx-dx12", target_os = "windows"))]
            Self::Dx12(device) => {
                gfx_core::SubmissionDevice::wait_queue_idle(device)?;
                Ok(true)
            }
            #[cfg(all(
                feature = "nova-gfx-vulkan",
                any(target_os = "windows", target_os = "linux", target_os = "freebsd", target_os = "android")
            ))]
            Self::Vulkan(device) => {
                gfx_core::SubmissionDevice::wait_queue_idle(device)?;
                Ok(true)
            }
            #[allow(unreachable_patterns)]
            _ => Ok(false),
        }
    }
    /// Captures the metadata a renderer needs without borrowing the device again.
    pub(super) fn info(&self) -> NovaBackendInfo {
        NovaBackendInfo {
            label: self.label(),
            adapter_name: self.adapter_name().to_string(),
            kind: self.extension_backend_kind().ok(),
        }
    }

    pub(super) fn extension_backend_kind(&self) -> Result<gfx_core::BackendKind> {
        match self {
            #[cfg(all(
                feature = "nova-gfx-opengl",
                any(target_os = "windows", target_os = "linux", target_os = "android")
            ))]
            Self::OpenGl(_) => Ok(gfx_core::BackendKind::OpenGl),
            #[cfg(all(feature = "nova-gfx-dx11", target_os = "windows"))]
            Self::Dx11(_) => Ok(gfx_core::BackendKind::Dx11),
            #[cfg(all(feature = "nova-gfx-dx12", target_os = "windows"))]
            Self::Dx12(_) => Ok(gfx_core::BackendKind::Dx12),
            #[cfg(all(feature = "nova-gfx-metal", target_os = "macos"))]
            Self::Metal(_) => Ok(gfx_core::BackendKind::Metal),
            #[cfg(all(
                feature = "nova-gfx-vulkan",
                any(target_os = "windows", target_os = "linux", target_os = "freebsd", target_os = "android")
            ))]
            Self::Vulkan(_) => Ok(gfx_core::BackendKind::Vulkan),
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
            Self::Unavailable => anyhow::bail!("nova-gfx backend is unavailable"),
        }
    }

    pub(super) fn with_extension_device<T>(
        &mut self,
        callback: impl FnOnce(&mut dyn ExtensionDevice) -> Result<T>,
    ) -> Result<T> {
        match self {
            #[cfg(all(
                feature = "nova-gfx-opengl",
                any(target_os = "windows", target_os = "linux", target_os = "android")
            ))]
            Self::OpenGl(device) => callback(device),
            #[cfg(all(feature = "nova-gfx-dx11", target_os = "windows"))]
            Self::Dx11(device) => callback(device),
            #[cfg(all(feature = "nova-gfx-dx12", target_os = "windows"))]
            Self::Dx12(device) => callback(device),
            #[cfg(all(feature = "nova-gfx-metal", target_os = "macos"))]
            Self::Metal(device) => callback(device),
            #[cfg(all(
                feature = "nova-gfx-vulkan",
                any(target_os = "windows", target_os = "linux", target_os = "freebsd", target_os = "android")
            ))]
            Self::Vulkan(device) => callback(device),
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
            Self::Unavailable => anyhow::bail!("nova-gfx backend is unavailable"),
        }
    }

    pub(super) fn adapter_name(&self) -> &str {
        match self {
            #[cfg(all(
                feature = "nova-gfx-opengl",
                any(target_os = "windows", target_os = "linux", target_os = "android")
            ))]
            Self::OpenGl(device) => gfx_core::Backend::adapter_name(device),
            #[cfg(all(feature = "nova-gfx-dx11", target_os = "windows"))]
            Self::Dx11(device) => gfx_core::Backend::adapter_name(device),
            #[cfg(all(feature = "nova-gfx-dx12", target_os = "windows"))]
            Self::Dx12(device) => gfx_core::Backend::adapter_name(device),
            #[cfg(all(feature = "nova-gfx-metal", target_os = "macos"))]
            Self::Metal(_) => "nova-gfx Metal",
            #[cfg(all(
                feature = "nova-gfx-vulkan",
                any(target_os = "windows", target_os = "linux", target_os = "freebsd", target_os = "android")
            ))]
            Self::Vulkan(device) => gfx_core::Backend::adapter_name(device),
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
            Self::Unavailable => "nova-gfx unavailable",
        }
    }

    /// Acquire a drawable on backends that support an explicit early reservation.
    /// Other backends keep their existing readiness/Present contract.
    pub(super) fn reserve_present_frame(&mut self, _swapchain: SwapchainId) -> Result<bool> {
        match self {
            #[cfg(all(
                feature = "nova-gfx-vulkan",
                any(target_os = "windows", target_os = "linux", target_os = "freebsd", target_os = "android")
            ))]
            Self::Vulkan(device) => match device.reserve_present_frame(_swapchain) {
                Ok(ready) => Ok(ready),
                Err(gfx_core::Error::SurfaceOutdated) => Ok(false),
                Err(error) => Err(error.into()),
            },
            #[cfg(all(feature = "nova-gfx-metal", target_os = "macos"))]
            Self::Metal(device) => Ok(device.reserve_present_frame(_swapchain)?),
            #[allow(unreachable_patterns)]
            _ => Ok(true),
        }
    }

    /// Returns whether the current swapchain can accept a presentation without blocking GPUI.
    pub(super) fn check_present_readiness(&mut self, swapchain: SwapchainId) -> Result<bool> {
        match self {
            #[cfg(all(
                feature = "nova-gfx-opengl",
                any(target_os = "windows", target_os = "linux", target_os = "android")
            ))]
            Self::OpenGl(device) => Ok(gfx_core::PresentationDevice::poll_present_readiness(
                device, swapchain,
            )?),
            #[cfg(all(feature = "nova-gfx-dx11", target_os = "windows"))]
            Self::Dx11(device) => Ok(gfx_core::PresentationDevice::poll_present_readiness(
                device, swapchain,
            )?),
            #[cfg(all(feature = "nova-gfx-dx12", target_os = "windows"))]
            Self::Dx12(device) => Ok(gfx_core::PresentationDevice::poll_present_readiness(
                device, swapchain,
            )?),
            #[cfg(all(feature = "nova-gfx-metal", target_os = "macos"))]
            Self::Metal(device) => Ok(gfx_core::PresentationDevice::poll_present_readiness(
                device, swapchain,
            )?),
            #[cfg(all(
                feature = "nova-gfx-vulkan",
                any(target_os = "windows", target_os = "linux", target_os = "freebsd", target_os = "android")
            ))]
            Self::Vulkan(device) => Ok(gfx_core::PresentationDevice::poll_present_readiness(
                device, swapchain,
            )?),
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
            Self::Unavailable => Ok(true),
        }
    }

    /// Releases a stalled native present-readiness wait for one retry.
    pub(super) fn reset_present_readiness(&mut self, swapchain: SwapchainId) -> Result<bool> {
        match self {
            #[cfg(all(
                feature = "nova-gfx-opengl",
                any(target_os = "windows", target_os = "linux", target_os = "android")
            ))]
            Self::OpenGl(device) => Ok(gfx_core::PresentationDevice::reset_present_readiness(
                device, swapchain,
            )?),
            #[cfg(all(feature = "nova-gfx-dx11", target_os = "windows"))]
            Self::Dx11(device) => Ok(gfx_core::PresentationDevice::reset_present_readiness(
                device, swapchain,
            )?),
            #[cfg(all(feature = "nova-gfx-dx12", target_os = "windows"))]
            Self::Dx12(device) => Ok(gfx_core::PresentationDevice::reset_present_readiness(
                device, swapchain,
            )?),
            #[cfg(all(feature = "nova-gfx-metal", target_os = "macos"))]
            Self::Metal(device) => Ok(gfx_core::PresentationDevice::reset_present_readiness(
                device, swapchain,
            )?),
            #[cfg(all(
                feature = "nova-gfx-vulkan",
                any(target_os = "windows", target_os = "linux", target_os = "freebsd", target_os = "android")
            ))]
            Self::Vulkan(device) => Ok(gfx_core::PresentationDevice::reset_present_readiness(
                device, swapchain,
            )?),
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
            Self::Unavailable => Ok(false),
        }
    }

    pub(super) fn request_frame_ready(
        &mut self,
        _swapchain: SwapchainId,
        callback: Box<dyn FnOnce() + Send + 'static>,
    ) -> Result<bool> {
        match self {
            #[cfg(all(
                feature = "nova-gfx-opengl",
                any(target_os = "windows", target_os = "linux", target_os = "android")
            ))]
            Self::OpenGl(device) => Ok(device.request_frame_ready(_swapchain, callback)?),
            #[cfg(all(feature = "nova-gfx-dx11", target_os = "windows"))]
            Self::Dx11(device) => Ok(device.request_frame_ready(_swapchain, callback)?),
            #[cfg(all(feature = "nova-gfx-dx12", target_os = "windows"))]
            Self::Dx12(device) => Ok(device.request_frame_ready(_swapchain, callback)?),
            #[cfg(all(feature = "nova-gfx-metal", target_os = "macos"))]
            Self::Metal(device) => Ok(device.request_frame_ready(_swapchain, callback)?),
            #[cfg(all(
                feature = "nova-gfx-vulkan",
                any(target_os = "windows", target_os = "linux", target_os = "freebsd", target_os = "android")
            ))]
            Self::Vulkan(device) => Ok(device.request_frame_ready(_swapchain, callback)?),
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
            Self::Unavailable => {
                drop(callback);
                Ok(false)
            }
        }
    }

    pub(super) fn set_frame_latency_limit(
        &mut self,
        _swapchain: SwapchainId,
        _limit: u32,
    ) -> Result<Option<u32>> {
        match self {
            #[cfg(all(
                feature = "nova-gfx-opengl",
                any(target_os = "windows", target_os = "linux", target_os = "android")
            ))]
            Self::OpenGl(device) => Ok(device.set_frame_latency_limit(_swapchain, _limit)?),
            #[cfg(all(feature = "nova-gfx-dx11", target_os = "windows"))]
            Self::Dx11(device) => Ok(device.set_frame_latency_limit(_swapchain, _limit)?),
            #[cfg(all(feature = "nova-gfx-dx12", target_os = "windows"))]
            Self::Dx12(device) => Ok(device.set_frame_latency_limit(_swapchain, _limit)?),
            #[cfg(all(
                feature = "nova-gfx-vulkan",
                any(target_os = "windows", target_os = "linux", target_os = "freebsd", target_os = "android")
            ))]
            Self::Vulkan(device) => Ok(device.set_frame_latency_limit(_swapchain, _limit)?),
            #[allow(unreachable_patterns)]
            _ => Ok(None),
        }
    }

    pub(super) fn presentation_feedback(
        &self,
        _swapchain: SwapchainId,
    ) -> Option<gfx_core::PresentationFeedback> {
        match self {
            #[cfg(all(feature = "nova-gfx-dx11", target_os = "windows"))]
            Self::Dx11(device) => device.presentation_feedback(_swapchain),
            #[cfg(all(feature = "nova-gfx-dx12", target_os = "windows"))]
            Self::Dx12(device) => device.presentation_feedback(_swapchain),
            #[cfg(all(
                feature = "nova-gfx-vulkan",
                any(target_os = "windows", target_os = "linux", target_os = "freebsd", target_os = "android")
            ))]
            Self::Vulkan(device) => gfx_core::PresentationDevice::presentation_feedback(device, _swapchain),
            #[allow(unreachable_patterns)]
            _ => None,
        }
    }

    pub(super) fn surface_capabilities(
        &self,
        swapchain: SwapchainId,
    ) -> gfx_core::SurfaceCapabilities {
        match self {
            #[cfg(all(
                feature = "nova-gfx-opengl",
                any(target_os = "windows", target_os = "linux", target_os = "android")
            ))]
            Self::OpenGl(device) => device.surface_capabilities(swapchain),
            #[cfg(all(feature = "nova-gfx-dx11", target_os = "windows"))]
            Self::Dx11(device) => device.surface_capabilities(swapchain),
            #[cfg(all(feature = "nova-gfx-dx12", target_os = "windows"))]
            Self::Dx12(device) => device.surface_capabilities(swapchain),
            #[cfg(all(feature = "nova-gfx-metal", target_os = "macos"))]
            Self::Metal(device) => device.surface_capabilities(swapchain),
            #[cfg(all(
                feature = "nova-gfx-vulkan",
                any(target_os = "windows", target_os = "linux", target_os = "freebsd", target_os = "android")
            ))]
            Self::Vulkan(device) => device.surface_capabilities(swapchain),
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
            Self::Unavailable => gfx_core::SurfaceCapabilities::default(),
        }
    }

    pub(super) fn set_swapchain_source_extent(
        &mut self,
        swapchain: SwapchainId,
        extent: gfx_core::Extent2d,
    ) -> Result<()> {
        match self {
            #[cfg(all(
                feature = "nova-gfx-opengl",
                any(target_os = "windows", target_os = "linux", target_os = "android")
            ))]
            Self::OpenGl(device) => Ok(device.set_swapchain_source_extent(swapchain, extent)?),
            #[cfg(all(feature = "nova-gfx-dx11", target_os = "windows"))]
            Self::Dx11(device) => Ok(device.set_swapchain_source_extent(swapchain, extent)?),
            #[cfg(all(feature = "nova-gfx-dx12", target_os = "windows"))]
            Self::Dx12(device) => Ok(device.set_swapchain_source_extent(swapchain, extent)?),
            #[cfg(all(
                feature = "nova-gfx-vulkan",
                any(target_os = "windows", target_os = "linux", target_os = "freebsd", target_os = "android")
            ))]
            Self::Vulkan(device) => Ok(device.set_swapchain_source_extent(swapchain, extent)?),
            #[cfg(all(feature = "nova-gfx-metal", target_os = "macos"))]
            Self::Metal(device) => Ok(device.set_swapchain_source_extent(swapchain, extent)?),
            #[allow(unreachable_patterns)]
            _ => {
                let _ = (swapchain, extent);
                Ok(())
            }
        }
    }

    /// Presents the retained scene target over a native client area that grew ahead
    /// of the matching Scene. Backends without a retained-frame path return
    /// `Unavailable`, which the caller treats as "the compositor already covers it".
    pub(super) fn present_previous_frame(
        &mut self,
        swapchain: SwapchainId,
        target: gfx_core::Extent2d,
    ) -> Result<()> {
        match self {
            #[cfg(all(
                feature = "nova-gfx-opengl",
                any(target_os = "windows", target_os = "linux", target_os = "android")
            ))]
            Self::OpenGl(device) => Ok(gfx_core::PresentationDevice::present_previous_frame(
                device, swapchain, target,
            )?),
            #[cfg(all(feature = "nova-gfx-dx11", target_os = "windows"))]
            Self::Dx11(device) => Ok(gfx_core::PresentationDevice::present_previous_frame(
                device, swapchain, target,
            )?),
            #[cfg(all(feature = "nova-gfx-dx12", target_os = "windows"))]
            Self::Dx12(device) => Ok(gfx_core::PresentationDevice::present_previous_frame(
                device, swapchain, target,
            )?),
            #[cfg(all(feature = "nova-gfx-metal", target_os = "macos"))]
            Self::Metal(device) => Ok(gfx_core::PresentationDevice::present_previous_frame(
                device, swapchain, target,
            )?),
            #[cfg(all(
                feature = "nova-gfx-vulkan",
                any(target_os = "windows", target_os = "linux", target_os = "freebsd", target_os = "android")
            ))]
            Self::Vulkan(device) => Ok(gfx_core::PresentationDevice::present_previous_frame(
                device, swapchain, target,
            )?),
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
            Self::Unavailable => {
                let _ = (swapchain, target);
                Err(gfx_core::Error::Unavailable(
                    "retained-frame presentation is not supported by this backend".into(),
                )
                .into())
            }
        }
    }

    pub(super) fn label(&self) -> &'static str {
        match self {
            #[cfg(all(
                feature = "nova-gfx-opengl",
                any(target_os = "windows", target_os = "linux", target_os = "android")
            ))]
            Self::OpenGl(_) => "nova-opengl",
            #[cfg(all(feature = "nova-gfx-dx11", target_os = "windows"))]
            Self::Dx11(_) => "nova-dx11",
            #[cfg(all(feature = "nova-gfx-dx12", target_os = "windows"))]
            Self::Dx12(_) => "nova-dx12",
            #[cfg(all(feature = "nova-gfx-metal", target_os = "macos"))]
            Self::Metal(_) => "nova-metal",
            #[cfg(all(
                feature = "nova-gfx-vulkan",
                any(target_os = "windows", target_os = "linux", target_os = "freebsd", target_os = "android")
            ))]
            Self::Vulkan(_) => "nova-vulkan",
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
            Self::Unavailable => "nova-unavailable",
        }
    }

    pub(super) fn async_capabilities(&self) -> AsyncCapabilities {
        match self {
            #[cfg(all(
                feature = "nova-gfx-opengl",
                any(target_os = "windows", target_os = "linux", target_os = "android")
            ))]
            Self::OpenGl(device) => device.async_capabilities(),
            #[cfg(all(feature = "nova-gfx-dx11", target_os = "windows"))]
            Self::Dx11(device) => device.async_capabilities(),
            #[cfg(all(feature = "nova-gfx-dx12", target_os = "windows"))]
            Self::Dx12(device) => device.async_capabilities(),
            #[cfg(all(feature = "nova-gfx-metal", target_os = "macos"))]
            Self::Metal(device) => device.async_capabilities(),
            #[cfg(all(
                feature = "nova-gfx-vulkan",
                any(target_os = "windows", target_os = "linux", target_os = "freebsd", target_os = "android")
            ))]
            Self::Vulkan(device) => device.async_capabilities(),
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
            Self::Unavailable => AsyncCapabilities::default(),
        }
    }

    pub(super) fn poll_submission(&mut self, submission: SubmissionId) -> Result<SubmissionStatus> {
        match self {
            #[cfg(all(
                feature = "nova-gfx-opengl",
                any(target_os = "windows", target_os = "linux", target_os = "android")
            ))]
            Self::OpenGl(device) => Ok(device.poll_submission(submission)?),
            #[cfg(all(feature = "nova-gfx-dx11", target_os = "windows"))]
            Self::Dx11(device) => Ok(device.poll_submission(submission)?),
            #[cfg(all(feature = "nova-gfx-dx12", target_os = "windows"))]
            Self::Dx12(device) => Ok(device.poll_submission(submission)?),
            #[cfg(all(feature = "nova-gfx-metal", target_os = "macos"))]
            Self::Metal(device) => Ok(device.poll_submission(submission)?),
            #[cfg(all(
                feature = "nova-gfx-vulkan",
                any(target_os = "windows", target_os = "linux", target_os = "freebsd", target_os = "android")
            ))]
            Self::Vulkan(device) => Ok(device.poll_submission(submission)?),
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
            Self::Unavailable => Ok(SubmissionStatus::Complete),
        }
    }

    pub(super) fn request_submission_ready(
        &mut self,
        _submission: SubmissionId,
        _callback: Box<dyn FnOnce() + Send + 'static>,
    ) -> Result<bool> {
        match self {
            #[cfg(all(feature = "nova-gfx-opengl", any(target_os = "windows", target_os = "linux", target_os = "android")))]
            Self::OpenGl(device) => Ok(device.request_submission_ready(_submission, _callback)?),
            #[cfg(all(feature = "nova-gfx-dx12", target_os = "windows"))]
            Self::Dx12(device) => Ok(device.request_submission_ready(_submission, _callback)?),
            #[cfg(all(feature = "nova-gfx-dx11", target_os = "windows"))]
            Self::Dx11(device) => Ok(device.request_submission_ready(_submission, _callback)?),
            #[cfg(all(feature = "nova-gfx-metal", target_os = "macos"))]
            Self::Metal(device) => Ok(device.request_submission_ready(_submission, _callback)?),
            #[cfg(all(
                feature = "nova-gfx-vulkan",
                any(target_os = "windows", target_os = "linux", target_os = "freebsd", target_os = "android")
            ))]
            Self::Vulkan(device) => Ok(device.request_submission_ready(_submission, _callback)?),
            #[allow(unreachable_patterns)]
            _ => Ok(false),
        }
    }

    pub(super) fn poll_submission_with_frame_timestamps(&mut self, submission: SubmissionId)
        -> Result<(SubmissionStatus, Option<gfx_core::FrameGpuTimestamps>)> {
        match self {
            #[cfg(all(feature = "nova-gfx-opengl", any(target_os = "windows", target_os = "linux", target_os = "android")))]
            Self::OpenGl(device) => Ok(device.poll_submission_with_frame_timestamps(submission)?),
            #[cfg(all(feature = "nova-gfx-dx11", target_os = "windows"))]
            Self::Dx11(device) => Ok(device.poll_submission_with_frame_timestamps(submission)?),
            #[cfg(all(feature = "nova-gfx-dx12", target_os = "windows"))]
            Self::Dx12(device) => Ok(device.poll_submission_with_frame_timestamps(submission)?),
            #[cfg(all(feature = "nova-gfx-metal", target_os = "macos"))]
            Self::Metal(device) => Ok(device.poll_submission_with_frame_timestamps(submission)?),
            #[cfg(all(feature = "nova-gfx-vulkan", any(target_os = "windows", target_os = "linux", target_os = "freebsd", target_os = "android")))]
            Self::Vulkan(device) => Ok(device.poll_submission_with_frame_timestamps(submission)?),
            #[allow(unreachable_patterns)]
            _ => Ok((self.poll_submission(submission)?, None)),
        }
    }

    pub(super) fn wait_submission(&mut self, submission: SubmissionId) -> Result<()> {
        match self {
            #[cfg(all(
                feature = "nova-gfx-opengl",
                any(target_os = "windows", target_os = "linux", target_os = "android")
            ))]
            Self::OpenGl(device) => Ok(device.wait_submission(submission)?),
            #[cfg(all(feature = "nova-gfx-dx11", target_os = "windows"))]
            Self::Dx11(device) => Ok(device.wait_submission(submission)?),
            #[cfg(all(feature = "nova-gfx-dx12", target_os = "windows"))]
            Self::Dx12(device) => Ok(device.wait_submission(submission)?),
            #[cfg(all(feature = "nova-gfx-metal", target_os = "macos"))]
            Self::Metal(device) => Ok(device.wait_submission(submission)?),
            #[cfg(all(
                feature = "nova-gfx-vulkan",
                any(target_os = "windows", target_os = "linux", target_os = "freebsd", target_os = "android")
            ))]
            Self::Vulkan(device) => Ok(device.wait_submission(submission)?),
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
            Self::Unavailable => Ok(()),
        }
    }

    /// Returns whether size-dependent renderer resources cannot be replaced without waiting.
    ///
    /// DXGI preparation follows this window's rendering/Present and stays fixed while other
    /// windows submit work. The renderer has already retired its own attachment readers.
    /// Vulkan maintenance1 follows this chain's WSI present fences as well; render fences
    /// alone cannot prove presentation-engine release of its images/semaphores.
    pub(super) fn check_resize_work(&mut self, swapchain: SwapchainId) -> Result<bool> {
        match self {
            #[cfg(all(
                feature = "nova-gfx-opengl",
                any(target_os = "windows", target_os = "linux", target_os = "android")
            ))]
            // The renderer has already retired its own post-SwapBuffers GL syncs.
            // Resize replaces only its FBO/color attachments; unrelated windows'
            // submissions cannot keep this window waiting for the whole device.
            Self::OpenGl(_) => Ok(false),
            #[cfg(all(feature = "nova-gfx-dx11", target_os = "windows"))]
            Self::Dx11(device) => Ok(!device.prepare_swapchain_resize(swapchain)?),
            #[cfg(all(feature = "nova-gfx-dx12", target_os = "windows"))]
            Self::Dx12(device) => Ok(!device.prepare_swapchain_resize(swapchain)?),
            #[cfg(all(feature = "nova-gfx-metal", target_os = "macos"))]
            Self::Metal(_) => Ok(false),
            #[cfg(all(
                feature = "nova-gfx-vulkan",
                any(target_os = "windows", target_os = "linux", target_os = "freebsd", target_os = "android")
            ))]
            Self::Vulkan(device) => Ok(!device.prepare_swapchain_resize(swapchain)?),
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
            Self::Unavailable => {
                let _ = swapchain;
                Ok(false)
            }
        }
    }

    pub(super) fn trim_raster_tiles(
        &mut self,
        cache: &mut gfx_core::RasterTileCache,
        max_age: Option<u64>,
    ) -> Result<()> {
        fn trim<D: ResourceDevice>(device: &mut D, cache: &mut gfx_core::RasterTileCache, max_age: Option<u64>) -> Result<()> {
            match max_age {
                Some(age) => cache.trim(device, age)?,
                None => cache.clear(device)?,
            }
            Ok(())
        }
        #[allow(unreachable_patterns)]
        match self {
            #[cfg(all(feature = "nova-gfx-opengl", any(target_os = "windows", target_os = "linux", target_os = "android")))]
            Self::OpenGl(device) => trim(device, cache, max_age),
            #[cfg(all(feature = "nova-gfx-dx11", target_os = "windows"))]
            Self::Dx11(device) => trim(device, cache, max_age),
            #[cfg(all(feature = "nova-gfx-dx12", target_os = "windows"))]
            Self::Dx12(device) => trim(device, cache, max_age),
            #[cfg(all(feature = "nova-gfx-metal", target_os = "macos"))]
            Self::Metal(device) => trim(device, cache, max_age),
            #[cfg(all(feature = "nova-gfx-vulkan", any(target_os = "windows", target_os = "linux", target_os = "freebsd", target_os = "android")))]
            Self::Vulkan(device) => trim(device, cache, max_age),
            _ => Ok(()),
        }
    }

    pub(super) fn trim_memory(&mut self, level: MemoryTrimLevel) -> Result<()> {
        match self {
            #[cfg(all(
                feature = "nova-gfx-opengl",
                any(target_os = "windows", target_os = "linux", target_os = "android")
            ))]
            Self::OpenGl(device) => Ok(device.trim_memory(level)?),
            #[cfg(all(feature = "nova-gfx-dx11", target_os = "windows"))]
            Self::Dx11(device) => Ok(device.trim_memory(level)?),
            #[cfg(all(feature = "nova-gfx-dx12", target_os = "windows"))]
            Self::Dx12(device) => Ok(device.trim_memory(level)?),
            #[cfg(all(feature = "nova-gfx-metal", target_os = "macos"))]
            Self::Metal(device) => Ok(device.trim_memory(level)?),
            #[cfg(all(
                feature = "nova-gfx-vulkan",
                any(target_os = "windows", target_os = "linux", target_os = "freebsd", target_os = "android")
            ))]
            Self::Vulkan(device) => Ok(device.trim_memory(level)?),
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
            Self::Unavailable => Ok(()),
        }
    }
}
