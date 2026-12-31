//! The monitor of the viewer's computer that shows an extended display. The person moves the
//! picture to another one, and the next one opens there.
use super::*;

/// macOS and Windows move a window away from a monitor that goes. This computer may hear of the
/// monitor only two seconds later.
const SETTLED: Duration = Duration::from_secs(3);

/// Tells a picture that the person has moved from one that the system had to put elsewhere.
#[derive(Default)]
pub(super) struct Stand {
    monitors: Vec<String>,
    at: Option<String>,
    moved: Option<(String, Instant)>,
}

impl Stand {
    /// To be asked after every change and once in a while. True once for every monitor that the
    /// person has moved the picture to. Where it began is no wish of theirs.
    fn moved_by_hand(&mut self, monitors: Vec<String>, shown: &str, now: Instant) -> bool {
        let changed = std::mem::replace(&mut self.monitors, monitors) != self.monitors;
        if changed || self.at.as_deref().is_none_or(|at| at == shown) {
            self.at = Some(shown.to_owned());
            self.moved = None;
            return false;
        }
        let same = self.moved.take().filter(|(to, _)| to == shown);
        let since = same.map_or(now, |(_, since)| since);
        if now.duration_since(since) < SETTLED {
            self.moved = Some((shown.to_owned(), since));
            return false;
        }
        let from = self.at.replace(shown.to_owned());
        // The window can also follow after its monitor has gone from the list.
        from.is_some_and(|from| self.monitors.contains(&from))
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

impl Owner {
    /// Where the extended display of `peer` is to open, if the person has moved one here before
    /// and that monitor is there.
    pub(super) fn wanted_monitor(&self, peer: DeviceId) -> Option<WindowRect> {
        let monitor = self.node.display_monitor(peer)?;
        bounds(&self.node.link_config().ok()?.local_displays().displays, &monitor)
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
        let monitors = own.displays.iter().map(|display| display.key.clone()).collect();
        if session.stand.moved_by_hand(monitors, &place.monitor, Instant::now()) {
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
        monitors: Vec<String>,
        now: Instant,
    }

    impl Desk {
        fn new() -> Self {
            Self {
                stand: Stand::default(),
                monitors: vec![LAPTOP.into(), OUTER.into()],
                now: Instant::now(),
            }
        }

        /// The picture is on `shown`, and time goes on for `ms` milliseconds.
        fn shows(&mut self, shown: &str, ms: u64) -> Vec<String> {
            let end = self.now + Duration::from_millis(ms);
            let mut wishes = Vec::new();
            loop {
                if self.stand.moved_by_hand(self.monitors.clone(), shown, self.now) {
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
    fn a_monitor_that_goes_or_comes_moves_the_picture_without_a_wish() {
        // The list follows after the window.
        let mut desk = Desk::new();
        desk.shows(OUTER, 1_000);
        assert!(desk.shows(LAPTOP, 2_000).is_empty());
        desk.monitors.pop();
        assert!(desk.shows(LAPTOP, 20_000).is_empty());
        // The window follows after the list.
        let mut desk = Desk::new();
        desk.shows(OUTER, 1_000);
        desk.monitors.pop();
        desk.shows(OUTER, 1_000);
        assert!(desk.shows(LAPTOP, 20_000).is_empty());
        // The monitor was away for a moment, and the window stayed behind.
        let mut desk = Desk::new();
        desk.shows(OUTER, 1_000);
        desk.shows(LAPTOP, 1_000);
        desk.monitors.pop();
        desk.shows(LAPTOP, 500);
        desk.monitors.push(OUTER.into());
        assert!(desk.shows(LAPTOP, 20_000).is_empty());
        // From then on a move is the person's again.
        assert_eq!(desk.shows(OUTER, 20_000), [OUTER]);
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
