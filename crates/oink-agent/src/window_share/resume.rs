//! The control lane of a running extended display ends when the network stalls for two seconds. The
//! picture has a connection of its own, which lasts longer. So the display stays, with all windows
//! on it. Both computers let go of all input until each knows that the other one still has it.
use super::*;

/// The connection of the picture gives up after the same time.
pub(super) const LIMIT: Duration = Duration::from_secs(30);

/// What the viewer shows can be from before the interruption. Its clicks count again on the next
/// picture, as after a change of the size.
pub(super) fn renewed(geometry: WindowGeometry) -> WindowGeometry {
    WindowGeometry {
        revision: geometry.revision + 1,
        rtp_timestamp: None,
        ..geometry
    }
}

impl Owner {
    /// To be asked before a lost lane ends the display. False when there is nothing to wait for:
    /// it is not open yet, or the peer is of an earlier version and has closed it already.
    pub(super) fn await_lane(&mut self) -> bool {
        let Some(session) = self.session.as_mut().filter(|s| s.bound.is_some()) else {
            return false;
        };
        if session.recovery.is_some() {
            return true;
        }
        let Ok(ticket) = session_id() else {
            return false;
        };
        let (now, id) = (Instant::now(), session.view.id.clone());
        session.recovery = Some(Recovery::new(now, ticket, [id.clone()].into()));
        session.drag.finish(now);
        session.input_active = false;
        session.view.interrupted = true;
        self.input(InputCommand::WindowShareRelease { session_id: id });
        self.publish();
        tracing::warn!("extended display waits for its control lane");
        true
    }

    /// What ends the display now, if anything.
    pub(super) fn failure(&mut self) -> Option<&'static str> {
        let reason = self.access_failure()?;
        (reason != request::INTERRUPTED || !self.await_lane()).then_some(reason)
    }

    /// To be called after every event. Asks for the display as soon as the lane is back.
    pub(super) async fn check_display(&mut self) {
        let Some(session) = self.session.as_mut() else {
            return;
        };
        let Some(recovery) = session.recovery.as_mut() else {
            return;
        };
        let (peer, now) = (session.view.peer, Instant::now());
        let sending = session.view.direction == WindowDirection::Source;
        let back = self.streams.display_resume(peer, sending);
        // The picture would go on without the lane, even to a computer that has left the group.
        let group = self.node.link_config();
        if !group.is_ok_and(|group| group.applied().members.contains(&peer))
            || (back.is_some() && back != session.bound)
            || now.duration_since(recovery.started) >= LIMIT
        {
            self.close(Some(request::INTERRUPTED.into()), true).await;
        } else if back.is_some() && recovery.due(now) {
            let request = Action::AppResume {
                id: session.view.id.clone(),
                ticket: recovery.ticket.clone(),
                reply: false,
            };
            let _ = self.streams.send(peer, &request);
        }
    }

    /// The peer asks for the display or answers a request. Either way it still has it.
    pub(super) fn confirm_display(&mut self, peer: DeviceId, id: &str, ticket: &str, reply: bool) {
        let current = self.session.as_mut().filter(|s| s.view.id == id && s.view.peer == peer);
        let Some(session) = current else {
            // It has ended here, and there was no lane to say so.
            if !reply && self.retired.iter().any(|ended| ended == id) {
                let (id, reason) = (id.to_owned(), None);
                let _ = self.streams.send(peer, &Action::Close { id, reason });
            }
            return;
        };
        let sending = session.view.direction == WindowDirection::Source;
        if session.bound.is_none() || self.streams.display_resume(peer, sending) != session.bound {
            return;
        }
        if reply {
            let asked = session.recovery.as_mut();
            if !asked.is_some_and(|recovery| recovery.acknowledge(ticket, id)) {
                return;
            }
        } else {
            let answer = Action::AppResume {
                id: id.to_owned(),
                ticket: ticket.to_owned(),
                reply: true,
            };
            // The peer may have lost a lane that looked sound from here. It has let go of all input.
            if !self.await_lane() || self.streams.send(peer, &answer).is_err() {
                return;
            }
        }
        self.resume_display();
    }

    /// Repeats what the peer may have missed, and allows input again. The viewer's interface
    /// answers the new state with its surface.
    fn resume_display(&mut self) {
        let Some(session) = self.session.as_mut() else {
            return;
        };
        let Some(recovery) = session.recovery.take() else {
            return;
        };
        session.view.interrupted = false;
        let elapsed_ms = recovery.started.elapsed().as_millis() as u64;
        tracing::info!(elapsed_ms, "extended display goes on");
        let next = renewed(session.view.geometry);
        if session.view.direction == WindowDirection::Source
            && session.sender.as_ref().is_none_or(|sender| sender.resize(next).is_ok())
        {
            session.view.geometry = next;
        }
        let (view, size) = (session.view.clone(), session.viewer);
        if view.direction == WindowDirection::Source {
            // The canvas may have changed meanwhile.
            self.resize_deadline = Some(tokio::time::Instant::now() + RESIZE_SETTLE);
            self.send_geometry(view.peer, view.id, view.geometry);
        } else {
            self.repeat_view(&view, size);
        }
        self.publish();
    }
}
