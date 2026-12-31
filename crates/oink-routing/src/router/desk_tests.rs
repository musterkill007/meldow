//! The pointer follows the desk: two real routers, the canvas they share, and a virtual
//! display of one computer whose picture the other one shows. The laptop stands below its
//! external monitor, the Windows monitor right of the external one.
use super::*;
use crate::display_layout::TopologyLayout;
use oink_display::layout as dl;
use oink_foundation::{
    input_transform::InputTransform,
    session::Boot,
    window_share::{WindowInputEvent, WindowRect, WindowSurface},
};

mod everyday;
mod system;
mod viewer;
mod window_drag;
use viewer::{Parcel, Way};

const M: usize = 0;
const W: usize = 1;
const IDS: [DeviceId; 2] = [DeviceId([1; 32]), DeviceId([2; 32])];
const OS: [Os; 2] = [Os::MacOS, Os::Windows];
/// It counts as a button that goes down and up at once.
const WHEEL: HeldItem = HeldItem::Button(MouseButton::Other(u8::MAX));

fn laptop() -> Rect {
    Rect::new(0., 0., 1470., 956.)
}
fn external() -> Rect {
    Rect::new(-450., -1080., 1920., 1080.)
}
fn windows() -> Rect {
    Rect::new(0., 0., 2560., 1440.)
}
/// The native place of the Windows computer's virtual display: it touches the left edge of
/// the monitor, but not in its whole height.
fn left_of_windows() -> Rect {
    Rect::new(-1920., 100., 1920., 1080.)
}
fn right_of_windows() -> Rect {
    Rect::new(2560., 0., 1920., 1080.)
}
fn right_of_external() -> Rect {
    Rect::new(1470., -1080., 1920., 1080.)
}

fn screen(at: usize, key: &str, local: Rect) -> dl::ScreenPlacement {
    let (origin, scale) = [(Point::new(0., 0.), 1. / 2000.), (Point::new(0.735, -0.52), 1. / 3000.)][at];
    dl::ScreenPlacement {
        id: dl::ScreenId::new(IDS[at], key),
        name: key.into(),
        local,
        rect: Rect::new(
            origin.x + local.x * scale,
            origin.y + local.y * scale,
            local.w * scale,
            local.h * scale,
        ),
        size_source: dl::SizeSource::Reported,
        primary: key != "external",
        builtin: false,
    }
}

fn display(key: &str, bounds: Rect) -> DisplayInfo {
    DisplayInfo {
        key: key.into(),
        name: key.into(),
        bounds,
        pixel_width: bounds.w as u32,
        pixel_height: bounds.h as u32,
        reference_extent: None,
        rotation_deg: 0,
        is_primary: matches!(key, "laptop" | "windows"),
        is_builtin: false,
        is_virtual: key == "virtual",
    }
}

struct Desk {
    canvas: dl::Layout,
    routers: [Router; 2],
    displays: [Vec<DisplayInfo>; 2],
    cursor: [Point; 2],
    /// Where each computer keeps its hidden pointer while the mouse is away.
    parked: [Point; 2],
    source: usize,
    now: Micros,
    /// The buttons and keys that the system of each computer gets to see.
    seen: [Vec<InjectEvent>; 2],
    /// What a picture sends to its source.
    pictured: Vec<WindowInputEvent>,
    dragged: Vec<WindowDragEvent>,
    /// What each system makes of its keys and buttons.
    systems: [system::System; 2],
    link: viewer::Link,
    /// All that has happened, for whoever has to understand a failure.
    story: Option<String>,
}

impl Desk {
    /// `source` owns the virtual display, which its system has put at `picture`.
    fn new(source: usize, picture: Rect) -> Self {
        let canvas = dl::Layout {
            screens: vec![
                screen(M, "laptop", laptop()),
                screen(M, "external", external()),
                screen(W, "windows", windows()),
            ],
            settings: Default::default(),
        };
        let mut displays = [
            vec![display("laptop", laptop()), display("external", external())],
            vec![display("windows", windows())],
        ];
        displays[source].push(display("virtual", picture));
        let cursor = [laptop().center(), windows().center()];
        let boot = |at: usize| Boot {
            device_id: IDS[at],
            nonce: [IDS[at].0[0]; 16],
        };
        let routers = [M, W].map(|at| {
            let peer = 1 - at;
            let mut r = Router::new(
                RouterConfig::new(boot(at), "desk", OS[at]),
                Arc::new(TopologyLayout::from_layout(&canvas, &Default::default())),
            );
            r.session = [IDS[at].0[0]; 16];
            r.enable_system_clip_recheck(true);
            r.set_local_displays(displays[at].clone());
            r.set_cursor(cursor[at]);
            r.attach_input(boot(peer), [IDS[peer].0[0]; 16], true, false, FeelProfile::default(), 1);
            r.set_peer_os(IDS[peer], OS[peer], 1);
            r.peers.get_mut(&IDS[peer]).unwrap().focus_ready = true;
            for i in [M, W] {
                r.input_transforms
                    .insert(IDS[i], InputTransform::initial(OS[i].as_str()));
            }
            r
        });
        let mut desk = Self {
            canvas,
            routers,
            displays,
            cursor,
            parked: Default::default(),
            source,
            now: 1_000_000,
            seen: Default::default(),
            pictured: Vec::new(),
            dragged: Vec::new(),
            systems: Default::default(),
            link: Default::default(),
            story: None,
        };
        desk.routers[M].reclaim_focus(None);
        desk.settle();
        for r in &mut desk.routers {
            r.fresh_join = false;
        }
        desk
    }

    fn show(&mut self, monitor: Option<&str>) {
        self.arrange(monitor);
        self.settle();
    }

    /// Both routers get the shared canvas. Only the source knows of its virtual display.
    fn arrange(&mut self, monitor: Option<&str>) {
        let owners = Default::default();
        for at in [M, W] {
            let mut layout = self.canvas.effective(&owners);
            if at == self.source {
                let monitor = monitor.map(|key| dl::ScreenId::new(IDS[1 - at], key));
                let info = self.displays[at].last().unwrap();
                layout.place_virtual_display(IDS[at], info, monitor.as_ref(), &owners);
            }
            self.routers[at].set_layout(Arc::new(TopologyLayout::from_effective(&layout, |_| true)));
        }
    }

    /// Computer `at` shows a window of the other one, away from the edges of its screen.
    fn picture(&mut self, at: usize, focused: bool) {
        let surface = WindowSurface {
            session_id: "0123456789abcdef0123456789abcdef".into(),
            content_rect: WindowRect {
                x: 100.,
                y: 100.,
                width: 400.,
                height: 300.,
            },
            geometry_revision: 1,
            focused,
            visible: true,
            media_ready: true,
            covered: false,
        };
        self.routers[at].set_window_share_surface(IDS[1 - at], surface);
        self.settle();
    }

    /// The pointer stands at this native point of computer `at`.
    fn start(&mut self, at: usize, x: f64, y: f64) {
        self.now += 1_000_000;
        self.cursor[at] = Point::new(x, y);
        self.routers[at].set_cursor(self.cursor[at]);
        let pointer = self.routers[at].pointer.clone();
        self.routers[at].reclaim_focus(pointer);
        self.settle();
        assert_eq!(self.routers[M].holder, IDS[at]);
    }

    fn settle(&mut self) {
        for _ in 0..64 {
            let mut busy = false;
            for from in [M, W] {
                for out in self.routers[from].drain_outputs() {
                    busy = true;
                    match out {
                        Output::Send { msg, .. } => self.post(from, Way::Input, Parcel::Input(msg)),
                        Output::Inject(InjectEvent::MoveTo { pos } | InjectEvent::MoveToWithDelta { pos, .. })
                        | Output::RestoreLocal { at: pos } => self.cursor[from] = pos,
                        Output::SetMode(CaptureMode::Remote { park }) => self.parked[from] = park,
                        Output::Inject(InjectEvent::Button { button, pressed }) => {
                            self.sees(from, HeldItem::Button(button), pressed, false)
                        }
                        Output::Inject(InjectEvent::ReturnedPress { button }) => {
                            self.sees(from, HeldItem::Button(button), true, false)
                        }
                        Output::Inject(InjectEvent::EarlyRelease { at }) => {
                            self.cursor[from] = at;
                            self.sees(from, HeldItem::Button(MouseButton::Left), false, false);
                        }
                        Output::Inject(InjectEvent::Key { code, pressed }) => {
                            self.sees(from, HeldItem::Key(code), pressed, false)
                        }
                        Output::Inject(InjectEvent::Scroll { dy, .. }) if dy != 0. => self.rolls(from, false),
                        Output::WindowInput { input, .. } => {
                            self.tell_story(|| format!("picture: {:?}", input.event));
                            self.pictured.push(input.event.clone());
                            self.post(from, Way::Windows, Parcel::Window(input));
                        }
                        Output::Status(StatusEvent::WindowDrag(event)) => self.dragged.push(event),
                        _ => {}
                    }
                }
            }
            if !busy && !self.look() {
                return;
            }
        }
        panic!("the routers keep talking");
    }

    /// The system of computer `at` gets a key or a button, from its own device or from the router.
    fn sees(&mut self, at: usize, item: HeldItem, pressed: bool, own: bool) {
        self.tell_story(|| {
            let way = if pressed { "down" } else { "up" };
            let from = if own { "own" } else { "router" };
            format!("{:?}: {item:?} {way} ({from})", OS[at])
        });
        let unused = self.picture_has_focus(at);
        let switches = self.systems[at].event(OS[at], item, pressed, own, self.cursor[at], unused);
        self.seen[at].push(match item {
            HeldItem::Button(button) => InjectEvent::Button { button, pressed },
            HeldItem::Key(code) => InjectEvent::Key { code, pressed },
        });
        if switches {
            self.switched(at);
        }
        if pressed && matches!(item, HeldItem::Button(_)) && item != WHEEL {
            self.clicked(at);
        }
    }

    fn rolls(&mut self, at: usize, own: bool) {
        for pressed in [true, false] {
            self.sees(at, WHEEL, pressed, own);
        }
    }

    fn tell_story(&mut self, line: impl FnOnce() -> String) {
        if let Some(story) = &mut self.story {
            *story += &line();
            story.push('\n');
        }
    }

    fn event(&mut self, mouse: usize, event: InputEvent) -> Disposition {
        self.now += 8_000;
        let event = CapturedEvent {
            physical: true,
            event,
            source: SourceKind::Mouse,
            time_us: self.now,
            cursor: Some(self.cursor[mouse]),
        };
        let disposition = self.routers[mouse].on_local_event(&event, self.now);
        if let InputEvent::Key { code, pressed } = event.event {
            self.systems[mouse].hand(code, pressed);
        }
        if disposition == Disposition::Pass {
            match event.event {
                InputEvent::Button { button, pressed } => self.sees(mouse, HeldItem::Button(button), pressed, true),
                InputEvent::Key { code, pressed } => self.sees(mouse, HeldItem::Key(code), pressed, true),
                InputEvent::Scroll { .. } => self.rolls(mouse, true),
                _ => {}
            }
        }
        disposition
    }

    /// One report of a mouse. The system moves its own cursor first and knows its own
    /// screens only; Windows does not move it when the hook swallows the event.
    fn report(&mut self, mouse: usize, dx: f64, dy: f64) {
        let before = self.cursor[mouse];
        if self.routers[mouse].holder == IDS[mouse] {
            let displays = &self.displays[mouse];
            let on = |p: Point| displays.iter().find(|d| d.bounds.contains(p));
            let wanted = Point::new(before.x + dx, before.y + dy);
            let bounds = on(wanted).or(on(before)).unwrap().bounds;
            self.cursor[mouse] = bounds.clamp(wanted);
        }
        let swallowed = self.event(mouse, InputEvent::PointerDelta { dx, dy }) == Disposition::Swallow;
        if swallowed && mouse == W {
            self.cursor[W] = before;
        }
        self.routers[mouse].resume_system_clip_motion();
        self.settle();
    }

    fn button(&mut self, mouse: usize, pressed: bool) {
        self.event(
            mouse,
            InputEvent::Button {
                button: MouseButton::Left,
                pressed,
            },
        );
        self.settle();
    }

    fn key(&mut self, keyboard: usize, code: KeyCode, pressed: bool) {
        self.event(keyboard, InputEvent::Key { code, pressed });
        self.settle();
    }

    /// The screen on which the person sees the pointer that moves.
    fn place(&self) -> &str {
        assert_eq!(self.routers[M].holder, self.routers[W].holder);
        let at = usize::from(self.routers[M].holder != IDS[M]);
        let cursor = self.cursor[at];
        &self.displays[at]
            .iter()
            .find(|d| d.bounds.contains(cursor))
            .unwrap()
            .key
    }

    /// Every screen on the way while a mouse keeps moving in one direction.
    fn push(&mut self, mouse: usize, dx: f64, dy: f64) -> String {
        let mut path = self.place().to_owned();
        for _ in 0..80 {
            self.report(mouse, dx, dy);
            if !path.ends_with(self.place()) {
                path = path + " > " + self.place();
            }
        }
        path
    }
}

fn near(a: Point, x: f64, y: f64) -> bool {
    (a.x - x).abs() < 0.01 && (a.y - y).abs() < 0.01
}

#[test]
fn the_picture_continues_the_desk_for_both_mice() {
    let mut desk = Desk::new(W, left_of_windows());
    desk.show(Some("external"));
    // The own mouse keeps its own pointer on the picture and leaves it on every side.
    desk.start(W, 300., 600.);
    assert_eq!(desk.push(W, -40., 0.), "windows > virtual");
    assert_eq!(desk.push(W, 40., 0.), "virtual > windows");
    desk.start(W, -900., 600.);
    assert_eq!(desk.push(W, 0., 40.), "virtual > laptop");
    // The other mouse passes with the pointer of its computer.
    desk.start(M, 1000., -500.);
    assert_eq!(desk.push(M, 40., 0.), "external > windows");
    desk.start(W, 300., 600.);
    assert_eq!(desk.push(M, -40., 0.), "windows > external");
    // It takes a pointer that already stands on the picture along the same ways.
    desk.start(W, -900., 600.);
    assert_eq!(desk.push(M, 40., 0.), "virtual > windows");
    desk.start(W, -900., 600.);
    assert_eq!(desk.push(M, 0., 40.), "virtual > laptop");
}

/// The other mouse can use the picture meanwhile.
#[test]
fn a_mouse_that_leaves_the_picture_parks_its_pointer_on_a_real_screen() {
    let mut desk = Desk::new(W, left_of_windows());
    desk.show(Some("external"));
    desk.start(W, -900., 600.);
    assert_eq!(desk.push(W, 0., 40.), "virtual > laptop");
    assert_eq!(desk.parked[W], windows().center());
}

#[test]
fn the_picture_on_a_windows_monitor_continues_the_mac() {
    let mut desk = Desk::new(M, right_of_external());
    desk.show(Some("windows"));
    for held in [false, true] {
        desk.start(M, 1000., -500.);
        desk.button(M, held);
        assert_eq!(desk.push(M, 40., 0.), "external > virtual");
        assert_eq!(desk.push(M, -40., 0.), "virtual > external");
        desk.button(M, false);
    }
    desk.start(W, 300., 600.);
    assert_eq!(desk.push(W, -40., 0.), "windows > external");
    assert_eq!(desk.push(W, 40., 0.), "external > windows");
    desk.show(None);
    desk.start(M, 1000., -500.);
    assert_eq!(desk.push(M, 40., 0.), "external > windows");
}

#[test]
fn the_own_pointer_enters_the_picture_where_the_screens_do_not_touch_natively() {
    let mut desk = Desk::new(W, left_of_windows());
    desk.show(Some("external"));
    desk.start(W, 300., 50.);
    assert_eq!(desk.push(W, -40., 0.), "windows > virtual");
    // The same height on the desk.
    assert!(near(desk.cursor[W], -1920., 100. + 220. / 3.));
}

/// The system joins the picture and the monitor at one height, the desk at another one.
#[test]
fn the_own_pointer_keeps_its_height_on_the_desk_where_the_screens_touch_natively() {
    let mut desk = Desk::new(W, left_of_windows());
    for gap_travel in [false, true] {
        desk.canvas.settings.gap_travel = gap_travel;
        desk.show(Some("external"));
        for step in [1., 40.] {
            desk.start(W, -2., 600.);
            assert_eq!(desk.push(W, step, 0.), "virtual > windows");
            assert!((desk.cursor[W].y - 690.).abs() < 0.01);
            desk.start(W, 1., 600.);
            assert_eq!(desk.push(W, -step, 0.), "windows > virtual");
            assert!((desk.cursor[W].y - 540.).abs() < 0.01);
        }
    }
    // What a button drags stays under the cursor of the system.
    desk.start(W, -2., 600.);
    desk.button(W, true);
    assert_eq!(desk.push(W, 40., 0.), "virtual > windows");
    assert!((desk.cursor[W].y - 600.).abs() < 0.01);
}

/// Natively the laptop's screen touches the lower end of the picture. On the desk the
/// external monitor stands there.
#[test]
fn the_own_pointer_leaves_the_picture_for_the_screen_beside_it_on_the_desk() {
    let mut desk = Desk::new(M, Rect::new(1470., -1280., 2560., 1440.));
    desk.show(Some("windows"));
    desk.start(M, 1600., 80.);
    assert_eq!(desk.push(M, -40., 0.), "virtual > external");
    assert!((desk.cursor[M].y + 400. / 3.).abs() < 0.01);
}

#[test]
fn a_held_button_drags_onto_the_picture_and_back() {
    let mut desk = Desk::new(W, left_of_windows());
    desk.show(Some("external"));
    for mouse in [W, M] {
        desk.start(W, 300., 600.);
        desk.button(mouse, true);
        assert_eq!(desk.push(mouse, -40., 0.), "windows > virtual");
        assert_eq!(desk.push(mouse, 40., 0.), "virtual > windows");
        desk.button(mouse, false);
    }
}

/// The virtual display has to touch the left edge of the Windows monitor natively, but the
/// laptop shows it and the external monitor stands there.
#[test]
fn another_screen_at_the_edge_wins_over_the_native_neighbour() {
    let mut desk = Desk::new(W, left_of_windows());
    desk.show(Some("laptop"));
    desk.start(W, 300., 600.);
    assert_eq!(desk.push(W, -40., 0.), "windows > external");
    // One unit at a time ends exactly on the first pixel of the virtual display.
    desk.start(W, 30., 600.);
    assert_eq!(desk.push(W, -1., 0.), "windows > external");
    desk.start(W, -900., 600.);
    assert_eq!(desk.push(W, 0., -40.), "virtual > external");
}

#[test]
fn the_pointer_never_stands_on_a_virtual_display_that_nobody_sees() {
    let mut desk = Desk::new(W, left_of_windows());
    desk.show(None);
    desk.start(W, 300., 600.);
    assert_eq!(desk.push(W, -40., 0.), "windows > external");
    // The other computer has used the cursor there. Its own mouse continues where it was.
    desk.start(W, 300., 600.);
    desk.cursor[W] = Point::new(-900., 600.);
    desk.report(W, 1., 0.);
    assert!(near(desk.cursor[W], 301., 600.));
    // A held button may drag there, and the pointer comes back afterwards.
    desk.button(W, true);
    assert_eq!(desk.push(W, -40., 0.), "windows > virtual");
    desk.button(W, false);
    desk.report(W, -1., 0.);
    assert!(near(desk.cursor[W], 0., 600.));
    // Without any screen on the canvas there is nowhere else to go.
    desk.canvas.screens.retain(|s| s.id.device == IDS[M]);
    desk.show(None);
    desk.start(W, 300., 600.);
    assert_eq!(desk.push(W, -40., 0.), "windows > virtual");

    let mut desk = Desk::new(W, right_of_windows());
    desk.show(None);
    desk.start(W, 2400., 600.);
    assert_eq!(desk.push(W, 40., 0.), "windows");
}

#[test]
fn a_local_mouse_stays_on_visible_screens_of_its_computer() {
    let mut desk = Desk::new(W, left_of_windows());
    desk.routers[W].cfg.settings.mouse_mode = InputMode::Local;
    desk.show(None);
    desk.start(W, 300., 600.);
    assert_eq!(desk.push(W, -40., 0.), "windows");
    desk.show(Some("external"));
    assert_eq!(desk.push(W, -40., 0.), "windows > virtual");
}

#[test]
fn the_pointer_stays_in_place_when_the_picture_leaves_its_monitor() {
    let mut desk = Desk::new(W, left_of_windows());
    desk.show(Some("external"));
    desk.start(W, -900., 600.);
    desk.show(None);
    assert_eq!(desk.place(), "external");
    assert!(near(desk.cursor[M], 570., -580.));
    // While a button is held it stays with what it drags.
    desk.show(Some("external"));
    desk.start(W, -900., 600.);
    desk.button(W, true);
    desk.show(None);
    assert_eq!(desk.place(), "virtual");
    desk.button(W, false);
    // The other computer takes no input.
    desk.show(Some("external"));
    desk.routers[W].peers.get_mut(&IDS[M]).unwrap().focus_ready = false;
    desk.show(None);
    assert!(near(desk.cursor[W], 0., 600.));
}

#[test]
fn gap_travel_obeys_the_same_rules() {
    let mut desk = Desk::new(W, left_of_windows());
    desk.canvas.settings.gap_travel = true;
    desk.show(Some("external"));
    desk.start(W, 300., 50.);
    assert_eq!(desk.push(W, -40., 0.), "windows > virtual");
    assert_eq!(desk.push(W, 40., 0.), "virtual > windows");
    desk.start(W, -900., 600.);
    assert_eq!(desk.push(W, 0., 40.), "virtual > laptop");
    desk.show(None);
    desk.start(W, 300., 600.);
    assert_eq!(desk.push(W, -40., 0.), "windows > external");
}

/// There is none below the Windows monitor.
#[test]
fn a_key_of_a_picture_comes_up_while_the_pointer_is_between_the_screens() {
    let code = KeyCode::keyboard(4);
    let mut desk = Desk::new(M, right_of_external());
    desk.canvas.settings.gap_travel = true;
    desk.show(None);
    desk.start(W, 1000., 1400.);
    desk.picture(W, true);
    desk.key(W, code, true);
    desk.report(W, 0., 100.);
    assert!(desk.routers[W].pointer_in_gap());
    // The system repeats a key that is held.
    desk.key(W, code, true);
    desk.key(W, code, false);
    let key = |pressed| WindowInputEvent::Key { code, pressed };
    let repeat = WindowInputEvent::Repeat { code, n: 1 };
    assert_eq!(desk.pictured, [key(true), repeat, key(false)]);
    assert!(desk.seen.iter().all(Vec::is_empty));
}
