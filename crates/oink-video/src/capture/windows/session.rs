//! One worker owns the screen capture session, color conversion and the MFTs. Only
//! the most recent raw image is retained. A reference frame is never skipped
//! after encoding unless the next picture is forced to be an IDR.
mod window;

pub use window::start_window;
pub(crate) use window::start_window_only;

use super::{
    CursorSampler,
    convert::Converter,
    duplication::{self, Desktop, DesktopState},
    encoder::{self, Encoder},
    rect, target,
    timer::TimerPeriod,
};
use crate::capture::{
    CaptureCounters, EncodedFrame, ErrorCallback, FrameCallback, WindowGeometry, WindowRect, windows_rate,
};
use crate::cursor::{CursorOwner, CursorSample};
use anyhow::{Context, Result, anyhow, ensure};
use std::{
    sync::{
        Arc, Condvar, Mutex, MutexGuard,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};
use windows::Win32::{
    Graphics::Direct3D11::{ID3D11Device, ID3D11Texture2D},
    Media::MediaFoundation::{MF_VERSION, MFSTARTUP_LITE, MFShutdown, MFStartup},
    System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize, RoUninitialize},
};

const IDLE: Duration = Duration::from_millis(250);
const WATCH: Duration = Duration::from_millis(160);
const DESKTOP_POLL: Duration = Duration::from_millis(75);
const REOPEN: Duration = Duration::from_secs(4);
const STOP: Duration = Duration::from_secs(3);
const DISPLAY: &str = "the extended display";

#[derive(Default)]
struct PictureWait {
    since: Option<Instant>,
    retried: bool,
    first_frame_timeout: bool,
}

impl PictureWait {
    /// The deadline spans failed acquisitions and replacements of the
    /// capture session. An idle desktop with a cached image needs neither.
    fn retry(&mut self, now: Instant, source: &str) -> Result<bool> {
        let elapsed = now.saturating_duration_since(*self.since.get_or_insert(now));
        ensure!(elapsed < REOPEN, "{source} did not supply a picture");
        if !self.retried && elapsed >= REOPEN / 2 {
            self.retried = true;
            return Ok(true);
        }
        Ok(false)
    }
}

fn count_picture(stats: &mut CaptureCounters, accumulated: u32, encoder_late: bool) {
    stats.screen_frames += u64::from(accumulated);
    if encoder_late {
        stats.encoder_busy += u64::from(accumulated.saturating_sub(1));
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

pub(super) struct Media;

impl Media {
    pub(super) fn start() -> Result<Self> {
        // SAFETY: an owned capture worker initializes WinRT and COM once and balances
        // both services after all device and transform handles are released.
        unsafe {
            RoInitialize(RO_INIT_MULTITHREADED)?;
            if let Err(error) = MFStartup(MF_VERSION, MFSTARTUP_LITE) {
                RoUninitialize();
                return Err(error.into());
            }
        }
        Ok(Self)
    }
}

impl Drop for Media {
    fn drop(&mut self) {
        // SAFETY: balances the successful calls on this same thread.
        unsafe {
            let _ = MFShutdown();
            RoUninitialize();
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
struct Config {
    geometry: WindowGeometry,
    fps: u32,
    percent: u32,
    embedded: bool,
    /// Always true for a display.
    visible: bool,
}

impl Config {
    fn size(&self) -> (u32, u32) {
        (self.geometry.width, self.geometry.height)
    }

    fn rate(&self) -> Result<u32> {
        ensure!(self.geometry.valid(), "invalid capture geometry");
        windows_rate::capped_fps(self.size(), self.fps).context("invalid capture rate or dimensions")
    }

    fn interval(&self) -> Result<Duration> {
        Ok(Duration::from_micros(1_000_000 / u64::from(self.rate()?)))
    }
}

/// When the next picture may leave. A late worker skips pictures and does not
/// catch up.
fn next_due(due: Instant, started: Instant, interval: Duration) -> Instant {
    if started > due + interval {
        started + interval
    } else {
        due + interval
    }
}

struct Shared {
    settings: Mutex<Config>,
    wake: Condvar,
    keyframe: AtomicBool,
    stopped: AtomicBool,
    counters: Mutex<CaptureCounters>,
    bounds: Mutex<Option<(WindowRect, Instant)>>,
}

impl Shared {
    fn new(settings: Config) -> Self {
        Self {
            settings: Mutex::new(settings),
            wake: Condvar::new(),
            keyframe: AtomicBool::new(true),
            stopped: AtomicBool::new(false),
            counters: Mutex::default(),
            bounds: Mutex::new(None),
        }
    }

    fn wait(&self, settings: Config, delay: Duration) {
        let _ = self.wake.wait_timeout_while(lock(&self.settings), delay, |current| {
            *current == settings && !self.stopped.load(Ordering::Acquire) && !self.keyframe.load(Ordering::Acquire)
        });
    }

    fn stop(&self) {
        self.stopped.store(true, Ordering::Release);
        self.wake.notify_all();
    }
}

pub struct CaptureSession {
    shared: Arc<Shared>,
    done: Mutex<mpsc::Receiver<()>>,
    /// For the worker's waits and for the sender's pacer and pointer poll.
    _timer: Option<TimerPeriod>,
}

impl std::fmt::Debug for CaptureSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CaptureSession").finish_non_exhaustive()
    }
}

impl CaptureSession {
    pub(crate) fn confirmed_bounds(&self) -> Option<WindowRect> {
        let (bounds, refreshed) = (*lock(&self.shared.bounds))?;
        (!self.shared.stopped.load(Ordering::Acquire) && refreshed.elapsed() < WATCH * 3).then_some(bounds)
    }

    pub fn counters(&self) -> CaptureCounters {
        *lock(&self.shared.counters)
    }

    pub fn request_keyframe(&self) {
        self.shared.keyframe.store(true, Ordering::Release);
        self.shared.wake.notify_one();
    }

    pub fn set_frame_rate(&self, fps: u32) -> Result<()> {
        ensure!((30..=240).contains(&fps), "invalid display frame rate");
        lock(&self.shared.settings).fps = fps;
        self.shared.wake.notify_one();
        Ok(())
    }

    pub fn set_bitrate_percent(&self, percent: u32) -> Result<()> {
        ensure!((50..=100).contains(&percent), "invalid bitrate percentage");
        lock(&self.shared.settings).percent = percent;
        self.shared.wake.notify_one();
        Ok(())
    }

    pub fn resize(&self, geometry: WindowGeometry) -> Result<()> {
        let mut settings = lock(&self.shared.settings);
        let next = Config { geometry, ..*settings };
        next.rate()?;
        *settings = next;
        self.request_keyframe();
        Ok(())
    }

    /// Pause encoding for a hidden application window. Showing it again
    /// immediately refreshes the latest image, including a static picture.
    pub fn set_window_visible(&self, visible: bool) {
        lock(&self.shared.settings).visible = visible;
        self.request_keyframe();
    }

    /// The worker looks by itself for what opens over its window.
    pub fn look(&self, _: Duration) {}

    pub(crate) fn set_embedded_cursor(&self, embedded: bool) -> Result<()> {
        lock(&self.shared.settings).embedded = embedded;
        self.request_keyframe();
        Ok(())
    }
}

impl Drop for CaptureSession {
    fn drop(&mut self) {
        self.shared.stop();
        // Do not stall the agent on a broken graphics driver. All native
        // resources and callback Arcs are owned by the worker until it exits.
        let _ = lock(&self.done).recv_timeout(STOP);
    }
}

struct Pipeline {
    encoder: Encoder,
    converter: Converter,
    hardware: bool,
    output: (u32, u32),
    fps: u32,
    bps: u32,
    first: bool,
}

impl Pipeline {
    fn new(device: &ID3D11Device, input: (u32, u32), config: Config, hardware: bool) -> Result<Self> {
        let output = config.size();
        let fps = config.rate()?;
        let bps = windows_rate::bitrate(output, fps, config.percent);
        let encoder = Encoder::new(device, output, fps, bps, hardware)?;
        let converter = Converter::new(device, input, output, hardware)?;
        tracing::info!(hardware, ?input, ?output, fps, bps, "video pipeline started");
        Ok(Self {
            encoder,
            converter,
            hardware,
            output,
            fps,
            bps,
            first: true,
        })
    }

    fn encode(
        &mut self,
        input: Option<&ID3D11Texture2D>,
        cursor: Option<&CursorSample>,
        keyframe: bool,
        shared: &Shared,
        repeated: bool,
    ) -> Result<Vec<u8>> {
        let sample = self.converter.sample_with_cursor(input, cursor)?;
        {
            let mut stats = lock(&shared.counters);
            stats.target_fps = u64::from(self.fps);
            stats.target_bps = u64::from(self.bps);
            stats.submitted += 1;
            stats.repeated += u64::from(repeated);
        }
        let data = self.encoder.encode(&sample, keyframe || self.first);
        if data.is_err() {
            lock(&shared.counters).encoder_dropped += 1;
        }
        self.first = false;
        data
    }
}

/// Encodes one picture after the other, of a display or of a single window, and
/// hands them to the sender.
struct Publisher {
    shared: Arc<Shared>,
    on_frame: FrameCallback,
    pipeline: Option<Pipeline>,
    device: ID3D11Device,
    input: (u32, u32),
    /// A still display repeats its picture, so a longer gap means that the
    /// stream was interrupted. A still window sends nothing.
    repeats: bool,
    try_hardware: bool,
    last_geometry: Option<WindowGeometry>,
    last_frame: Option<Instant>,
    encoder_late: bool,
}

/// A picture that has yet to pass the last checks.
struct Encoded {
    data: Vec<u8>,
    timestamp: Instant,
    elapsed: Duration,
    interval: Duration,
}

impl Publisher {
    fn new(
        shared: Arc<Shared>,
        on_frame: FrameCallback,
        device: ID3D11Device,
        input: (u32, u32),
        repeats: bool,
    ) -> Self {
        Self {
            shared,
            on_frame,
            pipeline: None,
            device,
            input,
            repeats,
            try_hardware: true,
            last_geometry: None,
            last_frame: None,
            encoder_late: false,
        }
    }

    fn prepare(&mut self, config: Config) -> Result<()> {
        let fps = config.rate()?;
        if let Some(pipe) = self.pipeline.as_mut()
            && pipe.output == config.size()
            && pipe.fps == fps
        {
            let bps = windows_rate::bitrate(pipe.output, fps, config.percent);
            if bps == pipe.bps {
                return Ok(());
            }
            if pipe.encoder.set_bitrate(bps).is_ok() {
                pipe.bps = bps;
                lock(&self.shared.counters).target_bps = bps.into();
                return Ok(());
            }
        }
        self.pipeline = None;
        if self.try_hardware {
            match Pipeline::new(&self.device, self.input, config, true) {
                Ok(pipeline) => {
                    self.pipeline = Some(pipeline);
                    return Ok(());
                }
                Err(error) => {
                    self.try_hardware = false;
                    tracing::info!(%error, "using the software H.264 encoder");
                }
            }
        }
        self.pipeline = Some(Pipeline::new(&self.device, self.input, config, false)?);
        Ok(())
    }

    fn encode(
        &mut self,
        config: Config,
        input: Option<&ID3D11Texture2D>,
        cursor: Option<&CursorSample>,
        repeated: bool,
    ) -> Result<Encoded> {
        self.prepare(config)?;
        let force = self.shared.keyframe.swap(false, Ordering::AcqRel)
            || self.last_geometry != Some(config.geometry)
            || (self.repeats
                && self
                    .last_frame
                    .is_none_or(|last| last.elapsed() > Duration::from_secs(1)));
        let timestamp = Instant::now();
        let pipeline = self.pipeline.as_mut().context("encoder unavailable")?;
        let data = match pipeline.encode(input, cursor, force, &self.shared, repeated) {
            Ok(data) => data,
            Err(error) if pipeline.hardware || force => {
                // Some MFTs acknowledge ForceKeyFrame but return a delta
                // anyway. A new transform always starts at an IDR.
                tracing::warn!(%error, "retrying the picture with a fresh software H.264 encoder");
                self.try_hardware = false;
                self.pipeline = None;
                let mut software = Pipeline::new(&self.device, self.input, config, false)?;
                let data = software.encode(input, cursor, true, &self.shared, repeated)?;
                self.pipeline = Some(software);
                data
            }
            Err(error) => return Err(error),
        };
        let elapsed = timestamp.elapsed();
        let interval = config.interval()?;
        self.encoder_late = elapsed > interval;
        Ok(Encoded {
            data,
            timestamp,
            elapsed,
            interval,
        })
    }

    fn publish(&mut self, config: Config, encoded: Encoded, cursor_withheld: bool) {
        // A resize or cursor switch can overtake a frame in the encoder.
        if self.shared.stopped.load(Ordering::Acquire) || *lock(&self.shared.settings) != config || cursor_withheld {
            self.shared.keyframe.store(true, Ordering::Release);
            return;
        }
        {
            let mut stats = lock(&self.shared.counters);
            if let Some(level) = encoder::sps_level(&encoded.data) {
                stats.sps_level = level.into();
            }
            stats.encoded += 1;
            stats.encode_time_us += encoded.elapsed.as_micros() as u64;
        }
        let timestamp = encoded.timestamp;
        let duration = self
            .last_frame
            .replace(timestamp)
            .map(|last| timestamp.saturating_duration_since(last))
            .filter(|d| !d.is_zero() && *d <= Duration::from_secs(1))
            .unwrap_or(encoded.interval);
        self.last_geometry = Some(config.geometry);
        (self.on_frame)(EncodedFrame {
            data: encoded.data,
            duration,
            timestamp,
            geometry: config.geometry,
        });
    }
}

struct Worker {
    display: u32,
    shared: Arc<Shared>,
    publisher: Publisher,
    invalidate: Arc<dyn Fn() + Send + Sync>,
    desktop: Option<Desktop>,
    latest: Option<ID3D11Texture2D>,
    sampler: CursorSampler,
    owner: CursorOwner,
    cursor: Option<CursorSample>,
    access: DesktopState,
}

impl Worker {
    fn encode(&mut self, config: Config, repeated: bool, black: bool) -> Result<()> {
        let input = if black { None } else { self.latest.as_ref() };
        let cursor = if black { None } else { self.cursor.as_ref() };
        let encoded = self.publisher.encode(config, input, cursor, repeated)?;
        // Invalidate queued pictures and the cached input before resuming
        // on the same desktop. Never publish an image from a revoked lease.
        if !black
            && (!self.desktop.as_ref().is_some_and(Desktop::can_publish)
                || (encoded.elapsed >= DESKTOP_POLL && duplication::desktop_state() != DesktopState::Unlocked))
        {
            self.invalidate_surface();
            self.access = duplication::desktop_state();
            return Ok(());
        }
        let withheld = cursor.is_some() && self.owner.withheld();
        self.publisher.publish(config, encoded, withheld);
        Ok(())
    }

    fn change_access(&mut self, access: DesktopState) {
        if self.access == access {
            return;
        }
        self.access = access;
        self.invalidate_surface();
    }

    fn invalidate_surface(&mut self) {
        (self.invalidate)();
        self.desktop = None;
        self.latest = None;
        self.cursor = None;
        self.publisher.encoder_late = false;
        *lock(&self.shared.bounds) = None;
        self.shared.keyframe.store(true, Ordering::Release);
    }

    fn reopen(&mut self, first_frame_timeout: bool) -> Result<()> {
        let desktop = Desktop::open(self.display, first_frame_timeout)?;
        self.latest = None;
        self.publisher.pipeline = None;
        self.publisher.input = desktop.size();
        self.publisher.device = desktop.device().clone();
        self.desktop = Some(desktop);
        self.shared.keyframe.store(true, Ordering::Release);
        Ok(())
    }

    fn update_cursor(&mut self, config: Config) -> bool {
        // Composite at desktop resolution. The colour converter applies the
        // same scaling to the entire picture, including the pointer.
        let next = self.owner.embedded(config.embedded, || {
            let physical = WindowGeometry {
                width: self.publisher.input.0,
                height: self.publisher.input.1,
                ..config.geometry
            };
            self.sampler.sample(physical)
        });
        if self.cursor == next {
            return false;
        }
        self.cursor = next;
        true
    }

    fn run(&mut self) -> Result<()> {
        let mut poll = Instant::now();
        let mut check = poll;
        let mut next_frame = poll;
        let mut waiting = PictureWait::default();
        let mut last_rect = None;
        while !self.shared.stopped.load(Ordering::Acquire) {
            let config = *lock(&self.shared.settings);
            let now = Instant::now();
            if now >= poll {
                self.change_access(duplication::desktop_state());
                poll = now + DESKTOP_POLL;
            }
            let force = self.shared.keyframe.load(Ordering::Acquire);
            let repeat_due = force || self.publisher.last_frame.is_none_or(|t| t.elapsed() >= IDLE);
            if self.access != DesktopState::Unlocked {
                waiting = PictureWait::default();
                // Keep the previous picture during an administrator prompt.
                // Never transmit the previous desktop while the session is locked.
                if self.access == DesktopState::Locked && repeat_due {
                    self.encode(config, true, true)?;
                }
                std::thread::sleep(Duration::from_millis(35));
                continue;
            }
            if now >= check || self.desktop.is_none() {
                let current = target(self.display).context("the extended display is no longer dedicated")?;
                let bounds = rect(&current);
                *lock(&self.shared.bounds) = Some((bounds, Instant::now()));
                if last_rect != Some(bounds) {
                    if last_rect.is_some() || self.publisher.input != (current.width, current.height) {
                        self.invalidate_surface();
                    }
                    last_rect = Some(bounds);
                }
                check = Instant::now() + WATCH;
            }
            if config.geometry.rect != last_rect.expect("read before first frame") {
                // The agent must first publish the new desktop/input coordinates.
                self.latest = None;
                std::thread::sleep(Duration::from_millis(12));
                continue;
            }
            if !force && Instant::now() < next_frame {
                self.shared
                    .wait(config, next_frame.saturating_duration_since(Instant::now()));
                continue;
            }
            // A mode switch or secure-desktop transition invalidates duplication.
            // Never bind an output by its old display number when recovering.
            let result = (|| {
                if self.desktop.is_none() {
                    self.reopen(std::mem::take(&mut waiting.first_frame_timeout))?;
                }
                self.desktop
                    .as_mut()
                    .context("display capture stopped")?
                    .next(if force && self.latest.is_some() { 0 } else { 10 })
            })();
            let fresh = match result {
                Ok(Some((image, accumulated))) => {
                    waiting = PictureWait::default();
                    self.latest = Some(image);
                    count_picture(
                        &mut lock(&self.shared.counters),
                        accumulated,
                        self.publisher.encoder_late,
                    );
                    true
                }
                Ok(None) if self.latest.is_none() => {
                    if waiting.retry(Instant::now(), DISPLAY)? {
                        // A driver may accept StartCapture but never deliver a
                        // frame. Only this timeout permits the compatibility
                        // retry. A closed item or a denied request does not.
                        waiting.first_frame_timeout =
                            self.desktop.as_ref().is_some_and(Desktop::waiting_for_graphics_capture);
                        self.invalidate_surface();
                    }
                    continue;
                }
                Ok(None) => false,
                Err(error) => {
                    self.invalidate_surface();
                    self.access = duplication::desktop_state();
                    if self.access == DesktopState::Unlocked {
                        waiting.retry(Instant::now(), DISPLAY).context(error)?;
                        std::thread::sleep(Duration::from_millis(70));
                    }
                    continue;
                }
            };
            let moved = self.update_cursor(config);
            if moved && !fresh {
                // The clean desktop texture did not change, but the viewer
                // needs a new picture even on a completely still desktop.
                lock(&self.shared.counters).screen_frames += 1;
            }
            if !fresh && !moved && !repeat_due {
                continue;
            }
            let started = Instant::now();
            self.encode(config, !(fresh || moved), false)?;
            next_frame = next_due(next_frame, started, config.interval()?);
        }
        Ok(())
    }
}

/// Runs a capture on a thread of its own and returns once that works. `open`
/// makes the worker there, which is also where it is released.
fn start<W>(
    kind: &'static str,
    config: Config,
    on_error: ErrorCallback,
    open: impl FnOnce(Arc<Shared>) -> Result<W> + Send + 'static,
    run: impl FnOnce(&mut W) -> Result<()> + Send + 'static,
) -> Result<CaptureSession> {
    config.rate()?;
    let timer = TimerPeriod::request();
    let shared = Arc::new(Shared::new(config));
    let (send, receive) = mpsc::sync_channel(1);
    let (done, finished) = mpsc::channel();
    let worker = shared.clone();
    std::thread::Builder::new()
        .name(format!("{kind}-capture"))
        .spawn(move || {
            let init = || -> Result<_> {
                let media = Media::start()?;
                ensure!(
                    duplication::desktop_state() == DesktopState::Unlocked,
                    "no interactive desktop"
                );
                Ok((media, open(worker.clone())?))
            };
            match init() {
                Ok((_media, mut owner)) => {
                    if send.send(Ok(())).is_ok()
                        && let Err(error) = run(&mut owner)
                        && !worker.stopped.swap(true, Ordering::AcqRel)
                    {
                        on_error(format!("{kind}_capture_failed: {error:#}"));
                    }
                }
                Err(error) => {
                    let _ = send.send(Err(error));
                }
            }
            let _ = done.send(());
        })?;
    match receive.recv_timeout(Duration::from_secs(8)) {
        Ok(result) => result?,
        Err(_) => {
            shared.stop();
            return Err(anyhow!("{kind} capture did not start in time"));
        }
    }
    Ok(CaptureSession {
        shared,
        done: Mutex::new(finished),
        _timer: timer,
    })
}

pub fn start_display(
    display: u32,
    geometry: WindowGeometry,
    on_frame: FrameCallback,
    on_error: ErrorCallback,
) -> Result<CaptureSession> {
    start_sender_display(
        display,
        geometry,
        on_frame,
        on_error,
        Arc::new(|| {}),
        CursorOwner {
            viewer_pointer: Arc::default(),
            owns_cursor_hide: || false,
        },
    )
}

pub(crate) fn start_sender_display(
    display: u32,
    geometry: WindowGeometry,
    on_frame: FrameCallback,
    on_error: ErrorCallback,
    invalidate: Arc<dyn Fn() + Send + Sync>,
    owner: CursorOwner,
) -> Result<CaptureSession> {
    let config = Config {
        geometry,
        fps: 60,
        percent: 100,
        embedded: true,
        visible: true,
    };
    ensure!(display != 0, "invalid capture display");
    let open = move |shared: Arc<Shared>| -> Result<Worker> {
        let desktop = Desktop::open(display, false)?;
        let device = desktop.device().clone();
        let mut worker = Worker {
            display,
            publisher: Publisher::new(shared.clone(), on_frame, device, desktop.size(), true),
            shared,
            invalidate,
            desktop: Some(desktop),
            latest: None,
            sampler: CursorSampler::new(display),
            owner,
            cursor: None,
            access: DesktopState::Unlocked,
        };
        worker.publisher.prepare(config)?;
        Ok(worker)
    };
    start("display", config, on_error, open, Worker::run)
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::{
        Foundation::{HMODULE, REGDB_E_CLASSNOTREG},
        Graphics::{
            Direct3D::D3D_DRIVER_TYPE_WARP,
            Direct3D11::{
                D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT, D3D11CreateDevice,
            },
            Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC},
        },
    };

    #[test]
    fn first_picture_retries_once_and_expires_across_reopens() {
        let mut wait = PictureWait::default();
        let start = Instant::now();
        assert!(!wait.retry(start, DISPLAY).unwrap());
        assert!(wait.retry(start + REOPEN / 2, DISPLAY).unwrap());
        assert!(!wait.retry(start + REOPEN * 3 / 4, DISPLAY).unwrap());
        assert!(wait.retry(start + REOPEN, DISPLAY).is_err());
    }

    #[test]
    fn only_count_coalesced_pictures_as_busy_after_a_late_encode() {
        let mut stats = CaptureCounters::default();
        count_picture(&mut stats, 2, false);
        count_picture(&mut stats, 1, true);
        assert_eq!(stats.encoder_busy, 0);
        count_picture(&mut stats, 4, true);
        assert_eq!((stats.screen_frames, stats.encoder_busy), (7, 3));
    }

    /// The input is generated here. This test never opens a display or reads
    /// the desktop, even when running in an interactive Windows session.
    #[test]
    fn synthetic_windows_encoder_delivers_baseline_and_a_requested_keyframe() -> Result<()> {
        let _media = Media::start()?;
        let mut device = None;
        let mut context = None;
        // SAFETY: WARP requires no adapter. Both out parameters live through creation.
        unsafe {
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_WARP,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )?;
        }
        let device = device.context("no software D3D device")?;
        let context = context.context("no software D3D context")?;
        let size = (640, 360);
        let mut encoder = match Encoder::new(&device, size, 60, 6_000_000, false) {
            Err(error)
                if error
                    .downcast_ref::<windows::core::Error>()
                    .is_some_and(|e| e.code() == REGDB_E_CLASSNOTREG) =>
            {
                eprintln!("SKIP: the system software H.264 encoder is not installed");
                return Ok(());
            }
            other => other?,
        };
        let mut converter = Converter::new(&device, size, size, false)?;
        let desc = D3D11_TEXTURE2D_DESC {
            Width: size.0,
            Height: size.1,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: (D3D11_BIND_RENDER_TARGET | D3D11_BIND_SHADER_RESOURCE).0 as u32,
            ..Default::default()
        };
        let mut texture = None;
        // SAFETY: the initialized descriptor is valid for this device.
        unsafe { device.CreateTexture2D(&desc, None, Some(&mut texture))? };
        let texture = texture.context("missing synthetic input texture")?;
        let mut pixels = vec![0xff1d3f96_u32; 640 * 360];
        for index in 0..60 {
            for (y, row) in pixels.as_chunks_mut::<640>().0.iter_mut().enumerate() {
                row.fill(if y < 240 { 0xff1d3f96 } else { 0xff1cae8c });
                if (70..220).contains(&y) {
                    let x = 24 + 8 * index;
                    row[x..x + 116].fill(0xffffcc42);
                }
            }
            // SAFETY: this BGRA texture and the packed rows have matching size.
            unsafe { context.UpdateSubresource(&texture, 0, None, pixels.as_ptr().cast(), 640 * 4, 0) };
            let sample = converter.sample(Some(&texture))?;
            let requested = matches!(index, 0 | 19 | 47);
            let data = encoder.encode(&sample, requested)?;
            ensure!(data.starts_with(&[0, 0, 0, 1]), "missing Annex B prefix");
            if requested {
                ensure!(
                    encoder::sps_level(&data).is_some() && data[5] == 66,
                    "invalid H.264 profile"
                );
                let types: Vec<_> = data
                    .windows(5)
                    .filter(|n| n[..4] == [0, 0, 0, 1])
                    .map(|n| n[4] & 31)
                    .collect();
                ensure!(
                    types.starts_with(&[7, 8]) && types.contains(&5),
                    "missing SPS/PPS or IDR"
                );
            }
        }
        Ok(())
    }
}
