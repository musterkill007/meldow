//! The system's H.264 decoder on the GPU, in low-latency mode: each access
//! unit goes in whole and its picture comes out as a Direct3D texture.

use crate::SampleClock;
use anyhow::{Context, Result, bail, ensure};
use std::collections::VecDeque;
use std::mem::ManuallyDrop;
use windows::Win32::Graphics::Direct3D11::ID3D11Texture2D;
use windows::Win32::Media::MediaFoundation::{
    CLSID_MSH264DecoderMFT, CODECAPI_AVDecVideoAcceleration_H264, CODECAPI_AVLowLatencyMode, IMFDXGIBuffer,
    IMFDXGIDeviceManager, IMFMediaType, IMFSample, IMFTransform, MF_E_NOTACCEPTING, MF_E_TRANSFORM_NEED_MORE_INPUT,
    MF_E_TRANSFORM_STREAM_CHANGE, MF_MT_FRAME_SIZE, MF_MT_INTERLACE_MODE, MF_MT_MAJOR_TYPE, MF_MT_SUBTYPE,
    MF_SA_D3D11_AWARE, MFCreateMediaType, MFCreateMemoryBuffer, MFCreateSample, MFMediaType_Video,
    MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, MFT_MESSAGE_NOTIFY_START_OF_STREAM, MFT_MESSAGE_SET_D3D_MANAGER,
    MFT_OUTPUT_DATA_BUFFER, MFT_OUTPUT_STREAM_PROVIDES_SAMPLES, MFVideoFormat_H264, MFVideoFormat_NV12,
    MFVideoInterlace_Progressive,
};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
use windows::core::Interface;

/// A decoded picture: one slice of a decoder texture, kept alive by its sample.
pub(super) struct Picture<M> {
    pub texture: ID3D11Texture2D,
    pub slice: u32,
    pub meta: M,
    _sample: IMFSample,
}

/// `M` travels with each access unit and comes back with its picture.
pub(super) struct Decoder<M> {
    transform: IMFTransform,
    clock: SampleClock,
    /// Access units given to the decoder whose pictures have not come out.
    held: VecDeque<(i64, M)>,
}

impl<M> Decoder<M> {
    /// Creates a decoder that outputs textures of the device behind
    /// `manager`. `size` is the stream's picture size when it is known.
    pub fn new(manager: &IMFDXGIDeviceManager, size: Option<(u32, u32)>) -> Result<Self> {
        // SAFETY: Media Foundation and COM are initialized on this thread; every
        // pointer passed below refers to a live local for the duration of its call.
        unsafe {
            let transform: IMFTransform = CoCreateInstance(&CLSID_MSH264DecoderMFT, None, CLSCTX_INPROC_SERVER)
                .context("the system H.264 decoder is not installed")?;
            let attributes = transform.GetAttributes().context("H.264 decoder has no attributes")?;
            ensure!(
                attributes.GetUINT32(&MF_SA_D3D11_AWARE).unwrap_or(0) != 0,
                "the system H.264 decoder cannot use Direct3D 11"
            );
            attributes.SetUINT32(&CODECAPI_AVDecVideoAcceleration_H264, 1)?;
            // Output each picture as soon as it is decoded.
            attributes.SetUINT32(&CODECAPI_AVLowLatencyMode, 1)?;
            transform
                .ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, manager.as_raw() as usize)
                .context("the H.264 decoder refused the graphics device")?;

            let input = MFCreateMediaType()?;
            input.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            input.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_H264)?;
            input.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
            if let Some((width, height)) = size {
                input.SetUINT64(&MF_MT_FRAME_SIZE, u64::from(width) << 32 | u64::from(height))?;
            }
            transform
                .SetInputType(0, &input, 0)
                .context("the H.264 decoder refused the stream type")?;
            select_output(&transform)?;
            let info = transform.GetOutputStreamInfo(0)?;
            ensure!(
                info.dwFlags & MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32 != 0,
                "the H.264 decoder does not decode to GPU textures on this machine"
            );
            transform.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
            transform.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
            Ok(Self {
                transform,
                clock: SampleClock::default(),
                held: VecDeque::new(),
            })
        }
    }

    /// Access units the decoder has taken without returning their picture.
    pub fn held(&self) -> usize {
        self.held.len()
    }

    /// Decodes one access unit and appends every picture that is ready.
    pub fn decode(
        &mut self,
        data: &[u8],
        timestamp: u32,
        refresh_hz: u32,
        meta: M,
        pictures: &mut Vec<Picture<M>>,
    ) -> Result<()> {
        let length = u32::try_from(data.len()).context("access unit is too large")?;
        ensure!(length > 0, "empty access unit");
        let (time, duration) = self.clock.advance(timestamp, refresh_hz);
        // SAFETY: the buffer is locked for exactly `length` writable bytes while
        // copying; all COM objects are live locals.
        let sample = unsafe {
            let buffer = MFCreateMemoryBuffer(length)?;
            let mut target = std::ptr::null_mut();
            buffer.Lock(&mut target, None, None)?;
            std::ptr::copy_nonoverlapping(data.as_ptr(), target, data.len());
            buffer.Unlock()?;
            buffer.SetCurrentLength(length)?;
            let sample = MFCreateSample()?;
            sample.AddBuffer(&buffer)?;
            sample.SetSampleTime(time)?;
            sample.SetSampleDuration(duration)?;
            sample
        };
        self.held.push_back((time, meta));
        let mut retried = false;
        loop {
            // SAFETY: `sample` is a live, fully built sample for input stream 0.
            match unsafe { self.transform.ProcessInput(0, &sample, 0) } {
                Ok(()) => break,
                // The decoder must hand out pictures before it takes more.
                Err(error) if error.code() == MF_E_NOTACCEPTING && !retried => {
                    retried = true;
                    self.drain(pictures)?;
                }
                Err(error) => return Err(error).context("the H.264 decoder rejected a frame"),
            }
        }
        self.drain(pictures)
    }

    fn drain(&mut self, pictures: &mut Vec<Picture<M>>) -> Result<()> {
        loop {
            let mut output = [MFT_OUTPUT_DATA_BUFFER::default()];
            let mut status = 0;
            // SAFETY: one zeroed output slot for stream 0; the decoder allocates the sample.
            let result = unsafe { self.transform.ProcessOutput(0, &mut output, &mut status) };
            // SAFETY: both fields were written by the decoder or are still `None`;
            // each is taken exactly once.
            let (sample, _events) = unsafe {
                (
                    ManuallyDrop::take(&mut output[0].pSample),
                    ManuallyDrop::take(&mut output[0].pEvents),
                )
            };
            match result {
                Ok(()) => {}
                Err(error) if error.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => return Ok(()),
                Err(error) if error.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                    // The stream's real format is known now: pick the output again.
                    // SAFETY: the transform is live and configured.
                    unsafe { select_output(&self.transform)? };
                    continue;
                }
                Err(error) => return Err(error).context("the H.264 decoder failed"),
            }
            let sample = sample.context("the H.264 decoder returned no picture")?;
            // SAFETY: `sample` is the decoder's live output sample.
            let (texture, slice, time) = unsafe {
                let buffer = sample.GetBufferByIndex(0)?;
                let buffer: IMFDXGIBuffer = buffer
                    .cast()
                    .context("the H.264 decoder returned a picture outside the GPU")?;
                let mut texture: Option<ID3D11Texture2D> = None;
                buffer.GetResource(&ID3D11Texture2D::IID, &mut texture as *mut _ as *mut _)?;
                (
                    texture.context("decoded picture has no texture")?,
                    buffer.GetSubresourceIndex()?,
                    sample.GetSampleTime()?,
                )
            };
            // Anything older than this picture will never come out.
            while self.held.front().is_some_and(|(held, _)| *held < time) {
                self.held.pop_front();
            }
            let Some((held, meta)) = self.held.pop_front() else {
                bail!("the H.264 decoder returned a picture nobody asked for");
            };
            ensure!(held == time, "the H.264 decoder returned pictures out of order");
            pictures.push(Picture {
                texture,
                slice,
                meta,
                _sample: sample,
            });
        }
    }
}

/// Selects NV12 among the output formats the decoder currently offers.
///
/// # Safety
/// `transform` must be a live decoder whose input type is set, on a thread
/// where Media Foundation is initialized.
unsafe fn select_output(transform: &IMFTransform) -> Result<()> {
    for index in 0.. {
        // SAFETY: upheld by the caller.
        let Ok(candidate): windows::core::Result<IMFMediaType> =
            (unsafe { transform.GetOutputAvailableType(0, index) })
        else {
            break;
        };
        // SAFETY: `candidate` is a live media type.
        if unsafe { candidate.GetGUID(&MF_MT_SUBTYPE) }.is_ok_and(|subtype| subtype == MFVideoFormat_NV12) {
            // SAFETY: the type came from this transform's own list.
            return unsafe { transform.SetOutputType(0, &candidate, 0) }
                .context("the H.264 decoder refused its NV12 output");
        }
    }
    bail!("the H.264 decoder offers no NV12 output")
}
