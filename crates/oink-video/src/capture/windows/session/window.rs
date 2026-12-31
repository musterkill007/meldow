//! The picture of a single window of another program. It leaves when it has
//! changed or when the viewer needs it again. A still window sends nothing.
//!
//! Its menus, its dialogs and the list of an input method are windows of their
//! own. While one of them lies over the window, the picture is the part of the
//! monitor on which the window stands. The capture of the window goes on, so
//! that its picture is ready as soon as another window comes to the front.
use super::super::{
    duplication::Dpi,
    wgc::{Capture, Frame},
    window::{Over, Part, UNAVAILABLE, frame, over, owned, seen, visible_part, window_still_exists},
};
use super::*;
use oink_foundation::window_share::WindowInfo;
use windows::Win32::{
    Foundation::HWND,
    Graphics::{
        Direct3D11::D3D11_BOX,
        Dwm::{
            DWM_WINDOW_CORNER_PREFERENCE, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_DEFAULT, DWMWCP_DONOTROUND,
            DwmGetWindowAttribute, DwmSetWindowAttribute,
        },
    },
};

const WINDOW: &str = "the shared window";
/// New settings are noticed within this time.
const PACE: Duration = Duration::from_millis(10);
/// By then, a resize is over and the window has come up from the taskbar.
const SETTLED: Duration = Duration::from_millis(300);
/// A menu is noticed within this time.
const LOOK: Duration = Duration::from_millis(30);
/// Windows lets a window that closes or goes to the taskbar fade on the monitor.
const FADED: Duration = Duration::from_millis(300);
/// The picture comes from the monitor for this long after the menu has closed.
/// An input method opens its list again for every word, and a program that
/// Windows enlarges has pictures of two sizes, each with an encoder of its own.
const KEPT: Duration = Duration::from_secs(2);
/// Before another attempt to capture the monitor.
const RETRY: Duration = Duration::from_secs(1);

/// Windows 11 rounds the corners of a window, and they would be black in its
/// picture. Older systems know neither the corners nor the attribute.
struct SquareCorners {
    window: HWND,
    before: DWM_WINDOW_CORNER_PREFERENCE,
}

impl SquareCorners {
    fn of(window: HWND) -> Self {
        let mut before = DWMWCP_DEFAULT;
        // SAFETY: the attribute is this enumeration, the size of the output
        // buffer. Where it cannot be read, the default stays.
        let _ = unsafe {
            DwmGetWindowAttribute(
                window,
                DWMWA_WINDOW_CORNER_PREFERENCE,
                std::ptr::from_mut(&mut before).cast(),
                size_of::<DWM_WINDOW_CORNER_PREFERENCE>() as u32,
            )
        };
        prefer_corners(window, DWMWCP_DONOTROUND);
        Self { window, before }
    }
}

impl Drop for SquareCorners {
    fn drop(&mut self) {
        prefer_corners(self.window, self.before);
    }
}

fn prefer_corners(window: HWND, preference: DWM_WINDOW_CORNER_PREFERENCE) {
    // SAFETY: the attribute is this enumeration, and the call copies it. A
    // window that has gone fails the call.
    let _ = unsafe {
        DwmSetWindowAttribute(
            window,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            std::ptr::from_ref(&preference).cast(),
            size_of::<DWM_WINDOW_CORNER_PREFERENCE>() as u32,
        )
    };
}

/// H.264 takes even sides only. Leaving out an odd last row or column keeps
/// all other pixels as they are, scaling would blur them.
fn even((width, height): (u32, u32)) -> (u32, u32) {
    (width & !1, height & !1)
}

fn open(window: &WindowInfo) -> Result<(ID3D11Device, Capture)> {
    let hwnd = owned(window).context(UNAVAILABLE)?;
    let device = duplication::window_graphics(hwnd)?;
    let capture = Capture::open_window(&device, hwnd)?;
    Ok((device, capture))
}

#[derive(Clone)]
struct Picture {
    texture: ID3D11Texture2D,
    /// The window's size, of which the texture has the even part.
    size: (u32, u32),
    /// The place among all pictures of both captures.
    number: u64,
}

impl Picture {
    fn dimensions(&self) -> (f64, f64) {
        (f64::from(self.size.0), f64::from(self.size.1))
    }
}

/// Copies what an image shows from `corner` on. The texture of the last picture
/// serves again when it has the right size.
fn copy(
    device: &ID3D11Device,
    image: &Frame,
    corner: (u32, u32),
    size: (u32, u32),
    last: Option<Picture>,
) -> Result<ID3D11Texture2D> {
    let (width, height) = even(size);
    let texture = match last {
        Some(last) if even(last.size) == (width, height) => last.texture,
        _ => duplication::picture_texture(device, (width, height))?,
    };
    let region = D3D11_BOX {
        left: corner.0,
        top: corner.1,
        front: 0,
        right: corner.0 + width,
        bottom: corner.1 + height,
        back: 1,
    };
    // SAFETY: both are BGRA textures of this device and have room for the
    // region. The copy is submitted before the image returns to its pool.
    unsafe {
        device
            .GetImmediateContext()?
            .CopySubresourceRegion(&texture, 0, 0, 0, 0, &image.texture()?, 0, Some(&region));
    }
    Ok(texture)
}

/// The line around a captured window is 3 pixels wide on a monitor at 100 %.
const EDGE: u32 = 8;

/// Gives the picture of the monitor the edge that the window has alone. On the monitor, Windows
/// marks a captured window there.
fn copy_edge(device: &ID3D11Device, alone: &Picture, onto: &ID3D11Texture2D) -> Result<()> {
    let (width, height) = even(alone.size);
    let (inner_right, inner_bottom) = (width.saturating_sub(EDGE), height.saturating_sub(EDGE));
    for (left, top, right, bottom) in [
        (0, 0, width, height - inner_bottom),
        (0, inner_bottom, width, height),
        (0, 0, width - inner_right, height),
        (inner_right, 0, width, height),
    ] {
        let region = D3D11_BOX {
            left,
            top,
            front: 0,
            right,
            bottom,
            back: 1,
        };
        // SAFETY: both are BGRA textures of this device and have this even size.
        unsafe {
            device.GetImmediateContext()?.CopySubresourceRegion(
                onto,
                0,
                left,
                top,
                0,
                &alone.texture,
                0,
                Some(&region),
            );
        }
    }
    Ok(())
}

/// The monitor on which the window stands, as long as the picture comes from it.
struct Screen {
    capture: Capture,
    part: Part,
    latest: Option<Picture>,
    /// Since when nothing lies over the window any more.
    clear: Option<Instant>,
}

struct WindowWorker {
    window: WindowInfo,
    shared: Arc<Shared>,
    publisher: Publisher,
    capture: Option<Capture>,
    /// The window alone.
    latest: Option<Picture>,
    screen: Option<Screen>,
    next_look: Instant,
    /// Another window that was in front at the last look.
    in_front: Option<HWND>,
    /// The number of the newest picture and of the one that was encoded last.
    newest: u64,
    encoded: u64,
    /// The sizes that `alone_fits` compared last, since when it has seen them,
    /// and whether a new capture was opened because of them.
    sizes: ((f64, f64), (f64, f64)),
    since: Instant,
    renewed: bool,
    _corners: SquareCorners,
    _dpi: Dpi,
}

impl WindowWorker {
    fn new(shared: Arc<Shared>, window: WindowInfo, on_frame: FrameCallback) -> Result<Self> {
        let dpi = Dpi::enter()?;
        let corners = SquareCorners::of(owned(&window).context(UNAVAILABLE)?);
        let (device, capture) = open(&window)?;
        Ok(Self {
            window,
            publisher: Publisher::new(shared.clone(), on_frame, device, even(capture.size()), false),
            shared,
            capture: Some(capture),
            latest: None,
            screen: None,
            next_look: Instant::now(),
            in_front: None,
            newest: 0,
            encoded: 0,
            sizes: Default::default(),
            since: Instant::now(),
            renewed: false,
            _corners: corners,
            _dpi: dpi,
        })
    }

    /// The next picture comes from a new capture, which begins with one.
    fn close(&mut self) {
        self.capture = None;
        self.latest = None;
        self.screen = None;
    }

    fn on_monitor(&self) -> Option<&Picture> {
        self.screen.as_ref()?.latest.as_ref()
    }

    /// What the viewer has to see now.
    fn picture(&self) -> Option<&Picture> {
        self.on_monitor().or(self.latest.as_ref())
    }

    fn fresh(&self) -> bool {
        self.picture().is_some_and(|picture| picture.number != self.encoded)
    }

    /// Finds out what lies over the window, and captures the monitor if that
    /// has to be in the picture.
    fn look(&mut self) -> Result<()> {
        let now = Instant::now();
        self.next_look = now + LOOK;
        let Some((part, over)) = over(&self.window) else {
            self.screen = None;
            return Ok(());
        };
        if let Over::Another(window) = over {
            self.screen = None;
            self.in_front = Some(window);
            return Ok(());
        }
        if self.in_front.take().is_some_and(|window| seen(window).is_none()) {
            self.next_look = now + FADED;
            return Ok(());
        }
        let covered = over == Over::Something;
        if let Some(screen) = self.screen.as_mut().filter(|screen| screen.part == part) {
            if covered {
                screen.clear = None;
            } else if screen.clear.get_or_insert(now).elapsed() >= KEPT {
                self.screen = None;
            }
            return Ok(());
        }
        // The window has moved, or this is the first look at the menu. A new
        // capture begins with a picture from after that. The last one stays
        // until then.
        let last = self.screen.take().and_then(|screen| screen.latest);
        if covered {
            let (width, height) = part.monitor_size;
            self.screen = Some(Screen {
                capture: Capture::open(&self.publisher.device, part.monitor, width, height)?,
                part,
                latest: last.filter(|last| last.size == part.size),
                clear: None,
            });
            tracing::info!(size = ?part.size, elapsed = ?now.elapsed(), "capturing the monitor of the shared window");
        }
        Ok(())
    }

    /// Takes over the newest picture of the monitor, and looks again before it
    /// uses one and whenever it is time to.
    fn receive_screen(&mut self) -> Result<()> {
        let mut image = None;
        if let Some(screen) = &self.screen {
            image = screen.capture.next(Duration::ZERO)?;
            ensure!(
                image.is_some() || !screen.capture.closed(),
                "the monitor can no longer be captured"
            );
        }
        if image.is_none() && Instant::now() < self.next_look {
            return Ok(());
        }
        let before = self.screen.as_ref().map(|screen| screen.part);
        self.look()?;
        // Another window may have come to the front by now, or this one may
        // have moved. Then the image is of no use.
        let (Some((image, count)), Some(part)) = (image, before) else {
            return Ok(());
        };
        let Some(screen) = self.screen.as_mut().filter(|screen| screen.part == part) else {
            return Ok(());
        };
        let device = &self.publisher.device;
        let texture = copy(device, &image, part.corner, part.size, screen.latest.take())?;
        let marked = self.capture.as_ref().is_some_and(Capture::marked);
        if let Some(alone) = self.latest.as_ref().filter(|alone| marked && alone.size == part.size) {
            copy_edge(device, alone, &texture)?;
        }
        self.newest += 1;
        screen.latest = Some(Picture {
            texture,
            size: part.size,
            number: self.newest,
        });
        count_picture(&mut lock(&self.shared.counters), count, self.publisher.encoder_late);
        Ok(())
    }

    /// Keeps up with what lies over the window. Without the monitor, the window
    /// alone goes on.
    fn follow(&mut self) {
        if let Err(error) = self.receive_screen() {
            tracing::warn!(%error, "could not capture the monitor of the shared window, its menus are missing");
            self.screen = None;
            self.next_look = Instant::now() + RETRY;
        }
    }

    /// Takes over the newest picture of the window alone. False when there is
    /// none within `wait`.
    fn receive(&mut self, wait: Duration) -> Result<bool> {
        let capture = match &mut self.capture {
            Some(capture) => capture,
            None => {
                let (device, capture) = open(&self.window)?;
                self.publisher.pipeline = None;
                self.publisher.device = device;
                self.capture.insert(capture)
            }
        };
        let Some((image, count)) = capture.next(wait)? else {
            ensure!(!capture.closed(), "the window can no longer be captured");
            return Ok(false);
        };
        let size = image.size()?;
        if size.0 < 2 || size.1 < 2 {
            return Ok(false);
        }
        if !image.is_whole()? {
            capture.make_room(size)?;
            self.latest = None;
            return Ok(false);
        }
        let (corner, size) = visible_part(&self.window, size);
        let texture = copy(&self.publisher.device, &image, corner, size, self.latest.take())?;
        self.newest += 1;
        self.latest = Some(Picture {
            texture,
            size,
            number: self.newest,
        });
        if self.on_monitor().is_none() {
            count_picture(&mut lock(&self.shared.counters), count, self.publisher.encoder_late);
        }
        Ok(true)
    }

    /// Whether the picture shows the window at the size that the viewer was
    /// told. The pictures of a resize come before that.
    fn fits(&mut self, told: WindowRect) -> bool {
        let told = (told.width, told.height);
        let alone = self.alone_fits(told);
        // The part of the monitor always has the size of the frame.
        self.on_monitor().map_or(alone, |picture| picture.dimensions() == told)
    }

    /// The same for the window alone. A capture can miss the size of a window
    /// that comes up from the taskbar, and any new size if Windows draws no line
    /// around the window. A new capture begins with the right size.
    fn alone_fits(&mut self, told: (f64, f64)) -> bool {
        let Some(picture) = &self.latest else {
            return false;
        };
        let sizes = (picture.dimensions(), told);
        if self.sizes != sizes {
            self.sizes = sizes;
            self.since = Instant::now();
            self.renewed = false;
        }
        let has_told_size = || {
            let now = owned(&self.window).and_then(frame);
            now.is_some_and(|now| (now.width, now.height) == told)
        };
        if sizes.0 == told {
            return true;
        }
        if self.since.elapsed() < SETTLED || !has_told_size() {
            return false;
        }
        // Windows enlarges a program that does not know the scale of its
        // monitor, and its pictures can have the size from before that.
        if self.renewed {
            return true;
        }
        tracing::info!(shown = ?sizes.0, ?told, "capturing the shared window again, its pictures have another size");
        self.close();
        self.renewed = true;
        false
    }

    fn run(&mut self, include_overlays: bool) -> Result<()> {
        let mut poll = Instant::now();
        let mut due = poll;
        let mut unlocked = true;
        let mut waiting = PictureWait::default();
        while !self.shared.stopped.load(Ordering::Acquire) {
            let now = Instant::now();
            if now >= poll {
                // The agent notices by itself that the window has gone.
                if !window_still_exists(&self.window) {
                    return Ok(());
                }
                unlocked = duplication::desktop_state() == DesktopState::Unlocked;
                poll = now + DESKTOP_POLL;
            }
            let config = *lock(&self.shared.settings);
            let visible = unlocked && config.visible;
            if !unlocked {
                self.close();
            }
            if !visible {
                self.screen = None;
                if !self.renewed {
                    self.sizes = Default::default();
                }
                waiting = PictureWait::default();
                // Nothing is opened again for a window that cannot be sent.
                if self.capture.is_none() {
                    std::thread::sleep(Duration::from_millis(35));
                    continue;
                }
            } else if include_overlays && self.capture.is_some() {
                // The monitor is captured on the device of the window.
                self.follow();
            }
            let force = self.shared.keyframe.load(Ordering::Acquire);
            let ready = visible && (force || self.fresh()) && self.fits(config.geometry.rect);
            let wait = match (ready, force) {
                (true, true) => Duration::ZERO,
                (true, false) => due.saturating_duration_since(now).min(PACE),
                (false, _) => PACE,
            };
            match self.receive(wait) {
                Ok(true) => {
                    waiting = PictureWait::default();
                    continue;
                }
                Ok(false) => {}
                Err(error) => {
                    self.close();
                    if !window_still_exists(&self.window) {
                        return Ok(());
                    }
                    if visible {
                        waiting.retry(Instant::now(), WINDOW).context(error)?;
                    }
                    std::thread::sleep(Duration::from_millis(70));
                    continue;
                }
            }
            let Some(picture) = self.picture().cloned() else {
                if visible && waiting.retry(Instant::now(), WINDOW)? {
                    self.close();
                }
                continue;
            };
            let started = Instant::now();
            if !ready || (!force && started < due) {
                continue;
            }
            let input = even(picture.size);
            if self.publisher.input != input {
                self.publisher.pipeline = None;
                self.publisher.input = input;
            }
            let repeated = picture.number == self.encoded;
            let encoded = self.publisher.encode(config, Some(&picture.texture), None, repeated)?;
            self.encoded = picture.number;
            due = next_due(due, started, encoded.interval);
            // The desktop can be locked while the encoder works.
            if !duplication::receiving_input().unwrap_or(false)
                || (encoded.elapsed >= DESKTOP_POLL && duplication::desktop_state() != DesktopState::Unlocked)
            {
                self.shared.keyframe.store(true, Ordering::Release);
                poll = started;
                continue;
            }
            self.publisher.publish(config, encoded, false);
        }
        Ok(())
    }
}

fn settings(geometry: WindowGeometry) -> Config {
    Config {
        geometry,
        fps: 60,
        percent: 100,
        embedded: false,
        visible: true,
    }
}

/// Capture one application window without its shadow or the system cursor. The
/// pictures end without an error when the window closes.
pub fn start_window(
    window: &WindowInfo,
    geometry: WindowGeometry,
    on_frame: FrameCallback,
    on_error: ErrorCallback,
) -> Result<CaptureSession> {
    capture_window(window, geometry, on_frame, on_error, true)
}

/// A phone may see just the selected HWND on a user's regular desktop.
/// Never open the monitor capture used for menus on a dedicated display.
pub(crate) fn start_window_only(
    window: &WindowInfo,
    geometry: WindowGeometry,
    on_frame: FrameCallback,
    on_error: ErrorCallback,
) -> Result<CaptureSession> {
    capture_window(window, geometry, on_frame, on_error, false)
}

fn capture_window(
    window: &WindowInfo,
    geometry: WindowGeometry,
    on_frame: FrameCallback,
    on_error: ErrorCallback,
    include_overlays: bool,
) -> Result<CaptureSession> {
    ensure!(
        window.valid() && geometry.rect == window.rect,
        "invalid window capture request"
    );
    let config = settings(geometry);
    let window = window.clone();
    let open = move |shared: Arc<Shared>| -> Result<WindowWorker> {
        let mut worker = WindowWorker::new(shared, window, on_frame)?;
        worker.publisher.prepare(config)?;
        Ok(worker)
    };
    let run = move |worker: &mut WindowWorker| worker.run(include_overlays);
    start("window", config, on_error, open, run)
}

#[cfg(test)]
mod tests {
    use super::super::super::{
        test_window::{TestWindow, desktop, note},
        window::{normal_frame, resize_window, wait, window_geometry, window_info},
    };
    use super::*;
    use anyhow::bail;
    use std::{ops::Range, thread::JoinHandle};
    use windows::{
        Graphics::Capture::GraphicsCaptureSession,
        Win32::{
            Foundation::{POINT, REGDB_E_CLASSNOTREG},
            Graphics::{
                Direct3D11::{
                    D3D11_CPU_ACCESS_READ, D3D11_MAP_READ, D3D11_MAPPED_SUBRESOURCE, D3D11_TEXTURE2D_DESC,
                    D3D11_USAGE_STAGING,
                },
                Gdi::{ClientToScreen, GetDC, GetPixel, ReleaseDC},
            },
            UI::WindowsAndMessaging::{
                GetDesktopWindow, GetSystemMetrics, HWND_TOPMOST, SM_CXSCREEN, SW_MAXIMIZE, SW_MINIMIZE,
                SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SetWindowPos, ShowWindowAsync, WINDOW_EX_STYLE,
                WINDOW_STYLE, WS_CHILD, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_OVERLAPPEDWINDOW,
                WS_POPUP,
            },
        },
    };

    const LIMIT: Duration = Duration::from_secs(10);
    // As much red as blue: GDI and a texture store them in opposite order.
    const GREEN: u32 = 0x10a010;
    const PURPLE: u32 = 0xa010a0;

    fn can_capture(test: &str) -> bool {
        if !desktop(test) {
            return false;
        }
        let supported = GraphicsCaptureSession::IsSupported();
        if !matches!(supported, Ok(true)) {
            note(&format!("SKIP: {test}: no graphics capture here: {supported:?}"));
            return false;
        }
        true
    }

    /// What is known of the window once it stands on the screen.
    fn shown(test: &TestWindow) -> WindowInfo {
        let _dpi = Dpi::enter().expect("physical pixels");
        normal_frame(test.hwnd()).expect("a window on the screen");
        window_info(&test.info()).expect("a live window")
    }

    /// The capture of a window of the test.
    fn share(test: &TestWindow) -> Result<WindowWorker> {
        let window = shown(test);
        let geometry = window_geometry(&window, 1).context("no geometry")?;
        WindowWorker::new(Arc::new(Shared::new(settings(geometry))), window, Arc::new(|_| {}))
    }

    /// All pixels of a picture, row by row and without their alpha.
    fn pixels(device: &ID3D11Device, picture: &Picture) -> Result<Vec<u32>> {
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        let mut copy = None;
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        // SAFETY: both textures belong to this device and are of the same size.
        // Every row is read while it is mapped, at its reported distance.
        unsafe {
            picture.texture.GetDesc(&mut desc);
            let staging = D3D11_TEXTURE2D_DESC {
                Usage: D3D11_USAGE_STAGING,
                BindFlags: 0,
                CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                ..desc
            };
            device.CreateTexture2D(&staging, None, Some(&mut copy))?;
            let copy = copy.context("missing staging texture")?;
            let context = device.GetImmediateContext()?;
            context.CopyResource(&copy, &picture.texture);
            context.Map(&copy, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?;
            let mut pixels = Vec::new();
            for row in 0..desc.Height {
                let row = mapped.pData.byte_add((row * mapped.RowPitch) as usize).cast::<u32>();
                let row = std::slice::from_raw_parts(row, desc.Width as usize);
                pixels.extend(row.iter().map(|pixel| pixel & 0xffffff));
            }
            context.Unmap(&copy, 0);
            Ok(pixels)
        }
    }

    /// Until a picture has the size of the window and its colour in the middle
    /// and near the lower right corner.
    fn receive_until(worker: &mut WindowWorker, window: WindowRect, colour: u32) -> Result<()> {
        let started = Instant::now();
        let mut last = String::from("none");
        while started.elapsed() < LIMIT {
            if !worker.receive(PACE)? {
                continue;
            }
            let picture = worker.latest.clone().context("no picture")?;
            // As `run` does. A size that stays wrong leads to a new capture.
            worker.fits(window);
            let pixels = pixels(&worker.publisher.device, &picture)?;
            let (width, height) = picture.size;
            let pixel = |x: u32, y: u32| pixels[(y * even(picture.size).0 + x) as usize];
            let middle = pixel(width / 2, height / 2);
            let corner = pixel(width - 12, height - 12);
            if (f64::from(width), f64::from(height), middle, corner) == (window.width, window.height, colour, colour) {
                return Ok(());
            }
            last = format!("{width}x{height}, {middle:#x} and {corner:#x}");
        }
        bail!("no picture of {window:?} in {colour:#x}, the last one: {last}")
    }

    #[test]
    fn the_texture_shows_the_window_and_grows_with_it() -> Result<()> {
        const NAME: &str = "the texture of a window";
        if !can_capture(NAME) {
            return Ok(());
        }
        let _media = Media::start()?;
        let test = TestWindow::open(200, 160, 360, 240);
        let mut worker = share(&test)?;
        let window = worker.window.clone();
        test.paint(GREEN);
        receive_until(&mut worker, window.rect, GREEN)?;
        assert!(worker.fits(window.rect));

        assert!(resize_window(
            &window,
            window.rect.width + 61.,
            window.rect.height + 41.
        ));
        let larger = window_info(&window).context("the window is gone")?.rect;
        test.paint(PURPLE);
        receive_until(&mut worker, larger, PURPLE)?;
        // The viewer still expects the old size.
        assert!(!worker.fits(window.rect) && worker.fits(larger));

        // SAFETY: a request posted to the test's own window.
        assert!(unsafe { ShowWindowAsync(test.hwnd(), SW_MINIMIZE) }.as_bool());
        let minimized = Instant::now();
        while minimized.elapsed() < Duration::from_millis(600) {
            worker.receive(PACE)?;
        }
        worker.sizes = Default::default();
        assert_eq!(normal_frame(test.hwnd()), Some(larger));
        let back = Instant::now();
        test.paint(GREEN);
        receive_until(&mut worker, larger, GREEN).context("back from the taskbar")?;
        let back = back.elapsed();

        // SAFETY: a request posted to the test's own window.
        assert!(unsafe { ShowWindowAsync(test.hwnd(), SW_MAXIMIZE) }.as_bool());
        assert!(wait(50, || frame(test.hwnd()).is_some_and(|now| now.width > larger.width)));
        let full = window_info(&window).context("the window is gone")?.rect;
        let grown = Instant::now();
        test.paint(PURPLE);
        receive_until(&mut worker, full, PURPLE).context("maximized")?;
        let grown = grown.elapsed();
        // Its content begins below the title bar and reaches the other three edges.
        let mut content = POINT::default();
        // SAFETY: a read-only query with a local point.
        assert!(unsafe { ClientToScreen(test.hwnd(), &mut content) }.as_bool());
        let top = (content.y - full.y as i32) as u32;
        let picture = worker.latest.clone().context("no picture")?;
        let (width, height) = even(picture.size);
        let pixels = pixels(&worker.publisher.device, &picture)?;
        let content = |x: u32, y: u32| pixels[(y * width + x) as usize] == PURPLE;
        assert!(content(0, top) && content(width - 1, top) && content(0, height - 1));
        assert!(!content(0, top - 1), "the content begins above row {top}");

        assert_eq!(normal_frame(test.hwnd()), Some(larger));
        test.paint(GREEN);
        receive_until(&mut worker, larger, GREEN).context("no longer maximized")?;
        note(&format!(
            "RAN: {NAME}: {} ms from the taskbar, {} ms for all of the monitor",
            back.as_millis(),
            grown.as_millis()
        ));
        Ok(())
    }

    #[test]
    fn a_window_leaves_in_a_known_size_only_and_not_while_it_is_hidden() -> Result<()> {
        const NAME: &str = "the video of a window";
        if !can_capture(NAME) {
            return Ok(());
        }
        let mut test = TestWindow::open(200, 160, 360, 240);
        let window = shown(&test);
        let marked = Capture::open_window(&duplication::window_graphics(test.hwnd())?, test.hwnd())?.marked();
        let geometry = |revision| {
            let now = window_info(&window).context("the window is gone")?;
            window_geometry(&now, revision).context("no geometry")
        };
        let (send, frames) = mpsc::channel();
        let (report, errors) = mpsc::channel();
        let started = start_window(
            &window,
            geometry(1)?,
            Arc::new(move |frame| {
                let _ = send.send(frame);
            }),
            Arc::new(move |error| {
                let _ = report.send(error);
            }),
        );
        let session = match started {
            Err(error)
                if error
                    .downcast_ref::<windows::core::Error>()
                    .is_some_and(|e| e.code() == REGDB_E_CLASSNOTREG) =>
            {
                note(&format!("SKIP: {NAME}: {error:#}"));
                return Ok(());
            }
            other => other?,
        };
        // The first picture with this geometry has to be a keyframe.
        let keyframe = |wanted: WindowGeometry| -> Result<()> {
            loop {
                let frame: EncodedFrame = frames
                    .recv_timeout(LIMIT)
                    .with_context(|| format!("no picture for {wanted:?}: {:?}", errors.try_recv()))?;
                if frame.geometry == wanted {
                    ensure!(encoder::sps_level(&frame.data).is_some(), "not a keyframe: {wanted:?}");
                    return Ok(());
                }
            }
        };
        // Another colour, until its picture has reached the worker.
        let repaint = |colour| {
            let before = session.counters().screen_frames;
            test.paint(colour);
            wait(500, || session.counters().screen_frames > before)
        };
        let nothing_leaves = || -> Result<()> {
            for colour in [GREEN, PURPLE, GREEN] {
                ensure!(repaint(colour), "no picture arrived: {:?}", errors.try_recv());
            }
            // These were still on their way.
            while frames.try_recv().is_ok() {}
            for colour in [PURPLE, GREEN, PURPLE] {
                ensure!(repaint(colour), "no picture arrived: {:?}", errors.try_recv());
            }
            let left = frames.try_recv().ok().map(|frame| frame.geometry);
            ensure!(left.is_none(), "a picture left with {left:?}");
            Ok(())
        };

        keyframe(geometry(1)?)?;
        assert!(resize_window(
            &window,
            window.rect.width + 60.,
            window.rect.height + 40.
        ));
        // Without a line around the window, the pictures can go on in the old
        // size. They show the part of the window that the viewer knows.
        if marked {
            nothing_leaves().context("in a size that the viewer does not know")?;
        }
        session.resize(geometry(2)?)?;
        keyframe(geometry(2)?)?;
        // Only the revision is new.
        session.resize(geometry(3)?)?;
        keyframe(geometry(3)?)?;

        session.set_window_visible(false);
        nothing_leaves().context("while the window was hidden")?;
        session.set_window_visible(true);
        keyframe(geometry(3)?)?;

        // A window that grows and then stands still must not have to wait for
        // its next change. The time shows how the larger picture came.
        assert!(resize_window(
            &window,
            window.rect.width + 120.,
            window.rect.height + 80.
        ));
        let grown = Instant::now();
        session.resize(geometry(4)?)?;
        keyframe(geometry(4)?)?;
        let grown = grown.elapsed();

        test.close();
        lock(&session.done)
            .recv_timeout(LIMIT)
            .context("the capture outlives its window")?;
        assert_eq!(errors.try_recv().ok(), None);
        note(&format!("RAN: {NAME}: {} ms for a larger size", grown.as_millis()));
        Ok(())
    }

    /// Of the shared windows below.
    const SIZE: (u32, u32) = (240, 180);

    /// Where they stand at the right edge of the monitor, away from the windows
    /// of all other tests.
    fn left() -> i32 {
        // SAFETY: a query without pointers.
        unsafe { GetSystemMetrics(SM_CXSCREEN) - SIZE.0 as i32 }
    }

    /// In front of all other windows, and painted.
    fn open_painted(
        ex: WINDOW_EX_STYLE,
        style: WINDOW_STYLE,
        area: (i32, i32, i32, i32),
        owner: Option<HWND>,
        colour: u32,
    ) -> TestWindow {
        let test = TestWindow::open_as(ex | WS_EX_TOPMOST, style, area, owner);
        test.paint(colour);
        let flags = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE;
        // SAFETY: the test's own window, whose thread answers.
        unsafe { SetWindowPos(test.hwnd(), Some(HWND_TOPMOST), 0, 0, 0, 0, flags) }.expect("a window in front");
        test
    }

    /// A window to share. Without a frame, so that every pixel is known.
    fn plain_window(x: i32, y: i32) -> TestWindow {
        let area = (x, y, SIZE.0 as i32, SIZE.1 as i32);
        open_painted(WINDOW_EX_STYLE(0), WS_POPUP, area, None, GREEN)
    }

    /// A menu or a dialog of that window. The list of a drop-down field is a
    /// child of the desktop instead.
    fn menu(style: WINDOW_STYLE, area: (i32, i32, i32, i32), owner: HWND) -> TestWindow {
        open_painted(WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE, style, area, Some(owner), PURPLE)
    }

    fn alone(_: u32, _: u32) -> u32 {
        GREEN
    }

    fn with_menu(across: Range<u32>, down: Range<u32>) -> impl Fn(u32, u32) -> u32 {
        move |x, y| {
            if across.contains(&x) && down.contains(&y) {
                PURPLE
            } else {
                GREEN
            }
        }
    }

    /// Works as `run` does until every pixel is as expected, and returns the
    /// time that took. The picture then has to stay so for a while. On the way,
    /// it may only show the windows of the test, black before they are painted.
    fn until(worker: &mut WindowWorker, expected: impl Fn(u32, u32) -> u32) -> Result<Duration> {
        const STEADY: Duration = Duration::from_millis(200);
        let started = Instant::now();
        let mut reached: Option<Duration> = None;
        let mut last = String::from("none");
        loop {
            match reached {
                Some(reached) if started.elapsed() > reached + STEADY => return Ok(reached),
                None if started.elapsed() > LIMIT => bail!("the picture did not come, the last one: {last}"),
                _ => {}
            }
            worker.follow();
            worker.receive(PACE)?;
            let Some(picture) = worker.picture().filter(|_| worker.fresh()).cloned() else {
                continue;
            };
            worker.encoded = picture.number;
            ensure!(picture.size == SIZE, "a picture of another size: {:?}", picture.size);
            let pixels = pixels(&worker.publisher.device, &picture)?;
            let place = |i: usize| (i as u32 % SIZE.0, i as u32 / SIZE.0);
            let find = |wrong: &dyn Fn(usize) -> bool| {
                let found: Vec<usize> = (0..pixels.len()).filter(|&i| wrong(i)).collect();
                let (&first, &end) = (found.first()?, found.last()?);
                Some(format!(
                    "{} pixels from {:?} to {:?}, the first in {:#x}",
                    found.len(),
                    place(first),
                    place(end),
                    pixels[first]
                ))
            };
            if let Some(foreign) = find(&|i| ![GREEN, PURPLE, 0].contains(&pixels[i])) {
                bail!("something else is in the picture: {foreign}");
            }
            let wrong = find(&|i| {
                let (x, y) = place(i);
                pixels[i] != expected(x, y)
            });
            match wrong {
                Some(wrong) if reached.is_some() => bail!("an old picture came back: {wrong}"),
                Some(wrong) => last = wrong,
                None => {
                    reached.get_or_insert(started.elapsed());
                }
            }
        }
    }

    /// How many pictures the capture of the window gives in a second while the
    /// window does not change, and how many of them differ from the one before.
    fn still(worker: &mut WindowWorker, mut beside: impl FnMut()) -> Result<String> {
        let (mut pictures, mut changed) = (0, 0);
        let mut before: Option<Vec<u32>> = None;
        let started = Instant::now();
        while started.elapsed() < Duration::from_secs(1) {
            beside();
            worker.follow();
            if worker.receive(PACE)? {
                let picture = worker.latest.as_ref().context("no picture")?;
                let now = pixels(&worker.publisher.device, picture)?;
                pictures += 1;
                changed += u32::from(before.is_some_and(|before| before != now));
                before = Some(now);
            }
        }
        Ok(format!("{pictures} pictures a second, {changed} changed"))
    }

    /// The colours on the monitor in the middle of each edge of a window.
    fn edges(x: i32, y: i32) -> [u32; 4] {
        let (width, height) = (SIZE.0 as i32, SIZE.1 as i32);
        // SAFETY: the monitor's device context is released after its last use.
        unsafe {
            let monitor = GetDC(None);
            let colours = [
                (x + width / 2, y),
                (x + width - 1, y + height / 2),
                (x + width / 2, y + height - 1),
                (x, y + height / 2),
            ]
            .map(|(x, y)| GetPixel(monitor, x, y).0);
            ReleaseDC(None, monitor);
            colours
        }
    }

    #[test]
    fn a_menu_is_in_the_picture_of_its_window_while_it_is_open() -> Result<()> {
        const NAME: &str = "a menu over a window";
        if !can_capture(NAME) {
            return Ok(());
        }
        let _media = Media::start()?;
        let _dpi = Dpi::enter()?;
        // The right and the upper edge are those of the monitor. Windows may
        // draw a border there while it captures that.
        let left = left();
        let window = plain_window(left, 0);
        let mut worker = share(&window)?;
        until(&mut worker, alone)?;
        assert!(worker.screen.is_none());
        let quiet = still(&mut worker, || {})?;
        // What Windows says about its line along the edge is true.
        let marked = worker.capture.as_ref().is_some_and(Capture::marked);
        assert_eq!(edges(left, 0).iter().any(|colour| *colour != GREEN), marked);
        let look = Instant::now();
        worker.look()?;
        let look = look.elapsed();

        let mut popup = menu(WS_POPUP, (left + 40, 50, 100, 60), window.hwnd());
        let opened = until(&mut worker, with_menu(40..140, 50..110)).context("a menu")?;
        let mut purple = true;
        let beside = still(&mut worker, || {
            purple = !purple;
            popup.paint(if purple { PURPLE } else { 0 });
        })?;
        popup.close();
        let closed = until(&mut worker, alone).context("no menu any more")?;

        // It reaches beyond the window on two sides. Below a line, the edge shows the window alone.
        let edge = if marked { EDGE } else { 0 };
        // SAFETY: a query without arguments.
        let desktop = unsafe { GetDesktopWindow() };
        let mut list = menu(WS_CHILD, (left - 30, 150, 120, 80), desktop);
        let cut = until(&mut worker, with_menu(edge..90, 150..180 - edge)).context("a drop-down list")?;
        let flags = SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE;
        // SAFETY: the test's own window, whose thread answers.
        unsafe { SetWindowPos(window.hwnd(), None, left - 50, 40, 0, 0, flags) }?;
        let moved = with_menu(20..140, 110..180 - edge);
        let moved = until(&mut worker, moved).context("the window under the list moved")?;
        list.close();
        until(&mut worker, alone).context("no list any more")?;
        // After a while, the picture comes from the window alone again.
        assert!(wait(200, || {
            worker.follow();
            worker.screen.is_none()
        }));
        until(&mut worker, alone).context("the window alone")?;
        note(&format!(
            "RAN: {NAME}: there after {} ms, gone after {} ms, a list after {} ms, a move after {} ms, a look {} us; \
             the window alone {quiet}, beside a menu that changes {beside}; a line along the edge: {marked}",
            opened.as_millis(),
            closed.as_millis(),
            cut.as_millis(),
            moved.as_millis(),
            look.as_micros()
        ));
        Ok(())
    }

    /// Lets the worker run before something happens.
    fn soon<T: Send + 'static>(act: impl FnOnce() -> T + Send + 'static) -> JoinHandle<T> {
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(100));
            act()
        })
    }

    #[test]
    fn another_window_in_front_is_never_in_the_picture() -> Result<()> {
        const NAME: &str = "another window in front";
        if !can_capture(NAME) {
            return Ok(());
        }
        let _media = Media::start()?;
        let _dpi = Dpi::enter()?;
        let left = left();
        let window = plain_window(left, 260);
        let _popup = menu(WS_POPUP, (left + 40, 310, 100, 60), window.hwnd());
        // Two shared windows can need the monitor at the same time.
        let neighbour = plain_window(left - 260, 260);
        let _other = menu(WS_POPUP, (left - 160, 280, 100, 60), neighbour.hwnd());
        let (mut worker, mut second) = (share(&window)?, share(&neighbour)?);
        until(&mut worker, with_menu(40..140, 50..110)).context("a menu")?;
        until(&mut second, with_menu(100..200, 20..80)).context("a menu of another shared window")?;
        assert!(worker.screen.is_some() && second.screen.is_some());

        let area = (left + 60, 280, 170, 120);
        let opening = soon(move || open_painted(WINDOW_EX_STYLE(0), WS_OVERLAPPEDWINDOW, area, None, 0xd0d0d0));
        until(&mut worker, alone).context("a window in front")?;
        assert!(worker.screen.is_none());
        let mut front = opening.join().expect("a window in front");
        let closing = soon(move || front.close());
        let back = until(&mut worker, with_menu(40..140, 50..110)).context("no window in front any more")?;
        closing.join().expect("the window has gone");
        note(&format!("RAN: {NAME}: the menu is back after {} ms", back.as_millis()));
        Ok(())
    }
}
