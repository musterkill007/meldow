//! The graphics device shared with the decoder, and the picture window's swap
//! chain. A decoded texture is converted and scaled straight into the back
//! buffer and presented without waiting for vertical sync.

use crate::fit;
use anyhow::{Context, Result, ensure};
use std::mem::ManuallyDrop;
use windows::Win32::Foundation::{HMODULE, HWND, RECT};
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_11_1};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_CREATE_DEVICE_VIDEO_SUPPORT, D3D11_SDK_VERSION, D3D11_TEX2D_VPIV,
    D3D11_TEX2D_VPOV, D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE, D3D11_VIDEO_PROCESSOR_COLOR_SPACE,
    D3D11_VIDEO_PROCESSOR_CONTENT_DESC, D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC, D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0,
    D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC, D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0, D3D11_VIDEO_PROCESSOR_STREAM,
    D3D11_VIDEO_USAGE_PLAYBACK_NORMAL, D3D11_VPIV_DIMENSION_TEXTURE2D, D3D11_VPOV_DIMENSION_TEXTURE2D,
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Multithread, ID3D11Texture2D, ID3D11VideoContext,
    ID3D11VideoContext1, ID3D11VideoDevice, ID3D11VideoProcessor, ID3D11VideoProcessorEnumerator,
    ID3D11VideoProcessorInputView, ID3D11VideoProcessorOutputView,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_ALPHA_MODE_IGNORE, DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709, DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P709,
    DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_UNKNOWN, DXGI_RATIONAL, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    DXGI_MWA_NO_ALT_ENTER, DXGI_PRESENT, DXGI_SCALING_STRETCH, DXGI_SWAP_CHAIN_DESC1, DXGI_SWAP_CHAIN_FLAG,
    DXGI_SWAP_EFFECT_FLIP_DISCARD, DXGI_USAGE_RENDER_TARGET_OUTPUT, IDXGIDevice, IDXGIDevice1, IDXGIFactory2,
    IDXGISwapChain1,
};
use windows::Win32::Media::MediaFoundation::{IMFDXGIDeviceManager, MFCreateDXGIDeviceManager};
use windows::core::Interface;

/// One Direct3D 11 device for decoding, conversion and presentation.
pub(super) struct Gpu {
    device: ID3D11Device,
    video_device: ID3D11VideoDevice,
    video_context: ID3D11VideoContext,
    pub manager: IMFDXGIDeviceManager,
    context: ID3D11DeviceContext,
}

impl Gpu {
    pub fn new() -> Result<Self> {
        // SAFETY: out-pointers refer to live locals; the COM objects are used on
        // this thread and by the decoder, which the device is protected for.
        unsafe {
            let mut device = None;
            let mut context = None;
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
                Some(&[D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0]),
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )
            .context("no Direct3D 11 video device is available")?;
            let device: ID3D11Device = device.context("Direct3D returned no device")?;
            let context: ID3D11DeviceContext = context.context("Direct3D returned no context")?;
            // This dedicated device should not queue several stale desktop
            // pictures ahead of the compositor during a drag.
            if let Ok(dxgi) = device.cast::<IDXGIDevice1>()
                && let Err(error) = dxgi.SetMaximumFrameLatency(1)
            {
                tracing::debug!(%error, "using default viewer frame latency");
            }
            // The decoder uses the same context from its own threads.
            let _ = context
                .cast::<ID3D11Multithread>()
                .context("the graphics device cannot be shared with the decoder")?
                .SetMultithreadProtected(true);
            let mut token = 0;
            let mut manager = None;
            MFCreateDXGIDeviceManager(&mut token, &mut manager)?;
            let manager: IMFDXGIDeviceManager = manager.context("no device manager")?;
            manager.ResetDevice(&device, token)?;
            Ok(Self {
                video_device: device.cast().context("the graphics device has no video support")?,
                video_context: context.cast().context("the graphics context has no video support")?,
                device,
                manager,
                context,
            })
        }
    }
}

struct Converter {
    enumerator: ID3D11VideoProcessorEnumerator,
    processor: ID3D11VideoProcessor,
    picture: (u32, u32),
    target: (u32, u32),
    refresh_hz: u32,
    /// The back buffer as this converter's output; flip-model buffer 0 is
    /// always the one to draw to.
    output: ID3D11VideoProcessorOutputView,
}

/// The swap chain of one picture window.
pub(super) struct Output {
    swap_chain: IDXGISwapChain1,
    size: (u32, u32),
    converter: Option<Converter>,
}

impl Output {
    pub fn new(gpu: &Gpu, hwnd: isize, size: (u32, u32)) -> Result<Self> {
        let size = (size.0.max(1), size.1.max(1));
        let hwnd = HWND(hwnd as _);
        // SAFETY: `hwnd` is the live picture window; the descriptor is a live local.
        unsafe {
            let factory: IDXGIFactory2 = gpu
                .device
                .cast::<IDXGIDevice>()?
                .GetAdapter()?
                .GetParent()
                .context("the graphics adapter has no swap chain factory")?;
            let description = DXGI_SWAP_CHAIN_DESC1 {
                Width: size.0,
                Height: size.1,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                BufferCount: 2,
                Scaling: DXGI_SCALING_STRETCH,
                // A newer picture replaces one the compositor has not taken yet.
                SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
                AlphaMode: DXGI_ALPHA_MODE_IGNORE,
                ..Default::default()
            };
            let swap_chain = factory
                .CreateSwapChainForHwnd(&gpu.device, hwnd, &description, None, None)
                .context("the picture window cannot hold a swap chain")?;
            let _ = factory.MakeWindowAssociation(hwnd, DXGI_MWA_NO_ALT_ENTER);
            Ok(Self {
                swap_chain,
                size,
                converter: None,
            })
        }
    }

    /// Draws `picture` scaled to fit a window of `window` pixels and presents it at once.
    pub fn present(
        &mut self,
        gpu: &Gpu,
        texture: &ID3D11Texture2D,
        slice: u32,
        picture: (u32, u32),
        window: (u32, u32),
        refresh_hz: u32,
    ) -> Result<()> {
        ensure!(picture.0 > 0 && picture.1 > 0, "decoded picture has no size");
        let refresh_hz = crate::effective_hz(refresh_hz);
        let window = (window.0.max(1), window.1.max(1));
        // SAFETY: every COM object is live and used on this thread only; structs
        // passed by pointer are live locals.
        unsafe {
            if window != self.size {
                // Views of the old back buffers must be gone before resizing,
                // and Direct3D only destroys released views when flushed.
                self.converter = None;
                gpu.context.ClearState();
                gpu.context.Flush();
                self.swap_chain
                    .ResizeBuffers(0, window.0, window.1, DXGI_FORMAT_UNKNOWN, DXGI_SWAP_CHAIN_FLAG(0))
                    .context("the swap chain could not follow the window size")?;
                self.size = window;
            }
            if !self.converter.as_ref().is_some_and(|converter| {
                converter.picture == picture && converter.target == self.size && converter.refresh_hz == refresh_hz
            }) {
                self.converter = None;
                self.converter = Some(self.converter_for(gpu, picture, refresh_hz)?);
            }
            let converter = self.converter.as_ref().expect("the converter was just ensured");
            let input_description = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
                FourCC: 0,
                ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
                Anonymous: D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0 {
                    Texture2D: D3D11_TEX2D_VPIV {
                        MipSlice: 0,
                        ArraySlice: slice,
                    },
                },
            };
            let mut input: Option<ID3D11VideoProcessorInputView> = None;
            gpu.video_device
                .CreateVideoProcessorInputView(texture, &converter.enumerator, &input_description, Some(&mut input))
                .context("the decoded picture cannot be converted")?;
            let mut stream = D3D11_VIDEO_PROCESSOR_STREAM {
                Enable: true.into(),
                pInputSurface: ManuallyDrop::new(input),
                ..Default::default()
            };
            let drawn = gpu.video_context.VideoProcessorBlt(
                &converter.processor,
                &converter.output,
                0,
                std::slice::from_ref(&stream),
            );
            ManuallyDrop::drop(&mut stream.pInputSurface);
            drawn.context("the decoded picture could not be drawn")?;
            // Interval 0: do not wait for vertical sync.
            self.swap_chain
                .Present(0, DXGI_PRESENT(0))
                .ok()
                .context("the picture could not be presented")?;
        }
        Ok(())
    }

    /// # Safety
    /// Call on the thread that owns the device, with no outstanding views of
    /// the back buffer other than the previous converter's (already dropped).
    unsafe fn converter_for(&self, gpu: &Gpu, picture: (u32, u32), refresh_hz: u32) -> Result<Converter> {
        let rate = DXGI_RATIONAL {
            Numerator: refresh_hz,
            Denominator: 1,
        };
        let content = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
            InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
            InputFrameRate: rate,
            InputWidth: picture.0,
            InputHeight: picture.1,
            OutputFrameRate: rate,
            OutputWidth: self.size.0,
            OutputHeight: self.size.1,
            Usage: D3D11_VIDEO_USAGE_PLAYBACK_NORMAL,
        };
        // SAFETY: upheld by the caller; descriptors are live locals.
        unsafe {
            let enumerator = gpu
                .video_device
                .CreateVideoProcessorEnumerator(&content)
                .context("the graphics device cannot convert this picture size")?;
            let processor = gpu.video_device.CreateVideoProcessor(&enumerator, 0)?;
            let back_buffer: ID3D11Texture2D = self.swap_chain.GetBuffer(0)?;
            let output_description = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
                ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
                Anonymous: D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0 {
                    Texture2D: D3D11_TEX2D_VPOV { MipSlice: 0 },
                },
            };
            let mut output: Option<ID3D11VideoProcessorOutputView> = None;
            gpu.video_device
                .CreateVideoProcessorOutputView(&back_buffer, &enumerator, &output_description, Some(&mut output))
                .context("the swap chain cannot receive converted pictures")?;
            let output = output.context("no output view")?;

            let context = &gpu.video_context;
            let source = RECT {
                left: 0,
                top: 0,
                right: picture.0 as i32,
                bottom: picture.1 as i32,
            };
            let fitted = fit(picture, self.size);
            let destination = RECT {
                left: fitted.x,
                top: fitted.y,
                right: fitted.x + fitted.width,
                bottom: fitted.y + fitted.height,
            };
            let whole = RECT {
                left: 0,
                top: 0,
                right: self.size.0 as i32,
                bottom: self.size.1 as i32,
            };
            context.VideoProcessorSetStreamFrameFormat(&processor, 0, D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE);
            context.VideoProcessorSetStreamSourceRect(&processor, 0, true, Some(&source));
            context.VideoProcessorSetStreamDestRect(&processor, 0, true, Some(&destination));
            context.VideoProcessorSetOutputTargetRect(&processor, true, Some(&whole));
            // Driver enhancements (noise reduction and the like) cost time and alter a desktop picture.
            context.VideoProcessorSetStreamAutoProcessingMode(&processor, 0, false);
            // The Mac encodes BT.709 with video-range levels; the window is full-range RGB.
            if let Ok(context) = context.cast::<ID3D11VideoContext1>() {
                context.VideoProcessorSetStreamColorSpace1(&processor, 0, DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P709);
                context.VideoProcessorSetOutputColorSpace1(&processor, DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709);
            } else {
                // YCbCr_Matrix (bit 2) = BT.709, Nominal_Range (bits 4 and 5) = 16 to 235.
                let stream = D3D11_VIDEO_PROCESSOR_COLOR_SPACE {
                    _bitfield: 1 << 2 | 1 << 4,
                };
                // RGB_Range (bit 1) = 0: full range.
                let target = D3D11_VIDEO_PROCESSOR_COLOR_SPACE { _bitfield: 0 };
                context.VideoProcessorSetStreamColorSpace(&processor, 0, &stream);
                context.VideoProcessorSetOutputColorSpace(&processor, &target);
            }
            Ok(Converter {
                enumerator,
                processor,
                refresh_hz,
                picture,
                target: self.size,
                output,
            })
        }
    }
}
