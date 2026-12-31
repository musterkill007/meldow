//! A viewer can ask for a display. Only the source chooses the display,
//! starts capture and authorizes return input. Requests carry no screen ID.
use super::*;

pub(super) const UNSUPPORTED: &str =
    "display_request_unsupported: select a connected computer that supports display requests";
pub(super) const BUSY: &str = "display_request_busy: another display session is already active";
pub(super) const DENIED: &str =
    "display_request_denied: allow this viewer in the source computer's display sharing settings";
pub(super) const REVOKED: &str = "display_request_revoked: the source stopped sharing with this viewer";
pub(super) const PAUSED: &str = "display_source_paused: resume screen sharing on the source computer";
pub(super) const INTERRUPTED: &str = "display_request_interrupted: the direct connection was interrupted";
pub(super) const TIMEOUT: &str = "display_request_timeout: the display did not connect in time";
#[cfg(any(not(windows), test))]
const RECORDING: &str = "screen_recording_permission_required: allow Meldow to record the screen on the Mac";

/// Read-only: a peer's request can never make macOS ask for the permission.
#[cfg(target_os = "macos")]
pub(crate) use oink_video::access as recording;
/// Windows needs no permission for it.
#[cfg(windows)]
pub(super) mod recording {
    pub(in crate::window_share) fn allowed() -> bool {
        true
    }
}
#[cfg(not(any(windows, target_os = "macos")))]
pub(crate) mod recording {
    pub(crate) fn allowed() -> bool {
        false
    }
    pub(crate) fn refresh() -> bool {
        false
    }
}

/// The switch may have been turned on since the last answer. Look once more
/// before a refusal. Call this off the async workers: it can start a process.
#[cfg(not(windows))]
fn recording_allowed() -> bool {
    recording::allowed() || recording::refresh()
}

fn preflight(allowed: bool, check: impl FnOnce() -> Result<(), String>) -> Result<(), String> {
    if !allowed {
        return Err(REVOKED.into());
    }
    check()
}

/// A click on the source needs no peer grant. Both initiation paths
/// require the same locally authorized system configuration.
pub(super) fn verify_local_source(_node: &Node) -> Result<(), String> {
    #[cfg(windows)]
    return crate::display_driver::verify_source(_node);
    #[cfg(not(windows))]
    if !recording_allowed() {
        return Err(RECORDING.into());
    }
    #[cfg(not(windows))]
    Ok(())
}

pub(super) fn verify_remote_source(node: &Node, peer: DeviceId) -> Result<(), String> {
    if source_paused(node) {
        return Err(PAUSED.into());
    }
    preflight(node.allows_display_request(peer), || verify_local_source(node))
}

pub(super) fn source_paused(node: &Node) -> bool {
    // Require a live group before any source, including a local click, can
    // begin capture. A backend in teardown cannot vouch for the pause state.
    let Ok(config) = node.link_config() else { return true };
    let state = config.applied();
    state.paused || state.emergency || !lock(&node.inner.config).settings.screen_shared
}

pub(super) fn peer_paused(node: &Node, peer: DeviceId) -> bool {
    let Ok(config) = node.link_config() else { return false };
    let members = config.members();
    let Some(member) = members.members.iter().find(|m| m.device == peer && m.online) else {
        return false;
    };
    config.applied().owners.get(&peer).is_some_and(|p| !p.screen_shared)
        || member
            .facts
            .as_ref()
            .and_then(|f| f.pause().ok().flatten())
            .is_some_and(|p| p.paused() == Ok(true))
}

fn source_error(
    revoked: bool,
    paused: bool,
    connected: bool,
    authorized: impl FnOnce() -> bool,
) -> Option<&'static str> {
    if revoked {
        Some(REVOKED)
    } else if paused {
        // allows_display_request also checks sharing and pause. Check the
        // switch first so a temporary pause is never mistaken for lost consent.
        Some(PAUSED)
    } else if !connected {
        Some(INTERRUPTED)
    } else if !authorized() {
        Some(REVOKED)
    } else {
        None
    }
}

impl Handle {
    /// Only direct, negotiated sources can be asked for a display.
    pub fn display_sources(&self) -> Vec<DeviceId> {
        lock(&self.directions)
            .iter()
            .filter(|row| row.show == DisplayAvailability::Available)
            .map(|row| row.peer.0)
            .collect()
    }

    pub fn request_display(&self, peer: DeviceId) -> ApiResult<WindowSession> {
        if !self.display_sources().contains(&peer) {
            return Err(ApiError::Unsupported {
                message: UNSUPPORTED.into(),
            });
        }
        self.request(|reply| Command::RequestDisplay { peer, reply })
    }

    /// Called after the source owner withdraws a grant. Release held input and
    /// withdraw the binding even when the command queue or native work is busy.
    pub(crate) fn revoke_display_request(&self, peer: DeviceId) {
        let revoked = lock(&self.snapshot).revoke_request(peer);
        if let Some(session_id) = revoked {
            if let Some(input) = self.input.upgrade() {
                input.send(InputCommand::WindowShareRelease { session_id });
            }
            self.wake.notify_one();
        }
    }
}

impl Session {
    pub(super) fn pending_offer(&self) -> bool {
        self.viewer_initiated
            && self.view.direction == WindowDirection::Viewer
            && self.view.state == WindowState::Connecting
            && self.view.offer_sdp.is_none()
    }

    pub(super) fn accept_requested_offer(
        &mut self,
        peer: DeviceId,
        id: &str,
        window: WindowInfo,
        geometry: WindowGeometry,
        sdp: String,
    ) -> bool {
        if !self.pending_offer() || self.view.id != id || self.view.peer != peer {
            return false;
        }
        self.view.source_window = window;
        self.view.geometry = geometry;
        self.view.offer_sdp = Some(sdp);
        self.opened = Instant::now();
        true
    }
}

impl Owner {
    pub(super) fn request_display(&mut self, peer: DeviceId) -> ApiResult<WindowSession> {
        if let Some(reason) = self.conflict(peer, WindowDirection::Viewer, true) {
            return Err(state_error(reason));
        }
        if !self.streams.display_source(peer) {
            return Err(unavailable(INTERRUPTED));
        }
        let id = session_id()?;
        let mut view = placeholder(peer, id.clone(), &self.node.device_name(peer), WindowDirection::Viewer);
        view.show_in = self.wanted_monitor(peer);
        self.streams
            .send(peer, &Action::RequestDisplay { id })
            .map_err(|_| unavailable(INTERRUPTED))?;
        self.session = Some(Session::new(view.clone(), true));
        self.publish();
        Ok(view)
    }

    pub(super) async fn accept_request(&mut self, peer: DeviceId, id: String) {
        // A retransmission of the live request cannot replace or cancel it.
        if self
            .session
            .as_ref()
            .is_some_and(|s| s.view.peer == peer && s.view.id == id)
        {
            return;
        }
        let reason = if !self.streams.can_give(peer) || !self.streams.display_request(peer) {
            UNSUPPORTED
        } else if self.retired.contains(&id) {
            INTERRUPTED
        } else if source_paused(&self.node) {
            PAUSED
        } else if !self.streams.source_supported() {
            crate::display_driver::UNSUPPORTED
        } else if !self.node.allows_display_request(peer) {
            DENIED
        } else if let Some(reason) = self.conflict(peer, WindowDirection::Source, true) {
            reason
        } else if self.begin(peer, Some(id.clone())).await.is_ok() {
            return;
        } else if source_paused(&self.node) {
            PAUSED
        } else {
            INTERRUPTED
        };
        let _ = self.streams.send(
            peer,
            &Action::Close {
                id,
                reason: Some(reason.into()),
            },
        );
    }

    pub(super) fn access_failure(&self) -> Option<&'static str> {
        let session = self.session.as_ref()?;
        let view = &session.view;
        if !view.display {
            return None;
        }
        // While the lane is away nothing but what happens here is known.
        let asks = session.viewer_initiated && session.recovery.is_none();
        let connected = !asks || self.streams.display_request(view.peer);
        if view.direction == WindowDirection::Source {
            let revoked = session.viewer_initiated && lock(&self.handle.snapshot).request_revoked();
            return source_error(revoked, source_paused(&self.node), connected, || {
                !asks || self.node.allows_display_request(view.peer)
            });
        } else if peer_paused(&self.node, view.peer) {
            // The peer's control stream can close before its final Close.
            return Some(PAUSED);
        }
        if !connected {
            return Some(INTERRUPTED);
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn view(direction: WindowDirection) -> WindowSession {
        placeholder(DeviceId([4; 32]), "a".repeat(32), "Mac", direction)
    }

    #[test]
    fn source_pause_and_grant_withdrawal_are_distinct_from_link_failure() {
        assert_eq!(source_error(false, true, true, || false), Some(PAUSED));
        assert_eq!(source_error(false, true, false, || true), Some(PAUSED));
        assert_eq!(source_error(true, true, true, || true), Some(REVOKED));
        assert_eq!(source_error(true, false, true, || true), Some(REVOKED));
        assert_eq!(source_error(false, false, true, || false), Some(REVOKED));
        assert_eq!(source_error(false, false, false, || false), Some(INTERRUPTED));
        assert_eq!(source_error(false, false, true, || true), None);
    }

    #[test]
    fn remote_source_requires_existing_consent_before_any_capture_preflight() {
        assert_eq!(
            preflight(false, || panic!("access withdrawn before preflight")),
            Err(REVOKED.into())
        );
        for failure in [
            RECORDING,
            crate::display_driver::FAILED,
            crate::display_driver::UNCONFIRMED,
        ] {
            assert_eq!(preflight(true, || Err(failure.into())), Err(failure.into()));
        }
        assert_eq!(preflight(true, || Ok(())), Ok(()));
    }

    #[test]
    fn pending_viewer_requires_its_own_peer_id_and_first_offer() {
        let original = view(WindowDirection::Viewer);
        let mut pending = Session::new(original.clone(), true);
        assert!(pending.pending_offer());
        assert!(pending.view.offer_sdp.is_none());
        assert_eq!(pending.view.state, WindowState::Connecting);
        let offer = |session: &mut Session, peer, id: &str| {
            let mut geometry = original.geometry;
            geometry.revision += 1;
            session.accept_requested_offer(peer, id, original.source_window.clone(), geometry, "v=0\r\n".into())
        };
        assert!(!offer(&mut pending, DeviceId([8; 32]), &original.id));
        assert!(!offer(&mut pending, original.peer, &"b".repeat(32)));
        assert_eq!(pending.view, original);
        assert!(offer(&mut pending, original.peer, &original.id));
        assert_eq!(pending.view.offer_sdp.as_deref(), Some("v=0\r\n"));
        assert_eq!(pending.view.geometry.revision, 2);
        assert!(!pending.pending_offer());
        assert!(!offer(&mut pending, original.peer, &original.id));
        let mut source = Session::new(view(WindowDirection::Source), true);
        assert!(!offer(&mut source, original.peer, &original.id));
        assert!(source.view.offer_sdp.is_none());
    }

    #[tokio::test]
    async fn revocation_interrupts_only_a_viewer_initiated_source_even_with_a_full_command_queue() {
        let (tx, _rx) = mpsc::channel(1);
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
        let mut source = view(WindowDirection::Source);
        source.state = WindowState::Ready;
        source.source_display_key = Some("12345678-90AB-CDEF-0123-456789ABCDEF".into());
        assert!(
            handle
                .tx
                .try_send(Command::Answered {
                    id: source.id.clone(),
                    result: Ok(()),
                })
                .is_ok()
        );
        lock(&handle.snapshot).publish(&source, false);
        handle.revoke_display_request(source.peer);
        assert_eq!(handle.sessions(), vec![source.clone()]);
        source.id = "b".repeat(32);
        lock(&handle.snapshot).publish(&source, true);
        handle.revoke_display_request(DeviceId([8; 32]));
        assert_eq!(handle.sessions(), vec![source.clone()]);
        handle.revoke_display_request(source.peer);
        assert_eq!(handle.sessions()[0].source_display_key, None);
        assert!(lock(&handle.snapshot).input_blocked(&source.id));
        assert!(lock(&handle.snapshot).request_revoked());
        assert!(
            lock(&handle.snapshot)
                .publish(&source, true)
                .source_display_key
                .is_none()
        );
        tokio::time::timeout(Duration::from_millis(100), handle.wake.notified())
            .await
            .unwrap();

        let mut next = view(WindowDirection::Source);
        next.id = "c".repeat(32);
        lock(&handle.snapshot).publish(&next, true);
        assert!(!lock(&handle.snapshot).request_revoked());
        handle.revoke_display_request(next.peer);
        assert!(lock(&handle.snapshot).request_revoked());
        next.state = WindowState::Ready;
        next.source_display_key = source.source_display_key;
        assert!(lock(&handle.snapshot).publish(&next, true).source_display_key.is_none());
    }
}
