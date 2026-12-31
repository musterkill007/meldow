//! The monitor of the viewer's computer that shows an extended display. The person moves the
//! picture to another one, and the next one opens there.
use super::*;

/// macOS and Windows move a window away from a monitor that goes. This computer may hear of the
/// monitor only two seconds later.
const SETTLED: Duration = Duration::from_secs(3);

const UNSUPPORTED: &str = "display_move_unsupported: update Meldow on the computer that shows the picture";
pub(super) const MISSING: &str = "display_monitor_missing: choose a monitor that is connected";

/// Tells a picture that the person has moved from one that the system had to put elsewhere.
#[derive(Default)]
pub(super) struct Stand {
    at: Option<String>,
    moved: Option<(String, Instant)>,
    /// When the system last said that its monitors have changed.
    changed: Option<Instant>,
}

impl Stand {
    /// The picture stands here from now on. What counts is a move away from here.
    pub(super) fn begin(&mut self, shown: &str) {
        self.at = Some(shown.to_owned());
        self.moved = None;
    }

    /// To be asked after every change and once in a while. True once for every monitor that the
    /// person has moved the picture to. Where it began is no wish of theirs, and only the system
    /// takes it from a monitor that is gone.
    fn moved_by_hand(&mut self, monitors: &[DisplayInfo], shown: &str, now: Instant) -> bool {
        let settling = self.changed.is_some_and(|at| now.duration_since(at) < SETTLED);
        let from = self.at.as_deref().filter(|at| *at != shown);
        if settling || from.is_none_or(|from| bounds(monitors, from).is_none()) {
            self.begin(shown);
            return false;
        }
        let same = self.moved.take().filter(|(to, _)| to == shown);
        let since = same.map_or(now, |(_, since)| since);
        if now.duration_since(since) < SETTLED {
            self.moved = Some((shown.to_owned(), since));
            return false;
        }
        self.begin(shown);
        true
    }
}

pub(super) fn bounds(displays: &[DisplayInfo], monitor: &str) -> Option<WindowRect> {
    let bounds = displays.iter().find(|display| display.key == monitor)?.bounds;
    Some(WindowRect {
        x: bounds.x,
        y: bounds.y,
        width: bounds.w,
        height: bounds.h,
    })
}

impl Node {
    fn display_monitor(&self, peer: DeviceId) -> Option<String> {
        let config = lock(&self.inner.config);
        config.settings.display_monitors.get(&peer.to_string()).cloned()
    }

    fn remember_display_monitor(&self, peer: DeviceId, monitor: String) -> anyhow::Result<()> {
        let _gate = self.owner_gate();
        if self.display_monitor(peer).as_ref() == Some(&monitor) {
            return Ok(());
        }
        self.update_settings(|settings| {
            settings.display_monitors.insert(peer.to_string(), monitor);
        })
    }
}

impl Handle {
    /// Moves the picture of the running extended display to another monitor of the computer that
    /// shows it. Both computers can ask for it.
    pub fn show_on(&self, id: String, monitor: String) -> ApiResult<()> {
        if !valid_session_id(&id) || !valid_monitor_key(&monitor) {
            return Err(invalid("Invalid monitor"));
        }
        self.request(|reply| Command::ShowOn { id, monitor, reply })
    }
}

impl Owner {
    pub(super) fn show_on(&mut self, id: String, monitor: String) -> ApiResult<()> {
        let view = self.session.as_ref().map(|session| &session.view);
        let Some(view) = view.filter(|view| view.id == id && view.state == WindowState::Ready) else {
            return Err(unavailable(request::INTERRUPTED));
        };
        if view.direction == WindowDirection::Viewer {
            return self.choose_monitor(monitor, true);
        }
        let peer = view.peer;
        if self.streams.extends(peer) && !self.streams.show_on(peer) {
            return Err(unavailable(UNSUPPORTED));
        }
        let sent = self.streams.send(peer, &Action::ShowOn { id, monitor });
        sent.map_err(|_| unavailable(request::INTERRUPTED))
    }

    /// Viewer only: the person wants the picture on this monitor, now and the next time. See
    /// [`ShowIn::here`].
    pub(super) fn choose_monitor(&mut self, monitor: String, here: bool) -> ApiResult<()> {
        let own = self.node.link_config()?.local_displays();
        let Some(area) = bounds(&own.displays, &monitor) else {
            return Err(unavailable(MISSING));
        };
        let session = self.session.as_mut();
        let Some(session) = session.filter(|s| s.view.direction == WindowDirection::Viewer) else {
            return Err(unavailable(request::INTERRUPTED));
        };
        let view = &mut session.view;
        tracing::info!(%monitor, here, "extended display is to move to a monitor");
        let (peer, before) = (view.peer, view.show_in.take());
        let there = view.place.as_ref().is_some_and(|place| place.monitor == monitor);
        if let Some(place) = &view.place {
            // A drag from just before is no wish any more.
            session.stand.begin(&place.monitor);
        }
        if before.is_some() {
            // An earlier wish may have failed. Only a change tells the viewer of the next one.
            self.publish();
        }
        if !there && let Some(session) = self.session.as_mut() {
            session.view.show_in = Some(ShowIn { area, here });
            self.publish();
        }
        self.remember_monitor(peer, monitor);
        Ok(())
    }

    /// Where the extended display of `peer` is to open, if the person has moved one here before
    /// and that monitor is there.
    pub(super) fn wanted_monitor(&self, peer: DeviceId) -> Option<ShowIn> {
        let monitor = self.node.display_monitor(peer)?;
        let area = bounds(&self.node.link_config().ok()?.local_displays().displays, &monitor)?;
        Some(ShowIn { area, here: false })
    }

    fn remember_monitor(&self, peer: DeviceId, monitor: String) {
        let node = self.node.clone();
        // Pointer input for the picture passes through this task. Keep it off the disk.
        tokio::task::spawn_blocking(move || {
            if let Err(error) = node.remember_display_monitor(peer, monitor) {
                tracing::warn!(%error, "the monitor of an extended display was not remembered");
            }
        });
    }

    /// The system says that its monitors have changed. It may have moved the picture before that,
    /// or do so now. A monitor that was away for a moment only is in the list as before.
    pub(super) fn monitors_changed(&mut self) {
        if let Some(session) = self.session.as_mut() {
            session.stand.changed = Some(Instant::now());
        }
        self.tell_places();
    }

    /// Viewer only: remembers a monitor to which the person has moved the picture.
    pub(super) fn note_monitor(&mut self) {
        let Ok(own) = self.node.link_config().map(|group| group.local_displays()) else {
            return;
        };
        let Some(session) = self
            .session
            .as_mut()
            .filter(|s| s.view.direction == WindowDirection::Viewer)
        else {
            return;
        };
        let Some(place) = &session.view.place else {
            return;
        };
        if session
            .stand
            .moved_by_hand(&own.displays, &place.monitor, Instant::now())
        {
            let (peer, monitor) = (session.view.peer, place.monitor.clone());
            tracing::info!(%monitor, "extended display moved to another monitor");
            self.remember_monitor(peer, monitor);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LAPTOP: &str = "laptop";
    const OUTER: &str = "outer";

    struct Desk {
        stand: Stand,
        monitors: Vec<DisplayInfo>,
        now: Instant,
    }

    impl Desk {
        fn new() -> Self {
            Self {
                stand: Stand::default(),
                monitors: [LAPTOP, OUTER].map(|key| super::super::tests::monitor(key, 0.)).into(),
                now: Instant::now(),
            }
        }

        /// The system says that a monitor has gone or come, or has another size or place.
        fn changes(&mut self) {
            self.stand.changed = Some(self.now);
        }

        /// The picture is on `shown`, and time goes on for `ms` milliseconds.
        fn shows(&mut self, shown: &str, ms: u64) -> Vec<String> {
            let end = self.now + Duration::from_millis(ms);
            let mut wishes = Vec::new();
            loop {
                if self.stand.moved_by_hand(&self.monitors, shown, self.now) {
                    wishes.push(shown.to_owned());
                }
                if self.now >= end {
                    return wishes;
                }
                self.now += Duration::from_millis(500);
            }
        }
    }

    #[test]
    fn a_picture_that_stays_where_the_person_moved_it_is_a_wish_once() {
        let mut desk = Desk::new();
        assert!(desk.shows(LAPTOP, 20_000).is_empty(), "it only opened here");
        assert!(desk.shows(OUTER, 2_500).is_empty(), "too early to tell");
        assert_eq!(desk.shows(OUTER, 20_000), [OUTER]);
        assert_eq!(desk.shows(LAPTOP, 20_000), [LAPTOP]);
        // There and back again, or only on the way.
        assert!(desk.shows(OUTER, 2_000).is_empty());
        assert!(desk.shows(LAPTOP, 20_000).is_empty());
    }

    #[test]
    fn monitors_that_change_move_the_picture_without_a_wish() {
        // The system says so after the window has gone, even if everything is as before by then.
        let mut desk = Desk::new();
        desk.shows(OUTER, 20_000);
        assert!(desk.shows(LAPTOP, 2_000).is_empty());
        desk.changes();
        assert!(desk.shows(LAPTOP, 20_000).is_empty());
        // From then on a move is the person's again.
        assert_eq!(desk.shows(OUTER, 20_000), [OUTER]);
        // The window follows after that, and goes back when the monitor is there again.
        desk.changes();
        desk.shows(OUTER, 1_000);
        assert!(desk.shows(LAPTOP, 20_000).is_empty());
        desk.changes();
        assert!(desk.shows(OUTER, 20_000).is_empty());
        // One that was put away then comes back much later, on another monitor.
        desk.monitors.pop();
        desk.changes();
        desk.shows(OUTER, 20_000);
        assert!(desk.shows(LAPTOP, 20_000).is_empty());
    }

    #[test]
    fn a_drag_right_after_a_choice_is_a_wish_as_well() {
        let mut desk = Desk::new();
        desk.shows(LAPTOP, 20_000);
        // The choice has been remembered already. The picture arrives.
        desk.stand.begin(OUTER);
        assert!(desk.shows(OUTER, 1_000).is_empty());
        assert_eq!(desk.shows(LAPTOP, 20_000), [LAPTOP]);
    }

    #[test]
    fn the_monitor_of_each_computer_is_remembered_across_a_restart() {
        use crate::config::AgentConfig;
        let temp = tempfile::tempdir().unwrap();
        let load = || AgentConfig::load_from(temp.path()).unwrap();
        let mut config = load();
        assert!(config.settings.display_monitors.is_empty());
        let peers = [2, 3].map(|id| DeviceId([id; 32]).to_string());
        for (peer, monitor) in [(&peers[0], LAPTOP), (&peers[1], LAPTOP), (&peers[0], OUTER)] {
            config
                .update(|settings| {
                    settings.display_monitors.insert(peer.clone(), monitor.into());
                })
                .unwrap();
        }
        let known = load().settings.display_monitors;
        assert_eq!(known.get(&peers[0]).map(String::as_str), Some(OUTER));
        assert_eq!(known.get(&peers[1]).map(String::as_str), Some(LAPTOP));
    }
}
