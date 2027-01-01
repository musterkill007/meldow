//! Throwaway: windows of this PC go to a Mac that this test plays. The real backend runs beside it
//! with the mouse, the screens and the windows of the PC.
use super::*;
use crate::api::{ApiEvent, DeviceKey, pairing};
use base64::Engine as _;
use oink_foundation::input::MouseButton;
use oink_foundation::window_share::{
    ViewerSize, WindowDirection, WindowGeometry, WindowInfo, WindowRect, WindowSession, WindowState, WindowSurface,
    independent_group, independent_slot,
};
use oink_video::capture;
use oink_video::receiver::{ReceivedFrame, Receiver, WindowReceiver, WindowTrack};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Mutex;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBD_EVENT_FLAGS, KEYBDINPUT,
    KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, MOUSE_EVENT_FLAGS, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP,
    MOUSEEVENTF_MOVE, MOUSEEVENTF_WHEEL, MOUSEINPUT, SendInput, VIRTUAL_KEY,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, FindWindowExW, FindWindowW, GA_ROOT, GUITHREADINFO, GetAncestor, GetClassNameW, GetClipCursor,
    GetCursorPos, GetDlgItem, GetForegroundWindow, GetGUIThreadInfo, GetLastActivePopup, GetMessageW, GetWindowRect,
    HC_ACTION, IsIconic, IsWindowVisible, MSG, MSLLHOOKSTRUCT, PostMessageW, PostThreadMessageW,
    SPI_GETDRAGFULLWINDOWS, SPI_SETDRAGFULLWINDOWS, SPI_SETMOUSE, SPI_SETMOUSESPEED, SPIF_SENDCHANGE, SW_MAXIMIZE,
    SW_RESTORE, SWP_NOACTIVATE, SWP_NOSIZE, SWP_NOZORDER, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SetForegroundWindow,
    SetWindowPos, SetWindowsHookExW, ShowWindow, SystemParametersInfoW, UnhookWindowsHookEx, WH_MOUSE_LL, WM_COMMAND,
    WM_MOUSEMOVE, WM_QUIT, WindowFromPoint,
};
use windows::core::w;

const LEFT_CONTROL: u16 = 0xA2;
const RIGHT_CONTROL: u16 = 0xA3;

fn found(what: &str, found: Value) {
    println!("{}", json!({"what": what, "found": found}));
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

/// All screens of the PC in one picture. The program that started this one takes it.
fn picture(name: &str) {
    let out = PathBuf::from(std::env::var_os("TRIAL_OUT").unwrap());
    std::fs::write(out.join(format!("{name}.request")), "").unwrap();
    wait(15_000, || out.join(format!("{name}.done")).exists().then_some(()));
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

/// The windows this test has opened, by title.
fn documents() -> Vec<WindowInfo> {
    let mut windows = capture::windows().unwrap_or_default();
    windows.retain(|w| ["One", "Two", "Moving page"].iter().any(|name| w.title.contains(name)));
    windows.sort_by(|a, b| a.title.trim_start_matches('*').cmp(b.title.trim_start_matches('*')));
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

fn handle(w: &WindowInfo) -> HWND {
    HWND(w.id as usize as *mut core::ffi::c_void)
}

fn minimized(w: &WindowInfo) -> bool {
    // SAFETY: the call only reads, also when the window is gone.
    unsafe { IsIconic(handle(w)).as_bool() }
}

fn in_front(w: &WindowInfo) -> bool {
    // SAFETY: the call only reads.
    unsafe { GetForegroundWindow() == handle(w) }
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

/// Where the system lets the pointer go, and what the window in front does (2: it is being moved).
fn limit() -> Value {
    let mut clip = RECT::default();
    let mut front = GUITHREADINFO {
        cbSize: size_of::<GUITHREADINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: the system fills in both initialized buffers.
    let (clipped, told) = unsafe { (GetClipCursor(&mut clip), GetGUIThreadInfo(0, &mut front)) };
    json!({"clip": [clip.left, clip.top, clip.right, clip.bottom], "front": front.flags.0,
        "read": [clipped.is_ok(), told.is_ok()], "pointer": format!("{:?}", Hand::here())})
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
    /// Where the Mac shows the whole screen of the PC, and whether that fills the monitor there.
    desktop: Option<WindowRect>,
    covers: bool,
    revision: u64,
}

fn viewers(node: &Node) -> Vec<WindowSession> {
    let mut sessions = node.window_share_sessions().unwrap_or_default();
    sessions.retain(|s| s.direction == WindowDirection::Viewer && !s.display);
    sessions
}

/// Where the Mac shows a window: all at the same place. Only the one in front takes input.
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

fn send(input: INPUT) {
    // SAFETY: one input of the size that is passed along.
    let sent = unsafe { SendInput(&[input], size_of::<INPUT>() as i32) };
    if sent != 1 {
        println!("   an input was refused");
    }
}

fn strike(flags: MOUSE_EVENT_FLAGS, dx: i32, dy: i32, wheel: i32) {
    let mi = MOUSEINPUT {
        dx,
        dy,
        mouseData: wheel as u32,
        dwFlags: flags,
        time: 0,
        dwExtraInfo: 0,
    };
    send(INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 { mi },
    });
}

fn mouse(flags: MOUSE_EVENT_FLAGS, dx: i32, dy: i32) {
    strike(flags, dx, dy, 0);
    pause(8);
}

/// The setting for a key that is held from the start names the right one.
fn control(gesture: Gesture, pressed: bool) {
    let right = gesture == Gesture::KeyHeld;
    let side = if right {
        KEYEVENTF_EXTENDEDKEY
    } else {
        KEYBD_EVENT_FLAGS(0)
    };
    let ki = KEYBDINPUT {
        wVk: VIRTUAL_KEY(if right { RIGHT_CONTROL } else { LEFT_CONTROL }),
        wScan: 0x1D,
        dwFlags: if pressed { side } else { side | KEYEVENTF_KEYUP },
        time: 0,
        dwExtraInfo: 0,
    };
    send(INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 { ki },
    });
    pause(8);
}

/// The mouse of the PC.
struct Hand {
    screen: Rect,
}

impl Hand {
    fn new() -> Self {
        let mut plain = [0i32; 3];
        // SAFETY: the array is as long as the system reads it, the speed travels in place of a pointer.
        unsafe {
            let none = SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0);
            let _ = SystemParametersInfoW(SPI_SETMOUSE, 0, Some(plain.as_mut_ptr().cast()), none);
            let _ = SystemParametersInfoW(SPI_SETMOUSESPEED, 0, Some(10usize as *mut core::ffi::c_void), none);
        }
        let screen = screens()
            .into_iter()
            .find(|(name, _)| name.ends_with("primary true"))
            .unwrap()
            .1;
        Self { screen }
    }

    fn here() -> Point {
        let mut at = POINT::default();
        // SAFETY: the system writes one point.
        unsafe { GetCursorPos(&mut at) }.unwrap();
        Point::new(at.x.into(), at.y.into())
    }

    fn go(&self, to: Point) {
        for _ in 0..500 {
            let at = Self::here();
            let (dx, dy) = (to.x - at.x, to.y - at.y);
            let far = dx.hypot(dy);
            if far < 1. {
                return;
            }
            let part = (14. / far).min(1.);
            mouse(MOUSEEVENTF_MOVE, (dx * part).round() as i32, (dy * part).round() as i32);
        }
        println!("   the pointer does not get to {to:?}, it is at {:?}", Self::here());
    }
}

fn down(key: u16) -> bool {
    // SAFETY: the call only reads.
    unsafe { GetAsyncKeyState(key.into()) < 0 }
}

struct Trial {
    a: Dev,
    seen: Arc<Seen>,
    wishes: Arc<Mutex<Wishes>>,
    peer: String,
    hand: Hand,
    /// A height of the PC's screen at which the other computer stands beside it.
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

    fn view(&self, id: &str) -> Option<WindowSession> {
        viewers(&self.a.node).into_iter().find(|s| s.id == id)
    }

    /// The Mac's own mouse at a point of the picture, counted in the window's points.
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

    fn button(&self, pressed: bool) {
        self.a.input.feed(&CapturedEvent {
            physical: true,
            event: InputEvent::Button {
                button: MouseButton::Left,
                pressed,
            },
            source: SourceKind::Mouse,
            time_us: 0,
            cursor: self.a.input.cursor_position().ok(),
        });
        pause(40);
    }

    fn click(&self, id: &str, x: f64, y: f64) {
        self.over(id, x, y);
        pause(120);
        self.button(true);
        self.button(false);
        pause(250);
    }

    /// Keys of the Mac's own keyboard, by their place on it.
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

    /// The other computer sends a window back. It has to be again where it was.
    async fn close(&mut self, name: &str, given: &Given) {
        let began = Instant::now();
        let session = given.id.clone();
        let stopped = api(&self.a.node, move |node| node.window_share_stop(session)).await;
        let near = |now: WindowRect| {
            let b = given.before;
            [now.x - b.x, now.y - b.y, now.width - b.width, now.height - b.height]
                .iter()
                .all(|d| d.abs() < 1.5)
        };
        let home = wait(6000, || frame(&given.window).filter(|now| near(*now)));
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
                "now": frame(w).map(four), "in_front": in_front(w), "seen": self.seen.steps(began),
                "pictures": self.seen.pictures(began),
            }),
        );
        id.map(|id| Given {
            window: w.clone(),
            id,
            before,
        })
    }
}

/// Offers windows as the picker does, without a drag, and uses them over there.
async fn pick(t: &mut Trial) {
    println!("== picker");
    let before = screens();
    let began = Instant::now();
    let host = call("independent_start", json!({"peer": t.peer}));
    found(
        "the unseen screen",
        json!({"right": host.is_ok(), "ms": since(began, Instant::now()), "host": host.clone().unwrap_or_else(Value::String)}),
    );
    tell_screens("screens with the unseen one");
    let Ok(host) = host else {
        return;
    };
    let mut given = Vec::new();
    for w in documents().iter().take(3) {
        given.extend(t.give(w));
    }
    let groups: HashSet<_> = given.iter().filter_map(|g| independent_group(&g.id)).collect();
    found(
        "connections",
        json!({"right": groups.len() == 2, "windows": given.len(), "connections": groups.len()}),
    );
    picture("picker");
    // All of them lie on each other over here. Each has to go on painting.
    let began = Instant::now();
    pause(3000);
    found("pictures within three seconds", t.seen.pictures(began));
    for g in &given {
        t.seen
            .keep(&format!("window-{}", g.window.title.split(' ').next().unwrap()), &g.id);
    }
    if std::env::var("TRIAL_PARTS").unwrap_or_default().contains("act") {
        act(t, &given).await;
    }
    for g in &given {
        if t.view(&g.id).is_some() {
            t.close("a window from the picker goes home", g).await;
        }
    }
    // Nothing is shared any more, but the unseen screen is still there.
    pause(1500);
    stranger(t, "a window that opens there while nothing is shared");
    corner(t);
    let stop = call("window_share_stop", json!({"session_id": host["id"]}));
    let same = wait(8000, || (screens() == before).then_some(()));
    found(
        "the picker is closed",
        json!({"right": same.is_some(), "stopped": format!("{stop:?}")}),
    );
    tell_screens("screens afterwards");
}

/// A window pushed far over the lower right corner, where the unseen screen hangs, is no new window
/// there and stays. One that opens there maximized reaches a few pixels over the same corner and still
/// goes back.
fn corner(t: &Trial) {
    println!("== over the corner");
    let all = screens();
    let screen = |end: &str| all.iter().find(|(name, _)| name.ends_with(end)).map(|(_, r)| *r);
    let (Some(main), Some(unseen)) = (screen("primary true"), screen("primary false")) else {
        found("over the corner", json!("no unseen screen"));
        return;
    };
    let over = |r: WindowRect| r.x + r.width / 2. >= unseen.x && r.y + r.height / 2. >= unseen.y;
    for w in documents().iter().filter(|w| !w.title.starts_with("Two")) {
        let Some(before) = frame(w) else { continue };
        let put = |x: f64, y: f64| {
            let how = SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE;
            // SAFETY: an ordinary request for a window of another process.
            unsafe { SetWindowPos(handle(w), None, x as i32, y as i32, 0, 0, how) }.is_ok()
        };
        let moved = put(main.x + main.w - 130., main.y + main.h - 40.);
        pause(500);
        let pushed = frame(w);
        let began = Instant::now();
        pause(4500);
        let later = frame(w);
        picture("corner");
        found(
            "a window pushed over the corner stays",
            json!({
                "right": moved && pushed.is_some_and(over) && pushed == later && t.seen.arrived(began).is_none(), "window": w.title,
                "before": four(before), "pushed": pushed.map(four), "after_4500_ms": later.map(four),
                "its_middle_is_on_the_unseen_screen": pushed.map(over),
            }),
        );
        println!("   put back: {}", capture::restore_window(w, before));
        pause(900);

        let moved = put(unseen.x + 120., unseen.y + 90.);
        // SAFETY: a request for a window of another process.
        let _ = unsafe { ShowWindow(handle(w), SW_MAXIMIZE) };
        let began = Instant::now();
        let mut borders = RECT::default();
        let large = wait(1500, || frame(w).filter(|r| r.width >= unseen.w - 40.));
        // SAFETY: the system writes one rectangle.
        let _ = unsafe { GetWindowRect(handle(w), &mut borders) };
        let back = wait(8000, || frame(w).filter(|r| !over(*r)).map(|r| (Instant::now(), r)));
        found(
            "a window that opens there maximized goes back",
            json!({
                "right": moved && large.is_some() && back.is_some() && t.seen.arrived(began).is_none(), "window": w.title,
                "unseen": [unseen.x, unseen.y, unseen.w, unseen.h], "frame": large.map(four),
                "with_borders": [borders.left, borders.top, borders.right - borders.left, borders.bottom - borders.top],
                "back_ms": back.map(|(at, _)| since(began, at)), "now": back.map(|(_, r)| four(r)),
            }),
        );
        println!("   put back: {}", capture::restore_window(w, before));
        pause(900);
    }
}

/// What a window waits for, and where that stands with its invisible borders.
fn question(w: &WindowInfo) -> Option<(HWND, WindowRect)> {
    let mut r = RECT::default();
    // SAFETY: the calls only read, the last one into a local.
    let popup = unsafe {
        let popup = GetLastActivePopup(handle(w));
        let shown = popup != handle(w) && IsWindowVisible(popup).as_bool() && GetWindowRect(popup, &mut r).is_ok();
        shown.then_some(popup)?
    };
    let area = WindowRect {
        x: r.left.into(),
        y: r.top.into(),
        width: (r.right - r.left).into(),
        height: (r.bottom - r.top).into(),
    };
    Some((popup, area))
}

fn within(r: WindowRect, window: WindowRect) -> bool {
    r.x > window.x - 10.
        && r.y > window.y - 10.
        && r.x + r.width < window.x + window.width + 10.
        && r.y + r.height < window.y + window.height + 10.
}

/// The person uses the pictures: types, minimizes, opens and closes windows.
async fn act(t: &mut Trial, given: &[Given]) {
    let Some(one) = given.iter().find(|g| g.window.title.contains("One")) else {
        return;
    };
    println!("== act");
    let real = Hand::here();
    let id = one.id.clone();
    t.wish(|wishes| wishes.front = Some(id));
    pause(600);
    let size = t.view(&one.id).map(|s| s.geometry.rect).unwrap();
    t.click(&one.id, size.width * 0.5, size.height * 0.6);
    t.keys(None, &[0x0B, 0x08, 0x0F, 0x0F, 0x12]);
    let typed = wait(3000, || now(&one.window).filter(|w| w.title.starts_with('*')));
    pause(500);
    t.seen.keep("typed", &one.id);
    found(
        "a click and five letters reach the window",
        json!({
            "right": typed.is_some(), "title": now(&one.window).map(|w| w.title), "in_front": in_front(&one.window),
            "own_pointer": [real.x, real.y, Hand::here().x, Hand::here().y], "place": frame(&one.window).map(four),
        }),
    );

    // Its own menu, which this Windows may or may not put into the picture.
    t.click(&one.id, 22., 42.);
    pause(700);
    t.seen.keep("menu", &one.id);
    picture("menu");
    t.keys(None, &[0x29]);
    t.keys(None, &[0x29]);
    pause(300);

    for round in 1..=2 {
        let began = Instant::now();
        // Windows draws three buttons of 46 pixels each at the right end of the title bar.
        t.click(&one.id, size.width - 115., 15.);
        let told = wait(4000, || t.view(&one.id).filter(|s| s.minimized).map(|_| Instant::now()));
        let real = minimized(&one.window);
        found(
            "its own minimize button",
            json!({
                "right": told.is_some() && real, "round": round, "told_ms": told.map(|at| since(began, at)), "minimized": real,
                "seen": t.seen.steps(began),
            }),
        );
        if told.is_none() {
            t.seen.keep(&format!("minimize-{round}"), &one.id);
            picture(&format!("minimize-{round}"));
        }
        // The window over there goes out of sight, stays there for a while and comes back.
        let id = one.id.clone();
        t.wish(|wishes| {
            wishes.hidden.insert(id);
        });
        pause(2500);
        let still = minimized(&one.window);
        let began = Instant::now();
        t.wish(|wishes| wishes.hidden.clear());
        let back = wait(5000, || (!minimized(&one.window)).then(Instant::now));
        let first = wait(5000, || t.seen.first_frame(began, &one.id));
        let over = wait(3000, || t.view(&one.id).filter(|s| !s.minimized));
        pause(800);
        found(
            "back from the taskbar",
            json!({
                "right": still && back.is_some() && first.is_some() && over.is_some(), "round": round,
                "stayed_minimized": still, "restored_ms": back.map(|at| since(began, at)),
                "first_picture_ms": first.map(|at| since(began, at)), "place": frame(&one.window).map(four),
                "seen": t.seen.steps(began),
            }),
        );
    }

    pause(700);
    t.seen.keep("from-the-taskbar", &one.id);

    // The button beside it makes the window as large as the unseen screen, and once more small again.
    let began = Instant::now();
    t.click(&one.id, size.width - 69., 15.);
    let large = wait(5000, || {
        t.view(&one.id).filter(|s| s.geometry.rect.width > size.width * 2.)
    });
    let told_ms = since(began, Instant::now());
    pause(1500);
    t.seen.keep("maximized", &one.id);
    picture("maximized");
    let frames = t.seen.pictures(began);
    let place = capture::window_info(&one.window).map(|w| w.rect);
    let large = large.and_then(|_| t.view(&one.id)).map(|s| s.geometry.rect);
    found(
        "its own maximize button",
        json!({
            "right": large.is_some() && large == place, "told_ms": told_ms, "told": large.map(four), "place": place.map(four),
            "pictures": frames, "seen": t.seen.steps(began),
        }),
    );
    if let Some(large) = large {
        t.click(&one.id, large.width * 0.5, large.height * 0.5);
        t.keys(None, &[0x0B, 0x0C]);
        pause(300);
        let began = Instant::now();
        t.click(&one.id, large.width - 69., 15.);
        let small = wait(5000, || {
            t.view(&one.id).filter(|s| s.geometry.rect.width < size.width * 1.5)
        });
        let told_ms = since(began, Instant::now());
        pause(1500);
        t.seen.keep("small-again", &one.id);
        let place = capture::window_info(&one.window).map(|w| w.rect);
        let told = small.as_ref().and_then(|_| t.view(&one.id)).map(|s| s.geometry.rect);
        found(
            "small again",
            json!({
                "right": told.is_some() && told == place && told.map(|r| (r.width, r.height)) == Some((size.width, size.height)),
                "told_ms": told_ms, "told": told.map(four), "place": place.map(four), "pictures": t.seen.pictures(began),
                "seen": t.seen.steps(began),
            }),
        );
    }

    // The button was far outside of the picture as it is now, and keys only go over from inside.
    t.click(&one.id, size.width * 0.5, size.height * 0.6);
    // Ctrl+O on a changed text asks a question in a window of its own. The system puts that into the
    // middle of the screen, and it has to come into the picture.
    let mut held = 0xE3;
    let mut began = Instant::now();
    let mut asked = None;
    for key in [0xE3, 0xE0] {
        (held, began) = (key, Instant::now());
        t.keys(Some(KeyCode::keyboard(held)), &[0x12]);
        asked = wait(2500, || question(&one.window));
        if asked.is_some() {
            break;
        }
    }
    let first_at = asked.map(|(_, r)| r);
    let inside = wait(2000, || {
        let (window, (_, r)) = (capture::window_info(&one.window)?.rect, question(&one.window)?);
        within(r, window).then_some((Instant::now(), r, window))
    });
    let own = wait(1200, || t.seen.arrived(began));
    pause(400);
    picture("dialog");
    t.seen.keep("dialog", &one.id);
    if let Some((_, r, window)) = inside {
        // Its last button says "Cancel".
        t.click(&one.id, r.x - window.x + r.width - 50., r.y - window.y + r.height - 28.);
    }
    let closed = wait(3000, || question(&one.window).is_none().then_some(()));
    found(
        "a dialog",
        json!({
            "right": inside.is_some() && closed.is_some() && own.is_none(), "opened": asked.is_some(),
            "first_at": first_at.map(four), "in_the_window_ms": inside.map(|(at, ..)| since(began, at)),
            "dialog": inside.map(|(_, r, _)| four(r)), "window": inside.map(|(.., w)| four(w)),
            "own_window_over_there": own.is_some(), "closed_by_a_click": closed.is_some(), "seen": t.seen.steps(began),
        }),
    );
    if closed.is_none() {
        t.keys(None, &[0x29]);
        pause(500);
    }
    // Without saving, it goes on to the files. That window is larger than the one it belongs to.
    t.keys(Some(KeyCode::keyboard(held)), &[0x12]);
    wait(2500, || question(&one.window));
    pause(500);
    t.keys(None, &[0x11]);
    let files = wait(8000, || question(&one.window).filter(|(_, r)| r.width > 480.));
    pause(1500);
    let (files_at, window) = (
        question(&one.window).map(|(_, r)| r),
        capture::window_info(&one.window).map(|w| w.rect),
    );
    let flush = files_at.zip(window).is_some_and(|(r, w)| {
        (r.x + r.width - w.x - w.width).abs() < 10. && (r.y + r.height - w.y - w.height).abs() < 10.
    });
    picture("files");
    t.seen.keep("files", &one.id);
    t.keys(None, &[0x29]);
    let closed = wait(3000, || question(&one.window).is_none().then_some(()));
    found(
        "a dialog larger than its window",
        json!({
            "right": files.is_some() && closed.is_some(), "its_corner_is_seen": flush, "dialog": files_at.map(four),
            "window": window.map(four), "closed_by_escape": closed.is_some(),
        }),
    );
    if closed.is_none() {
        t.keys(None, &[0x29]);
        pause(500);
    }

    // The title bar inside the picture moves the real window away from its corner.
    let corner = frame(&one.window);
    t.over(&one.id, size.width * 0.5, 14.);
    pause(120);
    t.button(true);
    t.over(&one.id, size.width * 0.5 - 60., 14.);
    let away = frame(&one.window);
    println!("   while it moves inside the picture: {}", limit());
    t.button(false);
    let back = wait(5000, || frame(&one.window).filter(|now| Some(*now) == corner));
    found(
        "a window moved inside its picture returns to its corner",
        json!({"right": back.is_some(), "corner": corner.map(four), "away": away.map(four), "now": frame(&one.window).map(four)}),
    );

    let Some(page) = given.iter().find(|g| g.window.title.contains("Moving page")) else {
        return;
    };
    let id = page.id.clone();
    t.wish(|wishes| wishes.front = Some(id));
    pause(600);
    let size = t.view(&page.id).map(|s| s.geometry.rect).unwrap();
    t.click(&page.id, size.width * 0.5, size.height * 0.6);
    let mut began = Instant::now();
    let mut more = None;
    // Ctrl+N. The key table of a Mac may send its command key as Control.
    for held in [0xE3, 0xE0] {
        began = Instant::now();
        t.keys(Some(KeyCode::keyboard(held)), &[0x11]);
        more = wait(6000, || t.seen.arrived(began));
        if more.is_some() {
            break;
        }
    }
    let first = more
        .as_ref()
        .and_then(|(_, s)| wait(8000, || t.seen.first_frame(began, &s.id)));
    pause(1500);
    let same = more
        .as_ref()
        .map(|(_, s)| independent_group(&s.id) == independent_group(&page.id));
    found(
        "a new window of the same program follows",
        json!({
            "right": first.is_some() && same == Some(true), "arrived_ms": more.as_ref().map(|(at, _)| since(began, *at)),
            "first_picture_ms": first.map(|at| since(began, at)), "same_connection": same, "seen": t.seen.steps(began),
        }),
    );
    picture("new-window");
    if let Some((_, s)) = &more {
        t.seen.keep("new-window", &s.id);
        let id = s.id.clone();
        t.wish(|wishes| wishes.front = Some(id));
        pause(600);
        let began = Instant::now();
        let size = t.view(&s.id).map_or(s.geometry.rect, |s| s.geometry.rect);
        // The close button in the picture.
        t.click(&s.id, size.width - 20., 15.);
        let gone = wait(6000, || t.view(&s.id).is_none().then(Instant::now));
        let others = viewers(&t.a.node).len();
        found(
            "its own close button",
            json!({"right": gone.is_some(), "gone_ms": gone.map(|at| since(began, at)), "others": others, "seen": t.seen.steps(began)}),
        );
    }
    stranger(t, "a window of another program");
    // It goes home later, although it is as large as the unseen screen then.
    if let Some(two) = given.iter().find(|g| g.window.title.contains("Two")) {
        let id = two.id.clone();
        t.wish(|wishes| wishes.front = Some(id));
        pause(600);
        let size = t.view(&two.id).map(|s| s.geometry.rect).unwrap();
        t.click(&two.id, size.width - 69., 15.);
        let large = wait(5000, || {
            t.view(&two.id).filter(|s| s.geometry.rect.width > size.width * 2.)
        });
        pause(600);
        println!(
            "   another one as large as the screen before it goes home: {:?}",
            large.map(|s| four(s.geometry.rect))
        );
        t.seen.keep("large-before-home", &two.id);
    }
    t.wish(|wishes| wishes.front = None);
}

/// A program that nobody has shared opens a window on the unseen screen, as a browser does after a click on a link.
fn stranger(t: &Trial, name: &str) {
    let named = |name: &str| {
        let mut all = capture::windows().unwrap_or_default();
        all.retain(|w| w.title.contains(name));
        all.pop()
    };
    let mut opened = None;
    for (program, name) in [("mspaint.exe", "Paint"), ("write.exe", "WordPad")] {
        let started = std::process::Command::new(program).spawn();
        println!("   {program}: {:?}", started.as_ref().map(|child| child.id()));
        if started.is_ok() {
            opened = wait(12_000, || named(name));
        }
        if opened.is_some() {
            break;
        }
    }
    let unseen = screens().into_iter().find(|(name, _)| name.ends_with("primary false"));
    let (Some(w), Some((_, unseen))) = (opened, unseen) else {
        found(name, json!("it did not open"));
        return;
    };
    pause(1200);
    let first = frame(&w);
    let began = Instant::now();
    let (x, y) = (unseen.x as i32 + 120, unseen.y as i32 + 90);
    // SAFETY: an ordinary request for a window of another process.
    let moved = unsafe { SetWindowPos(handle(&w), None, x, y, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE) };
    let there = frame(&w);
    let seen = |r: &WindowRect| r.x + r.width / 2. < unseen.x || r.y + r.height / 2. < unseen.y;
    let back = wait(6000, || frame(&w).filter(seen).map(|r| (Instant::now(), r)));
    let sent = t.seen.arrived(began);
    picture("stranger");
    found(
        name,
        json!({
            "right": there.is_some_and(|r| !seen(&r)) && back.is_some() && sent.is_none(), "window": w.title, "app": w.app_name,
            "first": first.map(four), "moved": moved.is_ok(), "there": there.map(four),
            "back_ms": back.map(|(at, _)| since(began, at)), "now": back.map(|(_, r)| four(r)), "sent": sent.is_some(),
        }),
    );
    let ended = std::process::Command::new("taskkill")
        .args(["/F", "/PID", &w.pid.to_string()])
        .output();
    println!("   ended: {:?}", ended.map(|output| output.status.success()));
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

impl Trial {
    fn drag(&mut self, name: &str, w: &WindowInfo, grip: Grip, gesture: Gesture, hold_ms: u64) -> Option<Given> {
        let setting = match gesture {
            Gesture::KeyAtEdge | Gesture::Nothing => "key_at_edge",
            Gesture::KeyHeld => "key_held",
            Gesture::Push => "push",
        };
        let set = call(
            "set_input_settings",
            json!({"settings": {"window_drag": setting, "forward_injected_input": true}}),
        );
        let Some(before) = frame(w) else {
            found(name, json!("the window is not there"));
            return None;
        };
        println!("== {name}: {setting} {:?} from {before:?}", set.err());
        // SAFETY: an ordinary request for a window of another process.
        let front = unsafe { SetForegroundWindow(handle(w)) }.as_bool();
        println!("   in front: {front}");
        pause(400);
        let from = match grip {
            Grip::Title(share) => Point::new(before.x + before.width * share, before.y + 14.),
            Grip::Text => Point::new(before.x + 40., before.y + 90.),
            Grip::Border => Point::new(before.x + before.width - 1., before.y + before.height / 2.),
        };
        self.hand.go(from);
        pause(150);
        if gesture == Gesture::KeyHeld {
            control(gesture, true);
            pause(60);
        }
        mouse(MOUSEEVENTF_LEFTDOWN, 0, 0);
        pause(90);
        let edge = self.hand.screen.x + self.hand.screen.w - 1.;
        self.hand.go(Point::new(edge, self.height));
        let at_edge = frame(w);
        println!("   at the edge: {}", limit());
        self.a.input.take_injected();
        let mut began = Instant::now();
        let pushes = if gesture == Gesture::Push { 90 } else { 45 };
        for _ in 0..pushes {
            mouse(MOUSEEVENTF_MOVE, 8, 0);
        }
        if gesture == Gesture::KeyAtEdge {
            began = Instant::now();
            control(gesture, true);
        }
        let over = wait(1500, || (!self.a.input.injected().is_empty()).then(Instant::now));
        let arrived = wait(3000, || self.seen.arrived(began));
        println!("   over after {:?} ms", over.map(|at| since(began, at)));
        // The person goes on moving over there until the button comes up.
        let until = Instant::now() + Duration::from_millis(hold_ms);
        while Instant::now() < until {
            mouse(MOUSEEVENTF_MOVE, 3, 2);
            pause(20);
        }
        if hold_ms > 1000 {
            picture(&format!("{name}-held"));
        }
        let let_go = Instant::now();
        mouse(MOUSEEVENTF_LEFTUP, 0, 0);
        if matches!(gesture, Gesture::KeyAtEdge | Gesture::KeyHeld) {
            control(gesture, false);
        }
        let id = arrived.as_ref().map(|(_, s)| s.id.clone());
        let first = id
            .as_ref()
            .and_then(|id| wait(12_000, || self.seen.first_frame(began, id)));
        let released = id.as_ref().and_then(|id| wait(2000, || self.seen.released(id)));
        pause(1200);
        found(
            name,
            json!({
                "gesture": format!("{gesture:?}"), "grip": format!("{grip:?}"), "before": four(before),
                "at_the_edge": at_edge.map(four), "pointer_over_ms": over.map(|at| since(began, at)),
                "window_offered_ms": arrived.as_ref().map(|(at, _)| since(began, *at)),
                "held": arrived.as_ref().and_then(|(_, s)| s.held), "let_go_ms": since(began, let_go),
                "released_after_ms": released.map(|at| at.saturating_duration_since(let_go).as_millis() as u64),
                "first_picture_ms": first.map(|at| since(began, at)), "now": frame(w).map(four),
                "seen": self.seen.steps(began), "pictures": self.seen.pictures(began),
            }),
        );
        tell_screens("screens");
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

    /// A pointer without anything on it goes over and comes back.
    fn crossing(&self) {
        // Otherwise only the mouse of a person counts.
        let set = call(
            "set_input_settings",
            json!({"settings": {"forward_injected_input": true}}),
        );
        println!("   {set:?}");
        let edge = self.hand.screen.x + self.hand.screen.w - 1.;
        self.hand.go(Point::new(edge, self.height));
        println!("   at the edge: {}", limit());
        self.a.input.take_injected();
        for _ in 0..45 {
            mouse(MOUSEEVENTF_MOVE, 8, 0);
        }
        let over = wait(1500, || (!self.a.input.injected().is_empty()).then_some(()));
        found("a pointer alone goes over", json!({"right": over.is_some()}));
        self.home();
    }

    /// One turn of the Mac's own mouse, as its system reports it.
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

    /// The Mac's mouse brings the pointer of the PC to a point there.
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
            "   the Mac's mouse does not get to {to:?}, the pointer is at {:?}",
            Hand::here()
        );
        false
    }

    /// One mouse for both computers, and it hangs on the Mac: it drags a window of the PC over.
    fn drag_from_afar(&mut self, name: &str, w: &WindowInfo, hold_ms: u64) -> Option<Given> {
        let set = call(
            "set_input_settings",
            json!({"settings": {"window_drag": "key_at_edge", "forward_injected_input": true}}),
        );
        let Some(before) = frame(w) else {
            found(name, json!("the window is not there"));
            return None;
        };
        println!("== {name}: {:?} from {before:?}", set.err());
        // SAFETY: an ordinary request for a window of another process.
        let front = unsafe { SetForegroundWindow(handle(w)) }.as_bool();
        println!("   in front: {front}, the Mac's own pointer: {:?}", self.a.input.mode());
        pause(400);
        let reached = self.far(Point::new(before.x + before.width * 0.5, before.y + 14.));
        pause(150);
        self.button(true);
        pause(90);
        let edge = self.hand.screen.x + self.hand.screen.w - 1.;
        self.far(Point::new(edge, self.height));
        let at_edge = frame(w);
        println!("   at the edge: {}, button down on the PC: {}", limit(), down(0x01));
        for _ in 0..45 {
            self.turn(8., 0.);
        }
        let began = Instant::now();
        key(&self.a.input, KeyCode::LEFT_GUI, true);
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
        self.button(false);
        key(&self.a.input, KeyCode::LEFT_GUI, false);
        let id = arrived.as_ref().map(|(_, s)| s.id.clone());
        let first = id
            .as_ref()
            .and_then(|id| wait(12_000, || self.seen.first_frame(began, id)));
        let released = id.as_ref().and_then(|id| wait(2000, || self.seen.released(id)));
        pause(1200);
        found(
            name,
            json!({
                "right": first.is_some() && over.is_some(), "title_bar_reached": reached, "before": four(before),
                "at_the_edge": at_edge.map(four), "pointer_over_ms": over.map(|at| since(began, at)),
                "landed": format!("{landed:?}"),
                "window_offered_ms": arrived.as_ref().map(|(at, _)| since(began, *at)),
                "held": arrived.as_ref().and_then(|(_, s)| s.held), "let_go_ms": since(began, let_go),
                "released_after_ms": released.map(|at| at.saturating_duration_since(let_go).as_millis() as u64),
                "first_picture_ms": first.map(|at| since(began, at)), "now": frame(w).map(four),
                "button_down": down(0x01), "control_down": down(0x11), "pointer_of_the_pc": format!("{:?}", Hand::here()),
                "seen": self.seen.steps(began), "pictures": self.seen.pictures(began),
            }),
        );
        picture(name);
        id.map(|id| Given {
            window: w.clone(),
            id,
            before,
        })
    }

    /// From the other computer back to the middle of this one.
    fn home(&self) {
        for _ in 0..70 {
            mouse(MOUSEEVENTF_MOVE, -40, 0);
        }
        pause(300);
        let back = Hand::here();
        let middle = Point::new(self.hand.screen.w / 2., self.hand.screen.h / 2.);
        self.hand.go(middle);
        let now = Hand::here();
        found(
            "the pointer is back on the PC",
            json!({
                "arrived": [back.x, back.y], "moves": (now.x - middle.x).abs() < 3. && (now.y - middle.y).abs() < 3.,
                "button_down": down(0x01), "control_down": down(0x11),
            }),
        );
    }
}

/// A server only moves an outline until the button comes up. A PC of a person moves the window.
fn whole_windows_move() {
    let ask = || {
        let mut on = 0i32;
        // SAFETY: the setting is one BOOL, written to a local.
        let read = unsafe {
            SystemParametersInfoW(
                SPI_GETDRAGFULLWINDOWS,
                0,
                Some(std::ptr::from_mut(&mut on).cast()),
                SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
            )
        };
        (read.is_ok(), on)
    };
    let before = ask();
    // SAFETY: the setting takes one BOOL as a plain number.
    let set = unsafe { SystemParametersInfoW(SPI_SETDRAGFULLWINDOWS, 1, None, SPIF_SENDCHANGE) };
    println!("   windows move as a whole: {before:?}, {set:?}, {:?}", ask());
}

/// Clicks "Keep" on the main screen, as the person does the first time.
fn keep_the_display() {
    let asked = std::thread::spawn(|| call("confirm_display_driver", Value::Null));
    let began = Instant::now();
    let clicked = wait(60_000, || {
        // SAFETY: the calls look for a window and a button of the backend and press that button.
        unsafe {
            let prompt = FindWindowW(w!("MeldowDisplayConfirmation"), None).ok()?;
            let keep = GetDlgItem(Some(prompt), 1001).ok()?;
            if !IsWindowVisible(prompt).as_bool() {
                return None;
            }
            println!(
                "   the question is on the screen after {} ms",
                since(began, Instant::now())
            );
            tell_screens("screens during the check");
            picture("keep");
            PostMessageW(Some(prompt), WM_COMMAND, WPARAM(1001), LPARAM(keep.0 as isize)).ok()
        }
    });
    let answer = asked.join().unwrap();
    let right = answer.as_ref().is_ok_and(|status| status["confirmed"] == true);
    found(
        "the display is confirmed",
        json!({"right": right, "clicked": clicked.is_some(), "answer": format!("{answer:?}")}),
    );
}

/// The whole desktop, only to see that the display comes and goes.
fn whole_desktop(t: &Trial) {
    println!("== display");
    let before = screens();
    let began = Instant::now();
    let session = call("window_share_start", json!({"peer": t.peer}));
    let there = wait(15_000, || (screens().len() > before.len()).then(Instant::now));
    pause(1500);
    let sessions = call("window_share_sessions", Value::Null);
    found(
        "the extended display",
        json!({"right": there.is_some(), "ms": there.map(|at| since(began, at)), "session": format!("{session:?}"), "all": format!("{sessions:?}")}),
    );
    tell_screens("screens with the extended one");
    picture("display");
    if let Ok(session) = session {
        let stop = call("window_share_stop", json!({"session_id": session["id"]}));
        let same = wait(8000, || (screens() == before).then_some(()));
        found(
            "the display is gone",
            json!({"right": same.is_some(), "stopped": format!("{stop:?}")}),
        );
    }
    tell_screens("screens without it");
}

// The PC's own mouse leads the pointer of the Mac over a picture of the PC. Its moves and clicks come
// back to the PC then, which hides its pointer whenever the mouse is away.

const AWAY: WindowRect = WindowRect {
    x: 100.,
    y: 80.,
    width: 800.,
    height: 560.,
};
/// It lies over the middle of the main screen, where the PC keeps its pointer while the mouse is away.
const HOME: WindowRect = WindowRect {
    x: 312.,
    y: 184.,
    width: 400.,
    height: 400.,
};
/// So much of a page's window belongs to its title bar at most.
const TITLE_BAR: f64 = 50.;

/// Says in its title what the mouse does on it, and leaves a mark at each press.
const PAGE: &str = r##"<!doctype html><title>Points</title>
<body style="margin:0;height:100vh;overflow:hidden;user-select:none;font:16px sans-serif">
<script>
const which = location.hash.slice(1);
document.body.style.background = which === 'away' ? '#cfe3ff' : '#d9f2d0';
document.body.append(which);
const told = { d: 0, u: 0, w: 0, s: 0, h: 0, at: [0, 0], up: [0, 0] };
const tell = () => { document.title = 'Points ' + which + ' ' + JSON.stringify(told); };
addEventListener('mousedown', e => {
  told.d++; told.at = [e.screenX, e.screenY]; tell(); e.preventDefault();
  const mark = document.createElement('i');
  mark.style.cssText = 'position:fixed;width:8px;height:8px;border-radius:4px;background:#c00;left:'
    + (e.clientX - 4) + 'px;top:' + (e.clientY - 4) + 'px';
  document.body.append(mark);
});
addEventListener('mouseup', e => { told.u++; told.up = [e.screenX, e.screenY]; tell(); });
addEventListener('mousemove', e => { if (e.buttons) told.h++; });
addEventListener('wheel', e => { told.w++; told.s += Math.sign(e.deltaY); tell(); }, { passive: true });
tell();
</script>"##;

/// What the mouse did on a page.
#[derive(Clone, Debug, Default, serde::Deserialize)]
struct Told {
    /// Presses and releases of the left button.
    d: i64,
    u: i64,
    /// Turns of the wheel, and the sum of their directions.
    w: i64,
    s: i64,
    /// Moves with the button down.
    h: i64,
    /// The pixels of the last press and of the last release.
    at: [f64; 2],
    up: [f64; 2],
}

fn told(page: &WindowInfo) -> Told {
    let title = capture::window_info(page).map(|w| w.title).unwrap_or_default();
    let json = title
        .find('{')
        .zip(title.rfind('}'))
        .map(|(from, to)| &title[from..=to]);
    json.and_then(|json| serde_json::from_str(json).ok())
        .unwrap_or_default()
}

/// The time of day as in the log of the backend.
fn clock() -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis();
    let part = |unit: u128, of: u128| now / unit % of;
    format!(
        "{:02}:{:02}:{:02}.{:03}",
        part(3_600_000, 24),
        part(60_000, 60),
        part(1000, 60),
        now % 1000
    )
}

fn section(name: &str) {
    println!("== {name} at {}", clock());
}

/// The larger one of the two distances.
fn off(a: Point, b: Point) -> f64 {
    (a.x - b.x).abs().max((a.y - b.y).abs())
}

fn tidy(p: Point) -> Value {
    let short = |v: f64| (v * 10.).round() / 10.;
    json!([short(p.x), short(p.y)])
}

/// The windows with which the PC hides its pointer, each with its corner and its size.
fn covers() -> Vec<[i32; 4]> {
    let mut all = Vec::new();
    let mut last = None;
    // SAFETY: the calls look for windows of the desktop and write into a local.
    unsafe {
        while let Ok(cover) = FindWindowExW(None, last, w!("MeldowCursorCover"), None) {
            let mut r = RECT::default();
            if IsWindowVisible(cover).as_bool() && GetWindowRect(cover, &mut r).is_ok() {
                all.push([r.left, r.top, r.right - r.left, r.bottom - r.top]);
            }
            last = Some(cover);
        }
    }
    all
}

/// No cover is larger than the pointer needs. A larger one takes the clicks of what lies under it.
fn covers_are_small() -> bool {
    covers()
        .iter()
        .all(|[_, _, width, height]| *width <= 200 && *height <= 200)
}

/// The kind of window that a click at this pixel of the PC meets.
fn on_top(at: Point) -> String {
    let mut name = [0u16; 64];
    let pixel = POINT {
        x: at.x.floor() as i32,
        y: at.y.floor() as i32,
    };
    // SAFETY: the calls only read, the last one into a local.
    let len = unsafe { GetClassNameW(GetAncestor(WindowFromPoint(pixel), GA_ROOT), &mut name) };
    String::from_utf16_lossy(&name[..len.max(0) as usize])
}

/// Where the steps of this test's mouse want to go, before the screens limit them.
static STEPS: Mutex<Vec<(i32, i32)>> = Mutex::new(Vec::new());

unsafe extern "system" fn note_step(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 && wparam.0 as u32 == WM_MOUSEMOVE {
        // SAFETY: the system passes this structure along with a move.
        let info = unsafe { &*(lparam.0 as *const MSLLHOOKSTRUCT) };
        // The backend marks its own moves.
        if info.dwExtraInfo == 0
            && let Ok(mut steps) = STEPS.try_lock()
        {
            steps.push((info.pt.x, info.pt.y));
        }
    }
    // SAFETY: hands the same arguments on.
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}

/// Does something and tells where each step of the mouse wanted to go meanwhile.
fn watched(act: impl FnOnce()) -> Vec<(i32, i32)> {
    STEPS.lock().unwrap().clear();
    let (ready, started) = std::sync::mpsc::channel();
    let watcher = std::thread::spawn(move || {
        // SAFETY: the hook is taken away again by the thread that has set it and takes its messages.
        unsafe {
            let module = GetModuleHandleW(None).unwrap();
            let hook = SetWindowsHookExW(WH_MOUSE_LL, Some(note_step), Some(module.into()), 0);
            ready.send((GetCurrentThreadId(), hook.is_ok())).unwrap();
            let mut message = MSG::default();
            while GetMessageW(&mut message, None, 0, 0).as_bool() {}
            if let Ok(hook) = hook {
                let _ = UnhookWindowsHookEx(hook);
            }
        }
    });
    let (thread, hooked) = started.recv().unwrap();
    if !hooked {
        println!("   the steps cannot be watched");
    }
    act();
    // SAFETY: ends the loop of the thread above.
    let _ = unsafe { PostThreadMessageW(thread, WM_QUIT, WPARAM(0), LPARAM(0)) };
    let _ = watcher.join();
    STEPS.lock().unwrap().clone()
}

/// The taskbar comes to a new screen some seconds later and lies over the lower rows of a window
/// there, until that makes room for it.
fn makes_room(w: &WindowInfo) -> bool {
    let bar = || {
        let mut at = RECT::default();
        // SAFETY: the calls look for a window of the desktop and write into a local.
        unsafe {
            let bar = FindWindowExW(None, None, w!("Shell_SecondaryTrayWnd"), None).ok()?;
            GetWindowRect(bar, &mut at).ok()?;
        }
        Some(at)
    };
    wait(25_000, || {
        let (r, bar) = (frame(w)?, bar()?);
        (r.y + r.height <= f64::from(bar.top) + 1.).then_some(())
    })
    .is_some()
}

/// Keeps the PC's own mouse at home or lets it go over again, as its card in the interface does.
fn own_mouse_mode(wanted: &str) -> bool {
    let card = || {
        let view = call("device_cards", Value::Null).ok()?;
        let own = view["cards"].as_array()?.iter().find(|card| card["isSelf"] == true)?;
        Some(own["status"].clone())
    };
    let action = if wanted == "local" { "mouseLocal" } else { "mouseShared" };
    let token = card().map(|status| status["actions"][action]["token"].clone());
    let id = crate::device_controls::runtime::fresh_request_id();
    let set = call("invoke_device_card_action", json!({"requestId": id, "token": token}));
    let done = wait(5000, || {
        card().filter(|status| status["mouse"]["configuredMode"] == wanted)
    });
    println!("   the own mouse is to be {wanted}: {}, {set:?}", done.is_some());
    done.is_some()
}

/// One window that goes to the Mac, and one that stays.
fn open_pages() -> Option<(WindowInfo, WindowInfo)> {
    let folder = PathBuf::from(std::env::var_os("TRIAL_OUT").unwrap()).join("pages");
    std::fs::create_dir_all(&folder).unwrap();
    let file = folder.join("points.html");
    std::fs::write(&file, PAGE).unwrap();
    let address = format!("file:///{}", file.display().to_string().replace('\\', "/"));
    let open = |which: &str, at: WindowRect| {
        let started = std::process::Command::new(r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe")
            .arg(format!("--user-data-dir={}", folder.join(which).display()))
            .args(["--no-first-run", "--no-default-browser-check"])
            .arg(format!("--app={address}#{which}"))
            .spawn();
        println!("   page {which}: {:?}", started.map(|child| child.id()));
        let name = format!("Points {which}");
        let page = wait(30_000, || {
            let all = capture::windows().unwrap_or_default();
            all.into_iter().find(|w| w.title.starts_with(&name))
        })?;
        pause(1500);
        println!("   placed: {}", capture::restore_window(&page, at));
        pause(700);
        println!("   {:?}", now(&page));
        now(&page)
    };
    let (away, home) = (open("away", AWAY), open("home", HOME));
    found(
        "two pages",
        json!({"right": away.is_some() && home.is_some(), "expected": "both are open"}),
    );
    away.zip(home)
}

/// Where the Mac shows a part of the PC, and which part that is.
#[derive(Clone, Copy)]
struct Shown {
    picture: WindowRect,
    source: WindowRect,
}

impl Shown {
    fn on_the_pc(self, at: Point) -> Point {
        let (p, s) = (self.picture, self.source);
        Point::new(
            s.x + (at.x - p.x) / p.width * s.width,
            s.y + (at.y - p.y) / p.height * s.height,
        )
    }

    fn on_the_mac(self, at: Point) -> Point {
        let (p, s) = (self.picture, self.source);
        Point::new(
            p.x + (at.x - s.x) / s.width * p.width,
            p.y + (at.y - s.y) / s.height * p.height,
        )
    }

    fn holds(self, at: Point) -> bool {
        let p = self.picture;
        at.x >= p.x && at.x < p.x + p.width && at.y >= p.y && at.y < p.y + p.height
    }
}

/// The PC's own mouse while it is on the Mac.
struct Tour<'a> {
    t: &'a Trial,
    /// The session of the picture.
    id: String,
    /// The page in the picture.
    page: &'a WindowInfo,
    /// Where the PC keeps its pointer meanwhile.
    park: Point,
    /// How far the pointer goes on the Mac for a step of one pixel.
    gain: f64,
}

impl Trial {
    fn pointer(&self) -> Point {
        self.a.input.cursor_position().unwrap()
    }

    /// The PC's own mouse goes over the edge to the Mac and stops right behind it.
    fn go_over(&self, step: i32) -> bool {
        let edge = self.hand.screen.x + self.hand.screen.w - 1.;
        // The hand looks at the PC's pointer, so it must not go over by itself.
        self.hand.go(Point::new(edge - 40., self.height));
        self.a.input.take_injected();
        (0..60).any(|_| {
            mouse(MOUSEEVENTF_MOVE, step, 0);
            !self.a.input.injected().is_empty()
        })
    }

    fn tour<'a>(&'a self, id: &str, page: &'a WindowInfo) -> Option<Tour<'a>> {
        let over = self.go_over(4);
        pause(500);
        let park = Hand::here();
        let from = self.pointer();
        for _ in 0..4 {
            mouse(MOUSEEVENTF_MOVE, 10, 0);
        }
        pause(100);
        let gain = (self.pointer().x - from.x) / 40.;
        let screen = self.hand.screen;
        let middle = Point::new(screen.x + screen.w / 2., screen.y + screen.h / 2.);
        let right = over && off(park, middle) < 2. && off(Hand::here(), park) < 1. && gain > 0.3;
        found(
            "the PC's own mouse is on the Mac",
            json!({
                "right": right, "expected": "the PC keeps its pointer in the middle of its main screen",
                "over": over, "pointer_of_the_pc": tidy(park), "on_the_mac": tidy(from), "points_for_a_pixel": gain,
                "covers": covers(), "at": clock(),
            }),
        );
        right.then(|| Tour {
            t: self,
            id: id.to_owned(),
            page,
            park,
            gain,
        })
    }
}

impl Tour<'_> {
    fn shown(&self) -> Shown {
        let sessions = self.t.a.node.window_share_sessions().unwrap_or_default();
        let s = sessions
            .into_iter()
            .find(|s| s.direction == WindowDirection::Viewer && s.id == self.id)
            .expect("the picture is gone");
        let desktop = self.t.wishes.lock().unwrap().desktop;
        Shown {
            picture: desktop.filter(|_| s.display).unwrap_or_else(|| area(&s)),
            source: s.geometry.rect,
        }
    }

    /// A place on the page, as shares of its width and its height, and where that is on the Mac.
    fn place(&self, across: f64, down: f64) -> Point {
        let r = capture::window_info(self.page).expect("the page is gone").rect;
        let height = r.height - TITLE_BAR;
        let on_the_pc = Point::new(r.x + r.width * across, r.y + TITLE_BAR + height * down);
        self.shown().on_the_mac(on_the_pc)
    }

    /// Leads the pointer to a point of the Mac, as a person does who looks at it.
    fn steer(&self, to: Point) -> bool {
        let close = (1.1 * self.gain).max(1.5);
        let began = Instant::now();
        while began.elapsed() < Duration::from_millis(3000) {
            let at = self.t.pointer();
            let (dx, dy) = (to.x - at.x, to.y - at.y);
            let far = dx.hypot(dy);
            if far < close {
                return true;
            }
            let part = (12. / far).min(1.) / self.gain;
            mouse(MOUSEEVENTF_MOVE, (dx * part).round() as i32, (dy * part).round() as i32);
        }
        println!("   it does not get to {to:?}, it is at {:?}", self.t.pointer());
        false
    }

    /// Does all steps without looking, and tells how far the pointer has come on the Mac.
    fn walk(&self, steps: &[(i32, i32)], rest_ms: u64) -> Point {
        let from = self.t.pointer();
        for (dx, dy) in steps {
            mouse(MOUSEEVENTF_MOVE, *dx, *dy);
            pause(rest_ms);
        }
        pause(80);
        let at = self.t.pointer();
        Point::new(at.x - from.x, at.y - from.y)
    }

    /// How far these steps have to lead.
    fn wanted(&self, steps: &[(i32, i32)]) -> Point {
        let sum = steps.iter().fold((0, 0), |(x, y), (dx, dy)| (x + dx, y + dy));
        Point::new(f64::from(sum.0) * self.gain, f64::from(sum.1) * self.gain)
    }

    /// One press and one release. `.`: both reached the page under the pointer, `~`: at another place, `x`: not.
    fn press(&self) -> (char, Value) {
        let before = told(self.page);
        let meets = on_top(self.shown().on_the_pc(self.t.pointer()));
        mouse(MOUSEEVENTF_LEFTDOWN, 0, 0);
        pause(20);
        mouse(MOUSEEVENTF_LEFTUP, 0, 0);
        let after = wait(900, || Some(told(self.page)).filter(|now| now.u > before.u));
        let after = after.unwrap_or_else(|| told(self.page));
        let wanted = self.shown().on_the_pc(self.t.pointer());
        let at = Point::new(after.at[0], after.at[1]);
        let mark = match (after.d - before.d, after.u - before.u) {
            (1, 1) if off(at, wanted) < 2.5 => '.',
            (1, 1) => '~',
            _ => 'x',
        };
        let seen = json!({
            "wanted": tidy(wanted), "pressed_at": tidy(at), "presses": after.d - before.d,
            "releases": after.u - before.u, "pointer_of_the_pc": tidy(Hand::here()), "meets": meets,
            "covers": covers(), "at": clock(),
        });
        (mark, seen)
    }

    fn first_click(&self) {
        // The corner farthest from the place where the PC hides its pointer.
        let reached = self.steer(self.place(0.97, 0.96));
        pause(300);
        let (mark, seen) = self.press();
        found(
            "the first click, in the lower right corner",
            json!({"right": reached && mark == '.', "expected": "it reaches the page", "seen_there": seen}),
        );
    }

    fn clicks(&self, name: &str) {
        let began = Instant::now();
        let mut map = Vec::new();
        let (mut wrong, mut upper) = (Vec::new(), 0);
        for row in 0..5 {
            let mut line = String::new();
            for column in 0..5 {
                let to = self.place(0.04 + 0.23 * f64::from(column), 0.03 + 0.23 * f64::from(row));
                let reached = self.steer(to);
                pause(60);
                let (mark, seen) = self.press();
                line.push(mark);
                if mark != '.' || !reached {
                    wrong.push(seen);
                    upper += usize::from(row < 3);
                }
            }
            map.push(line);
        }
        let (count, small) = (wrong.len(), covers_are_small());
        wrong.truncate(3);
        found(
            name,
            json!({
                "right": count == 0 && small, "expected": "each of 25 clicks reaches the page under the pointer",
                "map": map, "wrong": count, "of_these_in_the_three_upper_rows": upper, "covers": covers(),
                "ms": since(began, Instant::now()), "first_wrong": wrong,
            }),
        );
    }

    fn drag(&self) {
        let reached = self.steer(self.place(0.25, 0.1));
        pause(150);
        let before = told(self.page);
        let from = self.shown().on_the_pc(self.t.pointer());
        mouse(MOUSEEVENTF_LEFTDOWN, 0, 0);
        let steps = [(8, 3); 16];
        let way = self.walk(&steps, 8);
        let to = self.shown().on_the_pc(self.t.pointer());
        mouse(MOUSEEVENTF_LEFTUP, 0, 0);
        let after = wait(900, || Some(told(self.page)).filter(|now| now.u > before.u));
        let after = after.unwrap_or_else(|| told(self.page));
        let (down, up) = (
            Point::new(after.at[0], after.at[1]),
            Point::new(after.up[0], after.up[1]),
        );
        let once = (after.d - before.d, after.u - before.u) == (1, 1);
        found(
            "a press, a way and a release in one piece",
            json!({
                "right": reached && once && off(down, from) < 2.5 && off(up, to) < 2.5 && after.h - before.h > 3
                    && off(way, self.wanted(&steps)) < 2.,
                "expected": {"from": tidy(from), "to": tidy(to), "way": tidy(self.wanted(&steps))},
                "pressed_at": tidy(down), "released_at": tidy(up), "way": tidy(way), "presses": after.d - before.d,
                "releases": after.u - before.u, "moves_with_the_button": after.h - before.h, "covers": covers(),
            }),
        );
    }

    fn wheel(&self) {
        let reached = self.steer(self.place(0.6, 0.2));
        pause(200);
        let turn = |by: i32| {
            let before = told(self.page);
            for _ in 0..3 {
                strike(MOUSEEVENTF_WHEEL, 0, 0, by);
                pause(70);
            }
            wait(1500, || {
                Some(told(self.page)).filter(|now| (now.s - before.s).abs() >= 3)
            });
            pause(200);
            let after = told(self.page);
            (after.s - before.s, after.w - before.w)
        };
        let (toward, away) = (turn(-120), turn(120));
        found(
            "the wheel",
            json!({
                "right": reached && toward.0.abs() >= 3 && away.0 == -toward.0,
                "expected": "three turns towards the person and three back reach the page",
                "sum_and_events_towards": [toward.0, toward.1], "sum_and_events_back": [away.0, away.1],
            }),
        );
    }

    /// Slow steps that change their direction. Every one of them has to arrive, in full and only once.
    fn turns_round(&self) {
        let reached = self.steer(self.place(0.4, 0.3));
        pause(150);
        let same = |step: (i32, i32), count: usize| vec![step; count];
        let mut to_and_fro = Vec::new();
        for _ in 0..10 {
            to_and_fro.extend([(5, 0), (-5, 0)]);
        }
        let mut rows = Vec::new();
        let mut right = reached;
        for steps in [
            same((6, 0), 10),
            same((-6, 0), 10),
            same((1, 0), 20),
            same((-1, 0), 20),
            to_and_fro,
            same((0, 6), 10),
            same((0, -6), 10),
            same((0, 1), 20),
            same((0, -1), 20),
            same((3, 2), 15),
            same((-3, -2), 15),
        ] {
            let (way, wanted) = (self.walk(&steps, 30), self.wanted(&steps));
            let fits = off(way, wanted) < 1.5;
            right &= fits;
            rows.push(json!({"first_step": steps[0], "steps": steps.len(), "expected": tidy(wanted), "seen": tidy(way), "fits": fits}));
        }
        found(
            "slow steps that turn round in the picture",
            json!({"right": right, "expected": "the pointer goes the sum of the steps", "ways": rows}),
        );
    }

    /// Steps at a steady rate. A pause of the system is too coarse for a thousand in a second.
    fn paced(&self, steps: &[i32], rate: u32) -> u64 {
        let began = Instant::now();
        for (n, step) in (0..).zip(steps) {
            let due = began + Duration::from_secs(1) / rate * n;
            while Instant::now() < due {
                std::hint::spin_loop();
            }
            strike(MOUSEEVENTF_MOVE, *step, 0, 0);
        }
        since(began, Instant::now())
    }

    /// How much of the own mouse arrives from an ordinary one and from a fast one, straight on and
    /// turning round. What was made of each single step is in the log of the backend.
    fn rates(&self) {
        let p = self.shown().picture;
        let y = self.place(0.5, 0.5).y;
        for (rate, step) in [(125u32, 8i32), (430, 2), (1000, 1), (1000, 4)] {
            let whole = ((p.width - 140.) / self.gain / f64::from(step)) as usize;
            let straight = [0.05, 0.95, 0.05, 0.95].map(|from| (from, 0));
            for (from, every) in straight.into_iter().chain([5, 20, 50].map(|every| (0.45, every))) {
                let steps: Vec<i32> = if every == 0 {
                    vec![if from < 0.5 { step } else { -step }; whole]
                } else {
                    // About one and a half seconds, and as many ways there as back.
                    let turns = (rate as usize * 3 / 2).div_ceil(2 * every);
                    let there_and_back = |n: usize| if n / every % 2 == 0 { step } else { -step };
                    (0..turns * 2 * every).map(there_and_back).collect()
                };
                self.steer(Point::new(p.x + p.width * from, y));
                pause(250);
                let before = self.t.pointer().x;
                let at = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap();
                let ms = self.paced(&steps, rate);
                pause(150);
                let (way, wanted) = (
                    self.t.pointer().x - before,
                    f64::from(steps.iter().sum::<i32>()) * self.gain,
                );
                let row = json!({
                    "rate": rate, "step": steps[0], "every": every, "steps": steps.len(), "at": at.as_millis() as u64,
                    "ms": ms, "way": (way * 10.).round() / 10., "wanted": (wanted * 10.).round() / 10.,
                });
                println!("RATE {row}");
            }
        }
    }

    /// A place in the picture near one of its borders.
    fn rim(&self, (across, down): (i32, i32), depth: f64) -> Point {
        let p = self.shown().picture;
        let along = |side: i32, from: f64, size: f64| match side {
            -1 => from + depth,
            1 => from + size - depth,
            _ => from + size * 0.35,
        };
        Point::new(along(across, p.x, p.width), along(down, p.y, p.height))
    }

    fn leaves(&self, side: &str, (across, down): (i32, i32)) {
        let reached = self.steer(self.rim((across, down), 6.));
        pause(150);
        let inside = Hand::here();
        let steps = [(8 * across, 8 * down); 5];
        let way = self.walk(&steps, 0);
        let hidden = wait(800, || {
            (off(Hand::here(), self.park) < 1. && covers_are_small()).then(Instant::now)
        });
        let (out, meets) = (!self.shown().holds(self.t.pointer()), on_top(self.park));
        let small_steps = [(across, down); 10];
        let further = self.walk(&small_steps, 0);
        found(
            &format!("out of the picture, {side}"),
            json!({
                "right": reached && out && hidden.is_some() && meets == "MeldowCursorCover"
                    && off(way, self.wanted(&steps)) < 8. * self.gain + 1. && off(further, self.wanted(&small_steps)) < 1.2,
                "expected": {"way": tidy(self.wanted(&steps)), "further": tidy(self.wanted(&small_steps)),
                    "then": "the PC hides its pointer in the middle again, under a small cover"},
                "way": tidy(way), "further": tidy(further), "out": out, "hidden_again": hidden.is_some(),
                "pointer_of_the_pc": [tidy(inside), tidy(Hand::here())], "meets": meets, "covers": covers(), "at": clock(),
            }),
        );
    }

    /// Behind the last pixel of all screens the system could cut a step off. Then nobody would get out there.
    fn outermost(&self, side: &str, (across, down): (i32, i32)) {
        let along = |p: Point| if across != 0 { p.x } else { p.y };
        let s = self.shown().source;
        let last = match (across, down) {
            (1, _) => s.x + s.width - 1.,
            (-1, _) => s.x,
            (_, 1) => s.y + s.height - 1.,
            _ => s.y,
        };
        let mut there = false;
        for _ in 0..8 {
            self.steer(self.rim((across, down), 8.));
            for _ in 0..16 {
                mouse(MOUSEEVENTF_MOVE, across, down);
                pause(40);
                there = along(Hand::here()) == last;
                if there || !self.shown().holds(self.t.pointer()) {
                    break;
                }
            }
            if there {
                break;
            }
            // It went past that pixel. The Mac's own mouse moves the pointer by less than a step of the other one.
            self.steer(self.rim((across, down), 8.));
            self.t.turn(-0.37, -0.37);
        }
        let on_the_pc = Hand::here();
        let from = self.t.pointer();
        let steps = [(6 * across, 6 * down); 6];
        let mut way = Point::new(0., 0.);
        let reported = watched(|| way = self.walk(&steps, 0));
        let first = reported.first().map(|(x, y)| Point::new(f64::from(*x), f64::from(*y)));
        let full = Point::new(on_the_pc.x + f64::from(6 * across), on_the_pc.y + f64::from(6 * down));
        let out = !self.shown().holds(self.t.pointer());
        let screens: Vec<_> = screens().into_iter().map(|(_, r)| [r.x, r.y, r.w, r.h]).collect();
        found(
            &format!("on the last pixel, {side}"),
            json!({
                "right": there && out && first == Some(full) && off(way, self.wanted(&steps)) < 6. * self.gain + 1.,
                "expected": {"first_step_to": tidy(full), "way": tidy(self.wanted(&steps)), "then": "out of the picture"},
                "last_pixel": last, "reached": there, "pointer_of_the_pc": tidy(on_the_pc), "on_the_mac": tidy(from),
                "steps_reported_to": reported, "way": tidy(way), "out": out, "screens": screens, "at": clock(),
            }),
        );
    }

    /// Out for a moment and in again, with a press right after it.
    fn hasty(&self) {
        let inside = Point::new(self.rim((-1, 0), 20.).x, self.place(0.5, 0.3).y);
        let count = (48. / (10. * self.gain)).ceil() as usize;
        let mut marks = [String::new(), String::new()];
        let mut wrong = Vec::new();
        for round in 0..20 {
            self.steer(inside);
            pause(60);
            for _ in 0..count {
                mouse(MOUSEEVENTF_MOVE, -10, 0);
            }
            // Every other time the PC has hidden its pointer meanwhile.
            pause(if round % 2 == 0 { 0 } else { 200 });
            for _ in 0..count {
                mouse(MOUSEEVENTF_MOVE, 10, 0);
            }
            let (mark, seen) = self.press();
            marks[round % 2].push(mark);
            if mark != '.' {
                wrong.push(seen);
            }
        }
        wrong.truncate(2);
        found(
            "a click right after the way back into the picture",
            json!({
                "right": wrong.is_empty(), "expected": "each of 20 clicks reaches the page under the pointer",
                "at_once": marks[0], "after_a_while": marks[1], "first_wrong": wrong,
            }),
        );
    }

    /// Both people have a mouse in their hand. Only for a window, whose picture the Mac's mouse knows.
    fn in_turn(&self) {
        let mut marks = String::new();
        for round in 0..3 {
            let further = 0.1 * f64::from(round);
            let before = told(self.page);
            let (to, p) = (self.place(0.3 + further, 0.15), self.shown().picture);
            self.t.click(&self.id, to.x - p.x, to.y - p.y);
            let arrived = wait(900, || (told(self.page).u > before.u).then_some(()));
            marks.push(if arrived.is_some() { 'm' } else { 'x' });
            self.steer(self.place(0.7, 0.15 + further));
            pause(60);
            marks.push(self.press().0);
        }
        found(
            "the Mac's own mouse and the PC's in turn",
            json!({"right": marks == "m.m.m.", "expected": "m.m.m.", "seen_there": marks, "covers": covers()}),
        );
    }

    /// The Mac's mouse has the pointer in the picture and rests, while the PC's own mouse is kept at home
    /// and used there. Then the resting one clicks without a move before it.
    fn at_once(&self) {
        let kept = own_mouse_mode("local");
        let home = Point::new(300., 300.);
        let (mut right, mut rounds) = (kept, Vec::new());
        for round in 0..3 {
            let further = 0.15 * f64::from(round);
            let (to, p) = (self.place(0.3 + further, 0.2 + further), self.shown().picture);
            self.t.over(&self.id, to.x - p.x, to.y - p.y);
            pause(120);
            let rest = Hand::here();
            self.t.hand.go(home);
            pause(40);
            let start = Hand::here();
            let mut ways = Vec::new();
            for (step, count) in [
                ((14, 2), 12),
                ((3, 1), 25),
                ((-9, 0), 20),
                ((1, 0), 30),
                ((-1, -1), 20),
                ((6, -3), 10),
                ((-60, 0), 3),
                ((60, 0), 3),
                ((-5, 1), 10),
            ] {
                let from = Hand::here();
                for _ in 0..count {
                    mouse(MOUSEEVENTF_MOVE, step.0, step.1);
                    pause(6);
                }
                pause(30);
                let (at, count) = (Hand::here(), f64::from(count));
                let wanted = Point::new(from.x + f64::from(step.0) * count, from.y + f64::from(step.1) * count);
                if off(at, wanted) > 0.5 {
                    ways.push(json!({"step": step, "from": tidy(from), "to": tidy(at), "wanted": tidy(wanted)}));
                }
            }
            let before = told(self.page);
            self.t.button(true);
            self.t.button(false);
            let after = wait(900, || Some(told(self.page)).filter(|now| now.u > before.u));
            let clicked = after.map(|now| Point::new(now.at[0], now.at[1]));
            let left = Hand::here();
            // The own mouse goes on from its own place, not from the one of the click.
            self.t.hand.go(home);
            pause(40);
            let again = Hand::here();
            let fits = off(start, home) < 1.5
                && ways.is_empty()
                && clicked.is_some_and(|at| off(at, rest) < 1.5)
                && off(again, home) < 1.5;
            right &= fits;
            rounds.push(if fits {
                json!(".")
            } else {
                json!({
                    "rest": tidy(rest), "start": tidy(start), "wrong_ways": ways, "clicked": clicked.map(tidy),
                    "after_the_click": tidy(left), "home_again": tidy(again),
                })
            });
        }
        let shared = own_mouse_mode("shared");
        pause(300);
        found(
            "the PC's mouse at home while the Mac's rests in the picture",
            json!({
                "right": right && shared, "expected": "each mouse has its own place, and the click arrives where the Mac's rests",
                "rounds": rounds, "covers": covers(), "pointer_of_the_pc": tidy(Hand::here()), "at": clock(),
            }),
        );
    }

    /// Over the edge back to the PC, where a page lies in the middle of the screen.
    fn goes_home(&self, page: &WindowInfo) {
        self.t.home();
        let r = capture::window_info(page).expect("the page at home is gone").rect;
        let mut marks = String::new();
        let mut last = Hand::here();
        for (across, down) in [(0.5, 0.5), (0.2, 0.3), (0.8, 0.7)] {
            let height = r.height - TITLE_BAR;
            last = Point::new(
                (r.x + r.width * across).round(),
                (r.y + TITLE_BAR + height * down).round(),
            );
            self.t.hand.go(last);
            pause(80);
            let before = told(page);
            mouse(MOUSEEVENTF_LEFTDOWN, 0, 0);
            pause(20);
            mouse(MOUSEEVENTF_LEFTUP, 0, 0);
            let after = wait(900, || Some(told(page)).filter(|now| now.u > before.u));
            let fits = after.is_some_and(|now| off(Point::new(now.at[0], now.at[1]), last) < 2.);
            marks.push(if fits { '.' } else { 'x' });
        }
        pause(600);
        let stays = off(Hand::here(), last) < 1.5;
        found(
            "at home the pointer and the clicks are the PC's again",
            json!({
                "right": marks == "..." && stays, "expected": "three clicks reach the page, and the pointer stays there",
                "seen_there": marks, "pointer_of_the_pc": tidy(Hand::here()), "meets": on_top(last), "covers": covers(),
                "at": clock(),
            }),
        );
    }
}

/// A window of the PC in its picture on the Mac, used with the PC's own mouse.
async fn point(t: &mut Trial, away: &WindowInfo, home: &WindowInfo) {
    section("point");
    let before = screens();
    let host = call("independent_start", json!({"peer": t.peer}));
    found(
        "the unseen screen",
        json!({"right": host.is_ok(), "host": host.clone().unwrap_or_else(Value::String)}),
    );
    let Ok(host) = host else { return };
    if let Some(given) = t.give(away) {
        let id = given.id.clone();
        t.wish(|wishes| wishes.front = Some(id));
        println!("   the window has made room for the taskbar: {}", makes_room(away));
        pause(1000);
        tell_screens("screens with the unseen one");
        println!("   the window is at {:?}", frame(&given.window));
        picture("point-start");
        if let Some(tour) = t.tour(&given.id, away) {
            tour.first_click();
            tour.clicks("clicks all over the window");
            picture("point-clicks");
            t.seen.keep("point-clicks", &given.id);
            section("moves in the picture");
            tour.drag();
            tour.wheel();
            tour.turns_round();
            section("out of the picture");
            tour.leaves("left", (-1, 0));
            tour.leaves("right", (1, 0));
            tour.leaves("above", (0, -1));
            tour.leaves("below", (0, 1));
            tour.outermost("right", (1, 0));
            tour.hasty();
            tour.in_turn();
            tour.at_once();
            tour.clicks("clicks all over the window once more");
            picture("point-end");
            section("home");
            tour.goes_home(home);
        }
        t.wish(|wishes| wishes.front = None);
        t.close("the window goes home", &given).await;
    }
    let stop = call("window_share_stop", json!({"session_id": host["id"]}));
    let same = wait(8000, || (screens() == before).then_some(()));
    found(
        "the unseen screen is gone",
        json!({"right": same.is_some(), "stopped": format!("{stop:?}")}),
    );
}

/// The Mac's session for the whole extended screen of the PC.
fn desktop(node: &Node) -> Option<WindowSession> {
    let sessions = node.window_share_sessions().unwrap_or_default();
    sessions
        .into_iter()
        .find(|s| s.direction == WindowDirection::Viewer && s.display)
}

/// The part of the interface program for the extended screen: answers, takes the pictures and says
/// where it shows them.
async fn play_desktop(node: Node, seen: Arc<Seen>, wishes: Arc<Mutex<Wishes>>) {
    let mut receiver: Option<(String, Receiver)> = None;
    let mut last: Option<(String, u64, bool, WindowRect, bool)> = None;
    loop {
        tokio::time::sleep(Duration::from_millis(4)).await;
        let (place, covers) = {
            let wishes = wishes.lock().unwrap();
            (wishes.desktop, wishes.covers)
        };
        let (Some(s), Some(place)) = (desktop(&node), place) else {
            continue;
        };
        if let Some(sdp) = &s.offer_sdp
            && receiver.as_ref().is_none_or(|(id, _)| *id != s.id)
        {
            let (frames, id) = (Arc::clone(&seen), s.id.clone());
            let on_frame = Arc::new(move |picture: ReceivedFrame| frames.took(&id, &picture));
            let on_error = Arc::new(|error: String| println!("   the receiver of the screen ended: {error}"));
            match Receiver::answer(sdp, on_frame, on_error).await {
                Ok((connection, answer)) => {
                    receiver = Some((s.id.clone(), connection));
                    let id = s.id.clone();
                    let sent = api(&node, move |node| node.window_share_answer(id, answer)).await;
                    println!("   answered for the screen: {sent:?}");
                }
                Err(error) => {
                    println!("   no answer to the offer of the screen: {error:#}");
                    return;
                }
            }
        }
        let now = (
            s.id.clone(),
            s.geometry.revision,
            s.geometry.rtp_timestamp.is_some(),
            place,
            covers,
        );
        if s.state != WindowState::Ready || last.as_ref() == Some(&now) {
            continue;
        }
        let first = last.as_ref().is_none_or(|(id, ..)| *id != s.id);
        let size = ViewerSize {
            width: place.width as u32,
            height: place.height as u32,
            scale: 1.,
            refresh_hz: 60,
        };
        let surface = WindowSurface {
            session_id: s.id.clone(),
            content_rect: place,
            geometry_revision: now.1,
            focused: true,
            visible: true,
            media_ready: now.2,
            covered: false,
        };
        let id = s.id.clone();
        let done = api(&node, move |node| {
            (
                first.then(|| node.window_share_viewer_size(id.clone(), size)),
                node.window_share_viewer_place(id, place, covers),
                node.window_share_surface(surface),
            )
        })
        .await;
        println!("   told size, place, surface of the screen: {done:?}");
        if done.2.is_ok() {
            last = Some(now);
        } else {
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    }
}

/// Shows the extended screen of the PC at this place of the Mac and puts the page on it. Afterwards it
/// goes away again.
fn on_the_extended_screen(
    t: &Trial,
    place: WindowRect,
    covers: bool,
    page: &WindowInfo,
    act: impl FnOnce(&WindowSession),
) {
    let before = screens();
    t.wish(|wishes| {
        wishes.desktop = Some(place);
        wishes.covers = covers;
    });
    let viewer = tokio::spawn(play_desktop(
        t.a.node.clone(),
        Arc::clone(&t.seen),
        Arc::clone(&t.wishes),
    ));
    let started = call("window_share_start", json!({"peer": t.peer}));
    // It takes the size of the picture first. After that nothing changes any more.
    let mut rest: Option<(Instant, WindowGeometry)> = None;
    let there = wait(40_000, || {
        let s = desktop(&t.a.node).filter(|s| s.state == WindowState::Ready)?;
        match rest {
            Some((since, geometry)) if geometry == s.geometry => {
                (geometry.rtp_timestamp.is_some() && since.elapsed() > Duration::from_secs(4)).then_some(s)
            }
            _ => {
                rest = Some((Instant::now(), s.geometry));
                None
            }
        }
    });
    found(
        "the extended screen",
        json!({
            "right": there.is_some(), "expected": "it is there and has its size", "started": started.is_ok(),
            "place": there.as_ref().map(|s| four(s.geometry.rect)),
            "error": started.as_ref().err(), "last": format!("{rest:?}"),
        }),
    );
    tell_screens("screens with the extended one");
    if let Some(s) = &there {
        let r = s.geometry.rect;
        let at = WindowRect {
            x: r.x + 8.,
            y: r.y + 8.,
            width: r.width - 16.,
            height: r.height - 68.,
        };
        println!("   the page is put on it: {}", capture::restore_window(page, at));
        pause(1500);
        println!("   the page is at {:?}", frame(page));
        act(s);
        println!("   the page is put back: {}", capture::restore_window(page, HOME));
        pause(800);
    }
    if let Ok(session) = started {
        let stop = call("window_share_stop", json!({"session_id": session["id"]}));
        let same = wait(8000, || (screens() == before).then_some(()));
        found(
            "the extended screen is gone",
            json!({"right": same.is_some(), "stopped": format!("{stop:?}")}),
        );
    }
    viewer.abort();
    t.wish(|wishes| wishes.desktop = None);
}

/// The extended screen of the PC on the Mac, used with the PC's own mouse. The page stands on it.
fn canvas(t: &Trial, page: &WindowInfo, home: &WindowInfo) {
    section("canvas");
    let picture_at = |x: f64| WindowRect {
        x,
        y: 100.,
        width: 1280.,
        height: 800.,
    };
    on_the_extended_screen(t, picture_at(160.), false, page, |s| {
        picture("canvas-start");
        let Some(tour) = t.tour(&s.id, page) else { return };
        tour.first_click();
        tour.clicks("clicks all over the extended screen");
        picture("canvas-clicks");
        section("moves on the extended screen");
        tour.drag();
        tour.wheel();
        tour.turns_round();
        tour.rates();
        section("out of the extended screen");
        tour.leaves("left", (-1, 0));
        tour.leaves("right", (1, 0));
        tour.leaves("above", (0, -1));
        tour.leaves("below", (0, 1));
        tour.outermost("right", (1, 0));
        tour.outermost("below", (0, 1));
        tour.outermost("above", (0, -1));
        tour.hasty();
        section("home");
        tour.goes_home(home);
        section("the picture touches the edge to the PC");
        t.wish(|wishes| wishes.desktop = Some(picture_at(0.)));
        pause(1000);
        for step in [3, 12, 60, 200] {
            rounds(&tour, step);
        }
        flicks(&tour, 60);
        flicks(&tour, 200);
    });
}

/// The picture fills the Mac's monitor, which stands right beside the PC's own one. The PC's pointer goes
/// over there natively then. The laptop's screen stands on the other side of that monitor.
fn desk(t: &Trial, page: &WindowInfo) {
    section("desk");
    let whole = display("").bounds;
    let place = WindowRect {
        x: whole.x,
        y: whole.y,
        width: whole.w,
        height: whole.h,
    };
    on_the_extended_screen(t, place, true, page, |s| {
        picture("desk-start");
        let sessions = call("window_share_sessions", Value::Null);
        println!(
            "   where the PC says it is shown: {:?}",
            sessions.map(|all| all[0]["place"].clone())
        );
        let shown = Shown {
            picture: place,
            source: s.geometry.rect,
        };
        over_the_border(t, shown.source.x);
        the_other_mouse_in_the_picture(t, page, shown);
        picture("desk-end");
        after_the_other_mouse(t);
    });
}

/// Moves sideways once, which also frees a pointer that sticks.
fn sidestep() {
    mouse(MOUSEEVENTF_MOVE, 0, 1);
    mouse(MOUSEEVENTF_MOVE, 0, -1);
}

/// Leads the PC's own pointer to a point of the PC, also when it sticks on the way.
fn reach(to: Point) -> bool {
    let mut last = None;
    for _ in 0..600 {
        let at = Hand::here();
        let (dx, dy) = (to.x - at.x, to.y - at.y);
        let far = dx.hypot(dy);
        if far < 1. {
            return true;
        }
        if last == Some(at) {
            sidestep();
        }
        last = Some(at);
        let part = (14. / far).min(1.);
        mouse(MOUSEEVENTF_MOVE, (dx * part).round() as i32, (dy * part).round() as i32);
    }
    println!("   the pointer does not get to {to:?}, it is at {:?}", Hand::here());
    false
}

/// Steps of one size in one direction. How many of them in a row did nothing at most, how many milliseconds
/// that took, and whether the pointer got there.
fn steady(step: i32, there: impl Fn(Point) -> bool) -> (usize, u64, bool) {
    let (mut at, mut moved, mut idle) = (Hand::here(), Instant::now(), 0);
    let (mut most, mut longest) = (0_usize, 0_u64);
    for _ in 0..400 {
        mouse(MOUSEEVENTF_MOVE, step, 0);
        let now = Hand::here();
        if now == at {
            idle += 1;
            most = most.max(idle);
            longest = longest.max(since(moved, Instant::now()));
        } else {
            (at, moved, idle) = (now, Instant::now(), 0);
        }
        if there(at) {
            return (most, longest, true);
        }
        if idle == 60 {
            break;
        }
    }
    sidestep();
    (most, longest, false)
}

/// What many of these ways came to: how often it stuck, the most steps without effect, the longest time.
fn sum_up(ways: &[(usize, u64, bool)]) -> (bool, Value) {
    // One step can take longer than the look at the pointer after it.
    let stuck = ways.iter().filter(|(most, _, there)| *most > 2 || !there).count();
    let most = ways.iter().map(|way| way.0).max().unwrap_or(0);
    let longest = ways.iter().map(|way| way.1).max().unwrap_or(0);
    (
        stuck == 0,
        json!({"stuck": stuck, "of": ways.len(), "most_steps": most, "ms": if stuck == 0 { 0 } else { longest }}),
    )
}

/// The own mouse goes from the PC's monitor into the picture and back, at heights where the desk and
/// Windows join the two in the same way, and at others.
fn over_the_border(t: &Trial, border: f64) {
    let screen = t.hand.screen;
    // A slow hand never goes further than the first column, so it does not stick.
    let apart = |y: f64| {
        reach(Point::new(border - 6., y));
        pause(60);
        for _ in 0..12 {
            mouse(MOUSEEVENTF_MOVE, 1, 0);
        }
        pause(60);
        let at = Hand::here();
        println!("   from the height {y} it comes to {at:?}");
        at.y - y
    };
    let (high, low) = (screen.y + screen.h * 0.25, screen.y + screen.h * 0.75);
    let (first, second) = (apart(high), apart(low));
    let slope = (second - first) / (low - high);
    let mut rows = Vec::new();
    let mut right = true;
    for wanted in [0., 4., 40.] {
        let place = |by: f64| high + (by - first) / slope;
        let on_the_screen = |y: &f64| *y > screen.y + 4. && *y < screen.y + screen.h - 4.;
        let Some(y) = [place(wanted), place(-wanted)].into_iter().find(on_the_screen) else {
            println!("   there is no height at which the two are {wanted} apart");
            right = false;
            continue;
        };
        let y = y.round();
        for step in [3, 8, 20, 60] {
            let (mut inwards, mut back) = (Vec::new(), Vec::new());
            for n in 0..10 {
                reach(Point::new(border - 101. - f64::from(n), y));
                inwards.push(steady(step, |at| at.x > border + 60.));
                let height = Hand::here().y;
                reach(Point::new(border + 100. + f64::from(n), height));
                back.push(steady(-step, |at| at.x < border - 60.));
            }
            let (inwards, back) = (sum_up(&inwards), sum_up(&back));
            right &= inwards.0 && back.0;
            rows.push(
                json!({"apart": wanted, "height": y, "step": step, "into_the_picture": inwards.1, "back": back.1}),
            );
        }
    }
    found(
        "over the border into the picture and back",
        json!({
            "right": right, "expected": "the pointer never sticks", "slope": slope, "at_a_quarter": first,
            "at_three_quarters": second, "ways": rows, "at": clock(),
        }),
    );
}

impl Trial {
    /// The Mac's own mouse on the Mac's own screens.
    fn mac_mouse_to(&self, to: Point) {
        for _ in 0..400 {
            let at = self.pointer();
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
}

/// The own mouse has gone through the picture to the laptop's screen and rests there. Meanwhile the Mac's
/// own mouse uses the picture.
fn the_other_mouse_in_the_picture(t: &Trial, page: &WindowInfo, shown: Shown) {
    let (p, r) = (shown.picture, shown.source);
    let start = Point::new(r.x + r.width - 40., r.y + r.height * 0.45);
    let reached = reach(start);
    t.a.input.take_injected();
    let over = (0..60).any(|_| {
        mouse(MOUSEEVENTF_MOVE, 6, 0);
        !t.a.input.injected().is_empty()
    });
    for _ in 0..10 {
        mouse(MOUSEEVENTF_MOVE, 10, 0);
    }
    pause(800);
    let (parked, on_the_mac, hidden_by) = (Hand::here(), t.pointer(), covers());
    let (mut map, mut wrong) = (Vec::new(), Vec::new());
    for down in [0.15, 0.3, 0.45, 0.5, 0.55, 0.7, 0.85] {
        let mut line = String::new();
        for across in [0.1, 0.3, 0.47, 0.5, 0.53, 0.7, 0.9] {
            t.mac_mouse_to(Point::new(p.x + p.width * across, p.y + p.height * down));
            pause(80);
            let before = told(page);
            let meets = on_top(shown.on_the_pc(t.pointer()));
            t.button(true);
            t.button(false);
            let after = wait(700, || Some(told(page)).filter(|now| now.u > before.u));
            let wanted = shown.on_the_pc(t.pointer());
            let at = after.as_ref().map(|now| Point::new(now.at[0], now.at[1]));
            let mark = match at {
                Some(at) if off(at, wanted) < 2.5 => '.',
                Some(_) => '~',
                None => 'x',
            };
            line.push(mark);
            if mark != '.' {
                wrong.push(json!({"wanted": tidy(wanted), "pressed_at": at.map(tidy), "meets": meets}));
            }
        }
        map.push(line);
    }
    let count = wrong.len();
    wrong.truncate(4);
    found(
        "the other mouse in the picture while the own one is on the laptop",
        json!({
            "right": reached && over && on_the_mac.x > p.x + p.width && count == 0,
            "expected": "each of 49 clicks reaches the page, also in the middle", "map": map, "wrong": count,
            "first_wrong": wrong, "parked_at": tidy(parked), "covers": hidden_by, "own_mouse_on_the_mac": tidy(on_the_mac),
            "at": clock(),
        }),
    );
    // The own mouse takes the Mac's pointer home.
    let main = t.hand.screen;
    let middle = Point::new(main.x + main.w / 2., main.y + main.h / 2.);
    let home = (0..400).any(|_| {
        mouse(MOUSEEVENTF_MOVE, -10, 0);
        let at = Hand::here();
        main.contains(at) && off(at, middle) > 1.
    });
    pause(300);
    println!("   the own mouse is home again: {home}, at {:?}", Hand::here());
}

/// The Mac's mouse has moved the PC's pointer on the PC's own monitor. The own mouse goes on from there, back
/// to where the pointer has come from.
fn after_the_other_mouse(t: &Trial) {
    let mut rows = Vec::new();
    let mut right = true;
    for step in [3, 8, 20] {
        let (mut ways, mut led) = (Vec::new(), Vec::new());
        for n in 0..5 {
            let from = Point::new(500., 300. + 20. * f64::from(n));
            reach(from);
            pause(80);
            for _ in 0..4 {
                os_move(&t.a.input, 8. + f64::from(n));
                pause(12);
            }
            pause(150);
            let at = Hand::here();
            led.push((at.x - from.x).round());
            ways.push(steady(-step, |now| now.x < at.x - 60.));
        }
        let (fits, sum) = sum_up(&ways);
        right &= fits && led.iter().all(|by| *by > 8.);
        rows.push(json!({"step": step, "led_by": led, "ways": sum}));
    }
    found(
        "the own mouse after the other one on the PC's monitor",
        json!({"right": right, "expected": "the pointer never sticks", "ways": rows, "at": clock()}),
    );
}

/// Whether the PC's pointer is on its main screen and in use there.
fn at_home(tour: &Tour<'_>) -> bool {
    let (at, main) = (Hand::here(), tour.t.hand.screen);
    at.x >= main.x && at.x < main.x + main.w && off(at, tour.park) > 1.
}

/// At home the pointer goes where the mouse goes, also when that turns round.
fn moves_at_home(step: i32) -> (bool, Value) {
    let from = Hand::here();
    let count = if step < 100 { 5 } else { 2 };
    let mut seen = vec![tidy(from)];
    let mut fits = true;
    for (step, count, wanted) in [(-step, count, -step * count), (step, count - 1, -step)] {
        for _ in 0..count {
            mouse(MOUSEEVENTF_MOVE, step, 0);
        }
        pause(80);
        let at = Hand::here();
        fits &= off(at, Point::new(from.x + f64::from(wanted), from.y)) < 1.5;
        seen.push(tidy(at));
    }
    (fits, json!(seen))
}

/// Ten times into the picture and home, where the picture stands right beside the edge. No step may be
/// measured from the other side of it, and a late move of the viewer must not take the pointer away.
fn rounds(tour: &Tour<'_>, step: i32) {
    let mut all = Vec::new();
    let mut right = true;
    for _ in 0..10 {
        let over = tour.t.go_over(step);
        pause(100);
        let inwards = vec![(step, 0); (100 / step).max(2) as usize];
        let (way, wanted) = (tour.walk(&inwards, 0), tour.wanted(&inwards));
        let (mark, seen) = tour.press();
        let enough = (tour.t.pointer().x / (f64::from(step) * tour.gain)).ceil() as usize + 2;
        let needed = (1..enough + 20).find(|_| {
            mouse(MOUSEEVENTF_MOVE, -step, 0);
            at_home(tour)
        });
        pause(100);
        let (moves, places) = moves_at_home(step);
        let fits = over && off(way, wanted) < 1.5 && mark == '.' && needed.is_some_and(|n| n <= enough) && moves;
        right &= fits;
        all.push(if fits {
            json!(".")
        } else {
            json!({
                "over": over, "way": tidy(way), "wanted": tidy(wanted), "click": mark.to_string(),
                "steps_home": needed, "enough": enough, "at_home": places, "seen_there": seen,
            })
        });
    }
    found(
        &format!("ten times in and home in steps of {step}"),
        json!({
            "right": right, "expected": "each step counts, a click arrives, and at home the pointer goes where the mouse goes",
            "rounds": all, "at": clock(),
        }),
    );
}

/// Into the picture and out again at once, without a look at where the pointer is.
fn flicks(tour: &Tour<'_>, step: i32) {
    let main = tour.t.hand.screen;
    let mut all = Vec::new();
    let mut right = true;
    for _ in 0..10 {
        tour.t.hand.go(Point::new(main.x + main.w - 41., tour.t.height));
        pause(150);
        let inwards = 160 / step + 2;
        for n in 0..2 * inwards + 2 {
            strike(MOUSEEVENTF_MOVE, if n < inwards { step } else { -step }, 0, 0);
            pause(2);
        }
        pause(300);
        let more = (0..10).find(|n| {
            if *n > 0 {
                mouse(MOUSEEVENTF_MOVE, -step, 0);
                pause(60);
            }
            at_home(tour)
        });
        tour.t.hand.go(Point::new(main.x + main.w - 100., tour.t.height));
        let (moves, places) = moves_at_home(10);
        let fits = more.is_some_and(|n| n <= 1) && moves;
        right &= fits;
        all.push(if fits {
            json!(more)
        } else {
            json!({"more_steps": more, "at_home": places})
        });
    }
    found(
        &format!("in and at once out in steps of {step}"),
        json!({
            "right": right, "expected": "the pointer is at home again, with no or one more step",
            "more_steps": all, "at": clock(),
        }),
    );
}

/// The screen of the Mac itself, on the far side of its monitor.
fn laptop() -> DisplayInfo {
    DisplayInfo {
        bounds: Rect::new(1600., 100., 1280., 800.),
        pixel_width: 1280,
        pixel_height: 800,
        reference_extent: Some(Size::new(320. / 686., 200. / 686.)),
        is_primary: false,
        is_builtin: true,
        ..display("Laptop of the test")
    }
}

async fn stand_in(name: &str) -> Dev {
    let dir = tempfile::tempdir().unwrap();
    let input = FakeInput::new();
    input.set_cursor(Point::new(800.0, 500.0));
    let clip = Arc::new(FakeClipboard::new());
    let mut net = oink_test_support::network_config(dir.path().into(), name, 0);
    net.os = "macos".into();
    let node = Node::start(NodeOptions {
        net,
        input: Arc::new(input.clone()),
        displays: if std::env::var("TRIAL_PARTS").unwrap_or_default().contains("desk") {
            vec![display(name), laptop()]
        } else {
            vec![display(name)]
        },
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
#[ignore = "moves the windows of this PC"]
async fn windows_of_a_pc() {
    let parts = std::env::var("TRIAL_PARTS").unwrap_or_default();
    found(
        "driver",
        call("display_driver_status", Value::Null).unwrap_or_else(Value::String),
    );
    tell_screens("screens at the start");
    whole_windows_move();
    keep_the_display();
    tell_screens("screens after the check");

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
    wait_for("a computer that can show the desktop", 30., || {
        call("window_share_directions", Value::Null).is_ok_and(|rows| {
            rows.as_array()
                .is_some_and(|rows| rows.iter().any(|row| row["give"]["state"] == "available"))
        })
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
    let (own, mut other) = (screens_of(true), screens_of(false));
    other.sort_by(|a, b| a.x.total_cmp(&b.x));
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
        hand,
        height,
    };
    if parts.contains("display") {
        whole_desktop(&t);
    }
    if parts.contains("picker") || parts.contains("drag") {
        wait_for("a computer that can take windows", 30., || {
            call("independent_peers", Value::Null).is_ok_and(|peers| peers.to_string().contains(&peer))
        })
        .await;
        let windows = open_documents();
        println!("windows: {windows:?}");
        picture("start");
    }
    let pages = ["point", "canvas", "desk"]
        .iter()
        .any(|part| parts.contains(part))
        .then(open_pages)
        .flatten();
    if let Some((away, home)) = &pages {
        // Otherwise only the mouse of a person counts.
        let set = call(
            "set_input_settings",
            json!({"settings": {"forward_injected_input": true}}),
        );
        println!("   {set:?}");
        if parts.contains("point") {
            wait_for("a computer that can take a window", 30., || {
                call("independent_peers", Value::Null).is_ok_and(|peers| peers.to_string().contains(&peer))
            })
            .await;
            point(&mut t, away, home).await;
        }
        if parts.contains("canvas") {
            canvas(&t, home, away);
        }
        if parts.contains("desk") {
            desk(&t, home);
        }
    }
    if parts.contains("picker") {
        pick(&mut t).await;
        picture("after-the-picker");
    }
    if parts.contains("drag") {
        pause(1500);
        let all = documents();
        let find = |name: &str| all.iter().find(|w| w.title.contains(name)).cloned().unwrap();
        let (one, two) = (find("One"), find("Two"));
        t.crossing();
        // Nothing of this may give a window away.
        for (name, grip, gesture) in [
            ("no-gesture", Grip::Title(0.5), Gesture::Nothing),
            ("text", Grip::Text, Gesture::KeyAtEdge),
            ("border", Grip::Border, Gesture::KeyAtEdge),
        ] {
            let home = frame(&one).unwrap();
            let given = t.drag(name, &one, grip, gesture, 0);
            found("nothing was given", json!({"by": name, "right": given.is_none()}));
            t.home();
            println!("   back to the start: {}", capture::restore_window(&one, home));
            pause(500);
        }
        let first = t.drag("first", &one, Grip::Title(0.5), Gesture::KeyAtEdge, 6000);
        t.home();
        let second = t.drag("second", &two, Grip::Title(0.3), Gesture::KeyHeld, 2500);
        t.home();
        if let Some(given) = &first {
            t.close("first goes home", given).await;
        }
        if let Some(given) = &second {
            t.close("second goes home", given).await;
        }
        pause(2500);
        tell_screens("screens without a window over there");
        let quick = t.drag("quick", &one, Grip::Title(0.5), Gesture::Push, 0);
        t.home();
        if let Some(given) = &quick {
            t.close("quick goes home", given).await;
        }
        pause(2500);
        // A window as large as the screen takes its former size as soon as it moves.
        let normal = frame(&one);
        // SAFETY: an ordinary request for a window of another process.
        let was = unsafe { ShowWindow(handle(&one), SW_MAXIMIZE) };
        pause(900);
        println!("   as large as the screen: {was:?} {:?}", frame(&one));
        let large = t.drag("large", &one, Grip::Title(0.5), Gesture::KeyAtEdge, 1500);
        t.home();
        if let Some(given) = &large {
            t.close("large goes home", given).await;
            // SAFETY: an ordinary request for a window of another process.
            let was = unsafe { ShowWindow(handle(&one), SW_RESTORE) };
            pause(900);
            let (beneath, screen) = (frame(&one), t.hand.screen);
            let whole = |r: WindowRect| {
                r.x >= screen.x
                    && r.y >= screen.y
                    && r.x + r.width <= screen.x + screen.w
                    && r.y + r.height <= screen.y + screen.h
            };
            let same = normal
                .zip(beneath)
                .is_some_and(|(a, b)| (a.width, a.height) == (b.width, b.height));
            found(
                "beneath the large one",
                json!({"right": same && beneath.is_some_and(whole), "was": format!("{was:?}"), "before": normal.map(four), "now": beneath.map(four)}),
            );
        }
        pause(2500);
        let afar = t.drag_from_afar("afar", &two, 1500);
        t.home();
        if let Some(given) = &afar {
            t.close("afar goes home", given).await;
        }
        found(
            "what the PC still gives",
            call("window_share_sessions", Value::Null).unwrap_or_else(Value::String),
        );
    }
    tell_screens("screens at the end");
    viewer.abort();
    t.a.node.shutdown().await;
}

/// Two texts and a page that never stands still, each at its own place.
fn open_documents() -> Vec<WindowInfo> {
    let folder = PathBuf::from(std::env::var_os("TRIAL_OUT").unwrap()).join("documents");
    std::fs::create_dir_all(&folder).unwrap();
    for name in ["One", "Two"] {
        let file = folder.join(format!("{name}.txt"));
        std::fs::write(&file, format!("{name} ").repeat(300)).unwrap();
        std::process::Command::new("notepad.exe").arg(&file).spawn().unwrap();
        pause(1500);
    }
    let page = folder.join("page.html");
    std::fs::write(
        &page,
        "<title>Moving page</title><body style='margin:0;font:60px sans-serif'><div id=n></div><script>\
         let n=0;(function next(){n++;document.getElementById('n').textContent='page '+n;\
         document.body.style.background='hsl('+(n*3%360)+',80%,70%)';requestAnimationFrame(next)})()</script>",
    )
    .unwrap();
    let browser = r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe";
    let profile = folder.join("profile");
    let started = std::process::Command::new(browser)
        .arg(format!("--user-data-dir={}", profile.display()))
        .args([
            "--no-first-run",
            "--no-default-browser-check",
            "--window-size=520,420",
            "--new-window",
        ])
        .arg(format!("file:///{}", page.display().to_string().replace('\\', "/")))
        .spawn();
    println!("   browser: {:?}", started.map(|child| child.id()));
    wait(25_000, || (documents().len() >= 3).then_some(()));
    pause(2500);
    for (index, w) in documents().iter().enumerate() {
        let at = WindowRect {
            x: 60. + 150. * index as f64,
            y: 50. + 110. * index as f64,
            width: 460.,
            height: 340.,
        };
        println!("   {} placed: {}", w.title, capture::restore_window(w, at));
    }
    pause(800);
    documents()
}
