//! Throwaway: windows of this Mac go to a PC that this test plays. The real backend runs beside it
//! with the mouse, the screens and the windows of the Mac.
use super::*;
use crate::api::{ApiEvent, DeviceKey, pairing};
use base64::Engine as _;
use objc2_core_graphics::{
    CGEvent, CGEventField, CGEventFlags, CGEventSource, CGEventSourceStateID, CGEventTapLocation, CGEventType,
    CGMouseButton,
};
use objc2_foundation::NSPoint;
use oink_foundation::input::MouseButton;
use oink_foundation::window_share::{
    ViewerSize, WindowDirection, WindowInfo, WindowRect, WindowSession, WindowSurface, independent_group,
    independent_slot,
};
use oink_video::capture;
use oink_video::receiver::{ReceivedFrame, WindowReceiver, WindowTrack};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Mutex;

const LEFT_COMMAND: u16 = 0x37;
const RIGHT_COMMAND: u16 = 0x36;
/// The PC's Windows key, which arrives as the command key.
const WINDOWS_KEY: KeyCode = KeyCode::LEFT_GUI;

fn found(what: &str, found: Value) {
    println!("{}", json!({"what": what, "found": found}));
}

/// What a command prints. A command that does not end within half a minute is left alone.
fn sh(command: &str) -> String {
    static COUNT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let count = COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let printed = std::env::temp_dir().join(format!("trial-printed-{count}"));
    let line = format!("( {command} ) > '{}' 2>&1", printed.display());
    let mut child = std::process::Command::new("/bin/sh")
        .args(["-c", &line])
        .spawn()
        .unwrap();
    let began = Instant::now();
    while child.try_wait().unwrap().is_none() {
        if began.elapsed() > Duration::from_secs(30) {
            println!("   `{command}` did not end");
            let _ = child.kill();
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    std::fs::read_to_string(printed).unwrap_or_default().trim().to_owned()
}

/// What the accessibility interface of the Mac says.
fn look(words: &[&str]) -> Value {
    let program = std::env::var_os("TRIAL_LOOK").unwrap();
    let output = std::process::Command::new(program).args(words).output().unwrap();
    serde_json::from_slice(&output.stdout).unwrap_or(Value::Null)
}

/// Where the windows of a program are at every moment from now on, for so many milliseconds.
fn watch(pid: i32, ms: u64) -> std::process::Child {
    std::process::Command::new(std::env::var_os("TRIAL_LOOK").unwrap())
        .args(["watch", &pid.to_string(), &ms.to_string()])
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap()
}

/// What it has seen, and whether a window filled the unseen screen meanwhile.
fn watched(observer: std::process::Child, unseen: Rect) -> (Value, Option<String>, Option<String>) {
    let output = observer.wait_with_output().unwrap();
    let seen: Value = serde_json::from_slice(&output.stdout).unwrap_or(Value::Null);
    let whole = format!(": {:.0},{:.0} {:.0}x{:.0}", unseen.x, unseen.y, unseen.w, unseen.h);
    let steps: Vec<String> = seen["steps"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect();
    let full = steps.iter().position(|step| step.contains(&whole));
    let after = steps
        .iter()
        .rposition(|step| step.contains(&whole))
        .and_then(|last| steps.get(last + 1));
    (seen, full.map(|n| steps[n].clone()), after.cloned())
}

fn text(w: &WindowInfo, title: &str) -> String {
    let said = look(&["text", &w.pid.to_string(), title]);
    said.as_str().unwrap_or_default().to_owned()
}

fn rect_of(said: &Value) -> Option<WindowRect> {
    let r: Vec<f64> = said["frame"].as_array()?.iter().filter_map(Value::as_f64).collect();
    let [x, y, width, height] = r[..] else {
        return None;
    };
    Some(WindowRect { x, y, width, height })
}

/// Menus and other things without a title bar that the program has open.
fn over_it(w: &WindowInfo) -> Vec<WindowRect> {
    let all = look(&["windows", &w.pid.to_string()]);
    let all = all.as_array().cloned().unwrap_or_default();
    let above = all
        .iter()
        .filter(|w| w["layer"].as_i64().is_some_and(|layer| layer > 20));
    above.filter_map(rect_of).filter(|r| r.height > 50.).collect()
}

fn call(method: &str, params: Value) -> Result<Value, String> {
    let mut command = std::process::Command::new(std::env::var_os("TRIAL_AGENT").unwrap());
    command
        .arg("--home")
        .arg(std::env::var_os("TRIAL_HOME").unwrap())
        .args(["call", method]);
    if !params.is_null() {
        command.arg(params.to_string());
    }
    let output = command.output().unwrap();
    if !output.status.success() {
        return Err(String::from_utf8_lossy(&output.stderr).trim().to_owned());
    }
    Ok(serde_json::from_slice(&output.stdout).unwrap_or(Value::Null))
}

fn listed(list: &str, pair: &str) -> Option<Value> {
    call("pairings", Value::Null).unwrap()[list]
        .as_array()?
        .iter()
        .find(|entry| entry["id"] == pair)
        .cloned()
}

/// All screens of the Mac, small, as text in the log.
fn picture(name: &str) {
    let folder = std::env::temp_dir().join(format!("trial-{name}"));
    let _ = std::fs::create_dir_all(&folder);
    let place = folder.display();
    sh(&format!(
        "cd '{place}' && screencapture -x -t jpg 1.jpg 2.jpg 3.jpg; sips -Z 900 *.jpg"
    ));
    for screen in 1..4 {
        let file = folder.join(format!("{screen}.jpg"));
        if file.exists() {
            println!(
                "PICTURE {name}-{screen} {}",
                sh(&format!("base64 -i '{}' | tr -d '\\n'", file.display()))
            );
        }
    }
}

fn pause(ms: u64) {
    std::thread::sleep(Duration::from_millis(ms));
}

fn wait<T>(ms: u64, mut ready: impl FnMut() -> Option<T>) -> Option<T> {
    let began = Instant::now();
    loop {
        if let Some(value) = ready() {
            return Some(value);
        }
        if began.elapsed() > Duration::from_millis(ms) {
            return None;
        }
        pause(4);
    }
}

fn since(from: Instant, at: Instant) -> u64 {
    at.saturating_duration_since(from).as_millis() as u64
}

fn four(r: WindowRect) -> Value {
    json!([r.x, r.y, r.width, r.height])
}

/// One step of the hand away at most, and as large as before.
fn near(now: WindowRect, before: WindowRect) -> bool {
    let close = |a: f64, b: f64, by: f64| (a - b).abs() < by;
    close(now.x, before.x, 30.)
        && close(now.y, before.y, 30.)
        && close(now.width, before.width, 3.)
        && close(now.height, before.height, 3.)
}

/// The windows this test has opened: two texts and a page that never stands still.
fn documents() -> Vec<WindowInfo> {
    let mut windows = capture::windows().unwrap_or_default();
    windows.retain(|w| w.title.starts_with("One") || w.title.starts_with("Two") || w.title.contains("moving"));
    windows.sort_by_key(|w| (w.title.contains("moving"), w.title.clone()));
    windows
}

fn now(w: &WindowInfo) -> Option<WindowInfo> {
    let mut all = capture::windows().unwrap_or_default();
    all.retain(|now| now.id == w.id && now.pid == w.pid);
    all.pop()
}

fn frame(w: &WindowInfo) -> Option<WindowRect> {
    now(w).map(|now| now.rect)
}

/// What the program itself says about its window, also while no list has it.
fn state(w: &WindowInfo, title: &str) -> Value {
    look(&["state", &w.pid.to_string(), title])
}

fn screens() -> Vec<(String, Rect)> {
    let displays = oink_display::platform_backend().unwrap().displays().unwrap();
    displays
        .into_iter()
        .map(|d| {
            (
                format!(
                    "{} {}x{} primary {}",
                    d.name, d.pixel_width, d.pixel_height, d.is_primary
                ),
                d.bounds,
            )
        })
        .collect()
}

fn tell_screens(what: &str) {
    let all: Vec<_> = screens()
        .into_iter()
        .map(|(name, r)| json!({"screen": name, "bounds": [r.x, r.y, r.w, r.h]}))
        .collect();
    found(what, json!(all));
}

/// What the other computer saw.
#[derive(Default)]
struct Seen {
    sessions: Mutex<Vec<(Instant, WindowSession)>>,
    frames: Mutex<Vec<(Instant, String, u32, u32)>>,
    /// For each window the coded pictures since its last whole one.
    streams: Mutex<HashMap<String, Vec<u8>>>,
}

impl Seen {
    fn took(&self, id: &str, picture: &ReceivedFrame) {
        let mut frames = self.frames.lock().unwrap();
        frames.push((Instant::now(), id.to_owned(), picture.width, picture.height));
        drop(frames);
        let mut streams = self.streams.lock().unwrap();
        if picture.keyframe {
            streams.insert(id.to_owned(), picture.data.clone());
        } else if let Some(stream) = streams.get_mut(id) {
            stream.extend_from_slice(&picture.data);
        }
    }

    /// What the window looks like over there, to be decoded later.
    fn keep(&self, name: &str, id: &str) {
        let streams = self.streams.lock().unwrap();
        match streams.get(id) {
            Some(stream) if stream.len() < 3_000_000 => {
                println!(
                    "H264 {name} {}",
                    base64::engine::general_purpose::STANDARD.encode(stream)
                );
            }
            other => println!("   no picture to keep for {name}: {:?}", other.map(Vec::len)),
        }
    }

    fn steps(&self, from: Instant) -> Value {
        let sessions = self.sessions.lock().unwrap();
        let steps: Vec<_> = sessions
            .iter()
            .filter(|(at, _)| *at >= from)
            .map(|(at, s)| {
                json!({
                    "ms": since(from, *at), "group": independent_group(&s.id).map(|g| &g[20..]), "slot": independent_slot(&s.id),
                    "state": s.state, "held": s.held, "app": s.source_window.app_name, "title": s.source_window.title,
                    "icon": s.icon.as_ref().map(|png| png.len()), "minimized": s.minimized,
                    "rect": four(s.geometry.rect), "pixels": [s.geometry.width, s.geometry.height],
                    "revision": s.geometry.revision, "anchor": s.geometry.rtp_timestamp.is_some(),
                    "offer": s.offer_sdp.is_some(), "error": s.error,
                })
            })
            .collect();
        json!(steps)
    }

    fn pictures(&self, from: Instant) -> Value {
        let frames = self.frames.lock().unwrap();
        let mut told: Vec<(String, Instant, u32, (u32, u32))> = Vec::new();
        for (at, id, w, h) in frames.iter().filter(|(at, ..)| *at >= from) {
            match told.iter_mut().find(|(known, ..)| known == id) {
                Some(entry) => (entry.2, entry.3) = (entry.2 + 1, (*w, *h)),
                None => told.push((id.clone(), *at, 1, (*w, *h))),
            }
        }
        let told: Vec<_> = told
            .into_iter()
            .map(|(id, first, count, (w, h))| {
                json!({"group": independent_group(&id).map(|g| g[20..].to_owned()), "slot": independent_slot(&id),
                    "first_ms": since(from, first), "frames": count, "size": [w, h]})
            })
            .collect();
        json!(told)
    }

    fn first_frame(&self, from: Instant, id: &str) -> Option<Instant> {
        let frames = self.frames.lock().unwrap();
        frames
            .iter()
            .find(|(at, of, ..)| *at >= from && of == id)
            .map(|(at, ..)| *at)
    }

    /// The first window that arrives after `from`.
    fn arrived(&self, from: Instant) -> Option<(Instant, WindowSession)> {
        let sessions = self.sessions.lock().unwrap();
        let known: HashSet<_> = sessions
            .iter()
            .filter(|(at, _)| *at < from)
            .map(|(_, s)| s.id.clone())
            .collect();
        sessions
            .iter()
            .find(|(at, s)| *at >= from && !known.contains(&s.id))
            .cloned()
    }

    /// How a window ended over there.
    fn end(&self, id: &str) -> Value {
        let sessions = self.sessions.lock().unwrap();
        let last = sessions.iter().rev().find(|(_, s)| s.id == id);
        json!(last.map(|(_, s)| json!({"state": s.state, "error": s.error})))
    }

    /// Only a window that ends without an error goes from the other screen by itself.
    fn quietly(&self, id: &str) -> bool {
        let end = self.end(id);
        end["state"] == "closed" && end["error"].is_null()
    }

    fn released(&self, id: &str) -> Option<Instant> {
        let sessions = self.sessions.lock().unwrap();
        sessions
            .iter()
            .find(|(_, s)| s.id == id && s.held.is_none())
            .map(|(at, _)| *at)
    }
}

/// Which window over there is in front, and which ones are out of sight.
#[derive(Default)]
struct Wishes {
    front: Option<String>,
    hidden: HashSet<String>,
    revision: u64,
}

fn viewers(node: &Node) -> Vec<WindowSession> {
    let mut sessions = node.window_share_sessions().unwrap_or_default();
    sessions.retain(|s| s.direction == WindowDirection::Viewer && !s.display);
    sessions
}

/// Where the PC shows a window: all at the same place. Only the one in front takes input.
fn area(s: &WindowSession) -> WindowRect {
    WindowRect {
        x: 80.,
        y: 60.,
        width: s.geometry.rect.width,
        height: s.geometry.rect.height,
    }
}

fn surface(s: &WindowSession, wishes: &Wishes) -> WindowSurface {
    WindowSurface {
        session_id: s.id.clone(),
        content_rect: area(s),
        geometry_revision: s.geometry.revision,
        focused: s.held.is_none() && wishes.front.as_ref().is_none_or(|front| *front == s.id),
        visible: !wishes.hidden.contains(&s.id),
        // As the real page: only once it shows a picture of this geometry.
        media_ready: s.geometry.rtp_timestamp.is_some(),
        covered: false,
    }
}

/// The part of the interface program: answers an offer, takes the pictures and says how large and
/// where it shows them.
async fn play(node: Node, seen: Arc<Seen>, wishes: Arc<Mutex<Wishes>>) {
    let mut groups: HashMap<String, WindowReceiver> = HashMap::new();
    let mut tracks: HashMap<String, WindowTrack> = HashMap::new();
    let mut told: HashMap<String, (u64, bool, bool, u64)> = HashMap::new();
    loop {
        tokio::time::sleep(Duration::from_millis(4)).await;
        let sessions = viewers(&node);
        tracks.retain(|id, _| sessions.iter().any(|s| &s.id == id));
        told.retain(|id, _| sessions.iter().any(|s| &s.id == id));
        groups.retain(|group, _| {
            sessions
                .iter()
                .any(|s| independent_group(&s.id) == Some(group.as_str()))
        });
        for s in &sessions {
            let (Some(group), Some(slot)) = (independent_group(&s.id), independent_slot(&s.id)) else {
                continue;
            };
            if let Some(sdp) = &s.offer_sdp
                && !groups.contains_key(group)
            {
                let began = Instant::now();
                match WindowReceiver::answer(
                    sdp,
                    Arc::new(|error: String| println!("   the receiver ended: {error}")),
                )
                .await
                {
                    Ok((receiver, answer)) => {
                        groups.insert(group.to_owned(), receiver);
                        let id = s.id.clone();
                        let sent = api(&node, move |node| node.window_share_answer(id, answer)).await;
                        println!("   answered after {} ms: {sent:?}", since(began, Instant::now()));
                    }
                    Err(error) => println!("   no answer to the offer: {error:#}"),
                }
            }
            let Some(receiver) = groups.get(group) else {
                continue;
            };
            if let Some(track) = tracks.get(&s.id) {
                if let Some(anchor) = s.geometry.rtp_timestamp {
                    track.update_anchor(anchor);
                }
            } else {
                let (frames, id) = (Arc::clone(&seen), s.id.clone());
                let on_frame = Arc::new(move |picture: ReceivedFrame| frames.took(&id, &picture));
                match receiver.attach(slot, s.geometry.rtp_timestamp, on_frame) {
                    Ok(track) => {
                        tracks.insert(s.id.clone(), track);
                    }
                    Err(error) => println!("   no track for slot {slot}: {error:#}"),
                }
            }
            let (surface, wished) = {
                let wishes = wishes.lock().unwrap();
                (surface(s, &wishes), wishes.revision)
            };
            let anchored = s.geometry.rtp_timestamp.is_some();
            let now = (s.geometry.revision, anchored, s.held.is_some(), wished);
            if told.get(&s.id) == Some(&now) || s.offer_sdp.is_some() {
                continue;
            }
            let first = told.insert(s.id.clone(), now).is_none();
            let id = s.id.clone();
            let (r, place) = (s.geometry.rect, surface.content_rect);
            let size = ViewerSize {
                width: r.width as u32,
                height: r.height as u32,
                scale: 1.,
                refresh_hz: 60,
            };
            let done = api(&node, move |node| {
                (
                    first.then(|| node.window_share_viewer_size(id.clone(), size)),
                    first.then(|| node.window_share_viewer_place(id, place, false)),
                    node.window_share_surface(surface),
                )
            });
            println!("   told size, place, surface: {:?}", done.await);
        }
    }
}

/// The mouse and the keyboard of the Mac.
struct Hand {
    at: Point,
    screen: Rect,
}

impl Hand {
    fn new() -> Self {
        let screen = screens()
            .into_iter()
            .find(|(name, _)| name.ends_with("primary true"))
            .unwrap()
            .1;
        Self {
            at: Self::here(),
            screen,
        }
    }

    fn here() -> Point {
        let at = CGEvent::location(CGEvent::new(None).as_deref());
        Point::new(at.x, at.y)
    }

    fn mouse(&mut self, ty: CGEventType, dx: f64, dy: f64) {
        let s = self.screen;
        self.at = Point::new(
            (self.at.x + dx).clamp(s.x, s.x + s.w - 1.),
            (self.at.y + dy).clamp(s.y, s.y + s.h - 1.),
        );
        let source = CGEventSource::new(CGEventSourceStateID::HIDSystemState);
        let at = NSPoint::new(self.at.x, self.at.y);
        let event = CGEvent::new_mouse_event(source.as_deref(), ty, at, CGMouseButton::Left).unwrap();
        CGEvent::set_double_value_field(Some(&event), CGEventField::MouseEventDeltaX, dx);
        CGEvent::set_double_value_field(Some(&event), CGEventField::MouseEventDeltaY, dy);
        if ty != CGEventType::MouseMoved {
            CGEvent::set_integer_value_field(Some(&event), CGEventField::MouseEventClickState, 1);
        }
        CGEvent::post(CGEventTapLocation::HIDEventTap, Some(&event));
        pause(8);
    }

    fn key(&self, code: u16, pressed: bool) {
        let source = CGEventSource::new(CGEventSourceStateID::HIDSystemState);
        let event = CGEvent::new_keyboard_event(source.as_deref(), code, pressed).unwrap();
        let bit = if code == LEFT_COMMAND { 0x8 } else { 0x10 };
        let flags = if pressed { 0x10_0000 | bit } else { 0 };
        CGEvent::set_flags(Some(&event), CGEventFlags(flags));
        CGEvent::post(CGEventTapLocation::HIDEventTap, Some(&event));
        pause(8);
    }

    fn go(&mut self, ty: CGEventType, to: Point) {
        loop {
            let (dx, dy) = (to.x - self.at.x, to.y - self.at.y);
            let far = dx.hypot(dy);
            if far < 0.5 {
                break;
            }
            let part = (14. / far).min(1.);
            self.mouse(ty, dx * part, dy * part);
        }
    }

    /// From the other computer back to the middle of this one.
    fn home(&mut self) {
        self.at = Self::here();
        for _ in 0..70 {
            self.mouse(CGEventType::MouseMoved, -40., 0.);
        }
        pause(300);
        let back = Self::here();
        self.at = back;
        self.go(CGEventType::MouseMoved, Point::new(900., 500.));
        let now = Self::here();
        let left = CGMouseButton::Left;
        found(
            "the pointer is back on the Mac",
            json!({
                "arrived": [back.x, back.y], "moves": (now.x - 900.).abs() < 3. && (now.y - 500.).abs() < 3.,
                "button_down": CGEventSource::button_state(CGEventSourceStateID::CombinedSessionState, left),
                "command_down": CGEventSource::flags_state(CGEventSourceStateID::CombinedSessionState).0 & 0x10_0000 != 0,
            }),
        );
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Gesture {
    KeyAtEdge,
    KeyHeld,
    Push,
    Nothing,
}

#[derive(Clone, Copy, Debug)]
enum Grip {
    /// Where along the width of the title bar.
    Title(f64),
    /// The text, which selects instead of moving the window.
    Text,
    /// The right border, which resizes.
    Border,
}

struct Trial {
    a: Dev,
    seen: Arc<Seen>,
    wishes: Arc<Mutex<Wishes>>,
    peer: String,
    own: String,
    hand: Hand,
    /// A height of the Mac's screen at which the other computer stands beside it.
    height: f64,
}

/// A window that is over there.
#[derive(Clone)]
struct Given {
    window: WindowInfo,
    id: String,
    before: WindowRect,
}

impl Trial {
    fn wish(&self, change: impl FnOnce(&mut Wishes)) {
        let mut wishes = self.wishes.lock().unwrap();
        change(&mut wishes);
        wishes.revision += 1;
    }

    /// The person looks at this window over there.
    fn front(&self, id: &str) {
        self.wish(|wishes| wishes.front = Some(id.to_owned()));
        pause(600);
    }

    fn view(&self, id: &str) -> Option<WindowSession> {
        viewers(&self.a.node).into_iter().find(|s| s.id == id)
    }

    fn size(&self, id: &str) -> WindowRect {
        self.view(id).map(|s| s.geometry.rect).unwrap_or(WindowRect {
            x: 0.,
            y: 0.,
            width: 1.,
            height: 1.,
        })
    }

    fn gone(&self, from: Instant, id: &str) -> Option<u64> {
        self.gone_within(from, id, 6000)
    }

    fn gone_within(&self, from: Instant, id: &str, ms: u64) -> Option<u64> {
        wait(ms, || self.view(id).is_none().then(|| since(from, Instant::now())))
    }

    /// The PC's own mouse at a point of the picture, counted in the window's points.
    fn over(&self, id: &str, x: f64, y: f64) {
        let sessions = viewers(&self.a.node);
        let Some(s) = sessions.iter().find(|s| s.id == id) else {
            println!("   there is no window {id} to point at");
            return;
        };
        let place = area(s);
        let to = Point::new(place.x + x, place.y + y);
        for _ in 0..200 {
            let at = self.a.input.cursor_position().unwrap();
            let (dx, dy) = (to.x - at.x, to.y - at.y);
            let far = dx.hypot(dy);
            if far < 0.01 {
                break;
            }
            let part = (20. / far).min(1.);
            let next = Point::new(at.x + dx * part, at.y + dy * part);
            self.a.input.feed(&CapturedEvent {
                physical: true,
                event: InputEvent::PointerDelta {
                    dx: dx * part,
                    dy: dy * part,
                },
                source: SourceKind::Mouse,
                time_us: 0,
                cursor: Some(next),
            });
            self.a.input.set_cursor(next);
            pause(8);
        }
    }

    fn press(&self, button: MouseButton, pressed: bool) {
        self.a.input.feed(&CapturedEvent {
            physical: true,
            event: InputEvent::Button { button, pressed },
            source: SourceKind::Mouse,
            time_us: 0,
            cursor: self.a.input.cursor_position().ok(),
        });
        pause(40);
    }

    fn click(&self, id: &str, x: f64, y: f64) {
        self.over(id, x, y);
        pause(250);
        self.press(MouseButton::Left, true);
        self.press(MouseButton::Left, false);
        pause(250);
    }

    /// A click in the picture on something whose place on the Mac is known.
    fn click_on(&self, given: &Given, target: WindowRect) {
        let Some(window) = frame(&given.window) else {
            println!("   the window is not there");
            return;
        };
        self.click(
            &given.id,
            target.x + target.width / 2. - window.x,
            target.y + target.height / 2. - window.y,
        );
    }

    /// Keys of the PC's own keyboard, by their place on it.
    fn keys(&self, held: Option<KeyCode>, usages: &[u16]) {
        if let Some(held) = held {
            key(&self.a.input, held, true);
            pause(40);
        }
        for usage in usages {
            key(&self.a.input, KeyCode::keyboard(*usage), true);
            pause(30);
            key(&self.a.input, KeyCode::keyboard(*usage), false);
            pause(30);
        }
        if let Some(held) = held {
            key(&self.a.input, held, false);
            pause(40);
        }
    }

    /// Something the program shows, as it is on the Mac and as it arrives.
    fn show(&self, name: &str, id: &str) {
        self.seen.keep(name, id);
        picture(name);
    }

    /// The other computer sends a window back. It has to be again where it was.
    async fn close(&mut self, name: &str, given: &Given) {
        let began = Instant::now();
        let session = given.id.clone();
        let stopped = api(&self.a.node, move |node| node.window_share_stop(session)).await;
        let home = wait(6000, || frame(&given.window).filter(|now| near(*now, given.before)));
        found(
            name,
            json!({
                "right": home.is_some(), "closed": format!("{stopped:?}"),
                "home_after_ms": home.map(|_| since(began, Instant::now())), "wanted": four(given.before),
                "now": frame(&given.window).map(four), "seen": self.seen.steps(began),
            }),
        );
    }

    fn give(&mut self, w: &WindowInfo) -> Option<Given> {
        let began = Instant::now();
        let before = w.rect;
        let send = call("independent_send", json!({"peer": self.peer, "id": w.id, "pid": w.pid}));
        let arrived = wait(4000, || self.seen.arrived(began));
        let first = arrived
            .as_ref()
            .and_then(|(_, s)| wait(12_000, || self.seen.first_frame(began, &s.id)));
        pause(1200);
        let id = arrived.as_ref().map(|(_, s)| s.id.clone());
        found(
            "a window from the picker",
            json!({
                "right": first.is_some(), "window": w.title, "app": w.app_name, "sent": format!("{send:?}"),
                "offered_ms": arrived.as_ref().map(|(at, _)| since(began, *at)),
                "first_picture_ms": first.map(|at| since(began, at)), "before": four(before),
                "now": frame(w).map(four), "seen": self.seen.steps(began), "pictures": self.seen.pictures(began),
            }),
        );
        id.map(|id| Given {
            window: w.clone(),
            id,
            before,
        })
    }

    /// Pictures of each window while the person does nothing. The page has to go on moving.
    fn still_moving(&self, what: &str, given: &[Given]) {
        let began = Instant::now();
        pause(2500);
        let frames = |g: &Given| {
            let frames = self.seen.frames.lock().unwrap();
            frames.iter().filter(|(at, id, ..)| *at >= began && *id == g.id).count()
        };
        let all: Vec<_> = given
            .iter()
            .map(|g| json!({"window": g.window.title, "pictures": frames(g), "place": frame(&g.window).map(four)}))
            .collect();
        let page = given.iter().find(|g| g.window.title.contains("moving")).map(frames);
        found(
            what,
            json!({"right": page.is_none_or(|count| count > 80), "in_2500_ms": all}),
        );
    }

    /// GitHub's Mac falls back to a small screen when another one comes or goes.
    fn whole_screen(&mut self) {
        println!(
            "   {}",
            sh(&format!("'{}' 1920 1080", std::env::var("TRIAL_MODE").unwrap()))
        );
        pause(2000);
        let screen = Hand::new().screen;
        let layout = call("layout", Value::Null).unwrap();
        let all = layout["geometry"]["screens"].as_array().unwrap().clone();
        let of = |own: bool| {
            let s = all
                .iter()
                .find(|s| (s["key"]["device"] == self.own.as_str()) == own)
                .unwrap();
            (s["origin"]["y"].as_f64().unwrap(), s["size"]["h"].as_f64().unwrap())
        };
        let (own, other) = (of(true), of(false));
        self.hand.screen = screen;
        self.height = screen.y + (other.0 + other.1 / 2. - own.0) / own.1 * screen.h;
        println!(
            "   the screen is {screen:?}, the other computer stands at a height of {}",
            self.height
        );
    }

    /// Each window at its own place on the main screen.
    fn spread(&self) {
        for (index, w) in documents().iter().enumerate() {
            let at = WindowRect {
                x: 120. + 140. * index as f64,
                y: 90. + 120. * index as f64,
                width: 640.,
                height: 460.,
            };
            println!("   {} placed: {}", w.title, capture::restore_window(w, at));
        }
        pause(700);
    }

    fn drag(&mut self, name: &str, w: &WindowInfo, grip: Grip, gesture: Gesture, hold_ms: u64) -> Option<Given> {
        let setting = match gesture {
            Gesture::KeyAtEdge | Gesture::Nothing => "key_at_edge",
            Gesture::KeyHeld => "key_held",
            Gesture::Push => "push",
        };
        let set = call("set_input_settings", json!({"settings": {"window_drag": setting}}));
        let _ = capture::activate_window(w);
        pause(900);
        let Some(before) = frame(w) else {
            found(name, json!({"right": false, "why": "the window is not there"}));
            return None;
        };
        println!("== {name}: {setting} {:?} from {before:?}", set.err());
        let from = match grip {
            Grip::Title(share) => Point::new(before.x + before.width * share, before.y + 14.),
            Grip::Text => Point::new(before.x + 40., before.y + 90.),
            Grip::Border => Point::new(before.x + before.width - 1., before.y + before.height / 2.),
        };
        self.hand.at = Hand::here();
        self.hand.go(CGEventType::MouseMoved, from);
        pause(150);
        if gesture == Gesture::KeyHeld {
            self.hand.key(RIGHT_COMMAND, true);
            pause(60);
        }
        self.hand.mouse(CGEventType::LeftMouseDown, 0., 0.);
        pause(90);
        let edge = self.hand.screen.x + self.hand.screen.w - 1.;
        self.hand
            .go(CGEventType::LeftMouseDragged, Point::new(edge, self.height));
        let at_edge = frame(w);
        self.a.input.take_injected();
        self.a.input.record_injection_times();
        let mut began = Instant::now();
        let pushes = if gesture == Gesture::Push { 90 } else { 45 };
        for _ in 0..pushes {
            self.hand.mouse(CGEventType::LeftMouseDragged, 8., 0.);
        }
        if gesture == Gesture::KeyAtEdge {
            began = Instant::now();
            self.hand.key(LEFT_COMMAND, true);
        }
        // A pointer that arrives is put to its place together with the change of the mode.
        let over = wait(1500, || {
            matches!(self.a.input.mode(), Some(CaptureMode::Local)).then(Instant::now)
        });
        let arrived = wait(3000, || self.seen.arrived(began));
        let injected = self.a.input.take_injection_times();
        let over = over.map(|at| injected.first().map_or(at, |(first, _)| at.min(*first)));
        // The person goes on moving over there until the button comes up.
        let until = Instant::now() + Duration::from_millis(hold_ms);
        while Instant::now() < until {
            self.hand.mouse(CGEventType::LeftMouseDragged, 3., 2.);
            pause(20);
        }
        if hold_ms > 1000 {
            picture(&format!("{name}-held"));
        }
        let let_go = Instant::now();
        self.hand.mouse(CGEventType::LeftMouseUp, 0., 0.);
        match gesture {
            Gesture::KeyAtEdge => self.hand.key(LEFT_COMMAND, false),
            Gesture::KeyHeld => self.hand.key(RIGHT_COMMAND, false),
            Gesture::Push | Gesture::Nothing => {}
        }
        self.arrival(
            name,
            w,
            before,
            arrived,
            (began, over, let_go),
            json!({
                "gesture": format!("{gesture:?}"), "grip": format!("{grip:?}"), "at_the_edge": at_edge.map(four),
            }),
        )
    }

    /// What became of a window that was dragged over.
    fn arrival(
        &self,
        name: &str,
        w: &WindowInfo,
        before: WindowRect,
        arrived: Option<(Instant, WindowSession)>,
        (began, over, let_go): (Instant, Option<Instant>, Instant),
        how: Value,
    ) -> Option<Given> {
        let id = arrived.as_ref().map(|(_, s)| s.id.clone());
        let first = id
            .as_ref()
            .and_then(|id| wait(12_000, || self.seen.first_frame(began, id)));
        let released = id.as_ref().and_then(|id| wait(2000, || self.seen.released(id)));
        pause(1200);
        found(
            name,
            json!({
                "right": over.is_some() && first.is_some() && released.is_some(), "how": how, "before": four(before),
                "pointer_over_ms": over.map(|at| since(began, at)),
                "window_offered_ms": arrived.as_ref().map(|(at, _)| since(began, *at)),
                "held": arrived.as_ref().and_then(|(_, s)| s.held), "let_go_ms": since(began, let_go),
                "released_after_ms": released.map(|at| at.saturating_duration_since(let_go).as_millis() as u64),
                "first_picture_ms": first.map(|at| since(began, at)), "now": frame(w).map(four),
                "seen": self.seen.steps(began), "pictures": self.seen.pictures(began),
            }),
        );
        picture(name);
        if let Some(id) = &id {
            self.seen.keep(name, id);
        }
        id.map(|id| Given {
            window: w.clone(),
            id,
            before,
        })
    }

    /// One turn of the PC's own mouse, as its system reports it.
    fn turn(&self, dx: f64, dy: f64) {
        let input = &self.a.input;
        let at = input.cursor_position().unwrap();
        let local = matches!(input.mode(), Some(CaptureMode::Local));
        let next = if local {
            Point::new((at.x + dx).clamp(0., 1599.), (at.y + dy).clamp(0., 999.))
        } else {
            at
        };
        let taken = input.feed(&CapturedEvent {
            physical: true,
            event: InputEvent::PointerDelta { dx, dy },
            source: SourceKind::Mouse,
            time_us: 0,
            cursor: Some(next),
        });
        if local && taken == oink_foundation::input::Disposition::Pass {
            input.set_cursor(next);
        }
        pause(8);
    }

    /// The PC's mouse brings the pointer of the Mac to a point there.
    fn far(&self, to: Point) -> bool {
        for _ in 0..900 {
            let at = Hand::here();
            let (dx, dy) = (to.x - at.x, to.y - at.y);
            let distance = dx.hypot(dy);
            if distance < 1.5 {
                return true;
            }
            let part = (12. / distance).min(1.);
            self.turn(dx * part, dy * part);
        }
        println!(
            "   the PC's mouse does not get to {to:?}, the pointer is at {:?}, mode {:?}",
            Hand::here(),
            self.a.input.mode()
        );
        false
    }

    /// The hand on the Mac had the pointer last. The PC's mouse brings it over there, or its clicks go to the Mac.
    fn over_there(&self) {
        self.far(Point::new(self.hand.screen.x + self.hand.screen.w - 1., self.height));
        for _ in 0..60 {
            if matches!(self.a.input.mode(), Some(CaptureMode::Local)) {
                break;
            }
            self.turn(8., 0.);
        }
        found(
            "the PC's mouse brings the pointer to the PC",
            json!({"right": matches!(self.a.input.mode(), Some(CaptureMode::Local)), "at": format!("{:?}", self.a.input.cursor_position().ok())}),
        );
    }

    /// One mouse for both computers, and it hangs on the PC: it drags a window of the Mac over.
    fn drag_from_afar(&mut self, name: &str, w: &WindowInfo, hold_ms: u64) -> Option<Given> {
        let set = call(
            "set_input_settings",
            json!({"settings": {"window_drag": "key_at_edge"}}),
        );
        let _ = capture::activate_window(w);
        pause(900);
        let before = frame(w)?;
        println!("== {name}: {:?} from {before:?}, {:?}", set.err(), self.a.input.mode());
        let reached = self.far(Point::new(before.x + before.width * 0.5, before.y + 14.));
        pause(150);
        self.press(MouseButton::Left, true);
        pause(90);
        let edge = self.hand.screen.x + self.hand.screen.w - 1.;
        self.far(Point::new(edge, self.height));
        let at_edge = frame(w);
        for _ in 0..45 {
            self.turn(8., 0.);
        }
        let began = Instant::now();
        key(&self.a.input, KeyCode::LEFT_CTRL, true);
        let over = wait(1500, || {
            matches!(self.a.input.mode(), Some(CaptureMode::Local)).then(Instant::now)
        });
        let landed = self.a.input.cursor_position().ok();
        let arrived = wait(3000, || self.seen.arrived(began));
        let until = Instant::now() + Duration::from_millis(hold_ms);
        while Instant::now() < until {
            self.turn(3., 2.);
            pause(12);
        }
        picture(&format!("{name}-held"));
        let let_go = Instant::now();
        self.press(MouseButton::Left, false);
        key(&self.a.input, KeyCode::LEFT_CTRL, false);
        self.arrival(
            name,
            w,
            before,
            arrived,
            (began, over, let_go),
            json!({
                "title_bar_reached": reached, "at_the_edge": at_edge.map(four), "landed": format!("{landed:?}"),
            }),
        )
    }

    /// The system can put windows somewhere else when a screen goes. They have to be back soon, and stay there.
    fn all_home(&self, name: &str, windows: &[(&WindowInfo, WindowRect)]) {
        let gone = wait(5000, || (screens().len() == 1).then(Instant::now));
        let began = Instant::now();
        let (mut away, mut back) = (Vec::new(), None);
        while began.elapsed() < Duration::from_millis(3500) {
            let ms = since(began, Instant::now());
            let astray: Vec<_> = windows
                .iter()
                .map(|(w, before)| (w, *before, frame(w)))
                .filter(|(_, before, now)| !now.is_some_and(|now| near(now, *before)))
                .map(|(w, before, now)| json!({"ms": ms, "window": w.title, "wanted": four(before), "now": now.map(four)}))
                .collect();
            back = if astray.is_empty() { back.or(Some(ms)) } else { None };
            away.extend(astray);
            pause(60);
        }
        found(
            name,
            json!({"right": gone.is_some() && back.is_some(), "unseen_screen_gone": gone.is_some(), "all_there_from_ms": back, "astray": away}),
        );
    }
}

fn unseen(t: &Trial) -> Option<Value> {
    let began = Instant::now();
    let host = call("independent_start", json!({"peer": t.peer}));
    found(
        "the unseen screen",
        json!({"right": host.is_ok(), "ms": since(began, Instant::now()), "host": host.clone().unwrap_or_else(Value::String)}),
    );
    tell_screens("screens with the unseen one");
    host.ok()
}

fn put_away(host: &Value) {
    let stop = call("window_share_stop", json!({"session_id": host["id"]}));
    let same = wait(8000, || (screens().len() == 1).then_some(()));
    found(
        "the picker is closed",
        json!({"right": same.is_some(), "stopped": format!("{stop:?}")}),
    );
}

/// Offers windows as the picker does, without a drag, and uses them over there.
async fn pick(t: &mut Trial) {
    println!("== picker");
    let Some(host) = unseen(t) else {
        return;
    };
    stranger(t, "a window that opens there while nothing is shared");
    corner(t);
    // The hand of the Mac has brought the pointer home. The person goes back to the PC.
    t.over_there();
    let mut given = Vec::new();
    for w in documents().iter().take(3) {
        given.extend(t.give(w));
    }
    offered(&given);
    let groups: HashSet<_> = given.iter().filter_map(|g| independent_group(&g.id)).collect();
    println!("   {} windows on {} connections", given.len(), groups.len());
    // All of them lie on each other over here. Each has to go on painting.
    t.still_moving("all windows lie on each other", &given);
    picture("picker");
    for g in &given {
        t.seen.keep(
            &format!("window-{}", g.window.title.split([' ', '.']).next().unwrap()),
            &g.id,
        );
    }
    act(t, &given).await;
    for g in &given {
        if t.view(&g.id).is_some() {
            t.close("a window from the picker goes home", g).await;
        }
    }
    pause(1500);
    put_away(&host);
}

/// The system puts a small mark on each window that is shared. It is no window to share.
fn offered(given: &[Given]) {
    let list = call("independent_windows", Value::Null).unwrap_or_default();
    let small = |w: &&Value| w["rect"]["width"].as_f64().is_some_and(|width| width < 100.);
    let all = list.as_array().cloned().unwrap_or_default();
    let marks: Vec<_> = given
        .iter()
        .flat_map(|g| {
            look(&["windows", &g.window.pid.to_string()])
                .as_array()
                .cloned()
                .unwrap_or_default()
        })
        .filter(|w| rect_of(w).is_some_and(|r| r.width < 100. && r.height < 60.))
        .collect();
    let wrong: Vec<_> = all.iter().filter(small).collect();
    let titles: Vec<_> = all.iter().map(|w| json!([w["app_name"], w["title"]])).collect();
    found(
        "the marks of the system are not offered",
        json!({"right": wrong.is_empty() && !all.is_empty() && !marks.is_empty(), "offered": titles, "small": wrong, "marks": marks.len()}),
    );
}

/// The hand pushes a window far over the lower right corner, where the unseen screen hangs. It is no new
/// window there: it stays where it was let go.
fn corner(t: &mut Trial) {
    println!("== over the corner");
    t.hand.home();
    let unseen = screens().into_iter().find(|(name, _)| name.ends_with("primary false"));
    let two = documents().into_iter().find(|w| w.title.starts_with("Two"));
    let (Some((_, unseen)), Some(two)) = (unseen, two) else {
        found("over the corner", json!("no window or no unseen screen"));
        return;
    };
    let _ = capture::activate_window(&two);
    pause(900);
    let Some(before) = frame(&two) else { return };
    let s = t.hand.screen;
    let over = |r: WindowRect| r.x + r.width / 2. >= unseen.x && r.y + r.height / 2. >= unseen.y;
    // The first steps of a hand can be lost on this machine.
    for _ in 0..3 {
        let Some(now) = frame(&two).filter(|r| !over(*r)) else {
            break;
        };
        t.hand.at = Hand::here();
        t.hand.go(CGEventType::MouseMoved, Point::new(now.x + 90., now.y + 14.));
        pause(150);
        t.hand.mouse(CGEventType::LeftMouseDown, 0., 0.);
        pause(90);
        t.hand.go(
            CGEventType::LeftMouseDragged,
            Point::new(s.x + s.w - 60., s.y + s.h - 40.),
        );
        pause(300);
        t.hand.mouse(CGEventType::LeftMouseUp, 0., 0.);
        pause(500);
    }
    let pushed = frame(&two);
    let began = Instant::now();
    pause(4500);
    let later = frame(&two);
    picture("corner");
    found(
        "a window pushed over the corner stays",
        json!({
            "right": pushed.is_some_and(over) && pushed == later && t.seen.arrived(began).is_none(),
            "before": four(before), "pushed": pushed.map(four), "after_4500_ms": later.map(four),
            "its_middle_is_on_the_unseen_screen": pushed.map(over), "sent": t.seen.arrived(began).is_some(),
        }),
    );
    println!("   put back: {}", capture::restore_window(&two, before));
    pause(700);
}

/// The person uses the pictures: types, opens menus and sheets, minimizes, opens and closes windows.
async fn act(t: &mut Trial, given: &[Given]) {
    let Some(one) = given.iter().find(|g| g.window.title.starts_with("One")) else {
        return;
    };
    println!("== act");
    t.front(&one.id);
    let size = t.size(&one.id);
    let began = Instant::now();
    t.click(&one.id, size.width * 0.5, size.height * 0.6);
    t.keys(None, &[0x0B, 0x08, 0x0F, 0x0F, 0x12]);
    let typed = wait(3000, || text(&one.window, "One").contains("hello").then(Instant::now));
    pause(500);
    t.seen.keep("typed", &one.id);
    found(
        "a click and five letters reach the window",
        json!({"right": typed.is_some(), "ms": typed.map(|at| since(began, at)), "place": frame(&one.window).map(four)}),
    );

    println!("== context menu");
    let before = text(&one.window, "One");
    t.over(&one.id, size.width * 0.35, size.height * 0.3);
    pause(200);
    t.press(MouseButton::Right, true);
    t.press(MouseButton::Right, false);
    let menu = wait(6000, || over_it(&one.window).first().copied());
    pause(600);
    t.show("menu", &one.id);
    let entry = menu.and_then(|m| {
        let r = [m.x, m.y, m.width, m.height].map(|v| v.to_string());
        rect_of(&look(&["under", &r[0], &r[1], &r[2], &r[3], "Cut"]))
    });
    if let Some(entry) = entry {
        t.click_on(one, entry);
    }
    let cut = wait(2500, || (text(&one.window, "One") != before).then_some(()));
    let closed = over_it(&one.window).is_empty();
    found(
        "an entry of the context menu is chosen in the picture",
        json!({
            "right": cut.is_some() && closed, "menu": menu.map(four), "entry": entry.map(four), "text_changed": cut.is_some(),
            "menu_closed": closed, "window": frame(&one.window).map(four),
        }),
    );
    if !closed {
        t.keys(None, &[0x29]);
        pause(400);
        println!("   closed by Escape: {}", over_it(&one.window).is_empty());
    }

    println!("== new window");
    let command = WINDOWS_KEY;
    let (began, mut opened) = (Instant::now(), None);
    t.keys(Some(command), &[0x11]);
    let more = wait(20_000, || {
        if opened.is_none() {
            let new = |w: &WindowInfo| w.pid == one.window.pid && w.title == "Untitled";
            let there = capture::windows().is_ok_and(|all| all.iter().any(new));
            opened = there.then(Instant::now);
        }
        t.seen.arrived(began)
    });
    let first = more
        .as_ref()
        .and_then(|(_, s)| wait(8000, || t.seen.first_frame(began, &s.id)));
    let same = more
        .as_ref()
        .is_some_and(|(_, s)| independent_group(&s.id) == independent_group(&one.id));
    found(
        "a new window of the same program follows",
        json!({
            "right": first.is_some() && same, "on_the_mac_ms": opened.map(|at| since(began, at)),
            "arrived_ms": more.as_ref().map(|(at, _)| since(began, *at)),
            "first_picture_ms": first.map(|at| since(began, at)), "same_connection": same, "seen": t.seen.steps(began),
        }),
    );
    if let Some((_, s)) = more {
        let new = Given {
            window: s.source_window.clone(),
            id: s.id.clone(),
            before: s.geometry.rect,
        };
        // The numbers of the window on the Mac: what arrives is meant for the other side.
        let all = capture::windows().unwrap_or_default();
        println!(
            "   it is {:?} among {:?}",
            new.window,
            all.iter().map(|w| (w.id, w.pid, &w.title)).collect::<Vec<_>>()
        );
        sheet(t, &new, command);
    }
    dialog(t, one, command);

    println!("== minimize");
    t.front(&one.id);
    // Command+M twice. Command+H takes away all windows of the program.
    for (round, usage) in [(1, 0x10), (2, 0x10), (3, 0x0B)] {
        let size = t.size(&one.id);
        t.over(&one.id, size.width * 0.5, size.height * 0.5);
        let away = || {
            let said = state(&one.window, "One");
            ["minimized", "hidden"]
                .iter()
                .any(|name| said[*name].as_bool() == Some(true))
        };
        let began = Instant::now();
        t.keys(Some(command), &[usage]);
        let told = wait(4000, || t.view(&one.id).filter(|s| s.minimized).map(|_| Instant::now()));
        let real = away();
        pause(600);
        // The windows over there that go out of sight with it.
        let mut hidden = viewers(&t.a.node);
        hidden.retain(|s| s.minimized);
        found(
            "minimized on the Mac out of the picture",
            json!({
                "right": told.is_some() && real, "round": round, "told_ms": told.map(|at| since(began, at)), "away": real,
                "said": state(&one.window, "One"), "gone_there": hidden.iter().map(|s| &s.source_window.title).collect::<Vec<_>>(),
                "seen": t.seen.steps(began),
            }),
        );
        if told.is_none() {
            t.show(&format!("minimize-{round}"), &one.id);
        }
        t.wish(|wishes| {
            wishes.hidden.insert(one.id.clone());
            wishes.hidden.extend(hidden.iter().map(|s| s.id.clone()));
        });
        pause(2500);
        let still = away();
        let began = Instant::now();
        t.wish(|wishes| {
            wishes.hidden.remove(&one.id);
        });
        let back = wait(5000, || (!away()).then(Instant::now));
        let first = wait(5000, || t.seen.first_frame(began, &one.id));
        let over = wait(3000, || t.view(&one.id).filter(|s| !s.minimized));
        pause(800);
        found(
            "back from the taskbar",
            json!({
                "right": still && back.is_some() && first.is_some() && over.is_some(), "round": round,
                "stayed_away": still, "restored_ms": back.map(|at| since(began, at)),
                "first_picture_ms": first.map(|at| since(began, at)), "place": frame(&one.window).map(four),
                "seen": t.seen.steps(began),
            }),
        );
        let began = Instant::now();
        t.wish(|wishes| wishes.hidden.clear());
        let all = wait(6000, || {
            let sessions = viewers(&t.a.node);
            sessions
                .iter()
                .all(|s| !s.minimized)
                .then(|| (sessions.len(), Instant::now()))
        });
        pause(500);
        found(
            "the others are back as well",
            json!({
                "right": all.is_some(), "ms": all.map(|(_, at)| since(began, at)), "windows": all.map(|(count, _)| count),
                "pictures": t.seen.pictures(began),
            }),
        );
    }

    println!("== title bar");
    // The title bar inside the picture moves the real window away from its corner.
    let corner = frame(&one.window);
    let size = t.size(&one.id);
    t.over(&one.id, size.width * 0.5, 14.);
    pause(200);
    t.press(MouseButton::Left, true);
    t.over(&one.id, size.width * 0.5 - 60., 14.);
    pause(200);
    let away = frame(&one.window);
    t.press(MouseButton::Left, false);
    let back = wait(5000, || frame(&one.window).filter(|now| Some(*now) == corner));
    found(
        "a window moved inside its picture returns to its corner",
        json!({"right": back.is_some() && away != corner, "corner": corner.map(four), "away": away.map(four), "now": frame(&one.window).map(four)}),
    );

    println!("== another size");
    let (id, smaller) = (
        one.id.clone(),
        ViewerSize {
            width: 500,
            height: 380,
            scale: 1.,
            refresh_hz: 60,
        },
    );
    let began = Instant::now();
    let asked = api(&t.a.node, move |node| node.window_share_viewer_size(id, smaller)).await;
    let sized = wait(5000, || {
        t.view(&one.id).filter(|s| (s.geometry.rect.width - 500.).abs() < 2.)
    });
    pause(1200);
    found(
        "the window takes another size",
        json!({
            "right": sized.is_some(), "asked": format!("{asked:?}"), "pictures": t.seen.pictures(began),
            "places": given.iter().map(|g| frame(&g.window).map(four)).collect::<Vec<_>>(), "seen": t.seen.steps(began),
        }),
    );
    t.still_moving("after another size", given);

    println!("== full screen");
    // Control+Command+F in the picture, and what the green button does. It has a Space of its own, so
    // the window comes out of it again.
    let pid = one.window.pid.to_string();
    println!("   its entry: {}", look(&["entry", &pid, "-", "Enter Full Screen"]));
    let unseen = screens().into_iter().find(|(name, _)| name.ends_with("primary false"));
    for way in ["by keys", "by its button"] {
        let Some((_, unseen)) = unseen.clone() else { break };
        t.front(&one.id);
        let size = t.size(&one.id);
        t.click(&one.id, size.width * 0.5, size.height * 0.6);
        let before = frame(&one.window);
        let observer = watch(one.window.pid, 14_000);
        pause(500);
        let began = Instant::now();
        let asked = if way == "by keys" {
            key(&t.a.input, KeyCode::LEFT_CTRL, true);
            pause(40);
            t.keys(Some(command), &[0x09]);
            key(&t.a.input, KeyCode::LEFT_CTRL, false);
            Value::Null
        } else {
            look(&["full", &pid, "One"])
        };
        pause(8000);
        let words = text(&one.window, "One");
        let size = t.size(&one.id);
        t.click(&one.id, size.width * 0.5, size.height * 0.6);
        t.keys(None, &[0x1D]);
        let typed = wait(4000, || (text(&one.window, "One") != words).then_some(()));
        t.show(&format!("full-{}", way.replace(' ', "-")), &one.id);
        let (watched, entered, left) = watched(observer, unseen);
        let now = frame(&one.window);
        found(
            &format!("a window comes out of its full screen, {way}"),
            json!({
                "right": entered.is_some() && left.is_some() && typed.is_some() && now == before, "asked": asked,
                "entered": entered, "left": left, "typed": typed.is_some(), "before": before.map(four), "after": now.map(four),
                "watched": watched, "now": state(&one.window, "One"), "seen": t.seen.steps(began),
            }),
        );
        t.still_moving(&format!("after the full screen {way}"), given);
    }
    film(t, given, "Google Chrome").await;
    stranger(t, "a window of another program");

    println!("== page");
    let Some(page) = given.iter().find(|g| g.window.title.contains("moving")) else {
        return;
    };
    t.front(&page.id);
    let size = t.size(&page.id);
    t.over(&page.id, size.width * 0.3, size.height * 0.3);
    pause(200);
    t.press(MouseButton::Right, true);
    t.press(MouseButton::Right, false);
    let menu = wait(6000, || Some(over_it(&page.window)).filter(|all| !all.is_empty())).unwrap_or_default();
    pause(600);
    t.show("page-menu", &page.id);
    t.still_moving("with a menu over the page", given);
    t.keys(None, &[0x29]);
    pause(400);
    found(
        "the menu of the page",
        json!({"right": !menu.is_empty() && over_it(&page.window).is_empty(), "menu": menu.iter().map(|m| four(*m)).collect::<Vec<_>>()}),
    );
    t.wish(|wishes| wishes.front = None);
    film(t, given, "Safari").await;
}

/// The Mac's own hand clicks in the page on the Mac's own screen: what the browser does without us.
fn film_at_home(t: &mut Trial, w: &WindowInfo) {
    let _ = capture::activate_window(w);
    t.hand.home();
    pause(700);
    let Some(r) = frame(w) else { return };
    t.hand.at = Hand::here();
    t.hand.go(
        CGEventType::MouseMoved,
        Point::new(r.x + r.width * 0.5, r.y + r.height * 0.6),
    );
    pause(200);
    t.hand.mouse(CGEventType::LeftMouseDown, 0., 0.);
    pause(60);
    t.hand.mouse(CGEventType::LeftMouseUp, 0., 0.);
    pause(5000);
    picture("film-at-home");
    let pid = w.pid.to_string();
    let during = look(&["title", &pid, "film"]);
    for pressed in [true, false] {
        let source = CGEventSource::new(CGEventSourceStateID::HIDSystemState);
        let event = CGEvent::new_keyboard_event(source.as_deref(), 0x35, pressed).unwrap();
        CGEvent::set_flags(Some(&event), CGEventFlags(0));
        CGEvent::post(CGEventTapLocation::HIDEventTap, Some(&event));
        pause(60);
    }
    pause(4000);
    found(
        "a film on the Mac itself, without us",
        json!({"browser": w.app_name, "page": during, "after_escape": look(&["title", &pid, "film"]), "place": frame(w).map(four)}),
    );
}

/// A click in the page of a browser that has been given shows a film in full screen. Safari has a
/// window of its own for it, which nobody has given.
async fn film(t: &mut Trial, given: &[Given], browser: &str) {
    println!("== a film in full screen, {browser}");
    let home = std::env::var("TRIAL_HOME").unwrap();
    let page = PathBuf::from(&home).join("documents/film.html");
    std::fs::write(&page, FILM).unwrap();
    let opens = if browser == "Safari" {
        format!("open -a Safari '{}'", page.display())
    } else {
        format!(
            "open -na '{browser}' --args '--user-data-dir={home}/chrome' '--app=file://{}'",
            page.display()
        )
    };
    let named = |w: &WindowInfo| w.app_name == browser && w.title.contains("film");
    let find = || capture::windows().unwrap_or_default().into_iter().find(|w| named(w));
    let began = Instant::now();
    if find().is_none() {
        println!("   {}", sh(&opens));
    }
    // A program that is shared already sends its new window by itself.
    let sent = |t: &Trial| viewers(&t.a.node).into_iter().find(|s| named(&s.source_window));
    let opened = wait(40_000, || (sent(t).is_some() || find().is_some()).then_some(()));
    pause(4000);
    let unseen = screens().into_iter().find(|(name, _)| name.ends_with("primary false"));
    let (Some(()), Some((_, unseen))) = (opened, unseen) else {
        picture("no-film");
        found(
            "a film in full screen",
            json!(format!("no page: {:?}", capture::windows())),
        );
        return;
    };
    let gone = sent(t);
    let opened_there = gone.is_some();
    let film = if let Some(s) = gone {
        println!("   it went over by itself, {:?}", s.geometry.rect);
        Given {
            window: s.source_window.clone(),
            id: s.id.clone(),
            before: s.geometry.rect,
        }
    } else {
        let Some(w) = find() else { return };
        film_at_home(t, &w);
        let Some(w) = find() else {
            println!("   it is no longer offered: {}", look(&["windows", &w.pid.to_string()]));
            return;
        };
        let Some(film) = t.give(&w) else { return };
        film
    };
    println!(
        "   the page is there {} ms after its program was asked",
        since(began, Instant::now())
    );
    for round in 1..=2 {
        t.front(&film.id);
        let size = t.size(&film.id);
        let before = frame(&film.window);
        let observer = watch(film.window.pid, 14_000);
        pause(500);
        let began = Instant::now();
        t.click(&film.id, size.width * 0.5, size.height * 0.6);
        pause(9000);
        let alive = t.view(&film.id).is_some();
        t.show(&format!("film-{}-{round}", &browser[..6]), &film.id);
        // The page counts the clicks and says when it was in full screen and when no longer.
        let says = look(&["title", &film.window.pid.to_string(), "film"]);
        let says = says.as_str().unwrap_or_default();
        let (watched, entered, left) = watched(observer, unseen);
        let after = frame(&film.window);
        found(
            "a film in full screen",
            json!({
                "right": says.contains(" full ") && says.contains(" back ") && alive && after == before, "browser": browser,
                "round": round, "page": says, "entered": entered, "left": left, "alive": alive, "watched": watched,
                "before": before.map(four), "after": after.map(four), "end": t.seen.end(&film.id), "seen": t.seen.steps(began),
            }),
        );
        t.still_moving("after the film", given);
    }
    if t.view(&film.id).is_some() && opened_there {
        // It had no place here before. It only has to come to the screen that is seen, as large as it was.
        let id = film.id.clone();
        let stopped = api(&t.a.node, move |node| node.window_share_stop(id)).await;
        let main = t.hand.screen;
        let home = wait(6000, || {
            frame(&film.window).filter(|now| {
                let middle = Point::new(now.x + now.width / 2., now.y + now.height / 2.);
                main.contains(middle) && (now.width, now.height) == (film.before.width, film.before.height)
            })
        });
        found(
            "the page with the film comes to the screen that is seen",
            json!({"right": home.is_some(), "closed": format!("{stopped:?}"), "now": frame(&film.window).map(four)}),
        );
    } else if t.view(&film.id).is_some() {
        t.close("the page with the film goes home", &film).await;
    }
    if browser == "Safari" {
        sh("killall Safari");
    } else {
        // The other page of this program stays.
        let pressed = look(&["press", &film.window.pid.to_string(), "film", "AXCloseButton"]);
        println!("   closed: {pressed}");
    }
    pause(800);
}

/// A program that nobody has shared opens a window on the unseen screen, as a browser does after a click on a link.
fn stranger(t: &Trial, name: &str) {
    println!("== {name}");
    println!("   {}", sh("open -a Calculator"));
    let opened = wait(15_000, || {
        let mut all = capture::windows().unwrap_or_default();
        all.retain(|w| w.app_name == "Calculator" && w.rect.height > 100.);
        all.pop()
    });
    let unseen = screens().into_iter().find(|(name, _)| name.ends_with("primary false"));
    let (Some(w), Some((_, unseen))) = (opened, unseen) else {
        found(name, json!("it did not open"));
        return;
    };
    pause(1000);
    let first = frame(&w);
    let began = Instant::now();
    let (x, y) = ((unseen.x + 120.).to_string(), (unseen.y + 90.).to_string());
    let moved = look(&["place", &w.pid.to_string(), &w.title, &x, &y]);
    let there = frame(&w);
    let seen = |r: &WindowRect| r.x + r.width / 2. < unseen.x || r.y + r.height / 2. < unseen.y;
    let back = wait(6000, || frame(&w).filter(seen).map(|r| (Instant::now(), r)));
    let sent = t.seen.arrived(began);
    picture("stranger");
    found(
        name,
        json!({
            "right": there.is_some_and(|r| !seen(&r)) && back.is_some() && sent.is_none(), "window": w.title,
            "first": first.map(four), "moved": moved, "there": there.map(four),
            "back_ms": back.map(|(at, _)| since(began, at)), "now": back.map(|(_, r)| four(r)), "sent": sent.is_some(),
        }),
    );
    sh("killall Calculator");
    pause(500);
}

/// A file dialog stands in the middle of the unseen screen. It goes over as a window of its own.
fn dialog(t: &Trial, one: &Given, command: KeyCode) {
    println!("== file dialog");
    let pid = one.window.pid.to_string();
    t.front(&one.id);
    let size = t.size(&one.id);
    t.click(&one.id, size.width * 0.5, size.height * 0.6);
    let began = Instant::now();
    t.keys(Some(command), &[0x12]);
    let over = wait(8000, || t.seen.arrived(began));
    let first = over
        .as_ref()
        .and_then(|(_, s)| wait(8000, || t.seen.first_frame(began, &s.id)));
    pause(600);
    println!("   windows: {}", look(&["windows", &pid]));
    let Some((at, s)) = over else {
        picture("open");
        found("a file dialog goes over", json!({"right": false}));
        t.keys(None, &[0x29]);
        return;
    };
    let asks = Given {
        window: s.source_window.clone(),
        id: s.id.clone(),
        before: s.geometry.rect,
    };
    t.show("open", &asks.id);
    t.front(&asks.id);
    let cancel = wait(4000, || rect_of(&look(&["find", &pid, "Open", "AXButton", "Cancel"])));
    if cancel.is_none() {
        println!("   the dialog has {}", look(&["tree", &pid]));
    }
    let clicked = Instant::now();
    if let Some(cancel) = cancel {
        t.click_on(&asks, cancel);
    }
    let gone = t.gone(clicked, &asks.id);
    found(
        "a file dialog goes over",
        json!({
            "right": first.is_some() && gone.is_some() && t.seen.quietly(&asks.id), "title": asks.window.title,
            "arrived_ms": since(began, at), "end": t.seen.end(&asks.id),
            "first_picture_ms": first.map(|at| since(began, at)), "place": four(asks.before),
            "cancel": cancel.map(four), "gone_ms": gone,
        }),
    );
    if gone.is_none() {
        t.show("still-open", &asks.id);
        t.keys(None, &[0x29]);
    }
    pause(500);
}

/// A window without a file: it asks for a name, closes by its red button, and asks before it goes.
fn sheet(t: &Trial, new: &Given, command: KeyCode) {
    let pid = new.window.pid.to_string();
    let find = |title: &str, role: &str, name: &str| rect_of(&look(&["find", &pid, title, role, name]));
    t.front(&new.id);
    let size = t.size(&new.id);
    t.click(&new.id, size.width * 0.5, size.height * 0.5);
    t.keys(None, &[0x11, 0x08, 0x1A]);
    t.keys(Some(command), &[0x16]);
    let sheet = wait(4000, || find("Untitled", "AXSheet", ""));
    pause(900);
    t.show("save", &new.id);
    t.keys(None, &[0x04, 0x05, 0x06]);
    pause(300);
    t.keys(None, &[0x28]);
    let saved = wait(5000, || {
        let file = sh("ls ~/Documents ~/Desktop 2>/dev/null | grep -i '^abc'");
        (!file.is_empty()).then_some(file)
    });
    found(
        "a sheet takes a name and Return",
        json!({"right": sheet.is_some() && saved.is_some(), "sheet": sheet.map(four), "saved": saved}),
    );
    if saved.is_none() {
        t.show("not-saved", &new.id);
        t.keys(None, &[0x29]);
    }
    pause(700);
    // The system's own mark covers the three buttons of a shared window.
    let began = Instant::now();
    t.keys(Some(command), &[0x1A]);
    let gone = t.gone(began, &new.id);
    found(
        "Command+W closes it",
        json!({"right": gone.is_some() && t.seen.quietly(&new.id), "gone_ms": gone, "end": t.seen.end(&new.id)}),
    );
    if gone.is_none() {
        t.show("not-closed", &new.id);
    }

    // One more, which asks before it goes.
    let Some(one) = viewers(&t.a.node)
        .into_iter()
        .find(|s| s.source_window.title.starts_with("One"))
    else {
        return;
    };
    t.front(&one.id);
    let size = t.size(&one.id);
    t.click(&one.id, size.width * 0.5, size.height * 0.6);
    let began = Instant::now();
    t.keys(Some(command), &[0x11]);
    let Some((_, s)) = wait(5000, || t.seen.arrived(began)) else {
        found(
            "a window that asks before it goes",
            json!({"right": false, "why": "it did not follow"}),
        );
        return;
    };
    let asks = Given {
        window: s.source_window.clone(),
        id: s.id.clone(),
        before: s.geometry.rect,
    };
    wait(8000, || t.seen.first_frame(began, &s.id));
    t.front(&s.id);
    let size = t.size(&s.id);
    t.click(&s.id, size.width * 0.5, size.height * 0.5);
    t.keys(None, &[0x1B, 0x1C]);
    t.keys(Some(command), &[0x1A]);
    let sheet = wait(4000, || find("Untitled", "AXSheet", ""));
    pause(900);
    t.show("question", &s.id);
    let button = ["Delete", "Don’t Save", "Don't Save"]
        .iter()
        .find_map(|name| find("Untitled", "AXButton", name));
    let began = Instant::now();
    if let Some(button) = button {
        t.click_on(&asks, button);
    }
    let (mut gone, mut said) = (None, Vec::new());
    while gone.is_none() && began.elapsed() < Duration::from_secs(25) {
        gone = t.gone_within(began, &s.id, 700);
        let asked = Instant::now();
        let absence = capture::absence(&s.source_window);
        said.push(format!(
            "{} ms: {absence:?}, answered in {} ms, in a list {}",
            since(began, asked),
            since(asked, Instant::now()),
            now(&s.source_window).is_some()
        ));
    }
    if gone.is_none() {
        picture("question-stays");
    }
    found(
        "a window that asks before it goes",
        json!({
            "right": gone.is_some() && t.seen.quietly(&s.id), "gone_ms": gone, "sheet": sheet.map(four),
            "button": button.map(four), "end": t.seen.end(&s.id), "said": said,
        }),
    );
}

/// The user's own setting: the windows of one application at a time lie on a screen, the others
/// wait at its side.
/// The program on the Mac hangs for some seconds, as on a computer that is very busy. Nobody has ended the sharing.
async fn busy(t: &mut Trial) {
    println!("== the program hangs");
    let Some(host) = unseen(t) else {
        return;
    };
    let mut given: Vec<Given> = Vec::new();
    for seconds in [1.5, 3., 5., 8.] {
        if given.is_empty() {
            t.over_there();
            for w in documents().iter().filter(|w| !w.title.starts_with("Two")) {
                given.extend(t.give(w));
            }
            t.still_moving("before the program hangs", &given);
        }
        let asked = sh(&format!(
            "echo {seconds} > /tmp/trial-hangs.txt; pkill -USR2 -f 'meldow-agent-ap[p]'; echo sent $?"
        ));
        println!("   {}", asked.trim());
        pause((seconds * 1000.) as u64 + 4000);
        let there = given.iter().all(|g| t.view(&g.id).is_some());
        let ends: Vec<_> = given
            .iter()
            .map(|g| json!({"window": g.window.title, "end": t.seen.end(&g.id)}))
            .collect();
        found(
            "the windows stay while the program hangs",
            json!({"right": there, "seconds": seconds, "windows": ends}),
        );
        if !there {
            pause(3000);
            for g in &given {
                if t.view(&g.id).is_some() {
                    t.close("what is left goes home", g).await;
                }
            }
            given.clear();
            continue;
        }
        t.still_moving("after the program has hung", &given);
        if let Some(one) = given.iter().find(|g| g.window.title.starts_with("One")) {
            t.front(&one.id);
            let size = t.size(&one.id);
            t.click(&one.id, size.width * 0.5, size.height * 0.6);
            let before = text(&one.window, "One");
            t.keys(None, &[0x1C]);
            let typed = wait(3000, || (text(&one.window, "One") != before).then_some(()));
            found(
                "a letter after the program has hung",
                json!({"right": typed.is_some(), "seconds": seconds}),
            );
        }
    }
    for g in &given {
        t.close("home after the program has hung", g).await;
    }
    put_away(&host);
    pause(1500);
    t.whole_screen();
    t.spread();
    t.hand.home();
}

async fn manager(t: &mut Trial) {
    println!("== Stage Manager");
    println!(
        "{}",
        sh("defaults write com.apple.WindowManager GloballyEnabled -bool true; killall WindowManager; sleep 4")
    );
    t.whole_screen();
    t.spread();
    picture("manager-start");
    let Some(host) = unseen(t) else {
        return;
    };
    // What has moved with the screen is back by then.
    pause(1500);
    let mut given = Vec::new();
    for w in documents().iter().filter(|w| !w.title.starts_with("Two")) {
        given.extend(t.give(w));
    }
    t.over_there();
    for round in 0..2 {
        for g in &given {
            t.front(&g.id);
            let size = t.size(&g.id);
            t.click(&g.id, size.width * 0.5, size.height * 0.6);
            if g.window.title.starts_with("One") {
                let before = text(&g.window, "One");
                t.keys(None, &[0x1C]);
                let typed = wait(3000, || (text(&g.window, "One") != before).then_some(()));
                found(
                    "a letter with Stage Manager on",
                    json!({"right": typed.is_some(), "round": round}),
                );
            }
            t.still_moving(
                &format!("Stage Manager, {} in front", g.window.title.split(' ').next().unwrap()),
                &given,
            );
        }
    }
    picture("manager");
    for g in &given {
        t.seen.keep(
            &format!("manager-{}", g.window.title.split([' ', '.']).next().unwrap()),
            &g.id,
        );
    }
    for g in &given {
        t.close("home with Stage Manager on", g).await;
    }
    put_away(&host);
    pause(1500);
    t.whole_screen();
    t.spread();
    t.hand.home();
    let all = documents();
    let before: Vec<_> = all.iter().filter_map(|w| Some((w, frame(w)?))).collect();
    if let Some(one) = all.first() {
        let dragged = t.drag("manager-drag", one, Grip::Title(0.5), Gesture::KeyAtEdge, 2500);
        t.hand.home();
        if let Some(given) = &dragged {
            t.close("manager-drag goes home", given).await;
        }
        t.all_home("all stay at home with Stage Manager on", &before);
    }
    println!(
        "{}",
        sh("defaults write com.apple.WindowManager GloballyEnabled -bool false; killall WindowManager; sleep 3")
    );
}

async fn drags(t: &mut Trial) {
    pause(1500);
    t.whole_screen();
    t.spread();
    let all = documents();
    let (one, two) = (all[0].clone(), all[1].clone());
    t.hand.home();
    // Nothing of this may give a window away.
    for (name, grip, gesture) in [
        ("no-gesture", Grip::Title(0.7), Gesture::Nothing),
        ("text", Grip::Text, Gesture::KeyAtEdge),
        ("border", Grip::Border, Gesture::KeyAtEdge),
    ] {
        let given = t.drag(name, &one, grip, gesture, 0);
        found("nothing was given", json!({"by": name, "right": given.is_none()}));
        t.hand.home();
        t.spread();
    }
    let (home_one, home_two) = (frame(&one).unwrap(), frame(&two).unwrap());
    let first = t.drag("first", &one, Grip::Title(0.7), Gesture::KeyAtEdge, 4000);
    t.hand.home();
    let second = t.drag("second", &two, Grip::Title(0.3), Gesture::KeyHeld, 1500);
    t.hand.home();
    for (name, given) in [("first goes home", &first), ("second goes home", &second)] {
        if let Some(given) = given {
            t.close(name, given).await;
        }
    }
    // The unseen screen goes with the last window, and opens again for the next one.
    t.all_home("without the unseen screen", &[(&one, home_one), (&two, home_two)]);
    t.whole_screen();
    t.spread();
    let (home_one, home_two) = (frame(&one).unwrap(), frame(&two).unwrap());
    let quick = t.drag("quick", &one, Grip::Title(0.5), Gesture::Push, 0);
    t.hand.home();
    if let Some(given) = &quick {
        t.close("quick goes home", given).await;
    }
    t.all_home("after the quick one", &[(&one, home_one), (&two, home_two)]);
    t.whole_screen();
    t.spread();
    let afar = t.drag_from_afar("afar", &two, 1500);
    t.hand.home();
    if let Some(given) = &afar {
        t.close("afar goes home", given).await;
    }
    tiled(t, &one, &two).await;
    hanging(t).await;
    found(
        "what the Mac still gives",
        call("window_share_sessions", Value::Null).unwrap_or_else(Value::String),
    );
}

/// A window that the hand has let the system tile goes over and home. It stays at home when the next one goes.
async fn tiled(t: &mut Trial, one: &WindowInfo, two: &WindowInfo) {
    println!("== a window that the system has tiled");
    t.whole_screen();
    t.spread();
    let _ = capture::activate_window(two);
    pause(900);
    let Some(before) = frame(two) else { return };
    let s = t.hand.screen;
    t.hand.at = Hand::here();
    t.hand
        .go(CGEventType::MouseMoved, Point::new(before.x + 90., before.y + 14.));
    pause(150);
    t.hand.mouse(CGEventType::LeftMouseDown, 0., 0.);
    pause(90);
    t.hand.go(
        CGEventType::LeftMouseDragged,
        Point::new(s.x + s.w - 1., s.y + s.h - 1.),
    );
    pause(900);
    t.hand.mouse(CGEventType::LeftMouseUp, 0., 0.);
    pause(1500);
    let Some(tile) = frame(two) else { return };
    println!("   by the hand from {before:?} to {tile:?}");
    let there = t.drag("tiled", two, Grip::Title(0.3), Gesture::KeyHeld, 800);
    t.hand.home();
    if let Some(given) = &there {
        t.close("the tiled one goes home", given).await;
    }
    t.all_home("the tiled one stays at home without the unseen screen", &[(two, tile)]);
    for round in 1..=3 {
        pause(if round == 1 { 1500 } else { 300 });
        let next = t.drag("after-tiled", one, Grip::Title(0.5), Gesture::KeyAtEdge, 0);
        t.hand.home();
        let over: Vec<_> = viewers(&t.a.node).into_iter().map(|s| s.source_window.title).collect();
        let stands = frame(two);
        found(
            "no other window goes over with it",
            json!({
                "right": next.is_some() && over.len() == 1 && stands.is_some_and(|r| near(r, tile)), "round": round,
                "over": over, "the_other_one": stands.map(four),
            }),
        );
        if round == 2
            && let Some(next) = &next
        {
            another_monitor(t, next, two, tile).await;
        }
        for s in viewers(&t.a.node) {
            let given = Given {
                window: s.source_window.clone(),
                id: s.id.clone(),
                before: next.as_ref().map_or(before, |next| next.before),
            };
            t.close("it goes home", &given).await;
        }
    }
}

/// A window that hangs on another one goes over with it and comes home with it.
async fn hanging(t: &mut Trial) {
    println!("== a window that hangs on another one");
    t.whole_screen();
    sh(&format!("open '{}'", std::env::var("TRIAL_STAGE").unwrap()));
    let named = |title: &str| {
        let all = capture::windows().unwrap_or_default();
        all.into_iter().find(|w| w.app_name == "Stage" && w.title == title)
    };
    let Some(alpha) = wait(15_000, || named("Alpha")) else {
        found("a window that hangs on another one", json!("no window for it"));
        return;
    };
    pause(1500);
    let pid = alpha.pid.to_string();
    look(&["place", &pid, "Alpha", "300", "200"]);
    pause(500);
    let _ = capture::activate_window(&alpha);
    pause(700);
    let button = look(&["find", &pid, "Alpha", "AXButton", "Child"]);
    if let Some(r) = rect_of(&button) {
        t.hand.at = Hand::here();
        t.hand.go(
            CGEventType::MouseMoved,
            Point::new(r.x + r.width / 2., r.y + r.height / 2.),
        );
        pause(150);
        t.hand.mouse(CGEventType::LeftMouseDown, 0., 0.);
        pause(60);
        t.hand.mouse(CGEventType::LeftMouseUp, 0., 0.);
    }
    let child = wait(5000, || named("Child"));
    let (Some(child), Some(home)) = (child, frame(&alpha)) else {
        found(
            "a window that hangs on another one",
            json!({"right": false, "why": "no child", "button": button}),
        );
        return;
    };
    let at = frame(&child).unwrap_or(child.rect);
    println!("   Alpha at {home:?}, Child at {at:?}");
    let given = t.drag("with-a-child", &alpha, Grip::Title(0.5), Gesture::KeyAtEdge, 1500);
    pause(2500);
    let s = t.hand.screen;
    let now = frame(&child);
    let over: Vec<_> = viewers(&t.a.node).into_iter().map(|s| s.source_window.title).collect();
    found(
        "what hangs on it has gone along",
        json!({
            "right": now.is_some_and(|r| r.x >= s.x + s.w || r.y >= s.y + s.h), "child": now.map(four),
            "alpha": frame(&alpha).map(four), "over": over,
        }),
    );
    t.hand.home();
    if let Some(given) = &given {
        t.close("the one with a child goes home", given).await;
    }
    t.all_home("both are at home", &[(&alpha, home), (&child, at)]);
    picture("child-at-home");
    println!(
        "   over there {:?}",
        viewers(&t.a.node)
            .into_iter()
            .map(|s| s.source_window.title)
            .collect::<Vec<_>>()
    );
    sh("pkill -x Stage");
}

/// The person takes the only window over there to a monitor with twice the density. The unseen screen takes its mode.
async fn another_monitor(t: &Trial, given: &Given, two: &WindowInfo, tile: WindowRect) {
    let (id, size) = (
        given.id.clone(),
        ViewerSize {
            width: 1280,
            height: 920,
            scale: 2.,
            refresh_hz: 60,
        },
    );
    let began = Instant::now();
    let asked = api(&t.a.node, move |node| node.window_share_viewer_size(id, size)).await;
    let dense = || {
        let mut all = screens().into_iter();
        all.find(|(name, r)| name.ends_with("primary false") && r.w < 1000.)
    };
    let took = wait(6000, || dense().map(|(name, _)| (Instant::now(), name)));
    pause(1800);
    let stands = frame(two);
    found(
        "the unseen screen takes the mode of another monitor",
        json!({
            "right": took.is_some() && t.view(&given.id).is_some() && stands.is_some_and(|r| near(r, tile)),
            "asked": format!("{asked:?}"), "ms": took.as_ref().map(|(at, _)| since(began, *at)), "screen": took.map(|(_, name)| name),
            "the_other_one": stands.map(four), "the_window": frame(&given.window).map(four), "pictures": t.seen.pictures(began),
        }),
    );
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
        displays: vec![display(name)],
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

/// A page that never stands still. Its title says whether the browser takes it for visible.
const MOVING: &str = r#"<!doctype html><title>moving</title><body style="margin:0;background:#fff">
<canvas id="c" width="640" height="400"></canvas><script>
const c = document.getElementById('c').getContext('2d'); let n = 0;
function draw() { n++; c.fillStyle = '#fff'; c.fillRect(0, 0, 640, 400); c.fillStyle = '#08f';
  c.fillRect((n * 7) % 640, 60, 60, 200); requestAnimationFrame(draw); }
draw(); setInterval(() => { document.title = `moving ${document.visibilityState}`; }, 1000);
</script>"#;

const FILM: &str = r#"<!doctype html><title>film 0</title><body style="margin:0;background:#fff">
<div id="film" style="position:absolute;inset:0;background:linear-gradient(#063,#0c6);color:#fff;font:40px sans-serif">film</div><script>
let n = 0, at = 0; const film = document.getElementById('film');
const says = (word) => { document.title += ` ${word} ${Math.round(performance.now() - at)}`; };
document.addEventListener('fullscreenchange', () => says(document.fullscreenElement ? 'full' : 'back'));
document.addEventListener('fullscreenerror', () => says('refused'));
film.onclick = () => { at = performance.now(); document.title = `film ${++n}`; film.requestFullscreen().catch((e) => says(e.name)); };
</script>"#;

/// Two texts and the page.
fn open_documents() {
    let home = std::env::var("TRIAL_HOME").unwrap();
    let folder = PathBuf::from(&home).join("documents");
    std::fs::create_dir_all(&folder).unwrap();
    for name in ["One", "Two"] {
        std::fs::write(folder.join(format!("{name}.txt")), format!("{name} ").repeat(400)).unwrap();
    }
    sh(&format!(
        "open -a TextEdit '{0}/One.txt' '{0}/Two.txt'",
        folder.display()
    ));
    // Their first start can take this machine a minute. It must not fall into the trial.
    let film = folder.join("film.html");
    std::fs::write(&film, FILM).unwrap();
    for (name, opens) in [
        ("Calculator", "open -a Calculator".to_owned()),
        ("Safari", format!("open -a Safari '{}'", film.display())),
    ] {
        let began = Instant::now();
        sh(&opens);
        let there = wait(90_000, || {
            let all = capture::windows().unwrap_or_default();
            all.into_iter().find(|w| w.app_name == name && w.rect.height > 100.)
        });
        println!(
            "   {name} was there after {} ms: {}",
            since(began, Instant::now()),
            there.is_some()
        );
        pause(1500);
        if name == "Calculator" {
            sh("killall Calculator");
        }
    }
    let page = folder.join("moving.html");
    std::fs::write(&page, MOVING).unwrap();
    println!(
        "   {}",
        sh(&format!(
            "open -na 'Google Chrome' --args '--user-data-dir={home}/chrome' --no-first-run --no-default-browser-check \
         --use-mock-keychain '--app=file://{}'",
            page.display()
        ))
    );
    if wait(40_000, || (documents().len() >= 3).then_some(())).is_none() {
        picture("no-window");
        println!("   the Mac shows {:?}", capture::windows());
    }
    pause(2500);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "moves the windows of this Mac"]
async fn windows_of_a_mac_go_away() {
    let parts = std::env::var("TRIAL_PARTS").unwrap_or_default();
    std::thread::spawn(|| {
        let mut last = Instant::now();
        loop {
            pause(50);
            if last.elapsed() > Duration::from_millis(700) {
                println!("   this machine stood still for {} ms", last.elapsed().as_millis());
            }
            last = Instant::now();
        }
    });
    tell_screens("screens at the start");
    let a = stand_in("Computer of the test").await;
    let overview = call("overview", Value::Null).unwrap();
    println!("backend: {}", overview["this_device"]["app_version"]);
    let device: DeviceKey = serde_json::from_value(overview["this_device"]["id"].clone()).unwrap();
    let port = call("network_info", Value::Null).unwrap()["port"].as_u64().unwrap() as u16;
    let query = common::query_at(&a.node, device.0, ([127, 0, 0, 1], port).into()).await;
    let target = pairing::PairTarget::PreparedQuery {
        query_id: query.query_id,
        generation: query.generation,
    };
    let started = api(&a.node, move |node| {
        node.start_pairing("00000000-0000-4000-8000-00000000abcd".into(), target)
    });
    let pairing::PairReply::Value(pairing::Started::Started { pair_id }) = started.await.unwrap() else {
        panic!("the pairing did not start")
    };
    let mine = || {
        let sessions = a.node.pairings().unwrap().sessions;
        sessions.into_iter().find(|session| session.id == pair_id).unwrap()
    };
    wait_for("the request on the other side", 30., || {
        listed("requests", &pair_id).is_some()
    })
    .await;
    let request = listed("requests", &pair_id).unwrap();
    let before = mine().revision;
    let accept = json!({"pair_id": pair_id, "expected_revision": request["revision"]});
    call("accept_pairing", accept).unwrap();
    wait_for("the acceptance", 30., || mine().phase == 1 && mine().revision > before).await;
    let code = a.node.pairing_code(pair_id.clone()).unwrap().six_digits;
    wait_for("the code field", 30., || {
        listed("sessions", &pair_id).is_some_and(|session| session["phase"] == 2)
    })
    .await;
    let session = listed("sessions", &pair_id).unwrap();
    let submit = json!({"pair_id": pair_id, "expected_revision": session["revision"], "attempt": 1, "code": code});
    call("submit_pairing_code", submit).unwrap();
    wait_for("the pairing", 60., || {
        let members = a.node.group().unwrap().members;
        members.iter().any(|member| !member.is_self && member.reachable)
    })
    .await;
    println!("paired");
    found("permissions", call("permissions", Value::Null).unwrap());
    let peer = a.node.id().to_hex();
    wait_for("a computer that can take windows", 30., || {
        call("independent_peers", Value::Null).is_ok_and(|peers| peers.to_string().contains(&peer))
    })
    .await;
    let layout = call("layout", Value::Null).unwrap();
    let screens_of = |own: bool| {
        let all = layout["geometry"]["screens"].as_array().unwrap().clone();
        let own_id = device.0.to_hex();
        let of = all
            .into_iter()
            .filter(move |s| (s["key"]["device"] == own_id.as_str()) == own);
        of.map(|s| {
            let number = |a: &str, b: &str| s[a][b].as_f64().unwrap();
            Rect::new(
                number("origin", "x"),
                number("origin", "y"),
                number("size", "w"),
                number("size", "h"),
            )
        })
        .collect::<Vec<_>>()
    };
    let (own, other) = (screens_of(true), screens_of(false));
    found("layout", json!(format!("own {own:?} other {other:?}")));
    let hand = Hand::new();
    let middle = other[0].y + other[0].h / 2.;
    let height = hand.screen.y + (middle - own[0].y) / own[0].h * hand.screen.h;
    found("height of the other computer", json!(height));

    let seen = Arc::new(Seen::default());
    let wishes = Arc::new(Mutex::new(Wishes::default()));
    let record = Arc::clone(&seen);
    a.node.subscribe(Arc::new(move |event| {
        if let ApiEvent::WindowShare { session } = event
            && session.direction == WindowDirection::Viewer
        {
            record.sessions.lock().unwrap().push((Instant::now(), session.clone()));
        }
    }));
    let viewer = tokio::spawn(play(a.node.clone(), Arc::clone(&seen), Arc::clone(&wishes)));
    let mut t = Trial {
        a,
        seen,
        wishes,
        peer: peer.clone(),
        own: device.0.to_hex(),
        hand,
        height,
    };
    open_documents();
    t.spread();
    println!("windows: {:?}", documents());
    picture("start");
    if parts.contains("picker") {
        pick(&mut t).await;
    }
    if parts.contains("drag") {
        drags(&mut t).await;
    }
    if parts.contains("busy") {
        busy(&mut t).await;
    }
    if parts.contains("manager") {
        manager(&mut t).await;
    }
    picture("end");
    tell_screens("screens at the end");
    viewer.abort();
    t.a.node.shutdown().await;
}
