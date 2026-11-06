//! One owner for capture, paired signaling, viewer state and terminal input.
//! The first release permits one share per device; identities remain session scoped.
pub(crate) mod wire;
use crate::{
    api::{ApiError, ApiEvent, ApiResult},
    node::{Node, lock},
    streams::{StreamModule, window_share::WindowStreams},
    threads::input::InputCommand,
};
use oink_foundation::{DeviceId, window_share::*};
use oink_network::link::{ModuleEvent, ModulePort};
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::sync::mpsc;
use wire::Action;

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
fn unsupported() -> ApiError {
    ApiError::Unsupported {
        message: "The paired device must run a version with window sharing".into(),
    }
}
type Reply<T> = std::sync::mpsc::SyncSender<ApiResult<T>>;
enum Command {
    Start {
        peer: DeviceId,
        window: WindowInfo,
        reply: Reply<WindowSession>,
    },
    Answer {
        id: String,
        sdp: String,
        reply: Reply<()>,
    },
    Prepared {
        id: String,
        result: Result<(Arc<oink_video::Sender>, String), String>,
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
    sessions: Arc<Mutex<Vec<WindowSession>>>,
    peers: Arc<Mutex<Vec<DeviceId>>>,
    input: std::sync::Weak<crate::threads::input::InputThread>,
    surface_generation: Arc<std::sync::atomic::AtomicU64>,
    surface_gate: Arc<Mutex<()>>,
    stop_request: Arc<Mutex<Option<String>>>,
    wake: Arc<tokio::sync::Notify>,
}
impl Handle {
    pub fn peers(&self) -> Vec<DeviceId> {
        lock(&self.peers).clone()
    }
    pub fn sessions(&self) -> Vec<WindowSession> {
        lock(&self.sessions).clone()
    }
    fn request<T>(&self, make: impl FnOnce(Reply<T>) -> Command) -> ApiResult<T> {
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        self.tx
            .try_send(make(tx))
            .map_err(|_| unavailable("Window sharing is busy or stopped"))?;
        rx.recv_timeout(Duration::from_secs(30))
            .map_err(|_| unavailable("Window sharing timed out"))?
    }
    pub fn start(&self, peer: DeviceId, window_id: u32) -> ApiResult<WindowSession> {
        if !self.peers().contains(&peer) {
            return Err(unsupported());
        }
        let window = oink_video::capture::windows()
            .map_err(|e| unavailable(e.to_string()))?
            .into_iter()
            .find(|w| w.id == window_id && w.valid())
            .ok_or_else(|| invalid("The source window is no longer available"))?;
        self.request(|reply| Command::Start { peer, window, reply })
    }
    pub fn answer(&self, id: String, sdp: String) -> ApiResult<()> {
        if !valid_session_id(&id) || !wire::valid_sdp(&sdp) {
            return Err(invalid("Invalid window-share answer"));
        }
        self.request(|reply| Command::Answer { id, sdp, reply })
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
        let session = self
            .sessions()
            .into_iter()
            .find(|s| s.id == id)
            .ok_or_else(|| state_error("Unknown window session"))?;
        if matches!(session.state, WindowState::Closed | WindowState::Failed) {
            return Ok(());
        }
        let _surface_gate = lock(&self.surface_gate);
        self.surface_generation
            .fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        if let Some(input) = self.input.upgrade() {
            input.send(InputCommand::WindowShareRelease { session_id: id.clone() });
        }
        *lock(&self.stop_request) = Some(id);
        self.wake.notify_one();
        Ok(())
    }
}

struct Session {
    view: WindowSession,
    sender: Option<Arc<oink_video::Sender>>,
    preparing: Option<tokio::task::JoinHandle<()>>,
    input_active: bool,
    last_input: u64,
    opened: Instant,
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
    retired: VecDeque<String>,
    updates: Arc<Mutex<CaptureUpdate>>,
    update_wake: Arc<tokio::sync::Notify>,
}
impl Owner {
    fn publish(&self) {
        let Some(session) = &self.session else {
            return;
        };
        *lock(&self.handle.sessions) = vec![session.view.clone()];
        self.node.emit(ApiEvent::WindowShare {
            session: session.view.clone(),
        });
    }
    fn input(&self, command: InputCommand) {
        if let Ok(input) = self.node.input_thread() {
            input.send(command);
        }
    }
    async fn close(&mut self, error: Option<String>, notify: bool) {
        let Some(mut session) = self.session.take() else {
            return;
        };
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
        session.view.state = if error.is_some() {
            WindowState::Failed
        } else {
            WindowState::Closed
        };
        session.view.error = error;
        session.view.offer_sdp = None;
        *lock(&self.handle.sessions) = vec![session.view.clone()];
        self.node.emit(ApiEvent::WindowShare {
            session: session.view.clone(),
        });
        self.retired.push_back(session.view.id.clone());
        if self.retired.len() > 64 {
            self.retired.pop_front();
        }
    }
    async fn begin(&mut self, peer: DeviceId, window: WindowInfo) -> ApiResult<WindowSession> {
        if !cfg!(target_os = "macos") {
            return Err(ApiError::Unsupported {
                message: "Window capture requires macOS".into(),
            });
        }
        if self.node.link_config().map(|g| g.applied().paused).unwrap_or(true) {
            return Err(state_error("Resume sharing before opening a window"));
        }
        if self.session.is_some() {
            return Err(state_error("Finish the active window share first"));
        }
        if !self.streams.supported(peer) || !self.streams.peers().contains(&peer) {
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
            .ok_or_else(|| unavailable("Window video requires a direct Oink connection"))?;
        let mut bytes = [0u8; 16];
        getrandom::fill(&mut bytes).map_err(|e| unavailable(e.to_string()))?;
        let id = bytes.iter().map(|b| format!("{b:02x}")).collect::<String>();
        let scale = (1280.0 / window.rect.width).min(720.0 / window.rect.height).min(1.0);
        let geometry = WindowGeometry {
            revision: 1,
            rtp_timestamp: None,
            rect: window.rect,
            width: ((window.rect.width * scale) as u32 / 2 * 2).max(2),
            height: ((window.rect.height * scale) as u32 / 2 * 2).max(2),
        };
        let view = WindowSession {
            id: id.clone(),
            peer,
            source_window: window.clone(),
            geometry,
            direction: WindowDirection::Source,
            state: WindowState::Connecting,
            offer_sdp: None,
            error: None,
        };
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
        let on_error = Arc::new(move |error| {
            lock(&updates).error = Some((eid.clone(), error));
            wake.notify_one();
        });
        let tx = self.handle.tx.clone();
        let task = tokio::spawn(async move {
            let result = tokio::time::timeout(Duration::from_secs(20), async {
                let sender = Arc::new(
                    oink_video::Sender::start(window, media_peer_address, on_geometry, on_error)
                        .await
                        .map_err(|e| e.to_string())?,
                );
                let sdp = sender.offer().await.map_err(|e| e.to_string())?;
                if !wire::valid_sdp(&sdp) {
                    sender.close().await;
                    return Err("The video offer exceeds the supported size".to_string());
                }
                Ok((sender, sdp))
            })
            .await
            .unwrap_or_else(|_| Err("Window capture preparation timed out".into()));
            let _ = tx.send(Command::Prepared { id, result }).await;
        });
        self.session = Some(Session {
            view: view.clone(),
            sender: None,
            preparing: Some(task),
            input_active: false,
            last_input: 0,
            opened: Instant::now(),
        });
        self.publish();
        Ok(view)
    }
    async fn prepared(&mut self, id: String, result: Result<(Arc<oink_video::Sender>, String), String>) {
        let cancelled = lock(&self.handle.stop_request).as_ref() == Some(&id);
        if cancelled {
            self.close(None, true).await;
            return;
        }
        if !self
            .session
            .as_ref()
            .is_some_and(|s| s.view.id == id && s.view.direction == WindowDirection::Source && s.preparing.is_some())
        {
            return;
        }
        let (sender, sdp) = match result {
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
        if let Some(geometry) = latest
            && geometry_newer(session.view.geometry, geometry)
        {
            session.view.geometry = geometry;
        }
        session.preparing = None;
        session.sender = Some(sender);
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
            Command::Start { peer, window, reply } => {
                let result = self.begin(peer, window).await;
                if reply.send(result).is_err() {
                    self.close(None, true).await;
                }
            }
            Command::Prepared { id, result } => self.prepared(id, result).await,
            Command::Answered { id, result } => {
                let cancelled = lock(&self.handle.stop_request).as_ref() == Some(&id);
                if cancelled {
                    self.close(None, true).await;
                    return;
                }
                if !self.session.as_ref().is_some_and(|s| {
                    s.view.id == id
                        && s.view.direction == WindowDirection::Source
                        && s.view.state == WindowState::Connecting
                        && s.sender.is_some()
                }) {
                    return;
                }
                if let Err(error) = result {
                    self.close(Some(error), true).await;
                    return;
                }
                let session = self.session.as_mut().expect("validated answer session");
                session.preparing = None;
                session.view.state = WindowState::Ready;
                let peer = session.view.peer;
                let geometry = session.view.geometry;
                if self.node.link_config().map(|g| g.applied().paused).unwrap_or(true)
                    || self.streams.send(peer, &Action::Geometry { id, geometry }).is_err()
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
                        && s.view.state == WindowState::Connecting
                }) {
                    let _ = reply.send(Err(state_error("The viewer session is no longer waiting")));
                    return;
                }
                let result = if let Some(session) = self.session.as_mut().filter(|s| {
                    s.view.id == id
                        && s.view.direction == WindowDirection::Viewer
                        && s.view.state == WindowState::Connecting
                }) {
                    if self
                        .streams
                        .send(session.view.peer, &Action::Answer { id, sdp })
                        .is_ok()
                    {
                        session.view.state = WindowState::Ready;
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
    async fn receive(&mut self, peer: DeviceId, action: Action) {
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
            if self
                .session
                .as_ref()
                .is_some_and(|s| s.view.id == id && s.view.peer == peer)
            {
                return;
            }
            if self.session.is_some() {
                let _ = self.streams.send(
                    peer,
                    &Action::Close {
                        id,
                        reason: Some("Another window is already shared".into()),
                    },
                );
                return;
            }
            self.session = Some(Session {
                view: WindowSession {
                    id,
                    peer,
                    source_window: window,
                    geometry,
                    direction: WindowDirection::Viewer,
                    state: WindowState::Connecting,
                    offer_sdp: Some(sdp),
                    error: None,
                },
                sender: None,
                preparing: None,
                input_active: false,
                last_input: 0,
                opened: Instant::now(),
            });
            self.publish();
            return;
        }
        if !self
            .session
            .as_ref()
            .is_some_and(|s| s.view.peer == peer && s.view.id == action.id())
        {
            return;
        }
        match action {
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
            Action::Geometry { geometry, .. } => {
                if let Some(session) = self.session.as_mut().filter(|s| {
                    s.view.direction == WindowDirection::Viewer && geometry_newer(s.view.geometry, geometry)
                }) {
                    session.view.geometry = geometry;
                    let id = session.view.id.clone();
                    self.input(InputCommand::WindowShareRelease { session_id: id });
                    self.publish();
                }
            }
            Action::Input { input } => self.receive_input(peer, input).await,
            Action::Offer { .. } => {}
        }
    }
    async fn receive_input(&mut self, peer: DeviceId, input: WindowInput) {
        let cancelled = lock(&self.handle.stop_request).as_ref() == Some(&input.session_id);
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
        let origin_current = if input.origin.device_id == self.node.id() {
            input.origin == self.node.inner.boot
        } else {
            self.node.links().ok().is_some_and(|links| {
                links.links().links.iter().any(|entry| {
                    entry.peer == peer
                        && entry.peer_boot == input.origin
                        && entry.state == oink_network::link::LinkState::Ready
                })
            })
        };
        if !origin_current {
            return;
        }
        if matches!(input.event, WindowInputEvent::Release) {
            self.input(InputCommand::WindowShareRelease {
                session_id: input.session_id.clone(),
            });
            if let Some(s) = self.session.as_mut() {
                s.input_active = false;
                s.last_input = input.sequence;
            }
            return;
        }
        let releasing = release_only(&input.event);
        let dnd_active = self.node.input_thread().is_ok_and(|thread| thread.status().dnd_active);
        if drag_blocks_input(dnd_active, &input.event) {
            self.close(Some(NATIVE_DRAG_CONFLICT.into()), true).await;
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
        let installing = !session.input_active;
        if installing || needs_active_window(&input.event) {
            let source_window = session.view.source_window.clone();
            let expected = session.view.geometry.rect;
            match tokio::time::timeout(
                Duration::from_secs(2),
                tokio::task::spawn_blocking(move || oink_video::capture::activate_window(&source_window)),
            )
            .await
            {
                Ok(Ok(Ok(rect))) if rect == expected => {}
                Ok(Ok(Ok(_))) => {
                    self.input(InputCommand::WindowShareRelease {
                        session_id: input.session_id.clone(),
                    });
                    if let Some(session) = self.session.as_mut() {
                        session.input_active = false;
                        session.last_input = input.sequence;
                    }
                    return;
                }
                Ok(Ok(Err(e))) => {
                    self.close(Some(e.to_string()), true).await;
                    return;
                }
                Ok(Err(e)) => {
                    self.close(Some(e.to_string()), true).await;
                    return;
                }
                Err(_) => {
                    self.close(Some("The source window did not activate in time".into()), true)
                        .await;
                    return;
                }
            }
            let cancelled = lock(&self.handle.stop_request).as_ref() == Some(&input.session_id);
            if cancelled
                || self.node.link_config().map(|g| g.applied().paused).unwrap_or(true)
                || !self.streams.supported(peer)
            {
                self.close(None, true).await;
                return;
            }
            let dnd_active = self.node.input_thread().is_ok_and(|thread| thread.status().dnd_active);
            if drag_blocks_input(dnd_active, &input.event) {
                self.close(Some(NATIVE_DRAG_CONFLICT.into()), true).await;
                return;
            }
            if installing {
                let s = self.session.as_ref().expect("session held by owner");
                self.input(InputCommand::WindowShareSource {
                    session_id: s.view.id.clone(),
                    peer,
                    geometry: s.view.geometry,
                });
            }
        }
        if let Some(session) = self.session.as_mut() {
            session.input_active = true;
            session.last_input = input.sequence;
        }
        self.input(InputCommand::WindowShareInput(input));
    }
    async fn captured(&mut self) {
        let requested = lock(&self.handle.stop_request).take();
        if requested
            .as_ref()
            .is_some_and(|id| self.session.as_ref().is_some_and(|s| s.view.id == *id))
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
            session.input_active = false;
            if session.preparing.is_some() {
                self.publish();
                return;
            }
            let peer = session.view.peer;
            self.input(InputCommand::WindowShareRelease { session_id: id.clone() });
            if self.streams.send(peer, &Action::Geometry { id, geometry }).is_err() {
                self.close(Some("The video connection was interrupted".into()), false)
                    .await;
            } else {
                self.publish();
            }
        }
    }
}

pub(crate) fn start(node: Node, mut port: ModulePort) -> anyhow::Result<(Handle, tokio::task::JoinHandle<()>)> {
    let group = node.link_config()?;
    let input = node.input_thread()?;
    let streams = WindowStreams::new(node.links()?, group.clone());
    let wake = streams.wake();
    let (tx, mut commands) = mpsc::channel(64);
    let (out, mut inputs) = mpsc::channel(256);
    input.send(InputCommand::WindowShareOutput(out));
    let update_wake = Arc::new(tokio::sync::Notify::new());
    let handle = Handle {
        tx,
        sessions: Default::default(),
        peers: Default::default(),
        input: Arc::downgrade(&input),
        surface_generation: Default::default(),
        surface_gate: Default::default(),
        stop_request: Default::default(),
        wake: update_wake.clone(),
    };
    let mut changes = group.subscribe();
    let mut stop = node.stop_receiver();
    let mut owner = Owner {
        node,
        streams,
        handle: handle.clone(),
        session: None,
        retired: VecDeque::new(),
        updates: Default::default(),
        update_wake: update_wake.clone(),
    };
    let task = tokio::spawn(async move {
        let mut timer = tokio::time::interval(Duration::from_secs(1));
        timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                _=stop.changed()=>break,
                _=wake.notified()=>{},
                _=update_wake.notified()=>owner.captured().await,
                _=timer.tick()=>{if owner.session.as_ref().is_some_and(|s|s.view.state==WindowState::Connecting&&s.opened.elapsed()>Duration::from_secs(30)){owner.close(Some("Video negotiation timed out".into()),true).await;}},
                command=commands.recv()=>match command{Some(command)=>owner.command(command).await,None=>break},
                input=inputs.recv()=>match input {
                    Some((peer,input))=>{
                        if owner.session.as_ref().is_some_and(|s|s.view.direction==WindowDirection::Viewer&&s.view.peer==peer&&s.view.id==input.session_id&&s.view.state==WindowState::Ready) && owner.streams.send(peer,&Action::Input{input}).is_err(){owner.close(Some("Window input connection was interrupted".into()),false).await;}
                    },
                    None=>{owner.close(Some("Window input queue overflowed".into()),true).await;let (tx,rx)=mpsc::channel(256);inputs=rx;input_thread_output(&owner.node,tx);}
                },
                change=changes.next()=>match change {Some(crate::config_module::ConfigChange::Facts{device,capabilities_changed})=>owner.streams.facts_changed(device,capabilities_changed),Some(_)=>{},None=>break},
                event=port.next()=>match event {
                    Some(ModuleEvent::LinkReady{link,peer})=>owner.streams.link_ready(link,peer),
                    Some(ModuleEvent::LinkLost{link,peer,reason})=>owner.streams.link_lost(link,peer,reason),
                    Some(ModuleEvent::Inbound(s))=>owner.streams.inbound(s),
                    Some(ModuleEvent::InboundLow(op))=>owner.streams.inbound_low(*op),
                    Some(ModuleEvent::StreamClosed{stream,reason})=>owner.streams.stream_closed(stream,reason),
                    Some(_)=>{},None=>break,
                }
            }
            let paused = group.applied().paused;
            if paused {
                owner.streams.pause_changed(true);
                owner.close(None, false).await;
            } else {
                owner.streams.pause_changed(false);
            }
            *lock(&owner.handle.peers) = owner.streams.peers();
            for peer in owner.streams.take_closed() {
                if owner.session.as_ref().is_some_and(|s| s.view.peer == peer) {
                    owner.close(Some("The paired connection closed".into()), false).await;
                }
            }
            for (peer, action) in owner.streams.poll() {
                owner.receive(peer, action).await;
            }
        }
        owner.close(None, true).await;
        lock(&owner.handle.peers).clear();
    });
    Ok((handle, task))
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
        && session.geometry.rtp_timestamp.is_some()
        && session.peer == peer
        && session.id == input.session_id
        && session.geometry.revision == input.geometry_revision
        && input.sequence > last_sequence
        && (input.origin.device_id == peer || input.origin.device_id == local)
        && input.valid()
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
fn needs_active_window(event: &WindowInputEvent) -> bool {
    !matches!(event, WindowInputEvent::Pointer { .. }) && !release_only(event)
}

const NATIVE_DRAG_CONFLICT: &str = "Finish the current cross-device drag before controlling a shared window";
fn drag_blocks_input(dnd_active: bool, event: &WindowInputEvent) -> bool {
    dnd_active && !release_only(event)
}

#[cfg(test)]
mod tests {
    use super::*;
    use oink_foundation::session::Boot;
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
    fn releasing_keys_never_requires_reactivating_the_source_application() {
        use oink_foundation::input::{KeyCode, MouseButton};
        assert!(needs_active_window(&WindowInputEvent::Key {
            code: KeyCode::LEFT_CTRL,
            pressed: true
        }));
        assert!(!needs_active_window(&WindowInputEvent::Key {
            code: KeyCode::LEFT_CTRL,
            pressed: false
        }));
        assert!(release_only(&WindowInputEvent::Button {
            button: MouseButton::Left,
            pressed: false
        }));
        assert!(!needs_active_window(&WindowInputEvent::Pointer { u: 0.5, v: 0.5 }));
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
