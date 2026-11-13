//! macOS extended-display capture. Call blocking entry points away from the UI thread.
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

/// Cumulative capture and encoder counts for one capture session; rates come
/// from the difference of two snapshots over a monotonic interval.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CaptureCounters {
    /// New screen pictures accepted from ScreenCaptureKit.
    pub screen_frames: u64,
    /// Pictures handed to the encoder, including idle repeats.
    pub submitted: u64,
    /// Idle repeats of an unchanged picture.
    pub repeated: u64,
    /// Encoded frames delivered to the sender.
    pub encoded: u64,
    /// Frames the encoder dropped or failed.
    pub encoder_dropped: u64,
    /// New pictures that waited because the encoder had two frames in flight.
    pub encoder_busy: u64,
    /// `level_idc` of the latest encoded SPS, 0 before the first keyframe.
    pub sps_level: u64,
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

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct NativeRect {
        x: f64,
        y: f64,
        width: f64,
        height: f64,
    }

    unsafe extern "C" {
        fn oink_video_windows(error: *mut *mut c_char) -> *mut c_char;
        fn oink_window_move_to_display(
            window: u32,
            expected_pid: i32,
            x: f64,
            y: f64,
            width: f64,
            height: f64,
            error: *mut *mut c_char,
        ) -> *mut c_char;
        fn oink_window_restore(window: u32, expected_pid: i32, x: f64, y: f64, width: f64, height: f64) -> bool;
        fn oink_vdisplay_create(
            serial: u32,
            width: u32,
            height: u32,
            display_id: *mut u32,
            error: *mut *mut c_char,
        ) -> *mut c_void;
        fn oink_vdisplay_resize(handle: *mut c_void, width: u32, height: u32, error: *mut *mut c_char) -> bool;
        fn oink_vdisplay_bounds(handle: *mut c_void) -> NativeRect;
        fn oink_vdisplay_refresh_rate(handle: *mut c_void) -> f64;
        fn oink_vdisplay_destroy(handle: *mut c_void);
        fn oink_vdisplay_is_dedicated(display: u32) -> bool;
        fn oink_vdisplay_return_windows(handle: *mut c_void, moved: *mut u32, left: *mut u32) -> i32;
        fn oink_video_start_display(
            display: u32,
            geometry: NativeGeometry,
            context: *mut c_void,
            frame: NativeFrameCallback,
            error_callback: NativeErrorCallback,
            error: *mut *mut c_char,
        ) -> *mut c_void;
        fn oink_video_resize(handle: *mut c_void, geometry: NativeGeometry) -> bool;
        fn oink_video_keyframe(handle: *mut c_void);
        fn oink_video_counters(handle: *mut c_void, out: *mut CaptureCounters);
        fn oink_video_stop(handle: *mut c_void);
        fn oink_video_free(value: *mut c_char);
    }

    fn native_geometry(geometry: WindowGeometry) -> NativeGeometry {
        NativeGeometry {
            revision: geometry.revision,
            x: geometry.rect.x,
            y: geometry.rect.y,
            width_points: geometry.rect.width,
            height_points: geometry.rect.height,
            width: geometry.width,
            height: geometry.height,
        }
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
        pub fn counters(&self) -> CaptureCounters {
            let mut counters = CaptureCounters::default();
            // SAFETY: The native owner is alive; the out-pointer is a valid repr(C) value.
            unsafe { oink_video_counters(self.native.as_ptr(), &mut counters) };
            counters
        }
        /// Applies a new display rectangle and/or encoded size. Frames of the new
        /// geometry start with a keyframe; earlier-size frames are discarded natively.
        pub fn resize(&self, geometry: WindowGeometry) -> Result<()> {
            if !geometry.valid() || !geometry.width.is_multiple_of(2) || !geometry.height.is_multiple_of(2) {
                bail!("invalid display capture geometry");
            }
            // SAFETY: The native owner remains alive for the lifetime of self; the
            // change is queued onto its private serial queue.
            if !unsafe { oink_video_resize(self.native.as_ptr(), native_geometry(geometry)) } {
                bail!("display capture rejected its new geometry");
            }
            Ok(())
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

    /// Moves `window` onto `display` (global points) and activates it there.
    /// Returns the window's previous frame for [`restore_window`].
    pub fn move_window_to_display(window: &WindowInfo, display: WindowRect) -> Result<WindowRect> {
        if !window.valid() || !display.valid() {
            bail!("invalid window or display");
        }
        let mut error = std::ptr::null_mut();
        // SAFETY: This native operation returns owned C strings.
        let result = unsafe {
            oink_window_move_to_display(
                window.id,
                window.pid,
                display.x,
                display.y,
                display.width,
                display.height,
                &mut error,
            )
        };
        // SAFETY: Consume each allocation exactly once.
        let problem = unsafe { take_string(error) };
        // SAFETY: Consume each allocation exactly once.
        let json = unsafe { take_string(result) };
        let json =
            json.ok_or_else(|| anyhow::anyhow!(problem.unwrap_or_else(|| "the window could not be moved".into())))?;
        let rect: WindowRect = serde_json::from_str(&json)?;
        if !rect.valid() {
            bail!("the moved window reported an invalid frame");
        }
        Ok(rect)
    }

    /// Best effort: the window may have been closed during the share.
    pub fn restore_window(window: &WindowInfo, frame: WindowRect) -> bool {
        // SAFETY: Plain values only; the native side validates both.
        window.valid()
            && frame.valid()
            && unsafe { oink_window_restore(window.id, window.pid, frame.x, frame.y, frame.width, frame.height) }
    }

    /// One extended display on this Mac. Dropping it removes the display, and
    /// macOS moves any windows still on it to another display.
    pub struct VirtualDisplay {
        native: NonNull<c_void>,
        id: u32,
        resize: Mutex<()>,
    }
    impl std::fmt::Debug for VirtualDisplay {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.debug_struct("VirtualDisplay")
                .field("id", &self.id)
                .finish_non_exhaustive()
        }
    }
    // SAFETY: The native object is only mutated through `resize`, which is
    // serialized by the mutex; reads go through the main queue natively.
    unsafe impl Send for VirtualDisplay {}
    // SAFETY: See Send; shared methods are serialized or read-only.
    unsafe impl Sync for VirtualDisplay {}
    impl VirtualDisplay {
        /// Blocking (up to a few seconds): waits until the display has `points`.
        /// Call off the main thread. `serial` keeps the display identity stable.
        /// macOS places the display to the right of the main display.
        pub fn create(serial: u32, points: (u32, u32)) -> Result<Self> {
            let mut id = 0u32;
            let mut error = std::ptr::null_mut();
            // SAFETY: Plain values and out-pointers valid for the call.
            let raw = unsafe { oink_vdisplay_create(serial, points.0, points.1, &mut id, &mut error) };
            // SAFETY: Consume the optional owned native error string exactly once.
            let problem = unsafe { take_string(error) };
            let native = NonNull::new(raw).ok_or_else(|| {
                anyhow::anyhow!(problem.unwrap_or_else(|| "the extended display could not be created".into()))
            })?;
            // SAFETY: The native owner was just created and is alive.
            let refresh_hz = unsafe { oink_vdisplay_refresh_rate(native.as_ptr()) };
            tracing::info!(display = id, refresh_hz, "extended display created");
            Ok(Self {
                native,
                id,
                resize: Mutex::new(()),
            })
        }
        pub fn id(&self) -> u32 {
            self.id
        }
        /// Blocking: changes the display's size in points.
        pub fn resize(&self, points: (u32, u32)) -> Result<()> {
            let _serial = self.resize.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let mut error = std::ptr::null_mut();
            // SAFETY: The native owner is alive; out-pointer valid for the call.
            let ok = unsafe { oink_vdisplay_resize(self.native.as_ptr(), points.0, points.1, &mut error) };
            // SAFETY: Consume the optional owned native error string exactly once.
            let problem = unsafe { take_string(error) };
            if !ok {
                bail!(problem.unwrap_or_else(|| "the extended display could not be resized".into()));
            }
            Ok(())
        }
        /// The display's current global rectangle in points.
        pub fn bounds(&self) -> Option<WindowRect> {
            // SAFETY: The native owner is alive for the lifetime of self.
            let r = unsafe { oink_vdisplay_bounds(self.native.as_ptr()) };
            let rect = WindowRect {
                x: r.x,
                y: r.y,
                width: r.width,
                height: r.height,
            };
            rect.valid().then_some(rect)
        }
        /// Blocking, off the main thread, a few seconds at most: moves the
        /// ordinary windows on this display to the main display, keeping their
        /// offset from its top-left corner where they fit. Each window's current
        /// frame is checked again first, and nothing moves unless the display is
        /// still a dedicated extended display. Windows left behind are relocated
        /// by macOS when the display goes.
        pub fn return_windows(&self) -> ReturnedWindows {
            let (mut moved, mut left) = (0, 0);
            // SAFETY: The native owner is alive; out-pointers valid for the call.
            let outcome = unsafe { oink_vdisplay_return_windows(self.native.as_ptr(), &mut moved, &mut left) };
            ReturnedWindows {
                moved,
                left,
                outcome: ReturnOutcome::from_native(outcome),
            }
        }
    }
    /// True only for Oink's own extended display while it is dedicated: not
    /// mirrored and not overlapping another screen. Unknown counts as false.
    pub fn is_extended_display(display: u32) -> bool {
        // SAFETY: A plain display id; the native side only reads display facts.
        unsafe { oink_vdisplay_is_dedicated(display) }
    }
    impl Drop for VirtualDisplay {
        fn drop(&mut self) {
            // SAFETY: This unique owner consumes the native retained handle.
            unsafe { oink_vdisplay_destroy(self.native.as_ptr()) };
        }
    }

    /// Captures and encodes one whole display at `geometry.width × geometry.height`.
    pub fn start_display(
        display: u32,
        geometry: WindowGeometry,
        on_frame: FrameCallback,
        on_error: ErrorCallback,
    ) -> Result<CaptureSession> {
        if display == 0 || !geometry.valid() || !geometry.width.is_multiple_of(2) || !geometry.height.is_multiple_of(2)
        {
            bail!("invalid display capture request");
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
            oink_video_start_display(
                display,
                native_geometry(geometry),
                (&mut *context as *mut CallbackContext).cast(),
                frame_callback,
                error_callback,
                &mut error,
            )
        };
        // SAFETY: Consume the optional owned native error string exactly once.
        let problem = unsafe { take_string(error) };
        let native = NonNull::new(raw)
            .ok_or_else(|| anyhow::anyhow!(problem.unwrap_or_else(|| "display capture failed".into())))?;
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
pub use platform::{
    CaptureSession, VirtualDisplay, is_extended_display, move_window_to_display, restore_window, start_display, windows,
};

/// What happened to the windows on an extended display as it closed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ReturnedWindows {
    pub moved: u32,
    /// Seen on the display but not moved; macOS relocates them.
    pub left: u32,
    pub outcome: ReturnOutcome,
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ReturnOutcome {
    Done,
    /// Mirrored, overlapping or unconfirmed: no window was touched from then on.
    NotDedicated,
    /// The time budget ran out; the rest is left to macOS.
    OutOfTime,
    /// No Accessibility, main thread or no display: nothing was attempted.
    #[default]
    Skipped,
}
impl ReturnOutcome {
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    fn from_native(value: i32) -> Self {
        match value {
            0 => Self::Done,
            1 => Self::NotDedicated,
            2 => Self::OutOfTime,
            _ => Self::Skipped,
        }
    }
}

#[cfg(not(target_os = "macos"))]
mod unavailable {
    use super::*;
    #[derive(Debug)]
    pub struct CaptureSession;
    impl CaptureSession {
        pub fn request_keyframe(&self) {}
        pub fn counters(&self) -> CaptureCounters {
            CaptureCounters::default()
        }
        pub fn resize(&self, _: WindowGeometry) -> Result<()> {
            bail!("display capture is available on macOS only")
        }
    }
    #[derive(Debug)]
    pub struct VirtualDisplay;
    impl VirtualDisplay {
        pub fn create(_: u32, _: (u32, u32)) -> Result<Self> {
            bail!("extended displays are available on macOS only")
        }
        pub fn id(&self) -> u32 {
            0
        }
        pub fn resize(&self, _: (u32, u32)) -> Result<()> {
            bail!("extended displays are available on macOS only")
        }
        pub fn bounds(&self) -> Option<WindowRect> {
            None
        }
        pub fn return_windows(&self) -> ReturnedWindows {
            ReturnedWindows::default()
        }
    }
    pub fn is_extended_display(_: u32) -> bool {
        false
    }
    pub fn windows() -> Result<Vec<WindowInfo>> {
        bail!("window capture is available on macOS only")
    }
    pub fn move_window_to_display(_: &WindowInfo, _: WindowRect) -> Result<WindowRect> {
        bail!("window placement is available on macOS only")
    }
    pub fn restore_window(_: &WindowInfo, _: WindowRect) -> bool {
        false
    }
    pub fn start_display(_: u32, _: WindowGeometry, _: FrameCallback, _: ErrorCallback) -> Result<CaptureSession> {
        bail!("display capture is available on macOS only")
    }
}
#[cfg(not(target_os = "macos"))]
pub use unavailable::*;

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
            assert_eq!(oink_video_frame_duration(100_000, 0), 16_666);
            assert_eq!(oink_video_frame_duration(116_670, 100_000), 16_670);
            assert_eq!(oink_video_frame_duration(15_100_000, 100_000), 16_666);
        }
    }
    #[cfg(target_os = "macos")]
    #[test]
    fn bitrate_follows_the_60_fps_picture_size_within_lan_bounds() {
        unsafe extern "C" {
            fn oink_video_bitrate(width: u32, height: u32) -> i64;
        }
        // SAFETY: A pure native function of two integers.
        unsafe {
            assert_eq!(oink_video_bitrate(1280, 720), 6_000_000);
            assert_eq!(oink_video_bitrate(1920, 1080), 8_709_120);
            assert_eq!(oink_video_bitrate(2560, 1438), 15_461_376);
            assert_eq!(oink_video_bitrate(3840, 2160), 30_000_000);
        }
    }
    #[cfg(target_os = "macos")]
    #[test]
    fn windows_return_at_the_same_offset_and_are_pulled_in_to_fit() {
        #[repr(C)]
        #[derive(Clone, Copy, Debug, PartialEq)]
        struct Rect(f64, f64, f64, f64);
        unsafe extern "C" {
            fn oink_vdisplay_return_frame(window: Rect, from: Rect, to: Rect) -> Rect;
        }
        let from = Rect(1470., 0., 1600., 900.);
        let to = Rect(0., 33., 1470., 856.);
        // SAFETY: A pure native function of three rectangles.
        let place = |window| unsafe { oink_vdisplay_return_frame(window, from, to) };
        assert_eq!(place(Rect(1570., 100., 800., 600.)), Rect(100., 133., 800., 600.));
        // Near the far edge: pulled back so the whole window is visible.
        assert_eq!(place(Rect(2770., 700., 300., 200.)), Rect(1170., 689., 300., 200.));
        // Larger than the destination: shrunk to it, at its corner.
        assert_eq!(place(Rect(1470., 0., 1600., 900.)), Rect(0., 33., 1470., 856.));
        // Partly above or left of the extended display: never placed above the menu bar.
        assert_eq!(place(Rect(1400., -50., 400., 300.)), Rect(0., 33., 400., 300.));
    }
    #[cfg(target_os = "macos")]
    #[test]
    fn a_mirrored_or_overlapping_extended_display_is_never_dedicated() {
        #[repr(C)]
        #[derive(Clone, Copy)]
        struct Rect(f64, f64, f64, f64);
        unsafe extern "C" {
            fn oink_vdisplay_rect_clear(own: Rect, others: *const Rect, count: u32) -> bool;
        }
        let own = Rect(1470., 0., 1600., 900.);
        let clear = |others: &[Rect]| {
            // SAFETY: A pure native function over a slice it only reads.
            unsafe { oink_vdisplay_rect_clear(own, others.as_ptr(), others.len() as u32) }
        };
        // Beside the built-in screen and a monitor above: touching edges only.
        assert!(clear(&[Rect(0., 0., 1470., 956.), Rect(1470., -1080., 1920., 1080.)]));
        assert!(clear(&[]));
        // Mirrored: same rectangle as a physical screen.
        assert!(!clear(&[Rect(0., 0., 1470., 956.), Rect(1470., 0., 1600., 900.)]));
        // Moved so that it overlaps a physical screen.
        assert!(!clear(&[Rect(0., 0., 1600., 956.)]));
    }
    #[cfg(target_os = "macos")]
    #[test]
    fn a_window_dragged_back_since_the_snapshot_is_not_returned() {
        #[repr(C)]
        #[derive(Clone, Copy)]
        struct Rect(f64, f64, f64, f64);
        unsafe extern "C" {
            fn oink_vdisplay_window_on(window: Rect, display: Rect) -> bool;
        }
        let display = Rect(1470., 0., 1600., 900.);
        // SAFETY: A pure native function of two rectangles.
        let on = |window| unsafe { oink_vdisplay_window_on(window, display) };
        assert!(on(Rect(1600., 100., 800., 600.)));
        // Now mostly on the built-in screen, even if it still reaches over.
        assert!(!on(Rect(400., 100., 1200., 600.)));
        assert!(!on(Rect(100., 100., 800., 600.)));
    }
    #[cfg(target_os = "macos")]
    #[test]
    fn an_unconfirmed_display_is_never_captured() {
        // The test harness never services the main queue, so the check times
        // out: unknown counts as not dedicated, and the late block owns its storage.
        assert!(!is_extended_display(1));
        assert!(!is_extended_display(0));
    }
    #[test]
    fn native_return_outcomes_map_to_their_meaning() {
        assert_eq!(ReturnOutcome::from_native(0), ReturnOutcome::Done);
        assert_eq!(ReturnOutcome::from_native(1), ReturnOutcome::NotDedicated);
        assert_eq!(ReturnOutcome::from_native(2), ReturnOutcome::OutOfTime);
        assert_eq!(ReturnOutcome::from_native(3), ReturnOutcome::Skipped);
        assert_eq!(ReturnOutcome::from_native(-1), ReturnOutcome::Skipped);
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
