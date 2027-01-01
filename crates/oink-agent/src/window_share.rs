//! One owner for capture, paired signaling, viewer state and terminal input.
//! A source shares one extended display per device: it starts empty, any
//! number of windows move on and off it, and only stopping the share ends it.
//! [`conflict`] says what a device may give and show at the same time;
//! identities remain session scoped.
mod independent;
mod monitor;
mod placement;
#[cfg(target_os = "macos")]
mod places;
/// Elsewhere every window stays in its place when the displays change.
#[cfg(not(target_os = "macos"))]
mod places {
    use oink_foundation::window_share::{WindowInfo, WindowRect};

    pub(super) struct Change;
    impl Change {
        pub(super) fn begin() -> Self {
            Self
        }
    }
    pub(super) fn take(_: &WindowInfo) {}
    pub(super) fn keep(_: &WindowInfo, _: WindowRect) {}
    pub(super) fn settling() -> bool {
        false
    }
    pub(crate) fn settle() {}
}
pub(crate) use places::settle;
mod request;
#[cfg(any(target_os = "macos", windows))]
pub(crate) use request::source_paused;
mod resume;
mod screen;
mod snapshot;
pub(crate) mod wire;
use crate::{
    api::{ApiError, ApiEvent, ApiResult, DisplayAvailability, DisplayDirections},
    config_module::{ConfigChange, Item},
    node::{Node, lock},
    streams::{StreamModule, window_share::WindowStreams},
    threads::input::InputCommand,
};
use independent::Recovery;
use oink_display::layout::ScreenId;
use oink_foundation::{DeviceId, display::DisplayInfo, input::MouseButton, session::Boot, window_share::*};
use oink_network::link::{ModuleEvent, ModulePort};
use oink_routing::WindowDragEvent;
#[cfg(target_os = "macos")]
pub(crate) use request::recording;
use screen::ExtendedScreen;
use snapshot::Snapshot;
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::sync::mpsc;
use wire::Action;

/// Viewer sizes arrive continuously while a window is dragged; resize the
/// extended display once the size has settled. The same goes for its monitor.
const RESIZE_SETTLE: Duration = Duration::from_millis(300);
/// Reports of the pointer that wait for the owner. A mouse can send a thousand in a second, and the
/// program of a window that goes to the other computer can hold the owner up for longer.
const VIEWER_INPUTS: usize = 4096;

struct Prepared {
    sender: Arc<oink_video::Sender>,
    sdp: String,
    screen: Arc<Mutex<ExtendedScreen>>,
    geometry: WindowGeometry,
    source_display_key: Option<String>,
}

impl Prepared {
    /// A stop can overtake the queued preparation result. Drain capture before
    /// retiring the native display.
    async fn discard(result: Result<Self, String>) {
        if let Ok(prepared) = result {
            prepared.sender.close().await;
            let _ = tokio::task::spawn_blocking(move || drop(prepared.screen)).await;
        }
    }
}

struct Resized {
    actual_hz: u32,
    rect: WindowRect,
    mode: DisplayMode,
    viewer: ViewerSize,
}

async fn verify_screen(screen: &Arc<Mutex<ExtendedScreen>>) -> Result<(), String> {
    let screen = Arc::clone(screen);
    tokio::task::spawn_blocking(move || lock(&screen).verify_binding())
        .await
        .map_err(|error| error.to_string())?
}

/// An answer acknowledgement often carries precisely the geometry in the
/// offer. It can establish a binding without changing the input revision.
fn accept_viewer_key(view: &mut WindowSession, key: Option<String>) -> Result<bool, &'static str> {
    if view.direction != WindowDirection::Viewer || view.state != WindowState::Ready || !view.display {
        return Ok(false);
    }
    if view.source_display_key == key {
        return Ok(false);
    }
    if view.source_display_key.is_some() || !key.as_deref().is_some_and(valid_source_display_key) {
        return Err(screen::IDENTITY_LOST);
    }
    view.source_display_key = key;
    Ok(true)
}

/// Source only: names the monitor that shows the extended display, if any. The pointer of
/// this computer leaves the display from there.
fn publish_place(node: &Node, view: &WindowSession) {
    if view.direction == WindowDirection::Source
        && let (Some(key), Ok(group)) = (&view.source_display_key, node.link_config())
    {
        let shown = view.place.as_ref().filter(|place| place.covers);
        group.place_virtual_display(key.clone(), shown.map(|place| ScreenId::new(view.peer, &place.monitor)));
    }
}

fn button_held(node: &Node) -> bool {
    [MouseButton::Left, MouseButton::Right, MouseButton::Middle]
        .into_iter()
        .any(|button| node.input_backend().system_button_state(button) == Some(true))
}

/// The monitor that shows most of a window, if any.
fn monitor_under(displays: &[DisplayInfo], area: WindowRect) -> Option<String> {
    let shared = |d: &DisplayInfo| {
        let w = (area.x + area.width).min(d.bounds.right()) - area.x.max(d.bounds.x);
        let h = (area.y + area.height).min(d.bounds.bottom()) - area.y.max(d.bounds.y);
        w.max(0.) * h.max(0.)
    };
    displays
        .iter()
        .map(|d| (shared(d), d))
        .filter(|(area, _)| *area > 0.)
        .max_by(|a, b| a.0.total_cmp(&b.0))
        .map(|(_, d)| d.key.clone())
}

fn invalid(message: impl Into<String>) -> ApiError {
    ApiError::InvalidArgument {
        message: message.into(),
    }
}
fn unavailable(message: impl Into<String>) -> ApiError {
    ApiError::Unavailable {
        message: message.into(),
    }
}
fn state_error(message: impl Into<String>) -> ApiError {
    ApiError::InvalidState {
        message: message.into(),
    }
}
const UNSUPPORTED: &str =
    "extended_display_unsupported: update Meldow on the paired device to use this display direction";

fn unsupported() -> ApiError {
    ApiError::Unsupported {
        message: UNSUPPORTED.into(),
    }
}

/// Describes the extended display in the offer's window slot: a viewer of the
/// first release never receives it, as those peers lack the display capability.
fn display_window(peer: DeviceId, name: &str, rect: WindowRect) -> WindowInfo {
    let mut app_name = if name.trim().is_empty() { "Meldow" } else { name }.to_string();
    while app_name.len() > 1024 {
        app_name.pop();
    }
    WindowInfo {
        id: screen::display_serial(peer),
        pid: i32::try_from(std::process::id()).unwrap_or(i32::MAX),
        app_name,
        title: "Extended display".into(),
        rect,
    }
}
fn session_id() -> ApiResult<String> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).map_err(|e| unavailable(e.to_string()))?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

fn placeholder(peer: DeviceId, id: String, name: &str, direction: WindowDirection) -> WindowSession {
    // Placeholder until the extended display exists; the offer carries its real rectangle.
    let (width, height) = encode_size(DEFAULT_SCREEN_POINTS, None);
    let placeholder = WindowRect {
        x: 0.,
        y: 0.,
        width: DEFAULT_SCREEN_POINTS.0 as f64,
        height: DEFAULT_SCREEN_POINTS.1 as f64,
    };
    let geometry = WindowGeometry {
        revision: 1,
        rtp_timestamp: None,
        rect: placeholder,
        width,
        height,
    };
    WindowSession {
        id,
        peer,
        source_window: display_window(peer, name, placeholder),
        geometry,
        direction,
        state: WindowState::Connecting,
        offer_sdp: None,
        error: None,
        display: true,
        source_display_key: None,
        place: None,
        held: None,
        released: None,
        icon: None,
        minimized: false,
        show_in: None,
        interrupted: false,
    }
}

/// Why something new cannot begin beside what is `shared` already. A computer gives either its
/// screen or single windows, whatever it shows meanwhile. All of it goes on with one peer, and
/// only one screen is extended at a time. The interface has the same rule in `sharingIssue`.
fn conflict(
    shared: &[&WindowSession],
    peer: DeviceId,
    direction: WindowDirection,
    display: bool,
) -> Option<&'static str> {
    if display && shared.iter().any(|s| s.display) {
        Some(request::BUSY)
    } else if shared.iter().any(|s| s.peer != peer) {
        Some(independent::OTHER_PEER)
    } else if shared.iter().any(|s| s.direction == direction && s.display != display) {
        Some(if display {
            independent::GIVES_WINDOWS
        } else {
            independent::GIVES_SCREEN
        })
    } else {
        None
    }
}

type Reply<T> = std::sync::mpsc::SyncSender<ApiResult<T>>;
enum Command {
    /// Puts the owner into a state that takes native work to reach.
    #[cfg(all(test, debug_assertions))]
    Test(Box<dyn FnOnce(&mut Owner) + Send>),
    IndependentStart {
        peer: DeviceId,
        reply: Reply<WindowSession>,
    },
    IndependentStopEmpty {
        id: String,
        reply: Reply<bool>,
    },
    IndependentSend {
        peer: DeviceId,
        id: u32,
        pid: i32,
        reply: Reply<()>,
    },
    AppVisibility {
        id: String,
        visible: bool,
        focused: bool,
    },
    /// The left button drags something on this computer, perhaps a window.
    WindowDrag(WindowDragEvent),
    RequestDisplay {
        peer: DeviceId,
        reply: Reply<WindowSession>,
    },
    Start {
        peer: DeviceId,
        reply: Reply<WindowSession>,
    },
    Answer {
        id: String,
        sdp: String,
        reply: Reply<()>,
    },
    Prepared {
        id: String,
        // Keep the offer out of every input and resize queue slot.
        result: Box<Result<Prepared, String>>,
    },
    /// Viewer side: the local picture area changed.
    ViewerSize {
        id: String,
        size: ViewerSize,
    },
    /// Viewer side: the window moved, or began or stopped to cover a monitor.
    ViewerPlace {
        id: String,
        area: WindowRect,
        covers: bool,
    },
    /// Either side: the person has chosen the monitor for the extended display.
    ShowOn {
        id: String,
        monitor: String,
        reply: Reply<()>,
    },
    /// Source side: the extended display finished resizing.
    Resized {
        id: String,
        result: Result<Resized, String>,
    },
    Answered {
        id: String,
        result: Result<(), String>,
    },
    Surface {
        surface: WindowSurface,
        generation: u64,
    },
}
#[derive(Clone, Debug)]
pub(crate) struct Handle {
    tx: mpsc::Sender<Command>,
    snapshot: Arc<Mutex<Snapshot>>,
    catalog: Arc<Mutex<independent::Catalog>>,
    directions: Arc<Mutex<Vec<DisplayDirections>>>,
    input: std::sync::Weak<crate::threads::input::InputThread>,
    surface_generation: Arc<std::sync::atomic::AtomicU64>,
    surface_gate: Arc<Mutex<()>>,
    wake: Arc<tokio::sync::Notify>,
}
impl Handle {
    pub fn sessions(&self) -> Vec<WindowSession> {
        if self.tx.is_closed() {
            return Vec::new();
        }
        let mut sessions = lock(&self.snapshot).sessions();
        sessions.extend_from_slice(lock(&self.catalog).views());
        sessions
    }
    /// False when nobody can answer.
    pub fn window_drag(&self, event: WindowDragEvent) -> bool {
        self.tx.try_send(Command::WindowDrag(event)).is_ok()
    }
    fn request<T>(&self, make: impl FnOnce(Reply<T>) -> Command) -> ApiResult<T> {
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        self.tx
            .try_send(make(tx))
            .map_err(|_| unavailable("Window sharing is busy or stopped"))?;
        rx.recv_timeout(Duration::from_secs(30))
            .map_err(|_| unavailable("Window sharing timed out"))?
    }
    pub fn display_directions(&self) -> Vec<DisplayDirections> {
        lock(&self.directions).clone()
    }
    /// Keep the original local API for clients asking about just one role.
    pub fn display_peers(&self) -> Vec<DeviceId> {
        lock(&self.directions)
            .iter()
            .filter(|row| row.give == DisplayAvailability::Available)
            .map(|row| row.peer.0)
            .collect()
    }
    /// Opens an empty extended display shown on `peer`.
    pub fn start(&self, _node: &Node, peer: DeviceId) -> ApiResult<WindowSession> {
        if !self.display_peers().contains(&peer) {
            return Err(unsupported());
        }
        // The Windows status query can take seconds. Run it on the local
        // API worker before occupying the session owner or moving a screen.
        #[cfg(windows)]
        request::verify_local_source(_node).map_err(unavailable)?;
        self.request(|reply| Command::Start { peer, reply })
    }
    pub fn answer(&self, id: String, sdp: String) -> ApiResult<()> {
        if !valid_session_id(&id) || !wire::valid_sdp(&sdp) {
            return Err(invalid("Invalid window-share answer"));
        }
        self.request(|reply| Command::Answer { id, sdp, reply })
    }
    /// Reports the viewer's picture area so the source can match its extended display.
    pub fn viewer_size(&self, id: String, size: ViewerSize) -> ApiResult<()> {
        if !valid_session_id(&id) || !size.valid() {
            return Err(invalid("Invalid viewer size"));
        }
        self.tx
            .try_send(Command::ViewerSize { id, size })
            .map_err(|_| unavailable("Window sharing is busy or stopped"))
    }
    pub fn viewer_place(&self, id: String, area: WindowRect, covers: bool) -> ApiResult<()> {
        if !valid_session_id(&id) || !area.valid() {
            return Err(invalid("Invalid viewer position"));
        }
        self.tx
            .try_send(Command::ViewerPlace { id, area, covers })
            .map_err(|_| unavailable("Window sharing is busy or stopped"))
    }
    pub fn surface(&self, mut surface: WindowSurface) -> ApiResult<()> {
        if !valid_session_id(&surface.session_id) {
            return Err(invalid("Invalid viewer session"));
        }
        let session = self
            .sessions()
            .into_iter()
            .find(|s| {
                s.id == surface.session_id && s.direction == WindowDirection::Viewer && s.state == WindowState::Ready
            })
            .ok_or_else(|| state_error("Viewer is not ready"))?;
        if !surface.focused || !surface.visible || !surface.media_ready {
            // Withdrawal is authoritative even when a hidden webview has no layout
            // or its final DOM notification used the preceding frame geometry.
            surface.geometry_revision = session.geometry.revision;
            if !surface.content_rect.valid() {
                surface.content_rect = WindowRect {
                    x: 0.,
                    y: 0.,
                    width: 1.,
                    height: 1.,
                };
            }
        }
        if !surface.valid() {
            return Err(invalid("Invalid viewer bounds"));
        }
        if !session.display && independent_slot(&session.id).is_some() {
            return self.app_surface(&session, surface);
        }
        let _surface_gate = lock(&self.surface_gate);
        let generation = self
            .surface_generation
            .fetch_add(1, std::sync::atomic::Ordering::AcqRel)
            + 1;
        if !surface.focused || !surface.visible || !surface.media_ready {
            if let Some(input) = self.input.upgrade() {
                input.send(InputCommand::WindowShareSurface {
                    peer: session.peer,
                    surface,
                });
            }
            return Ok(());
        }
        let session_id = surface.session_id.clone();
        self.tx.try_send(Command::Surface { surface, generation }).map_err(|_| {
            if let Some(input) = self.input.upgrade() {
                input.send(InputCommand::WindowShareRelease { session_id });
            }
            unavailable("Window sharing is busy or stopped")
        })
    }
    pub fn stop(&self, id: String) -> ApiResult<()> {
        if !valid_session_id(&id) {
            return Err(invalid("Invalid session"));
        }
        if self.app_stop(&id) {
            return Ok(());
        }
        if !lock(&self.snapshot).stop(&id)? {
            return Ok(());
        }
        let _surface_gate = lock(&self.surface_gate);
        self.surface_generation
            .fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        if let Some(input) = self.input.upgrade() {
            input.send(InputCommand::WindowShareRelease { session_id: id.clone() });
        }
        self.wake.notify_one();
        Ok(())
    }
}

// A 1 kHz mouse can outpace serial drag event delivery on macOS. Keep only
// the newest absolute position between posts, without delaying the first move.
const DRAG_INTERVAL: Duration = Duration::from_millis(5);

struct Drag {
    origin: Boot,
    started: Instant,
    posted: Option<Instant>,
    pending: Option<WindowInput>,
    received: u64,
    moves: u64,
    max_gap: Duration,
}

#[derive(Default)]
struct DragPacer(Option<Drag>);

impl DragPacer {
    fn deadline(&self) -> Option<Instant> {
        let drag = self.0.as_ref()?;
        drag.pending.as_ref()?;
        Some(drag.posted? + DRAG_INTERVAL)
    }

    fn flush(&mut self, now: Instant) -> Option<WindowInput> {
        let drag = self.0.as_mut()?;
        let point = drag.pending.take()?;
        if let Some(last) = drag.posted.replace(now) {
            drag.max_gap = drag.max_gap.max(now.duration_since(last));
        }
        drag.moves += 1;
        Some(point)
    }

    /// Called only for authenticated, in-order input in this session and geometry.
    /// Non-motion events are ordering barriers, including the final button up.
    fn push(&mut self, peer: DeviceId, input: WindowInput, now: Instant) -> [Option<WindowInput>; 2] {
        if matches!(input.event, WindowInputEvent::Pointer { .. })
            && let Some(drag) = self.0.as_mut().filter(|d| d.origin == input.origin)
        {
            drag.received += 1;
            drag.pending = Some(input);
            if drag.posted.is_some_and(|last| now.duration_since(last) < DRAG_INTERVAL) {
                return [None, None];
            }
            return [self.flush(now), None];
        }
        let tail = self.flush(now);
        if let WindowInputEvent::Button {
            button: MouseButton::Left,
            pressed,
        } = input.event
            && input.origin.device_id == peer
        {
            self.finish(now);
            if pressed {
                self.0 = Some(Drag {
                    origin: input.origin,
                    started: now,
                    posted: None,
                    pending: None,
                    received: 0,
                    moves: 0,
                    max_gap: Duration::ZERO,
                });
            }
        }
        [tail, Some(input)]
    }

    /// Closing, changing geometry or releasing the input route retires any tail.
    fn finish(&mut self, now: Instant) {
        if let Some(drag) = self.0.take().filter(|drag| drag.moves > 0) {
            tracing::info!(
                received_moves = drag.received,
                moves = drag.moves,
                duration_ms = now.duration_since(drag.started).as_millis() as u64,
                max_move_gap_us = drag.max_gap.as_micros() as u64,
                "extended display drag input"
            );
        }
    }
}

struct Session {
    viewer_initiated: bool,
    view: WindowSession,
    sender: Option<Arc<oink_video::Sender>>,
    /// Source only: the extended display.
    screen: Option<Arc<Mutex<ExtendedScreen>>>,
    /// Source: the latest requested viewer size. Viewer: the last size sent.
    viewer: Option<ViewerSize>,
    /// Viewer only: where the picture is, and whether it covers its monitor.
    picture: Option<(WindowRect, bool)>,
    stand: monitor::Stand,
    /// Source only: the canvas has changed since the extended display was placed.
    place_again: bool,
    resizing: bool,
    preparing: Option<tokio::task::JoinHandle<()>>,
    input_active: bool,
    last_input: u64,
    drag: DragPacer,
    opened: Instant,
    /// Extended display only: the run of a peer that keeps it while the control lane is away.
    bound: Option<Boot>,
    /// Set while the lane is away.
    recovery: Option<Recovery>,
}

impl Session {
    fn new(view: WindowSession, viewer_initiated: bool) -> Self {
        Self {
            viewer_initiated,
            view,
            sender: None,
            screen: None,
            viewer: None,
            picture: None,
            stand: monitor::Stand::default(),
            place_again: false,
            resizing: false,
            preparing: None,
            input_active: false,
            last_input: 0,
            drag: DragPacer::default(),
            opened: Instant::now(),
            bound: None,
            recovery: None,
        }
    }

    /// Viewer only: the monitor that shows the picture, unless the source knows it. A picture
    /// that is on no monitor any more covers none, and the last one stays known.
    fn new_place(&self, monitors: &[DisplayInfo]) -> Option<ViewerPlace> {
        let known = self.view.place.as_ref();
        let (area, covers) = self.picture.filter(|_| {
            self.view.direction == WindowDirection::Viewer
                && !self.pending_offer()
                && matches!(self.view.state, WindowState::Connecting | WindowState::Ready)
        })?;
        let place = match monitor_under(monitors, area) {
            Some(monitor) => ViewerPlace { monitor, covers },
            None => ViewerPlace {
                monitor: known?.monitor.clone(),
                covers: false,
            },
        };
        (known != Some(&place)).then_some(place)
    }

    /// Pace local Windows drags before serialization. An old pointer must
    /// never displace a newer pending one, even while changing displays.
    fn viewer_input(
        &mut self,
        local: DeviceId,
        peer: DeviceId,
        input: WindowInput,
        now: Instant,
    ) -> [Option<WindowInput>; 2] {
        if self.view.direction != WindowDirection::Viewer
            || self.view.state != WindowState::Ready
            || self.view.interrupted
            || self.view.peer != peer
            || self.view.id != input.session_id
            || self.view.geometry.revision != input.geometry_revision
            || self.last_input >= input.sequence
        {
            return [None, None];
        }
        self.last_input = input.sequence;
        let release = matches!(input.event, WindowInputEvent::Release);
        let events = self.drag.push(local, input, now);
        if release {
            self.drag.finish(now);
        }
        events
    }

    /// Source only. A native drag owns the pointer: forget viewer input up to
    /// `sequence` and keep the session. Returns whether the input thread still
    /// holds input for it.
    fn suspend_input(&mut self, sequence: u64, now: Instant) -> bool {
        self.drag.finish(now);
        self.last_input = sequence;
        std::mem::take(&mut self.input_active)
    }

    fn viewer_tail(&mut self, now: Instant) -> Option<WindowInput> {
        if self.view.direction != WindowDirection::Viewer
            || self.view.state != WindowState::Ready
            || self.drag.deadline()? > now
        {
            return None;
        }
        self.drag.flush(now).filter(|input| {
            self.view.id == input.session_id
                && self.view.geometry.revision == input.geometry_revision
                && input.sequence == self.last_input
        })
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        if let Some(task) = self.preparing.take() {
            task.abort();
        }
    }
}
#[derive(Default)]
struct CaptureUpdate {
    geometry: Option<(String, WindowGeometry)>,
    error: Option<(String, String)>,
}
struct Owner {
    node: Node,
    streams: WindowStreams,
    handle: Handle,
    session: Option<Session>,
    apps: independent::Desk,
    retired: VecDeque<String>,
    updates: Arc<Mutex<CaptureUpdate>>,
    update_wake: Arc<tokio::sync::Notify>,
    resize_deadline: Option<tokio::time::Instant>,
}
/// An offer must pass this check before it can replace a pending request or
/// create a viewer. Ignore the conflict only for the exact live session.
fn offer_rejection(
    current: Option<&Session>,
    peer: DeviceId,
    id: &str,
    supported: bool,
    conflict: Option<&'static str>,
) -> Option<Action> {
    let reason = if !supported {
        UNSUPPORTED
    } else if current.is_some_and(|s| s.view.id == id && s.view.peer == peer) {
        return None;
    } else {
        conflict?
    };
    Some(Action::Close {
        id: id.into(),
        reason: Some(reason.into()),
    })
}

impl Owner {
    /// What keeps this computer from sharing one more thing with `peer`, see [`conflict`].
    fn conflict(&self, peer: DeviceId, direction: WindowDirection, display: bool) -> Option<&'static str> {
        let screen = self.session.iter().map(|session| &session.view);
        let shared: Vec<_> = screen.chain(self.apps.views()).collect();
        conflict(&shared, peer, direction, display)
    }

    /// Whether `id` names the extended display. Otherwise it is that of a single window, if anything.
    fn is_display(&self, id: &str) -> bool {
        self.session.as_ref().is_some_and(|s| s.view.id == id)
    }

    /// Independent sessions validate the selected window and its geometry on
    /// admission. Only desktop input needs the display bounds guard.
    fn display_input(&self, action: &Action) -> bool {
        matches!(action, Action::Input { .. }) && self.is_display(action.id())
    }

    async fn post_viewer_input(&mut self, peer: DeviceId, input: WindowInput) {
        if self.streams.send(peer, &Action::Input { input }).is_err() && !self.await_lane() {
            self.close(Some("Window input connection was interrupted".into()), false)
                .await;
        }
    }

    /// The input thread has given up its queue, and with it all that it held for either direction.
    async fn input_overflowed(&mut self) {
        if self.apps.active() {
            self.recover_app_input();
        }
        let Some(session) = self.session.as_mut() else {
            return;
        };
        if session.view.direction == WindowDirection::Viewer {
            self.close(Some("Window input queue overflowed".into()), true).await;
        } else if session.suspend_input(session.last_input, Instant::now()) {
            let session_id = session.view.id.clone();
            self.input(InputCommand::WindowShareRelease { session_id });
        }
    }

    fn publish(&self) {
        let Some(session) = &self.session else {
            return;
        };
        let session = lock(&self.handle.snapshot).publish(&session.view, session.viewer_initiated);
        self.node.emit(ApiEvent::WindowShare { session });
    }
    fn input(&self, command: InputCommand) {
        if let Ok(input) = self.node.input_thread() {
            input.send(command);
        }
    }
    fn send_geometry(&mut self, peer: DeviceId, id: String, geometry: WindowGeometry) -> bool {
        let Some(session) = self.session.as_ref().filter(|s| s.view.id == id && s.view.peer == peer) else {
            return false;
        };
        let negotiated = self.streams.display_key(peer);
        let key = lock(&self.handle.snapshot).outgoing_key(&session.view, negotiated);
        let action = Action::Geometry {
            id,
            geometry,
            source_display_key: key,
        };
        self.streams.send(peer, &action).is_ok()
    }
    async fn close(&mut self, error: Option<String>, notify: bool) {
        let Some(mut session) = self.session.take() else {
            return;
        };
        tracing::info!(
            reason = error.as_deref().unwrap_or("none"),
            notify_peer = notify,
            "extended display session closed"
        );
        lock(&self.handle.snapshot).revoke(&session.view.id);
        session.view.place = None;
        publish_place(&self.node, &session.view);
        session.view.source_display_key = None;
        session.view.interrupted = false;
        session.drag.finish(Instant::now());
        if let Some(task) = session.preparing.take() {
            task.abort();
        }
        self.input(InputCommand::WindowShareRelease {
            session_id: session.view.id.clone(),
        });
        if notify {
            let _ = self.streams.send(
                session.view.peer,
                &Action::Close {
                    id: session.view.id.clone(),
                    reason: error.clone(),
                },
            );
        }
        if let Some(sender) = session.sender.take() {
            sender.close().await;
        }
        if let Some(screen) = session.screen.take() {
            // Restores the window and removes the display; native work blocks.
            let _ = tokio::task::spawn_blocking(move || drop(screen)).await;
        }
        self.resize_deadline = None;
        session.view.state = if error.is_some() {
            WindowState::Failed
        } else {
            WindowState::Closed
        };
        session.view.error = error;
        session.view.offer_sdp = None;
        let closed = lock(&self.handle.snapshot).publish(&session.view, session.viewer_initiated);
        self.node.emit(ApiEvent::WindowShare { session: closed });
        self.retired.push_back(session.view.id.clone());
        if self.retired.len() > 64 {
            self.retired.pop_front();
        }
    }
    async fn begin(&mut self, peer: DeviceId, request_id: Option<String>) -> ApiResult<WindowSession> {
        if request::source_paused(&self.node) {
            return Err(state_error(request::PAUSED));
        }
        if let Some(reason) = self.conflict(peer, WindowDirection::Source, true) {
            return Err(state_error(reason));
        }
        if !self.streams.can_give(peer) {
            return Err(unsupported());
        }
        let media_peer_address = self
            .node
            .links()?
            .links()
            .by_peer(peer)
            .filter(|link| {
                link.path == oink_network::link::LinkPath::Direct && link.state == oink_network::link::LinkState::Ready
            })
            .and_then(|link| link.remote_address)
            .ok_or_else(|| unavailable("Window video requires a direct Meldow connection"))?;
        let viewer_initiated = request_id.is_some();
        // Refuse before the extended display exists. Creating one rearranges
        // the Mac's screens, and its capture could not start anyway. A viewer's
        // request is checked after its grant, in the task below.
        #[cfg(not(windows))]
        if !viewer_initiated {
            let source = self.node.clone();
            tokio::task::spawn_blocking(move || request::verify_local_source(&source))
                .await
                .map_err(|e| unavailable(e.to_string()))?
                .map_err(unavailable)?;
        }
        let id = match request_id {
            Some(id) => id,
            None => session_id()?,
        };
        let view = placeholder(
            peer,
            id.clone(),
            &self.node.device_name(self.node.id()),
            WindowDirection::Source,
        );
        let initial_size = (view.geometry.width, view.geometry.height);
        // A late callback from a retired capture cannot consume or overwrite
        // the next session's geometry or fault.
        self.updates = Default::default();
        let updates = self.updates.clone();
        let wake = self.update_wake.clone();
        let gid = id.clone();
        let on_geometry = Arc::new(move |geometry| {
            lock(&updates).geometry = Some((gid.clone(), geometry));
            wake.notify_one();
        });
        let updates = self.updates.clone();
        let wake = self.update_wake.clone();
        let eid = id.clone();
        let snapshot = self.handle.snapshot.clone();
        let on_error = Arc::new(move |error| {
            lock(&snapshot).revoke(&eid);
            lock(&updates).error = Some((eid.clone(), error));
            wake.notify_one();
        });
        let tx = self.handle.tx.clone();
        let viewer_pointer = self.node.input_thread()?.begin_display_pointer();
        let source = self.node.clone();
        let authorization = viewer_initiated.then(|| self.node.clone());
        let opening_id = id.clone();
        let snapshot = self.handle.snapshot.clone();
        self.session = Some(Session::new(view.clone(), viewer_initiated));
        self.publish();
        let task = tokio::spawn(async move {
            let result = tokio::time::timeout(Duration::from_secs(20), async {
                // Closing this receiver also cancels a delayed blocking
                // preflight when the outer task is aborted or times out.
                let (opening, lifetime) = tokio::sync::oneshot::channel::<()>();
                let initial = authorization.clone();
                let (screen, rect) = tokio::task::spawn_blocking(move || {
                    if let Some(node) = initial.as_ref() {
                        request::verify_remote_source(node, peer)?;
                    }
                    let active = || {
                        if opening.is_closed() || lock(&snapshot).input_blocked(&opening_id) {
                            return Err(request::INTERRUPTED.into());
                        }
                        if request::source_paused(&source) {
                            return Err(request::PAUSED.into());
                        }
                        if viewer_initiated && !source.allows_display_request(peer) {
                            return Err(request::REVOKED.into());
                        }
                        Ok(())
                    };
                    let (screen, rect) = ExtendedScreen::open(&source, peer, DEFAULT_SCREEN_POINTS, false, &active)?;
                    active()?;
                    // Capture only ever starts on the display created here.
                    if !oink_video::capture::is_extended_display(screen.display_id()) {
                        #[cfg(windows)]
                        return Err(crate::display_driver::FAILED.to_owned());
                        #[cfg(not(windows))]
                        return Err("extended_display_not_dedicated: the extended display is mirrored, overlaps another screen or could not be confirmed".to_string());
                    }
                    Ok((screen, rect))
                })
                .await
                .map_err(|e| e.to_string())??;
                drop(lifetime);
                let (width, height) = picture_size(initial_size, rect, None, cfg!(windows));
                let geometry = WindowGeometry {
                    revision: 1,
                    rtp_timestamp: None,
                    rect,
                    width,
                    height,
                };
                let display = screen.display_id();
                let source_display_key = screen.source_display_key();
                let screen = Arc::new(Mutex::new(screen));
                if let Err(error) = verify_screen(&screen).await {
                    let _ = tokio::task::spawn_blocking(move || drop(screen)).await;
                    return Err(error);
                }
                if let Some(node) = authorization
                    && !node.allows_display_request(peer)
                {
                    let _ = tokio::task::spawn_blocking(move || drop(screen)).await;
                    return Err(if request::source_paused(&node) { request::PAUSED } else { request::REVOKED }.into());
                }
                let started =
                    oink_video::Sender::start(display, geometry, media_peer_address, oink_input::owns_cursor_hide, viewer_pointer, on_geometry, on_error).await;
                let sender = match started {
                    Ok(sender) => Arc::new(sender),
                    Err(error) => {
                        let _ = tokio::task::spawn_blocking(move || drop(screen)).await;
                        return Err(error.to_string());
                    }
                };
                let sdp = match sender.offer().await {
                    Ok(sdp) if wire::valid_sdp(&sdp) => sdp,
                    offer => {
                        sender.close().await;
                        let _ = tokio::task::spawn_blocking(move || drop(screen)).await;
                        return Err(offer.map_or_else(
                            |e| e.to_string(),
                            |_| "The video offer exceeds the supported size".into(),
                        ));
                    }
                };
                Ok(Prepared {
                    sender,
                    sdp,
                    screen,
                    geometry,
                    source_display_key,
                })
            })
            .await
            .unwrap_or_else(|_| Err("Extended display preparation timed out".into()));
            if let Err(mpsc::error::SendError(Command::Prepared { result, .. })) = tx
                .send(Command::Prepared {
                    id,
                    result: Box::new(result),
                })
                .await
            {
                Prepared::discard(*result).await;
            }
        });
        self.session.as_mut().expect("published source").preparing = Some(task);
        Ok(view)
    }
    async fn prepared(&mut self, id: String, result: Result<Prepared, String>) {
        if !self
            .session
            .as_ref()
            .is_some_and(|s| s.view.id == id && s.view.direction == WindowDirection::Source && s.preparing.is_some())
        {
            Prepared::discard(result).await;
            return;
        }
        let cancelled = lock(&self.handle.snapshot).stopping(&id);
        if cancelled {
            self.close(None, true).await;
            Prepared::discard(result).await;
            return;
        }
        let Prepared {
            sender,
            sdp,
            screen,
            geometry,
            source_display_key,
        } = match result {
            Ok(value) => value,
            Err(error) => {
                self.close(Some(error), true).await;
                return;
            }
        };
        let latest = lock(&self.updates)
            .geometry
            .as_ref()
            .filter(|(session_id, geometry)| session_id == &id && geometry.valid())
            .map(|(_, geometry)| *geometry);
        let session = self.session.as_mut().expect("validated session");
        // The extended display replaces the placeholder; an RTP-anchored copy of
        // the same revision may already have arrived from the sender.
        session.view.geometry = geometry;
        session.view.source_display_key = source_display_key;
        session.view.source_window.rect = geometry.rect;
        if let Some(geometry) = latest
            && geometry_newer(session.view.geometry, geometry)
        {
            session.view.geometry = geometry;
        }
        session.preparing = None;
        session.sender = Some(sender);
        session.screen = Some(screen);
        if session.viewer.is_some() {
            self.resize_deadline = Some(tokio::time::Instant::now());
        }
        if let Some(error) = self.access_failure() {
            self.close(Some(error.into()), true).await;
            return;
        }
        let session = self.session.as_mut().expect("validated session");
        let peer = session.view.peer;
        let action = Action::Offer {
            id,
            window: session.view.source_window.clone(),
            geometry: session.view.geometry,
            sdp,
        };
        if self.node.link_config().map(|g| g.applied().paused).unwrap_or(true)
            || !self.streams.supported(peer)
            || self.streams.send(peer, &action).is_err()
        {
            self.close(Some("The paired connection is unavailable".into()), false)
                .await;
        }
    }
    async fn command(&mut self, command: Command) {
        match command {
            #[cfg(all(test, debug_assertions))]
            Command::Test(run) => run(self),
            Command::IndependentStart { peer, reply } => {
                let result = self.open_apps(peer).await;
                let opened = result.is_ok();
                if reply.send(result).is_err() && opened {
                    self.close_side(WindowDirection::Source, None, true).await;
                }
            }
            Command::IndependentStopEmpty { id, reply } => {
                let stop = self.may_stop_empty(&id);
                if stop {
                    self.close_side(WindowDirection::Source, None, true).await;
                }
                let _ = reply.send(Ok(stop));
            }
            Command::IndependentSend { peer, id, pid, reply } => {
                let result = self.send_app(peer, id, pid).await;
                let _ = reply.send(result);
            }
            Command::AppVisibility { id, visible, focused } => self.app_visibility(id, visible, focused).await,
            Command::WindowDrag(event) => self.window_drag(event).await,
            Command::ViewerSize { id, size } if self.apps.index(&id).is_some() => self.app_size(id, size).await,
            Command::Answer { id, sdp, reply } if self.apps.index(&id).is_some() => {
                let _ = reply.send(self.answer_app(id, sdp).await);
            }
            Command::RequestDisplay { peer, reply } => {
                let result = self.request_display(peer);
                let started = result.is_ok();
                if reply.send(result).is_err() && started {
                    self.close(None, true).await;
                }
            }
            Command::Start { peer, reply } => {
                let result = self.begin(peer, None).await;
                let started = result.is_ok();
                if reply.send(result).is_err() && started {
                    self.close(None, true).await;
                }
            }
            Command::Prepared { id, result } => self.prepared(id, *result).await,
            Command::ViewerSize { id, size } => {
                // A Mac of the first release rejects viewer sizes; its window keeps its own size.
                let Some(session) = self.session.as_mut().filter(|s| {
                    s.view.id == id
                        && s.view.direction == WindowDirection::Viewer
                        && !s.pending_offer()
                        && s.view.display
                        && matches!(s.view.state, WindowState::Connecting | WindowState::Ready)
                        && s.viewer != Some(size)
                }) else {
                    return;
                };
                let peer = session.view.peer;
                // The interface reports a size once. The source gets it later if the lane is away.
                session.viewer = Some(size);
                let size = size.for_peer(self.streams.display_refresh(peer));
                let _ = self.streams.send(peer, &Action::ViewerSize { id, size });
            }
            Command::ViewerPlace { id, area, covers } => {
                let session = self.session.as_mut().filter(|s| s.view.id == id);
                if let Some(session) = session.or_else(|| self.apps.session(&id)) {
                    session.picture = Some((area, covers));
                    self.tell_places();
                }
            }
            Command::ShowOn { id, monitor, reply } => {
                let _ = reply.send(self.show_on(id, monitor));
            }
            Command::Resized { id, result } => self.resized(id, result).await,
            Command::Answered { id, result } => {
                if !self.session.as_ref().is_some_and(|s| {
                    s.view.id == id
                        && s.view.direction == WindowDirection::Source
                        && s.view.state == WindowState::Connecting
                        && s.sender.is_some()
                }) {
                    return;
                }
                let cancelled = lock(&self.handle.snapshot).stopping(&id);
                if cancelled {
                    self.close(None, true).await;
                    return;
                }
                if let Err(error) = result {
                    self.close(Some(error), true).await;
                    return;
                }
                if let Some(screen) = self.session.as_ref().and_then(|s| s.screen.as_ref())
                    && let Err(error) = verify_screen(screen).await
                {
                    self.close(Some(error), true).await;
                    return;
                }
                if let Some(error) = self.access_failure() {
                    self.close(Some(error.into()), true).await;
                    return;
                }
                let session = self.session.as_mut().expect("validated answer session");
                session.preparing = None;
                session.view.state = WindowState::Ready;
                let peer = session.view.peer;
                session.bound = self.streams.display_resume(peer, true);
                let geometry = session.view.geometry;
                if self.node.link_config().map(|g| g.applied().paused).unwrap_or(true)
                    || !self.send_geometry(peer, id, geometry)
                {
                    self.close(Some("The paired connection is unavailable".into()), false)
                        .await;
                    return;
                }
                self.publish();
            }
            Command::Answer { id, sdp, reply } => {
                if !self.session.as_ref().is_some_and(|s| {
                    s.view.id == id
                        && s.view.direction == WindowDirection::Viewer
                        && !s.pending_offer()
                        && s.view.state == WindowState::Connecting
                }) {
                    let _ = reply.send(Err(state_error("The viewer session is no longer waiting")));
                    return;
                }
                let result = if let Some(session) = self.session.as_mut().filter(|s| {
                    s.view.id == id
                        && s.view.direction == WindowDirection::Viewer
                        && !s.pending_offer()
                        && s.view.state == WindowState::Connecting
                }) {
                    if self
                        .streams
                        .send(session.view.peer, &Action::Answer { id, sdp })
                        .is_ok()
                    {
                        session.view.state = WindowState::Ready;
                        session.bound = self.streams.display_resume(session.view.peer, false);
                        session.view.offer_sdp = None;
                        self.publish();
                        Ok(())
                    } else {
                        Err(unavailable("The paired connection is unavailable"))
                    }
                } else {
                    Err(state_error("The viewer session is no longer waiting"))
                };
                if result.is_err() {
                    self.close(Some("Video negotiation failed".into()), true).await;
                }
                let _ = reply.send(result);
            }
            Command::Surface { surface, generation } => {
                let gate = self.handle.surface_gate.clone();
                let _surface_gate = lock(&gate);
                if generation
                    != self
                        .handle
                        .surface_generation
                        .load(std::sync::atomic::Ordering::Acquire)
                {
                    return;
                }
                if let Some(session) = &self.session
                    && session.view.id == surface.session_id
                    && session.view.direction == WindowDirection::Viewer
                    && session.view.state == WindowState::Ready
                    && !session.view.interrupted
                    && surface.geometry_revision == session.view.geometry.revision
                {
                    self.input(InputCommand::WindowShareSurface {
                        peer: session.view.peer,
                        surface,
                    });
                }
            }
        }
    }
    /// Viewer only: names the monitors that show the pictures to their sources, after a
    /// picture has moved or the monitors have changed.
    fn tell_places(&mut self) {
        let Ok(own) = self.node.link_config().map(|group| group.local_displays()) else {
            return;
        };
        if let Some(session) = self.session.as_mut()
            && let Some(place) = session.new_place(&own.displays)
        {
            // It has opened, or has arrived where the person wants it.
            let there = monitor::bounds(&own.displays, &place.monitor);
            if session.view.place.is_none() || session.view.show_in.map(|wish| wish.area) == there {
                session.view.show_in = None;
                session.stand.begin(&place.monitor);
            }
            session.view.place = Some(place.clone());
            let (peer, id) = (session.view.peer, session.view.id.clone());
            self.publish();
            // A source of an earlier version has no use for it.
            let _ = self.streams.send(peer, &Action::ViewerPlace { id, place });
        }
        self.note_monitor();
        self.tell_app_places(&own.displays);
    }
    /// Source only: the monitor that shows the display may stand elsewhere on the canvas now.
    fn canvas_changed(&mut self) {
        if let Some(session) = self.session.as_mut().filter(|s| s.screen.is_some()) {
            session.place_again = true;
            self.resize_deadline = Some(tokio::time::Instant::now() + RESIZE_SETTLE);
        }
    }
    async fn receive(&mut self, peer: DeviceId, action: Action) {
        if let Action::RequestDisplay { id } = action {
            self.accept_request(peer, id).await;
            return;
        }
        if let Action::Offer {
            id,
            window,
            geometry,
            sdp,
        } = action
        {
            if self.retired.contains(&id) {
                return;
            }
            let conflict = self.conflict(peer, WindowDirection::Viewer, true);
            if let Some(reply) =
                offer_rejection(self.session.as_ref(), peer, &id, self.streams.can_show(peer), conflict)
            {
                let _ = self.streams.send(peer, &reply);
                if self
                    .session
                    .as_ref()
                    .is_some_and(|s| s.pending_offer() && s.view.id == id && s.view.peer == peer)
                {
                    self.close(Some(UNSUPPORTED.into()), false).await;
                }
                return;
            }
            if self
                .session
                .as_ref()
                .is_some_and(|s| s.view.id == id && s.view.peer == peer)
            {
                if self.streams.display_source(peer)
                    && !lock(&self.handle.snapshot).stopping(&id)
                    && let Some(session) = self.session.as_mut()
                    && session.accept_requested_offer(peer, &id, window, geometry, sdp)
                {
                    self.publish();
                }
                return;
            }
            let view = WindowSession {
                id,
                peer,
                source_window: window,
                geometry,
                direction: WindowDirection::Viewer,
                state: WindowState::Connecting,
                offer_sdp: Some(sdp),
                error: None,
                display: true,
                source_display_key: None,
                place: None,
                held: None,
                released: None,
                icon: None,
                minimized: false,
                show_in: self.wanted_monitor(peer),
                interrupted: false,
            };
            self.session = Some(Session::new(view, false));
            self.publish();
            return;
        }
        if let Action::AppResume { id, ticket, reply } = &action
            && (self.is_display(id) || independent_slot(id).is_none())
        {
            self.confirm_display(peer, id, ticket, *reply);
            return;
        }
        if !self.is_display(action.id()) {
            self.app_receive(peer, action).await;
            return;
        }
        if !self
            .session
            .as_ref()
            .is_some_and(|s| s.view.peer == peer && (!s.pending_offer() || matches!(action, Action::Close { .. })))
        {
            return;
        }
        match action {
            Action::ViewerSize { size, .. } => {
                let size = size.for_peer(self.streams.display_refresh(peer));
                if let Some(session) = self
                    .session
                    .as_mut()
                    .filter(|s| s.view.direction == WindowDirection::Source && s.view.display)
                {
                    session.viewer = Some(size);
                    self.resize_deadline = Some(tokio::time::Instant::now() + RESIZE_SETTLE);
                }
            }
            Action::ViewerPlace { place, .. } => {
                if let Some(session) = self.session.as_mut().filter(|s| {
                    s.view.direction == WindowDirection::Source
                        && s.view.display
                        && s.view.place.as_ref() != Some(&place)
                }) {
                    tracing::info!(monitor = %place.monitor, covers = place.covers, "extended display shown on a monitor");
                    session.view.place = Some(place);
                    publish_place(&self.node, &session.view);
                    self.resize_deadline = Some(tokio::time::Instant::now() + RESIZE_SETTLE);
                    self.publish();
                }
            }
            Action::ShowOn { monitor, .. } => {
                if let Err(error) = self.choose_monitor(monitor, false) {
                    tracing::warn!(?error, "extended display stays on its monitor");
                }
            }
            Action::Answer { sdp, .. } => {
                let Some(session) = self.session.as_mut().filter(|s| {
                    s.view.direction == WindowDirection::Source
                        && s.view.state == WindowState::Connecting
                        && s.preparing.is_none()
                }) else {
                    return;
                };
                let Some(sender) = session.sender.clone() else {
                    return;
                };
                let tx = self.handle.tx.clone();
                let id = session.view.id.clone();
                session.preparing = Some(tokio::spawn(async move {
                    let result = tokio::time::timeout(Duration::from_secs(10), sender.answer(sdp))
                        .await
                        .map_err(|_| "Video answer timed out".to_string())
                        .and_then(|r| r.map_err(|e| e.to_string()));
                    let _ = tx.send(Command::Answered { id, result }).await;
                }));
            }
            Action::Close { reason, .. } => self.close(reason, false).await,
            Action::Geometry {
                geometry,
                source_display_key,
                ..
            } => {
                let Some(session) = self
                    .session
                    .as_mut()
                    .filter(|s| s.view.direction == WindowDirection::Viewer)
                else {
                    return;
                };
                let changed = geometry_newer(session.view.geometry, geometry);
                if !changed && session.view.geometry != geometry {
                    return;
                }
                let binding_changed = match accept_viewer_key(&mut session.view, source_display_key) {
                    Ok(changed) => changed,
                    Err(error) => {
                        self.close(Some(error.into()), true).await;
                        return;
                    }
                };
                if changed {
                    session.drag.finish(Instant::now());
                    session.view.geometry = geometry;
                    session.view.source_window.rect = geometry.rect;
                    let id = session.view.id.clone();
                    self.input(InputCommand::WindowShareRelease { session_id: id });
                }
                if changed || binding_changed {
                    self.publish();
                }
            }
            Action::Input { input } => self.receive_input(peer, input).await,
            Action::Offer { .. }
            | Action::RequestDisplay { .. }
            | Action::AppOffer { .. }
            | Action::AppReleased { .. }
            | Action::AppMinimized { .. }
            | Action::AppIcon { .. }
            | Action::AppVisibility { .. }
            | Action::AppResume { .. } => {}
        }
    }
    /// Fits the extended display to the latest viewer size and monitor, if needed.
    fn apply_resize(&mut self) {
        self.resize_deadline = None;
        // Without the lane nobody knows what the viewer can show. It is asked for again later.
        let Some(session) = self.session.as_mut().filter(|s| {
            s.view.direction == WindowDirection::Source
                && !matches!(s.view.state, WindowState::Closed | WindowState::Failed)
                && !s.view.interrupted
        }) else {
            return;
        };
        let (Some(viewer), Some(screen), false) = (session.viewer, session.screen.clone(), session.resizing) else {
            return;
        };
        if session.sender.is_none() {
            return;
        }
        let mode = viewer.display_mode(self.streams.flexible_video(session.view.peer));
        let requested_hz = mode.video_fps(viewer.refresh_hz);
        let monitor = session.view.place.as_ref().map(|place| place.monitor.clone());
        let (same_mode, same_monitor) = {
            let screen = lock(&screen);
            (
                screen.matches(mode, requested_hz),
                screen.monitor() == monitor.as_deref(),
            )
        };
        if same_mode && same_monitor && !session.place_again {
            return;
        }
        // A window may hang on the pointer. Do not move the display from under it.
        if same_mode && button_held(&self.node) {
            self.resize_deadline = Some(tokio::time::Instant::now() + RESIZE_SETTLE);
            return;
        }
        session.place_again = false;
        session.resizing = true;
        let source = self.node.clone();
        let snapshot = self.handle.snapshot.clone();
        let tx = self.handle.tx.clone();
        let id = session.view.id.clone();
        tokio::spawn(async move {
            let resize_id = id.clone();
            let result = tokio::task::spawn_blocking(move || {
                let _observation = lock(&source.inner.profiles.native.observation_gate);
                // A queued blocking worker can outlive a closed session.
                let active = || !lock(&snapshot).input_blocked(&resize_id);
                if !active() {
                    return Err("The extended display session has ended".to_owned());
                }
                let (rect, actual_hz) = lock(&screen).resize(&source, mode, requested_hz, monitor, active)?;
                Ok(Resized {
                    rect,
                    mode,
                    viewer,
                    actual_hz,
                })
            })
            .await
            .unwrap_or_else(|e| Err(e.to_string()));
            let _ = tx.send(Command::Resized { id, result }).await;
        });
    }
    async fn resized(&mut self, id: String, result: Result<Resized, String>) {
        let Some(session) = self
            .session
            .as_mut()
            .filter(|s| s.view.id == id && s.view.direction == WindowDirection::Source)
        else {
            return;
        };
        session.resizing = false;
        let resized = match result {
            Ok(resized) => resized,
            Err(error) if error == screen::IDENTITY_LOST => {
                self.close(Some(error), true).await;
                return;
            }
            Err(error) => {
                // The display keeps its previous size and the stream continues.
                tracing::warn!(%error, "extended display resize failed");
                return;
            }
        };
        let pixels = picture_size(resized.mode.pixels, resized.rect, Some(resized.viewer), cfg!(windows));
        let (width, height) = pixels;
        let target_fps = DisplayMode { pixels, ..resized.mode }
            .video_fps(resized.viewer.refresh_hz)
            .min(resized.actual_hz);
        tracing::info!(
            monitor_hz = resized.viewer.refresh_hz, display_hz = resized.actual_hz, target_fps,
            viewer_width = resized.viewer.width, viewer_height = resized.viewer.height,
            scale = resized.viewer.scale, points = ?resized.mode.points,
            density = resized.mode.density, width, height, "extended display mode"
        );
        let Some(sender) = session.sender.clone() else {
            return;
        };
        // Refresh-only transitions preserve the current input coordinates,
        // cursor revision and RTP anchor, even on an idle desktop.
        if let Some(geometry) = changed_picture(session.view.geometry, resized.rect, (width, height)) {
            if let Err(error) = sender.resize(geometry) {
                self.close(Some(error.to_string()), true).await;
                return;
            }
            session.view.geometry = geometry;
            session.view.source_window.rect = geometry.rect;
            session.drag.finish(Instant::now());
            session.input_active = false;
            self.input(InputCommand::WindowShareRelease { session_id: id });
            self.publish();
        }
        if let Err(error) = sender.set_frame_rate(target_fps) {
            tracing::warn!(%error, target_fps, "extended display frame rate change failed");
        }
        // A newer size or monitor may have arrived while the display was resizing.
        self.resize_deadline = Some(tokio::time::Instant::now());
    }
    /// The OS may rearrange the desktop after the viewer size has settled.
    /// The video is still the same display, but the cursor and all absolute
    /// input need the new desktop origin. Never inject into unverified bounds.
    async fn sync_display_bounds(&mut self) -> bool {
        let Some(session) = self
            .session
            .as_mut()
            .filter(|s| s.view.direction == WindowDirection::Source && s.view.state == WindowState::Ready)
        else {
            return false;
        };
        let Some(sender) = session.sender.as_ref() else {
            return false;
        };
        let current = session.view.geometry;
        let bounds = if session.resizing {
            None
        } else {
            sender.display_bounds()
        };
        if bounds == Some(current.rect) {
            return true;
        }
        if !session.resizing
            && let Some(screen) = session.screen.as_ref()
            && let Err(error) = verify_screen(screen).await
        {
            self.close(Some(error), true).await;
            return false;
        }

        let id = session.view.id.clone();
        let peer = session.view.peer;
        session.drag.finish(Instant::now());
        let active = std::mem::take(&mut session.input_active);
        let next = bounds.and_then(|rect| relocated_geometry(current, rect, session.viewer));
        if let Some(next) = next {
            if let Err(error) = sender.resize(next) {
                self.close(Some(error.to_string()), true).await;
                return false;
            }
            session.view.geometry = next;
            session.view.source_window.rect = next.rect;
        }
        if active {
            self.input(InputCommand::WindowShareRelease { session_id: id.clone() });
        }
        if let Some(geometry) = next {
            tracing::info!(previous = ?current.rect, actual = ?geometry.rect,
                revision = geometry.revision, "extended display bounds synchronized");
            if !self.send_geometry(peer, id, geometry) && !self.await_lane() {
                self.close(Some("The video connection was interrupted".into()), false)
                    .await;
            } else {
                self.publish();
            }
        }
        false
    }

    fn origin_current(&self, peer: DeviceId, origin: Boot) -> bool {
        if origin.device_id == self.node.id() {
            origin == self.node.inner.boot
        } else {
            self.node.links().ok().is_some_and(|links| {
                links.links().links.iter().any(|entry| {
                    entry.peer == peer
                        && entry.peer_boot == origin
                        && entry.state == oink_network::link::LinkState::Ready
                })
            })
        }
    }

    fn flush_drag_due(&mut self) {
        let Some(session) = self.session.as_mut() else { return };
        let Some(due) = session.drag.deadline() else { return };
        let now = Instant::now();
        if now < due {
            return;
        }
        let Some(input) = session.drag.flush(now) else { return };
        let peer = session.view.peer;
        if session.input_active
            && session.last_input == input.sequence
            && session.view.geometry.revision == input.geometry_revision
            && self.origin_current(peer, input.origin)
        {
            let snapshot = lock(&self.handle.snapshot);
            if !snapshot.input_blocked(&input.session_id) {
                self.input(InputCommand::WindowShareInput(input));
            }
        }
    }

    async fn receive_input(&mut self, peer: DeviceId, input: WindowInput) {
        let cancelled = lock(&self.handle.snapshot).stopping(&input.session_id);
        if cancelled {
            self.close(None, true).await;
            return;
        }
        let Some(session) = self
            .session
            .as_ref()
            .filter(|session| input_admitted(&session.view, session.last_input, self.node.id(), peer, &input))
        else {
            return;
        };
        if !self.origin_current(peer, input.origin) {
            return;
        }
        if matches!(input.event, WindowInputEvent::Release) {
            self.input(InputCommand::WindowShareRelease {
                session_id: input.session_id.clone(),
            });
            if let Some(s) = self.session.as_mut() {
                s.drag.finish(Instant::now());
                s.input_active = false;
                s.last_input = input.sequence;
            }
            return;
        }
        let releasing = release_only(&input.event);
        let dnd_active = self.node.input_thread().is_ok_and(|thread| thread.status().dnd_active);
        if drag_blocks_input(dnd_active, &input.event) {
            // A cross-device drag owns the pointer and can cross the viewer on
            // its way. Withdraw viewer input until the drag ends. The extended
            // display stays open.
            let (session_id, sequence) = (input.session_id.clone(), input.sequence);
            if self
                .session
                .as_mut()
                .is_some_and(|session| session.suspend_input(sequence, Instant::now()))
            {
                self.input(InputCommand::WindowShareRelease { session_id });
            }
            return;
        }
        if !session.input_active && releasing {
            self.input(InputCommand::WindowShareRelease {
                session_id: input.session_id.clone(),
            });
            if let Some(session) = self.session.as_mut() {
                session.last_input = input.sequence;
            }
            return;
        }
        // Serialize admission through the synchronous queue pushes. Otherwise
        // withdrawal could enqueue Release before this event reopens the source.
        // No native work or async suspension occurs under the snapshot lock.
        let snapshot = lock(&self.handle.snapshot);
        if snapshot.input_blocked(&input.session_id) {
            return;
        }
        // The extended display behaves like any monitor: macOS focuses whatever
        // the injected pointer clicks, so input needs no window activation.
        if !session.input_active {
            let (session_id, geometry) = (session.view.id.clone(), session.view.geometry);
            self.input(InputCommand::WindowShareSource {
                session_id,
                peer,
                geometry,
            });
        }
        let session = self.session.as_mut().expect("validated input session");
        session.input_active = true;
        session.last_input = input.sequence;
        for event in session.drag.push(peer, input, Instant::now()).into_iter().flatten() {
            self.input(InputCommand::WindowShareInput(event));
        }
    }
    async fn captured(&mut self) {
        if let Some(reason) = self.failure() {
            self.close(Some(reason.into()), true).await;
            return;
        }
        if self
            .session
            .as_ref()
            .is_some_and(|s| lock(&self.handle.snapshot).stopping(&s.view.id))
        {
            self.close(None, true).await;
            return;
        }
        let (geometry, error) = {
            let mut update = lock(&self.updates);
            (update.geometry.take(), update.error.take())
        };
        if let Some((id, error)) = error
            && self.session.as_ref().is_some_and(|s| s.view.id == id)
        {
            self.close(Some(error), true).await;
            return;
        }
        if let Some((id, geometry)) = geometry
            && geometry.valid()
            && let Some(session) = self.session.as_mut().filter(|s| {
                s.view.id == id
                    && s.view.direction == WindowDirection::Source
                    && geometry_newer(s.view.geometry, geometry)
            })
        {
            session.view.geometry = geometry;
            session.drag.finish(Instant::now());
            session.input_active = false;
            if session.preparing.is_some() {
                self.publish();
                return;
            }
            let peer = session.view.peer;
            self.input(InputCommand::WindowShareRelease { session_id: id.clone() });
            if !self.send_geometry(peer, id, geometry) && !self.await_lane() {
                self.close(Some("The video connection was interrupted".into()), false)
                    .await;
            } else {
                self.publish();
            }
        }
    }
}

pub(crate) fn start(
    node: Node,
    mut port: ModulePort,
    local_os: crate::api::Os,
) -> anyhow::Result<(Handle, tokio::task::JoinHandle<()>)> {
    let group = node.link_config()?;
    let input = node.input_thread()?;
    let streams = WindowStreams::new(node.links()?, group.clone(), local_os);
    let wake = streams.wake();
    let (tx, mut commands) = mpsc::channel(64);
    let (out, mut inputs) = mpsc::channel(VIEWER_INPUTS);
    input.send(InputCommand::WindowShareOutput(out));
    let update_wake = Arc::new(tokio::sync::Notify::new());
    let handle = Handle {
        tx,
        snapshot: Default::default(),
        catalog: Default::default(),
        directions: Default::default(),
        input: Arc::downgrade(&input),
        surface_generation: Default::default(),
        surface_gate: Default::default(),
        wake: update_wake.clone(),
    };
    let mut changes = group.subscribe();
    let mut stop = node.stop_receiver();
    let mut owner = Owner {
        node,
        streams,
        handle: handle.clone(),
        session: None,
        apps: Default::default(),
        retired: VecDeque::new(),
        updates: Default::default(),
        update_wake: update_wake.clone(),
        resize_deadline: None,
    };
    let task = tokio::spawn(async move {
        // Drain already-queued reports in bounded batches, never wait to fill one.
        let mut viewer_inputs = Vec::with_capacity(32);
        let mut bounds_check = tokio::time::interval(Duration::from_millis(200));
        bounds_check.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut app_poll = tokio::time::interval(Duration::from_millis(25));
        app_poll.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut timer = tokio::time::interval(Duration::from_secs(1));
        timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            let resize_at = owner.resize_deadline;
            let drag_at = owner
                .session
                .as_ref()
                .and_then(|s| s.drag.deadline())
                .into_iter()
                .chain(owner.apps.drag_at())
                .min();
            let watch_display = owner
                .session
                .as_ref()
                .is_some_and(|s| s.sender.is_some() && s.view.state == WindowState::Ready);
            let mut check_bounds = false;
            tokio::select! {
                _=stop.changed()=>break,
                _=app_poll.tick(),if owner.apps.source_active()=>owner.poll_apps().await,
                _=bounds_check.tick(), if watch_display => check_bounds = true,
                _=tokio::time::sleep_until(drag_at.unwrap_or_else(Instant::now).into()), if drag_at.is_some()=>{},
                _=tokio::time::sleep_until(resize_at.unwrap_or_else(tokio::time::Instant::now)), if resize_at.is_some()=>owner.apply_resize(),
                _=wake.notified()=>{},
                _=update_wake.notified()=>owner.captured().await,
                _=timer.tick()=>{if owner.session.as_ref().is_some_and(|s|s.view.state==WindowState::Connecting&&s.opened.elapsed()>Duration::from_secs(30)){owner.close(Some(request::TIMEOUT.into()),true).await;}owner.note_monitor();},
                command=commands.recv()=>match command{Some(command)=>owner.command(command).await,None=>break},
                count=inputs.recv_many(&mut viewer_inputs,32)=>{
                    if count == 0 {
                        let (tx,rx)=mpsc::channel(VIEWER_INPUTS);
                        inputs=rx;
                        input_thread_output(&owner.node,tx);
                        owner.input_overflowed().await;
                    }
                },
                change=changes.next()=>match change {
                    Some(ConfigChange::Facts{device,capabilities_changed})=>owner.streams.facts_changed(device,capabilities_changed),
                    Some(ConfigChange::State{items})=>if items.contains(&Item::Layout){owner.canvas_changed()},
                    Some(ConfigChange::LocalDisplays)=>owner.monitors_changed(),
                    Some(_)=>{},None=>break,
                },
                event=port.next()=>match event {
                    Some(ModuleEvent::LinkReady{link,peer})=>owner.streams.link_ready(link,peer),
                    Some(ModuleEvent::LinkLost{link,peer,reason})=>owner.streams.link_lost(link,peer,reason),
                    Some(ModuleEvent::Inbound(s))=>owner.streams.inbound(s),
                    Some(ModuleEvent::InboundLow(op))=>owner.streams.inbound_low(*op),
                    Some(ModuleEvent::StreamClosed{stream,reason})=>owner.streams.stream_closed(stream,reason),
                    Some(_)=>{},None=>break,
                }
            }
            let state = group.applied();
            let paused = state.paused || state.emergency;
            // A source pause is a deliberate shutdown. Signal the reason before
            // suspending the W0 lane, while the peer can still receive Close.
            if let Some(error) = owner.failure() {
                owner.close(Some(error.into()), true).await;
            }
            if paused {
                owner.close_apps(None, true).await;
                owner.streams.pause_changed(true);
                owner.close(None, false).await;
            } else {
                owner.streams.pause_changed(false);
            }
            *lock(&owner.handle.directions) = owner.streams.display_directions();
            lock(&owner.handle.catalog).peers = owner.streams.independent_peers();
            for (peer, wanted) in owner.streams.take_closed() {
                if owner.apps.peer() == Some(peer) {
                    tracing::warn!("independent control stream closed");
                    owner.interrupted_control().await;
                }
                let display = owner.session.as_ref().is_some_and(|s| s.view.peer == peer);
                if display && (wanted || !owner.await_lane()) {
                    owner.close(Some(request::INTERRUPTED.into()), false).await;
                }
            }
            owner.check_apps().await;
            owner.check_display().await;
            let actions = owner.streams.poll();
            // Input and a pending drag tail must not outrun the periodic
            // check. The native query reads a snapshot, never waits on AppKit.
            let check_bounds = check_bounds
                || (watch_display && drag_at.is_some())
                || actions.iter().any(|(_, action)| owner.display_input(action));
            let input_ready = !check_bounds || owner.sync_display_bounds().await;
            let mut actions = actions.into_iter().peekable();
            while let Some((peer, mut action)) = actions.next() {
                // Drain an existing backlog before the next AX hit test. Never
                // wait for a batch or replay a previously accepted wheel delta.
                if owner.apps.source_active()
                    && let Action::Input { input } = &mut action
                    && owner.apps.new_input(input)
                {
                    for _ in 1..32 {
                        let Some((next_peer, Action::Input { input: next })) = actions.peek() else {
                            break;
                        };
                        if peer != *next_peer || !merge_app_motion(input, next) {
                            break;
                        }
                        actions.next();
                    }
                }
                if input_ready || !owner.display_input(&action) {
                    owner.receive(peer, action).await;
                }
            }
            // Retire old geometry before posting the batch. Flush the final
            // position even when the user holds still with the button down.
            if owner.apps.active() {
                coalesce_app_motion(&mut viewer_inputs);
            }
            for (peer, input) in viewer_inputs.drain(..) {
                let Some(session) = owner.session.as_mut().filter(|s| s.view.id == input.session_id) else {
                    owner.app_output(peer, input).await;
                    continue;
                };
                let events = session.viewer_input(owner.node.id(), peer, input, Instant::now());
                for event in events.into_iter().flatten() {
                    owner.post_viewer_input(peer, event).await;
                    if owner.session.is_none() {
                        break;
                    }
                }
            }
            if inputs.is_empty() && owner.apps.active() {
                owner.app_tails().await;
            }
            if inputs.is_empty()
                && let Some(session) = owner.session.as_mut()
                && let Some(input) = session.viewer_tail(Instant::now())
            {
                let peer = session.view.peer;
                owner.post_viewer_input(peer, input).await;
            }
            if watch_display && input_ready {
                owner.flush_drag_due();
            }
        }
        owner.close_apps(None, true).await;
        owner.close(None, true).await;
        lock(&owner.handle.catalog).peers.clear();
        lock(&owner.handle.directions).clear();
    });
    Ok((handle, task))
}

/// Only adjacent, compatible events from the same lease may be combined.
fn coalesce_app_motion(inputs: &mut Vec<(DeviceId, WindowInput)>) {
    inputs.dedup_by(|(peer, newer), (old_peer, older)| peer == old_peer && merge_app_motion(older, newer));
}

fn merge_app_motion(older: &mut WindowInput, newer: &WindowInput) -> bool {
    use WindowInputEvent::{Pointer, Scroll};
    use oink_foundation::input::ScrollPhase;
    if newer.session_id != older.session_id
        || newer.origin != older.origin
        || newer.geometry_revision != older.geometry_revision
        || newer.sequence <= older.sequence
        || !newer.valid()
        || !older.valid()
    {
        return false;
    }
    let sum = |a: f64, b: f64| {
        // Preserve axis changes, direction reversals and wire limits.
        let value = a + b;
        ((a == 0.) == (b == 0.) && a * b >= 0. && value.abs() <= 1_000_000.).then_some(value)
    };
    match (&mut older.event, &newer.event) {
        (Pointer { .. }, Pointer { .. }) => older.event = newer.event.clone(),
        (
            Scroll {
                source,
                unit,
                phase,
                dx,
                dy,
                wheel_steps,
            },
            Scroll {
                source: s,
                unit: u,
                phase: p,
                dx: x,
                dy: y,
                wheel_steps: steps,
            },
        ) if source == s
            && unit == u
            && phase == p
            && matches!(p, ScrollPhase::None | ScrollPhase::Changed | ScrollPhase::Momentum) =>
        {
            let (Some(ax), Some(ay)) = (sum(*dx, *x), sum(*dy, *y)) else {
                return false;
            };
            let merged = match (*wheel_steps, *steps) {
                (None, None) => None,
                (Some(a), Some(b)) => {
                    let (Some(wx), Some(wy)) = (sum(a.x, b.x), sum(a.y, b.y)) else {
                        return false;
                    };
                    Some(oink_foundation::Point::new(wx, wy))
                }
                _ => return false,
            };
            *dx = ax;
            *dy = ay;
            *wheel_steps = merged;
        }
        _ => return false,
    }
    older.sequence = newer.sequence;
    true
}

fn input_thread_output(node: &Node, tx: mpsc::Sender<(DeviceId, WindowInput)>) {
    if let Ok(input) = node.input_thread() {
        input.send(InputCommand::WindowShareOutput(tx));
    }
}

fn input_admitted(
    session: &WindowSession,
    last_sequence: u64,
    local: DeviceId,
    peer: DeviceId,
    input: &WindowInput,
) -> bool {
    session.direction == WindowDirection::Source
        && session.state == WindowState::Ready
        && !session.interrupted
        && session.geometry.rtp_timestamp.is_some()
        && session.peer == peer
        && session.id == input.session_id
        && session.geometry.revision == input.geometry_revision
        && input.sequence > last_sequence
        && (input.origin.device_id == peer || input.origin.device_id == local)
        && input.valid()
}

/// A display that only moved has the same picture. The check of its bounds follows the move,
/// see [`relocated_geometry`].
fn changed_picture(current: WindowGeometry, rect: WindowRect, (width, height): (u32, u32)) -> Option<WindowGeometry> {
    if (current.rect.width, current.rect.height) == (rect.width, rect.height)
        && (current.width, current.height) == (width, height)
    {
        return None;
    }
    Some(WindowGeometry {
        revision: current.revision + 1,
        rtp_timestamp: None,
        rect,
        width,
        height,
    })
}

/// Windows reports physical pixels from its finite mode table. A smaller
/// viewer gets those exact pixels reduced to fit it, including after an
/// external mode reset. A larger viewer gets them as they are and enlarges
/// them itself: enlarging before the encoder costs encoding time and
/// bitrate and makes the viewer scale the picture a second time.
/// On macOS the captured point size and Retina density stay independent.
fn picture_size(requested: (u32, u32), rect: WindowRect, viewer: Option<ViewerSize>, physical: bool) -> (u32, u32) {
    if !physical {
        return requested;
    }
    let pixels = (rect.width as u32, rect.height as u32);
    let within = viewer.map(|viewer| ViewerSize {
        width: viewer.width.min(pixels.0),
        height: viewer.height.min(pixels.1),
        ..viewer
    });
    encode_size(pixels, within)
}

/// A new place waits for the next picture too, which the sender makes at once. The anchor from
/// before can be hours old. After half a turn of the clock it would look like one still to come.
fn relocated_geometry(current: WindowGeometry, rect: WindowRect, viewer: Option<ViewerSize>) -> Option<WindowGeometry> {
    if !rect.valid() || current.rect == rect {
        return None;
    }
    let translation = current.rect.width == rect.width && current.rect.height == rect.height;
    let (width, height) = picture_size(
        (current.width, current.height),
        rect,
        viewer,
        cfg!(windows) && !translation,
    );
    Some(WindowGeometry {
        revision: current.revision + 1,
        rect,
        rtp_timestamp: None,
        width,
        height,
    })
}

fn geometry_newer(current: WindowGeometry, incoming: WindowGeometry) -> bool {
    incoming.valid()
        && (incoming.revision > current.revision
            || (incoming.revision == current.revision
                && current.rtp_timestamp.is_none()
                && incoming.rtp_timestamp.is_some()))
}

fn release_only(event: &WindowInputEvent) -> bool {
    use oink_foundation::input::ScrollPhase;
    match event {
        WindowInputEvent::Key { pressed: false, .. }
        | WindowInputEvent::ResolvedKey { pressed: false, .. }
        | WindowInputEvent::Button { pressed: false, .. }
        | WindowInputEvent::Release => true,
        WindowInputEvent::Scroll { phase, .. } => matches!(
            phase,
            ScrollPhase::Ended | ScrollPhase::Cancelled | ScrollPhase::MomentumEnded
        ),
        WindowInputEvent::Gesture { gesture, .. } => gesture.phase().is_some_and(|phase| phase.is_end()),
        _ => false,
    }
}

fn drag_blocks_input(dnd_active: bool, event: &WindowInputEvent) -> bool {
    dnd_active && !release_only(event)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn an_unsupported_offer_closes_only_the_proposed_session_before_creating_a_viewer() {
        let (view, _) = fixture();
        let peer = view.peer;
        let id = view.id.clone();
        let rejected = Action::Close {
            id: id.clone(),
            reason: Some(UNSUPPORTED.into()),
        };
        assert_eq!(offer_rejection(None, peer, &id, false, None), Some(rejected.clone()));
        let (current, busy) = (Session::new(view, false), Some(request::BUSY));
        assert_eq!(offer_rejection(Some(&current), peer, &id, false, busy), Some(rejected));
        assert_eq!(offer_rejection(Some(&current), peer, &id, true, busy), None);
        assert_eq!(offer_rejection(None, peer, &id, true, None), None);
        let other = "b".repeat(32);
        assert_eq!(
            offer_rejection(Some(&current), peer, &other, true, busy),
            Some(Action::Close {
                id: other,
                reason: Some(request::BUSY.into())
            })
        );
    }

    #[test]
    fn a_computer_gives_its_screen_or_windows_and_shows_those_of_the_same_peer_meanwhile() {
        use super::independent::{GIVES_SCREEN, GIVES_WINDOWS, OTHER_PEER};
        use WindowDirection::{Source, Viewer};
        let (busy, screen, windows) = (Some(request::BUSY), Some(GIVES_SCREEN), Some(GIVES_WINDOWS));
        let peer = DeviceId([4; 32]);
        let shared = |peer, (direction, display)| WindowSession {
            display,
            ..placeholder(peer, "a".repeat(32), "Sample", direction)
        };
        let uses = [(Source, true), (Viewer, true), (Source, false), (Viewer, false)];
        let [gives_screen, shows_screen, gives_windows, shows_windows] = uses.map(|new| shared(peer, new));
        let [.., third_screen, _, third_windows] = uses.map(|new| shared(DeviceId([5; 32]), new));
        for (now, expected) in [
            (vec![], [None; 4]),
            (vec![&gives_screen], [busy, busy, screen, None]),
            (vec![&shows_screen], [busy, busy, None, screen]),
            (vec![&gives_windows], [windows, None, None, None]),
            (vec![&shows_windows], [None, windows, None, None]),
            (vec![&gives_windows, &shows_windows], [windows, windows, None, None]),
            (vec![&gives_screen, &shows_windows], [busy, busy, screen, None]),
            (vec![&shows_screen, &gives_windows], [busy, busy, None, screen]),
            (vec![&third_windows], [Some(OTHER_PEER); 4]),
            (vec![&third_screen], [busy, busy, Some(OTHER_PEER), Some(OTHER_PEER)]),
        ] {
            let reasons = uses.map(|(direction, display)| conflict(&now, peer, direction, display));
            assert_eq!(reasons, expected, "{now:?}");
        }
    }

    pub(super) fn monitor(key: &str, x: f64) -> DisplayInfo {
        DisplayInfo {
            key: key.into(),
            name: key.into(),
            bounds: oink_foundation::Rect::new(x, 0., 1000., 1000.),
            pixel_width: 1000,
            pixel_height: 1000,
            reference_extent: None,
            rotation_deg: 0,
            is_primary: x == 0.,
            is_builtin: false,
            is_virtual: false,
        }
    }

    #[test]
    fn a_picture_that_stays_gets_another_monitor_when_the_monitors_change() {
        let place = |monitor: &str, covers| ViewerPlace {
            monitor: monitor.into(),
            covers,
        };
        let (mut view, _) = fixture();
        view.direction = WindowDirection::Viewer;
        let mut session = Session::new(view, false);
        let monitors = [monitor("main", 0.), monitor("left", -1000.)];
        assert_eq!(session.new_place(&monitors), None);
        let area = WindowRect {
            x: -1000.,
            y: 0.,
            width: 1000.,
            height: 1000.,
        };
        session.picture = Some((area, true));
        assert_eq!(session.new_place(&monitors), Some(place("left", true)));
        session.view.place = session.new_place(&monitors);
        assert_eq!(session.new_place(&monitors), None);
        assert_eq!(
            session.new_place(&[monitor("main", 0.), monitor("other", -1000.)]),
            Some(place("other", true))
        );
        assert_eq!(session.new_place(&monitors[..1]), Some(place("left", false)));
        session.view.direction = WindowDirection::Source;
        assert_eq!(session.new_place(&monitors[..1]), None);
    }

    fn fixture() -> (WindowSession, WindowInput) {
        let id = "0123456789abcdef0123456789abcdef".to_string();
        let rect = WindowRect {
            x: 100.,
            y: 50.,
            width: 640.,
            height: 480.,
        };
        let session = WindowSession {
            id: id.clone(),
            peer: DeviceId([2; 32]),
            source_window: WindowInfo {
                id: 42,
                pid: 7,
                app_name: "Notes".into(),
                title: "Note".into(),
                rect,
            },
            geometry: WindowGeometry {
                revision: 2,
                rtp_timestamp: Some(3000),
                rect,
                width: 640,
                height: 480,
            },
            direction: WindowDirection::Source,
            state: WindowState::Ready,
            offer_sdp: None,
            error: None,
            display: true,
            source_display_key: None,
            place: None,
            held: None,
            released: None,
            icon: None,
            minimized: false,
            show_in: None,
            interrupted: false,
        };
        let input = WindowInput {
            session_id: id,
            sequence: 3,
            origin: Boot {
                device_id: DeviceId([2; 32]),
                nonce: [1; 16],
            },
            geometry_revision: 2,
            event: WindowInputEvent::Pointer { u: 0.2, v: 0.3 },
        };
        (session, input)
    }

    fn drag_input(sequence: u64, event: WindowInputEvent) -> WindowInput {
        WindowInput {
            sequence,
            event,
            ..fixture().1
        }
    }

    fn drag_point(sequence: u64) -> WindowInput {
        drag_input(sequence, WindowInputEvent::Pointer { u: 0.5, v: 0.3 })
    }

    fn left(sequence: u64, pressed: bool) -> WindowInput {
        drag_input(
            sequence,
            WindowInputEvent::Button {
                button: MouseButton::Left,
                pressed,
            },
        )
    }

    #[test]
    fn adjacent_app_motion_keeps_the_latest_sample_and_all_buttons_and_revisions() {
        let peer = DeviceId([2; 32]);
        let mut latest = drag_point(7);
        latest.geometry_revision += 1;
        let mut other = drag_point(9);
        other.session_id = "a".repeat(32);
        let mut batch = vec![
            drag_point(1),
            drag_point(2),
            left(3, true),
            drag_point(4),
            drag_point(5),
            drag_point(6),
            latest,
            drag_point(8),
            other,
            left(10, false),
        ]
        .into_iter()
        .map(|input| (peer, input))
        .collect();
        coalesce_app_motion(&mut batch);
        assert_eq!(
            batch.iter().map(|(_, input)| input.sequence).collect::<Vec<_>>(),
            [2, 3, 6, 7, 8, 9, 10]
        );
    }

    #[test]
    fn app_wheel_deltas_add_but_phases_reversals_and_native_steps_stay_distinct() {
        use ScrollPhase::{Began, Changed, Ended, Momentum};
        use oink_foundation::{
            Point,
            input::{ScrollPhase, SourceKind},
        };
        let wheel = |n, dy, phase, steps: Option<f64>| {
            drag_input(
                n,
                WindowInputEvent::Scroll {
                    source: SourceKind::Mouse,
                    dx: 0.,
                    dy,
                    unit: WindowScrollAmount::Lines,
                    phase,
                    wheel_steps: steps.map(|y| Point::new(0., y)),
                },
            )
        };
        let mut events = vec![
            wheel(1, 1., Began, None),
            wheel(2, 1., Changed, None),
            wheel(3, 2., Changed, None),
            wheel(4, -1., Changed, None),
            wheel(5, 0., Ended, None),
            wheel(6, 3., Momentum, None),
            wheel(7, 0.75, ScrollPhase::None, Some(0.25)),
            wheel(8, 1.5, ScrollPhase::None, Some(0.5)),
            wheel(9, 3., ScrollPhase::None, None),
            wheel(10, 1_000_000., ScrollPhase::None, None),
        ]
        .into_iter()
        .map(|input| (DeviceId([2; 32]), input))
        .collect();
        coalesce_app_motion(&mut events);
        assert_eq!(
            events.iter().map(|e| e.1.sequence).collect::<Vec<_>>(),
            [1, 3, 4, 5, 6, 8, 9, 10]
        );
        assert_eq!(events[1].1, wheel(3, 3., Changed, None));
        assert_eq!(events[5].1, wheel(8, 2.25, ScrollPhase::None, Some(0.75)));
        let mut burst = (1..=32)
            .map(|n| (DeviceId([1; 32]), wheel(n, 0.5, Changed, None)))
            .collect();
        coalesce_app_motion(&mut burst);
        assert_eq!(burst.len(), 1);
        assert_eq!(burst[0].1, wheel(32, 16., Changed, None));
    }

    fn viewer_session() -> Session {
        let mut view = fixture().0;
        view.direction = WindowDirection::Viewer;
        view.peer = DeviceId([7; 32]);
        Session::new(view, false)
    }

    const DISPLAY_KEY: &str = "12345678-90AB-CDEF-0123-456789ABCDEF";

    #[test]
    fn binding_visible_only_when_ready_and_revoked_synchronously_on_stop_or_fault() {
        let mut snapshot = Snapshot::default();
        let mut source = fixture().0;
        let legacy = serde_json::to_value(&source).unwrap();
        assert!(legacy.get("source_display_key").is_none());
        assert_eq!(serde_json::from_value::<WindowSession>(legacy).unwrap(), source);
        source.source_display_key = Some(DISPLAY_KEY.into());
        source.state = WindowState::Connecting;
        assert_eq!(snapshot.publish(&source, false).source_display_key, None);
        assert_eq!(snapshot.outgoing_key(&source, true), None);
        source.state = WindowState::Ready;
        assert_eq!(snapshot.publish(&source, false), source);
        assert_eq!(snapshot.outgoing_key(&source, false), None);
        assert_eq!(snapshot.outgoing_key(&source, true).as_deref(), Some(DISPLAY_KEY));
        let old = source.id.clone();
        assert!(snapshot.stop(&old).unwrap());
        assert_eq!(snapshot.sessions()[0].source_display_key, None);
        assert_eq!(snapshot.publish(&source, false).source_display_key, None);
        assert_eq!(snapshot.outgoing_key(&source, true), None);
        assert!(!snapshot.stop(&old).unwrap());
        source.id = "a".repeat(32);
        assert_eq!(snapshot.publish(&source, false), source);
        snapshot.revoke(&old);
        assert!(snapshot.stop(&old).is_err());
        assert_eq!(snapshot.sessions(), vec![source.clone()]);
        snapshot.revoke(&source.id);
        assert_eq!(snapshot.publish(&source, false).source_display_key, None);
        for state in [WindowState::Closed, WindowState::Failed] {
            source.state = state;
            assert_eq!(Snapshot::default().publish(&source, false).source_display_key, None);
        }
    }

    #[test]
    fn viewer_binds_only_its_source_after_answer_and_never_retargets_or_echoes_the_key() {
        let mut viewer = viewer_session().view.clone();
        let geometry = viewer.geometry;
        viewer.state = WindowState::Connecting;
        assert!(!accept_viewer_key(&mut viewer, Some(DISPLAY_KEY.into())).unwrap());
        viewer.state = WindowState::Ready;
        assert!(accept_viewer_key(&mut viewer, Some(DISPLAY_KEY.into())).unwrap());
        assert_eq!(viewer.geometry, geometry);
        assert!(!accept_viewer_key(&mut viewer, Some(DISPLAY_KEY.into())).unwrap());
        assert!(accept_viewer_key(&mut viewer, Some("11111111-1111-1111-1111-111111111111".into())).is_err());
        let mut snapshot = Snapshot::default();
        assert_eq!(snapshot.publish(&viewer, true), viewer);
        assert_eq!(snapshot.outgoing_key(&viewer, true), None);
        let mut source = fixture().0;
        assert!(!accept_viewer_key(&mut source, Some(DISPLAY_KEY.into())).unwrap());
        assert_eq!(source.source_display_key, None);
    }

    #[test]
    fn viewer_paces_a_kilohertz_mouse_before_sending_and_preserves_both_edges() {
        let mut viewer = viewer_session();
        let local = fixture().1.origin.device_id;
        let peer = viewer.view.peer;
        let at = Instant::now();
        let mut wire = Vec::new();
        let mut push = |input, ms| {
            let sent = viewer.viewer_input(local, peer, input, at + Duration::from_millis(ms));
            wire.extend(sent.into_iter().flatten().map(|item| item.sequence));
        };
        push(left(1, true), 0);
        for ms in 1..=1000 {
            push(drag_point(ms + 1), ms);
        }
        push(left(1002, false), 1000);
        assert_eq!(wire.len(), 203);
        assert_eq!(wire[..3], [1, 2, 7]);
        assert_eq!(wire[201..], [1001, 1002]);
        assert!(wire.windows(2).all(|pair| pair[0] < pair[1]));
        assert!(viewer.drag.deadline().is_none());
    }

    #[test]
    fn viewer_does_not_mix_pending_positions_across_sources_or_revisions() {
        let mut viewer = viewer_session();
        let local = fixture().1.origin.device_id;
        let peer = viewer.view.peer;
        let at = Instant::now();
        viewer.viewer_input(local, peer, left(1, true), at);
        viewer.viewer_input(local, peer, drag_point(2), at);
        viewer.viewer_input(local, peer, drag_point(3), at);
        let mut other_session = drag_point(4);
        other_session.session_id = "a".repeat(32);
        let mut old = drag_point(4);
        old.geometry_revision -= 1;
        for (target, input) in [
            (local, drag_point(4)),
            (peer, other_session),
            (peer, old),
            (peer, drag_point(2)),
        ] {
            assert_eq!(viewer.viewer_input(local, target, input, at), [None, None]);
        }
        assert!(viewer.viewer_tail(at).is_none());
        assert_eq!(viewer.viewer_tail(at + DRAG_INTERVAL), Some(drag_point(3)));
        let later = at + DRAG_INTERVAL;
        viewer.viewer_input(local, peer, drag_point(4), later);
        let mut returned = drag_point(5);
        returned.origin.device_id = peer;
        assert_eq!(
            viewer.viewer_input(local, peer, returned.clone(), later),
            [Some(drag_point(4)), Some(returned)]
        );
        viewer.viewer_input(local, peer, drag_point(6), later);
        viewer.view.geometry.revision += 1;
        assert!(viewer.viewer_tail(later + DRAG_INTERVAL).is_none());
    }

    #[test]
    fn input_stays_where_it_is_while_the_lane_is_away() {
        let (mut source, input) = fixture();
        let mut viewer = viewer_session();
        let (local, peer) = (DeviceId([1; 32]), viewer.view.peer);
        for away in [true, false] {
            source.interrupted = away;
            viewer.view.interrupted = away;
            let posted = viewer.viewer_input(local, peer, drag_point(3), Instant::now());
            assert_eq!(posted, [None, (!away).then(|| drag_point(3))]);
            assert_eq!(input_admitted(&source, 2, local, source.peer, &input), !away);
        }
    }

    #[test]
    fn viewer_blur_releases_the_drag_and_stops_throttling_hover() {
        let mut viewer = viewer_session();
        let local = fixture().1.origin.device_id;
        let peer = viewer.view.peer;
        let at = Instant::now();
        viewer.viewer_input(local, peer, left(1, true), at);
        viewer.viewer_input(local, peer, drag_point(2), at);
        viewer.viewer_input(local, peer, drag_point(3), at);
        let release = drag_input(4, WindowInputEvent::Release);
        assert_eq!(
            viewer.viewer_input(local, peer, release.clone(), at),
            [Some(drag_point(3)), Some(release)]
        );
        for seq in 5..10 {
            assert_eq!(
                viewer.viewer_input(local, peer, drag_point(seq), at),
                [None, Some(drag_point(seq))]
            );
        }
        assert!(viewer.viewer_tail(at + DRAG_INTERVAL).is_none());
    }

    #[test]
    fn drag_paces_across_reads_and_flushes_the_latest_idle_tail() {
        let peer = fixture().0.peer;
        let mut drag = DragPacer::default();
        let at = Instant::now();
        let ms = |n| at + Duration::from_millis(n);
        assert_eq!(drag.push(peer, left(1, true), at), [None, Some(left(1, true))]);
        assert_eq!(drag.push(peer, drag_point(2), ms(1)), [Some(drag_point(2)), None]);
        for n in 2..6 {
            assert_eq!(drag.push(peer, drag_point(n + 1), ms(n)), [None, None]);
            assert_eq!(drag.deadline(), Some(ms(6)));
        }
        assert_eq!(drag.push(peer, drag_point(7), ms(6)), [Some(drag_point(7)), None]);
        assert_eq!(drag.deadline(), None);
        drag.push(peer, drag_point(8), ms(7));
        drag.push(peer, drag_point(9), ms(8));
        assert_eq!(drag.deadline(), Some(ms(11)));
        assert_eq!(drag.flush(ms(11)), Some(drag_point(9)));
        assert_eq!(drag.deadline(), None);
        let sample = drag.0.as_ref().unwrap();
        assert_eq!((sample.received, sample.moves, sample.max_gap), (8, 3, DRAG_INTERVAL));
    }

    #[test]
    fn drag_orders_tail_before_key_and_button_and_forgets_old_geometry() {
        let peer = fixture().0.peer;
        let mut drag = DragPacer::default();
        let at = Instant::now();
        let key = drag_input(
            4,
            WindowInputEvent::Key {
                code: oink_foundation::input::KeyCode::LEFT_CTRL,
                pressed: true,
            },
        );
        drag.push(peer, left(1, true), at);
        drag.push(peer, drag_point(2), at);
        drag.push(peer, drag_point(3), at);
        assert_eq!(drag.push(peer, key.clone(), at), [Some(drag_point(3)), Some(key)]);
        drag.push(peer, drag_point(5), at);
        assert_eq!(
            drag.push(peer, left(6, false), at),
            [Some(drag_point(5)), Some(left(6, false))]
        );
        assert_eq!(drag.push(peer, drag_point(7), at), [None, Some(drag_point(7))]);
        drag.push(peer, left(8, true), at);
        drag.push(peer, drag_point(9), at);
        drag.push(peer, drag_point(10), at);
        drag.finish(at);
        assert_eq!(drag.deadline(), None);
        assert_eq!(drag.flush(at + DRAG_INTERVAL), None);
    }

    #[test]
    fn ordinary_motion_and_returned_mac_drags_are_never_paced() {
        let mut drag = DragPacer::default();
        let now = Instant::now();
        let peer = fixture().0.peer;
        for seq in 1..5 {
            assert_eq!(drag.push(peer, drag_point(seq), now), [None, Some(drag_point(seq))]);
        }
        let other = DeviceId([3; 32]);
        drag.push(other, left(5, true), now);
        for seq in 6..9 {
            assert_eq!(drag.push(other, drag_point(seq), now), [None, Some(drag_point(seq))]);
        }
        assert_eq!(drag.deadline(), None);
    }

    #[test]
    fn rate_only_switches_keep_the_picture_anchor_and_input_revision() {
        let (view, input) = fixture();
        let g = view.geometry;
        assert!(g.rtp_timestamp.is_some());
        assert!(changed_picture(g, g.rect, (g.width, g.height)).is_none());
        let moved = WindowRect {
            x: g.rect.x - 900.,
            ..g.rect
        };
        assert!(changed_picture(g, moved, (g.width, g.height)).is_none());
        assert!(input_admitted(&view, 0, DeviceId([1; 32]), view.peer, &input));
        let next = changed_picture(g, g.rect, (g.width * 2, g.height * 2)).unwrap();
        assert_eq!(next.revision, g.revision + 1);
        assert_eq!(next.rtp_timestamp, None);
    }

    #[test]
    fn rearranging_a_live_display_retires_the_old_input_until_its_next_picture() {
        let (mut view, mut input) = fixture();
        let local = DeviceId([1; 32]);
        let rect = WindowRect {
            x: 1470.,
            y: 956.,
            width: 2560.,
            height: 1440.,
        };
        view.geometry = WindowGeometry {
            rect,
            width: 2560,
            height: 1440,
            ..view.geometry
        };
        assert!(input_admitted(&view, 0, local, view.peer, &input));
        for (x, y) in [(0., 956.), (-2560., -80.), (0., -1440.)] {
            let moved = relocated_geometry(view.geometry, WindowRect { x, y, ..rect }, None).unwrap();
            assert_eq!(moved.rtp_timestamp, None);
            assert_eq!((moved.width, moved.height), (2560, 1440));
            assert!(geometry_newer(view.geometry, moved));
            assert!(!geometry_newer(moved, view.geometry));
            view.geometry = moved;
            input.geometry_revision = moved.revision;
            assert!(!input_admitted(&view, 0, local, view.peer, &input));
            view.geometry.rtp_timestamp = Some(6000);
            assert!(geometry_newer(moved, view.geometry));
            assert!(input_admitted(&view, 0, local, view.peer, &input));
            input.geometry_revision -= 1;
            assert!(!input_admitted(&view, 0, local, view.peer, &input));
            assert_eq!(relocated_geometry(moved, moved.rect, None), None);
        }
        assert!(relocated_geometry(view.geometry, WindowRect { x: f64::NAN, ..rect }, None).is_none());
        let resized = relocated_geometry(
            view.geometry,
            WindowRect {
                width: 1280.,
                height: 720.,
                ..rect
            },
            None,
        )
        .unwrap();
        assert_eq!(resized.rtp_timestamp, None);
    }

    #[test]
    fn windows_uses_verified_pixels_after_a_mode_reset_and_respects_the_level_budget() {
        let (view, _) = fixture();
        let rect = WindowRect {
            width: 1920.,
            height: 1080.,
            x: -1920.,
            y: 40.,
        };
        let viewer = ViewerSize {
            width: 2560,
            height: 1600,
            scale: 2.,
            refresh_hz: 144,
        };
        let mode = viewer.display_mode(true);
        // A viewer with more pixels than the display receives the display's own.
        assert_eq!(picture_size(mode.pixels, rect, Some(viewer), true), (1920, 1080));
        assert_eq!(picture_size(mode.pixels, rect, Some(viewer), false), mode.pixels);
        assert_eq!(picture_size(mode.pixels, rect, None, true), (1920, 1080));
        // One with fewer pixels in either direction receives the display reduced to fit.
        for (width, height, expected) in [
            (1280, 1600, (1280, 720)),
            (2560, 540, (960, 540)),
            (1919, 1080, (1918, 1078)),
        ] {
            let small = ViewerSize {
                width,
                height,
                ..viewer
            };
            assert_eq!(picture_size(mode.pixels, rect, Some(small), true), expected);
        }
        let large = WindowRect {
            width: 3840.,
            height: 2160.,
            ..rect
        };
        let pixels = picture_size(mode.pixels, large, Some(viewer), true);
        assert_eq!(pixels, (2560, 1440));
        let pixels = picture_size(mode.pixels, large, None, true);
        assert_eq!(pixels, (3840, 2160));
        assert_eq!(DisplayMode { pixels, ..mode }.video_fps(viewer.refresh_hz), 60);
        let current = WindowGeometry {
            rect: WindowRect {
                width: 2560.,
                height: 1600.,
                ..rect
            },
            width: 2560,
            height: 1600,
            ..view.geometry
        };
        let next = relocated_geometry(current, rect, Some(viewer)).unwrap();
        assert_eq!(next.rtp_timestamp, None);
        assert_eq!(
            (next.width, next.height),
            if cfg!(windows) { (1920, 1080) } else { (2560, 1600) }
        );
    }

    #[test]
    fn initial_frame_anchor_can_arrive_after_offer_but_cannot_retarget_an_anchored_revision() {
        let (session, _) = fixture();
        let anchored = session.geometry;
        let initial = WindowGeometry {
            rtp_timestamp: None,
            ..anchored
        };
        assert!(geometry_newer(initial, anchored));
        assert!(!geometry_newer(anchored, initial));
        let mut changed = anchored;
        changed.rect.x += 100.;
        assert!(!geometry_newer(anchored, changed));
        changed.revision += 1;
        assert!(geometry_newer(anchored, changed));
    }
    #[test]
    fn the_offer_describes_the_extended_display_as_a_valid_window_slot() {
        let rect = WindowRect {
            x: 1470.,
            y: 0.,
            width: 1600.,
            height: 900.,
        };
        let peer = DeviceId([9; 32]);
        let window = display_window(peer, "Studio Mac", rect);
        assert!(window.valid());
        assert_eq!(window.app_name, "Studio Mac");
        assert_eq!(window.id, screen::display_serial(peer));
        assert_eq!(display_window(peer, " ", rect).app_name, "Meldow");
        let long = display_window(peer, &"名".repeat(400), rect);
        assert!(long.valid() && long.app_name.len() <= 1024);
    }
    #[test]
    fn releases_are_recognized_as_cleanup_only() {
        use oink_foundation::input::{KeyCode, MouseButton};
        assert!(!release_only(&WindowInputEvent::Key {
            code: KeyCode::LEFT_CTRL,
            pressed: true
        }));
        assert!(release_only(&WindowInputEvent::Key {
            code: KeyCode::LEFT_CTRL,
            pressed: false
        }));
        assert!(release_only(&WindowInputEvent::Button {
            button: MouseButton::Left,
            pressed: false
        }));
        assert!(!release_only(&WindowInputEvent::Pointer { u: 0.5, v: 0.5 }));
    }
    #[test]
    fn native_drag_blocks_new_window_input_but_preserves_cleanup() {
        use oink_foundation::{
            input::{Gesture, GesturePhase, KeyCode, MouseButton, ScrollPhase, SourceKind},
            window_share::WindowScrollAmount,
        };
        for event in [
            WindowInputEvent::Pointer { u: 0.5, v: 0.5 },
            WindowInputEvent::Key {
                code: KeyCode::LEFT_CTRL,
                pressed: true,
            },
            WindowInputEvent::Repeat {
                code: KeyCode::LEFT_CTRL,
                n: 2,
            },
            WindowInputEvent::Button {
                button: MouseButton::Left,
                pressed: true,
            },
        ] {
            assert!(drag_blocks_input(true, &event));
            assert!(!drag_blocks_input(false, &event));
        }
        for event in [
            WindowInputEvent::Key {
                code: KeyCode::LEFT_CTRL,
                pressed: false,
            },
            WindowInputEvent::Button {
                button: MouseButton::Left,
                pressed: false,
            },
            WindowInputEvent::Scroll {
                source: SourceKind::Touchpad,
                dx: 0.,
                dy: 0.,
                unit: WindowScrollAmount::Pixels,
                phase: ScrollPhase::Cancelled,
                wheel_steps: None,
            },
            WindowInputEvent::Gesture {
                source: SourceKind::Touchpad,
                gesture: Gesture::Magnify {
                    phase: GesturePhase::Cancelled,
                    amount: 0.,
                },
            },
            WindowInputEvent::Release,
        ] {
            assert!(!drag_blocks_input(true, &event));
        }
    }
    #[test]
    fn native_drag_suspends_viewer_input_without_ending_the_session() {
        let (view, mut input) = fixture();
        let (local, peer) = (DeviceId([1; 32]), view.peer);
        let mut session = Session::new(view, false);
        session.input_active = true;
        // The dragged pointer crosses the viewer while the native drag is active.
        assert!(drag_blocks_input(true, &input.event));
        assert!(session.suspend_input(input.sequence, Instant::now()));
        assert!(!session.input_active);
        assert!(session.view.state == WindowState::Ready);
        // Nothing is held any more, so further blocked input releases nothing.
        input.sequence += 1;
        assert!(!session.suspend_input(input.sequence, Instant::now()));
        // After the drop the same session admits newer input and rejects replays.
        assert!(!input_admitted(&session.view, session.last_input, local, peer, &input));
        input.sequence += 1;
        assert!(input_admitted(&session.view, session.last_input, local, peer, &input));
    }
    #[test]
    fn input_requires_current_peer_geometry_sequence_and_session() {
        let (session, mut input) = fixture();
        let local = DeviceId([1; 32]);
        let peer = session.peer;
        assert!(input_admitted(&session, 2, local, peer, &input));
        assert!(!input_admitted(&session, 3, local, peer, &input));
        assert!(!input_admitted(&session, 2, local, DeviceId([3; 32]), &input));
        input.geometry_revision = 1;
        assert!(!input_admitted(&session, 2, local, peer, &input));
        input.geometry_revision = 2;
        input.session_id = "abcdef0123456789abcdef0123456789".into();
        assert!(!input_admitted(&session, 2, local, peer, &input));
    }
    #[test]
    fn returning_mac_input_preserves_original_source_without_reentering_global_routing() {
        let (session, mut input) = fixture();
        let local = DeviceId([1; 32]);
        let peer = session.peer;
        input.origin.device_id = local;
        assert!(input_admitted(&session, 0, local, peer, &input));
        input.origin.device_id = DeviceId([3; 32]);
        assert!(!input_admitted(&session, 0, local, peer, &input));
        let mut closed = session;
        closed.state = WindowState::Closed;
        input.origin.device_id = peer;
        assert!(!input_admitted(&closed, 0, local, peer, &input));
    }
}
