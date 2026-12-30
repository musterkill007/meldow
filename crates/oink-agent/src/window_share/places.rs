//! The other windows of this Mac stay in their places while the screen for independent windows
//! comes, changes and goes. Nobody sees that screen.
//!
//! macOS remembers for every window where a hand has last let it go. When the displays change it
//! takes a window back there that has been tiled since, or placed by a program. Some windows even
//! go to the unseen screen that way.
use super::lock;
use oink_foundation::window_share::{WindowInfo, WindowRect};
use oink_video::capture;
use std::{
    sync::Mutex,
    thread,
    time::{Duration, Instant},
};

/// Every program moves its own windows, most of them within 0.3 seconds.
const TIME: Duration = Duration::from_secs(1);
const PAUSE: Duration = Duration::from_millis(250);

static PLACES: Mutex<Places> = Mutex::new(Places {
    windows: Vec::new(),
    monitors: Vec::new(),
    taken: Vec::new(),
    until: None,
});

struct Places {
    /// As they stood before the displays changed. Empty when none can move any more.
    windows: Vec<WindowInfo>,
    /// The person's monitors at that time.
    monitors: Vec<WindowRect>,
    /// The owner has put these somewhere else since.
    taken: Vec<WindowInfo>,
    /// When to look for the last time. None while the displays change.
    until: Option<Instant>,
}

/// The displays change as long as this lives. Then what has moved goes back.
pub(super) struct Change;

impl Change {
    /// Blocking.
    pub(super) fn begin() -> Self {
        lock(&PLACES).until = None;
        match capture::standing_windows() {
            Ok(windows) => lock(&PLACES).note(windows, capture::monitors()),
            Err(error) => tracing::warn!(%error, "windows can move with the displays"),
        }
        Self
    }
}

impl Drop for Change {
    fn drop(&mut self) {
        lock(&PLACES).until = Some(Instant::now() + TIME);
        thread::spawn(|| {
            while look() {
                thread::sleep(PAUSE);
            }
        });
    }
}

/// Puts back what has moved by now. Says whether to look again.
fn look() -> bool {
    let mut places = lock(&PLACES);
    // Another change is under way. Its end looks for everything.
    let Some(until) = places.until else { return false };
    places.put_back();
    let last = until <= Instant::now();
    if last {
        places.windows.clear();
        places.taken.clear();
    }
    !last
}

/// Blocking: the owner puts this window somewhere else.
pub(super) fn take(window: &WindowInfo) {
    let mut places = lock(&PLACES);
    let Places { windows, taken, .. } = &mut *places;
    taken.extend(windows.extract_if(.., |known| same(known, window)));
}

/// Blocking: this is where a window belongs that the owner brings back.
pub(super) fn keep(window: &WindowInfo, home: WindowRect) {
    let mut places = lock(&PLACES);
    if let Some(known) = places.windows.iter_mut().find(|known| same(known, window)) {
        known.rect = home;
    }
}

/// Whether windows may still move because of a change.
pub(super) fn settling() -> bool {
    // A look can wait for a program.
    !PLACES.try_lock().is_ok_and(|places| places.windows.is_empty())
}

/// Blocking: waits until all are back.
pub(crate) fn settle() {
    while settling() {
        thread::sleep(PAUSE / 5);
    }
}

impl Places {
    /// What the last change has moved may not be back yet and keeps the place that it had before.
    fn note(&mut self, mut windows: Vec<WindowInfo>, monitors: Vec<WindowRect>) {
        if self.windows.is_empty() {
            self.monitors = monitors;
        }
        // One that is back is no longer somewhere else.
        self.taken
            .retain(|taken| !windows.iter().any(|window| same(window, taken)));
        windows.retain(|window| !self.windows.iter().any(|known| same(known, window)));
        self.windows.append(&mut windows);
    }

    fn put_back(&mut self) {
        // The windows of a monitor go along when it moves.
        if capture::monitors() != self.monitors {
            return;
        }
        let hand = capture::left_drag_point();
        let Self { windows, taken, .. } = self;
        windows.retain(|window| {
            let elsewhere = |now: &WindowInfo| now.rect != window.rect;
            // The thumbnail of a shelved window stands elsewhere too. Only its program knows its
            // place, and no other one is asked.
            let Some(seen) = capture::shown_window(window).filter(elsewhere) else {
                return true;
            };
            // What the person drags stays where they put it.
            let r = seen.rect;
            let held = |(x, y): (f64, f64)| (r.x..r.x + r.width).contains(&x) && (r.y..r.y + r.height).contains(&y);
            // What hangs on a window goes along with it, also on the way home.
            let hangs = |on: &WindowInfo| {
                on.pid == window.pid
                    && capture::shown_window(on).is_some_and(|now| along([on.rect, now.rect], [window.rect, r]))
            };
            if hand.is_some_and(held) || taken.iter().any(hangs) {
                return false;
            }
            if let Some(now) = capture::observed_window(window).filter(elsewhere) {
                let back = capture::restore_window(window, window.rect);
                tracing::info!(back, from = ?now.rect, to = ?window.rect, "a change of the displays had moved a window");
            }
            true
        });
    }
}

fn same(window: &WindowInfo, other: &WindowInfo) -> bool {
    (window.id, window.pid) == (other.id, other.pid)
}

/// Whether the second window went along when the first one went far away. The pointer can move that
/// one on between two looks.
fn along(first: [WindowRect; 2], second: [WindowRect; 2]) -> bool {
    let way = |[from, to]: [WindowRect; 2]| (to.x - from.x, to.y - from.y);
    let ((x, y), (a, b)) = (way(first), way(second));
    x.abs().max(y.abs()) > 200. && (a - x).abs().max((b - y).abs()) < 50.
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(x: f64, y: f64) -> WindowRect {
        WindowRect {
            x,
            y,
            width: 960.,
            height: 1055.,
        }
    }

    #[test]
    fn a_window_keeps_the_place_from_before_the_first_of_two_changes() {
        let window = |id, x| WindowInfo {
            id,
            pid: 7,
            app_name: "Notes".into(),
            title: "Shopping list".into(),
            rect: at(x, 25.),
        };
        let mut places = Places {
            windows: vec![window(1, 0.), window(2, 960.)],
            monitors: vec![at(0., 0.)],
            taken: vec![window(3, 0.), window(4, 0.)],
            until: None,
        };
        // The first change has moved one, and another one has come back.
        places.note(vec![window(1, 400.), window(2, 960.), window(3, 80.)], vec![at(5., 5.)]);
        assert_eq!(places.windows, [window(1, 0.), window(2, 960.), window(3, 80.)]);
        assert_eq!(places.taken, [window(4, 0.)]);
        assert_eq!(places.monitors, [at(0., 0.)]);
    }

    #[test]
    fn a_window_that_hangs_on_another_one_goes_along() {
        let goes = [at(80., 440.), at(2880., 1636.)];
        assert!(along(goes, [at(460., 632.), at(3261., 1826.)]));
        // The system has moved these. The other window goes over later, or somewhere else.
        assert!(!along([at(80., 440.), at(84., 440.)], [at(959., 25.), at(960., 25.)]));
        assert!(!along(goes, [at(960., 25.), at(1724., 528.)]));
    }
}
