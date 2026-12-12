//! Shows a received extended display on Windows: hardware H.264 decoding and
//! a swap chain that takes each picture as soon as it is decoded. Nothing is
//! held back for smoothness. When frames arrive faster than they can be
//! shown, all are decoded and only the newest is shown.
//!
//! The picture lives in its own child window on top of the viewer's web
//! content, so the web page can never draw over it: hide it to show the page.

use std::sync::Arc;
use std::time::Instant;

#[cfg(windows)]
mod windows;

/// One encoded frame, in decoding order after the one submitted before it.
#[derive(Clone, Debug)]
pub struct Frame {
    /// An Annex-B H.264 access unit; a keyframe carries its parameter sets.
    pub data: Vec<u8>,
    pub rtp_timestamp: u32,
    pub keyframe: bool,
    /// Picture size in pixels, as the stream declares it.
    pub width: u32,
    pub height: u32,
    /// Arrival of the frame's first and last packets.
    pub first_packet: Instant,
    pub completed: Instant,
}

#[cfg(any(windows, test))]
fn effective_hz(hz: u32) -> u32 {
    if (30..=240).contains(&hz) { hz } else { 60 }
}

/// Media Foundation uses 100 ns units. Give the decoder the actual variable
/// cadence of the RTP stream, keeping sample times strictly increasing even
/// across a restart or a wrapped timestamp. No playback timer is involved.
#[cfg(any(windows, test))]
#[derive(Default)]
struct SampleClock {
    last_rtp: Option<u32>,
    time: i64,
}

#[cfg(any(windows, test))]
impl SampleClock {
    fn advance(&mut self, timestamp: u32, refresh_hz: u32) -> (i64, i64) {
        let previous = self.last_rtp.replace(timestamp);
        let duration = match previous.map(|last| timestamp.wrapping_sub(last)) {
            Some(ticks @ 1..=90_000) => (i64::from(ticks) * 10_000_000 + 45_000) / 90_000,
            _ => 10_000_000 / i64::from(effective_hz(refresh_hz)),
        };
        if previous.is_some() {
            self.time += duration;
        }
        (self.time, duration)
    }
}

/// A rectangle in the viewer window's client area, in physical pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

/// A cursor image in top-down, premultiplied BGRA, with its hot spot in image pixels.
#[derive(Clone, Debug)]
pub struct CursorBitmap {
    pub width: u16,
    pub height: u16,
    pub hot_x: u16,
    pub hot_y: u16,
    pub bgra: Arc<[u8]>,
}

/// The source cursor's hot spot in the displayed picture, in normalized coordinates.
#[derive(Clone, Debug)]
pub struct CursorOverlay {
    pub x: u16,
    pub y: u16,
    pub bitmap: Arc<CursorBitmap>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    /// A decoded picture became the window's current one. It was handed to the
    /// swap chain unless the window has no area to draw into just now.
    Presented {
        width: u32,
        height: u32,
        rtp_timestamp: u32,
    },
    /// The decoder lost its place: frames are dropped until a keyframe arrives.
    KeyframeNeeded,
    /// Presentation ended and cannot resume.
    Failed(String),
}

/// Called on the presentation thread: hand the event on and return.
pub type EventCallback = Arc<dyn Fn(Event) + Send + Sync>;

/// Time spent in one stage, summed over the pictures of a statistics window
/// (the presented ones unless a field says otherwise).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Span {
    pub total_us: u64,
    pub max_us: u64,
}

impl Span {
    #[cfg_attr(not(windows), allow(dead_code))]
    fn add(&mut self, from: Instant, to: Instant) {
        let micros = to.saturating_duration_since(from).as_micros() as u64;
        self.total_us += micros;
        self.max_us = self.max_us.max(micros);
    }

    /// Mean in milliseconds over `count` pictures.
    pub fn mean_ms(&self, count: u64) -> f64 {
        if count == 0 {
            0.0
        } else {
            self.total_us as f64 / count as f64 / 1000.0
        }
    }

    pub fn max_ms(&self) -> f64 {
        self.max_us as f64 / 1000.0
    }
}

/// What happened since the statistics were last taken.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Stats {
    /// Frames handed to [`Presenter::submit`].
    pub submitted: u64,
    /// Frames discarded while waiting for a keyframe.
    pub dropped: u64,
    pub decoded: u64,
    pub presented: u64,
    /// Sizes in physical pixels of the last picture submitted to the swap chain.
    pub picture: (u32, u32),
    pub client: (u32, u32),
    pub destination: (u32, u32),
    /// Pictures for which the video processor had to resample the image.
    pub scaled: u64,
    /// Decoded pictures replaced by a newer one before they were shown.
    pub superseded: u64,
    /// The most frames the decoder held without returning a picture. Above
    /// zero, every picture is shown at least one frame late.
    pub decoder_held_max: u64,
    /// First packet to last packet of a presented picture.
    pub receive: Span,
    /// Last packet to the start of decoding.
    pub queue: Span,
    /// Decoding one frame, over the `decoded` pictures.
    pub decode: Span,
    /// Decoded to handed to the swap chain.
    pub present: Span,
    /// First packet to handed to the swap chain.
    pub total: Span,
}

impl Stats {
    #[cfg_attr(not(windows), allow(dead_code))]
    fn record_picture(&mut self, picture: (u32, u32), client: (u32, u32)) {
        let target = fit(picture, client);
        self.picture = picture;
        self.client = client;
        self.destination = (target.width as u32, target.height as u32);
        self.scaled += u64::from(self.destination != picture);
        self.presented += 1;
    }
}

/// The hidden picture window inside a viewer window, before anything is shown in it.
pub struct Window {
    #[cfg(windows)]
    inner: windows::PictureWindow,
}

impl std::fmt::Debug for Window {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Window").finish_non_exhaustive()
    }
}

impl Window {
    /// Creates the picture window as a child of the window `parent` (an
    /// `HWND`). Call on the thread that owns `parent`; it returns at once.
    #[cfg(windows)]
    pub fn create(parent: isize) -> anyhow::Result<Self> {
        Ok(Self {
            inner: windows::PictureWindow::create(parent)?,
        })
    }

    #[cfg(not(windows))]
    pub fn create(_parent: isize) -> anyhow::Result<Self> {
        anyhow::bail!("native presentation is available on Windows only")
    }
}

/// Decodes and shows one stream in a picture window. Dropping it stops the
/// stream and closes the window without waiting for either.
pub struct Presenter {
    #[cfg(windows)]
    inner: windows::Presenter,
}

impl std::fmt::Debug for Presenter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Presenter").finish_non_exhaustive()
    }
}

impl Presenter {
    /// Starts the decoding pipeline behind `window` and waits until it is
    /// ready. Fails when this machine cannot decode H.264 on its GPU or
    /// present to the window, so the caller can show the stream another way.
    ///
    /// Must not run on the thread that owns the window: the graphics system
    /// may message the window while the pipeline starts, and that thread has
    /// to keep answering. Such a call is refused.
    #[cfg(windows)]
    pub fn start(window: Window, on_event: EventCallback) -> anyhow::Result<Self> {
        Ok(Self {
            inner: windows::Presenter::start(window.inner, on_event)?,
        })
    }

    #[cfg(not(windows))]
    pub fn start(_window: Window, _on_event: EventCallback) -> anyhow::Result<Self> {
        anyhow::bail!("native presentation is available on Windows only")
    }

    /// Queues a frame for decoding. Never blocks.
    pub fn submit(&self, frame: Frame) {
        #[cfg(windows)]
        self.inner.submit(frame);
        #[cfg(not(windows))]
        drop(frame);
    }

    /// The monitor hosting this viewer may change without resizing it.
    pub fn set_refresh_hz(&self, hz: u32) {
        #[cfg(windows)]
        self.inner.set_refresh_hz(hz);
        #[cfg(not(windows))]
        let _ = hz;
    }

    /// Report zero until the monitor's current display mode is known.
    pub fn refresh_hz(&self) -> u32 {
        #[cfg(windows)]
        return self.inner.refresh_hz();
        #[cfg(not(windows))]
        0
    }

    /// Whether this viewer can draw a cursor independently of the video.
    pub fn cursor_available(&self) -> bool {
        #[cfg(windows)]
        return self.inner.cursor_available();
        #[cfg(not(windows))]
        false
    }

    /// Replaces the pending cursor update, or hides the separate cursor with `None`.
    pub fn set_cursor(&self, cursor: Option<CursorOverlay>) {
        #[cfg(windows)]
        self.inner.set_cursor(cursor);
        #[cfg(not(windows))]
        drop(cursor);
    }

    /// Moves the picture window to `rect`, above the viewer's other content,
    /// and shows or hides it there. Place it as soon as the rectangle is
    /// known, hidden if need be: pictures are drawn at the window's size
    /// whether or not it is visible. Never blocks.
    pub fn place(&self, rect: Rect, visible: bool) {
        #[cfg(windows)]
        self.inner.place(rect, visible);
        #[cfg(not(windows))]
        let _ = (rect, visible);
    }

    /// Reveal controls below this many rows of the picture window. The swap
    /// chain stays at full resolution; `None` removes the clip.
    pub fn clip_height(&self, height: Option<i32>) {
        #[cfg(windows)]
        self.inner.clip_height(height);
        #[cfg(not(windows))]
        let _ = height;
    }

    /// Hides the picture window where it is. Decoding continues. Never blocks.
    pub fn hide(&self) {
        #[cfg(windows)]
        self.inner.hide();
    }

    /// Returns and resets the statistics window.
    pub fn take_stats(&self) -> Stats {
        #[cfg(windows)]
        return self.inner.take_stats();
        #[cfg(not(windows))]
        Stats::default()
    }
}

/// Both handles move between the viewer's threads.
const _: fn() = || {
    fn shared<T: Send + Sync>() {}
    shared::<Window>();
    shared::<Presenter>();
};

/// The largest rectangle of the picture's shape centred in `(width, height)`.
#[cfg_attr(not(windows), allow(dead_code))]
fn fit(picture: (u32, u32), (width, height): (u32, u32)) -> Rect {
    if picture.0 == 0 || picture.1 == 0 || width == 0 || height == 0 {
        return Rect {
            x: 0,
            y: 0,
            width: width as i32,
            height: height as i32,
        };
    }
    let (pw, ph) = (u64::from(picture.0), u64::from(picture.1));
    let (w, h) = (u64::from(width), u64::from(height));
    // Compare the shapes exactly; a picture of the area's shape fills it.
    let (fw, fh) = if pw * h >= ph * w {
        (w, (w * ph + pw / 2) / pw)
    } else {
        ((h * pw + ph / 2) / ph, h)
    };
    let (fw, fh) = (fw.clamp(1, w) as i32, fh.clamp(1, h) as i32);
    Rect {
        x: (width as i32 - fw) / 2,
        y: (height as i32 - fh) / 2,
        width: fw,
        height: fh,
    }
}

#[cfg(any(windows, test))]
fn cursor_origin(rect: Rect, position: (u16, u16), hot_spot: (u16, u16)) -> (i32, i32) {
    let offset = |value: u16, extent: i32| (i64::from(value) * i64::from(extent) / 65_536) as i32;
    (
        rect.x + offset(position.0, rect.width) - i32::from(hot_spot.0),
        rect.y + offset(position.1, rect.height) - i32::from(hot_spot.1),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn sample_times_follow_rtp_across_refresh_changes_and_wraps() {
        let mut clock = SampleClock::default();
        let start = u32::MAX - 374;
        assert_eq!(clock.advance(start, 120), (0, 83_333));
        assert_eq!(clock.advance(375, 120), (83_333, 83_333));
        assert_eq!(clock.advance(1000, 144), (152_777, 69_444));
        // The sender can lower its frame rate without changing the monitor.
        assert_eq!(clock.advance(2500, 144), (319_444, 166_667));
        // Duplicate and discontinuous timestamps must not collide with held metadata.
        assert_eq!(clock.advance(2500, 240), (361_110, 41_666));
        assert_eq!(clock.advance(1000, 0), (527_776, 166_666));
    }

    #[test]
    fn a_picture_of_the_areas_shape_fills_it_and_others_are_centred() {
        let full = |width, height| Rect {
            x: 0,
            y: 0,
            width,
            height,
        };
        assert_eq!(fit((1600, 900), (1600, 900)), full(1600, 900));
        assert_eq!(fit((1920, 1080), (1280, 720)), full(1280, 720));
        assert_eq!(
            fit((1920, 1080), (2560, 1600)),
            Rect {
                x: 0,
                y: 80,
                width: 2560,
                height: 1440
            }
        );
        assert_eq!(
            fit((1080, 1920), (1920, 1080)),
            Rect {
                x: 656,
                y: 0,
                width: 608,
                height: 1080
            }
        );
        // Nothing to fit, or nowhere to fit it: the whole area.
        assert_eq!(fit((0, 0), (640, 360)), full(640, 360));
        assert_eq!(fit((640, 360), (0, 0)), full(0, 0));
        // An extreme shape still occupies at least one pixel.
        assert_eq!(fit((10_000, 1), (100, 100)).height, 1);
    }

    #[test]
    fn the_cursor_hot_spot_stays_inside_the_fitted_picture() {
        let fitted = fit((1920, 1080), (2560, 1600));
        assert_eq!(cursor_origin(fitted, (0, 0), (5, 6)), (-5, 74));
        assert_eq!(cursor_origin(fitted, (32768, 32768), (5, 6)), (1275, 794));
        assert_eq!(cursor_origin(fitted, (u16::MAX, u16::MAX), (0, 0)), (2559, 1519));
        assert_eq!(cursor_origin(fit((1080, 1920), (1920, 1080)), (0, 0), (0, 0)), (656, 0));
    }

    #[test]
    fn presentation_counts_resampling_but_not_letterboxing() {
        let mut stats = Stats::default();
        stats.record_picture((2560, 1440), (2560, 1440));
        stats.record_picture((2560, 1440), (2560, 1600));
        assert_eq!((stats.presented, stats.scaled), (2, 0));
        stats.record_picture((1920, 1080), (2560, 1600));
        assert_eq!((stats.presented, stats.scaled), (3, 1));
        assert_eq!(stats.picture, (1920, 1080));
        assert_eq!(stats.client, (2560, 1600));
        assert_eq!(stats.destination, (2560, 1440));
    }

    #[test]
    fn spans_report_mean_and_maximum_in_milliseconds() {
        let start = Instant::now();
        let mut span = Span::default();
        span.add(start, start + Duration::from_micros(1500));
        span.add(start, start + Duration::from_micros(500));
        // A clock that appears to run backwards counts as no time.
        span.add(start + Duration::from_millis(1), start);
        assert_eq!((span.mean_ms(4), span.max_ms()), (0.5, 1.5));
        assert_eq!(Span::default().mean_ms(0), 0.0);
    }

    #[cfg(not(windows))]
    #[test]
    fn other_systems_report_that_they_cannot_present() {
        assert!(Window::create(0).is_err());
    }
}
