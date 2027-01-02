//! Throwaway: a PC that this test plays shows the extended display of this Mac, over a network that
//! does not hold. The real backend gives the display, and a program on it writes down what arrives.
use super::super::*;
use super::air::{Air, Weather};
use super::tale::{Tale, inside, pointers};
use super::{found, join, linked, rest};
use crate::api::{ApiEvent, DeviceKey};
use crate::remote::RemoteApi;
use objc2_core_graphics::{
    CGDisplayBounds, CGEvent, CGEventField, CGEventSource, CGEventSourceStateID, CGEventTapLocation, CGEventType,
    CGMouseButton,
};
use objc2_foundation::NSPoint;
use oink_foundation::DeviceId;
use oink_foundation::input::MouseButton;
use oink_foundation::window_share::{
    ViewerSize, WindowDirection, WindowGeometry, WindowRect, WindowSession, WindowState, WindowSurface,
};
use oink_video::cursor::CursorSample;
use oink_video::receiver::{ReceivedFrame, Receiver};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::ffi::c_void;
use std::io::BufRead;
use std::net::{Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::{SystemTime, UNIX_EPOCH};

mod windows;

/// Where each computer finds the other one, and where after a change of the address.
const HERE: Ipv4Addr = Ipv4Addr::new(127, 77, 0, 1);
const THERE: Ipv4Addr = Ipv4Addr::new(127, 77, 0, 2);
/// The backend learns the first one when it starts.
const VIEWER_PORT: u16 = 47901;
const SOURCE_PORT: u16 = 47902;
/// The picture fills the screen of the PC.
const AREA: WindowRect = WindowRect {
    x: 0.,
    y: 0.,
    width: 1920.,
    height: 1080.,
};
const KEY_A: u16 = 4;
const KEY_B: u16 = 5;
/// The letters from c to j are tapped one after the other.
const LETTERS: u16 = 6;
/// No new trouble after this many seconds.
const ENOUGH: f64 = 2400.;
/// A longer break ends the display on both sides.
const TOO_LONG: f64 = 35.;
/// So many bytes of the video since a whole picture are kept to look at, and of so many whole pictures.
const TO_LOOK_AT: usize = 1_200_000;
const GROUPS: usize = 24;
/// What a log says about the two connections.
const TELLING: &[&str] = &[
    "connection state",
    "disconnected",
    "session closed",
    "lane ended",
    "receive stopped",
    "gave up",
    "timed out",
    "Peer path changed",
    "nterrupted",
    "recover",
    "resum",
    "restor",
    "cursor",
    "dial",
    "packet guard",
    "adjusting",
    "first encoded frame",
    "UDP receive buffer",
];
/// These come every second or every ten and are kept for the tables at the end.
const RATES: &[&str] = &["window video rate", "window video motion", "trial second"];

/// The clock on the wall, in milliseconds. The program on the display writes the same.
fn clock() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs_f64() * 1000.
}

#[derive(Clone, Copy)]
struct Picture {
    at: f64,
    whole: bool,
    size: usize,
    session: usize,
    /// How long ago its last packet went through the network, how long the packets took to come in, and
    /// how long the complete picture has waited. In milliseconds.
    wire: f64,
    gather: f64,
    ready: f64,
}

/// A whole picture with those that build on it.
#[derive(Clone, Default)]
struct Group {
    times: Vec<f64>,
    video: Vec<u8>,
}

/// A click or a key on its way. The system has already chosen the program and the window for it.
#[derive(Clone, Copy)]
struct Tapped {
    at: f64,
    kind: u32,
    place: (f64, f64),
    program: i64,
    window: i64,
}

#[derive(Default)]
struct Log {
    lines: Mutex<Vec<(f64, String)>>,
    pictures: Mutex<Vec<Picture>>,
    /// The pointer that comes beside the picture, and when it is taken away.
    pointer: Mutex<Vec<(f64, bool)>>,
    /// Whether the picture itself has the pointer in it.
    inside: Mutex<Vec<(f64, bool)>>,
    clicks: Mutex<Vec<(f64, f64, f64)>>,
    /// What reached the window on the display.
    stage: Mutex<Vec<(f64, String)>>,
    tapped: Mutex<Vec<Tapped>>,
    /// When the pointer of the Mac moved.
    moved: Mutex<Vec<f64>>,
    keys: Mutex<Vec<(f64, bool)>>,
    buttons: Mutex<Vec<(f64, bool)>>,
    links: Mutex<Vec<(f64, bool)>>,
    /// Which side says that the connection is interrupted, and when it no longer does.
    waits: Mutex<Vec<(f64, &'static str, bool)>>,
    /// The video since its last whole pictures. Of a film only the beginning.
    groups: Mutex<VecDeque<Group>>,
    /// What the source writes about its video every second and every ten.
    rates: Mutex<Vec<(f64, String)>>,
    /// How many packets had got through and how many had not.
    air: Mutex<Vec<(f64, u64, u64)>>,
    /// What the machine was busy with.
    load: Mutex<Vec<(f64, String)>>,
    /// The mouse of the Mac itself moves on the display, and nobody at the PC is in the picture.
    own: AtomicBool,
    /// That mouse is on the display but nobody touches it.
    rests: AtomicBool,
    /// The PC clicks two and a half times as often.
    quick: AtomicBool,
    screens: Mutex<Vec<(f64, usize)>>,
    /// The session as each side has it.
    sessions: Mutex<HashMap<&'static str, WindowSession>>,
    /// The single windows as each side has them.
    windows: Mutex<HashMap<(&'static str, String), String>>,
    /// When the viewer said of which revision that it has a picture of it, or that it waits for one.
    takes: Mutex<Vec<(f64, u64, bool)>>,
    ended: Mutex<Vec<(f64, &'static str, String)>>,
}

impl Log {
    fn note(&self, what: String) {
        self.lines.lock().unwrap().push((clock(), what));
    }

    fn takes(&self, revision: u64, ready: bool) {
        self.takes.lock().unwrap().push((clock(), revision, ready));
        let word = if ready {
            "has a picture of"
        } else {
            "waits for a picture of"
        };
        self.note(format!("the viewer {word} revision {revision}"));
    }

    fn told(&self, who: &'static str, session: &WindowSession) {
        if !session.display {
            let now = format!(
                "{:?}, revision {}, anchor {}, interrupted {}, {:?}",
                session.state,
                session.geometry.revision,
                session.geometry.rtp_timestamp.is_some(),
                session.interrupted,
                session.error
            );
            let key = (who, session.id.clone());
            let before = self.windows.lock().unwrap().insert(key, now.clone());
            if before.as_ref() != Some(&now) {
                self.note(format!("the {who} has the window: {now}"));
            }
            return;
        }
        let short = |session: &WindowSession| {
            let mut all = serde_json::to_value(session).unwrap();
            for known in [
                "id",
                "peer",
                "source_window",
                "geometry",
                "offer_sdp",
                "direction",
                "display",
                "source_display_key",
                "place",
                "held",
                "released",
                "icon",
                "minimized",
                "show_in",
            ] {
                all.as_object_mut().unwrap().remove(known);
            }
            format!("{}… {all}", &session.id[..4])
        };
        let before = self.sessions.lock().unwrap().insert(who, session.clone());
        let now = short(session);
        if before.as_ref().map(short).as_ref() == Some(&now) {
            return;
        }
        if before.is_some_and(|before| before.interrupted) != session.interrupted {
            self.waits.lock().unwrap().push((clock(), who, session.interrupted));
        }
        if !lives(session) {
            let reason = session.error.clone().unwrap_or_else(|| "without a reason".into());
            self.ended.lock().unwrap().push((clock(), who, reason));
        }
        self.note(format!("the {who} has the session {now}"));
    }

    fn session(&self, who: &'static str) -> Option<WindowSession> {
        let sessions = self.sessions.lock().unwrap();
        sessions.get(who).filter(|session| lives(session)).cloned()
    }
}

fn lives(session: &WindowSession) -> bool {
    matches!(session.state, WindowState::Connecting | WindowState::Ready)
}

/// Whether the last picture that came is one of this geometry. The real viewer asks the same.
fn reaches(geometry: &WindowGeometry, last: Option<u32>) -> bool {
    let (Some(anchor), Some(last)) = (geometry.rtp_timestamp, last) else {
        return false;
    };
    last.wrapping_sub(anchor) < 0x8000_0000
}

fn shown(node: &Node) -> Option<WindowSession> {
    let mut sessions = node.window_share_sessions().unwrap_or_default();
    sessions.retain(|s| s.display && s.direction == WindowDirection::Viewer && lives(s));
    sessions.pop()
}

/// What the system calls for every event: where from, its kind, the event, and what belongs to the tap.
type Tap = extern "C" fn(*mut c_void, u32, *mut c_void, *mut c_void) -> *mut c_void;

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGGetActiveDisplayList(most: u32, displays: *mut u32, count: *mut u32) -> i32;
    fn CGMainDisplayID() -> u32;
    fn CGEventTapCreate(tap: u32, place: u32, options: u32, kinds: u64, call: Tap, with: *mut c_void) -> *mut c_void;
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    static kCFRunLoopCommonModes: *const c_void;
    fn CFMachPortCreateRunLoopSource(memory: *const c_void, port: *mut c_void, order: isize) -> *mut c_void;
    fn CFRunLoopGetCurrent() -> *mut c_void;
    fn CFRunLoopAddSource(run_loop: *mut c_void, source: *mut c_void, mode: *const c_void);
    fn CFRunLoopRun();
}

extern "C" fn tapped(_: *mut c_void, kind: u32, event: *mut c_void, log: *mut c_void) -> *mut c_void {
    // SAFETY: The log was given with the tap and is never dropped.
    let log = unsafe { &*log.cast::<Log>() };
    if !matches!(kind, 1 | 2 | 10 | 11) {
        log.note(format!("the tap of the trial is off: {kind:#x}"));
        return event;
    }
    // SAFETY: The event is good until this returns.
    let of = unsafe { event.cast::<CGEvent>().as_ref() };
    let place = CGEvent::location(of);
    log.tapped.lock().unwrap().push(Tapped {
        at: clock(),
        kind,
        place: (place.x, place.y),
        program: CGEvent::integer_value_field(of, CGEventField::EventTargetUnixProcessID),
        window: CGEvent::integer_value_field(of, CGEventField::MouseEventWindowUnderMousePointer),
    });
    event
}

/// Sees the clicks and the keys after the system has chosen who gets them.
fn watch_events(log: Arc<Log>) {
    let kinds = (1 << 1) | (1 << 2) | (1 << 10) | (1 << 11);
    let log = Arc::into_raw(log);
    // SAFETY: The log is never dropped, and everything that belongs to the tap stays on this thread.
    unsafe {
        let tap = CGEventTapCreate(2, 1, 1, kinds, tapped, log.cast_mut().cast());
        if tap.is_null() {
            println!("   the trial may not watch the events");
            return;
        }
        let source = CFMachPortCreateRunLoopSource(std::ptr::null(), tap, 0);
        CFRunLoopAddSource(CFRunLoopGetCurrent(), source, kCFRunLoopCommonModes);
        CFRunLoopRun();
    }
}

fn program(pid: i64) -> String {
    let told = std::process::Command::new("ps")
        .args(["-p", &pid.to_string(), "-o", "comm="])
        .output();
    let path = told.map(|told| String::from_utf8_lossy(&told.stdout).trim().to_owned());
    path.unwrap_or_default()
        .rsplit('/')
        .next()
        .unwrap_or_default()
        .to_owned()
}

/// The displays beside the main one.
fn unseen() -> Vec<u32> {
    let mut all = [0; 8];
    let mut count = 0;
    // SAFETY: Both pointers are good for the lengths that go with them.
    let main = unsafe {
        CGGetActiveDisplayList(8, all.as_mut_ptr(), &mut count);
        CGMainDisplayID()
    };
    all[..count as usize].iter().copied().filter(|id| *id != main).collect()
}

/// How long it takes to count, by the clock on the wall and by the time this thread really ran.
fn count() -> (f64, f64) {
    let ran = || {
        let mut now = libc::timespec { tv_sec: 0, tv_nsec: 0 };
        // SAFETY: The place is good for one time.
        unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut now) };
        now.tv_sec as f64 * 1000. + now.tv_nsec as f64 / 1e6
    };
    let (began, before, mut x) = (Instant::now(), ran(), 1u64);
    for n in 0..1_000_000u64 {
        x = std::hint::black_box(x.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(n));
    }
    (began.elapsed().as_secs_f64() * 1000., ran() - before)
}

/// Every five seconds the programs that took the most of the machine, and how long a piece of work
/// takes that never changes.
fn watch_load(log: &Log, air: &Air) {
    let (mut before, mut at) = (HashMap::<String, f64>::new(), Instant::now());
    loop {
        for _ in 0..5 {
            std::thread::sleep(Duration::from_secs(1));
            let (passed, lost) = air.counts();
            log.air.lock().unwrap().push((clock(), passed, lost));
        }
        let told = std::process::Command::new("ps")
            .args(["-Ac", "-o", "pid,time,comm"])
            .output();
        let told = told.map(|told| String::from_utf8_lossy(&told.stdout).into_owned());
        let mut now = HashMap::new();
        for line in told.unwrap_or_default().lines().skip(1) {
            let mut words = line.split_whitespace();
            let (Some(pid), Some(time)) = (words.next(), words.next()) else {
                continue;
            };
            let part = |all: f64, part: &str| all * 60. + part.parse::<f64>().unwrap_or(0.);
            let name = words.collect::<Vec<_>>().join(" ");
            now.insert(format!("{name} ({pid})"), time.split(':').fold(0., part));
        }
        let seconds = at.elapsed().as_secs_f64();
        at = Instant::now();
        let share = |(name, all): (&String, &f64)| {
            let earlier = before.get(name).copied().unwrap_or(*all);
            ((all - earlier) / seconds * 100., name.clone())
        };
        let mut busy: Vec<(f64, String)> = now.iter().map(share).collect();
        busy.sort_by(|a, b| b.0.total_cmp(&a.0));
        let whole: f64 = busy.iter().map(|one| one.0).sum();
        let most: Vec<_> = busy
            .iter()
            .take(6)
            .map(|(part, name)| format!("{name} {part:.0} %"))
            .collect();
        let (wall, own) = count();
        let text = format!("work {wall:.1}/{own:.1} ms, busy {whole:.0} %: {}", most.join(", "));
        log.load.lock().unwrap().push((clock(), text));
        before = now;
    }
}

/// The number that a line of the log gives for this word.
fn value(line: &str, word: &str) -> f64 {
    let mut all = line.split_whitespace().filter_map(|part| part.split_once('='));
    let found = all.find(|(name, _)| *name == word);
    found.and_then(|(_, value)| value.parse().ok()).unwrap_or(f64::NAN)
}

/// The middle one and the greatest.
fn middle_and_most(all: impl Iterator<Item = f64>) -> (f64, f64) {
    let mut all: Vec<f64> = all.filter(|one| one.is_finite()).collect();
    all.sort_by(f64::total_cmp);
    let of = |place: usize| all.get(place).copied().unwrap_or(f64::NAN);
    (of(all.len() / 2), of(all.len().max(1) - 1))
}

fn watch_mac(log: &Log) {
    let spot = || {
        let at = CGEvent::location(CGEvent::new(None).as_deref());
        (at.x, at.y)
    };
    let (mut screens, mut down, mut pressed, mut at, mut turn) = (unseen(), [false; 2], false, spot(), 0);
    loop {
        std::thread::sleep(Duration::from_millis(8));
        turn += 1;
        if turn % 3 == 0 {
            let now = unseen();
            if now != screens {
                log.note(format!("the Mac has {} display(s) beside its own: {now:?}", now.len()));
                log.screens.lock().unwrap().push((clock(), now.len()));
                screens = now;
            }
        }
        for (number, (name, code)) in [("a", 0), ("b", 11)].into_iter().enumerate() {
            let pressed = CGEventSource::key_state(CGEventSourceStateID::CombinedSessionState, code);
            if pressed != down[number] {
                down[number] = pressed;
                log.note(format!(
                    "the key {name} is {} at the Mac",
                    if pressed { "down" } else { "up" }
                ));
                if number == 0 {
                    log.keys.lock().unwrap().push((clock(), pressed));
                }
            }
        }
        let button = CGEventSource::button_state(CGEventSourceStateID::CombinedSessionState, CGMouseButton::Left);
        if button != pressed {
            pressed = button;
            log.buttons.lock().unwrap().push((clock(), button));
        }
        let now = spot();
        if now != at {
            at = now;
            log.moved.lock().unwrap().push(clock());
        }
    }
}

/// The person at the Mac moves their own mouse on the display that the PC shows.
fn own_hand(log: &Log) {
    let (mut x, mut y) = (260., 200.);
    loop {
        std::thread::sleep(Duration::from_millis(8));
        if !log.own.load(Ordering::Relaxed) {
            continue;
        }
        let Some(display) = unseen().first().copied() else {
            continue;
        };
        let screen = CGDisplayBounds(display);
        if log.rests.load(Ordering::Relaxed) {
            let now = CGEvent::location(CGEvent::new(None).as_deref());
            let (right, down) = (now.x - screen.origin.x, now.y - screen.origin.y);
            if (0. ..screen.size.width).contains(&right) && (0. ..screen.size.height).contains(&down) {
                continue;
            }
            (x, y) = (600., 400.);
        } else {
            x += 1.;
            if x > 900. {
                (x, y) = (260., if y > 480. { 200. } else { y + 20. });
            }
        }
        let at = NSPoint::new(screen.origin.x + x, screen.origin.y + y);
        let source = CGEventSource::new(CGEventSourceStateID::HIDSystemState);
        let event =
            CGEvent::new_mouse_event(source.as_deref(), CGEventType::MouseMoved, at, CGMouseButton::Left).unwrap();
        CGEvent::set_double_value_field(Some(&event), CGEventField::MouseEventDeltaX, 1.);
        CGEvent::post(CGEventTapLocation::HIDEventTap, Some(&event));
    }
}

fn watch_link(log: &Log, node: &Node, peer: DeviceId) {
    let mut before = linked(node, peer);
    loop {
        std::thread::sleep(Duration::from_millis(5));
        let now = linked(node, peer);
        if now != before {
            before = now;
            let word = if now { "is there again" } else { "is lost" };
            log.note(format!("the control connection {word} at the viewer"));
            log.links.lock().unwrap().push((clock(), now));
        }
    }
}

fn read_stage(log: &Log, record: &Path) {
    let mut file = std::io::BufReader::new(std::fs::File::open(record).unwrap());
    let mut line = String::new();
    loop {
        if file.read_line(&mut line).unwrap_or(0) == 0 || !line.ends_with('\n') {
            std::thread::sleep(Duration::from_millis(5));
            continue;
        }
        if let Some((at, what)) = line.trim_end().split_once(' ')
            && let Ok(at) = at.parse::<f64>()
        {
            if [
                "window",
                "in front",
                "on screen",
                "under the pointer",
                "active",
                "inactive",
            ]
            .iter()
            .any(|word| what.starts_with(word))
            {
                log.lines.lock().unwrap().push((at, format!("the {what}")));
            }
            log.stage.lock().unwrap().push((at, what.to_owned()));
        }
        line.clear();
    }
}

enum Wish {
    Key(u16, bool),
    Button(bool),
    Clicks(bool),
    Letters(bool),
    Moves(bool),
}

/// The mouse and the keyboard of the PC. Once the mouse moves it never rests.
fn hand(input: &FakeInput, log: &Log, wishes: &mpsc::Receiver<Wish>) {
    let (mut x, mut y, mut turn) = (260., 200., 0u64);
    let (mut moves, mut clicks, mut down, mut letters, mut held) = (false, false, false, false, None);
    let button = |pressed: bool| {
        input.feed(&CapturedEvent {
            physical: true,
            event: InputEvent::Button {
                button: MouseButton::Left,
                pressed,
            },
            source: SourceKind::Mouse,
            time_us: 0,
            cursor: input.cursor_position().ok(),
        });
    };
    loop {
        match wishes.recv_timeout(Duration::from_millis(8)) {
            Ok(Wish::Key(usage, pressed)) => {
                key(input, KeyCode::keyboard(usage), pressed);
                log.note(format!("the PC: key {usage} {}", if pressed { "down" } else { "up" }));
                continue;
            }
            Ok(Wish::Button(pressed)) => {
                button(pressed);
                log.note(format!("the PC: button {}", if pressed { "down" } else { "up" }));
                continue;
            }
            Ok(Wish::Clicks(on)) => {
                clicks = on;
                continue;
            }
            Ok(Wish::Moves(on)) => {
                moves = on;
                continue;
            }
            Ok(Wish::Letters(on)) => {
                letters = on;
                continue;
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return,
        }
        if !moves {
            continue;
        }
        turn += 1;
        x += 1.;
        if x > 900. {
            (x, y) = (260., if y > 480. { 200. } else { y + 20. });
        }
        let next = Point::new(AREA.x + x, AREA.y + y);
        let at = input.cursor_position().unwrap();
        input.feed(&CapturedEvent {
            physical: true,
            event: InputEvent::PointerDelta {
                dx: next.x - at.x,
                dy: next.y - at.y,
            },
            source: SourceKind::Mouse,
            time_us: 0,
            cursor: Some(next),
        });
        input.set_cursor(next);
        // Every click has a place of its own, so that it can be told from the others.
        let (every, up) = if log.quick.load(Ordering::Relaxed) { (10, 4) } else { (25, 6) };
        if clicks && turn % every == 0 {
            log.clicks.lock().unwrap().push((clock(), x, y));
            button(true);
            down = true;
        } else if down && turn % every == up {
            button(false);
            down = false;
        }
        if turn % 25 == 17
            && let Some(letter) = held.take()
        {
            key(input, letter, false);
        } else if letters && turn % 25 == 12 {
            let letter = KeyCode::keyboard(LETTERS + (turn / 25 % 8) as u16);
            key(input, letter, true);
            held = Some(letter);
        }
    }
}

/// The part of the interface program: answers the offer, takes the pictures and says where it shows them.
async fn play(node: Node, air: Air, log: Arc<Log>) {
    let mut receiver: Option<(String, Receiver)> = None;
    let mut told: Option<(WindowSession, bool, bool)> = None;
    let mut last = Arc::new(Mutex::new(None));
    let mut count = 0;
    let broken = Arc::new(AtomicBool::new(false));
    loop {
        rest(0.004).await;
        let session = shown(&node);
        if let Some((_, old)) = receiver.take_if(|(id, _)| session.as_ref().is_none_or(|s| s.id != *id)) {
            old.close().await;
            told = None;
        }
        let Some(s) = session else {
            continue;
        };
        if broken.swap(false, Ordering::Relaxed) {
            // As the page of the viewer does.
            let id = s.id.clone();
            let stopped = api(&node, move |node| node.window_share_stop(id)).await;
            log.note(format!("the viewer stops after the error of its receiver: {stopped:?}"));
            continue;
        }
        if receiver.is_none()
            && let Some(offer) = &s.offer_sdp
        {
            count += 1;
            let (pictured, pointed, failed, flag) = (
                Arc::clone(&log),
                Arc::clone(&log),
                Arc::clone(&log),
                Arc::clone(&broken),
            );
            let shown = Mutex::new(None);
            let network = air.clone();
            last = Arc::new(Mutex::new(None));
            let newest = Arc::clone(&last);
            let answered = Receiver::answer_with_cursor(
                &air.front(offer),
                Arc::new(move |picture: ReceivedFrame| {
                    let (now, at) = (Instant::now(), clock());
                    *newest.lock().unwrap() = Some(picture.rtp_timestamp);
                    let since = |then: Instant| now.saturating_duration_since(then).as_secs_f64() * 1000.;
                    let mut groups = pictured.groups.lock().unwrap();
                    if picture.keyframe || groups.is_empty() {
                        groups.push_back(Group::default());
                        if groups.len() > GROUPS {
                            groups.pop_front();
                        }
                    }
                    if let Some(group) = groups.back_mut()
                        && group.video.len() < TO_LOOK_AT
                    {
                        group.video.extend(&picture.data);
                        group.times.push(at);
                    }
                    drop(groups);
                    pictured.pictures.lock().unwrap().push(Picture {
                        at,
                        whole: picture.keyframe,
                        size: picture.data.len(),
                        session: count,
                        wire: network.passed_at(picture.rtp_timestamp).map_or(f64::NAN, since),
                        gather: since(picture.first_packet) - since(picture.completed),
                        ready: since(picture.completed),
                    });
                }),
                Arc::new(move |error: String| {
                    failed.note(format!("the receiver of the viewer gave up: {error}"));
                    flag.store(true, Ordering::Relaxed);
                }),
                Arc::new(move |sample| {
                    let there = matches!(sample, Some((_, CursorSample::Visible { .. })));
                    if shown.lock().unwrap().replace(there) != Some(there) {
                        let word = if there {
                            "comes beside the picture"
                        } else {
                            "no longer comes beside the picture"
                        };
                        pointed.note(format!("the pointer {word}"));
                    }
                    pointed.pointer.lock().unwrap().push((clock(), there));
                }),
            )
            .await;
            match answered {
                Ok((new, answer)) => {
                    let (id, answer) = (s.id.clone(), air.front(&answer));
                    receiver = Some((id.clone(), new));
                    let sent = api(&node, move |node| node.window_share_answer(id, answer)).await;
                    log.note(format!("the viewer has answered the offer: {sent:?}"));
                }
                Err(error) => log.note(format!("the viewer cannot answer the offer: {error:#}")),
            }
            continue;
        }
        let own = log.own.load(Ordering::Relaxed);
        let ready = reaches(&s.geometry, *last.lock().unwrap());
        if receiver.is_none()
            || told
                .as_ref()
                .is_some_and(|told| told.0 == s && told.1 == own && told.2 == ready)
        {
            continue;
        }
        let new = told.as_ref().is_none_or(|told| told.0.id != s.id);
        if told
            .as_ref()
            .is_none_or(|told| told.0.geometry.revision != s.geometry.revision || told.2 != ready)
        {
            log.takes(s.geometry.revision, ready);
        }
        let surface = WindowSurface {
            session_id: s.id.clone(),
            content_rect: AREA,
            geometry_revision: s.geometry.revision,
            focused: !own,
            visible: true,
            media_ready: ready,
            covered: false,
        };
        let id = s.id.clone();
        let size = ViewerSize {
            width: AREA.width as u32,
            height: AREA.height as u32,
            scale: 1.,
            refresh_hz: 60,
        };
        let done = api(&node, move |node| {
            if new {
                let _ = node.window_share_viewer_size(id.clone(), size);
                let _ = node.window_share_viewer_place(id, AREA, false);
            }
            node.window_share_surface(surface)
        })
        .await;
        if done.is_ok() {
            told = Some((s, own, ready));
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Kind {
    /// The Mac has started it.
    Given,
    /// The PC has asked for it.
    Asked,
}

#[derive(Clone, Copy, Debug)]
enum Trouble {
    Quiet(f64),
    Still(f64),
    /// The same while nothing but the pointer moves on the display.
    Frozen(f64),
    /// The same twice, with so many seconds between.
    Twice(f64, f64),
    /// The person at the PC ends the display meanwhile.
    Stopped(f64),
    Heap(f64),
    Poor(f64, u64, f64),
    /// The address goes and comes again, as with the Wi-Fi off and on.
    Away(f64),
    /// Afterwards the network gives another address.
    Moved(f64),
}

/// Whose mouse it is while the screen stands still.
#[derive(Clone, Copy, PartialEq)]
enum Hand {
    /// That of the Mac, and it always moves.
    Moves,
    /// That of the Mac, and it rests from the end of the trouble on.
    Rests,
    /// That of the PC, and it always moves.
    Theirs,
}

impl Trouble {
    fn seconds(self) -> f64 {
        match self {
            Self::Quiet(seconds)
            | Self::Still(seconds)
            | Self::Frozen(seconds)
            | Self::Twice(seconds, _)
            | Self::Stopped(seconds)
            | Self::Heap(seconds)
            | Self::Poor(_, _, seconds)
            | Self::Away(seconds)
            | Self::Moved(seconds) => seconds,
        }
    }

    fn ends(self) -> bool {
        matches!(self, Self::Stopped(_) | Self::Moved(_)) || matches!(self, Self::Still(seconds) if seconds > TOO_LONG)
    }
}

fn alias(word: &str, address: Ipv4Addr) {
    let mut line = format!("ifconfig lo0 {word} {address}");
    if word == "alias" {
        line += " netmask 255.255.255.255";
    }
    let done = std::process::Command::new("sudo").args(line.split(' ')).status();
    if !done.as_ref().is_ok_and(|done| done.success()) {
        println!("   {line}: {done:?}");
    }
}

async fn until(seconds: f64, mut ready: impl FnMut() -> bool) -> bool {
    let began = Instant::now();
    loop {
        if ready() {
            return true;
        }
        if began.elapsed().as_secs_f64() > seconds {
            return false;
        }
        rest(0.01).await;
    }
}

/// Pictures to look at: is the pointer in them, or something in front of the window?
fn print_group(label: &str, group: &Group, zero: f64) {
    let times: Vec<_> = group.times.iter().map(|at| format!("{:.0}", at - zero)).collect();
    println!("TIMES {label} {}", times.join(" "));
    let video = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, &group.video);
    for part in video.as_bytes().chunks(4000) {
        println!("VIDEO {label} {}", String::from_utf8_lossy(part));
    }
}

/// What the threads of the backend do in the next three seconds.
fn watch_threads(into: &Path) -> Option<std::process::Child> {
    let backend = std::env::var("TRIAL_BACKEND").ok()?;
    let mut call = std::process::Command::new("sudo");
    call.args(["sample", &backend, "3", "5", "-file"]).arg(into);
    call.stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    call.spawn().ok()
}

struct Trial {
    a: Dev,
    mac: RemoteApi,
    viewer: DeviceId,
    source: DeviceId,
    air: Air,
    log: Arc<Log>,
    hand: mpsc::Sender<Wish>,
    stage: i32,
    began: Instant,
    kind: Option<Kind>,
    home: PathBuf,
    read: HashMap<PathBuf, usize>,
    summary: Vec<String>,
    /// The Mac's own mouse moves the pointer, and the PC is not touched.
    own: bool,
}

impl Trial {
    fn can_start(&self, kind: Kind) -> bool {
        match kind {
            Kind::Given => {
                let peers = self.mac.window_share_peers();
                peers.is_ok_and(|peers| peers.contains(&DeviceKey(self.viewer)))
            }
            Kind::Asked => {
                let sources = self.a.node.window_share_sources();
                sources.is_ok_and(|sources| sources.contains(&DeviceKey(self.source)))
            }
        }
    }

    async fn start(&self, kind: Kind) -> bool {
        let (mac, viewer, source) = (self.mac.clone(), DeviceKey(self.viewer), DeviceKey(self.source));
        let started = api(&self.a.node, move |node| match kind {
            Kind::Given => mac.window_share_start(viewer).map(|_| ()),
            Kind::Asked => node.window_share_request(source).map(|_| ()),
        })
        .await;
        self.log.note(format!("started ({kind:?}): {started:?}"));
        started.is_ok()
    }

    fn last_session(&self) -> usize {
        let pictures = self.log.pictures.lock().unwrap();
        pictures.last().map_or(0, |picture| picture.session)
    }

    /// The person puts their window on the new display.
    async fn cross(&self) -> bool {
        for _ in 0..8 {
            // SAFETY: The signal goes to the program that this trial has started.
            unsafe { libc::kill(self.stage, libc::SIGUSR1) };
            if until(1., || self.window().contains("window other")).await {
                return true;
            }
        }
        false
    }

    fn window(&self) -> String {
        let stage = self.log.stage.lock().unwrap();
        let last = stage.iter().rev().find(|(_, what)| what.starts_with("window"));
        last.map(|(_, what)| what.clone()).unwrap_or_default()
    }

    fn running(&self) -> bool {
        let (viewer, source) = (shown(&self.a.node), self.log.session("source"));
        viewer.is_some_and(|viewer| source.is_some_and(|source| source.id == viewer.id))
    }

    /// Ends the display that is there and starts another one. When that was, once its first picture is there.
    async fn renew(&mut self, kind: Kind) -> Option<f64> {
        if let Some(old) = shown(&self.a.node) {
            let _ = api(&self.a.node, move |node| node.window_share_stop(old.id)).await;
        }
        let ended = || shown(&self.a.node).is_none() && self.log.session("source").is_none();
        if !until(10., ended).await {
            println!("   the old session does not end");
        }
        self.log.groups.lock().unwrap().clear();
        let before = self.last_session();
        let (began, start) = (Instant::now(), clock());
        let mut started = false;
        while !started && began.elapsed() < Duration::from_secs(60) {
            started = until(30., || self.can_start(kind)).await && self.start(kind).await;
            rest(0.3).await;
        }
        if !until(20., || self.last_session() > before).await {
            println!("   no picture ({kind:?}), started: {started}");
            return None;
        }
        self.kind = Some(kind);
        Some(start)
    }

    /// The film on the display stops, or goes on.
    fn toggle(&self) {
        // SAFETY: The signal goes to the program that this trial has started.
        unsafe { libc::kill(self.stage, libc::SIGUSR2) };
    }

    /// Waits until the source has put the pointer into the picture, or has taken it out. When that was.
    async fn pointer_is(&mut self, inside: bool, from: f64, most: f64) -> Option<f64> {
        let began = Instant::now();
        loop {
            let lines = self.journal();
            self.log.lines.lock().unwrap().extend(lines);
            let found = {
                let all = self.log.inside.lock().unwrap();
                let first = all.iter().find(|(at, is)| *at > from && *is == inside);
                first.map(|(at, _)| *at)
            };
            if found.is_some() || began.elapsed().as_secs_f64() > most {
                return found;
            }
            rest(0.25).await;
        }
    }

    /// Prints what the viewer has got since a moment, and with it the pictures that stand for themselves.
    fn show(&self, name: &str, from: f64, zero: f64) {
        let name = name.replace(' ', "_");
        let pictures: Vec<_> = {
            let pictures = self.log.pictures.lock().unwrap();
            let these = pictures.iter().filter(|p| p.at > from);
            these
                .map(|p| format!("{:.0}:{}{}", p.at - zero, p.size, if p.whole { "w" } else { "" }))
                .collect()
        };
        println!("PICTURES {name} {}", pictures.join(" "));
        let groups: Vec<Group> = {
            let groups = self.log.groups.lock().unwrap();
            let these = groups
                .iter()
                .filter(|group| group.times.first().is_some_and(|at| *at > from));
            these.cloned().collect()
        };
        for (number, group) in groups.iter().enumerate() {
            print_group(&format!("{name}#{number}"), group, zero);
        }
    }

    /// A new display on which nothing happens. The pointer of the Mac rests there from the beginning.
    async fn begins(&mut self, round: usize) {
        let name = format!("start {round}");
        println!("== {name}");
        let _ = self.hand.send(Wish::Moves(false));
        self.log.rests.store(true, Ordering::Relaxed);
        self.log.own.store(true, Ordering::Relaxed);
        let Some(start) = self.renew(Kind::Given).await else {
            return;
        };
        let out = self.pointer_is(false, start, 10.).await;
        rest(6.).await;
        self.tell(&name, start, start);
        self.show(&name, start, start);
        self.sum_up(&name, start, None, None, out);
    }

    /// The network stands still for three seconds, and nothing but the pointer moves on the display.
    async fn stands(&mut self, name: &str, hand: Hand) {
        println!("== {name}");
        if !self.open(Kind::Given).await {
            println!("   there is no picture to begin with");
            return;
        }
        let own = hand != Hand::Theirs;
        self.log.rests.store(false, Ordering::Relaxed);
        self.log.own.store(own, Ordering::Relaxed);
        let _ = self.hand.send(Wish::Moves(!own));
        rest(2.5).await;
        let start = clock();
        self.air.set(Weather::Still);
        rest(3.).await;
        self.air.set(Weather::Clear);
        let end = clock();
        self.log.rests.store(hand == Hand::Rests, Ordering::Relaxed);
        let into = self.pointer_is(true, start, 2.).await;
        let out = self.pointer_is(false, end, 15.).await;
        rest(5.).await;
        self.tell(name, start - 1000., end);
        self.show(name, start, end);
        // At last something happens on the screen. If a picture was lost, the next one comes only now, and
        // the next trouble finds one without a pointer.
        println!("   the screen moves again from {:+.0} ms on", clock() - end);
        self.toggle();
        rest(0.4).await;
        self.toggle();
        rest(1.).await;
        self.sum_up(name, end, Some(start), into, out);
    }

    /// One line for each case. The times are in milliseconds from `zero`.
    fn sum_up(&mut self, name: &str, zero: f64, start: Option<f64>, into: Option<f64>, out: Option<f64>) {
        let row = {
            let pictures = self.log.pictures.lock().unwrap();
            let after = |at: Option<f64>| at.map_or("-".to_owned(), |at| format!("{:.0}", at - zero));
            let next = |from: Option<f64>| {
                let first = pictures.iter().find(|p| from.is_some_and(|from| p.at > from));
                first.map(|p| p.at)
            };
            let since = out.unwrap_or(zero);
            format!(
                "{name:<24} stall from {:>6}, pointer into the picture {:>6}, first picture {:>6}, pointer out {:>6}, next picture {:>6}, {} pictures since",
                after(start),
                after(into),
                after(next(Some(zero))),
                after(out),
                after(next(out)),
                pictures.iter().filter(|p| p.at > since).count(),
            )
        };
        println!("STILL {row}");
        self.summary.push(row);
    }

    /// A picture of this kind that runs, with the window of the person on the display.
    async fn open(&mut self, kind: Kind) -> bool {
        if (self.kind != Some(kind) || !self.running()) && self.renew(kind).await.is_none() {
            return false;
        }
        // A new display has another size first, and a window that comes before the change is put back.
        let whole = || {
            let new = unseen();
            new.first()
                .is_some_and(|id| CGDisplayBounds(*id).size.width == AREA.width)
        };
        if !until(10., whole).await {
            println!("   the display does not have the size of the viewer");
        }
        self.cross().await
    }

    /// What the backend has written into its own log since the last time.
    fn journal(&mut self) -> Vec<(f64, String)> {
        fn logs(folder: &Path, into: &mut Vec<PathBuf>) {
            for entry in std::fs::read_dir(folder).into_iter().flatten().flatten() {
                let path = entry.path();
                if path.is_dir() {
                    logs(&path, into);
                } else if path.extension().is_some_and(|end| end == "log") {
                    into.push(path);
                }
            }
        }
        let mut files = Vec::new();
        logs(&self.home, &mut files);
        let mut lines = Vec::new();
        for file in files {
            let Ok(text) = std::fs::read(&file) else { continue };
            let from = self.read.insert(file, text.len()).unwrap_or(0).min(text.len());
            for line in String::from_utf8_lossy(&text[from..]).lines() {
                let Some((at, what)) = line.split_once(' ') else {
                    continue;
                };
                let form = &time::format_description::well_known::Rfc3339;
                let Ok(at) = time::OffsetDateTime::parse(at, form) else {
                    continue;
                };
                let at = at.unix_timestamp_nanos() as f64 / 1e6;
                if RATES.iter().any(|word| what.contains(word)) {
                    self.log.rates.lock().unwrap().push((at, what.trim().to_owned()));
                } else if TELLING.iter().any(|word| what.contains(word)) {
                    if let Some(inside) = inside(what) {
                        self.log.inside.lock().unwrap().push((at, inside));
                    }
                    let what: String = what.trim().chars().take(330).collect();
                    lines.push((at, format!("log of the source: {what}")));
                }
            }
        }
        lines
    }

    /// The clicks between two moments: how many there were, how long each one that arrived took, and
    /// when the last one arrived.
    fn clicks(&self, from: f64, to: f64) -> (usize, Vec<f64>, Option<f64>) {
        let stage = self.log.stage.lock().unwrap();
        let mut arrived: Vec<(f64, f64, f64)> = stage
            .iter()
            .filter(|(at, what)| *at >= from && what.starts_with("down"))
            .filter_map(|(at, what)| {
                let mut words = what.split(' ').skip(1).map(|word| word.parse().unwrap_or(-1.));
                Some((*at, words.next()?, words.next()?))
            })
            .collect();
        let clicks = self.log.clicks.lock().unwrap();
        let made: Vec<_> = clicks.iter().filter(|(at, ..)| *at >= from && *at < to).collect();
        let (mut took, mut last) = (Vec::new(), None);
        for (at, x, y) in &made {
            let same = |(when, cx, cy): &(f64, f64, f64)| when > at && (cx - x).abs() < 3. && (cy - y).abs() < 3.;
            if let Some(number) = arrived.iter().position(same) {
                let (when, ..) = arrived.remove(number);
                took.push(when - at);
                last = Some(when);
            }
        }
        (made.len(), took, last)
    }

    fn begin(&self, trouble: Trouble) {
        match trouble {
            Trouble::Quiet(_) => {}
            Trouble::Still(_) | Trouble::Frozen(_) | Trouble::Twice(..) | Trouble::Stopped(_) => {
                self.air.set(Weather::Still);
            }
            Trouble::Heap(_) => self.air.set(Weather::Heap),
            Trouble::Poor(chance, delay, _) => {
                self.air.set(Weather::Poor(chance, Duration::from_millis(delay)));
            }
            Trouble::Away(_) | Trouble::Moved(_) => {
                self.air.set(Weather::Still);
                alias("-alias", HERE);
                self.air.leave();
            }
        }
    }

    fn end(&self, trouble: Trouble) {
        match trouble {
            Trouble::Away(_) => {
                alias("alias", HERE);
                self.air.come(HERE);
            }
            Trouble::Moved(_) => {
                alias("alias", THERE);
                self.air.come(THERE);
                crate::trial_wire::set(self.viewer, self.source, (THERE, SOURCE_PORT).into());
            }
            _ => {}
        }
        self.air.set(Weather::Clear);
    }

    async fn case(&mut self, name: &str, kind: Kind, trouble: Trouble) {
        let own = self.own;
        let name = &format!("{name}{}", if own { ", own mouse" } else { "" });
        println!("== {name} ({kind:?})");
        if self.began.elapsed().as_secs_f64() > ENOUGH {
            println!("   no time left for it");
            return;
        }
        if !self.open(kind).await {
            self.tell(name, clock() - 60_000., 0.);
            found(
                name,
                json!({"right": false, "why": "there is no picture to begin with"}),
            );
            self.summary.push(format!("NO {name:<41} no picture to begin with"));
            return;
        }
        let frozen = matches!(trouble, Trouble::Frozen(_));
        let stage = self.stage;
        let freeze = || {
            if frozen {
                // SAFETY: The signal goes to the program that this trial has started.
                unsafe { libc::kill(stage, libc::SIGUSR2) };
            }
        };
        let log = Arc::clone(&self.log);
        let wish = |wish: Wish| {
            let _ = self.hand.send(wish);
        };
        log.rests.store(false, Ordering::Relaxed);
        log.own.store(own, Ordering::Relaxed);
        wish(Wish::Moves(!own));
        wish(Wish::Clicks(!own));
        wish(Wish::Letters(!own));
        freeze();
        rest(2.5).await;
        self.survey().await;
        let sessions = (shown(&self.a.node).map(|s| s.id), log.session("source").map(|s| s.id));
        // The trouble begins with a key and a button down.
        wish(Wish::Clicks(false));
        wish(Wish::Letters(false));
        rest(0.35).await;
        let down = clock();
        if !own {
            wish(Wish::Key(KEY_A, true));
            wish(Wish::Button(true));
        }
        rest(0.3).await;
        let seconds = trouble.seconds();
        let (packets, start) = (self.air.counts(), clock());
        let left = |until: f64| rest((until - (clock() - start) / 1000.).max(0.));
        self.begin(trouble);
        left(0.5).await;
        if !own {
            wish(Wish::Key(KEY_A, false));
            wish(Wish::Button(false));
            wish(Wish::Clicks(true));
        }
        if matches!(trouble, Trouble::Stopped(_)) {
            left(3.).await;
            if let Some(id) = shown(&self.a.node).map(|s| s.id) {
                let stopped = api(&self.a.node, move |node| node.window_share_stop(id)).await;
                log.note(format!("the person at the PC ends the display: {stopped:?}"));
            }
        }
        left(seconds).await;
        if let Trouble::Twice(_, pause) = trouble {
            self.air.set(Weather::Clear);
            log.note("the network is back for a moment".into());
            rest(pause).await;
            self.air.set(Weather::Still);
            log.note("the network stands still again".into());
            rest(seconds).await;
        }
        self.end(trouble);
        let end = clock();
        // After such a trouble the sender has been seen to rest for two seconds.
        let threads = self.home.join(format!("threads-{end:.0}.txt"));
        let watched = matches!(trouble, Trouble::Still(seconds) if own && seconds > 2.)
            .then(|| watch_threads(&threads))
            .flatten();
        wish(Wish::Letters(!own));
        log.lines.lock().unwrap().push((start, "THE TROUBLE BEGINS".into()));
        log.lines.lock().unwrap().push((end, "THE TROUBLE IS OVER".into()));

        let number = {
            let pictures = log.pictures.lock().unwrap();
            pictures
                .iter()
                .rev()
                .find(|p| p.at < start)
                .map_or(0, |picture| picture.session)
        };
        let back = || {
            let picture = {
                let pictures = log.pictures.lock().unwrap();
                let first = pictures.iter().find(|p| p.at > end && p.session == number);
                first.map(|p| p.at)
            };
            // On a screen that stands still only the pointer moves, and it may come beside the picture.
            let pointer = log.pointer.lock().unwrap();
            let mut pointer = pointer
                .iter()
                .filter(|(at, there)| frozen && own && *at > end && *there);
            picture
                .into_iter()
                .chain(pointer.next().map(|(at, _)| *at))
                .reduce(f64::min)
        };
        // How late the flashes of the film between two moments arrived.
        let delays = |from: f64, to: f64| -> Vec<i64> {
            let flashes: Vec<f64> = {
                let stage = log.stage.lock().unwrap();
                let these = stage
                    .iter()
                    .filter(|(at, what)| *at >= from && *at < to && what.starts_with("flash"));
                these.map(|(at, _)| *at).collect()
            };
            let pictures = log.pictures.lock().unwrap();
            let late = flashes.into_iter().filter_map(|at| {
                let before = pictures.iter().filter(|p| p.at > at - 600. && p.at < at);
                let mut sizes: Vec<_> = before.map(|p| p.size).collect();
                sizes.sort_unstable();
                let small = *sizes.get(sizes.len() / 2)? / 2;
                let first = pictures
                    .iter()
                    .find(|p| p.at > at && p.at < at + 3000. && p.size < small)?;
                Some((first.at - at).round() as i64)
            });
            late.collect()
        };
        let same =
            || shown(&self.a.node).map(|s| s.id) == sessions.0 && log.session("source").map(|s| s.id) == sessions.1;
        let ends = || log.ended.lock().unwrap().iter().any(|(at, ..)| *at > start);
        let first_key = || {
            let stage = log.stage.lock().unwrap();
            let letter = |what: &str| what.strip_prefix("key ").is_some_and(|key| ("c"..="j").contains(&key));
            stage
                .iter()
                .find(|(at, what)| *at > end && letter(what))
                .map(|(at, _)| *at)
        };
        let (mut could, mut again) = (None, None);
        let mut asked = Instant::now();
        loop {
            rest(0.02).await;
            let since = (clock() - end) / 1000.;
            if again.is_none() && same() && !ends() {
                // Also a connection that still seems good can be given up a moment later.
                let input = own || (first_key().is_some() && self.clicks(end, clock()).2.is_some());
                let well = back().is_some() && input;
                if (well && since > 5.) || since > 45. {
                    break;
                }
                continue;
            }
            if since > 60. {
                break;
            }
            if again.is_none() && asked.elapsed() > Duration::from_millis(100) {
                asked = Instant::now();
                let gone = shown(&self.a.node).is_none() && log.session("source").is_none();
                // What a person does who wants the display back.
                if gone && self.can_start(kind) {
                    could.get_or_insert(clock());
                    if self.start(kind).await {
                        again = Some(clock());
                    }
                }
            } else if again.is_some() && self.last_session() > number {
                break;
            }
        }
        let over = clock();
        let kept = same() && !ends();
        wish(Wish::Letters(false));
        if kept && !own {
            rest(0.5).await;
            wish(Wish::Key(KEY_B, true));
            rest(0.05).await;
            wish(Wish::Key(KEY_B, false));
            rest(1.5).await;
        }
        wish(Wish::Clicks(false));
        let mut video = frozen && !std::env::var("TRIAL_PARTS").unwrap_or_default().contains("off");
        if kept && !own && (first_key().is_none() || self.clicks(end, over).2.is_none()) {
            video = true;
            self.survey().await;
            // Lost packets bring a whole picture, and that shows what lies over the window.
            self.air.set(Weather::Still);
            rest(0.1).await;
            self.air.set(Weather::Clear);
            rest(1.).await;
        }
        let video: Vec<Group> = {
            let groups = log.groups.lock().unwrap();
            let these = groups
                .iter()
                .filter(|group| group.times.last().is_some_and(|at| *at > start));
            let all = if frozen { GROUPS } else { 1 };
            let these: Vec<_> = these.rev().take(if video { all } else { 0 }).cloned().collect();
            these.into_iter().rev().collect()
        };
        freeze();
        let last = |all: &Mutex<Vec<(f64, bool)>>| all.lock().unwrap().last().is_some_and(|last| last.1);
        let pressed = !until(2., || !last(&log.keys) && !last(&log.buttons)).await;
        rest(0.2).await;
        self.tell(name, start - 3400., start);

        let after = |at: f64| (at - end).round() as i64;
        let into = |at: f64| (at - start).round() as i64;
        let pictures: Vec<_> = {
            let pictures = log.pictures.lock().unwrap();
            let these = pictures.iter().filter(|p| p.session == number && p.at > start - 1000.);
            these.copied().collect()
        };
        let mut gaps: Vec<_> = pictures
            .windows(2)
            .map(|two| (two[1].at - two[0].at, two[0].at))
            .collect();
        gaps.sort_by(|a, b| b.0.total_cmp(&a.0));
        let longest = gaps.first().copied().unwrap_or((0., start));
        let earlier = self.clicks(start - 3600., start - 400.);
        let letters = {
            let stage = log.stage.lock().unwrap();
            let these = stage
                .iter()
                .filter(|(at, what)| *at > start - 3600. && *at < start && what.starts_with("key "));
            these.count()
        };
        let (made, took, _) = self.clicks(start, end);
        let mut sorted = took.clone();
        sorted.sort_by(f64::total_cmp);
        let first_click = {
            // The first click after the trouble that arrived.
            let clicks = log.clicks.lock().unwrap().clone();
            let mut later = clicks.iter().filter(|(at, ..)| *at > end).map(|(at, ..)| *at);
            later.find_map(|at| self.clicks(at - 0.5, at + 0.5).2)
        };
        let ended = log.ended.lock().unwrap().clone();
        let end_at = |who: &str| ended.iter().find(|(at, of, _)| *at > start && *of == who);
        let told = |who: &str| json!(end_at(who).map(|(at, _, reason)| json!([into(*at), reason])));
        let first = |all: &Mutex<Vec<(f64, bool)>>, from: f64, what: bool| {
            let all = all.lock().unwrap();
            all.iter().find(|(at, is)| *at > from && *is == what).map(|(at, _)| *at)
        };
        // How long each was down at the Mac. It must not be down now.
        let held = |all: &Mutex<Vec<(f64, bool)>>| {
            let from = first(all, down, true)?;
            first(all, from, false).map(|to| (to - from).round() as i64)
        };
        let (key, button) = (held(&log.keys), held(&log.buttons));
        let screens: Vec<_> = {
            let screens = log.screens.lock().unwrap();
            let changes = screens.iter().filter(|(at, _)| *at > start && (!kept || *at < over));
            changes.map(|(at, count)| json!([into(*at), count])).collect()
        };
        let stage = log.stage.lock().unwrap().clone();
        let moved = stage
            .iter()
            .find(|(at, what)| *at > start && what.starts_with("window"));
        let typed = stage.iter().any(|(at, what)| *at > over && what == "key b");
        let repeats = stage
            .iter()
            .filter(|(at, what)| *at > down && what == "repeat a")
            .count();
        // When a side began to say that the connection is interrupted, and since when it does no more.
        let waits = |who: &str| {
            let waits = log.waits.lock().unwrap();
            let mut these = waits.iter().filter(|(at, of, _)| *at > start && *of == who);
            let from = these.clone().find(|(.., is)| *is).map(|(at, ..)| *at);
            (from, these.next_back().filter(|(.., is)| !is).map(|(at, ..)| *at))
        };
        let (viewer, source) = (waits("viewer"), waits("source"));
        let lost = first(&log.links, start, false);
        let linked_again = log
            .links
            .lock()
            .unwrap()
            .last()
            .filter(|(at, is)| *is && *at > start)
            .map(|(at, _)| *at);
        let picture_again = again.and_then(|_| {
            let pictures = log.pictures.lock().unwrap();
            pictures.iter().find(|p| p.session > number).map(|p| p.at)
        });
        let (back, first_key) = (back(), first_key());
        let (before, (mut two, none, place)) = {
            let (inside, beside) = (log.inside.lock().unwrap(), log.pointer.lock().unwrap());
            let before = pointers(&inside, &beside, start - 1000., start);
            (before.2, pointers(&inside, &beside, back.unwrap_or(end), over))
        };
        let mut usual = delays(start - 5000., start - 200.);
        usual.sort_unstable();
        let usual = usual.get(usual.len() / 2).copied();
        let mut later = delays(end + 300., end + 5000.);
        let mut meanwhile = delays(start, end - 3000.);
        meanwhile.sort_unstable();
        let meanwhile = [meanwhile.get(meanwhile.len() / 2).copied(), meanwhile.last().copied()];
        later.truncate(5);
        let prompt = later.last().zip(usual).is_none_or(|(late, usual)| *late < usual + 200);
        // The pointer leaves the picture with the next whole one. Until then the one beside it is a second.
        let left_picture = first(&log.inside, start, false);
        let clean = left_picture.and_then(|at| pictures.iter().find(|p| p.at > at && p.whole).map(|p| p.at));
        if let Some(beside) = left_picture.and_then(|at| first(&log.pointer, at - 100., true)) {
            two += (clean.unwrap_or(over) - beside).max(0.).round() as i64;
        }
        let beside_again = first(&log.pointer, end, true).map(after);
        let calm = kept
            && screens.is_empty()
            && moved.is_none()
            && !pressed
            && (own || typed)
            && prompt
            && two <= 200
            && (!own || (none <= 200 && place == "beside the picture"))
            && viewer.0.is_some() == viewer.1.is_some()
            && source.0.is_some() == source.1.is_some();
        let quick = |at: Option<f64>, most: f64| at.is_some_and(|at| at - end < most);
        let input = own || (quick(first_click, 12_000.) && quick(first_key, 12_000.));
        let right = match trouble {
            Trouble::Quiet(_) => calm && input && longest.0 < 1000. && viewer.0.is_none(),
            _ if trouble.ends() => {
                let ends = end_at("viewer").is_some() && end_at("source").is_some();
                ends && !pressed && picture_again.is_some()
            }
            _ => calm && input && quick(back, 2500.),
        };
        let passed = self.air.counts();
        let during = json!({
            "pictures": pictures.iter().filter(|p| p.at > start && p.at < end).count(),
            "clicks": made, "clicks_that_arrived": took.len(),
            "click_took_ms": [sorted.get(took.len() / 2).map(|ms| ms.round()), sorted.last().map(|ms| ms.round())],
            "delay_ms": meanwhile, "gaps_over_500_ms": gaps.iter().filter(|gap| gap.0 > 500.).count(),
            "packets": passed.0 - packets.0, "packets_lost": passed.1 - packets.1,
        });
        let mut all = json!({
            "right": right, "session": if kept { "went on" } else { "ended" },
            "ended_at_viewer": told("viewer"), "ended_at_source": told("source"),
            "picture_away_ms": longest.0.round(), "from": into(longest.1),
            "picture_back_ms": back.map(after), "delay_before_ms": usual, "delay_after_ms": later,
            "click_back_ms": first_click.map(after), "key_back_ms": first_key.map(after),
            "interrupted_from_ms": [viewer.0.map(into), source.0.map(into)],
            "interrupted_until_ms": [viewer.1.map(after), source.1.map(after)],
            "typed_afterwards": typed, "key_was_down_ms": key, "button_was_down_ms": button, "still_pressed": pressed,
            "key_repeats": repeats,
        });
        let more = json!({
            "pointer_before": before, "two_pointers_ms": two, "no_pointer_ms": none, "pointer_at_the_end": place, "pointer_beside_again_ms": beside_again,
            "pointer_left_picture_ms": left_picture.map(after), "clean_picture_ms": clean.map(after),
            "display_list_changed": screens, "window_moved": moved.map(|(at, what)| json!([into(*at), what])),
            "control_lost_ms": lost.map(into), "control_back_ms": lost.and(linked_again).map(after),
            "could_start_again_ms": could.map(after), "picture_after_new_start_ms": picture_again.map(after),
            "during": during, "before": {
                "clicks": earlier.0, "clicks_that_arrived": earlier.1.len(), "letters": letters,
                "pictures_in_the_last_second": pictures.iter().filter(|p| p.at < start).count(),
            },
            "given_to": self.given_to(start - 3600., over, start),
        });
        all.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        found(&format!("{name} ({kind:?})"), all);
        if matches!(trouble, Trouble::Quiet(_)) {
            self.rates(name, start - 3000., over, &delays);
        } else {
            // What the sender had in its hands when the network came back, and how it went on.
            for (at, line) in log.rates.lock().unwrap().iter() {
                if *at > end - 2100. && *at < end + 5100. && line.contains("trial second") {
                    let what = line.split_once("trial second").map_or("", |(_, what)| what);
                    println!("SENDER {name} {:+.1} s:{what}", (at - end) / 1000.);
                }
            }
        }
        for (number, group) in video.iter().enumerate() {
            print_group(&format!("{}#{number}", name.replace(' ', "_")), group, end);
        }
        if let Some(mut watched) = watched {
            let done = watched.wait();
            let told = std::process::Command::new("sudo").arg("cat").arg(&threads).output();
            let told = told.map(|told| String::from_utf8_lossy(&told.stdout).into_owned());
            println!("THREADS {name}: {done:?}");
            let told = told.unwrap_or_default();
            for line in told.lines().take_while(|line| !line.starts_with("Binary Images")) {
                println!("THREAD {}", line.chars().take(220).collect::<String>());
            }
        }
        let text = |at: Option<f64>| at.map_or("-".to_owned(), |at| format!("{:.1}", (at - end) / 1000.));
        let long = |ms: Option<i64>| ms.map_or("-".to_owned(), |ms| format!("{:.1}", ms as f64 / 1000.));
        let row = format!(
            "{} {:<41} {:<8} {:>8} {:>8} {:>8} {:>8} {:>8} {:>8} {:>8} {:>8} {:>8} {:>8}",
            if right { "ok" } else { "NO" },
            format!("{name} ({kind:?})"),
            if kept { "went on" } else { "ended" },
            text(back),
            text(first_click),
            text(first_key),
            text(viewer.1),
            long(Some(two)),
            long(key),
            long(button),
            if screens.is_empty() && moved.is_none() {
                "stayed"
            } else {
                "changed"
            },
            text(picture_again),
            text(lost.and(linked_again)),
        );
        println!("=== {row}");
        self.summary.push(row);
        if again.is_some() {
            // The next trouble meets a picture that has run for a moment.
            rest(1.).await;
        }
    }

    /// Every ten seconds of this time, as the source, the viewer, the network and the machine had them.
    fn rates(&self, name: &str, from: f64, to: f64, delays: &dyn Fn(f64, f64) -> Vec<i64>) {
        let log = &self.log;
        let rates = log.rates.lock().unwrap().clone();
        let pictures = log.pictures.lock().unwrap().clone();
        let stage = log.stage.lock().unwrap().clone();
        let air = log.air.lock().unwrap().clone();
        let load = log.load.lock().unwrap().clone();
        println!("RATES {name}: the numbers are for each second where nothing else is said");
        let zero = from + 3000.;
        for (at, line) in &rates {
            if *at <= from || *at >= to || !line.contains("window video rate") {
                continue;
            }
            let seconds = value(line, "window_ms") / 1000.;
            let since = at - seconds * 1000.;
            let within = |when: f64| when > since && when <= *at;
            let shown: Vec<_> = pictures.iter().filter(|p| within(p.at)).collect();
            let drawn: f64 = stage
                .iter()
                .filter(|(when, _)| within(*when))
                .filter_map(|(_, what)| what.strip_prefix("flash ")?.parse::<f64>().ok())
                .sum();
            let gap = shown.windows(2).map(|two| two[1].at - two[0].at).fold(0., f64::max);
            let late = middle_and_most(delays(since, *at).into_iter().map(|ms| ms as f64));
            let wire = middle_and_most(shown.iter().map(|p| p.wire));
            let gather = middle_and_most(shown.iter().map(|p| p.gather));
            let ready = middle_and_most(shown.iter().map(|p| p.ready));
            let each: Vec<&String> = rates
                .iter()
                .filter(|(when, line)| within(*when) && line.contains("trial second"))
                .map(|(_, line)| line)
                .collect();
            let sum = |word: &str| each.iter().map(|line| value(line, word)).sum::<f64>();
            let most = |word: &str| each.iter().map(|line| value(line, word)).fold(0., f64::max);
            let packets: Vec<_> = air.iter().filter(|(when, ..)| within(*when)).collect();
            let passed = packets.first().zip(packets.last()).map_or(f64::NAN, |(first, last)| {
                (last.1 - first.1) as f64 / ((last.0 - first.0) / 1000.)
            });
            let busy = load.iter().rev().find(|(when, _)| *when <= *at + 1000.);
            println!(
                "RATE {:+.0} s: drawn {:.1} captured {} encoded {} sent {} shown {:.1}, longest gap {gap:.0} ms, late {:.0}/{:.0} ms",
                (at - zero) / 1000.,
                drawn / seconds,
                value(line, "screen_fps"),
                value(line, "encoded_fps"),
                value(line, "sent_fps"),
                shown.len() as f64 / seconds,
                late.0,
                late.1,
            );
            println!(
                "     encoder {} us, busy {}, dropped {}; queue at most {} pictures {} ms, out of the pacer after {}/{} ms, in it at most {}; network to picture {:.0}/{:.0} ms, coming in {:.0}/{:.0}, waiting {:.0}/{:.0}",
                value(line, "mean_encode_us"),
                value(line, "encoder_busy"),
                value(line, "encoder_dropped"),
                most("queue"),
                most("waited_most_ms"),
                most("aged_ms"),
                most("aged_most_ms"),
                most("pacer"),
                wire.0,
                wire.1,
                gather.0,
                gather.1,
                ready.0,
                ready.1,
            );
            println!(
                "     packets {passed:.0}, repairs {}, asked for whole {}, whole sent {}, skipped {}, overflows {}, {:.1} of {:.0} Mbit/s; reports {}, silence {} ms, without report {}, guard {} times {} ms; {}",
                value(line, "repairs"),
                value(line, "keyframe_requests"),
                value(line, "sent_keyframes"),
                value(line, "skipped"),
                value(line, "queue_overflows"),
                value(line, "sent_mbit_per_s"),
                value(line, "target_bps") / 1e6,
                sum("reports"),
                most("silence_ms").max(most("silent_ms")),
                most("unreported"),
                sum("holds"),
                sum("held_ms").max(most("holding_ms")),
                busy.map_or("", |(_, text)| text.as_str()),
            );
        }
        let mut each: BTreeMap<i64, u32> = BTreeMap::new();
        for picture in pictures.iter().filter(|p| p.at > from && p.at < to) {
            *each.entry(((picture.at - zero) / 1000.).floor() as i64).or_default() += 1;
        }
        let each: Vec<_> = each.iter().map(|(second, count)| format!("{second}:{count}")).collect();
        println!("SHOWN {name}: {}", each.join(" "));
    }

    /// Which programs and windows got the clicks and the keys between two moments: how many, when the first
    /// and the last, and where the last one was.
    fn given_to(&self, from: f64, to: f64, zero: f64) -> Value {
        let all: Vec<_> = {
            let tapped = self.log.tapped.lock().unwrap();
            tapped
                .iter()
                .filter(|one| one.at >= from && one.at < to)
                .copied()
                .collect()
        };
        let mut names = HashMap::new();
        let mut given: BTreeMap<String, (usize, i64, i64, (f64, f64))> = BTreeMap::new();
        for one in all {
            let name = names.entry(one.program).or_insert_with(|| program(one.program));
            let what = match one.kind {
                1 => "button down",
                2 => "button up",
                10 => "key down",
                _ => "key up",
            };
            let at = (one.at - zero).round() as i64;
            let whom = format!("{what}: {name} ({}), window {}", one.program, one.window);
            let entry = given.entry(whom).or_insert((0, at, at, one.place));
            (entry.0, entry.2, entry.3) = (entry.0 + 1, at, one.place);
        }
        json!(given)
    }

    /// The program on the display writes down who takes the keys and the clicks.
    async fn survey(&self) {
        // SAFETY: The signal goes to the program that this trial has started.
        unsafe { libc::kill(self.stage, libc::SIGINFO) };
        rest(0.5).await;
    }

    /// The story of the last trouble, in seconds from its beginning.
    fn tell(&mut self, name: &str, from: f64, zero: f64) {
        let mut lines = self.journal();
        lines.extend(self.log.lines.lock().unwrap().iter().cloned());
        lines.retain(|(at, _)| *at > from - 600.);
        lines.sort_by(|a, b| a.0.total_cmp(&b.0));
        let zero = if zero == 0. { from } else { zero };
        println!("-- {name}: 0 is {:.3} s after midnight UTC", zero / 1000. % 86_400.);
        for (at, what) in lines.iter().take(140) {
            println!("   {:+8.3}  {what}", (at - zero) / 1000.);
        }
        if lines.len() > 140 {
            println!("   and {} more", lines.len() - 140);
        }
    }
}

fn file_below(folder: &Path, name: &str) -> Option<PathBuf> {
    for entry in std::fs::read_dir(folder).ok()?.flatten() {
        let path = entry.path();
        if path.is_dir() {
            if let Some(found) = file_below(&path, name) {
                return Some(found);
            }
        } else if path.file_name().is_some_and(|file| file == name) {
            return Some(path);
        }
    }
    None
}

async fn stand_in(name: &str) -> Dev {
    let dir = tempfile::tempdir().unwrap();
    let input = FakeInput::new();
    input.set_cursor(Point::new(800.0, 500.0));
    let clip = Arc::new(FakeClipboard::new());
    let mut net = oink_test_support::network_config(dir.path().into(), name, 0);
    net.os = "windows".into();
    let node = Node::start(NodeOptions {
        net,
        input: Arc::new(input.clone()),
        displays: vec![DisplayInfo {
            bounds: Rect::new(0., 0., AREA.width, AREA.height),
            pixel_width: AREA.width as u32,
            pixel_height: AREA.height as u32,
            ..display(name)
        }],
        display_backend: None,
        clipboard: Some(clip.clone()),
        mode_switch_in_callback: true,
        capture_reports_key_repeat: false,
        cursor_trail: false,
    })
    .await
    .unwrap();
    Dev {
        node,
        input,
        clip,
        _dir: dir,
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "uses the screens and the mouse of this Mac"]
async fn display_comes_back() {
    let log = Arc::new(Log::default());
    let told = Arc::clone(&log);
    let _ = tracing::dispatcher::set_global_default(tracing::Dispatch::new(Tale(move |what: &str| {
        if TELLING.iter().any(|word| what.contains(word)) && !what.contains("window video rate") {
            told.note(format!(
                "log of the viewer: {}",
                what.chars().take(330).collect::<String>()
            ));
        }
    })));
    let home = PathBuf::from(std::env::var_os("TRIAL_HOME").unwrap());
    let ipc = file_below(&home, crate::ipc::IPC_FILE).expect("the backend runs");
    let mac = RemoteApi::new(ipc.parent().unwrap());
    let overview = mac.overview().unwrap();
    let source = overview.this_device.id.0;
    let a = stand_in("Computer of the test").await;
    let viewer = a.node.id();
    alias("alias", HERE);
    let air = Air::new(HERE);
    let own = SocketAddr::from((Ipv4Addr::LOCALHOST, a.node.network_info().unwrap().port));
    let theirs = SocketAddr::from((Ipv4Addr::LOCALHOST, mac.network_info().unwrap().port));
    air.door(own, VIEWER_PORT);
    let to_source = air.door(theirs, SOURCE_PORT);
    crate::trial_wire::set(viewer, source, to_source);
    join(&a.node, &mac, source, to_source, 1).await;
    println!("paired, packets so far: {:?}", air.counts());

    let follower = mac.clone();
    let told = Arc::clone(&log);
    mac.subscribe(Arc::new(move |event| {
        if let ApiEvent::WindowShare { session } = event {
            told.told("source", session);
        }
    }));
    std::thread::spawn(move || {
        let end = follower.follow_events(|_| {});
        println!("   the events of the backend ended: {end:?}");
    });
    let told = Arc::clone(&log);
    a.node.subscribe(Arc::new(move |event| {
        if let ApiEvent::WindowShare { session } = event {
            told.told("viewer", session);
        }
    }));

    let record = std::env::temp_dir().join("trial-stage.txt");
    std::fs::write(&record, "").unwrap();
    let opened = std::process::Command::new("open")
        .arg("-n")
        .arg(std::env::var_os("TRIAL_STAGE").unwrap())
        .arg("--args")
        .arg(&record)
        .status();
    println!("the program is opened: {opened:?}");
    let watcher = Arc::clone(&log);
    std::thread::spawn(move || read_stage(&watcher, &record));
    let watcher = Arc::clone(&log);
    std::thread::spawn(move || watch_mac(&watcher));
    let watcher = Arc::clone(&log);
    std::thread::spawn(move || own_hand(&watcher));
    let watcher = Arc::clone(&log);
    std::thread::spawn(move || watch_events(watcher));
    let (watcher, network) = (Arc::clone(&log), air.clone());
    std::thread::spawn(move || watch_load(&watcher, &network));
    let (watcher, node) = (Arc::clone(&log), a.node.clone());
    std::thread::spawn(move || watch_link(&watcher, &node, source));
    let pid = || {
        let stage = log.stage.lock().unwrap();
        stage
            .iter()
            .find_map(|(_, what)| what.strip_prefix("pid ")?.parse::<i32>().ok())
    };
    assert!(until(30., || pid().is_some()).await, "the program did not start");
    let stage = pid().unwrap();

    let (hands, wishes) = mpsc::channel();
    let (input, watcher) = (a.input.clone(), Arc::clone(&log));
    std::thread::spawn(move || hand(&input, &watcher, &wishes));
    let interface = tokio::spawn(play(a.node.clone(), air.clone(), Arc::clone(&log)));

    // The Mac lets the PC ask for its display.
    let access = mac.window_display_access().unwrap();
    println!("may ask: {access:?}");
    if let Some(row) = access.into_iter().find(|row| row.peer == DeviceKey(viewer)) {
        let set = mac.set_window_display_access(row.peer, row.scope, true);
        println!("may ask now: {:?}", set.map(|rows| rows.len()));
    }

    let mut t = Trial {
        a,
        mac,
        viewer,
        source,
        air,
        log,
        hand: hands,
        stage,
        began: Instant::now(),
        kind: None,
        home,
        read: HashMap::new(),
        summary: Vec::new(),
        own: false,
    };
    let parts = std::env::var("TRIAL_PARTS").unwrap_or_default();
    let (given, asked) = (Kind::Given, Kind::Asked);
    if parts.contains("windows") {
        windows::single(&mut t).await;
    }
    if parts.contains("blind") {
        windows::display(&mut t).await;
    }
    if parts.contains("still") {
        // The screen stands still from now on.
        t.toggle();
        // The first display hands the mouse of the Mac over to the PC, and the first stall takes it back.
        t.begins(0).await;
        t.stands("own mouse moves 0", Hand::Moves).await;
        for round in 1..=5 {
            t.begins(round).await;
            if parts.contains("both") {
                t.stands(&format!("own mouse moves {round}"), Hand::Moves).await;
                t.stands(&format!("own mouse rests {round}"), Hand::Rests).await;
            }
            t.stands(&format!("mouse of the PC {round}"), Hand::Theirs).await;
        }
        t.toggle();
    }
    if parts.contains("first") {
        // The mouse of the PC already moves when the first display comes.
        let _ = t.hand.send(Wish::Moves(true));
        t.case("the first display, no break", given, Trouble::Quiet(1.)).await;
        t.kind = None;
        t.case("a new display, 1 s", given, Trouble::Still(1.)).await;
        t.case("the same display, 1 s", given, Trouble::Still(1.)).await;
        t.kind = None;
        t.case("a new display, no break", given, Trouble::Quiet(1.)).await;
    }
    // The pointer of the Mac itself, on a new display that the PC has not touched.
    if parts.contains("own") {
        let _ = t.hand.send(Wish::Moves(false));
        t.log.own.store(true, Ordering::Relaxed);
        t.kind = None;
        t.own = true;
        for seconds in [1., 3., 8.] {
            let name = format!("still for {seconds} s, a film");
            t.case(&name, given, Trouble::Still(seconds)).await;
        }
        for seconds in [1., 3., 8., 20.] {
            let name = format!("still for {seconds} s, nothing moves");
            t.case(&name, given, Trouble::Frozen(seconds)).await;
        }
        t.own = false;
    }
    let after = if parts.contains("own") {
        "the stalls"
    } else {
        "a fresh start"
    };
    if parts.contains("long") {
        let name = format!("10 minutes of film after {after}");
        t.case(&name, given, Trouble::Quiet(600.)).await;
    }
    if parts.contains("short") {
        let name = format!("4 minutes of film after {after}");
        t.case(&name, given, Trouble::Quiet(240.)).await;
    }
    if parts.contains("hand") {
        for seconds in [3., 8.] {
            let name = format!("still for {seconds} s, nothing moves");
            t.case(&name, given, Trouble::Frozen(seconds)).await;
        }
        t.case("still for 3 s, a film", given, Trouble::Still(3.)).await;
    }
    if parts.contains("stall") {
        for seconds in [1., 3., 8., 20.] {
            let name = format!("still for {seconds} s, a film");
            t.case(&name, given, Trouble::Still(seconds)).await;
        }
        for seconds in [1., 3., 8., 20.] {
            let name = format!("still for {seconds} s, nothing moves");
            t.case(&name, given, Trouble::Frozen(seconds)).await;
        }
        t.case("still for 3 s, 1 s, 3 s", given, Trouble::Twice(3., 1.)).await;
        for seconds in [3., 20.] {
            t.case(&format!("still for {seconds} s"), asked, Trouble::Still(seconds))
                .await;
        }
        t.case("still for 12 s, ended meanwhile", given, Trouble::Stopped(12.))
            .await;
        t.case("still for 38 s", given, Trouble::Still(38.)).await;
    }
    if parts.contains("quiet") {
        t.case("nothing happens for 10 minutes", given, Trouble::Quiet(600.))
            .await;
    }
    if parts.contains("address") {
        t.case("Wi-Fi off for 4 s", given, Trouble::Away(4.)).await;
    }
    if parts.contains("ended") {
        t.case("still for 36 s, ended meanwhile", given, Trouble::Stopped(36.))
            .await;
    }
    if parts.contains("heap") {
        for seconds in [1.5, 3., 6.] {
            let name = format!("{seconds} s arrive in one heap");
            t.case(&name, given, Trouble::Heap(seconds)).await;
        }
    }
    if parts.contains("loss") {
        for delay in [100, 200] {
            let name = format!("20 % lost, {delay} ms each way, 30 s");
            t.case(&name, given, Trouble::Poor(0.2, delay, 30.)).await;
        }
    }
    if parts.contains("moved") {
        t.case("another address after 5 s", given, Trouble::Moved(5.)).await;
    }
    println!("=== seconds after the trouble; \"two\" pointers, key and button down: how long");
    println!(
        "      {:<41} {:<8} {:>8} {:>8} {:>8} {:>8} {:>8} {:>8} {:>8} {:>8} {:>8} {:>8}",
        "", "session", "picture", "click", "key", "text", "two", "key", "button", "display", "restart", "control"
    );
    for line in &t.summary {
        println!("   {line}");
    }
    // Everything that the source has written about its video, for a table of its own.
    let _ = t.journal();
    for (at, line) in t.log.rates.lock().unwrap().iter() {
        println!("LINE {:.3} {line}", at / 1000. % 86_400.);
    }
    for (at, text) in t.log.load.lock().unwrap().iter() {
        println!("LOAD {:.3} {text}", at / 1000. % 86_400.);
    }
    interface.abort();
    // SAFETY: The signal goes to the program that this trial has started.
    unsafe { libc::kill(stage, libc::SIGTERM) };
    let _ = t.hand.send(Wish::Clicks(false));
    drop(t.hand);
    t.mac.stop_following();
    t.a.node.shutdown().await;
}
