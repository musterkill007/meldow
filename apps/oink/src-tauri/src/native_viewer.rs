//! Shows an extended display without the page's video element: frames go from
//! the network receiver straight to the GPU decoder and a picture window on
//! top of the page. Nothing buffers them on the way. Windows only; elsewhere,
//! and whenever this cannot start, the page's own WebRTC receiver shows the stream.

use oink_foundation::window_share::WindowGeometry;
use oink_present::{CursorBitmap, CursorOverlay, Event, Frame, Presenter, Rect, Stats, Window};
use oink_video::cursor::{CursorBitmap as SourceBitmap, CursorSample};
use oink_video::receiver::{ErrorCallback, FrameCallback, ReceivedFrame, Receiver, ReceiverCounters};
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
pub(crate) fn allowed() -> bool {
    cfg!(windows)
        && !UNAVAILABLE.load(Ordering::Relaxed)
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
    /// The first failure; presentation does not resume after one.
    error: Option<String>,
    cursor: CursorState,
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
                .filter(|picture| picture_matches(self.geometry, *picture))
                .map_or(0, |_| self.geometry.revision),
            error: self.error.clone(),
        };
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
        self.0.update(|state| state.geometry = geometry);
    }
}

/// One session's receiver and presenter.
pub(crate) struct NativeViewer {
    shared: Arc<Shared>,
    presenter: Arc<Presenter>,
    receiver: Arc<Receiver>,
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
        offer: &str,
    ) -> anyhow::Result<(Self, String)> {
        let shared = Arc::new(Shared {
            app: app.clone(),
            label: label.to_owned(),
            state: Mutex::new(State {
                geometry,
                picture: None,
                error: None,
                cursor: CursorState::default(),
                status: Status::default(),
                closed: false,
            }),
            cursor_presenter: OnceLock::new(),
            visible: AtomicBool::new(false),
        });
        let keyframes: Arc<OnceLock<Weak<Receiver>>> = Arc::new(OnceLock::new());
        let events = Arc::clone(&shared);
        let wanted = Arc::clone(&keyframes);
        let started = tauri::async_runtime::spawn_blocking(move || {
            Presenter::start(
                window,
                Arc::new(move |event| match event {
                    Event::Presented {
                        width,
                        height,
                        rtp_timestamp,
                    } => events.update(|state| {
                        state.picture = Some(Picture {
                            width,
                            height,
                            rtp_timestamp,
                        });
                    }),
                    Event::KeyframeNeeded => {
                        if let Some(receiver) = wanted.get().and_then(Weak::upgrade) {
                            receiver.request_keyframe();
                        }
                    }
                    Event::Failed(error) => {
                        // This machine decodes or presents unreliably: stay on the page's receiver from now on.
                        UNAVAILABLE.store(true, Ordering::Relaxed);
                        tracing::warn!(view = %events.label, %error,
                            "native extended display presentation failed; later sessions use the page's receiver");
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
                UNAVAILABLE.store(true, Ordering::Relaxed);
                return Err(error.context("this machine cannot present natively"));
            }
        };
        let frames = Arc::downgrade(&presenter);
        let failed = Arc::clone(&shared);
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
        let receiver = Arc::new(receiver);
        let _ = keyframes.set(Arc::downgrade(&receiver));
        tauri::async_runtime::spawn(report(
            Arc::downgrade(&shared),
            Arc::downgrade(&presenter),
            Arc::downgrade(&receiver),
        ));
        tracing::info!(view = label, "extended display is presented natively");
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
        let visible = rect.is_some() && shown && status.playing && status.error.is_none();
        self.shared.visible.store(visible, Ordering::Relaxed);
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
        tauri::async_runtime::spawn(async move {
            receiver.close().await;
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
async fn report(shared: Weak<Shared>, presenter: Weak<Presenter>, receiver: Weak<Receiver>) {
    let mut previous = (Instant::now(), ReceiverCounters::default());
    loop {
        tokio::time::sleep(REPORT_WINDOW).await;
        let (Some(shared), Some(presenter), Some(receiver)) =
            (shared.upgrade(), presenter.upgrade(), receiver.upgrade())
        else {
            return;
        };
        let stats = presenter.take_stats();
        let current = (Instant::now(), receiver.counters());
        let seconds = current.0.duration_since(previous.0).as_secs_f64().max(0.001);
        let (a, b) = (previous.1, current.1);
        let received = b.assembly.frames.saturating_sub(a.assembly.frames);
        let visible = shared.visible.load(Ordering::Relaxed);
        let overloaded = playback_pressure(&stats, received, seconds, visible);
        receiver.set_playback_pressure(overloaded);
        let pair = |mean: f64, max: f64| format!("{mean:.1}/{max:.1}");
        tracing::info!(
            view = %shared.label,
            refresh_hz = presenter.refresh_hz(),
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
            error: None,
            cursor: CursorState::default(),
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
        // A resize: the old picture keeps playing but no longer counts.
        state.geometry = WindowGeometry {
            width: 1920,
            height: 1080,
            ..geometry(2, Some(4000))
        };
        assert!(state.refresh());
        assert_eq!((state.status.playing, state.status.presented_revision), (true, 0));
        state.picture = Some(picture(1920, 1080, 4000));
        assert!(state.refresh());
        assert_eq!(state.status.presented_revision, 2);
        state.error.get_or_insert("first".into());
        assert!(state.refresh());
        state.error.get_or_insert("second".into());
        assert!(!state.refresh(), "only the first failure is reported");
        assert_eq!(state.status.error.as_deref(), Some("first"));
        assert_eq!(state.status.sequence, 5, "one step per reported change");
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
