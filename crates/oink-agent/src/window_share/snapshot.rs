//! The read side is also used to authorize native display positioning. A stop
//! or capture fault must withdraw the binding before the async cleanup runs.
use super::*;

#[derive(Debug, Default)]
pub(super) struct Snapshot {
    latest: Option<WindowSession>,
    stop_requested: bool,
    revoked: bool,
    source_requested_by_viewer: bool,
    request_revoked: bool,
}

impl Snapshot {
    pub(super) fn sessions(&self) -> Vec<WindowSession> {
        self.latest.iter().cloned().collect()
    }

    pub(super) fn outgoing_key(&self, view: &WindowSession, negotiated: bool) -> Option<String> {
        if !negotiated
            || self.revoked
            || view.state != WindowState::Ready
            || !view.display
            || view.direction != WindowDirection::Source
            || view.error.is_some()
            || !self
                .latest
                .as_ref()
                .is_some_and(|s| s.id == view.id && s.peer == view.peer && s.direction == WindowDirection::Source)
        {
            return None;
        }
        view.source_display_key.clone()
    }

    pub(super) fn publish(&mut self, view: &WindowSession, viewer_initiated: bool) -> WindowSession {
        if self.latest.as_ref().is_none_or(|s| s.id != view.id) {
            self.stop_requested = false;
            self.revoked = false;
            self.request_revoked = false;
            self.source_requested_by_viewer = viewer_initiated && view.direction == WindowDirection::Source;
        }
        let mut visible = view.clone();
        if self.revoked || !view.display || view.state != WindowState::Ready || view.error.is_some() {
            visible.source_display_key = None;
        }
        self.latest = Some(visible.clone());
        visible
    }

    pub(super) fn revoke(&mut self, id: &str) {
        if let Some(view) = self.latest.as_mut().filter(|s| s.id == id) {
            view.source_display_key = None;
            self.revoked = true;
        }
    }

    pub(super) fn revoke_request(&mut self, peer: DeviceId) -> Option<String> {
        if !self.source_requested_by_viewer || self.request_revoked {
            return None;
        }
        let view = self
            .latest
            .as_ref()
            .filter(|s| s.peer == peer && matches!(s.state, WindowState::Connecting | WindowState::Ready))?;
        let id = view.id.clone();
        self.request_revoked = true;
        self.revoke(&id);
        Some(id)
    }

    pub(super) fn request_revoked(&self) -> bool {
        self.request_revoked
    }

    pub(super) fn input_blocked(&self, id: &str) -> bool {
        self.revoked || self.latest.as_ref().is_none_or(|s| s.id != id)
    }

    pub(super) fn stop(&mut self, id: &str) -> ApiResult<bool> {
        let view = self
            .latest
            .as_ref()
            .filter(|s| s.id == id)
            .ok_or_else(|| state_error("Unknown window session"))?;
        if matches!(view.state, WindowState::Closed | WindowState::Failed) || self.stop_requested {
            return Ok(false);
        }
        self.stop_requested = true;
        self.revoke(id);
        Ok(true)
    }

    pub(super) fn stopping(&self, id: &str) -> bool {
        self.stop_requested && self.latest.as_ref().is_some_and(|s| s.id == id)
    }
}
