//! macOS single-window capture. Call blocking entry points away from the UI thread.
//! The host must initialize AppKit on its main thread first; Oink's macOS backend
//! already owns that application/run-loop lifetime.
//!
//! The native owner serializes capture/encoder work and disables callbacks before
//! it stops. Callback closures must enqueue work and must not destroy their own
//! capture session from inside the callback.

use anyhow::{Result, bail};
use oink_foundation::window_share::{WindowGeometry, WindowInfo, WindowRect};
use std::{
    sync::Arc,
    time::{Duration, Instant},
};

/// One complete Annex-B H.264 access unit, including parameter sets on each IDR.
#[derive(Clone, Debug)]
pub struct EncodedFrame {
    pub data: Vec<u8>,
    pub duration: Duration,
    pub timestamp: Instant,
    pub geometry: WindowGeometry,
}

pub type FrameCallback = Arc<dyn Fn(EncodedFrame) + Send + Sync>;
pub type ErrorCallback = Arc<dyn Fn(String) + Send + Sync>;

#[cfg(any(target_os = "macos", test))]
const MAX_ACCESS_UNIT: usize = 8 * 1024 * 1024;

/// Convert a complete AVCC access unit without assuming aligned four-byte NAL lengths.
/// Parameter sets are already Annex-B, copied from the sample's format description.
#[cfg(any(target_os = "macos", test))]
fn annex_b(avcc: &[u8], length_bytes: usize, parameters: &[u8]) -> Result<Vec<u8>> {
    if !matches!(length_bytes, 1 | 2 | 4) || avcc.is_empty() || avcc.len() > MAX_ACCESS_UNIT || parameters.len() > 65536
    {
        bail!("invalid H.264 access unit");
    }
    let mut result = Vec::with_capacity(avcc.len().saturating_add(parameters.len()).saturating_add(64));
    result.extend_from_slice(parameters);
    let mut cursor = 0usize;
    while cursor < avcc.len() {
        let header_end = cursor
            .checked_add(length_bytes)
            .filter(|end| *end <= avcc.len())
            .ok_or_else(|| anyhow::anyhow!("truncated H.264 NAL length"))?;
        let length = avcc[cursor..header_end]
            .iter()
            .fold(0usize, |n, byte| (n << 8) | usize::from(*byte));
        let end = header_end
            .checked_add(length)
            .filter(|end| *end <= avcc.len())
            .ok_or_else(|| anyhow::anyhow!("truncated H.264 NAL payload"))?;
        if length == 0 || result.len().saturating_add(length).saturating_add(4) > MAX_ACCESS_UNIT {
            bail!("invalid H.264 NAL size");
        }
        result.extend_from_slice(&[0, 0, 0, 1]);
        result.extend_from_slice(&avcc[header_end..end]);
        cursor = end;
    }
    Ok(result)
}

#[cfg(target_os = "macos")]
mod platform {
    use super::*;
    use std::{
        ffi::{CStr, c_char, c_void},
        ptr::NonNull,
        sync::Mutex,
    };

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct NativeGeometry {
        revision: u64,
        x: f64,
        y: f64,
        width_points: f64,
        height_points: f64,
        width: u32,
        height: u32,
    }

    type NativeFrameCallback =
        unsafe extern "C" fn(*mut c_void, *const u8, usize, u32, *const u8, usize, u64, u64, NativeGeometry);
    type NativeErrorCallback = unsafe extern "C" fn(*mut c_void, *const c_char);

    unsafe extern "C" {
        fn oink_video_windows(error: *mut *mut c_char) -> *mut c_char;
        fn oink_video_activate(window: u32, expected_pid: i32, error: *mut *mut c_char) -> *mut c_char;
        fn oink_video_start(
            window: u32,
            expected_pid: i32,
            context: *mut c_void,
            frame: NativeFrameCallback,
            error_callback: NativeErrorCallback,
            error: *mut *mut c_char,
        ) -> *mut c_void;
        fn oink_video_keyframe(handle: *mut c_void);
        fn oink_video_stop(handle: *mut c_void);
        fn oink_video_free(value: *mut c_char);
    }

    struct CallbackContext {
        on_frame: FrameCallback,
        on_error: ErrorCallback,
        clock: Mutex<Option<(u64, Instant)>>,
    }

    /// The native object owns its private serial queue; only its atomic keyframe
    /// flag is changed directly from another thread.
    pub struct CaptureSession {
        native: NonNull<c_void>,
        context: Box<CallbackContext>,
    }
    impl std::fmt::Debug for CaptureSession {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.debug_struct("CaptureSession").finish_non_exhaustive()
        }
    }
    // SAFETY: Native stop synchronously revokes/waits for callbacks and drains
    // capture work. All other mutable native state belongs to its serial queue.
    unsafe impl Send for CaptureSession {}
    // SAFETY: The only shared method changes a native atomic flag. Drop requires
    // exclusive Rust ownership, so it cannot race a safe shared method call.
    unsafe impl Sync for CaptureSession {}

    impl CaptureSession {
        pub fn request_keyframe(&self) {
            // SAFETY: The native owner remains alive for the lifetime of self.
            unsafe { oink_video_keyframe(self.native.as_ptr()) };
        }
    }
    impl Drop for CaptureSession {
        fn drop(&mut self) {
            // SAFETY: This unique owner consumes the native retained handle.
            // stop returns only after callback pointers have been revoked and
            // previously running callbacks and encoder work have completed.
            unsafe { oink_video_stop(self.native.as_ptr()) };
            // Keep the box visibly live until the native barrier has completed.
            let _ = &self.context;
        }
    }

    unsafe fn take_string(value: *mut c_char) -> Option<String> {
        if value.is_null() {
            return None;
        }
        // SAFETY: Every non-null native string is a strdup-owned NUL-terminated
        // allocation and is freed exactly once through the matching allocator.
        let text = unsafe { CStr::from_ptr(value) }.to_string_lossy().into_owned();
        // SAFETY: Ownership of value was transferred by the native call.
        unsafe { oink_video_free(value) };
        Some(text)
    }

    pub fn windows() -> Result<Vec<WindowInfo>> {
        let mut error = std::ptr::null_mut();
        // SAFETY: Both result pointers are owned native C strings.
        let result = unsafe { oink_video_windows(&mut error) };
        // SAFETY: Matching ownership contract described above.
        let problem = unsafe { take_string(error) };
        // SAFETY: Matching ownership contract described above.
        let json = unsafe { take_string(result) };
        let json =
            json.ok_or_else(|| anyhow::anyhow!(problem.unwrap_or_else(|| "window enumeration failed".into())))?;
        let windows: Vec<WindowInfo> = serde_json::from_str(&json)?;
        if windows.len() > 256 || windows.iter().any(|window| !window.valid()) {
            bail!("window enumeration returned invalid metadata");
        }
        Ok(windows)
    }

    pub fn activate_window(expected: &WindowInfo) -> Result<WindowRect> {
        if !expected.valid() {
            bail!("invalid source window identity");
        }
        let mut error = std::ptr::null_mut();
        // SAFETY: This public native operation returns owned C strings.
        let result = unsafe { oink_video_activate(expected.id, expected.pid, &mut error) };
        // SAFETY: Consume each allocation exactly once.
        let problem = unsafe { take_string(error) };
        // SAFETY: Consume each allocation exactly once.
        let json = unsafe { take_string(result) };
        let json = json.ok_or_else(|| anyhow::anyhow!(problem.unwrap_or_else(|| "window activation failed".into())))?;
        let rect: WindowRect = serde_json::from_str(&json)?;
        if !rect.valid() {
            bail!("activated window has invalid geometry");
        }
        Ok(rect)
    }

    pub fn start(expected: &WindowInfo, on_frame: FrameCallback, on_error: ErrorCallback) -> Result<CaptureSession> {
        if !expected.valid() {
            bail!("invalid source window identity");
        }
        let mut context = Box::new(CallbackContext {
            on_frame,
            on_error,
            clock: Mutex::new(None),
        });
        let mut error = std::ptr::null_mut();
        // SAFETY: The boxed callback context has a stable address. Native startup
        // failure stops/revokes callbacks before returning, and success transfers
        // their lifetime to CaptureSession::drop.
        let raw = unsafe {
            oink_video_start(
                expected.id,
                expected.pid,
                (&mut *context as *mut CallbackContext).cast(),
                frame_callback,
                error_callback,
                &mut error,
            )
        };
        // SAFETY: Consume the optional owned native error string exactly once.
        let problem = unsafe { take_string(error) };
        let native = NonNull::new(raw)
            .ok_or_else(|| anyhow::anyhow!(problem.unwrap_or_else(|| "window capture failed".into())))?;
        Ok(CaptureSession { native, context })
    }

    unsafe extern "C" fn error_callback(context: *mut c_void, message: *const c_char) {
        if context.is_null() || message.is_null() {
            return;
        }
        // SAFETY: Native serializes callback access against stop; both pointers
        // remain live for the duration of this call.
        let state = unsafe { &*context.cast::<CallbackContext>() };
        // SAFETY: Native emits a NUL-terminated NSString UTF8String in scope.
        let message = unsafe { CStr::from_ptr(message) }.to_string_lossy().into_owned();
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| (state.on_error)(message)));
    }

    unsafe extern "C" fn frame_callback(
        context: *mut c_void,
        data: *const u8,
        length: usize,
        nal_length: u32,
        parameters: *const u8,
        parameter_length: usize,
        pts_us: u64,
        duration_us: u64,
        native: NativeGeometry,
    ) {
        if context.is_null()
            || data.is_null()
            || length == 0
            || length > MAX_ACCESS_UNIT
            || parameter_length > 65536
            || (parameter_length > 0 && parameters.is_null())
        {
            return;
        }
        // SAFETY: Native stop waits for this callback before releasing context;
        // the byte buffers belong to this callback's native stack scope.
        let state = unsafe { &*context.cast::<CallbackContext>() };
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            // SAFETY: Length and pointers were checked above; native promises
            // valid buffers of these lengths for the duration of the callback.
            let data = unsafe { std::slice::from_raw_parts(data, length) };
            let parameters = if parameter_length == 0 {
                &[][..]
            } else {
                // SAFETY: Non-null parameter buffer is checked above.
                unsafe { std::slice::from_raw_parts(parameters, parameter_length) }
            };
            let geometry = WindowGeometry {
                revision: native.revision,
                rtp_timestamp: None,
                rect: WindowRect {
                    x: native.x,
                    y: native.y,
                    width: native.width_points,
                    height: native.height_points,
                },
                width: native.width,
                height: native.height,
            };
            if !geometry.valid() || duration_us == 0 {
                (state.on_error)("invalid capture frame geometry or timing".into());
                return;
            }
            let data = match annex_b(data, nal_length as usize, parameters) {
                Ok(data) => data,
                Err(error) => {
                    (state.on_error)(error.to_string());
                    return;
                }
            };
            let timestamp = {
                let Ok(mut clock) = state.clock.lock() else {
                    return;
                };
                let (first_pts, first_instant) = *clock.get_or_insert_with(|| (pts_us, Instant::now()));
                let Some(elapsed) = pts_us.checked_sub(first_pts) else {
                    return;
                };
                let Some(timestamp) = first_instant.checked_add(Duration::from_micros(elapsed)) else {
                    return;
                };
                timestamp
            };
            (state.on_frame)(EncodedFrame {
                data,
                duration: Duration::from_micros(duration_us),
                timestamp,
                geometry,
            });
        }));
    }
}

#[cfg(target_os = "macos")]
pub use platform::{CaptureSession, activate_window, start, windows};

#[cfg(not(target_os = "macos"))]
#[derive(Debug)]
pub struct CaptureSession;
#[cfg(not(target_os = "macos"))]
impl CaptureSession {
    pub fn request_keyframe(&self) {}
}
#[cfg(not(target_os = "macos"))]
pub fn windows() -> Result<Vec<WindowInfo>> {
    bail!("window capture is available on macOS only")
}
#[cfg(not(target_os = "macos"))]
pub fn activate_window(_: &WindowInfo) -> Result<WindowRect> {
    bail!("window activation is available on macOS only")
}
#[cfg(not(target_os = "macos"))]
pub fn start(_: &WindowInfo, _: FrameCallback, _: ErrorCallback) -> Result<CaptureSession> {
    bail!("window capture is available on macOS only")
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(target_os = "macos")]
    #[test]
    fn resume_after_a_long_capture_pause_restarts_the_frame_cadence() {
        unsafe extern "C" {
            fn oink_video_frame_duration(pts_us: u64, previous_us: u64) -> u64;
        }
        // SAFETY: This pure native timing helper has no pointers or capture side effects.
        unsafe {
            assert_eq!(oink_video_frame_duration(100_000, 0), 33_333);
            assert_eq!(oink_video_frame_duration(133_340, 100_000), 33_340);
            assert_eq!(oink_video_frame_duration(15_100_000, 100_000), 33_333);
        }
    }
    #[test]
    fn avcc_preserves_whole_access_unit_and_prefixes_parameter_sets() {
        let data = [0, 2, 0x65, 0x88, 0, 1, 0x06];
        let parameters = [0, 0, 0, 1, 0x67, 0x42, 0xe0, 0x1f];
        assert_eq!(
            annex_b(&data, 2, &parameters).unwrap(),
            [
                0, 0, 0, 1, 0x67, 0x42, 0xe0, 0x1f, 0, 0, 0, 1, 0x65, 0x88, 0, 0, 0, 1, 0x06
            ]
        );
    }
    #[test]
    fn avcc_rejects_truncated_or_empty_nals_and_invalid_header_sizes() {
        for data in [&[0, 0, 0][..], &[0, 0, 0, 2, 0x65], &[0, 0, 0, 0]] {
            assert!(annex_b(data, 4, &[]).is_err());
        }
        assert!(annex_b(&[1, 0x65], 3, &[]).is_err());
        assert_eq!(annex_b(&[1, 0x65], 1, &[]).unwrap(), [0, 0, 0, 1, 0x65]);
    }
}
