//! A person works at both computers, with two mice, two keyboards and a picture of one computer
//! on the other. What they do is drawn by lot. What they expect is not: a key and a click arrive
//! once and where they are meant for, nothing looks like a tap of a modifier that is none,
//! nothing stays down, and the pointer follows the hand.
//!
//! These limits are known, so nobody expects more:
//! - A click on a picture without the focus only gives it the focus, and the wheel does not reach
//!   it at all.
//! - A modifier counts where it went down, in the picture or outside of it.
//! - What is held in the picture comes up there when the focus or the size of the picture changes.
//! - A modifier can look like a tap when the pointer takes it to the other computer, when the
//!   connection is lost, or when the picture has it and something outside is used.
//! - After a stall the pointer can be one movement behind, and a key that was held all through it
//!   can need a second press.
use super::*;
use system::{SWITCH, TAB};
use viewer::Kind;

const NAMES: [&str; 2] = ["Mac", "PC"];
/// Each keyboard has letters of its own, so a letter tells where it was typed.
const LETTERS: [[u16; 3]; 2] = [[0x04, 0x16, 0x07], [0x0d, 0x0e, 0x18]];
const MODIFIERS: [KeyCode; 4] = [
    KeyCode::LEFT_SHIFT,
    KeyCode::LEFT_CTRL,
    KeyCode::LEFT_ALT,
    KeyCode::LEFT_GUI,
];
/// The farthest that a mouse moves between two reports.
const FARTHEST: f64 = 600.;

/// The same seed gives the same person on every system (splitmix64).
struct Dice(u64);

impl Dice {
    fn roll(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    fn below(&mut self, n: usize) -> usize {
        (self.roll() % n as u64) as usize
    }

    fn chance(&mut self, percent: usize) -> bool {
        self.below(100) < percent
    }

    fn one_of<T: Copy>(&mut self, all: &[T]) -> T {
        all[self.below(all.len())]
    }

    fn share(&mut self) -> f64 {
        (5 + self.below(91)) as f64 / 100.
    }
}

#[derive(Clone, Copy, Debug)]
struct Scene {
    source: usize,
    kind: Kind,
    full: bool,
    /// Where the pointer is at the beginning.
    start: usize,
}

impl Scene {
    fn draw(source: usize, kind: Kind, dice: &mut Dice) -> Self {
        Self {
            source,
            kind,
            full: dice.chance(30),
            start: dice.below(2),
        }
    }

    /// Where the system of the source has the display that the picture shows.
    fn display(self) -> Rect {
        match (self.kind, self.source) {
            // It touches the desktop with a single pixel.
            (Kind::Window, M) => Rect::new(1470., 955., 1920., 1080.),
            (Kind::Window, _) => Rect::new(2560., 1439., 1920., 1080.),
            (Kind::Display, M) => right_of_external(),
            (Kind::Display, _) => left_of_windows(),
        }
    }

    fn words(self) -> String {
        let what = match self.kind {
            Kind::Window => "a window",
            Kind::Display => "a display",
        };
        let what = format!("{what}{}", if self.full { " in full screen" } else { "" });
        let (source, viewer, start) = (NAMES[self.source], NAMES[1 - self.source], NAMES[self.start]);
        format!("the {viewer} shows {what} of the {source}, the pointer is at the {start}")
    }
}

/// A place on the desk, given by the shares of its width and height.
#[derive(Clone, Copy, Debug)]
enum Spot {
    Picture(f64, f64),
    /// Another window of the computer that shows the picture.
    Beside(f64, f64),
    /// The computer that gives it.
    Source(f64, f64),
}

/// Something the person does, with the mouse or the keyboard of one of the computers.
#[derive(Clone, Copy, Debug)]
enum Step {
    Go(usize, Spot),
    Click(usize, MouseButton),
    /// The left button goes down and stays down.
    Press(usize),
    Wheel(usize),
    Type(usize, KeyCode),
    /// A letter or a modifier.
    Hold(usize, KeyCode),
    LetGo(usize, HeldItem),
    /// A modifier and nothing else.
    Tap(usize, KeyCode),
    /// Alt+Tab or Command+Tab for the computer that has the pointer.
    Switch(usize),
    /// The window that the picture shows gets another size.
    Resize,
    /// A notification over the picture comes or goes.
    Cover(bool),
    /// Full screen, or back into a window.
    Fill(bool),
    Minimize,
    BringBack,
    Open,
    Stop(usize),
    Wait,
    /// The connection is lost for a moment.
    Reconnect,
}

/// What comes this way from this computer arrives after the turn, or after the next one.
#[derive(Clone, Copy, Debug)]
struct Late {
    from: usize,
    way: Way,
    over_next: bool,
}

#[derive(Clone, Copy, Debug)]
struct Turn {
    step: Step,
    late: Option<Late>,
}

fn name(at: usize, item: HeldItem) -> String {
    match item {
        WHEEL => "the wheel".into(),
        HeldItem::Button(button) => format!("the {button:?} button").to_lowercase(),
        HeldItem::Key(TAB) => "Tab".into(),
        HeldItem::Key(KeyCode::LEFT_SHIFT) => "Shift".into(),
        HeldItem::Key(KeyCode::LEFT_CTRL) => "Control".into(),
        HeldItem::Key(KeyCode::LEFT_ALT) => ["Option", "Alt"][at].into(),
        HeldItem::Key(KeyCode::LEFT_GUI) => ["Command", "Windows"][at].into(),
        HeldItem::Key(code) if code.page() == KeyCode::PAGE_KEYBOARD && (4..30).contains(&code.usage()) => {
            char::from(b'A' + (code.usage() - 4) as u8).to_string()
        }
        HeldItem::Key(code) => format!("{code:?}"),
    }
}

impl Turn {
    fn words(self) -> String {
        let key = |at, code| name(at, HeldItem::Key(code));
        let step = match self.step {
            Step::Go(mouse, spot) => {
                let place = match spot {
                    Spot::Picture(u, v) => format!("to {u:.3}, {v:.3} of the picture"),
                    Spot::Beside(..) => "beside the picture".into(),
                    Spot::Source(..) => "to the computer that gives the picture".into(),
                };
                format!("{} mouse goes {place}", NAMES[mouse])
            }
            Step::Click(mouse, MouseButton::Left) => format!("{} mouse clicks", NAMES[mouse]),
            Step::Click(mouse, button) => {
                let button = name(mouse, HeldItem::Button(button));
                format!("{} mouse clicks with {button}", NAMES[mouse])
            }
            Step::Press(mouse) => format!("{} mouse presses its button and keeps it down", NAMES[mouse]),
            Step::Wheel(mouse) => format!("{} mouse turns its wheel", NAMES[mouse]),
            Step::Type(at, code) => format!("{} keyboard types {}", NAMES[at], key(at, code)),
            Step::Hold(at, code) => format!("{} keyboard holds {}", NAMES[at], key(at, code)),
            Step::LetGo(at, item) => format!("{} lets go of {}", NAMES[at], name(at, item)),
            Step::Tap(at, code) => format!("{} keyboard taps {}", NAMES[at], key(at, code)),
            Step::Switch(at) => format!("{} keyboard switches to another window", NAMES[at]),
            Step::Resize => "the window changes its size".into(),
            Step::Cover(true) => "a notification comes over the picture".into(),
            Step::Cover(false) => "the notification goes".into(),
            Step::Fill(true) => "the picture goes into full screen".into(),
            Step::Fill(false) => "the picture goes into a window".into(),
            Step::Minimize => "the picture is minimized".into(),
            Step::BringBack => "the picture is brought back".into(),
            Step::Open => "the picture opens".into(),
            Step::Stop(at) => format!("the {} closes the picture", NAMES[at]),
            Step::Wait => "a pause of two seconds".into(),
            Step::Reconnect => "the connection is lost and comes back".into(),
        };
        let Some(late) = self.late else { return step };
        let until = if late.over_next {
            ", also during the next step"
        } else {
            ""
        };
        format!("{step} [{:?} of the {} is late{until}]", late.way, NAMES[late.from])
    }
}

/// A key or a button that the person holds.
#[derive(Clone, Copy, Debug)]
struct Held {
    item: HeldItem,
    /// The computer it is down for, when that is certain.
    place: Option<usize>,
    /// It went down for the picture.
    pictured: bool,
    /// Nothing else has been used since it went down.
    alone: bool,
    /// Whatever its systems take it for, nobody can blame them.
    loose: bool,
}

impl Held {
    fn modifier(&self) -> bool {
        matches!(self.item, HeldItem::Key(code) if code.is_modifier())
    }

    fn button(&self) -> bool {
        matches!(self.item, HeldItem::Button(_))
    }

    /// Whether it is a tap when it comes up, if anybody can say so.
    fn tap(&self) -> Option<bool> {
        let certain = !self.loose && (self.place.is_some() || !self.alone);
        certain.then_some(self.alone)
    }
}

/// A press that has to arrive.
struct Due {
    hand: usize,
    item: HeldItem,
    /// The computer it is meant for. Without one it may be lost.
    place: Option<usize>,
    /// The other one may get it as well.
    also: bool,
    /// Where the pointer is for it.
    spot: Point,
    /// It goes through the picture.
    pictured: bool,
    /// What else is held.
    with: Vec<(usize, Held)>,
    words: &'static str,
}

#[derive(Debug)]
struct Fault {
    kind: String,
    detail: String,
}

fn fault(kind: impl Into<String>, detail: impl Into<String>) -> Result<(), Fault> {
    Err(Fault {
        kind: kind.into(),
        detail: detail.into(),
    })
}

struct Person {
    desk: Desk,
    scene: Scene,
    hands: [Vec<Held>; 2],
    due: Vec<Due>,
    /// The modifiers that have come up, and the hand that held them.
    released: Vec<(usize, Held)>,
    /// Which computer has the pointer, and what `Desk::picture_state` says.
    scenery: (usize, Option<(u64, u64, bool)>),
    /// What is late stays so during the next turn.
    waiting: bool,
    /// Something was late, and the pointer has not moved since.
    shaken: bool,
}

impl Person {
    fn new(scene: Scene) -> Self {
        let mut desk = Desk::new(scene.source, scene.display());
        desk.show(None);
        let (x, y) = [(1000., -300.), (300., 600.)][scene.start];
        desk.start(scene.start, x, y);
        desk.open(scene.kind, scene.full);
        Self {
            scenery: (scene.start, desk.picture_state()),
            desk,
            scene,
            hands: Default::default(),
            due: Vec::new(),
            released: Vec::new(),
            waiting: false,
            shaken: false,
        }
    }

    fn held(&self) -> impl Iterator<Item = (usize, &Held)> {
        let hands = self.hands.iter().enumerate();
        hands.flat_map(|(hand, held)| held.iter().map(move |held| (hand, held)))
    }

    fn holds_a_button(&self) -> bool {
        self.held().any(|(_, held)| held.button())
    }

    /// What this key of keyboard `hand` is on computer `at`.
    fn at_place(&self, at: usize, hand: usize, item: HeldItem) -> HeldItem {
        match item {
            HeldItem::Key(code) => HeldItem::Key(self.desk.routers[at].map_key(IDS[hand], code)),
            button => button,
        }
    }

    /// The computer that has the visible pointer, and where it is there.
    fn pointer(&self) -> (usize, Point) {
        let at = usize::from(self.desk.routers[M].holder != IDS[M]);
        (at, self.desk.cursor[at])
    }

    fn screen(&self, at: usize, p: Point) -> Option<(ScreenId, Rect)> {
        let display = self.desk.displays[at].iter().find(|d| d.bounds.contains(p))?;
        Some((ScreenId::new(IDS[at], display.key.as_str()), display.bounds))
    }

    /// Where a point of a computer is on the desk. A display that nobody sees is not there.
    fn on_the_desk(&self, at: usize, p: Point) -> Option<Point> {
        let layout = &self.desk.routers[at].layout;
        let (screen, _) = self.screen(at, p)?;
        if layout.is_virtual_display(&screen) && layout.shown_on(&screen).is_none() {
            return None;
        }
        layout.to_plane(&ScreenPos::new(screen, p))
    }

    /// How far the pointer goes on its screen for one unit of this mouse.
    fn gain(&self, mouse: usize, at: usize, screen: &ScreenId) -> f64 {
        if mouse == at {
            return 1.;
        }
        let layout = &self.desk.routers[at].layout;
        let hand =
            self.desk.routers[mouse].reference_per_native_unit() * layout.remote_pointer_gain(screen, IDS[mouse]);
        hand / layout.reference_per_native_unit(screen).unwrap_or(hand)
    }

    fn find(&self, spot: Spot) -> Option<(usize, Point)> {
        let (source, viewer) = (self.scene.source, 1 - self.scene.source);
        let picture = self.desk.picture_area();
        let (at, area, u, v) = match spot {
            Spot::Picture(u, v) => (viewer, picture?, u, v),
            // The only monitor there is full.
            Spot::Beside(..) if viewer == W && picture == Some(windows()) => return None,
            Spot::Beside(u, v) => {
                let areas = [Rect::new(200., 200., 800., 500.), Rect::new(60., 900., 600., 400.)];
                (viewer, areas[viewer], u, v)
            }
            Spot::Source(u, v) => {
                let areas = [
                    Rect::new(-300., -950., 1500., 800.),
                    Rect::new(200., 200., 2000., 1000.),
                ];
                (source, areas[source], u, v)
            }
        };
        Some((at, Point::new(area.x + u * area.w, area.y + v * area.h)))
    }

    /// The pointer of the source goes along with the one on the picture.
    fn uses_the_picture(&self) -> bool {
        let (at, p) = self.pointer();
        (at != self.scene.source && self.desk.picture_area().is_some_and(|area| area.contains(p)))
            || self.held().any(|(_, held)| held.pictured && held.button())
    }

    /// What is held may be down somewhere else after this, or nowhere.
    fn notice(&mut self) {
        let scenery = (self.pointer().0, self.desk.picture_state());
        if scenery == self.scenery {
            return;
        }
        let (at, picture) = (scenery.0, self.desk.picture_has_focus(scenery.0));
        let crossed = at != self.scenery.0;
        for held in self.hands.iter_mut().flatten() {
            let goes_along = crossed && held.modifier();
            if held.pictured || (goes_along && picture) {
                held.place = None;
            } else if goes_along {
                held.place = held.place.and(Some(at));
            }
            held.loose |= goes_along;
        }
        self.scenery = scenery;
    }

    /// What was late arrives.
    fn catches_up(&mut self) {
        self.shaken |= self.desk.link.late.is_some();
        self.desk.catch_up();
        self.notice();
    }

    /// Nobody can say any more where something is down that is held.
    fn lose_track(&mut self) {
        for held in self.hands.iter_mut().flatten() {
            (held.place, held.loose) = (None, true);
        }
    }

    /// One movement of the hand.
    fn moves(&mut self, mouse: usize, dx: f64, dy: f64) -> Result<(), Fault> {
        let sure = !std::mem::take(&mut self.shaken) && self.desk.link.late.is_none();
        let (at, from) = self.pointer();
        let here = self.on_the_desk(at, from);
        let other = self.desk.cursor[1 - at];
        let picture = self.uses_the_picture();
        let expected = self.screen(at, from).map(|(screen, bounds)| {
            let gain = self.gain(mouse, at, &screen);
            (Point::new(from.x + dx * gain, from.y + dy * gain), bounds)
        });
        self.desk.report(mouse, dx, dy);
        self.notice();
        let (Some((wanted, bounds)), true) = (expected, sure) else {
            return Ok(());
        };
        let (now_at, to) = self.pointer();
        let inside = Rect::new(bounds.x + 2., bounds.y + 2., bounds.w - 4., bounds.h - 4.);
        let problem = if now_at == at && !picture && !self.uses_the_picture() && self.desk.cursor[1 - at] != other {
            "does not move alone"
        } else if let Some(here) = here {
            let step = self.desk.routers[mouse].reference_per_native_unit() * dx.hypot(dy);
            let far = |p: Point| (p.x - here.x).hypot(p.y - here.y) > 3. * step + 0.01;
            if inside.contains(wanted) {
                let follows = now_at == at && near(to, wanted.x, wanted.y);
                if follows { "" } else { "does not follow the hand" }
            } else if !self.holds_a_button() && self.on_the_desk(now_at, to).is_some_and(far) {
                // What a button drags stays under the pointer of the system.
                "jumps at the edge of a screen"
            } else {
                ""
            }
        } else {
            // It comes back from where nobody has seen it.
            ""
        };
        if problem.is_empty() {
            return Ok(());
        }
        let detail = format!("{} mouse at the {}, {from:?} to {to:?}", NAMES[mouse], NAMES[at]);
        fault(format!("the pointer {problem}"), detail)
    }

    /// The person looks where the pointer is and steers it, slower the closer it gets.
    fn go(&mut self, mouse: usize, spot: Spot) -> Result<(), Fault> {
        let mut still = 0;
        for _ in 0..80 {
            let goal = self.find(spot).and_then(|(there, p)| self.on_the_desk(there, p));
            let Some(goal) = goal else { return Ok(()) };
            let before = self.pointer();
            let (dx, dy) = match self.way_to(mouse, goal) {
                // No hand stops with the very report that crosses an edge.
                Some((dx, dy)) if dx.hypot(dy) < 0.5 => return self.moves(mouse, 1., 1.),
                Some((dx, dy)) => {
                    let far = dx.hypot(dy);
                    let share = (FARTHEST / far).min(if far < 12. { 1. } else { 0.7 });
                    (dx * share, dy * share)
                }
                // Whoever cannot see the pointer moves the mouse to find it.
                None => (3., 3.),
            };
            self.moves(mouse, dx, dy)?;
            let (at, p) = self.pointer();
            let stands = at == before.0 && near(p, before.1.x, before.1.y);
            still = if stands { still + 1 } else { 0 };
            if still == 3 {
                if self.desk.link.late.is_none() {
                    break;
                }
                self.catches_up();
                still = 0;
            }
        }
        // A drag need not get everywhere.
        if self.holds_a_button() {
            return Ok(());
        }
        let (at, p) = self.pointer();
        let detail = format!("{} mouse, {spot:?}, still at the {}, {p:?}", NAMES[mouse], NAMES[at]);
        fault("the pointer does not get where it is steered", detail)
    }

    /// How far the hand has to move this mouse, when the pointer is where one can see it.
    fn way_to(&self, mouse: usize, goal: Point) -> Option<(f64, f64)> {
        let (at, from) = self.pointer();
        let here = self.on_the_desk(at, from)?;
        let (screen, bounds) = self.screen(at, from)?;
        let layout = &self.desk.routers[at].layout;
        let corner = |x, y| layout.to_plane(&ScreenPos::new(screen.clone(), Point::new(bounds.x + x, bounds.y + y)));
        let (a, b) = (corner(0., 0.)?, corner(1., 1.)?);
        let gain = self.gain(mouse, at, &screen);
        let unit = Point::new((b.x - a.x) * gain, (b.y - a.y) * gain);
        Some(((goal.x - here.x) / unit.x, (goal.y - here.y) / unit.y))
    }

    /// What this press is meant for, as the person sees both computers now.
    fn expect(&self, hand: usize, item: HeldItem) -> Due {
        let (at, p) = self.pointer();
        let focus = self.desk.picture_has_focus(at);
        let through = self.desk.through_picture(at, p);
        let (pictured, words) = match item {
            HeldItem::Button(_) if through.is_some() && focus => (true, "into the picture"),
            HeldItem::Button(_) if through.is_some() => (false, "into a picture without the focus"),
            HeldItem::Key(TAB) if hand == at || !focus => (false, "to switch to another window"),
            HeldItem::Key(_) if focus => (true, "for the picture"),
            _ => (false, "outside the picture"),
        };
        // A key belongs to what a button drags outside the picture.
        let mut buttons = self.held().filter(|(_, held)| held.button());
        let drags = buttons.any(|(_, held)| !held.pictured || held.place.is_none());
        let certain = !(focus && drags && matches!(item, HeldItem::Key(_)));
        Due {
            hand,
            item,
            place: certain.then_some(if pictured { self.scene.source } else { at }),
            also: false,
            spot: through.filter(|_| pictured).unwrap_or(p),
            pictured,
            with: self.held().map(|(hand, held)| (hand, *held)).collect(),
            words,
        }
    }

    fn press(&mut self, hand: usize, item: HeldItem) {
        let at = self.pointer().0;
        if item == HeldItem::Key(TAB) && hand == at && self.desk.picture_has_focus(at) {
            // The system needs the modifier that the picture has had, so it gets it now.
            for due in &mut self.due {
                due.also = true;
            }
            for held in &mut self.hands[hand] {
                (held.place, held.pictured) = (Some(at), false);
            }
        }
        let due = self.expect(hand, item);
        let (place, pictured) = (due.place, due.pictured);
        let state = self.desk.picture_state();
        self.due.push(due);
        self.strike(hand, item, true);
        // A picture that keeps the focus keeps its modifiers too.
        let kept = self.desk.picture_state() == state;
        let apart = |held: &Held| held.place.is_none() || held.place != place;
        for held in self.hands.iter_mut().flatten() {
            held.alone = false;
            held.loose |= kept && apart(held);
        }
        if item != WHEEL {
            let alone = self.held().next().is_none();
            let loose = self.held().any(|(_, held)| apart(held));
            self.hands[hand].push(Held {
                item,
                place,
                pictured,
                alone,
                loose,
            });
        }
    }

    fn release(&mut self, hand: usize, item: HeldItem) {
        let Some(i) = self.hands[hand].iter().position(|held| held.item == item) else {
            return;
        };
        let held = self.hands[hand].remove(i);
        if held.modifier() {
            self.released.push((hand, held));
        }
        self.strike(hand, item, false);
    }

    fn strike(&mut self, hand: usize, item: HeldItem, pressed: bool) {
        let event = match item {
            WHEEL => InputEvent::Scroll {
                dx: 0.,
                dy: 1.,
                unit: ScrollUnit::Line,
                phase: ScrollPhase::None,
                wheel_steps: Some(Point::new(0., 1.)),
            },
            HeldItem::Button(button) => InputEvent::Button { button, pressed },
            HeldItem::Key(code) => InputEvent::Key { code, pressed },
        };
        self.desk.event(hand, event);
        self.desk.settle();
        self.notice();
    }

    /// All of them go down, and then they come up.
    fn strikes(&mut self, hand: usize, items: &[HeldItem]) {
        for item in items {
            self.press(hand, *item);
        }
        for item in items.iter().rev() {
            self.release(hand, *item);
        }
    }

    /// Two fingers on keys that mean the same are one more way to use a keyboard, but not one
    /// that tells anything here.
    fn free(&self, hand: usize, code: KeyCode) -> bool {
        [M, W].into_iter().all(|at| {
            let same = |other, item| self.at_place(at, other, item) == self.at_place(at, hand, HeldItem::Key(code));
            !self.held().any(|(other, held)| same(other, held.item))
        })
    }

    /// The key of this keyboard that goes to another window of computer `at` together with Tab.
    fn switch_key(&self, hand: usize, at: usize) -> HeldItem {
        let mut keys = MODIFIERS.into_iter().map(HeldItem::Key);
        keys.find(|key| self.at_place(at, hand, *key) == HeldItem::Key(SWITCH[at]))
            .unwrap()
    }

    /// A step that makes no sense at the moment does nothing, so any of them can be left out.
    fn act(&mut self, step: Step) -> Result<(), Fault> {
        let idle = self.held().next().is_none();
        let free = !self.holds_a_button();
        match step {
            Step::Go(mouse, spot) => self.go(mouse, spot)?,
            Step::Click(mouse, button) if free => self.strikes(mouse, &[HeldItem::Button(button)]),
            Step::Press(mouse) if free => self.press(mouse, HeldItem::Button(MouseButton::Left)),
            Step::Wheel(mouse) if free => self.press(mouse, WHEEL),
            Step::Type(hand, code) if free && self.free(hand, code) => self.strikes(hand, &[HeldItem::Key(code)]),
            Step::Hold(hand, code) if self.free(hand, code) => self.press(hand, HeldItem::Key(code)),
            Step::LetGo(hand, item) => self.release(hand, item),
            Step::Tap(hand, code) if idle => self.strikes(hand, &[HeldItem::Key(code)]),
            Step::Switch(hand) if idle => {
                let switch = self.switch_key(hand, self.pointer().0);
                self.strikes(hand, &[switch, HeldItem::Key(TAB)]);
            }
            Step::Resize => self.desk.resize(),
            Step::Cover(covered) => self.desk.cover(covered),
            Step::Fill(full) if free => self.desk.fill(full),
            Step::Minimize if free => self.desk.minimize(),
            Step::BringBack if free => self.desk.bring_back(),
            Step::Open => self.desk.open(self.scene.kind, self.scene.full),
            Step::Stop(at) => self.desk.stop(at),
            Step::Wait => self.desk.wait(),
            Step::Reconnect => {
                self.lose_track();
                self.desk.reconnect();
            }
            _ => {}
        }
        self.notice();
        Ok(())
    }

    fn turn(&mut self, turn: Turn) -> Result<(), Fault> {
        self.desk.tell_story(|| format!("--- {}", turn.words()));
        // A person needs a moment for everything.
        self.desk.now += 250_000;
        let waited = std::mem::take(&mut self.waiting);
        if let Some(late) = turn.late.filter(|_| !waited) {
            self.desk.link.late = Some((late.from, late.way));
            self.waiting = late.over_next;
        }
        // Whoever steers a pointer that does not follow moves it too far, out of the picture and back.
        let blind = matches!((turn.step, self.desk.link.late), (Step::Go(..), Some((_, Way::Input))));
        self.act(turn.step)?;
        if self.waiting {
            return Ok(());
        }
        // Everything arrives, and the person looks at both screens.
        self.catches_up();
        if waited || blind {
            // Whoever goes on while something is on its way cannot say where the rest has to
            // arrive. What they find afterwards counts all the same.
            self.lose_track();
            self.due.clear();
            self.released.clear();
            for system in &mut self.desk.systems {
                system.seen.clear();
                system.taps.clear();
            }
        }
        self.judge_presses()?;
        self.judge_taps()?;
        self.judge_state()
    }

    fn judge_presses(&mut self) -> Result<(), Fault> {
        let mut seen = [M, W].map(|at| std::mem::take(&mut self.desk.systems[at].seen));
        for due in std::mem::take(&mut self.due) {
            let hits = [M, W].map(|at| {
                let item = self.at_place(at, due.hand, due.item);
                let i = seen[at].iter().position(|s| s.item == item)?;
                Some(seen[at].remove(i))
            });
            let (modifier, what) = match due.item {
                WHEEL => (false, "the wheel"),
                HeldItem::Button(_) => (false, "a click"),
                HeldItem::Key(code) if code.is_modifier() => (true, "a modifier"),
                HeldItem::Key(TAB) => (false, "Tab"),
                HeldItem::Key(_) => (false, "a letter"),
            };
            // The window that shows the picture does nothing with a letter.
            let arrived = |at: &usize| hits[*at].as_ref().is_some_and(|s| !s.unused || what != "a letter");
            let places: Vec<_> = [M, W].into_iter().filter(arrived).collect();
            let what = format!("{what} {}", due.words);
            let detail = format!("{} of the {}", name(due.hand, due.item), NAMES[due.hand]);
            let problem = match (places.as_slice(), due.place) {
                ([_, _], _) if !due.also => "arrives at both computers",
                ([], Some(_)) => "is lost",
                ([at], Some(place)) if *at != place => "goes to the other computer only",
                _ => "",
            };
            if !problem.is_empty() {
                return fault(format!("{what} {problem}"), detail);
            }
            let Some((at, hit)) = due.place.and_then(|at| Some((at, hits[at].as_ref()?))) else {
                continue;
            };
            if matches!(due.item, HeldItem::Button(_)) && !near(hit.at, due.spot.x, due.spot.y) {
                let detail = format!("{detail}, {:?} in place of {:?}", hit.at, due.spot);
                return fault(format!("{what} lands somewhere else"), detail);
            }
            if modifier {
                continue;
            }
            let modifiers = || due.with.iter().filter(|(_, held)| held.modifier());
            for (hand, held) in modifiers().filter(|(_, held)| held.place == due.place) {
                let wanted = self.at_place(at, *hand, held.item);
                if !hit.with.iter().any(|code| HeldItem::Key(*code) == wanted) {
                    let detail = format!("{detail}, without {} of the {}", name(*hand, held.item), NAMES[*hand]);
                    return fault(format!("{what} lacks a modifier"), detail);
                }
            }
            for code in &hit.with {
                let has = HeldItem::Key(*code);
                if !modifiers().any(|(hand, held)| self.at_place(at, *hand, held.item) == has) {
                    let detail = format!("{detail}, with {}", name(at, has));
                    return fault(format!("{what} has a modifier that nobody holds"), detail);
                }
            }
        }
        for at in [M, W] {
            for s in &seen[at] {
                // Modifiers go along with the pointer, and the router has presses of its own to
                // hide them.
                if !matches!(s.item, HeldItem::Key(code) if code.is_modifier() || code == KeyCode::MENU_MASK) {
                    let detail = format!("{} at the {}", name(at, s.item), NAMES[at]);
                    return fault("something arrives once more", detail);
                }
            }
        }
        Ok(())
    }

    /// Alone some modifiers mean something to a system or to a program that waits for them: they
    /// open a menu, switch the language of an input method or start a dictation. So whatever
    /// looks like a tap has to be one, and the other way round.
    fn judge_taps(&mut self) -> Result<(), Fault> {
        let mut released = std::mem::take(&mut self.released);
        for at in [M, W] {
            for code in std::mem::take(&mut self.desk.systems[at].taps) {
                let matters = matches!(code, KeyCode::LEFT_SHIFT | KeyCode::LEFT_ALT)
                    || (OS[at] == Os::Windows && code == KeyCode::LEFT_GUI);
                let same = |hand, held: &Held| self.at_place(at, hand, held.item) == HeldItem::Key(code);
                let unsure = |(hand, held): (usize, &Held)| held.tap().is_none() && same(hand, held);
                let gone = released.iter().map(|(hand, held)| (*hand, held));
                if !matters || gone.chain(self.held()).any(unsure) {
                    continue;
                }
                let made = |(hand, held): &(usize, Held)| {
                    held.tap() == Some(true) && held.place == Some(at) && same(*hand, held)
                };
                let Some(i) = released.iter().position(made) else {
                    let kind = format!("a lone {} that nobody has tapped", name(at, HeldItem::Key(code)));
                    return fault(kind, format!("at the {}", NAMES[at]));
                };
                released.remove(i);
            }
        }
        for (hand, held) in released.iter().filter(|(_, held)| held.tap() == Some(true)) {
            let at = held.place.unwrap();
            let key = self.at_place(at, *hand, held.item);
            if matches!(key, HeldItem::Key(KeyCode::LEFT_SHIFT | KeyCode::LEFT_ALT)) {
                let detail = format!("of the {}, at the {}", NAMES[*hand], NAMES[at]);
                return fault(format!("a tap of {} is not taken for one", name(at, key)), detail);
            }
        }
        Ok(())
    }

    fn judge_state(&self) -> Result<(), Fault> {
        if self.desk.routers[M].holder != self.desk.routers[W].holder {
            return fault("the computers do not agree which of them has the pointer", "");
        }
        for at in [M, W] {
            let held = |item| {
                let mut all = self.held().map(|(hand, held)| self.at_place(at, hand, held.item));
                all.any(|held| held == item)
            };
            if let Some(item) = self.desk.systems[at].down().find(|item| !held(*item)) {
                let detail = format!("{} at the {}", name(at, item), NAMES[at]);
                return fault("something stays down that nobody holds", detail);
            }
        }
        Ok(())
    }

    /// The person lets go of everything and goes on without the picture.
    fn finish(&mut self) -> Result<(), Fault> {
        let held = self.held().map(|(hand, held)| Step::LetGo(hand, held.item));
        let mut steps: Vec<_> = held.collect();
        steps.extend([Step::Wait, Step::Stop(1 - self.scene.source)]);
        for hand in [M, W] {
            for spot in [Spot::Source(0.4, 0.6), Spot::Beside(0.6, 0.4)] {
                steps.extend([
                    Step::Go(hand, spot),
                    Step::Click(hand, MouseButton::Left),
                    Step::Type(hand, KeyCode::keyboard(LETTERS[hand][0])),
                    Step::Tap(hand, KeyCode::LEFT_ALT),
                    Step::Hold(hand, KeyCode::LEFT_CTRL),
                    Step::Click(hand, MouseButton::Left),
                    Step::LetGo(hand, HeldItem::Key(KeyCode::LEFT_CTRL)),
                ]);
            }
        }
        for step in steps {
            self.turn(Turn { step, late: None })?;
        }
        Ok(())
    }

    /// What such a person may do next, weighted roughly like a working day.
    fn draw(&self, dice: &mut Dice, last: &mut [usize; 2]) -> Turn {
        for hand in last.iter_mut() {
            if dice.chance(25) {
                *hand = 1 - *hand;
            }
        }
        let [mouse, keyboard] = *last;
        let button = self.held().find(|(_, held)| held.button());
        let key = self.held().find(|(_, held)| !held.button());
        let mover = button.map_or(mouse, |(hand, _)| if dice.chance(85) { hand } else { mouse });
        let edge = dice.one_of(&[0.002, 0.998]);
        let (u, v) = (dice.share(), dice.share());
        let spot = match dice.below(20) {
            0..5 => Spot::Beside(u, v),
            5..10 => Spot::Source(u, v),
            10 => Spot::Picture(edge, v),
            11 => Spot::Picture(u, edge),
            // A notification comes here.
            12 => Spot::Picture(0.8, 0.1),
            _ => Spot::Picture(u, v),
        };
        let [shift, control, option, command] = MODIFIERS;
        let modifier = dice.one_of(&[option, option, option, shift, shift, control, command]);
        let letter = KeyCode::keyboard(dice.one_of(&LETTERS[keyboard]));
        let which = [MouseButton::Left, MouseButton::Right][usize::from(dice.chance(25))];
        let hold = if dice.chance(75) { modifier } else { letter };
        let switching = if dice.chance(75) { self.pointer().0 } else { keyboard };
        let free = usize::from(button.is_none());
        let open = usize::from(self.desk.picture_open());
        let gone = usize::from(self.desk.picture_area().is_none());
        let mut steps = vec![
            (26, Step::Go(mover, spot)),
            (20 * free, Step::Click(mouse, which)),
            (7 * free, Step::Press(mouse)),
            (8 * free, Step::Wheel(mouse)),
            (20 * free, Step::Type(keyboard, letter)),
            (12, Step::Hold(keyboard, hold)),
            (8, Step::Tap(keyboard, modifier)),
            (6, Step::Switch(switching)),
            (5 * open, Step::Resize),
            (4 * open, Step::Cover(dice.chance(60))),
            (3 * open, Step::Fill(!self.desk.picture_full())),
            (2 * open, Step::Minimize),
            (30 * open * gone, Step::BringBack),
            (40 * (1 - open), Step::Open),
            (3 * open, Step::Stop(dice.below(2))),
            (3, Step::Wait),
            (1, Step::Reconnect),
        ];
        steps.extend(button.map(|(hand, held)| (30, Step::LetGo(hand, held.item))));
        steps.extend(key.map(|(hand, held)| (20, Step::LetGo(hand, held.item))));
        let mut n = dice.below(steps.iter().map(|(weight, _)| weight).sum());
        let chosen = steps.into_iter().find(|(weight, _)| {
            let here = n < *weight;
            n = n.saturating_sub(*weight);
            here
        });
        let step = chosen.unwrap().1;
        let often = if matches!(step, Step::Resize) { 60 } else { 12 };
        let late = dice.chance(often).then(|| {
            let way = dice.one_of(&[Way::Input, Way::Input, Way::Windows, Way::Media, Way::Screen]);
            Late {
                from: dice.below(2),
                way,
                // The interface is quicker than the person's next move.
                over_next: way != Way::Screen && dice.chance(50),
            }
        });
        Turn { step, late }
    }
}

impl Desk {
    /// Nobody touches anything for two seconds. The computers compare what is held.
    fn wait(&mut self) {
        self.now += 2_100_000;
        for at in [M, W] {
            self.routers[at].tick(self.now);
        }
        self.settle();
        for at in [M, W] {
            for message in self.routers[at].heartbeat_messages(IDS[1 - at]) {
                self.post(at, Way::Input, Parcel::Input(message));
            }
        }
        self.settle();
    }
}

/// The person of this seed. The turns are there even when one of them panics.
fn live(source: usize, kind: Kind, seed: u64, turns: &mut Vec<Turn>) -> (Scene, Result<(), Fault>) {
    let mut dice = Dice(seed);
    let scene = Scene::draw(source, kind, &mut dice);
    let mut person = Person::new(scene);
    let mut last = [dice.below(2), dice.below(2)];
    for _ in 0..4 + dice.below(28) {
        let turn = person.draw(&mut dice, &mut last);
        turns.push(turn);
        if let Err(fault) = person.turn(turn) {
            return (scene, Err(fault));
        }
    }
    (scene, person.finish())
}

/// What goes wrong first, and all that has happened until then.
fn play(scene: Scene, turns: &[Turn], tell: bool) -> (Result<(), Fault>, String) {
    let mut person = Person::new(scene);
    person.desk.story = tell.then(String::new);
    let mut done = turns.iter().try_for_each(|turn| person.turn(*turn));
    if done.is_ok() {
        done = person.finish();
    }
    (done, person.desk.story.unwrap_or_default())
}

/// Leaves out what does not matter for a fault.
fn shorten(mut turns: Vec<Turn>, fails: impl Fn(&[Turn]) -> bool) -> Vec<Turn> {
    let mut size = turns.len();
    while size > 0 {
        let mut at = 0;
        while at < turns.len() {
            let mut fewer = turns.clone();
            fewer.drain(at..(at + size).min(turns.len()));
            if fails(&fewer) {
                turns = fewer;
            } else {
                at += size;
            }
        }
        size /= 2;
    }
    for at in 0..turns.len() {
        let mut calm = turns.clone();
        if calm[at].late.take().is_some() && fails(&calm) {
            turns = calm;
        }
    }
    turns
}

/// Names the person when it is the code itself that panics.
struct Alive(u64);

impl Drop for Alive {
    fn drop(&mut self) {
        if std::thread::panicking() {
            eprintln!("It was person {}.", self.0);
        }
    }
}

/// Many people. The first one who meets a fault shows the shortest way to it.
fn everyone(source: usize, kind: Kind) {
    for seed in 0..1000 {
        let _alive = Alive(seed);
        let mut turns = Vec::new();
        let (scene, Err(found)) = live(source, kind, seed, &mut turns) else {
            continue;
        };
        let same = |turns: &[Turn]| play(scene, turns, false).0.is_err_and(|fault| fault.kind == found.kind);
        let turns = shorten(turns, same);
        let (Err(Fault { kind, detail }), story) = play(scene, &turns, true) else {
            unreachable!("the shortest way leads to the same fault");
        };
        let words: Vec<_> = turns.iter().map(|turn| turn.words()).collect();
        panic!("{kind} ({detail})\n{}: {}\n\n{story}", scene.words(), words.join("; "));
    }
}

#[test]
fn a_window_of_the_mac_on_the_pc() {
    everyone(M, Kind::Window);
}

#[test]
fn a_display_of_the_mac_on_the_pc() {
    everyone(M, Kind::Display);
}

#[test]
fn a_window_of_the_pc_on_the_mac() {
    everyone(W, Kind::Window);
}

#[test]
fn a_display_of_the_pc_on_the_mac() {
    everyone(W, Kind::Display);
}
