//! Extended-display and application window capture. Call blocking entry points away from the UI thread.
//! On macOS the host must initialize AppKit on its main thread first; Oink's macOS backend
//! already owns that application/run-loop lifetime.
//!
//! The native owner serializes capture/encoder work and disables callbacks before
//! it stops. Callback closures must enqueue work and must not destroy their own
//! capture session from inside the callback.

#[cfg(any(not(windows), test))]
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

/// Cumulative capture and encoder counts, plus the current profile and rate target.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CaptureCounters {
    /// New screen pictures, including updates DXGI combined during encoding.
    pub screen_frames: u64,
    /// Pictures handed to the encoder, including idle repeats.
    pub submitted: u64,
    /// Idle repeats of an unchanged picture.
    pub repeated: u64,
    /// Encoded frames delivered to the sender.
    pub encoded: u64,
    /// Frames the encoder dropped or failed.
    pub encoder_dropped: u64,
    /// New pictures delayed by an occupied encoder.
    pub encoder_busy: u64,
    /// `level_idc` of the latest encoded SPS, 0 before the first keyframe.
    pub sps_level: u64,
    /// Average bitrate accepted by the current encoder, 0 when it is absent.
    pub target_bps: u64,
    /// Current encoder cadence, independent of the source's display refresh.
    pub target_fps: u64,
    /// Cumulative submission-to-callback time for frames counted in `encoded`.
    pub encode_time_us: u64,
}

pub type FrameCallback = Arc<dyn Fn(EncodedFrame) + Send + Sync>;
pub type ErrorCallback = Arc<dyn Fn(String) + Send + Sync>;

/// Why a window cannot be seen right now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Absence {
    Closed,
    /// On a Mac also one of a hidden application.
    Minimized,
    /// Its program has taken it off the desktop and goes on without it, for example in the
    /// notification area. On a Mac such a window has become transparent.
    Hidden,
    /// It is on another desktop, or its program does not answer.
    Unclear,
}

#[cfg(any(target_os = "macos", windows, test))]
fn normalized_cursor(rect: WindowRect, x: f64, y: f64) -> Option<(u16, u16)> {
    let x = (x - rect.x) / rect.width;
    let y = (y - rect.y) / rect.height;
    let unit = 0.0..1.0;
    if !unit.contains(&x) || !unit.contains(&y) {
        return None;
    }
    let quantize = |value: f64| (value * f64::from(u16::MAX)).round() as u16;
    Some((quantize(x), quantize(y)))
}

#[cfg(any(target_os = "macos", windows, test))]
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

#[cfg(any(target_os = "macos", windows, test))]
fn geometry_at_scale(window: &WindowInfo, revision: u64, backing: f64) -> Option<WindowGeometry> {
    if !window.valid() || revision == 0 || !backing.is_finite() || backing <= 0.0 {
        return None;
    }
    let rect = window.rect;
    let pixels = (
        (rect.width * backing).round() as u32,
        (rect.height * backing).round() as u32,
    );
    let (width, height) = oink_foundation::window_share::encode_size(pixels, None);
    let geometry = WindowGeometry {
        revision,
        rtp_timestamp: None,
        rect,
        width,
        height,
    };
    geometry.valid().then_some(geometry)
}

#[cfg(target_os = "macos")]
mod platform {
    use super::*;
    use crate::cursor::{CursorBitmap, CursorSample, MAX_BITMAP_SIDE};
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
        unsafe extern "C" fn(*mut c_void, *const u8, usize, u32, *const u8, usize, u64, u64, NativeGeometry, u32);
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
        fn oink_video_standing_windows(error: *mut *mut c_char) -> *mut c_char;
        fn oink_video_monitors() -> *mut c_char;
        fn oink_window_left_drag_point(x: *mut f64, y: *mut f64) -> bool;
        fn oink_window_at_point(x: f64, y: f64) -> *mut c_char;
        fn oink_window_info(window: u32, expected_pid: i32) -> *mut c_char;
        fn oink_window_icon_png(window: u32, expected_pid: i32, edge: u32) -> *mut c_char;
        fn oink_window_observed(window: u32, expected_pid: i32) -> *mut c_char;
        fn oink_window_shown(window: u32, expected_pid: i32) -> *mut c_char;
        fn oink_phone_window(window: u32, expected_pid: i32) -> *mut c_char;
        fn oink_phone_window_focused(window: u32, expected_pid: i32) -> bool;
        fn oink_window_absence(window: u32, expected_pid: i32) -> i32;
        fn oink_window_unminimize(window: u32, expected_pid: i32);
        fn oink_leave_full_screen(x: f64, y: f64, width: f64, height: f64) -> bool;
        fn oink_windows_on(x: f64, y: f64, width: f64, height: f64) -> *mut c_char;
        fn oink_windows_onto_stage(windows: *const u32, count: u32, x: f64, y: f64, width: f64, height: f64) -> u32;
        fn oink_window_stands_alone(window: u32, expected_pid: i32) -> bool;
        fn oink_window_takes(window: u32, expected_pid: i32, x: f64, y: f64) -> bool;
        fn oink_window_ensure_focus(window: u32, expected_pid: i32, x: f64, y: f64, width: f64, height: f64) -> bool;
        fn oink_window_focus(window: u32, expected_pid: i32, activate: bool) -> bool;
        fn oink_window_park(window: u32, expected_pid: i32, place: u32) -> bool;
        fn oink_window_resize(window: u32, expected_pid: i32, width: f64, height: f64) -> bool;
        fn oink_window_scale(x: f64, y: f64, width: f64, height: f64) -> f64;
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
        fn oink_vdisplay_resize(
            handle: *mut c_void,
            width: u32,
            height: u32,
            density: u32,
            refresh_hz: u32,
            error: *mut *mut c_char,
        ) -> u32;
        fn oink_vdisplay_bounds(handle: *mut c_void) -> NativeRect;
        fn oink_vdisplay_refresh_rate(handle: *mut c_void) -> u32;
        fn oink_vdisplay_keeps_awake(handle: *mut c_void) -> bool;
        fn oink_vdisplay_destroy(handle: *mut c_void) -> bool;
        fn oink_vdisplay_is_dedicated(display: u32) -> bool;
        fn oink_vdisplay_place(display: u32, place: *mut NativeRect) -> i32;
        fn oink_vdisplay_return_windows(handle: *mut c_void, moved: *mut u32, left: *mut u32) -> i32;
        fn oink_video_start_window(
            window: u32,
            expected_pid: i32,
            geometry: NativeGeometry,
            context: *mut c_void,
            frame: NativeFrameCallback,
            error_callback: NativeErrorCallback,
            error: *mut *mut c_char,
        ) -> *mut c_void;
        fn oink_video_start_display(
            display: u32,
            geometry: NativeGeometry,
            context: *mut c_void,
            frame: NativeFrameCallback,
            error_callback: NativeErrorCallback,
            error: *mut *mut c_char,
        ) -> *mut c_void;
        fn oink_video_confirmed_bounds(handle: *mut c_void) -> NativeRect;
        fn oink_video_resize(handle: *mut c_void, geometry: NativeGeometry) -> bool;
        fn oink_video_set_frame_rate(handle: *mut c_void, fps: u32) -> bool;
        fn oink_video_bitrate(width: u32, height: u32, percent: u32, fps: u32) -> i64;
        fn oink_video_set_bitrate_percent(handle: *mut c_void, percent: u32, rejected: extern "C" fn(u32, i32))
        -> bool;
        fn oink_video_set_embedded_cursor(handle: *mut c_void, embedded: bool, error: *mut *mut c_char) -> bool;
        fn oink_video_cursor_position(display: u32, geometry: NativeGeometry, x: *mut f64, y: *mut f64) -> i32;
        fn oink_video_cursor_available() -> bool;
        fn oink_video_cursor_bitmap(
            scale: f64,
            pixels: *mut u8,
            capacity: usize,
            width: *mut u16,
            height: *mut u16,
            hot_x: *mut u16,
            hot_y: *mut u16,
        ) -> bool;
        fn oink_video_set_window_visible(handle: *mut c_void, visible: bool);
        fn oink_video_look(handle: *mut c_void, seconds: f64);
        fn oink_video_keyframe(handle: *mut c_void);
        fn oink_video_counters(handle: *mut c_void, out: *mut CaptureCounters);
        fn oink_video_stop(handle: *mut c_void);
        fn oink_video_screenshot(
            area: NativeRect,
            width: u32,
            height: u32,
            rgb: *mut u8,
            error: *mut *mut c_char,
        ) -> bool;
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
        clock: Mutex<Option<(u64, Instant, u64)>>,
    }

    /// The native object serializes capture and configuration independently so
    /// a blocking configuration change cannot hold up the capture queue.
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
    // SAFETY: Shared mutations use native queues or atomics. Drop requires
    // exclusive Rust ownership, so it cannot race a safe shared method call.
    unsafe impl Sync for CaptureSession {}

    impl CaptureSession {
        /// Current dedicated display rectangle, absent during reconfiguration.
        pub(crate) fn confirmed_bounds(&self) -> Option<WindowRect> {
            // SAFETY: self owns the native capture. The accessor only reads
            // its atomics and copies a rectangle by value.
            let r = unsafe { oink_video_confirmed_bounds(self.native.as_ptr()) };
            let rect = WindowRect {
                x: r.x,
                y: r.y,
                width: r.width,
                height: r.height,
            };
            rect.valid().then_some(rect)
        }

        /// Pause encoding for a hidden application window. Showing it again
        /// immediately refreshes the latest image, including a static picture.
        pub fn set_window_visible(&self, visible: bool) {
            // SAFETY: The owner is alive. The native queue takes only a copy of the flag.
            unsafe { oink_video_set_window_visible(self.native.as_ptr(), visible) };
        }
        /// Something may open over the window from now on, for that long: a menu or a sheet. As
        /// long as it is there, the picture shows it.
        pub fn look(&self, time: Duration) {
            // SAFETY: The owner is alive. The native queue takes only a copy of the number.
            unsafe { oink_video_look(self.native.as_ptr(), time.as_secs_f64()) };
        }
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
        /// Queue a cadence change without reconfiguring the virtual display.
        /// The capture queue applies it in order with geometry changes.
        pub fn set_frame_rate(&self, fps: u32) -> Result<()> {
            if !(30..=240).contains(&fps) {
                bail!("video frame rate must be between 30 and 240 fps");
            }
            // SAFETY: self keeps the capture alive. Only the integer rate is queued.
            if !unsafe { oink_video_set_frame_rate(self.native.as_ptr(), fps) } {
                bail!("display capture could not schedule a frame rate change");
            }
            Ok(())
        }
        /// Queue an in-place rate change relative to the full desktop bitrate.
        /// The encoder's last accepted rate is available in `counters().target_bps`.
        pub fn set_bitrate_percent(&self, percent: u32) -> Result<()> {
            if !(50..=100).contains(&percent) {
                bail!("video bitrate must be between 50 and 100 percent");
            }
            extern "C" fn rejected(percent: u32, status: i32) {
                let _ = std::panic::catch_unwind(|| {
                    tracing::warn!(percent, status, "VideoToolbox rejected a live bitrate change");
                });
            }
            // SAFETY: The capture is alive and the callback is a static function
            // with no borrowed state. Stop drains pending capture work.
            if !unsafe { oink_video_set_bitrate_percent(self.native.as_ptr(), percent, rejected) } {
                bail!("display capture could not schedule a bitrate change");
            }
            Ok(())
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
        /// Blocking, off the main thread: wait for ScreenCaptureKit to apply
        /// the agreed cursor mode. A configuration failure ends the capture.
        pub(crate) fn set_embedded_cursor(&self, embedded: bool) -> Result<()> {
            let mut error = std::ptr::null_mut();
            // SAFETY: The live handle accepts updates on its configuration
            // queue. The error pointer remains valid for the whole call.
            let ok = unsafe { oink_video_set_embedded_cursor(self.native.as_ptr(), embedded, &mut error) };
            // SAFETY: A native error string transfers ownership to the caller.
            let problem = unsafe { take_string(error) };
            if !ok {
                bail!(problem.unwrap_or_else(|| "display capture rejected its cursor mode".into()));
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

    const CURSOR_BYTES: usize = MAX_BITMAP_SIDE as usize * MAX_BITMAP_SIDE as usize * 4;
    const SHAPE_INTERVAL: Duration = Duration::from_millis(32);

    /// Position is sampled each time the caller requests it. The window-server
    /// bitmap query runs at a lower rate and keeps the same allocation until a
    /// dimension, hot spot or pixel changes.
    pub(crate) struct CursorSampler {
        display: u32,
        ready: bool,
        scratch: Box<[u8; CURSOR_BYTES]>,
        shape: Option<Arc<CursorBitmap>>,
        shape_visible: bool,
        refreshed: Option<(Instant, f64)>,
    }

    impl CursorSampler {
        pub(crate) fn new(display: u32) -> Self {
            Self {
                display,
                ready: false,
                scratch: Box::new([0; CURSOR_BYTES]),
                shape: None,
                shape_visible: false,
                refreshed: None,
            }
        }

        pub(crate) fn sample(&mut self, geometry: WindowGeometry) -> Option<CursorSample> {
            if self.display == 0 || !geometry.valid() {
                return None;
            }
            if !self.ready {
                // SAFETY: Read-only system capability query, without out-pointers.
                self.ready = unsafe { oink_video_cursor_available() };
                if !self.ready {
                    return None;
                }
            }
            let Some((mut x, mut y)) = self.position(geometry)? else {
                self.refreshed = None;
                return Some(CursorSample::Hidden);
            };
            let scale = (f64::from(geometry.width) / geometry.rect.width)
                .min(f64::from(geometry.height) / geometry.rect.height);
            let now = Instant::now();
            if self.refreshed.is_none_or(|(when, previous)| {
                previous.to_bits() != scale.to_bits() || now.duration_since(when) >= SHAPE_INTERVAL
            }) {
                self.refresh_shape(scale)?;
                // The system cursor can change apps while the bitmap is being
                // copied. Never publish a sample after leaving the shared screen.
                if let Some(current) = self.position(geometry)? {
                    (x, y) = current;
                } else {
                    self.refreshed = None;
                    return Some(CursorSample::Hidden);
                }
                self.refreshed = Some((now, scale));
            }
            if !self.shape_visible {
                return Some(CursorSample::Hidden);
            }
            let bitmap = Arc::clone(self.shape.as_ref()?);
            Some(CursorSample::Visible { x, y, bitmap })
        }

        fn position(&self, geometry: WindowGeometry) -> Option<Option<(u16, u16)>> {
            let (mut x, mut y) = (0.0, 0.0);
            // SAFETY: The position query only reads a display ID and geometry;
            // both out-pointers point to writable f64 values.
            match unsafe { oink_video_cursor_position(self.display, native_geometry(geometry), &mut x, &mut y) } {
                0 => Some(None),
                1 => Some(normalized_cursor(geometry.rect, x, y)),
                _ => None,
            }
        }

        fn refresh_shape(&mut self, scale: f64) -> Option<()> {
            let (mut width, mut height, mut hot_x, mut hot_y) = (0, 0, 0, 0);
            // SAFETY: The native rasterizer receives the size of the bounded
            // scratch allocation and four valid u16 out-pointers.
            let ok = unsafe {
                oink_video_cursor_bitmap(
                    scale,
                    self.scratch.as_mut_ptr(),
                    self.scratch.len(),
                    &mut width,
                    &mut height,
                    &mut hot_x,
                    &mut hot_y,
                )
            };
            if !ok
                || !(1..=MAX_BITMAP_SIDE).contains(&width)
                || !(1..=MAX_BITMAP_SIDE).contains(&height)
                || hot_x >= width
                || hot_y >= height
            {
                return None;
            }
            let pixels = &self.scratch[..usize::from(width) * usize::from(height) * 4];
            if self.shape.as_ref().is_none_or(|old| {
                old.width != width
                    || old.height != height
                    || old.hot_x != hot_x
                    || old.hot_y != hot_y
                    || old.bgra.as_ref() != pixels
            }) {
                self.shape_visible = pixels.as_chunks::<4>().0.iter().any(|pixel| pixel[3] != 0);
                self.shape = Some(Arc::new(CursorBitmap {
                    width,
                    height,
                    hot_x,
                    hot_y,
                    bgra: Arc::from(pixels),
                }));
            }
            Some(())
        }
    }

    /// One picture of the part `area` of the desktop, in points, for an AI program on a paired
    /// computer: `width` × `height` pixels of RGB, top row first. Never on the main thread.
    pub fn screenshot(area: oink_foundation::Rect, width: u32, height: u32) -> Result<Vec<u8>> {
        let mut rgb = vec![0; width as usize * height as usize * 3];
        let mut error = std::ptr::null_mut();
        let area = NativeRect {
            x: area.x,
            y: area.y,
            width: area.w,
            height: area.h,
        };
        // SAFETY: `rgb` holds three bytes for each of the pixels, and the error is an owned C string.
        let taken = unsafe { oink_video_screenshot(area, width, height, rgb.as_mut_ptr(), &mut error) };
        // SAFETY: Matching ownership contract described above.
        match unsafe { take_string(error) } {
            None if taken => Ok(rgb),
            problem => bail!(problem.unwrap_or_else(|| "the screen gave no picture".into())),
        }
    }

    pub fn windows() -> Result<Vec<WindowInfo>> {
        listed(oink_video_windows)
    }

    /// Where everything stands that can move when the displays change: also the windows of Meldow's
    /// own interface, but none on an extended display.
    pub fn standing_windows() -> Result<Vec<WindowInfo>> {
        listed(oink_video_standing_windows)
    }

    /// Where the monitors of this Mac stand, without any extended display.
    pub fn monitors() -> Vec<WindowRect> {
        // SAFETY: The result is either null or a native-owned JSON string transferred once.
        let json = unsafe { take_string(oink_video_monitors()) };
        let monitors = json.and_then(|json| serde_json::from_str(&json).ok());
        let mut monitors: Vec<WindowRect> = monitors.unwrap_or_default();
        monitors.sort_by(|a, b| a.x.total_cmp(&b.x).then(a.y.total_cmp(&b.y)));
        monitors
    }

    fn listed(list: unsafe extern "C" fn(*mut *mut c_char) -> *mut c_char) -> Result<Vec<WindowInfo>> {
        let mut error = std::ptr::null_mut();
        // SAFETY: Both result pointers are owned native C strings.
        let result = unsafe { list(&mut error) };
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

    /// Global Quartz coordinates while the left button is down.
    pub fn left_drag_point() -> Option<(f64, f64)> {
        let (mut x, mut y) = (0.0, 0.0);
        // SAFETY: Native code only reads pointer state and writes the two output values.
        unsafe { oink_window_left_drag_point(&mut x, &mut y) }.then_some((x, y))
    }

    fn parse_window(json: Option<String>) -> Option<WindowInfo> {
        let info: WindowInfo = serde_json::from_str(&json?).ok()?;
        info.valid().then_some(info)
    }

    /// Topmost application window at this point. Never look through an overlay.
    pub fn window_at_point(x: f64, y: f64) -> Option<WindowInfo> {
        // SAFETY: The result is either null or a native-owned JSON string transferred once.
        parse_window(unsafe { take_string(oink_window_at_point(x, y)) })
    }

    /// The icon of the window's application, `edge` pixels wide and high, as
    /// Base64 PNG.
    pub fn application_icon_png(id: u32, pid: i32, edge: u32) -> Option<String> {
        if id == 0 || id == u32::MAX || pid <= 0 {
            return None;
        }
        // SAFETY: the native function verifies both IDs and transfers one
        // optional strdup-owned string, which take_string frees exactly once.
        unsafe { take_string(oink_window_icon_png(id, pid, edge)) }
    }

    /// Refresh metadata only for the original window and owning process.
    pub fn window_info(window: &WindowInfo) -> Option<WindowInfo> {
        if !window.valid() {
            return None;
        }
        // SAFETY: Only plain identity values go in. The result transfers ownership once.
        parse_window(unsafe { take_string(oink_window_info(window.id, window.pid)) })
            .filter(|info| info.id == window.id && info.pid == window.pid)
    }

    /// Return the original application's current AX frame. A transient
    /// WindowServer thumbnail or a failed AX lookup is not a resize.
    /// Without one, [`absence`] says why.
    pub fn observed_window(window: &WindowInfo) -> Option<WindowInfo> {
        if !window.valid() {
            return None;
        }
        // SAFETY: The native lookup checks both IDs and transfers one owned string.
        parse_window(unsafe { take_string(oink_window_observed(window.id, window.pid)) })
            .filter(|info| info.id == window.id && info.pid == window.pid)
    }

    /// Use the document frame when Stage Manager shelves a background window.
    /// Screen recording alone still permits viewing an on-screen window.
    pub fn phone_window(window: &WindowInfo) -> Option<WindowInfo> {
        if !window.valid() {
            return None;
        }
        // SAFETY: native code checks ownership and transfers just the owned JSON string.
        parse_window(unsafe { take_string(oink_phone_window(window.id, window.pid)) })
            .filter(|info| info.id == window.id && info.pid == window.pid)
    }

    /// Check the exact foreground window, without bringing it to the front.
    pub fn phone_window_focused(window: &WindowInfo) -> bool {
        // SAFETY: Only plain IDs are passed to a read-only native query.
        window.valid() && unsafe { oink_phone_window_focused(window.id, window.pid) }
    }

    /// Where the window stands on the screen. Cheap enough to ask during a drag.
    pub fn shown_window(window: &WindowInfo) -> Option<WindowInfo> {
        if !window.valid() {
            return None;
        }
        // SAFETY: The native lookup checks both IDs and transfers one owned string.
        parse_window(unsafe { take_string(oink_window_shown(window.id, window.pid)) })
            .filter(|info| info.id == window.id && info.pid == window.pid)
    }

    /// Does not assume that Accessibility can currently respond.
    pub fn absence(window: &WindowInfo) -> Absence {
        // SAFETY: Only plain IDs are passed to a read-only query.
        match unsafe { oink_window_absence(window.id, window.pid) } {
            1 => Absence::Minimized,
            2 => Absence::Closed,
            3 => Absence::Hidden,
            _ => Absence::Unclear,
        }
    }

    /// Brings a minimized window back to where it was, without activating it, or the windows of a
    /// hidden application.
    pub fn unminimize_window(window: &WindowInfo) {
        // SAFETY: The native code checks the window ID against its owning process.
        unsafe { oink_window_unminimize(window.id, window.pid) }
    }

    /// Ends the full screen on `display`, of a window or of a film in a browser. Says whether there
    /// was one: beside it no window can be seen, and [`absence`] takes each for closed. The viewer's
    /// window has a full screen of its own.
    pub fn leave_full_screen(display: WindowRect) -> bool {
        // SAFETY: Only plain values are passed.
        unsafe { oink_leave_full_screen(display.x, display.y, display.width, display.height) }
    }

    /// Under Stage Manager only the windows of one application are shown on a display. Puts those of
    /// `windows` that stand at the side of `display` beside them, and returns how many there were.
    pub fn onto_stage(windows: &[u32], display: WindowRect) -> u32 {
        let WindowRect { x, y, width, height } = display;
        // SAFETY: Pointer and length describe one live slice. The rest are plain values.
        unsafe { oink_windows_onto_stage(windows.as_ptr(), windows.len() as u32, x, y, width, height) }
    }

    /// An application window on `display` that is `wanted`. Only of those the program is asked.
    pub fn window_on(display: WindowRect, wanted: impl Fn(&WindowInfo) -> bool) -> Option<WindowInfo> {
        // SAFETY: Plain values go in. The result is either null or a native-owned string transferred once.
        let json = unsafe { take_string(oink_windows_on(display.x, display.y, display.width, display.height)) }?;
        let windows: Vec<WindowInfo> = serde_json::from_str(&json).ok()?;
        let mut windows = windows.into_iter().filter(|window| window.valid() && wanted(window));
        windows.find_map(|window| {
            // The list still has the place that a window has just left, and the thumbnail of a
            // shelved one.
            let window = observed_window(&window)?;
            let r = window.rect;
            let there = (display.x..display.x + display.width).contains(&(r.x + r.width / 2.))
                && (display.y..display.y + display.height).contains(&(r.y + r.height / 2.));
            // SAFETY: Only plain IDs are passed to a read-only query.
            (there && unsafe { oink_window_stands_alone(window.id, window.pid) }).then_some(window)
        })
    }

    /// Whether a click at this point goes to `window`, which has the focus, or to what has been
    /// opened over it: a menu, a sheet or the list of an input method.
    pub fn window_takes(window: &WindowInfo, x: f64, y: f64) -> bool {
        // SAFETY: Only plain values are passed to a read-only query.
        window.valid() && unsafe { oink_window_takes(window.id, window.pid, x, y) }
    }

    /// Raise only the selected window, if needed. Its frame must still
    /// match the input mapping both before and after an activation.
    pub fn ensure_window_focus(window: &WindowInfo, expected: WindowRect) -> bool {
        if !window.valid() || !expected.valid() {
            return false;
        }
        // SAFETY: All arguments are plain values. Native code resolves the exact
        // owner and window and checks the current AX geometry before activation.
        unsafe {
            oink_window_ensure_focus(
                window.id,
                window.pid,
                expected.x,
                expected.y,
                expected.width,
                expected.height,
            )
        }
    }

    /// The source window's backing pixels, bounded by the existing H.264 budget.
    /// Pointer input remains in global points at every backing scale.
    pub fn window_geometry(window: &WindowInfo, revision: u64) -> Option<WindowGeometry> {
        let rect = window.rect;
        // SAFETY: The native function only inspects display modes and validates its inputs.
        let scale = unsafe { oink_window_scale(rect.x, rect.y, rect.width, rect.height) };
        geometry_at_scale(window, revision, scale)
    }

    /// How many desktop units make one point of the viewer.
    pub fn window_scale(_: &WindowInfo) -> f64 {
        1.
    }

    /// Raise the selected window and confirm that exact AX object has focus.
    pub fn activate_window(window: &WindowInfo) -> bool {
        // SAFETY: The native code checks the window ID against its owning process.
        window.valid() && unsafe { oink_window_focus(window.id, window.pid, true) }
    }

    /// Check focus without changing the active application.
    pub fn window_focused(window: &WindowInfo) -> bool {
        // SAFETY: As above, but without activation.
        window.valid() && unsafe { oink_window_focus(window.id, window.pid, false) }
    }

    /// Puts a window back into the lower right corner of its display, as far away from it as its
    /// `place` in the row of windows there asks. Says whether it had to move.
    pub fn park_window(window: &WindowInfo, place: u32) -> bool {
        // SAFETY: The native code validates the identity before moving the window.
        window.valid() && unsafe { oink_window_park(window.id, window.pid, place) }
    }

    /// A dialog of a window is a sheet in its frame. Any other is a window like the rest.
    pub fn gather_dialog(_: &WindowInfo) {}

    /// Request a size in global points. Read the actual frame back with `window_info`.
    pub fn resize_window(window: &WindowInfo, width: f64, height: f64) -> bool {
        // SAFETY: The native code validates the identity and size before changing the window.
        window.valid() && unsafe { oink_window_resize(window.id, window.pid, width, height) }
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
            // SAFETY: As above.
            let keeps_awake = unsafe { oink_vdisplay_keeps_awake(native.as_ptr()) };
            tracing::info!(
                display = id,
                refresh_hz,
                keeps_awake,
                backing_width = points.0,
                backing_height = points.1,
                "extended display created"
            );
            Ok(Self {
                native,
                id,
                resize: Mutex::new(()),
            })
        }
        pub fn id(&self) -> u32 {
            self.id
        }
        /// Blocking: changes the display's size at one backing pixel per point.
        pub fn resize(&self, points: (u32, u32)) -> Result<()> {
            self.resize_with_density(points, 1)
        }
        /// Request a 1× or 2× backing store. When HiDPI is unavailable, the
        /// display keeps its logical size and the verified fallback is logged.
        pub fn resize_with_density(&self, points: (u32, u32), density: u32) -> Result<()> {
            self.resize_with_refresh(points, density, 60).map(|_| ())
        }
        /// Apply a display mode and return its verified integer refresh rate.
        /// The virtual clock can exceed the requested stream rate. The sender
        /// must use the lower of the requested rate and the verified clock.
        pub fn resize_with_refresh(&self, points: (u32, u32), density: u32, refresh_hz: u32) -> Result<u32> {
            if !(30..=240).contains(&refresh_hz) {
                bail!("extended display refresh must be between 30 and 240 Hz");
            }
            let _serial = self.resize.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let mut error = std::ptr::null_mut();
            // SAFETY: The native owner is alive; out-pointer valid for the call.
            let actual = unsafe {
                oink_vdisplay_resize(
                    self.native.as_ptr(),
                    points.0,
                    points.1,
                    density,
                    refresh_hz,
                    &mut error,
                )
            };
            // SAFETY: Consume the optional owned native error string exactly once.
            let problem = unsafe { take_string(error) };
            if actual == 0 {
                bail!(problem.unwrap_or_else(|| "the extended display could not be resized".into()));
            }
            // SAFETY: The mode was verified under this same resize mutex.
            let actual_hz = unsafe { oink_vdisplay_refresh_rate(self.native.as_ptr()) };
            tracing::info!(
                display = self.id,
                requested_hz = refresh_hz,
                actual_hz,
                requested_density = density,
                actual_density = actual,
                backing_width = points.0 * actual,
                backing_height = points.1 * actual,
                "extended display mode verified"
            );
            Ok(actual_hz)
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
    /// Where Oink's own extended display stands. An error once it is dedicated no longer, and
    /// nothing while this Mac is too busy to tell.
    pub fn extended_display_place(display: u32) -> Result<Option<WindowRect>> {
        let mut r = NativeRect {
            x: 0.,
            y: 0.,
            width: 0.,
            height: 0.,
        };
        // SAFETY: A plain display id, and a rectangle that is written before the call returns.
        match unsafe { oink_vdisplay_place(display, &mut r) } {
            0 => bail!("the extended display is dedicated no longer"),
            1 => Ok(Some(WindowRect {
                x: r.x,
                y: r.y,
                width: r.width,
                height: r.height,
            })),
            _ => Ok(None),
        }
    }
    impl Drop for VirtualDisplay {
        fn drop(&mut self) {
            // SAFETY: This unique owner consumes the native retained handle.
            if !unsafe { oink_vdisplay_destroy(self.native.as_ptr()) } {
                tracing::warn!("the released extended display is still there");
            }
        }
    }

    /// Captures and encodes one whole display at `geometry.width × geometry.height`.
    pub fn start_display(
        display: u32,
        geometry: WindowGeometry,
        on_frame: FrameCallback,
        on_error: ErrorCallback,
    ) -> Result<CaptureSession> {
        if display == 0 {
            bail!("invalid display capture request");
        }
        start_capture(Target::Display(display), geometry, on_frame, on_error)
    }

    /// Capture one application window without its shadow or the system cursor.
    /// A static picture is retained for recovery, with no periodic video repeats.
    pub fn start_window(
        window: &WindowInfo,
        geometry: WindowGeometry,
        on_frame: FrameCallback,
        on_error: ErrorCallback,
    ) -> Result<CaptureSession> {
        if !window.valid() || geometry.rect != window.rect {
            bail!("invalid window capture request");
        }
        start_capture(Target::Window(window), geometry, on_frame, on_error)
    }

    enum Target<'a> {
        Display(u32),
        Window(&'a WindowInfo),
    }

    fn start_capture(
        target: Target<'_>,
        geometry: WindowGeometry,
        on_frame: FrameCallback,
        on_error: ErrorCallback,
    ) -> Result<CaptureSession> {
        if !geometry.valid() || !geometry.width.is_multiple_of(2) || !geometry.height.is_multiple_of(2) {
            bail!("invalid capture geometry");
        }
        let mut context = Box::new(CallbackContext {
            on_frame,
            on_error,
            clock: Mutex::new(None),
        });
        let mut error = std::ptr::null_mut();
        let callback = (&mut *context as *mut CallbackContext).cast();
        let geometry = native_geometry(geometry);
        // SAFETY: The boxed callback context has a stable address. Native startup
        // failure stops/revokes callbacks before returning, and success transfers
        // their lifetime to CaptureSession::drop.
        let raw = unsafe {
            match target {
                Target::Display(display) => {
                    oink_video_start_display(display, geometry, callback, frame_callback, error_callback, &mut error)
                }
                Target::Window(window) => oink_video_start_window(
                    window.id,
                    window.pid,
                    geometry,
                    callback,
                    frame_callback,
                    error_callback,
                    &mut error,
                ),
            }
        };
        // SAFETY: Consume the optional owned native error string exactly once.
        let problem = unsafe { take_string(error) };
        let native = NonNull::new(raw)
            .ok_or_else(|| anyhow::anyhow!(problem.unwrap_or_else(|| "video capture failed".into())))?;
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
        target_fps: u32,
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
                let (first_pts, first_instant, revision) = clock.get_or_insert_with(|| (pts_us, Instant::now(), 0));
                if *revision != geometry.revision {
                    *revision = geometry.revision;
                    // SAFETY: Pure native function of the verified frame dimensions.
                    let full_rate_bps = unsafe { oink_video_bitrate(geometry.width, geometry.height, 100, target_fps) };
                    tracing::info!(
                        revision = geometry.revision,
                        points_width = geometry.rect.width,
                        points_height = geometry.rect.height,
                        encoded_width = geometry.width,
                        encoded_height = geometry.height,
                        target_fps,
                        full_rate_bps,
                        "first encoded frame at display geometry"
                    );
                }
                let Some(elapsed) = pts_us.checked_sub(*first_pts) else {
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
pub(crate) use platform::CursorSampler;
// The desktop-independent filter includes just this window unless the
// caller explicitly requests overlay tracking with CaptureSession::look.
#[cfg(target_os = "macos")]
pub(crate) use platform::start_window as start_window_only;
#[cfg(target_os = "macos")]
pub(crate) fn start_sender_display(
    display: u32,
    geometry: WindowGeometry,
    on_frame: FrameCallback,
    on_error: ErrorCallback,
    _invalidate: Arc<dyn Fn() + Send + Sync>,
) -> Result<CaptureSession> {
    start_display(display, geometry, on_frame, on_error)
}
#[cfg(windows)]
pub use platform::observed_window as phone_window;
#[cfg(target_os = "macos")]
pub use platform::{
    CaptureSession, VirtualDisplay, absence, activate_window, application_icon_png, ensure_window_focus,
    extended_display_place, gather_dialog, is_extended_display, leave_full_screen, left_drag_point, monitors,
    move_window_to_display, observed_window, onto_stage, park_window, resize_window, restore_window, screenshot,
    shown_window, standing_windows, start_display, start_window, unminimize_window, window_at_point, window_focused,
    window_geometry, window_info, window_on, window_scale, window_takes, windows,
};
#[cfg(target_os = "macos")]
pub use platform::{phone_window, phone_window_focused};

#[cfg(windows)]
#[path = "capture/windows/mod.rs"]
mod platform;
#[cfg(windows)]
pub use platform::{
    CaptureSession, VirtualDisplay, absence, application_icon_png, display_key, ensure_window_focus,
    extended_display_place, gather_dialog, is_extended_display, leave_full_screen, left_drag_point,
    move_window_to_display, observed_window, onto_stage, park_window, resize_window, restore_window, shown_window,
    start_display, start_window, unminimize_window, window_at_point, window_geometry, window_info, window_on,
    window_scale, window_takes, windows,
};
#[cfg(windows)]
pub(crate) use platform::{CursorSampler, start_sender_display, start_window_only};
#[cfg(all(test, not(windows)))]
#[path = "capture/windows/encoder/bitstream.rs"]
mod windows_bitstream;
#[cfg(all(test, not(windows)))]
#[path = "capture/windows/cursor/pixels.rs"]
mod windows_cursor_pixels;
#[cfg(all(test, not(windows)))]
#[path = "capture/windows/convert/overlay.rs"]
mod windows_overlay;
#[cfg(all(test, not(windows)))]
#[path = "capture/windows/convert/pixels.rs"]
mod windows_pixels;
#[cfg(all(test, not(windows)))]
#[path = "capture/windows/window/placement.rs"]
mod windows_placement;
#[cfg(any(windows, test))]
#[path = "capture/windows/rate.rs"]
mod windows_rate;

/// What happened to the windows on an extended display as it closed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ReturnedWindows {
    pub moved: u32,
    /// Seen on the display but not moved.
    pub left: u32,
    pub outcome: ReturnOutcome,
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ReturnOutcome {
    Done,
    /// Mirrored, overlapping or unconfirmed: no window was touched from then on.
    NotDedicated,
    /// The time budget ran out; the rest is left to the OS.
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

#[cfg(not(any(target_os = "macos", windows)))]
mod unavailable {
    use super::*;
    mod no_display {
        use super::*;
        #[derive(Debug)]
        pub struct CaptureSession;
        impl CaptureSession {
            pub fn request_keyframe(&self) {}
            pub fn counters(&self) -> CaptureCounters {
                CaptureCounters::default()
            }
            pub fn set_bitrate_percent(&self, _: u32) -> Result<()> {
                bail!("display capture is available on macOS only")
            }
            pub fn set_frame_rate(&self, _: u32) -> Result<()> {
                bail!("display capture is available on macOS only")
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
            pub fn resize_with_density(&self, _: (u32, u32), _: u32) -> Result<()> {
                bail!("extended displays are available on macOS only")
            }
            pub fn resize_with_refresh(&self, _: (u32, u32), _: u32, _: u32) -> Result<u32> {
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
    }
    pub use no_display::*;
    pub fn windows() -> Result<Vec<WindowInfo>> {
        bail!("individual window capture is available on macOS only")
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
#[cfg(not(any(target_os = "macos", windows)))]
pub use unavailable::*;

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(target_os = "macos")]
    #[test]
    fn phone_does_not_encode_the_stage_manager_thumbnail_as_the_document() {
        unsafe extern "C" {
            fn oink_phone_frame_source(on_screen: bool, can_inspect: bool, focused: bool, hidden: bool) -> u32;
        }
        // SAFETY: A pure native decision on four booleans, no window access.
        let source = |s, a, f, h| unsafe { oink_phone_frame_source(s, a, f, h) };
        let [wait, server, document] = [0, 1, 2];
        assert_eq!(source(true, true, false, false), document);
        assert_eq!(source(false, true, false, false), document);
        assert_eq!(source(true, true, true, false), server);
        assert_eq!(source(true, false, false, false), server);
        assert_eq!(source(false, false, false, false), wait);
        assert_eq!(source(true, true, true, true), wait);
        assert_eq!(source(true, true, false, true), wait);
    }

    #[test]
    fn window_geometry_uses_physical_pixels_without_changing_input_points() {
        let mut window = WindowInfo {
            id: 42,
            pid: 300,
            app_name: "Editor".into(),
            title: String::new(),
            rect: WindowRect {
                x: -1450.,
                y: 75.,
                width: 1281.,
                height: 721.,
            },
        };
        for (density, pixels) in [(1., (1280, 720)), (2., (2562, 1442))] {
            let g = geometry_at_scale(&window, 11, density).unwrap();
            assert_eq!(g.rect, window.rect);
            assert_eq!(g.revision, 11);
            assert_eq!((g.width, g.height), pixels);
        }
        window.rect.width = 2560.;
        window.rect.height = 1440.;
        let g = geometry_at_scale(&window, 12, 2.).unwrap();
        assert_eq!((g.width, g.height), (3840, 2160));
        assert!(geometry_at_scale(&window, 12, 0.).is_none());
        assert!(geometry_at_scale(&window, 12, f64::NAN).is_none());
        assert!(geometry_at_scale(&window, 0, 2.).is_none());
        window.pid = 0;
        assert!(geometry_at_scale(&window, 12, 2.).is_none());
    }

    #[test]
    fn cursor_reports_only_points_inside_the_extended_display() {
        let rect = WindowRect {
            x: -1920.0,
            y: -100.0,
            width: 960.0,
            height: 540.0,
        };
        assert_eq!(normalized_cursor(rect, -1920.0, -100.0), Some((0, 0)));
        assert_eq!(normalized_cursor(rect, -1440.0, 170.0), Some((32768, 32768)));
        assert_eq!(normalized_cursor(rect, -960.0, 170.0), None);
        assert_eq!(normalized_cursor(rect, -1440.0, 440.0), None);
        assert_eq!(normalized_cursor(rect, -1920.25, 170.0), None);
        assert_eq!(normalized_cursor(rect, f64::NAN, 170.0), None);
    }
    #[cfg(target_os = "macos")]
    #[test]
    fn virtual_clock_can_run_ahead_without_raising_stream_fps() {
        unsafe extern "C" {
            fn oink_vdisplay_source_hz(fps: u32) -> u32;
        }
        for (fps, clock) in [
            (30, 30),
            (60, 60),
            (75, 121),
            (90, 121),
            (120, 121),
            (144, 144),
            (240, 240),
        ] {
            // SAFETY: Pure integer mapping for validated rates.
            assert_eq!(unsafe { oink_vdisplay_source_hz(fps) }, clock);
        }
    }
    #[cfg(target_os = "macos")]
    #[test]
    fn refresh_verification_accepts_fractional_rates_but_never_guesses_high_refresh() {
        unsafe extern "C" {
            fn oink_video_refresh_matches(reported: f64, requested: u32) -> bool;
        }
        // SAFETY: A pure comparison, independent of connected displays.
        unsafe {
            assert!(oink_video_refresh_matches(59.94, 60));
            assert!(oink_video_refresh_matches(143.98, 144));
            assert!(oink_video_refresh_matches(30.0, 30));
            assert!(oink_video_refresh_matches(0.0, 60));
            assert!(!oink_video_refresh_matches(0.0, 144));
            assert!(!oink_video_refresh_matches(60.0, 120));
            assert!(!oink_video_refresh_matches(f64::NAN, 60));
            assert!(!oink_video_refresh_matches(241.0, 241));
        }
    }
    #[cfg(target_os = "macos")]
    #[test]
    fn video_cadence_tracks_the_viewer_within_the_macroblock_budget() {
        unsafe extern "C" {
            fn oink_video_capped_fps(width: u32, height: u32, fps: u32) -> u32;
            fn oink_video_frame_duration(pts_us: u64, previous_us: u64, fps: u32) -> u64;
            fn oink_video_fresh_slot(pts_us: u64, previous_slot_us: u64, fps: u32) -> u64;
        }
        // SAFETY: Pure native geometry and timing calculations.
        unsafe {
            assert_eq!(oink_video_capped_fps(2560, 1440, 144), 144);
            assert_eq!(oink_video_capped_fps(2560, 1440, 165), 144);
            assert_eq!(oink_video_capped_fps(3840, 2160, 144), 64);
            assert_eq!(oink_video_capped_fps(3840, 2160, 60), 60);
            assert_eq!(oink_video_capped_fps(1920, 1080, 240), 240);
            assert_eq!(oink_video_capped_fps(1920, 1080, 29), 0);
            for fps in [30, 50, 59, 60, 75, 120, 144, 165, 240] {
                let period = 1_000_000 / u64::from(fps);
                assert_eq!(oink_video_frame_duration(100_000, 0, fps), period);
                let mut previous = 0;
                for tick in 0..2 * u64::from(fps) {
                    let pts = 1_000_000 + tick * 500_000 / u64::from(fps);
                    let slot = oink_video_fresh_slot(pts, previous, fps);
                    assert_eq!(slot != 0, tick % 2 == 0, "fps={fps} tick={tick}");
                    if slot != 0 {
                        previous = slot;
                    }
                }
            }
        }
    }
    #[cfg(target_os = "macos")]
    #[test]
    fn resume_after_a_long_capture_pause_restarts_the_frame_cadence() {
        unsafe extern "C" {
            fn oink_video_frame_duration(pts_us: u64, previous_us: u64, fps: u32) -> u64;
        }
        // SAFETY: This pure native timing helper has no pointers or capture side effects.
        unsafe {
            assert_eq!(oink_video_frame_duration(100_000, 0, 60), 16_666);
            assert_eq!(oink_video_frame_duration(116_670, 100_000, 60), 16_670);
            assert_eq!(oink_video_frame_duration(15_100_000, 100_000, 60), 16_666);
        }
    }
    #[cfg(target_os = "macos")]
    #[test]
    fn pictures_of_a_120_hz_display_leave_at_60_fps() {
        unsafe extern "C" {
            fn oink_video_fresh_slot(pts_us: u64, previous_slot_us: u64, fps: u32) -> u64;
        }
        // SAFETY: A pure native function of two integers.
        let reserve = |now, previous| unsafe { oink_video_fresh_slot(now, previous, 60) };
        assert_eq!(reserve(100_000, 0), 100_000);
        assert_eq!(reserve(108_333, 100_000), 0);
        assert_eq!(reserve(116_667, 100_000), 116_666);
        // A 60 Hz picture can arrive early, but another one cannot accumulate the allowance.
        let early = reserve(115_000, 100_000);
        assert_eq!(early, 116_666);
        assert_eq!(reserve(130_000, early), 0);
        assert_eq!(reserve(133_333, early), 133_332);
        assert_eq!(reserve(113_000, 100_000), 0);
        // Every 120 Hz refresh carries a new picture: one in two is sent, evenly.
        let mut previous = 0;
        let mut sent = Vec::new();
        for refresh in 0..24u64 {
            let pts = 1_000_000 + refresh * 1_000_000 / 120;
            let slot = reserve(pts, previous);
            if slot != 0 {
                sent.push(slot - previous);
                previous = slot;
            }
        }
        assert_eq!(sent.len(), 12);
        assert!(sent[1..].iter().all(|gap| (16_666..=16_667).contains(gap)), "{sent:?}");
    }
    #[cfg(target_os = "macos")]
    #[test]
    fn late_drag_callbacks_do_not_move_the_next_refresh_deadline() {
        unsafe extern "C" {
            fn oink_video_fresh_slot(pts_us: u64, previous_slot_us: u64, fps: u32) -> u64;
        }
        // SAFETY: Pure timing logic.
        let reserve = |now, previous| unsafe { oink_video_fresh_slot(now, previous, 60) };
        let mut previous = 1_000_000;
        for i in 1..=300 {
            let at = 1_000_000 + i * 1_000_000 / 60 + if i % 8 == 0 { 4000 } else { 0 };
            previous = reserve(at, previous);
            assert_ne!(previous, 0, "missed refresh {i}");
        }
        let after_idle = previous + 250_000;
        assert_eq!(reserve(after_idle, previous), after_idle);
        assert_eq!(reserve(after_idle + 8333, after_idle), 0);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn independent_windows_keep_the_last_good_picture_and_stage_the_first_resized_frame() {
        unsafe extern "C" {
            fn oink_video_sample_action(status: i32, window: bool, configuring: bool, empty_content: bool) -> u32;
        }
        // SCFrameStatus values from ScreenCaptureKit's SCStream.h.
        let [complete, idle, blank, suspended, started, stopped] = [0, 1, 2, 3, 4, 5];
        let [skip, clear, hold, cache, submit] = [0, 1, 2, 3, 4];
        // SAFETY: Pure native decision with no pointers or screen access.
        let action = |s, w, c, e| unsafe { oink_video_sample_action(s, w, c, e) };
        for status in [blank, suspended] {
            assert_eq!(action(status, true, false, false), hold);
            assert_eq!(action(status, false, false, false), clear);
        }
        for status in [started, complete] {
            assert_eq!(action(status, true, false, true), hold);
            assert_eq!(action(status, true, true, true), hold);
            assert_eq!(action(status, true, true, false), cache);
            assert_eq!(action(status, false, true, false), cache);
            assert_eq!(action(status, true, false, false), submit);
        }
        for window in [true, false] {
            assert_eq!(action(idle, window, false, false), skip);
            assert_eq!(action(stopped, window, false, false), clear);
            assert_eq!(action(-1, window, false, false), skip);
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn independent_windows_ignore_only_padding_not_a_single_changed_pixel() {
        unsafe extern "C" {
            fn oink_window_plane_equal(
                a: *const u8,
                a_stride: usize,
                b: *const u8,
                b_stride: usize,
                bytes: usize,
                rows: usize,
            ) -> bool;
        }
        let same = |a: &[u8], a_stride, b: &[u8], b_stride, width, rows| {
            assert!(a.len() >= a_stride * rows && b.len() >= b_stride * rows);
            // SAFETY: Both slices contain the indicated rows. The native function
            // rejects invalid strides and reads no bytes beyond the active width.
            unsafe { oink_window_plane_equal(a.as_ptr(), a_stride, b.as_ptr(), b_stride, width, rows) }
        };
        let reference = [16; 96];
        // Y and interleaved UV have the same active byte width but different heights.
        for rows in [4, 2] {
            for stride in [16, 24] {
                let mut sample = [255; 96];
                for row in 0..rows {
                    sample[row * stride..row * stride + 16].fill(16);
                }
                assert!(same(&reference, 16, &sample, stride, 16, rows));
                sample[(rows - 1) * stride + 15] = 17;
                assert!(!same(&reference, 16, &sample, stride, 16, rows));
            }
        }
        assert!(!same(&reference, 16, &reference, 16, 17, 4));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn keepalives_yield_to_encoder_work_and_recovery_does_not_wait_for_idle() {
        unsafe extern "C" {
            fn oink_video_repeat_due(elapsed_us: u64, in_flight: u32, keyframe: bool, independent: bool) -> bool;
        }
        // SAFETY: Pure native pacing calculation with no pointers.
        unsafe {
            assert!(!oink_video_repeat_due(249_999, 0, false, false));
            assert!(oink_video_repeat_due(250_000, 0, false, false));
            assert!(!oink_video_repeat_due(250_000, 1, false, false));
            assert!(!oink_video_repeat_due(250_000, 2, true, false));
            assert!(oink_video_repeat_due(16_667, 0, true, false));
            assert!(!oink_video_repeat_due(u64::MAX, 0, false, true));
            assert!(!oink_video_repeat_due(250_000, 1, true, true));
            assert!(oink_video_repeat_due(1, 0, true, true));
        }
    }
    #[cfg(target_os = "macos")]
    #[test]
    fn virtual_display_accepts_portrait_and_ultrawide_within_the_4k_budget() {
        unsafe extern "C" {
            fn oink_video_valid_pixels(width: u32, height: u32) -> bool;
        }
        // SAFETY: Pure native bounds check on untrusted dimensions.
        unsafe {
            assert!(oink_video_valid_pixels(3840, 2160));
            assert!(oink_video_valid_pixels(2160, 3840));
            assert!(oink_video_valid_pixels(4096, 2024));
            assert!(!oink_video_valid_pixels(4096, 2026));
            assert!(!oink_video_valid_pixels(4098, 1000));
            assert!(!oink_video_valid_pixels(u32::MAX, u32::MAX));
        }
    }
    #[cfg(target_os = "macos")]
    #[test]
    fn bitrate_follows_the_60_fps_picture_size_within_lan_bounds() {
        unsafe extern "C" {
            fn oink_video_bitrate(width: u32, height: u32, percent: u32, fps: u32) -> i64;
        }
        // SAFETY: A pure native function of four integers.
        unsafe {
            assert_eq!(oink_video_bitrate(640, 400, 100, 60), 6_000_000);
            assert_eq!(oink_video_bitrate(1280, 720, 100, 60), 6_912_000);
            assert_eq!(oink_video_bitrate(1920, 1080, 100, 60), 15_552_000);
            assert_eq!(oink_video_bitrate(2560, 1384, 100, 60), 26_572_800);
            assert_eq!(oink_video_bitrate(3840, 2160, 100, 60), 45_000_000);
        }
    }
    #[cfg(target_os = "macos")]
    #[test]
    fn bitrate_percentage_scales_the_bounded_target_at_each_size() {
        unsafe extern "C" {
            fn oink_video_bitrate(width: u32, height: u32, percent: u32, fps: u32) -> i64;
        }
        // SAFETY: This calculation never creates a display or encoder.
        unsafe {
            assert_eq!(oink_video_bitrate(2560, 1440, 49, 60), 0);
            assert_eq!(oink_video_bitrate(2560, 1440, 101, 60), 0);
            assert_eq!(oink_video_bitrate(2560, 1440, 50, 60), 13_824_000);
            assert_eq!(oink_video_bitrate(2560, 1440, 75, 60), 20_736_000);
            assert_eq!(oink_video_bitrate(3840, 2160, 75, 60), 33_750_000);
            assert_eq!(oink_video_bitrate(640, 400, 75, 60), 4_500_000);
            assert_eq!(oink_video_bitrate(2560, 1440, 100, 30), 13_824_000);
            assert_eq!(oink_video_bitrate(2560, 1440, 100, 120), 41_472_000);
            assert_eq!(oink_video_bitrate(2560, 1440, 75, 120), 31_104_000);
            assert_eq!(oink_video_bitrate(2560, 1440, 50, 144), 23_500_800);
            assert_eq!(oink_video_bitrate(2560, 1440, 100, 0), 0);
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
    fn an_unconfirmed_display_is_neither_captured_nor_given_up() {
        // The test harness never services the main queue, so the check times
        // out: unknown counts as not dedicated, and the late block owns its storage.
        assert!(!is_extended_display(1));
        assert!(!is_extended_display(0));
        assert!(matches!(extended_display_place(1), Ok(None)));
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
