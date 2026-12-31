//! One paired peer can receive multiple groups of independent application
//! windows. The extended desktop retains its original owner and protocol.
use super::*;
mod recovery;
pub(super) use recovery::Recovery;
#[cfg(any(target_os = "macos", windows))]
mod source;

const BUSY: &str = "independent_busy: another screen or window session is open";
/// Not both at once: a window moves onto the extended display without help.
pub(super) const GIVES_SCREEN: &str = "independent_gives_screen: the desktop is extended to the other computer already";
pub(super) const GIVES_WINDOWS: &str = "independent_gives_windows: single windows go to the other computer already";
pub(super) const OTHER_PEER: &str = "independent_other_peer: something is shared with another computer";
const UNSUPPORTED: &str = "independent_unsupported: use compatible test builds on two directly connected computers";

#[derive(Default, Debug)]
pub(super) struct Catalog {
    pub(super) peers: Vec<DeviceId>,
    views: Vec<WindowSession>,
    stopping: Vec<String>,
    focused: Option<WindowSurface>,
    suspended: bool,
}

impl Catalog {
    pub(super) fn views(&self) -> &[WindowSession] {
        &self.views
    }

    fn publish(&mut self, view: &WindowSession) {
        self.views.retain(|v| v.id != view.id);
        if matches!(view.state, WindowState::Failed | WindowState::Closed) {
            self.stopping.retain(|v| v != &view.id);
            if self.focused.as_ref().is_some_and(|s| s.session_id == view.id) {
                self.focused = None;
            }
        } else {
            self.views.push(view.clone());
        }
    }

    /// The desk takes every window with it that this computer gives, and none that it shows.
    fn blocked(&self, id: &str) -> bool {
        let given = self
            .views
            .iter()
            .any(|v| v.id == id && v.direction == WindowDirection::Source);
        self.stopping
            .iter()
            .any(|s| s == id || (given && self.views.iter().any(|v| v.id == *s && v.source_window.id == u32::MAX)))
    }

    fn accepts(&self, id: &str) -> bool {
        self.views.iter().any(|v| v.id == id) && !self.blocked(id)
    }

    fn live_focus(&self) -> Option<(DeviceId, WindowSurface)> {
        let surface = self.focused.as_ref()?;
        let view = self.views.iter().find(|view| view.id == surface.session_id)?;
        (view.direction == WindowDirection::Viewer
            && view.state == WindowState::Ready
            && !self.blocked(&view.id)
            && view.geometry.revision == surface.geometry_revision)
            .then(|| (view.peer, surface.clone()))
    }

    fn focus(&mut self, surface: &WindowSurface) -> bool {
        if !self.accepts(&surface.session_id) {
            return false;
        }
        if surface.focused && surface.visible && surface.media_ready {
            self.focused = Some(surface.clone());
        } else if self
            .focused
            .as_ref()
            .is_some_and(|s| s.session_id == surface.session_id)
        {
            self.focused = None;
        } else {
            // A delayed blur from A must not replace a newly focused B.
            return false;
        }
        true
    }
}

impl Handle {
    pub fn independent_peers(&self) -> Vec<DeviceId> {
        lock(&self.catalog).peers.clone()
    }
    pub fn independent_start(&self, _node: &Node, peer: DeviceId) -> ApiResult<WindowSession> {
        if !self.independent_peers().contains(&peer) {
            return Err(unavailable(UNSUPPORTED));
        }
        // This can take seconds, see `start`.
        #[cfg(windows)]
        request::verify_local_source(_node).map_err(unavailable)?;
        self.request(|reply| Command::IndependentStart { peer, reply })
    }
    pub fn independent_stop_empty(&self, id: String) -> ApiResult<bool> {
        if !valid_session_id(&id) {
            return Err(invalid("Invalid session"));
        }
        self.request(|reply| Command::IndependentStopEmpty { id, reply })
    }
    pub fn independent_send(&self, peer: DeviceId, id: u32, pid: i32) -> ApiResult<()> {
        if id == 0 || id == u32::MAX || pid <= 0 {
            return Err(invalid("Invalid application window"));
        }
        self.request(|reply| Command::IndependentSend { peer, id, pid, reply })
    }
    pub(super) fn app_stop(&self, id: &str) -> bool {
        let mut state = lock(&self.catalog);
        if !state.views.iter().any(|v| v.id == id) {
            return false;
        }
        if !state.blocked(id) {
            state.stopping.push(id.to_owned());
            if let Some(input) = self.input.upgrade() {
                input.send(InputCommand::WindowShareRelease { session_id: id.into() });
            }
            self.wake.notify_one();
        }
        true
    }
    pub(super) fn app_surface(&self, session: &WindowSession, surface: WindowSurface) -> ApiResult<()> {
        if surface.geometry_revision != session.geometry.revision {
            return Err(state_error("Window geometry changed"));
        }
        let mut state = lock(&self.catalog);
        if !state.accepts(&session.id) {
            return Err(state_error("Window is closing"));
        }
        if state.focus(&surface)
            && !state.suspended
            && let Some(input) = self.input.upgrade()
        {
            input.send(InputCommand::WindowShareSurface {
                peer: session.peer,
                surface: surface.clone(),
            });
        }
        drop(state);
        self.tx
            .try_send(Command::AppVisibility {
                id: session.id.clone(),
                visible: surface.visible,
                focused: surface.focused && surface.visible,
            })
            .map_err(|_| unavailable("Window sharing is busy or stopped"))
    }
}

struct App {
    session: Session,
    visibility: Option<(bool, bool)>,
    /// Its frame in the units of this desktop. The session has it in points, for the viewer.
    #[cfg(any(target_os = "macos", windows))]
    frame: WindowRect,
    /// How it stood when it had last been put in its place on the unseen screen.
    #[cfg(any(target_os = "macos", windows))]
    parked: Option<source::Parked>,
    #[cfg(any(target_os = "macos", windows))]
    picker_offer: bool,
    /// It came with a drag and has not shown a picture yet.
    #[cfg(any(target_os = "macos", windows))]
    dragged: bool,
    #[cfg(any(target_os = "macos", windows))]
    original: Option<WindowRect>,
    #[cfg(any(target_os = "macos", windows))]
    point: Option<(f64, f64)>,
    #[cfg(any(target_os = "macos", windows))]
    resize_after: Option<Instant>,
    #[cfg(any(target_os = "macos", windows))]
    missing_since: Option<Instant>,
    /// The source only: what has become of it at the viewer since it was minimized here.
    #[cfg(any(target_os = "macos", windows))]
    minimized: source::Minimized,
    #[cfg(any(target_os = "macos", windows))]
    probe_at: Instant,
}
impl App {
    fn new(view: WindowSession) -> Self {
        Self {
            #[cfg(any(target_os = "macos", windows))]
            frame: view.source_window.rect,
            #[cfg(any(target_os = "macos", windows))]
            parked: None,
            session: Session::new(view, false),
            visibility: None,
            #[cfg(any(target_os = "macos", windows))]
            picker_offer: false,
            #[cfg(any(target_os = "macos", windows))]
            dragged: false,
            #[cfg(any(target_os = "macos", windows))]
            original: None,
            #[cfg(any(target_os = "macos", windows))]
            point: None,
            #[cfg(any(target_os = "macos", windows))]
            resize_after: None,
            #[cfg(any(target_os = "macos", windows))]
            missing_since: None,
            #[cfg(any(target_os = "macos", windows))]
            minimized: Default::default(),
            #[cfg(any(target_os = "macos", windows))]
            probe_at: Instant::now(),
        }
    }

    /// The viewer's window looks like this now. True when it was out of sight and is back.
    fn viewed(&mut self, visible: bool, focused: bool) -> bool {
        let before = self.visibility.replace((visible, focused));
        visible && matches!(before, Some((false, _)))
    }

    /// The person lets go of the window where the pointer is now. A viewer that has no window
    /// yet opens it there. False when it did not hang on the pointer.
    fn let_go(&mut self, pointer: impl FnOnce() -> Option<oink_foundation::Point>) -> bool {
        let view = &mut self.session.view;
        let Some(share) = view.held.take() else {
            return false;
        };
        view.released = pointer().map(|at| WindowRelease {
            x: at.x,
            y: at.y,
            share,
        });
        true
    }
}

#[derive(Default)]
pub(super) struct Desk {
    bound: Option<Boot>,
    recovery: Option<Recovery>,
    windows: Vec<App>,
    #[cfg(any(target_os = "macos", windows))]
    source: Option<source::Source>,
    /// The window under the left button when it last began to drag something.
    #[cfg(any(target_os = "macos", windows))]
    grab: Option<source::Grab>,
}

impl Desk {
    pub(super) fn active(&self) -> bool {
        self.peer().is_some()
    }
    pub(super) fn peer(&self) -> Option<DeviceId> {
        self.views().next().map(|view| view.peer)
    }
    pub(super) fn source_active(&self) -> bool {
        #[cfg(any(target_os = "macos", windows))]
        {
            self.source.is_some()
        }
        #[cfg(not(any(target_os = "macos", windows)))]
        {
            false
        }
    }
    /// The windows of both directions, and the desk that the given ones go to.
    pub(super) fn views(&self) -> impl Iterator<Item = &WindowSession> {
        #[cfg(any(target_os = "macos", windows))]
        let marker = self.source.as_ref().map(|source| &source.marker);
        #[cfg(not(any(target_os = "macos", windows)))]
        let marker = None;
        let windows = self.windows.iter().map(|app| &app.session.view);
        marker.into_iter().chain(windows)
    }
    /// Whether single windows go in this direction, or their desk is open.
    pub(super) fn uses(&self, side: WindowDirection) -> bool {
        self.views().any(|view| view.direction == side)
    }
    /// The windows that this computer gives, or those that it shows.
    fn windows_in(&self, side: WindowDirection) -> impl Iterator<Item = &App> {
        let windows = self.windows.iter();
        windows.filter(move |app| app.session.view.direction == side)
    }
    pub(super) fn index(&self, id: &str) -> Option<usize> {
        self.windows.iter().position(|s| s.session.view.id == id)
    }
    pub(super) fn session(&mut self, id: &str) -> Option<&mut Session> {
        let mut sessions = self.windows.iter_mut().map(|app| &mut app.session);
        sessions.find(|s| s.view.id == id)
    }
    pub(super) fn new_input(&self, input: &WindowInput) -> bool {
        self.index(&input.session_id)
            .is_some_and(|i| input.sequence > self.windows[i].session.last_input)
    }
    /// `first` opens another media connection, up to the `limit`.
    fn accept_offer(&self, peer: DeviceId, id: &str, first: bool, limit: usize) -> bool {
        let Some(slot) = independent_slot(id) else {
            return false;
        };
        if self.windows.len() >= MAX_INDEPENDENT_WINDOWS {
            return false;
        }
        let mut groups = std::collections::HashSet::new();
        let mut existing = false;
        for app in self.windows_in(WindowDirection::Viewer) {
            let view = &app.session.view;
            if view.peer != peer || view.state != WindowState::Ready {
                return false;
            }
            let Some(group) = independent_group(&view.id) else {
                return false;
            };
            groups.insert(group);
            if Some(group) == independent_group(id) {
                if independent_slot(&view.id) == Some(slot) {
                    return false;
                }
                existing = true;
            }
        }
        if existing {
            return !first;
        }
        first && groups.len() < limit
    }

    pub(super) fn drag_at(&self) -> Option<Instant> {
        self.windows.iter().filter_map(|w| w.session.drag.deadline()).min()
    }
}

impl Owner {
    pub(super) fn may_stop_empty(&self, id: &str) -> bool {
        #[cfg(any(target_os = "macos", windows))]
        if let Some(source) = &self.apps.source {
            // Block any later window before retiring this exact unused destination.
            let mut catalog = lock(&self.handle.catalog);
            let empty = self.apps.windows_in(WindowDirection::Source).next().is_none();
            if empty && source.marker.id == id && catalog.accepts(id) {
                catalog.stopping.push(id.to_owned());
                return true;
            }
        }
        let _ = id;
        false
    }

    /// Only the picker keeps an empty desktop. A drag opens it for its own window, and the
    /// first send of the picker can be rejected after its IPC request succeeded.
    #[cfg(any(target_os = "macos", windows))]
    fn retire_empty(&self, rejected: bool) {
        if let Some(source) = &self.apps.source
            && (rejected || source.opened_by_drag)
            && self.may_stop_empty(&source.marker.id)
        {
            self.update_wake.notify_one();
        }
    }

    /// The single windows belong to the run of the peer that the first one of them met.
    fn bind(&mut self, peer: DeviceId) {
        if !self.apps.active() {
            self.apps.bound = self.streams.resume_peer(peer);
        }
    }

    /// Whether the connection still carries single windows in every direction that has some.
    fn apps_agreed(&self, peer: DeviceId) -> bool {
        [WindowDirection::Source, WindowDirection::Viewer]
            .into_iter()
            .filter(|side| self.apps.uses(*side))
            .all(|side| self.streams.independent(peer, side == WindowDirection::Source))
    }

    fn publish_app(&self, view: &WindowSession) {
        lock(&self.handle.catalog).publish(view);
        self.node.emit(ApiEvent::WindowShare { session: view.clone() });
    }
    async fn close_app(&mut self, id: &str, reason: Option<String>, notify: bool) {
        let Some(index) = self.apps.index(id) else {
            return;
        };
        let mut app = self.apps.windows.remove(index);
        let view = &mut app.session.view;
        tracing::info!(slot=?independent_slot(id), source=view.direction==WindowDirection::Source, notify, failed=reason.is_some(), remaining=self.apps.windows.len(), "independent window retired");
        self.input(InputCommand::WindowShareRelease { session_id: id.into() });
        if notify {
            let _ = self.streams.send(
                view.peer,
                &Action::Close {
                    id: id.into(),
                    reason: reason.clone(),
                },
            );
        }
        #[cfg(any(target_os = "macos", windows))]
        if view.direction == WindowDirection::Source
            && let Some(s) = self.apps.source.as_mut()
        {
            let last = !self
                .apps
                .windows
                .iter()
                .any(|a| independent_group(&a.session.view.id) == independent_group(&view.id));
            s.remove(view, app.original, last).await;
        }
        #[cfg(any(target_os = "macos", windows))]
        self.retire_empty(app.picker_offer && view.state == WindowState::Connecting);
        #[cfg(any(target_os = "macos", windows))]
        let reason = match reason {
            // To the person a drag has failed. No window that they work with was cut off.
            Some(error) if app.dragged => {
                self.refuse_drag(&error);
                None
            }
            reason => reason,
        };
        view.offer_sdp = None;
        view.state = if reason.is_some() {
            WindowState::Failed
        } else {
            WindowState::Closed
        };
        view.error = reason;
        self.publish_app(view);
        if let Some(recovery) = self.apps.recovery.as_mut() {
            recovery.pending.remove(id);
        }
        if !self.apps.active() {
            self.end_recovery();
        }
        self.retired.push_back(view.id.clone());
        if self.retired.len() > 64 {
            self.retired.pop_front();
        }
    }
    pub(super) async fn close_apps(&mut self, reason: Option<String>, notify: bool) {
        self.close_side(WindowDirection::Viewer, reason.clone(), notify).await;
        self.close_side(WindowDirection::Source, reason, notify).await;
    }
    /// Ends all single windows that this computer gives, or all that it shows.
    pub(super) async fn close_side(&mut self, side: WindowDirection, reason: Option<String>, notify: bool) {
        if !self.apps.uses(side) {
            return;
        }
        let windows = self.apps.windows_in(side);
        let ids: Vec<_> = windows.map(|app| app.session.view.id.clone()).collect();
        tracing::info!(
            source = side == WindowDirection::Source,
            windows = ids.len(),
            notify,
            failed = reason.is_some(),
            "independent desk stopping"
        );
        // A window that hangs on an earlier one goes home along with that. The other way round it would be lost.
        for id in &ids {
            self.close_app(id, reason.clone(), notify).await;
        }
        #[cfg(any(target_os = "macos", windows))]
        if side == WindowDirection::Source
            && let Some(source) = self.apps.source.take()
        {
            let marker = source.finish(reason).await;
            // So that a second stop finds it. An extended display keeps this place for its input.
            if self.session.is_none() {
                lock(&self.handle.snapshot).publish(&marker, false);
            }
            self.publish_app(&marker);
        }
        if !self.apps.active() {
            self.end_recovery();
        }
    }

    pub(super) async fn check_apps(&mut self) {
        let Some(peer) = self.apps.peer() else {
            return;
        };
        if self.apps.uses(WindowDirection::Source) && request::source_paused(&self.node) {
            self.close_side(WindowDirection::Source, Some(request::PAUSED.into()), true)
                .await;
        }
        if self.apps.uses(WindowDirection::Viewer) && request::peer_paused(&self.node, peer) {
            self.close_side(WindowDirection::Viewer, Some(request::PAUSED.into()), true)
                .await;
        }
        let stopping = lock(&self.handle.catalog).stopping.clone();
        for id in stopping {
            if self.apps.index(&id).is_some() {
                self.close_app(&id, None, true).await;
            } else {
                #[cfg(any(target_os = "macos", windows))]
                if self.apps.source.as_ref().is_some_and(|source| source.marker.id == id) {
                    self.close_side(WindowDirection::Source, None, true).await;
                }
            }
        }
        if !self.apps.active() {
            return;
        }
        if self.apps.bound.is_some()
            && self
                .streams
                .resume_peer(peer)
                .is_some_and(|boot| Some(boot) != self.apps.bound)
        {
            self.close_apps(Some(request::INTERRUPTED.into()), false).await;
            return;
        }
        if !self.apps_agreed(peer) {
            self.interrupted_control().await;
        }
        if self.apps.recovery.is_some() {
            self.poll_recovery(peer).await;
        }
        if let Some(app) = self.apps.windows.iter().find(|app| {
            app.session.view.state == WindowState::Connecting && app.session.opened.elapsed() > Duration::from_secs(25)
        }) {
            let id = app.session.view.id.clone();
            self.close_app(&id, Some(request::TIMEOUT.into()), true).await;
        }
    }

    pub(super) async fn answer_app(&mut self, id: String, sdp: String) -> ApiResult<()> {
        let Some(index) = self.apps.index(&id) else {
            return Err(state_error("Unknown application window"));
        };
        let view = &self.apps.windows[index].session.view;
        if view.state != WindowState::Connecting
            || view.direction != WindowDirection::Viewer
            || view.offer_sdp.is_none()
            || !lock(&self.handle.catalog).accepts(&id)
        {
            return Err(state_error("This window is no longer waiting for an answer"));
        }
        if self
            .streams
            .send(view.peer, &Action::Answer { id: id.clone(), sdp })
            .is_err()
        {
            self.close_app(&id, Some(request::INTERRUPTED.into()), true).await;
            return Err(unavailable(request::INTERRUPTED));
        }
        let view = &mut self.apps.windows[index].session.view;
        view.offer_sdp = None;
        view.state = WindowState::Ready;
        self.publish_app(&self.apps.windows[index].session.view);
        Ok(())
    }

    pub(super) async fn app_visibility(&mut self, id: String, visible: bool, focused: bool) {
        let Some(index) = self.apps.index(&id) else {
            return;
        };
        let app = &mut self.apps.windows[index];
        let view = &app.session.view;
        if view.direction != WindowDirection::Viewer
            || view.state != WindowState::Ready
            || app.visibility == Some((visible, focused))
        {
            return;
        }
        let peer = view.peer;
        // Store intent before posting. Recovery must replay the latest
        // visibility (in particular a restore), not the last successful send.
        // A window that is told to go away can still report itself visible once.
        if app.viewed(visible, focused) && std::mem::take(&mut app.session.view.minimized) {
            let view = app.session.view.clone();
            self.publish_app(&view);
        }
        if self.apps.recovery.is_none()
            && self
                .streams
                .send(peer, &Action::AppVisibility { id, visible, focused })
                .is_err()
        {
            self.interrupted_control().await;
        }
    }
    pub(super) async fn app_size(&mut self, id: String, size: ViewerSize) {
        let Some(index) = self.apps.index(&id) else {
            return;
        };
        let session = &mut self.apps.windows[index].session;
        if session.view.direction != WindowDirection::Viewer || session.viewer == Some(size) {
            return;
        }
        session.viewer = Some(size);
        if self.apps.recovery.is_none()
            && self
                .streams
                .send(session.view.peer, &Action::ViewerSize { id, size })
                .is_err()
        {
            self.interrupted_control().await;
        }
    }
    pub(super) fn tell_app_places(&mut self, monitors: &[DisplayInfo]) {
        for app in &mut self.apps.windows {
            let Some(place) = app.session.new_place(monitors) else {
                continue;
            };
            let view = &mut app.session.view;
            view.place = Some(place.clone());
            if self.apps.recovery.is_none() {
                // A source of an earlier version has no use for it.
                let id = view.id.clone();
                let _ = self.streams.send(view.peer, &Action::ViewerPlace { id, place });
            }
        }
    }
    // The input thread has already cleared its key/button ledgers and
    // stopped posting. Disarm each remote input target before reinstalling
    // only the currently focused, still authorized viewer on the new channel.
    pub(super) fn recover_app_input(&mut self) {
        if self.apps.recovery.is_some() {
            return;
        }
        tracing::warn!(
            count = self.apps.windows.len(),
            "resetting independent input after queue pressure"
        );
        for app in &mut self.apps.windows {
            let s = &mut app.session;
            s.drag.finish(Instant::now());
            if s.view.direction == WindowDirection::Source {
                s.input_active = false;
                if let Some(input) = self.handle.input.upgrade() {
                    input.send(InputCommand::WindowShareRelease {
                        session_id: s.view.id.clone(),
                    });
                }
                continue;
            }
            if s.view.state != WindowState::Ready {
                continue;
            }
            let visible = app.visibility.is_none_or(|v| v.0);
            let id = s.view.id.clone();
            if self
                .streams
                .send(
                    s.view.peer,
                    &Action::AppVisibility {
                        id,
                        visible,
                        focused: false,
                    },
                )
                .is_ok()
            {
                app.visibility = Some((visible, false));
            }
        }
        let catalog = lock(&self.handle.catalog);
        if let Some((peer, surface)) = catalog.live_focus() {
            let id = surface.session_id.clone();
            if let Some(index) = self.apps.index(&id)
                && let Some(input) = self.handle.input.upgrade()
                && self
                    .streams
                    .send(
                        peer,
                        &Action::AppVisibility {
                            id,
                            visible: true,
                            focused: true,
                        },
                    )
                    .is_ok()
            {
                self.apps.windows[index].visibility = Some((true, true));
                input.send(InputCommand::WindowShareSurface { peer, surface });
            }
        }
    }

    pub(super) async fn app_output(&mut self, peer: DeviceId, input: WindowInput) {
        if self.apps.recovery.is_some() {
            return;
        }
        let Some(index) = self.apps.index(&input.session_id) else {
            return;
        };
        if !input.valid() {
            tracing::warn!("invalid independent input dropped");
            return;
        }
        let events = self.apps.windows[index]
            .session
            .viewer_input(self.node.id(), peer, input, Instant::now());
        for event in events.into_iter().flatten() {
            self.send_app_input(peer, event).await;
        }
    }

    async fn send_app_input(&mut self, peer: DeviceId, input: WindowInput) {
        if self.apps.recovery.is_some() {
            return;
        }
        let action = Action::Input { input };
        if self.streams.send(peer, &action).is_err() {
            tracing::warn!(slot=?independent_slot(action.id()),"independent input post failed");
            self.interrupted_control().await;
        }
    }

    pub(super) async fn app_tails(&mut self) {
        let now = Instant::now();
        let mut tails = vec![];
        for w in &mut self.apps.windows {
            if let Some(input) = w.session.viewer_tail(now) {
                tails.push((w.session.view.peer, input));
            }
        }
        for (peer, input) in tails {
            self.send_app_input(peer, input).await;
        }
    }

    pub(super) async fn app_receive(&mut self, peer: DeviceId, action: Action) {
        if let Action::AppOffer {
            id,
            window,
            geometry,
            sdp,
            held,
        } = action
        {
            if self.retired.contains(&id) {
                return;
            }
            let refused = self.conflict(peer, WindowDirection::Viewer, false).or_else(|| {
                let limit = self.streams.window_groups(peer, false);
                let accepted = self.apps.recovery.is_none()
                    && self.streams.independent(peer, false)
                    && self.apps.accept_offer(peer, &id, sdp.is_some(), limit);
                (!accepted).then_some(BUSY)
            });
            if let Some(reason) = refused {
                let _ = self.streams.send(
                    peer,
                    &Action::Close {
                        id,
                        reason: Some(reason.into()),
                    },
                );
                return;
            }
            let view = WindowSession {
                id,
                peer,
                source_window: window,
                geometry,
                direction: WindowDirection::Viewer,
                state: if sdp.is_some() {
                    WindowState::Connecting
                } else {
                    WindowState::Ready
                },
                offer_sdp: sdp,
                error: None,
                display: false,
                source_display_key: None,
                place: None,
                held,
                released: None,
                icon: None,
                minimized: false,
                show_in: None,
                interrupted: false,
            };
            self.bind(peer);
            self.publish_app(&view);
            self.apps.windows.push(App::new(view));
            return;
        }
        let id = action.id().to_owned();
        // Re-send a close lost during the outage. An absent sibling must
        // not hold up confirmed windows until the whole deadline expires.
        if matches!(action, Action::AppResume { reply: false, .. })
            && self.apps.peer() == Some(peer)
            && self.apps.bound.is_some()
            && self.apps.bound == self.streams.resume_peer(peer)
            && (self.retired.contains(&id) || lock(&self.handle.catalog).blocked(&id))
        {
            let _ = self.streams.send(peer, &Action::Close { id, reason: None });
            return;
        }
        let Some(index) = self.apps.index(&id) else {
            return;
        };
        let v = &self.apps.windows[index].session.view;
        if v.peer != peer || !lock(&self.handle.catalog).accepts(&id) {
            return;
        }
        let sending = v.direction == WindowDirection::Source;
        if !self.streams.independent(peer, sending) {
            return;
        }
        match action {
            Action::AppResume { ticket, reply, .. } => self.confirm_window(index, ticket, reply),
            Action::Input { .. } if self.apps.recovery.is_some() => {}
            #[cfg(any(target_os = "macos", windows))]
            Action::AppVisibility { visible, focused, .. } if self.apps.recovery.is_some() && sending => {
                let app = &mut self.apps.windows[index];
                app.minimized.back |= app.viewed(visible, focused);
            }
            Action::Close { reason, .. } => {
                tracing::info!(slot=?independent_slot(&id),failed=reason.is_some(),"remote independent window close");
                self.close_app(&id, reason, false).await;
            }
            Action::AppReleased { .. } if !sending && v.held.is_some() => {
                // The window comes to the front now. Windows lets it only with this grant.
                #[cfg(windows)]
                if let Err(error) = crate::backend::foreground::allow_interface() {
                    tracing::info!(%error, "the interface may not come to the front");
                }
                let app = &mut self.apps.windows[index];
                app.let_go(|| self.node.input_backend().cursor_position().ok());
                let view = app.session.view.clone();
                self.publish_app(&view);
            }
            Action::AppMinimized { .. } if !sending => {
                let view = &mut self.apps.windows[index].session.view;
                view.minimized = true;
                let view = view.clone();
                self.publish_app(&view);
            }
            Action::AppIcon { png, .. } if !sending => {
                let view = &mut self.apps.windows[index].session.view;
                view.icon = Some(png.into());
                let view = view.clone();
                self.publish_app(&view);
            }
            Action::Geometry {
                geometry,
                source_display_key: None,
                ..
            } if !sending && v.geometry == geometry && geometry.rtp_timestamp.is_some() => {
                // Recheck the current pointer after the source revalidated a
                // temporarily missing window. Never replay a click or a key.
                let state = lock(&self.handle.catalog);
                if !state.suspended
                    && let Some((owner, surface)) = state.live_focus()
                    && owner == peer
                    && surface.session_id == id
                {
                    self.input(InputCommand::WindowShareSurface { peer, surface });
                }
            }
            Action::Geometry {
                geometry,
                source_display_key: None,
                ..
            } if !sending && geometry_newer(v.geometry, geometry) => {
                let s = &mut self.apps.windows[index].session;
                s.view.source_window.rect = geometry.rect;
                s.view.geometry = geometry;
                self.input(InputCommand::WindowShareRelease { session_id: id });
                self.publish_app(&self.apps.windows[index].session.view);
            }
            #[cfg(any(target_os = "macos", windows))]
            action if sending => self.app_control(index, action).await,
            _ => {}
        }
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    pub(super) async fn open_apps(&mut self, _peer: DeviceId) -> ApiResult<WindowSession> {
        Err(unavailable(UNSUPPORTED))
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    pub(super) async fn send_app(&mut self, _peer: DeviceId, _id: u32, _pid: i32) -> ApiResult<()> {
        Err(unavailable(UNSUPPORTED))
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    pub(super) async fn poll_apps(&mut self) {}
    #[cfg(not(any(target_os = "macos", windows)))]
    pub(super) async fn window_drag(&mut self, _event: WindowDragEvent) {}
}

#[cfg(test)]
mod tests {
    use super::*;
    const PC: DeviceId = DeviceId([6; 32]);
    fn slot(slot: usize) -> WindowSession {
        let id = format!("af{:022x}000001a{slot}", 54);
        let mut s = placeholder(PC, id, "Trial", WindowDirection::Viewer);
        s.display = false;
        s.state = WindowState::Ready;
        s
    }
    fn surface(s: &WindowSession, focused: bool) -> WindowSurface {
        WindowSurface {
            session_id: s.id.clone(),
            content_rect: s.geometry.rect,
            geometry_revision: 1,
            focused,
            visible: true,
            media_ready: true,
            covered: false,
        }
    }
    #[test]
    fn only_one_offer_with_sdp_per_group_and_one_window_per_slot() {
        let mut desk = Desk::default();
        assert!(!desk.accept_offer(PC, &slot(1).id, false, 1));
        assert!(desk.accept_offer(PC, &slot(0).id, true, 1));
        desk.windows.push(App::new(slot(0)));
        assert!(!desk.accept_offer(PC, &slot(0).id, false, 1));
        assert!(!desk.accept_offer(PC, &slot(1).id, true, 1));
        assert!(!desk.accept_offer(DeviceId([8; 32]), &slot(2).id, false, 1));
        assert!(!desk.accept_offer(PC, &format!("af{:022x}000001a1", 77), false, 1));
        for i in 1..4 {
            let view = slot(i);
            assert!(desk.accept_offer(PC, &view.id, false, 1));
            let action = Action::AppOffer {
                id: view.id.clone(),
                window: view.source_window.clone(),
                geometry: view.geometry,
                sdp: None,
                held: None,
            };
            assert_eq!(wire::decode(wire::encode(&action).unwrap()).unwrap(), action);
            desk.windows.push(App::new(view));
        }
        assert!(!desk.accept_offer(PC, &slot(4).id, false, 1));
        desk.windows.remove(0);
        let new = format!("af{:022x}000002a0", 54);
        assert!(desk.accept_offer(PC, &new, false, 1));
        assert_ne!(new, slot(0).id);
    }
    #[test]
    fn another_connection_requires_consent_and_retains_siblings_with_the_same_slot() {
        let mut desk = Desk::default();
        for i in 0..WINDOW_SLOTS {
            desk.windows.push(App::new(slot(i)));
        }
        let mut fifth = slot(0);
        fifth.id = format!("af{:022x}000001a0", 77);
        assert!(!desk.accept_offer(PC, &fifth.id, true, 1));
        assert!(!desk.accept_offer(PC, &fifth.id, false, 2));
        assert!(!desk.accept_offer(DeviceId([9; 32]), &fifth.id, true, 2));
        assert!(desk.accept_offer(PC, &fifth.id, true, 2));
        desk.windows.push(App::new(fifth.clone()));
        assert!(!desk.accept_offer(PC, &fifth.id, true, 2));
        assert!(desk.accept_offer(PC, &format!("af{:022x}000002a1", 77), false, 2));
        let sixth = format!("af{:022x}000001a0", 78);
        assert!(!desk.accept_offer(PC, &sixth, true, 2));
        assert!(desk.accept_offer(PC, &sixth, true, 3));
        desk.windows.drain(..WINDOW_SLOTS);
        assert!(desk.index(&fifth.id).is_some());
        assert!(desk.index(&slot(0).id).is_none());
    }
    #[test]
    fn what_this_computer_gives_counts_only_for_the_limit_of_all_windows() {
        let mut desk = Desk::default();
        for i in 1..MAX_INDEPENDENT_WINDOWS {
            let mut given = slot(0);
            given.id = format!("af{i:022x}000001a0");
            given.direction = WindowDirection::Source;
            given.state = WindowState::Connecting;
            desk.windows.push(App::new(given));
        }
        assert!(desk.accept_offer(PC, &slot(0).id, true, 1));
        desk.windows.push(App::new(slot(0)));
        assert!(!desk.accept_offer(PC, &slot(1).id, false, 1));
        desk.windows.remove(0);
        assert!(desk.accept_offer(PC, &slot(1).id, false, 1));
    }
    #[test]
    fn the_extended_display_is_listed_beside_the_single_windows() {
        let (tx, _commands) = mpsc::channel(1);
        let handle = Handle {
            tx,
            snapshot: Default::default(),
            catalog: Default::default(),
            directions: Default::default(),
            input: Default::default(),
            surface_generation: Default::default(),
            surface_gate: Default::default(),
            wake: Default::default(),
        };
        let screen = placeholder(PC, "a".repeat(32), "Trial", WindowDirection::Source);
        lock(&handle.snapshot).publish(&screen, false);
        lock(&handle.catalog).publish(&slot(0));
        assert_eq!(handle.sessions(), [screen, slot(0)]);
    }
    #[test]
    fn the_place_of_the_release_is_there_exactly_when_the_window_left_the_hand() {
        let mut app = App::new(slot(0));
        let pointer = || Some(oink_foundation::Point::new(-640., 52.5));
        assert!(!app.let_go(pointer));
        assert_eq!(app.session.view.released, None);
        app.session.view.held = Some(0.25);
        assert!(app.let_go(pointer));
        let place = WindowRelease {
            x: -640.,
            y: 52.5,
            share: 0.25,
        };
        assert_eq!((app.session.view.held, app.session.view.released), (None, Some(place)));
        // A second release finds nothing in the hand and keeps the place.
        assert!(!app.let_go(|| None));
        assert_eq!(app.session.view.released, Some(place));
    }
    #[test]
    fn the_viewers_window_is_back_only_after_it_was_out_of_sight() {
        let mut app = App::new(slot(0));
        // The first report, and one that crosses with the message that the window is minimized.
        assert!(!app.viewed(true, true));
        assert!(!app.viewed(true, false));
        assert!(!app.viewed(false, false));
        assert!(app.viewed(true, false));
        assert!(!app.viewed(true, true));
        assert_eq!(app.visibility, Some((true, true)));
    }
    #[test]
    fn late_blur_and_close_do_not_retire_the_front_window() {
        let mut c = Catalog::default();
        let mut a = slot(0);
        let mut b = slot(1);
        c.publish(&a);
        c.publish(&b);
        assert!(c.focus(&surface(&a, true)));
        assert!(c.focus(&surface(&b, true)));
        assert!(!c.focus(&surface(&a, false)));
        c.stopping.push(a.id.clone());
        assert!(!c.accepts(&a.id));
        assert!(c.accepts(&b.id));
        a.state = WindowState::Closed;
        c.publish(&a);
        assert_eq!(c.focused.as_ref().map(|s| &s.session_id), Some(&b.id));
        assert_eq!(c.live_focus(), Some((PC, surface(&b, true))));
        assert_eq!(c.views(), std::slice::from_ref(&b));
        b.geometry.revision += 1;
        c.publish(&b);
        assert!(c.live_focus().is_none());
        assert!(c.focus(&surface(&b, true)));
        c.stopping.push(b.id);
        assert!(c.live_focus().is_none());
    }
    #[test]
    fn stopping_the_mac_host_blocks_every_slot_before_cleanup() {
        let given = |i| WindowSession {
            direction: WindowDirection::Source,
            ..slot(i)
        };
        let mut host = given(0);
        host.id = "0".repeat(32);
        host.source_window.id = u32::MAX;
        let mut shown = slot(0);
        shown.id = format!("af{:022x}000001a0", 77);
        let mut c = Catalog::default();
        c.publish(&host);
        c.publish(&shown);
        for i in 0..4 {
            c.publish(&given(i));
        }
        c.stopping.push(host.id);
        for i in 0..4 {
            assert!(!c.accepts(&slot(i).id));
        }
        // It comes from the other computer.
        assert!(c.accepts(&shown.id));
    }
}
