//! A control stream can reset without the paired peer or video connection
//! going away. Do not keep transmitting on an unconfirmed session.
use super::*;
use std::collections::HashSet;

const LIMIT: Duration = Duration::from_secs(8);
const RETRY: Duration = Duration::from_millis(500);

/// Single windows and an extended display wait for their lane in the same way.
pub(in crate::window_share) struct Recovery {
    pub(in crate::window_share) started: Instant,
    next: Instant,
    pub(in crate::window_share) ticket: String,
    pub(super) pending: HashSet<String>,
}

impl Recovery {
    pub(in crate::window_share) fn new(started: Instant, ticket: String, pending: HashSet<String>) -> Self {
        Self {
            started,
            next: started,
            ticket,
            pending,
        }
    }
    pub(in crate::window_share) fn acknowledge(&mut self, ticket: &str, id: &str) -> bool {
        self.ticket == ticket && self.pending.remove(id)
    }
    pub(in crate::window_share) fn due(&mut self, now: Instant) -> bool {
        if now < self.next {
            return false;
        }
        self.next = now + RETRY;
        true
    }
}

impl Owner {
    pub(super) fn end_recovery(&mut self) {
        self.apps.bound = None;
        self.apps.recovery = None;
        lock(&self.handle.catalog).suspended = false;
    }

    pub(in crate::window_share) async fn interrupted_control(&mut self) {
        if self.apps.recovery.is_some() || !self.apps.active() {
            return;
        }
        // Older peers do not know how to confirm a still-open subscription.
        let Some(ticket) = self.apps.bound.and_then(|_| session_id().ok()) else {
            self.close_apps(Some(request::INTERRUPTED.into()), false).await;
            return;
        };
        let now = Instant::now();
        lock(&self.handle.catalog).suspended = true;
        let mut pending = HashSet::new();
        let mut opening = Vec::new();
        for app in &mut self.apps.windows {
            // Viewer only. The release can get lost now, and a window must not hang on the pointer for ever.
            app.let_go(|| self.node.input_backend().cursor_position().ok());
            let s = &mut app.session;
            s.drag.finish(now);
            s.input_active = false;
            let id = s.view.id.clone();
            if let Some(input) = self.handle.input.upgrade() {
                input.send(InputCommand::WindowShareRelease { session_id: id.clone() });
            }
            #[cfg(any(target_os = "macos", windows))]
            {
                app.point = None;
                if let Some(sender) = self.apps.source.as_ref().and_then(|src| src.sender(&id))
                    && let Some(slot) = independent_slot(&id)
                {
                    sender.set_visible(slot, false);
                }
            }
            if s.view.state == WindowState::Ready {
                // Only the one that shows the window tells the person.
                s.view.interrupted = s.view.direction == WindowDirection::Viewer;
                pending.insert(id);
            } else {
                opening.push(id);
            }
        }
        for app in &self.apps.windows {
            self.publish_app(&app.session.view);
        }
        tracing::warn!(
            windows = pending.len(),
            "suspended independent window input and capture for control recovery"
        );
        self.apps.recovery = Some(Recovery::new(now, ticket, pending));
        // Incomplete SDP cannot be replayed onto a newly opened control lane.
        for id in opening {
            self.close_app(&id, Some(request::INTERRUPTED.into()), false).await;
        }
    }

    pub(super) fn confirm_window(&mut self, index: usize, ticket: String, reply: bool) {
        let view = &self.apps.windows[index].session.view;
        let peer = view.peer;
        if view.state != WindowState::Ready
            || self.apps.bound.is_none()
            || self.streams.resume_peer(peer) != self.apps.bound
        {
            return;
        }
        if reply {
            if let Some(state) = &mut self.apps.recovery
                && state.acknowledge(&ticket, &view.id)
            {
                self.update_wake.notify_one();
            }
        } else {
            // Only an existing, locally accepted id can reach this point.
            // A request never creates a session or replays an input event.
            let _ = self.streams.send(
                peer,
                &Action::AppResume {
                    id: view.id.clone(),
                    ticket,
                    reply: true,
                },
            );
            self.repeat_control(index);
        }
    }

    /// Viewer only: the size and the monitor of a picture, in case its source has missed them.
    pub(in crate::window_share) fn repeat_view(&mut self, view: &WindowSession, size: Option<ViewerSize>) {
        let (peer, id) = (view.peer, &view.id);
        if let Some(size) = size {
            let size = size.for_peer(self.streams.display_refresh(peer));
            let _ = self.streams.send(peer, &Action::ViewerSize { id: id.clone(), size });
        }
        if let Some(place) = view.place.clone() {
            let _ = self.streams.send(peer, &Action::ViewerPlace { id: id.clone(), place });
        }
    }

    fn repeat_control(&mut self, index: usize) {
        #[cfg(any(target_os = "macos", windows))]
        self.renew_picture(index);
        let app = &self.apps.windows[index];
        let (view, size) = (app.session.view.clone(), app.session.viewer);
        let (visible, focused) = app.visibility.unwrap_or((false, false));
        let control = if view.direction == WindowDirection::Source {
            Action::Geometry {
                id: view.id,
                geometry: view.geometry,
                source_display_key: None,
            }
        } else {
            self.repeat_view(&view, size);
            Action::AppVisibility {
                id: view.id,
                visible,
                focused,
            }
        };
        let _ = self.streams.send(view.peer, &control);
    }

    pub(super) async fn poll_recovery(&mut self, peer: DeviceId) {
        let now = Instant::now();
        let authorized =
            self.apps.bound.is_some() && self.streams.resume_peer(peer) == self.apps.bound && self.apps_agreed(peer);
        let Some(state) = self.apps.recovery.as_mut() else {
            return;
        };
        let expired = now.saturating_duration_since(state.started) >= LIMIT;
        if expired && (!authorized || (!state.pending.is_empty() && state.pending.len() == self.apps.windows.len())) {
            tracing::warn!("independent control recovery timed out");
            self.close_apps(Some(request::INTERRUPTED.into()), false).await;
            return;
        }
        if !authorized {
            return;
        }
        if !state.pending.is_empty() && !expired {
            if state.due(now) {
                for id in &state.pending {
                    if self
                        .streams
                        .send(
                            peer,
                            &Action::AppResume {
                                id: id.clone(),
                                ticket: state.ticket.clone(),
                                reply: false,
                            },
                        )
                        .is_err()
                    {
                        break;
                    }
                }
            }
            return;
        }
        // A window closed at the other end during the outage cannot confirm.
        // Remove only those windows and leave the confirmed ones running.
        let Some(state) = self.apps.recovery.take() else {
            return;
        };
        for id in state.pending {
            self.close_app(&id, Some(request::INTERRUPTED.into()), true).await;
        }
        if !self.apps.active() {
            return;
        }
        for index in 0..self.apps.windows.len() {
            self.apps.windows[index].session.view.interrupted = false;
            self.repeat_control(index);
            #[cfg(any(target_os = "macos", windows))]
            if self.apps.windows[index].session.view.direction == WindowDirection::Source {
                // Revalidate the original AX identity and current screen before
                // allowing capture or input again, even on an unchanged track.
                let app = &mut self.apps.windows[index];
                app.missing_since = Some(now);
                app.probe_at = now;
            }
        }
        let mut catalog = lock(&self.handle.catalog);
        catalog.suspended = false;
        if let Some((peer, surface)) = catalog.live_focus()
            && let Some(input) = self.handle.input.upgrade()
        {
            input.send(InputCommand::WindowShareSurface { peer, surface });
        }
        drop(catalog);
        for app in &self.apps.windows {
            self.publish_app(&app.session.view);
        }
        tracing::info!(
            windows = self.apps.windows.len(),
            elapsed_ms = state.started.elapsed().as_millis() as u64,
            "independent window control restored"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn confirmations_require_this_recovery_and_this_window() {
        let now = Instant::now();
        let mut state = Recovery::new(now, "a".repeat(32), ["alpha".into(), "beta".into()].into());
        assert!(state.due(now));
        assert!(!state.due(now + RETRY / 2));
        assert!(state.due(now + RETRY));
        assert!(!state.acknowledge(&"b".repeat(32), "alpha"));
        assert!(!state.acknowledge(&"a".repeat(32), "unknown"));
        assert!(state.acknowledge(&"a".repeat(32), "alpha"));
        assert!(!state.acknowledge(&"a".repeat(32), "alpha"));
        assert!(state.pending.contains("beta"));
    }

    #[test]
    fn a_resume_record_names_a_window_or_a_display_and_a_ticket() {
        let record = |id: &str, ticket: &str| Action::AppResume {
            id: id.into(),
            ticket: ticket.into(),
            reply: false,
        };
        for id in [format!("af{:022x}000001a0", 77), "a".repeat(32)] {
            let ask = record(&id, &"b".repeat(32));
            assert_eq!(wire::decode(wire::encode(&ask).unwrap()).unwrap(), ask);
            assert!(!record(&id, "stale").valid());
        }
        assert!(!record("../window", &"b".repeat(32)).valid());
    }
}
