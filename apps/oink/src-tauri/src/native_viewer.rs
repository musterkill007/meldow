//! Frames go from the network receiver straight to the GPU decoder and a
//! picture window above the page. Extended displays can fall back to the
//! page's WebRTC receiver. Independent windows share a native connection.

mod cadence;
mod group;
pub(crate) use group::WindowGroup;

use oink_foundation::window_share::WindowGeometry;
use oink_present::{CursorBitmap, CursorOverlay, Event, Frame, Presenter, Rect, Stats, Window};
use oink_video::cursor::{CursorBitmap as SourceBitmap, CursorSample};
use oink_video::receiver::{ErrorCallback, FrameCallback, ReceivedFrame, Receiver, ReceiverCounters, WindowTrack};
use serde::Serialize;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter, EventTarget};

/// Measured rates and delays are logged once per window.
const REPORT_WINDOW: Duration = Duration::from_secs(2);

/// Set when native presentation failed in a running session: later sessions
/// of this process use the page's receiver, which worked before this existed.
static UNAVAILABLE: AtomicBool = AtomicBool::new(false);

/// Whether a new session may try native presentation.
/// `MELDOW_VIEWER_NATIVE=0` keeps every session on the page's receiver.
pub(crate) fn allowed(independent: bool) -> bool {
    cfg!(any(target_os = "macos", windows))
        && (independent || !UNAVAILABLE.load(Ordering::Relaxed))
        && std::env::var_os("MELDOW_VIEWER_NATIVE").is_none_or(|value| value != "0")
}

/// What the viewer page needs to know about the native picture.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub(crate) struct Status {
    /// Counts the changes; the page ignores a status older than one it has.
    pub sequence: u64,
    /// A picture has been presented.
    pub playing: bool,
    /// The geometry revision the presented picture belongs to, 0 if none.
    pub presented_revision: u64,
    /// Why presentation ended.
    pub error: Option<String>,
}

impl Status {
    /// For a native picture that never started, for a reason the page's own
    /// receiver would meet as well. The page names the reason and ends the session.
    pub fn failed(error: &str) -> Self {
        Self {
            sequence: 1,
            error: Some(error.to_owned()),
            ..Self::default()
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Picture {
    width: u32,
    height: u32,
    rtp_timestamp: u32,
}

/// RTP's 32-bit clock wraps; an older picture must not unlock a newer geometry.
fn picture_matches(geometry: WindowGeometry, picture: Picture) -> bool {
    geometry.rtp_timestamp.is_some_and(|anchor| {
        picture.width == geometry.width
            && picture.height == geometry.height
            && picture.rtp_timestamp.wrapping_sub(anchor) < 0x8000_0000
    })
}

struct State {
    geometry: WindowGeometry,
    picture: Option<Picture>,
    /// The anchor that the pictures have reached. The clock does not decide about it again: half a
    /// turn takes less than seven hours, and a display that only moves keeps its anchor.
    reached: Option<u32>,
    /// The first failure; presentation does not resume after one.
    error: Option<String>,
    cursor: CursorState,
    cadence: cadence::Cadence,
    /// What the page was last told.
    status: Status,
    closed: bool,
}

#[derive(Default)]
struct CursorState {
    latest: Option<(u64, CursorOverlay)>,
    /// Reuse the same drawing bitmap for every movement of a given shape.
    bitmap: Option<(Arc<SourceBitmap>, Arc<CursorBitmap>)>,
}

impl CursorState {
    fn update(&mut self, sample: Option<(u64, CursorSample)>) {
        self.latest = sample.and_then(|(revision, sample)| {
            let CursorSample::Visible { x, y, bitmap } = sample else {
                return None;
            };
            if self
                .bitmap
                .as_ref()
                .is_none_or(|(source, _)| !Arc::ptr_eq(source, &bitmap))
            {
                let converted = Arc::new(CursorBitmap {
                    width: bitmap.width,
                    height: bitmap.height,
                    hot_x: bitmap.hot_x,
                    hot_y: bitmap.hot_y,
                    bgra: Arc::clone(&bitmap.bgra),
                });
                self.bitmap = Some((bitmap, converted));
            }
            let (_, bitmap) = self.bitmap.as_ref()?;
            Some((
                revision,
                CursorOverlay {
                    x,
                    y,
                    bitmap: Arc::clone(bitmap),
                },
            ))
        });
    }

    fn visible(&self, status: &Status) -> Option<CursorOverlay> {
        let (revision, cursor) = self.latest.as_ref()?;
        (*revision == status.presented_revision && status.error.is_none()).then(|| cursor.clone())
    }
}

impl State {
    /// Recomputes the status; `true` if it changed.
    fn refresh(&mut self) -> bool {
        let status = Status {
            sequence: self.status.sequence,
            playing: self.picture.is_some(),
            presented_revision: self
                .picture
                .filter(|picture| {
                    picture_matches(self.geometry, *picture)
                        || (self.reached.is_some()
                            && self.reached == self.geometry.rtp_timestamp
                            && (picture.width, picture.height) == (self.geometry.width, self.geometry.height))
                })
                .map_or(0, |_| self.geometry.revision),
            error: self.error.clone(),
        };
        if status.presented_revision != 0 {
            self.reached = self.geometry.rtp_timestamp;
        }
        if status == self.status {
            return false;
        }
        self.status = Status {
            sequence: status.sequence + 1,
            ..status
        };
        true
    }
}

/// Shared with the presentation and receive threads. They never take the
/// viewer registry's lock, so neither can hold up the window's thread.
struct Shared {
    app: AppHandle,
    label: String,
    state: Mutex<State>,
    cursor_presenter: OnceLock<Weak<Presenter>>,
    visible: AtomicBool,
    media: OnceLock<Weak<Media>>,
}

impl Shared {
    /// Applies `change`, then tells the page and the input surface if the status changed.
    fn update(&self, change: impl FnOnce(&mut State)) {
        let status = {
            let mut state = lock(&self.state);
            if state.closed {
                return;
            }
            change(&mut state);
            if !state.refresh() {
                return;
            }
            self.refresh_cursor(&state);
            state.status.clone()
        };
        let _ = self.app.emit_to(
            EventTarget::webview_window(self.label.clone()),
            "viewer-native",
            &status,
        );
        let label = self.label.clone();
        crate::app::on_main(&self.app, move |app| crate::viewer::refresh_surface(app, &label));
    }

    fn fail(&self, error: String) {
        self.update(|state| {
            state.error.get_or_insert(error);
        });
    }

    fn update_cursor(&self, sample: Option<(u64, CursorSample)>) {
        let mut state = lock(&self.state);
        if state.closed
            || sample
                .as_ref()
                .is_some_and(|(revision, _)| *revision < state.geometry.revision)
        {
            return;
        }
        state.cursor.update(sample);
        self.refresh_cursor(&state);
    }

    fn refresh_cursor(&self, state: &State) {
        if let Some(presenter) = self.cursor_presenter.get().and_then(Weak::upgrade) {
            presenter.set_cursor(state.cursor.visible(&state.status));
        }
    }
}

/// Tells a session's native picture about the source's geometry. Call it
/// without holding the viewer registry's lock: a change refreshes the input
/// surface, which takes that lock on the window's thread.
#[derive(Clone)]
pub(crate) struct GeometrySink(Arc<Shared>);

impl GeometrySink {
    /// A picture of the previous geometry no longer counts.
    pub fn changed(&self, geometry: WindowGeometry) {
        self.0.update(|state| {
            if geometry.revision > state.geometry.revision
                || (geometry.revision == state.geometry.revision && state.geometry.rtp_timestamp.is_none())
            {
                state.geometry = geometry;
            }
        });
        // The first keyframe may have reached the track before signaling
        // delivered its RTP anchor. Until then a reused slot stays blank.
        if let Some(media) = self.0.media.get().and_then(Weak::upgrade)
            && let Media::Track(track) = media.as_ref()
            && let Some(anchor) = lock(&self.0.state).geometry.rtp_timestamp
        {
            track.update_anchor(anchor);
        }
    }
}

/// WebRTC feedback and accounting are per video track, even when the
/// underlying peer connection is shared.
enum Media {
    Display(Receiver),
    Track(WindowTrack),
}

impl Media {
    fn request_keyframe(&self) {
        match self {
            Self::Display(receiver) => receiver.request_keyframe(),
            Self::Track(track) => track.request_keyframe(),
        }
    }

    fn counters(&self) -> ReceiverCounters {
        match self {
            Self::Display(receiver) => receiver.counters(),
            Self::Track(track) => track.counters(),
        }
    }
}

pub(crate) struct Subscription {
    pub group: Arc<WindowGroup>,
    pub slot: usize,
}

/// One session's receiver and presenter.
pub(crate) struct NativeViewer {
    shared: Arc<Shared>,
    presenter: Arc<Presenter>,
    receiver: Arc<Media>,
}

impl NativeViewer {
    /// Starts presenting into `window`, answers `offer`, and returns the
    /// answer for the source. Fails without side effects when this machine
    /// cannot present natively. Must not run on the window's own thread.
    pub async fn start(
        app: &AppHandle,
        label: &str,
        window: Window,
        geometry: WindowGeometry,
        offer: Option<&str>,
        subscription: Option<Subscription>,
    ) -> anyhow::Result<(Self, Option<String>)> {
        let independent = subscription.is_some();
        let shared = Arc::new(Shared {
            app: app.clone(),
            label: label.to_owned(),
            state: Mutex::new(State {
                geometry,
                picture: None,
                reached: None,
                error: None,
                cursor: CursorState::default(),
                cadence: cadence::Cadence::default(),
                status: Status::default(),
                closed: false,
            }),
            cursor_presenter: OnceLock::new(),
            visible: AtomicBool::new(false),
            media: OnceLock::new(),
        });
        let events = Arc::clone(&shared);
        let started = tauri::async_runtime::spawn_blocking(move || {
            let start = if independent {
                Presenter::start_independent
            } else {
                Presenter::start
            };
            start(
                window,
                Arc::new(move |event| match event {
                    Event::Presented {
                        width,
                        height,
                        rtp_timestamp,
                    } => events.update(|state| {
                        if events.visible.load(Ordering::Relaxed) {
                            state.cadence.presented(Instant::now());
                        }
                        state.picture = Some(Picture {
                            width,
                            height,
                            rtp_timestamp,
                        });
                    }),
                    Event::KeyframeNeeded => {
                        if let Some(receiver) = events.media.get().and_then(Weak::upgrade) {
                            receiver.request_keyframe();
                        }
                    }
                    Event::Failed(error) => {
                        // A single failed track must not force every extended
                        // display on this machine onto the page receiver.
                        if !independent {
                            UNAVAILABLE.store(true, Ordering::Relaxed);
                        }
                        tracing::warn!(view = %events.label, %error, "native presentation failed");
                        events.fail(error);
                    }
                }),
            )
        })
        .await?;
        let presenter = match started {
            Ok(presenter) => Arc::new(presenter),
            Err(error) => {
                // No hardware decoder, no device, or a start that timed out:
                // do not make every later session wait for the same answer.
                if !independent {
                    UNAVAILABLE.store(true, Ordering::Relaxed);
                }
                return Err(error.context("this machine cannot present natively"));
            }
        };
        let frames = Arc::downgrade(&presenter);
        let on_frame: FrameCallback = Arc::new(move |frame: ReceivedFrame| {
            if let Some(presenter) = frames.upgrade() {
                presenter.submit(Frame {
                    data: frame.data,
                    rtp_timestamp: frame.rtp_timestamp,
                    keyframe: frame.keyframe,
                    width: frame.width,
                    height: frame.height,
                    first_packet: frame.first_packet,
                    completed: frame.completed,
                });
            }
        });
        // macOS may ask the person first. The page then tells them to look for it.
        #[cfg(target_os = "macos")]
        if let Some(offer) = offer {
            oink_video::receiver::wait_for_local_network(offer, || {
                let _ = app.emit_to(EventTarget::webview_window(label), "viewer-local-network", ());
            })
            .await?;
        }
        let (receiver, answer) = if let Some(Subscription { group, slot }) = subscription {
            let (track, answer) = group.attach(slot, &shared, offer, on_frame).await?;
            (Media::Track(track), answer)
        } else {
            let offer = offer.ok_or_else(|| anyhow::anyhow!("the extended display has no offer"))?;
            let failed = Arc::clone(&shared);
            let on_error: ErrorCallback = Arc::new(move |error| failed.fail(error));
            let (receiver, answer) = if presenter.cursor_available() {
                let _ = shared.cursor_presenter.set(Arc::downgrade(&presenter));
                let cursor = Arc::clone(&shared);
                Receiver::answer_with_cursor(
                    offer,
                    on_frame,
                    on_error,
                    Arc::new(move |sample| cursor.update_cursor(sample)),
                )
                .await?
            } else {
                Receiver::answer(offer, on_frame, on_error).await?
            };
            (Media::Display(receiver), Some(answer))
        };
        let receiver = Arc::new(receiver);
        let _ = shared.media.set(Arc::downgrade(&receiver));
        tauri::async_runtime::spawn(report(
            Arc::downgrade(&shared),
            Arc::downgrade(&presenter),
            Arc::downgrade(&receiver),
        ));
        if independent {
            tracing::info!(view = label, "independent window is presented natively");
        } else {
            tracing::info!(view = label, "extended display is presented natively");
        }
        Ok((
            Self {
                shared,
                presenter,
                receiver,
            },
            answer,
        ))
    }

    pub fn status(&self) -> Status {
        lock(&self.shared.state).status.clone()
    }

    pub fn last_picture_at(&self) -> Option<Instant> {
        lock(&self.shared.state).cadence.last
    }

    /// Restore the cached image first. A stale or hidden track also needs
    /// a fresh source picture, even when the application hasn't changed.
    pub fn request_refresh(&self) {
        self.presenter.repaint();
        if self
            .last_picture_at()
            .is_none_or(|t| t.elapsed() >= Duration::from_millis(250))
        {
            self.receiver.request_keyframe();
        }
    }

    pub fn geometry(&self) -> GeometrySink {
        GeometrySink(Arc::clone(&self.shared))
    }

    pub fn set_refresh_hz(&self, hz: u32) {
        self.presenter.set_refresh_hz(hz);
    }

    /// Keeps the picture window on `rect` of the viewer's client area, and
    /// visible there if `shown` and a picture exists; hidden, the page's own
    /// status shows through. Without a rectangle it is only hidden.
    pub fn place(&self, rect: Option<Rect>, shown: bool, toolbar_top: Option<i32>) {
        let status = self.status();
        if let Media::Track(track) = self.receiver.as_ref() {
            track.set_visible(shown);
        }
        let visible = rect.is_some() && shown && status.playing && status.error.is_none();
        if self.shared.visible.swap(visible, Ordering::Relaxed) && !visible {
            lock(&self.shared.state).cadence.hidden();
        }
        match rect {
            Some(rect) => {
                self.presenter.place(rect, visible);
                let height = toolbar_top
                    .map(|top| (top - rect.y).max(0))
                    .filter(|h| *h < rect.height);
                self.presenter.clip_height(height);
            }
            None => self.presenter.hide(),
        }
    }

    /// Stops receiving and presenting. Nothing is reported afterwards.
    pub fn close(self) {
        lock(&self.shared.state).closed = true;
        self.presenter.hide();
        let Self {
            presenter, receiver, ..
        } = self;
        // Retire callbacks before a different window can attach to this slot.
        if let Media::Track(track) = receiver.as_ref() {
            track.detach();
        }
        tauri::async_runtime::spawn(async move {
            if let Media::Display(display) = receiver.as_ref() {
                display.close().await;
            }
            drop(presenter);
        });
    }
}

/// The monitor's peak rate isn't the offered workload. A source sending 60
/// pictures/s to a 144 Hz panel still gives the decoder 16.7 ms per picture.
/// A single late packet or a resize can supersede pictures without a slow GPU.
fn playback_pressure(stats: &Stats, received: u64, seconds: f64, visible: bool) -> bool {
    if !visible || stats.presented == 0 || stats.decoded < 12 || (received as f64) < seconds * 20.0 {
        return false;
    }
    let budget = seconds * 1000.0 / received as f64;
    let decode = stats.decode.mean_ms(stats.decoded);
    let present = stats.present.mean_ms(stats.presented);
    let queue = stats.queue.mean_ms(stats.presented);
    let replaced = stats.superseded as f64 / stats.decoded as f64;
    decode + present >= budget
        || (queue >= budget && replaced >= 0.05)
        || (replaced >= 0.15 && (queue >= budget * 0.5 || decode + present >= budget * 0.7))
}

/// Logs measured rates and per-stage delays once per window while the session lives.
async fn report(shared: Weak<Shared>, presenter: Weak<Presenter>, receiver: Weak<Media>) {
    // Reused window slots keep cumulative counters for the life of the connection.
    let initial = receiver.upgrade().map(|media| media.counters()).unwrap_or_default();
    let mut previous = (Instant::now(), initial);
    loop {
        tokio::time::sleep(REPORT_WINDOW).await;
        let (Some(shared), Some(presenter), Some(receiver)) =
            (shared.upgrade(), presenter.upgrade(), receiver.upgrade())
        else {
            return;
        };
        let stats = presenter.take_stats();
        let intervals = lock(&shared.state).cadence.take();
        let (gaps, p95, long_gaps) = cadence::summarize(intervals);
        let current = (Instant::now(), receiver.counters());
        let seconds = current.0.duration_since(previous.0).as_secs_f64().max(0.001);
        let (a, b) = (previous.1, current.1);
        let received = b.assembly.frames.saturating_sub(a.assembly.frames);
        let visible = shared.visible.load(Ordering::Relaxed);
        let overloaded = playback_pressure(&stats, received, seconds, visible);
        match receiver.as_ref() {
            Media::Display(display) => display.set_playback_pressure(overloaded),
            Media::Track(track) => track.set_playback_pressure(overloaded),
        }
        let pair = |mean: f64, max: f64| format!("{mean:.1}/{max:.1}");
        tracing::info!(
            view = %shared.label,
            independent = matches!(receiver.as_ref(), Media::Track(_)),
            refresh_hz = presenter.refresh_hz(),
            picture_intervals = gaps,
            picture_interval_p95_ms = %format!("{p95:.2}"),
            picture_intervals_over_33ms = long_gaps,
            visible,
            overloaded,
            window_ms = (seconds * 1000.0).round() as u64,
            presented_fps = %format!("{:.1}", stats.presented as f64 / seconds),
            received_fps = %format!("{:.1}", received as f64 / seconds),
            picture_px = ?stats.picture,
            client_px = ?stats.client,
            destination_px = ?stats.destination,
            scaled_frames = stats.scaled,
            mbit_per_s = %format!("{:.2}", (b.bytes - a.bytes) as f64 * 8.0 / seconds / 1e6),
            presented = stats.presented,
            decoded = stats.decoded,
            superseded = stats.superseded,
            dropped = stats.dropped,
            decoder_held_max = stats.decoder_held_max,
            // Mean/maximum milliseconds per presented picture.
            receive_ms = %pair(stats.receive.mean_ms(stats.presented), stats.receive.max_ms()),
            queue_ms = %pair(stats.queue.mean_ms(stats.presented), stats.queue.max_ms()),
            decode_ms = %pair(stats.decode.mean_ms(stats.decoded), stats.decode.max_ms()),
            present_ms = %pair(stats.present.mean_ms(stats.presented), stats.present.max_ms()),
            first_packet_to_present_ms = %pair(stats.total.mean_ms(stats.presented), stats.total.max_ms()),
            keyframes = b.assembly.keyframes - a.assembly.keyframes,
            retransmit_requests = b.assembly.retransmit_requests - a.assembly.retransmit_requests,
            recovered_packets = b.assembly.recovered_packets - a.assembly.recovered_packets,
            restarts = b.assembly.restarts - a.assembly.restarts,
            keyframe_requests = b.keyframe_requests - a.keyframe_requests,
            "viewer native rate"
        );
        previous = current;
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use super::*;
    use oink_foundation::window_share::WindowRect;

    #[test]
    fn playback_feedback_uses_actual_load_and_ignores_idle_or_hidden_pictures() {
        let mut stats = Stats {
            decoded: 120,
            presented: 120,
            ..Default::default()
        };
        stats.decode.total_us = 120 * 10_000;
        // The same 10ms cost fits a 60Hz stream but cannot sustain 120Hz.
        assert!(!playback_pressure(&stats, 120, 2., true));
        stats.decoded = 240;
        stats.presented = 240;
        stats.decode.total_us = 240 * 10_000;
        assert!(playback_pressure(&stats, 240, 2., true));
        assert!(!playback_pressure(&stats, 240, 2., false));
        assert!(!playback_pressure(&stats, 8, 2., true));
        assert!(!playback_pressure(&Stats::default(), 240, 2., true));
    }

    #[test]
    fn replacement_pressure_needs_local_work_or_queueing() {
        let mut stats = Stats {
            decoded: 240,
            presented: 192,
            superseded: 48,
            ..Default::default()
        };
        // Reassembly of a network burst can deliver several frames at once.
        stats.receive.total_us = 192 * 20_000;
        assert!(!playback_pressure(&stats, 240, 2., true));
        stats.queue.total_us = 192 * 5_000;
        assert!(playback_pressure(&stats, 240, 2., true));
    }

    fn geometry(revision: u64, anchor: Option<u32>) -> WindowGeometry {
        WindowGeometry {
            revision,
            rtp_timestamp: anchor,
            rect: WindowRect {
                x: 0.,
                y: 0.,
                width: 1600.,
                height: 900.,
            },
            width: 1600,
            height: 900,
        }
    }

    fn picture(width: u32, height: u32, rtp_timestamp: u32) -> Picture {
        Picture {
            width,
            height,
            rtp_timestamp,
        }
    }

    #[test]
    fn a_picture_unlocks_a_geometry_only_from_its_anchor_on_and_at_its_size() {
        let anchored = geometry(3, Some(90_000));
        assert!(picture_matches(anchored, picture(1600, 900, 90_000)));
        assert!(picture_matches(anchored, picture(1600, 900, 91_500)));
        assert!(
            !picture_matches(anchored, picture(1600, 900, 88_500)),
            "an older picture"
        );
        assert!(!picture_matches(anchored, picture(1920, 1080, 91_500)), "another size");
        assert!(
            !picture_matches(geometry(3, None), picture(1600, 900, 91_500)),
            "no anchor yet"
        );
        // The 32-bit clock wraps: just after the wrap is newer, half a turn away is not.
        let late = geometry(4, Some(u32::MAX - 100));
        assert!(picture_matches(late, picture(1600, 900, 50)));
        let half_a_turn = (u32::MAX - 100).wrapping_add(0x8000_0000);
        assert!(picture_matches(late, picture(1600, 900, half_a_turn - 1)));
        assert!(!picture_matches(late, picture(1600, 900, half_a_turn)));
    }

    #[test]
    fn status_follows_pictures_geometry_and_the_first_failure() {
        let mut state = State {
            geometry: geometry(1, None),
            picture: None,
            reached: None,
            error: None,
            cursor: CursorState::default(),
            cadence: cadence::Cadence::default(),
            status: Status::default(),
            closed: false,
        };
        assert!(!state.refresh(), "nothing presented yet");
        state.picture = Some(picture(1600, 900, 1000));
        assert!(state.refresh());
        assert_eq!((state.status.playing, state.status.presented_revision), (true, 0));
        assert_eq!(state.status.sequence, 1);
        // The anchor arrives: the picture already shown belongs to revision 1.
        state.geometry = geometry(1, Some(900));
        assert!(state.refresh());
        assert_eq!(state.status.presented_revision, 1);
        state.picture = Some(picture(1600, 900, 2500));
        assert!(!state.refresh(), "more pictures of the same revision change nothing");
        let late = 900 + 0x8000_0000;
        state.picture = Some(picture(1600, 900, late));
        assert!(!state.refresh(), "nor does half a turn of the clock, hours later");
        // Then the display moves and keeps its anchor. What it shows still counts.
        state.geometry = geometry(2, Some(900));
        assert!(state.refresh());
        assert_eq!(state.status.presented_revision, 2);
        // A resize: the old picture keeps playing but no longer counts.
        let resized = |revision, anchor| WindowGeometry {
            width: 1920,
            height: 1080,
            ..geometry(revision, anchor)
        };
        for anchor in [None, Some(late + 4000)] {
            state.geometry = resized(3, anchor);
            state.refresh();
            assert_eq!((state.status.playing, state.status.presented_revision), (true, 0));
        }
        state.picture = Some(picture(1920, 1080, late + 4000));
        assert!(state.refresh());
        assert_eq!(state.status.presented_revision, 3);
        // The same size after an interruption: a picture from before it no longer counts either.
        for anchor in [None, Some(late + 9000)] {
            state.geometry = resized(4, anchor);
            state.refresh();
            assert_eq!((state.status.playing, state.status.presented_revision), (true, 0));
        }
        state.picture = Some(picture(1920, 1080, late + 9000));
        assert!(state.refresh());
        assert_eq!(state.status.presented_revision, 4);
        state.error.get_or_insert("first".into());
        assert!(state.refresh());
        state.error.get_or_insert("second".into());
        assert!(!state.refresh(), "only the first failure is reported");
        assert_eq!(state.status.error.as_deref(), Some("first"));
        assert_eq!(state.status.sequence, 8, "one step per reported change");
    }

    #[test]
    fn cursor_waits_for_matching_video_geometry_and_reuses_its_bitmap() {
        let mut cursor = CursorState::default();
        let mut status = Status {
            playing: true,
            presented_revision: 1,
            ..Status::default()
        };
        let image = Arc::new(SourceBitmap {
            width: 1,
            height: 1,
            hot_x: 0,
            hot_y: 0,
            bgra: Arc::from([0, 0, 0, 255]),
        });
        cursor.update(Some((
            2,
            CursorSample::Visible {
                x: 10,
                y: 3,
                bitmap: Arc::clone(&image),
            },
        )));
        assert!(cursor.visible(&status).is_none());
        status.presented_revision = 2;
        let first = cursor.visible(&status).unwrap();
        cursor.update(Some((
            2,
            CursorSample::Visible {
                x: 20,
                y: 3,
                bitmap: image,
            },
        )));
        let newest = cursor.visible(&status).unwrap();
        assert_eq!(newest.x, 20);
        assert!(Arc::ptr_eq(&newest.bitmap, &first.bitmap));
        cursor.update(Some((2, CursorSample::Hidden)));
        assert!(cursor.visible(&status).is_none());
    }

    #[test]
    fn the_page_receives_snake_case_status_fields() {
        let value = serde_json::to_value(Status {
            sequence: 3,
            playing: true,
            presented_revision: 7,
            error: None,
        })
        .unwrap();
        assert_eq!(
            value,
            serde_json::json!({ "sequence": 3, "playing": true, "presented_revision": 7, "error": null })
        );
    }
}
