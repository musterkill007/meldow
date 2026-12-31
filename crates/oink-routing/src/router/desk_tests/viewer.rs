//! A viewer and the window it shows, wired up as their owners in the agent do it. The picture has
//! streams of its own, so what belongs to it can arrive before or after the input that the two
//! routers send each other. A test can hold one of the ways back.
use super::*;
use oink_foundation::window_share::{WindowGeometry, WindowInput};
use std::collections::VecDeque;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Way {
    Input,
    /// Input for the picture, and what the two owners tell each other about it.
    Windows,
    /// The frames of the picture.
    Media,
    /// From the interface to the router of the same computer: what the screen shows.
    Screen,
}

pub(super) enum Parcel {
    Input(Message),
    Window(WindowInput),
    /// A single window has lost the focus over there.
    Blurred(String),
    /// The source has another size from now on, and a frame that has it.
    Size(String, u64),
    Frame(String, u64),
    Closed(String),
    /// Whether the picture of a display takes the place of the monitor.
    Covers(bool),
    Surface(WindowSurface),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Kind {
    /// A single window. At the source it stands on a screen that nobody sees.
    Window,
    /// A whole display.
    Display,
}

/// What the owner of the source knows.
struct Given {
    session: String,
    kind: Kind,
    geometry: WindowGeometry,
    /// The router takes input for it.
    active: bool,
    sequence: u64,
    /// A press in a single window needs to know where the pointer is.
    pointed: bool,
}

/// The viewer as it stands on the screen of its computer.
struct Shown {
    session: String,
    kind: Kind,
    full: bool,
    area: Rect,
    /// The size that the source has announced last, and the one of the last frame.
    size: u64,
    frame: u64,
    focused: bool,
    minimized: bool,
    /// Another window fills the monitor in its place.
    behind: bool,
    /// Something lies over the upper right corner of the picture.
    covered: bool,
    told: Option<WindowSurface>,
    covers: bool,
}

impl Shown {
    fn on_screen(&self) -> bool {
        !self.minimized && !self.behind
    }

    fn covered_at(&self, p: Point) -> bool {
        let a = self.area;
        self.covered && Rect::new(a.x + 0.6 * a.w, a.y, 0.4 * a.w, 0.25 * a.h).contains(p)
    }
}

#[derive(Default)]
pub(super) struct Link {
    lanes: [[VecDeque<Parcel>; 4]; 2],
    /// The way from this computer that is slow at the moment.
    pub(super) late: Option<(usize, Way)>,
    given: Option<Given>,
    shown: Option<Shown>,
    opened: u64,
}

/// Where the viewer stands on the screen of computer `viewer`.
fn picture_area(viewer: usize, full: bool) -> Rect {
    match (full, viewer) {
        (true, M) => external(),
        (true, _) => windows(),
        (_, M) => Rect::new(-250., -900., 960., 640.),
        _ => Rect::new(700., 300., 1200., 800.),
    }
}

impl Desk {
    /// Each way keeps its order.
    pub(super) fn post(&mut self, from: usize, way: Way, parcel: Parcel) {
        let lane = &mut self.link.lanes[from][way as usize];
        if self.link.late == Some((from, way)) || !lane.is_empty() {
            lane.push_back(parcel);
        } else {
            self.arrive(from, parcel);
        }
    }

    /// What was held back arrives after all.
    pub(super) fn catch_up(&mut self) {
        self.link.late = None;
        for from in [M, W] {
            for way in 0..4 {
                while let Some(parcel) = self.link.lanes[from][way].pop_front() {
                    self.arrive(from, parcel);
                }
            }
        }
        self.settle();
    }

    fn arrive(&mut self, from: usize, parcel: Parcel) {
        let to = 1 - from;
        match parcel {
            Parcel::Input(msg) => {
                self.routers[to].input_message(IDS[from], msg, self.now);
            }
            // A test without a viewer of its own has told the router all about the window.
            Parcel::Window(input) if self.link.opened == 0 => {
                self.routers[to].window_share_input(input);
            }
            Parcel::Window(input) => self.admit(input),
            Parcel::Blurred(session) => {
                if self.link.given.as_ref().is_some_and(|g| g.session == session) {
                    self.withdraw();
                }
            }
            Parcel::Size(session, size) => {
                if let Some(shown) = self.link.shown.as_mut().filter(|s| s.session == session) {
                    shown.size = size;
                    self.routers[to].release_window_share(&session);
                }
            }
            Parcel::Frame(session, size) => {
                if let Some(shown) = self.link.shown.as_mut().filter(|s| s.session == session) {
                    shown.frame = size;
                }
            }
            Parcel::Closed(session) => self.close(to, &session),
            Parcel::Covers(covers) => {
                if self.link.given.is_some() {
                    self.cover_monitor(covers);
                }
            }
            Parcel::Surface(surface) => self.tell(from, surface),
        }
    }

    /// The owner of the viewer passes on what the interface has seen while it fits the session.
    fn tell(&mut self, viewer: usize, surface: WindowSurface) {
        let Some(shown) = &self.link.shown else { return };
        if shown.session != surface.session_id || shown.size != surface.geometry_revision {
            return;
        }
        if shown.kind == Kind::Window && !(surface.focused && surface.visible) {
            self.post(viewer, Way::Windows, Parcel::Blurred(surface.session_id.clone()));
        }
        self.routers[viewer].set_window_share_surface(IDS[1 - viewer], surface);
    }

    /// The interface of the viewer reports what is new on its screen.
    pub(super) fn look(&mut self) -> bool {
        let viewer = 1 - self.source;
        let pointer = self.cursor[viewer];
        let Some(shown) = &mut self.link.shown else {
            return false;
        };
        let covers = shown.kind == Kind::Display && shown.full && shown.on_screen();
        let moved = std::mem::replace(&mut shown.covers, covers) != covers;
        let surface = WindowSurface {
            session_id: shown.session.clone(),
            content_rect: WindowRect {
                x: shown.area.x,
                y: shown.area.y,
                width: shown.area.w,
                height: shown.area.h,
            },
            geometry_revision: shown.size,
            focused: shown.focused,
            visible: !shown.minimized,
            media_ready: shown.frame == shown.size,
            covered: shown.focused && shown.covered_at(pointer),
        };
        let news = shown.told.as_ref() != Some(&surface);
        if news {
            shown.told = Some(surface.clone());
            self.post(viewer, Way::Screen, Parcel::Surface(surface));
        }
        if moved {
            self.post(viewer, Way::Windows, Parcel::Covers(covers));
        }
        news || moved
    }

    /// The picture is a part of the desk while it covers the monitor.
    fn cover_monitor(&mut self, covers: bool) {
        let monitor = ["external", "windows"][1 - self.source];
        self.arrange(covers.then_some(monitor));
    }

    /// The owner of the source lets in what fits the window as it stands now.
    fn admit(&mut self, input: WindowInput) {
        let source = self.source;
        let Some(given) = &mut self.link.given else { return };
        if given.session != input.session_id
            || given.geometry.revision != input.geometry_revision
            || given.sequence >= input.sequence
        {
            return;
        }
        given.sequence = input.sequence;
        let up = matches!(
            input.event,
            WindowInputEvent::Key { pressed: false, .. } | WindowInputEvent::Button { pressed: false, .. }
        );
        if input.event == WindowInputEvent::Release || (up && !given.active) {
            self.withdraw();
            return;
        }
        match input.event {
            WindowInputEvent::Pointer { .. } => given.pointed = true,
            WindowInputEvent::Button { pressed: true, .. } if given.kind == Kind::Window && !given.pointed => return,
            _ => {}
        }
        if !std::mem::replace(&mut given.active, true) {
            let (session, geometry) = (given.session.clone(), given.geometry);
            self.routers[source].set_window_share_source(session, IDS[1 - source], geometry);
        }
        self.routers[source].window_share_input(input);
    }

    /// The source takes no input for the window until something comes that fits again.
    fn withdraw(&mut self) {
        let Some(given) = &mut self.link.given else { return };
        (given.active, given.pointed) = (false, false);
        self.routers[self.source].release_window_share(&given.session);
    }

    /// The person has opened the picture, and it has the focus.
    pub(super) fn open(&mut self, kind: Kind, full: bool) {
        if self.link.given.is_some() || self.link.shown.is_some() {
            return;
        }
        let (source, viewer) = (self.source, 1 - self.source);
        self.link.opened += 1;
        let session = match kind {
            // Such a name says that the connection carries single windows.
            Kind::Window => format!("af{:022x}000001a0", self.link.opened),
            Kind::Display => format!("{:032x}", self.link.opened),
        };
        let display = self.displays[source].last().unwrap().bounds;
        let (x, y, width, height) = match kind {
            Kind::Window => (display.x + 60., display.y + 40., 1200., 800.),
            Kind::Display => (display.x, display.y, display.w, display.h),
        };
        self.link.given = Some(Given {
            session: session.clone(),
            kind,
            geometry: WindowGeometry {
                revision: 1,
                rtp_timestamp: Some(1),
                rect: WindowRect { x, y, width, height },
                width: 1200,
                height: 800,
            },
            active: false,
            sequence: 0,
            pointed: false,
        });
        self.link.shown = Some(Shown {
            session,
            kind,
            full,
            area: picture_area(viewer, full),
            size: 1,
            frame: 1,
            focused: true,
            minimized: false,
            behind: false,
            covered: false,
            told: None,
            covers: false,
        });
        self.settle();
    }

    /// One side ends it and tells the other one.
    pub(super) fn stop(&mut self, at: usize) {
        let given = self.link.given.as_ref().map(|g| &g.session);
        let shown = self.link.shown.as_ref().map(|s| &s.session);
        let Some(session) = (if at == self.source { given } else { shown }).cloned() else {
            return;
        };
        self.close(at, &session);
        self.post(at, Way::Windows, Parcel::Closed(session));
        self.settle();
    }

    fn close(&mut self, at: usize, session: &str) {
        if at != self.source {
            if self.link.shown.as_ref().is_some_and(|s| s.session == session) {
                self.link.shown = None;
                self.routers[at].release_window_share(session);
            }
        } else if self.link.given.as_ref().is_some_and(|g| g.session == session) {
            self.withdraw();
            self.link.given = None;
            self.arrange(None);
        }
    }

    /// The person gives the picture the whole monitor or puts it back into a window.
    pub(super) fn fill(&mut self, full: bool) {
        let viewer = 1 - self.source;
        let Some(shown) = self.link.shown.as_mut().filter(|s| s.on_screen()) else {
            return;
        };
        (shown.full, shown.focused) = (full, true);
        shown.area = picture_area(viewer, full);
        let display = shown.kind == Kind::Display;
        self.settle();
        // The display takes the size of its picture.
        if display {
            self.resize();
        }
    }

    pub(super) fn minimize(&mut self) {
        if let Some(shown) = &mut self.link.shown {
            (shown.minimized, shown.focused) = (true, false);
        }
        self.settle();
    }

    /// The person gets it back, from the Dock or the taskbar.
    pub(super) fn bring_back(&mut self) {
        if let Some(shown) = &mut self.link.shown {
            (shown.minimized, shown.behind, shown.focused) = (false, false, true);
        }
        self.settle();
    }

    /// The system of computer `at` goes to the window that had the focus before.
    pub(super) fn switched(&mut self, at: usize) {
        if at != self.source
            && let Some(shown) = self.link.shown.as_mut().filter(|s| !s.minimized)
        {
            shown.focused = !shown.focused;
            shown.behind = shown.full && !shown.focused;
        }
    }

    /// The connection breaks off, with everything that is on its way, and comes back.
    pub(super) fn reconnect(&mut self) {
        self.link.lanes = Default::default();
        self.link.late = None;
        for at in [M, W] {
            self.routers[at].detach_input(IDS[1 - at]);
            let given = self.link.given.as_ref().map(|g| &g.session);
            let session = given.or(self.link.shown.as_ref().map(|s| &s.session)).cloned();
            if let Some(session) = session {
                self.close(at, &session);
            }
        }
        self.settle();
        // What each side says first, before it has heard from the other one.
        let openings = [M, W].map(|at| self.routers[at].input_opening(true));
        for (from, opening) in openings.into_iter().enumerate() {
            let (to, id) = (1 - from, IDS[from]);
            let boot = Boot {
                device_id: id,
                nonce: [id.0[0]; 16],
            };
            let router = &mut self.routers[to];
            router.set_peer_os(id, OS[from], self.now);
            assert!(router.attach_input(boot, [id.0[0]; 16], true, false, FeelProfile::default(), self.now));
            for message in opening {
                if matches!(
                    message,
                    Message::Control(ControlMsg::FocusState { .. } | ControlMsg::GameMode { .. })
                ) {
                    router.input_message(id, message, self.now);
                }
            }
        }
        self.settle();
    }

    /// The window at the source gets another size, and its picture follows.
    pub(super) fn resize(&mut self) {
        let source = self.source;
        let Some(given) = &mut self.link.given else { return };
        given.geometry.revision += 1;
        if given.kind == Kind::Window {
            let rect = &mut given.geometry.rect;
            (rect.width, rect.height) = if rect.width > 1000. {
                (900., 600.)
            } else {
                (1200., 800.)
            };
        }
        let (session, size) = (given.session.clone(), given.geometry.revision);
        self.withdraw();
        self.post(source, Way::Windows, Parcel::Size(session.clone(), size));
        self.post(source, Way::Media, Parcel::Frame(session, size));
        self.settle();
    }

    pub(super) fn cover(&mut self, covered: bool) {
        if let Some(shown) = &mut self.link.shown {
            shown.covered = covered;
        }
        self.settle();
    }

    /// The system gives the focus to the window under the pointer. A notification or the Dock,
    /// which can lie over the picture, does not take it.
    pub(super) fn clicked(&mut self, at: usize) {
        let p = self.cursor[at];
        if at != self.source
            && let Some(shown) = self.link.shown.as_mut().filter(|s| s.on_screen() && !s.covered_at(p))
        {
            shown.focused = shown.area.contains(p);
        }
    }

    pub(super) fn picture_open(&self) -> bool {
        self.link.shown.is_some()
    }

    /// The part of its screen that the picture takes, when the person can see it.
    pub(super) fn picture_area(&self) -> Option<Rect> {
        self.link.shown.as_ref().filter(|s| s.on_screen()).map(|s| s.area)
    }

    pub(super) fn picture_full(&self) -> bool {
        self.link.shown.as_ref().is_some_and(|s| s.full)
    }

    /// Which picture it is, its size and whether it has the focus. A key that went down before
    /// one of them has changed need not be down there any more.
    pub(super) fn picture_state(&self) -> Option<(u64, u64, bool)> {
        let (given, shown) = (self.link.given.as_ref()?, self.link.shown.as_ref()?);
        Some((self.link.opened, given.geometry.revision, shown.focused))
    }

    /// The keyboard of computer `at` belongs to the picture that stands there.
    pub(super) fn picture_has_focus(&self, at: usize) -> bool {
        at != self.source && self.link.shown.as_ref().is_some_and(|s| s.focused)
    }

    /// Where this point of computer `at` is on the source, when it lies on the picture.
    pub(super) fn through_picture(&self, at: usize, p: Point) -> Option<Point> {
        let (given, shown) = (self.link.given.as_ref()?, self.link.shown.as_ref()?);
        let (rect, a) = (given.geometry.rect, shown.area);
        let hit = at != self.source && shown.on_screen() && a.contains(p) && !shown.covered_at(p);
        hit.then(|| {
            Point::new(
                rect.x + (p.x - a.x) / a.w * rect.width,
                rect.y + (p.y - a.y) / a.h * rect.height,
            )
        })
    }
}
