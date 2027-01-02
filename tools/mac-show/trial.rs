//! Throwaway: a stand-in for a Windows computer gives its windows and its screen to the real
//! Meldow of this Mac. Every finding is one line of JSON.
use super::*;
use crate::api::{DeviceKey, Os, pairing};
use crate::streams::{StreamModule, window_share::WindowStreams};
use crate::window_share::wire::Action;
use objc2_core_graphics::{
    CGEvent, CGEventField, CGEventFlags, CGEventSource, CGEventSourceStateID, CGEventTapLocation, CGEventType,
    CGMouseButton,
};
use objc2_foundation::NSPoint;
use oink_foundation::DeviceId;
use oink_foundation::window_share::{
    ViewerSize, WindowGeometry, WindowInfo, WindowInputEvent, WindowRect, independent_slot,
};
use oink_video::capture::{self, EncodedFrame};
use oink_video::receiver::{ReceivedFrame, WindowReceiver};
use oink_video::sender::EncodedInput;
use oink_video::{Sender, WindowSender};
use serde_json::{Value, json};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

const FRAME: Duration = Duration::from_micros(16_667);
const DISPLAY: &str = "0123456789abcdef0123456789abcdef";
const SECOND: &str = "1123456789abcdef0123456789abcdef";
const LEFT_COMMAND: u16 = 0x37;
const NOTES: &str = "Notes · Office PC";
const PREVIEW: &str = "Preview · Office PC";
const SHOPPING: &str = "Notes · Shopping list — Meldow";
static TOLD: Mutex<Vec<(Instant, Action)>> = Mutex::new(Vec::new());

/// What the Mac tells. The node of the test must not see it, it knows nothing of these windows.
pub(crate) fn take(delivered: &mut Vec<(DeviceId, Action)>) {
    let mut told = TOLD.lock().unwrap();
    told.extend(delivered.drain(..).map(|(_, action)| (Instant::now(), action)));
}

fn found(what: &str, found: Value) {
    println!("{}", json!({"what": what, "found": found}));
}

/// What a command prints. A command that does not end within half a minute is left alone.
fn sh(command: &str) -> String {
    static COUNT: AtomicU32 = AtomicU32::new(0);
    let count = COUNT.fetch_add(1, Ordering::Relaxed);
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
        std::thread::sleep(Duration::from_millis(5));
    }
    std::fs::read_to_string(printed).unwrap_or_default().trim().to_owned()
}

fn desk(arguments: &str) -> Value {
    let text = sh(&format!("'{}' {arguments}", std::env::var("TRIAL_DESK").unwrap()));
    serde_json::from_str(&text).unwrap_or_else(|_| json!(text))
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

/// The main screen as text in the log.
fn picture(name: &str) {
    let file = std::env::temp_dir().join(format!("trial-{name}.jpg"));
    let file = file.display();
    let text = sh(&format!(
        "screencapture -x -m -t jpg '{file}' && sips -Z 1200 -s formatOptions 60 '{file}' >/dev/null && base64 -i '{file}' | tr -d '\\n'"
    ));
    println!("PICTURE {name} {text}");
}

/// Memory of everything that belongs to Meldow, and of the web views, in megabytes.
fn memory(when: &str) {
    let lines = sh(
        "for p in $(pgrep -f 'com.apple.WebKit|/viewers/|Meldow Test.app/Contents/'); do \
         echo \"$p|$(ps -o comm= -p $p | sed 's|.*/Contents/|…/|' | tail -c 70)|$(ps -o command= -p $p | grep -o 'viewers/[^/]*' | head -1)|$(ps -o rss= -p $p) KB rss|$(sudo -n footprint -p $p 2>/dev/null | grep -m1 -i 'footprint:' | sed 's/.*ootprint: *//')\"; done",
    );
    found(&format!("memory, {when}"), json!(lines.lines().collect::<Vec<_>>()));
}

/// All screens of this Mac, small, as text in the log.
fn pictures(name: &str) {
    let folder = std::env::temp_dir().join(format!("trial-{name}"));
    let _ = std::fs::create_dir_all(&folder);
    let place = folder.display();
    sh(&format!(
        "cd '{place}' && screencapture -x -t jpg 1.jpg 2.jpg 3.jpg; sips -Z 900 *.jpg"
    ));
    for screen in 1..4 {
        let file = folder.join(format!("{screen}.jpg"));
        if file.exists() {
            let text = sh(&format!("base64 -i '{}' | tr -d '\\n'", file.display()));
            println!("PICTURE {name}-{screen} {text}");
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

fn runs(name: &str) -> bool {
    !sh(&format!("pgrep -f 'viewers/{name}.app/'")).is_empty()
}

fn answer(id: &str) -> Option<(Instant, String)> {
    TOLD.lock().unwrap().iter().find_map(|(at, action)| match action {
        Action::Answer { id: of, sdp } if of == id => Some((*at, sdp.clone())),
        _ => None,
    })
}

fn closed(from: Instant, id: &str) -> Option<u64> {
    let told = TOLD.lock().unwrap();
    let close = |action: &Action| matches!(action, Action::Close { id: of, .. } if of == id);
    told.iter()
        .find(|(at, action)| *at >= from && close(action))
        .map(|(at, _)| since(from, *at))
}

fn covers(from: Instant, wanted: bool) -> Option<u64> {
    let told = TOLD.lock().unwrap();
    told.iter()
        .find(|(at, action)| {
            *at >= from && matches!(action, Action::ViewerPlace { place, .. } if place.covers == wanted)
        })
        .map(|(at, _)| since(from, *at))
}

/// What the Mac has told since then, the moves of the mouse as a number.
fn told(from: Instant) -> Value {
    let mut lines = Vec::new();
    let mut moves = 0;
    for (at, action) in TOLD.lock().unwrap().iter().filter(|(at, _)| *at >= from) {
        let ms = since(from, *at);
        let of = |id: &str| id[id.len() - 9..].to_owned();
        lines.push(match action {
            Action::Input { input } => {
                if matches!(input.event, WindowInputEvent::Pointer { .. }) {
                    moves += 1;
                    continue;
                }
                format!("{ms} {} {:?}", of(&input.session_id), input.event)
            }
            Action::AppOffer {
                id, window, geometry, ..
            } => format!("{ms} {} offers {:?} {:?}", of(id), window.title, geometry.rect),
            Action::AppIcon { id, .. } => format!("{ms} {} icon", of(id)),
            Action::Answer { id, .. } => format!("{ms} {} answer", of(id)),
            Action::ViewerSize { id, size } => format!("{ms} {} size {size:?}", of(id)),
            Action::ViewerPlace { id, place } => format!("{ms} {} covers {}", of(id), place.covers),
            Action::AppVisibility { id, visible, focused } => {
                format!("{ms} {} visible {visible} focused {focused}", of(id))
            }
            Action::Close { id, reason } => format!("{ms} {} close {reason:?}", of(id)),
            other => format!("{ms} {other:?}"),
        });
    }
    json!({"told": lines, "moves": moves})
}

struct Pc {
    streams: Mutex<WindowStreams>,
    mac: DeviceId,
}

impl Pc {
    fn send(&self, action: &Action) {
        let sent = self.streams.lock().unwrap().send(self.mac, action);
        if let Err(error) = sent {
            println!("   not sent: {error:?} {}", action.id());
        }
    }
}

/// A window of 750 x 470 points with twice as many pixels, as the test cards are.
fn geometry() -> WindowGeometry {
    WindowGeometry {
        rect: WindowRect {
            x: 100.,
            y: 100.,
            width: 750.,
            height: 470.,
        },
        width: 1500,
        height: 940,
        revision: 1,
        rtp_timestamp: None,
    }
}

fn window(id: u32, pid: i32, name: &str, title: &str) -> WindowInfo {
    WindowInfo {
        id,
        pid,
        app_name: name.into(),
        title: title.into(),
        rect: geometry().rect,
    }
}

/// The same four test cards as in the trial of the independent windows on Windows.
fn cards() -> [Vec<&'static [u8]>; 4] {
    fn pictures(data: &'static [u8]) -> Vec<&'static [u8]> {
        let mut starts: Vec<usize> = data
            .windows(5)
            .enumerate()
            .filter_map(|(i, chunk)| (chunk == [0, 0, 0, 1, 9]).then_some(i))
            .collect();
        starts.push(data.len());
        starts.windows(2).map(|pair| &data[pair[0] + 6..pair[1]]).collect()
    }
    [
        pictures(include_bytes!("card-0.h264")),
        pictures(include_bytes!("card-1.h264")),
        pictures(include_bytes!("card-2.h264")),
        pictures(include_bytes!("card-3.h264")),
    ]
}

fn encoded(data: &[u8]) -> EncodedFrame {
    EncodedFrame {
        data: data.to_vec(),
        duration: FRAME,
        timestamp: Instant::now(),
        geometry: geometry(),
    }
}

/// A simple icon that nobody takes for Meldow's.
fn icon(colour: [u8; 3]) -> String {
    use base64::Engine;
    let picture = image::RgbaImage::from_fn(128, 128, |x, y| {
        let circle = (f64::from(x) - 64.).hypot(f64::from(y) - 52.) < 30.;
        let inside = (4..124).contains(&x) && (4..124).contains(&y);
        match (inside, circle) {
            (false, _) => image::Rgba([0; 4]),
            (true, true) => image::Rgba([255; 4]),
            (true, false) => image::Rgba([colour[0], colour[1], colour[2], 255]),
        }
    });
    let mut png = std::io::Cursor::new(Vec::new());
    picture.write_to(&mut png, image::ImageFormat::Png).unwrap();
    base64::engine::general_purpose::STANDARD.encode(png.into_inner())
}

/// One media connection with the windows of one application.
struct Connection {
    pc: Arc<Pc>,
    sender: WindowSender,
    group: u32,
    ids: Arc<Mutex<[Option<String>; 4]>>,
    live: [AtomicBool; 4],
    serial: AtomicU32,
    name: &'static str,
    colour: [u8; 3],
}

impl Connection {
    async fn open(pc: &Arc<Pc>, group: u32, name: &'static str, colour: [u8; 3]) -> Arc<Self> {
        let ids: Arc<Mutex<[Option<String>; 4]>> = Arc::default();
        let (tell, known) = (Arc::clone(pc), Arc::clone(&ids));
        let sender = WindowSender::from_encoded(
            Arc::new(move |slot: usize, geometry: WindowGeometry| {
                let id = known.lock().unwrap()[slot].clone();
                if let Some(id) = id {
                    tell.send(&Action::Geometry {
                        id,
                        geometry,
                        source_display_key: None,
                    });
                }
            }),
            Arc::new(|slot: Option<usize>, error: String| println!("   the pictures of {slot:?} ended: {error}")),
        );
        let connection = Arc::new(Self {
            pc: Arc::clone(pc),
            sender: sender.await.unwrap(),
            group,
            ids,
            live: Default::default(),
            serial: AtomicU32::new(1),
            name,
            colour,
        });
        tokio::spawn(Arc::clone(&connection).feed());
        connection
    }

    /// Offers a window. The first one of a connection carries the offer of the media.
    async fn offer(self: &Arc<Self>, slot: usize, title: &str, held: Option<f64>, first: bool) -> String {
        let serial = self.serial.fetch_add(1, Ordering::Relaxed);
        let id = format!("af{:022x}{serial:06x}a{slot}", self.group);
        self.ids.lock().unwrap()[slot] = Some(id.clone());
        let sdp = if first {
            Some(self.sender.offer().await.unwrap())
        } else {
            None
        };
        self.pc.send(&Action::AppOffer {
            id: id.clone(),
            window: window(serial, 10 + self.group as i32, self.name, title),
            geometry: geometry(),
            sdp,
            held,
        });
        self.pc.send(&Action::AppIcon {
            id: id.clone(),
            png: icon(self.colour),
        });
        if first {
            let (connection, id) = (Arc::clone(self), id.clone());
            tokio::spawn(async move {
                loop {
                    let answered = answer(&id);
                    if let Some((_, sdp)) = answered {
                        println!("   answer taken: {:?}", connection.sender.answer(sdp).await);
                        connection.live[slot].store(true, Ordering::Relaxed);
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            });
        } else {
            self.live[slot].store(true, Ordering::Relaxed);
        }
        id
    }

    fn close(&self, slot: usize) {
        self.live[slot].store(false, Ordering::Relaxed);
        let id = self.ids.lock().unwrap()[slot].take();
        if let Some(id) = id {
            self.pc.send(&Action::Close { id, reason: None });
        }
    }

    async fn feed(self: Arc<Self>) {
        let cards = cards();
        let mut tick = tokio::time::interval(FRAME);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let (mut index, mut asked) = ([0; 4], [0; 4]);
        loop {
            tick.tick().await;
            for slot in 0..4 {
                if !self.live[slot].load(Ordering::Relaxed) {
                    continue;
                }
                if let Some(stats) = self.sender.counters(slot)
                    && stats.keyframe_requests > asked[slot]
                {
                    asked[slot] = stats.keyframe_requests;
                    index[slot] = 0;
                }
                if self
                    .sender
                    .push_encoded(slot, encoded(cards[slot][index[slot]]))
                    .is_ok()
                {
                    index[slot] = (index[slot] + 1) % cards[slot].len();
                }
            }
        }
    }
}

async fn feed_display(sender: Arc<Sender>, input: EncodedInput) {
    let cards = cards();
    let card = &cards[3];
    let mut tick = tokio::time::interval(FRAME);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let (mut index, mut asked) = (0, 0);
    loop {
        tick.tick().await;
        let requests = sender.counters().keyframe_requests;
        if requests > asked {
            asked = requests;
            index = 0;
        }
        if input.push(encoded(card[index])).is_ok() {
            index = (index + 1) % card.len();
        }
    }
}

/// Which application is in front, now and a little later.
fn fronts(what: &str) {
    let mut seen = Vec::new();
    for _ in 0..4 {
        seen.push(desk("state")["front"].clone());
        pause(1000);
    }
    found(what, json!(seen));
}

/// The windows of the interface that a person sees, by number and title.
fn standing() -> std::collections::BTreeMap<String, String> {
    let state = desk("state");
    let all = state["windows"].as_array().cloned().unwrap_or_default();
    all.iter()
        .filter(|w| w["onscreen"] == true && w["layer"] == 0)
        .map(|w| {
            (
                format!("{} {}", w["n"], w["title"].as_str().unwrap_or_default()),
                w["frame"].to_string(),
            )
        })
        .collect()
}

/// The unseen screen for windows of this Mac comes and goes. What the PC shows here stays in its place.
fn steady(peer: &str) {
    let before = standing();
    let watch = |what: &str| {
        let began = Instant::now();
        let (mut last, mut steps) = (before.clone(), Vec::new());
        while began.elapsed() < Duration::from_millis(3000) {
            let now = standing();
            for (window, frame) in &now {
                if last.get(window) != Some(frame) {
                    steps.push(format!("{} ms {window}: {frame}", began.elapsed().as_millis()));
                }
            }
            last = now;
        }
        found(
            what,
            json!({"right": last == before && !before.is_empty(), "steps": steps, "before": before, "after": last, "screens": screens()}),
        );
    };
    let host = call("independent_start", json!({"peer": peer}));
    watch("nothing of the PC moves when the unseen screen comes");
    let list = call("independent_windows", Value::Null).unwrap_or_default();
    let own = |w: &&Value| {
        w["app_name"]
            .as_str()
            .is_some_and(|name| name.contains("Meldow") || name.contains("Office PC"))
    };
    let all = list.as_array().cloned().unwrap_or_default();
    found(
        "no window of Meldow is offered",
        json!({"right": !all.is_empty() && !all.iter().any(|w| own(&w)), "offered": all.iter().map(|w| json!([w["app_name"], w["title"]])).collect::<Vec<_>>()}),
    );
    let stopped = host.map(|host| call("window_share_stop", json!({"session_id": host["id"]})));
    watch("nor when it goes");
    println!("   the picker was closed: {stopped:?}");
}

async fn windows(pc: &Arc<Pc>, peer: &str) {
    // The person works in a program of this Mac.
    let letter = std::env::temp_dir().join("Letter.txt");
    std::fs::write(&letter, "Dear Sir or Madam ".repeat(60)).unwrap();
    sh(&format!("open -a TextEdit '{}'", letter.display()));
    pause(2500);
    fronts("in front before anything arrives");
    // 1. A window arrives in the person's hand, and its application was never here before.
    desk("move 700 330");
    pause(300);
    let notes = Connection::open(pc, 1, "Notes", [240, 120, 30]).await;
    let began = Instant::now();
    let first = notes.offer(0, "Shopping list", Some(0.3), true).await;
    found("held, never here before", desk("follow 0.25 6"));
    let answered = answer(&first).map(|(at, _)| since(began, at));
    found("answered", json!({"after_ms": answered}));
    pause(500);
    found("held with a picture, slowly", desk("follow 0.25 3"));
    found("held with a picture, fast", desk("follow 1.2 3"));
    found("held, at rest", desk("state"));
    picture("1-held");
    found("told while it was held", told(began));

    // 2. The person lets go.
    let let_go = Instant::now();
    pc.send(&Action::AppReleased { id: first.clone() });
    desk("move 960 420");
    pause(1500);
    found("let go", json!({"told": told(let_go), "now": desk("state")}));
    picture("2-let-go");

    // 3. Another window of it, and another application.
    notes.offer(1, "Travel plans", None, false).await;
    pause(3000);
    found("a second window of it", desk("state"));
    let preview = Connection::open(pc, 2, "Preview", [40, 120, 230]).await;
    let began = Instant::now();
    let other = preview.offer(0, "Holiday.jpg", None, true).await;
    let started = wait(8000, || runs(PREVIEW).then(Instant::now)).map(|at| since(began, at));
    pause(4000);
    let answered = answer(&other).map(|(at, _)| since(began, at));
    found(
        "another application",
        json!({"runs_after_ms": started, "answered_after_ms": answered, "now": desk("state")}),
    );
    picture("3-two-applications");
    memory("two applications with three windows");
    steady(peer);

    // The PC minimizes one. A click on it in the Dock brings back both.
    let from = Instant::now();
    pc.send(&Action::AppMinimized { id: first.clone() });
    pause(2000);
    found("minimized by the PC", json!({"told": told(from), "now": desk("state")}));
    picture("3-minimized-there");
    let from = Instant::now();
    found("a click on it in the Dock", desk(&format!("tile '{SHOPPING}'")));
    pause(2000);
    found("back from the Dock", json!({"told": told(from), "now": desk("state")}));

    // 4. Put away by the person and brought back by its icon.
    found("a click on its icon", desk(&format!("tile '{NOTES}'")));
    pause(1200);
    found("it is in front", desk("state")["front"].clone());
    found("on its title bar", desk(&format!("title '{NOTES}'")));
    pause(400);
    let from = Instant::now();
    desk("command 46");
    pause(1500);
    found(
        "minimized by the person",
        json!({"told": told(from), "now": desk("state")}),
    );
    picture("4-minimized");
    let from = Instant::now();
    desk(&format!("tile '{NOTES}'"));
    pause(1800);
    found("back by its icon", json!({"told": told(from), "now": desk("state")}));
    desk("switch");
    pause(1000);
    found("Command+Tab", desk("state")["front"].clone());
    desk("switch");
    pause(1000);
    found("Command+Tab again", desk("state")["front"].clone());

    // 5. The PC takes one back. The others must not notice it.
    let from = Instant::now();
    notes.close(1);
    pause(2000);
    found("one taken back", json!({"told": told(from), "now": desk("state")}));
    picture("5-one-taken-back");
    memory("after one closed window");

    // 6. The person ends the other application.
    let from = Instant::now();
    found(
        "a click on the icon of the other one",
        desk(&format!("tile '{PREVIEW}'")),
    );
    pause(1200);
    found(
        "the other one is in front",
        json!({"front": desk("state")["front"], "told": told(from)}),
    );
    picture("6-other-in-front");
    found("on its title bar", desk(&format!("title '{PREVIEW}'")));
    pause(400);
    let from = Instant::now();
    desk("command 12");
    let sent_back = wait(4000, || closed(from, &other));
    preview.close(0);
    let gone = wait(8000, || (!runs(PREVIEW)).then(Instant::now)).map(|at| since(from, at));
    pause(500);
    found(
        "Command+Q",
        json!({"sent_back_after_ms": sent_back, "gone_after_ms": gone, "told": told(from), "now": desk("state")}),
    );

    // 7. The last window goes, and the icon with it.
    let from = Instant::now();
    notes.close(0);
    let gone = wait(10_000, || (!runs(NOTES)).then(Instant::now)).map(|at| since(from, at));
    pause(1000);
    found("all taken back", json!({"gone_after_ms": gone, "now": desk("state")}));
    fronts("in front after the last window");

    // 8. The same application again, which is known here by now. The PC takes it back out of the hand.
    desk("move 700 330");
    let again = Connection::open(pc, 3, "Notes", [240, 120, 30]).await;
    let began = Instant::now();
    let third = again.offer(0, "Shopping list", Some(0.6), true).await;
    found("held, for the second time", desk("follow 0.25 4"));
    let answered = answer(&third).map(|(at, _)| since(began, at));
    pc.send(&Action::AppReleased { id: third.clone() });
    pause(1500);
    // One more of the same application comes in the hand, while its program is here.
    let known = desk("state")["windows"]
        .as_array()
        .map(|all| all.iter().map(|w| w["n"].to_string()).collect::<Vec<_>>().join(" "))
        .unwrap_or_default();
    desk("move 500 300");
    again.offer(1, "Travel plans", Some(0.4), false).await;
    found("held, a second one of it", desk(&format!("follow 0.25 3 {known}")));
    picture("7-second-held");
    let from = Instant::now();
    again.close(1);
    pause(1500);
    found(
        "taken back out of the hand",
        json!({"told": told(from), "now": desk("state")}),
    );
    let from = Instant::now();
    again.close(0);
    let gone = wait(10_000, || (!runs(NOTES)).then(Instant::now)).map(|at| since(from, at));
    pause(500);
    found(
        "taken back as the last one",
        json!({"answered_after_ms": answered, "gone_after_ms": gone, "now": desk("state")}),
    );
}

fn displays() -> Vec<DisplayInfo> {
    oink_display::platform_backend().unwrap().displays().unwrap()
}

fn screens() -> Value {
    let told = |d: DisplayInfo| format!("{} primary {} {:?}", d.name, d.is_primary, d.bounds);
    json!(displays().into_iter().map(told).collect::<Vec<_>>())
}

fn letter() -> Option<WindowInfo> {
    let all = capture::windows().unwrap_or_default();
    all.into_iter().find(|w| w.title.starts_with("Letter"))
}

/// A window of this Mac goes to the PC, while the PC's screen is shown here.
fn meanwhile(peer: &str) -> Option<(String, WindowInfo)> {
    let Some(window) = letter() else {
        found("no letter on this screen", json!(format!("{:?}", capture::windows())));
        return None;
    };
    let before = screens();
    // As the picker does before it can send one.
    let host = call("independent_start", json!({"peer": peer}));
    let from = Instant::now();
    let sent = call(
        "independent_send",
        json!({"peer": peer, "id": window.id, "pid": window.pid}),
    );
    let offered = wait(15_000, || {
        TOLD.lock().unwrap().iter().find_map(|(at, action)| match action {
            Action::AppOffer { id, .. } if *at >= from => Some((*at, id.clone())),
            _ => None,
        })
    });
    pause(1500);
    found(
        "a window goes over meanwhile",
        json!({
            "right": offered.is_some() && closed(from, DISPLAY).is_none(), "sent": format!("{sent:?}"),
            "offered_after_ms": offered.as_ref().map(|(at, _)| since(from, *at)), "told": told(from), "picker": format!("{host:?}"),
            "screens_before": before, "screens": screens(), "now": desk("state"),
            "sessions": call("window_share_sessions", Value::Null).unwrap_or_else(Value::String),
        }),
    );
    picture("11-meanwhile");
    offered.map(|(_, id)| (id, window))
}

/// The PC's screen arrives. Gives the name of the program that shows it.
async fn arrive(pc: &Arc<Pc>, id: &'static str) -> Option<String> {
    let tell = Arc::clone(pc);
    let (sender, input) = Sender::from_encoded(
        Arc::new(move |geometry: WindowGeometry| {
            tell.send(&Action::Geometry {
                id: id.into(),
                geometry,
                source_display_key: None,
            });
        }),
        Arc::new(|error: String| println!("   the pictures of the screen ended: {error}")),
    )
    .await
    .unwrap();
    let sender = Arc::new(sender);
    let began = Instant::now();
    pc.send(&Action::Offer {
        id: id.into(),
        window: window(77, 77, "Office PC", "Extended display"),
        geometry: geometry(),
        sdp: sender.offer().await.unwrap(),
    });
    let Some((at, sdp)) = wait(20_000, || answer(id)) else {
        found(
            "the extended display was not answered",
            json!({"told": told(began), "now": desk("state")}),
        );
        picture("6-no-answer");
        return None;
    };
    println!("   answer taken: {:?}", sender.answer(sdp).await);
    tokio::spawn(feed_display(Arc::clone(&sender), input));
    pause(4000);
    let now = desk("state");
    let name = now["windows"]
        .as_array()
        .and_then(|all| {
            all.iter()
                .find_map(|w| w["of"].as_str().filter(|of| of.contains("Office PC")))
        })
        .unwrap_or_default()
        .trim_end_matches(".app")
        .to_owned();
    found(
        "the extended display",
        json!({"answered_after_ms": since(began, at), "told": told(began), "now": now, "name": name}),
    );
    Some(name)
}

async fn display(pc: &Arc<Pc>, peer: &str) {
    let Some(name) = arrive(pc, DISPLAY).await else {
        return;
    };
    picture("6-display");
    memory("the extended display");

    let from = Instant::now();
    found(
        "its button for full screen",
        desk(&format!("button '{name}' 'Full screen'")),
    );
    let full = wait(6000, || covers(from, true));
    pause(1500);
    found(
        "full screen",
        json!({"covers_after_ms": full, "told": told(from), "now": desk("state")}),
    );
    picture("7-full-screen");

    // The bar comes up at the lower edge.
    desk("edge");
    pause(1200);
    picture("8-bar");
    let from = Instant::now();
    found("its button to minimize", desk(&format!("button '{name}' 'Minimize'")));
    pause(2500);
    found(
        "minimized out of full screen",
        json!({"uncovered_after_ms": covers(from, false), "told": told(from), "now": desk("state")}),
    );
    picture("9-minimized");
    let from = Instant::now();
    found("a click on its icon", desk(&format!("tile '{name}'")));
    let back = wait(8000, || covers(from, true));
    pause(1500);
    found(
        "back in full screen",
        json!({"covers_after_ms": back, "told": told(from), "now": desk("state")}),
    );
    picture("10-back");
    let from = Instant::now();
    desk("switch");
    pause(1500);
    found(
        "Command+Tab out of full screen",
        json!({"told": told(from), "front": desk("state")["front"]}),
    );
    picture("11-tab");
    let given = meanwhile(peer);
    let from = Instant::now();
    desk("switch");
    pause(2000);
    found("Command+Tab back", json!({"told": told(from), "now": desk("state")}));
    picture("12-tab-back");
    if let Some((id, window)) = given {
        let from = Instant::now();
        pc.send(&Action::Close { id, reason: None });
        pause(3000);
        let now = capture::windows().unwrap_or_default();
        let now = now.into_iter().find(|w| w.id == window.id).map(|w| w.rect);
        found(
            "the PC sends the window back",
            json!({
                "before": format!("{:?}", window.rect), "after": format!("{now:?}"), "told": told(from),
                "screens": screens(), "now": desk("state"),
                "sessions": call("window_share_sessions", Value::Null).unwrap_or_else(Value::String),
            }),
        );
        picture("12-back-home");
        let all = call("window_share_sessions", Value::Null).unwrap_or_default();
        let picker = all.as_array().and_then(|all| {
            let desk = |s: &&Value| s["direction"] == "source" && s["source_window"]["id"] == u32::MAX;
            all.iter().find(desk).map(|s| s["id"].clone())
        });
        let stopped = picker.map(|id| call("window_share_stop", json!({"session_id": id})));
        let gone = wait(8000, || (displays().len() == 1).then_some(()));
        found(
            "the picker is closed",
            json!({"right": gone.is_some(), "stopped": format!("{stopped:?}")}),
        );
    }

    let from = Instant::now();
    pc.send(&Action::Close {
        id: DISPLAY.into(),
        reason: None,
    });
    pause(2000);
    found("the PC ends it", json!({"runs": runs(&name), "now": desk("state")}));
    picture("13-ended");
    found("its last button", desk(&format!("button '{name}' 'Close'")));
    let gone = wait(8000, || (!runs(&name)).then(Instant::now)).map(|at| since(from, at));
    pause(500);
    found(
        "closed by the person",
        json!({"gone_after_ms": gone, "now": desk("state")}),
    );
}

/// The mouse and the keyboard of this Mac, with the steps that real ones report.
struct Hand {
    at: Point,
    screens: Vec<Rect>,
}

impl Hand {
    fn new() -> Self {
        Self {
            at: Self::here(),
            screens: displays().into_iter().map(|d| d.bounds).collect(),
        }
    }

    fn here() -> Point {
        let at = CGEvent::location(CGEvent::new(None).as_deref());
        Point::new(at.x, at.y)
    }

    fn mouse(&mut self, ty: CGEventType, dx: f64, dy: f64) {
        let to = Point::new(self.at.x + dx, self.at.y + dy);
        let on = |p: Point| {
            let holds = |s: &&Rect| p.x >= s.x && p.x < s.x + s.w && p.y >= s.y && p.y < s.y + s.h;
            self.screens.iter().find(holds).copied()
        };
        self.at = if on(to).is_some() {
            to
        } else {
            let s = on(self.at).unwrap_or(self.screens[0]);
            Point::new(to.x.clamp(s.x, s.x + s.w - 1.), to.y.clamp(s.y, s.y + s.h - 1.))
        };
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

    fn command(&self, pressed: bool) {
        let source = CGEventSource::new(CGEventSourceStateID::HIDSystemState);
        let event = CGEvent::new_keyboard_event(source.as_deref(), LEFT_COMMAND, pressed).unwrap();
        CGEvent::set_flags(Some(&event), CGEventFlags(if pressed { 0x10_0008 } else { 0 }));
        CGEvent::post(CGEventTapLocation::HIDEventTap, Some(&event));
        pause(8);
    }

    fn go(&mut self, ty: CGEventType, to: Point) {
        for _ in 0..1000 {
            let (dx, dy) = (to.x - self.at.x, to.y - self.at.y);
            let far = dx.hypot(dy);
            if far < 0.5 {
                return;
            }
            let part = (14. / far).min(1.);
            self.mouse(ty, dx * part, dy * part);
        }
        println!("   the mouse does not get to {to:?}, it is at {:?}", self.at);
    }
}

/// The PC has to stand to the right of the outer monitor, as on the person's desk, and to end
/// with it at the bottom. Gives the height on that monitor in the middle of the edge that both
/// have in common.
fn beside(outer: &DisplayInfo, own: &str, pc: &str) -> f64 {
    let number = |s: &Value, a: &str, b: &str| s[a][b].as_f64().unwrap_or_default();
    let mut height = outer.bounds.y + outer.bounds.h / 2.;
    for _ in 0..3 {
        let layout = call("layout", Value::Null).unwrap();
        let all = layout["geometry"]["screens"].as_array().cloned().unwrap_or_default();
        let edge = all
            .iter()
            .find(|s| s["key"]["device"] == own && s["key"]["display"] == outer.key.as_str());
        let (Some(edge), Some(there)) = (edge, all.iter().find(|s| s["key"]["device"] == pc)) else {
            println!("   the canvas has no such screens: {layout}");
            return height;
        };
        let gap = number(there, "origin", "x") - number(edge, "origin", "x") - number(edge, "size", "w");
        let (top, tall) = (number(edge, "origin", "y"), number(edge, "size", "h"));
        let (their_top, their_tall) = (number(there, "origin", "y"), number(there, "size", "h"));
        let below = their_top + their_tall - top - tall;
        let common = (top.max(their_top), (top + tall).min(their_top + their_tall));
        println!("   the PC stands {gap} right of the outer monitor, ends {below} lower, common edge {common:?}");
        if common.1 > common.0 {
            height = outer.bounds.y + outer.bounds.h * ((common.0 + common.1) / 2. - top) / tall;
        }
        if (-0.001..0.05).contains(&gap) && common.1 - common.0 > tall / 2. {
            break;
        }
        let delta = json!({"x": 0.0146 - gap, "y": -below});
        let moved = call("move_device", json!({"device": pc, "delta": delta}));
        println!("   moved there: {}", moved.is_ok());
        pause(1500);
    }
    height
}

fn offer(from: Instant) -> Option<(Instant, String, WindowGeometry, Option<String>)> {
    TOLD.lock().unwrap().iter().find_map(|(at, action)| match action {
        Action::AppOffer { id, geometry, sdp, .. } if *at >= from => Some((*at, id.clone(), *geometry, sdp.clone())),
        _ => None,
    })
}

/// The PC takes a window of this Mac and counts its pictures.
async fn take_over(
    pc: &Arc<Pc>,
    id: &str,
    geometry: WindowGeometry,
    sdp: &str,
    count: &Arc<AtomicU32>,
) -> Option<WindowReceiver> {
    let ended = Arc::new(|error: String| println!("   the receiver ended: {error}"));
    let (receiver, answer) = match WindowReceiver::answer(sdp, ended).await {
        Ok(answered) => answered,
        Err(error) => {
            println!("   no answer to the offer: {error:#}");
            return None;
        }
    };
    pc.send(&Action::Answer {
        id: id.into(),
        sdp: answer,
    });
    pc.send(&Action::ViewerSize {
        id: id.into(),
        size: ViewerSize {
            width: geometry.rect.width as u32,
            height: geometry.rect.height as u32,
            scale: 1.,
            refresh_hz: 60,
        },
    });
    let counter = Arc::clone(count);
    let on_frame = Arc::new(move |_: ReceivedFrame| {
        counter.fetch_add(1, Ordering::Relaxed);
    });
    let track = receiver.attach(independent_slot(id)?, None, on_frame).ok()?;
    let id = id.to_owned();
    tokio::spawn(async move {
        // The first anchor opens the gate. The track ends with this task.
        loop {
            let anchor = TOLD.lock().unwrap().iter().find_map(|(_, action)| match action {
                Action::Geometry { id: of, geometry, .. } if *of == id => geometry.rtp_timestamp,
                _ => None,
            });
            if let Some(anchor) = anchor {
                track.update_anchor(anchor);
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    });
    Some(receiver)
}

async fn monitors(pc: &Arc<Pc>, a: &Dev, own: &str) {
    println!("== two monitors");
    let mut monitor = std::process::Command::new(std::env::var_os("TRIAL_MONITOR").unwrap())
        .spawn()
        .unwrap();
    let two = wait(10_000, || (displays().len() == 2).then_some(()));
    pause(2000);
    // As on the person's desk: right of the main screen and level with it at the bottom.
    println!(
        "   {}",
        sh(&format!("'{}' place 1920 180", std::env::var("TRIAL_MONITOR").unwrap()))
    );
    pause(2500);
    found(
        "a second monitor",
        json!({"right": two.is_some(), "screens": screens()}),
    );
    if two.is_some() {
        across(pc, a, own).await;
        pushed(&a.node.id().to_hex());
    }
    let _ = monitor.kill();
    let _ = monitor.wait();
    let gone = wait(10_000, || (displays().len() == 1).then_some(()));
    pause(1500);
    found(
        "the second monitor is gone",
        json!({"right": gone.is_some(), "screens": screens(), "now": desk("state")}),
    );
}

/// The system has once put the unseen screen between the two monitors and remembers it. When that
/// screen comes again the person's monitors stay where they are, and what stands on them too.
fn pushed(peer: &str) {
    println!("== the system knows another arrangement with the unseen screen");
    let tool = std::env::var("TRIAL_MONITOR").unwrap();
    let outer = || {
        displays()
            .into_iter()
            .find(|d| d.name == "Office Monitor")
            .map(|d| d.bounds)
    };
    let (Some(window), Some(stood)) = (letter(), outer()) else {
        found("no letter or no monitor", screens());
        return;
    };
    let at = WindowRect {
        x: stood.x + 200.,
        y: stood.y + 120.,
        width: 640.,
        height: 420.,
    };
    println!("   on the outer monitor: {}", capture::restore_window(&window, at));
    pause(900);
    let at = letter().map(|w| w.rect);
    let watch = |what: &str, displays_now: usize, letter_stays: bool| {
        let began = Instant::now();
        let mut steps = vec![(0, outer(), letter().map(|w| w.rect))];
        while began.elapsed() < Duration::from_millis(3000) {
            let now = (began.elapsed().as_millis(), outer(), letter().map(|w| w.rect));
            if steps.last().is_none_or(|last| (last.1, last.2) != (now.1, now.2)) {
                steps.push(now);
            }
            pause(40);
        }
        let (_, monitor, letter) = steps.last().unwrap();
        found(
            what,
            json!({
                "right": *monitor == Some(stood) && (*letter == at || !letter_stays) && displays().len() == displays_now,
                "screens": screens(), "letter_stays": *letter == at,
                "steps": steps.iter().map(|step| format!("{step:?}")).collect::<Vec<_>>(),
            }),
        );
    };
    let look = |what: &str, displays_now: usize| watch(what, displays_now, true);
    let start = || call("independent_start", json!({"peer": peer}));
    let stop = |host: Result<Value, String>| {
        let stopped = host.map(|host| call("window_share_stop", json!({"session_id": host["id"]})));
        println!("   stopped: {:?}", stopped.map(|s| s.is_ok()));
        wait(8000, || (displays().len() == 2).then_some(()));
    };
    let host = start();
    look("two monitors stay when the unseen screen comes", 3);
    println!("   {}", sh(&format!("'{tool}' between")));
    pause(2500);
    println!("   by now {}", screens());
    stop(host);
    look("they are back when it goes", 2);
    for round in 1..=2 {
        let host = start();
        look(&format!("they stay although the system knows other places, {round}"), 3);
        pictures(&format!("30-pushed-{round}"));
        stop(host);
        look(&format!("and when it goes again, {round}"), 2);
    }
    // The extended display of this Mac as well. Nobody answers here, where it stands is enough. Other windows
    // may move with it.
    let host = call("window_share_start", json!({"peer": peer}));
    println!(
        "   the extended display: {:?}",
        host.as_ref().map(|s| s["state"].clone())
    );
    watch("they stay when the extended display comes", 3, false);
    pictures("31-extended");
    stop(host);
    watch("and when that goes", 2, false);
}

/// The second monitor stands elsewhere while the unseen screen is there, and goes back when that
/// screen goes. What stands on it goes along, every time.
/// The papers of the trial, each with its place.
fn papers() -> Vec<(String, WindowInfo)> {
    let all = capture::windows().unwrap_or_default();
    let mut papers: Vec<_> = all
        .into_iter()
        .filter(|w| w.title.starts_with("Letter"))
        .map(|w| (w.title.split(['.', ' ']).next().unwrap().to_string(), w))
        .collect();
    papers.sort_by(|a, b| a.0.cmp(&b.0));
    papers
}

fn rounds(peer: &str) {
    println!("== the monitor moves when the unseen screen goes");
    let tool = std::env::var("TRIAL_MONITOR").unwrap();
    for n in 10..22 {
        let paper = std::env::temp_dir().join(format!("Letter{n}.txt"));
        std::fs::write(&paper, "Dear reader,\n").unwrap();
        sh(&format!("open -a TextEdit '{}'", paper.display()));
    }
    let mut monitor = std::process::Command::new(&tool).spawn().unwrap();
    let two = wait(10_000, || (displays().len() == 2).then_some(()));
    pause(2000);
    println!("   {}", sh(&format!("'{tool}' place 1920 180")));
    pause(2500);
    println!("   a second monitor: {} {}", two.is_some(), screens());
    let outer = || {
        displays()
            .into_iter()
            .find(|d| d.name == "Office Monitor")
            .map(|d| d.bounds)
    };
    let Some(stood) = outer() else {
        found("no monitor", screens());
        return;
    };
    // In steps, so that no window hides another one.
    let at = |index: usize| WindowRect {
        x: stood.x + 40. + 30. * index as f64,
        y: stood.y + 40. + 26. * index as f64,
        width: 640.,
        height: 420.,
    };
    println!("   {} papers", papers().len());
    for round in 1..=10 {
        let put = papers()
            .iter()
            .enumerate()
            .filter(|(index, (_, w))| capture::restore_window(w, at(*index)))
            .count();
        pause(600);
        let wanted: Vec<_> = papers().into_iter().map(|(name, w)| (name, w.rect)).collect();
        let host = call("independent_start", json!({"peer": peer}));
        pause(1200);
        println!("   {put} {}", sh(&format!("'{tool}' between")));
        pause(1800);
        let along = papers()
            .iter()
            .filter(|(name, w)| wanted.iter().any(|(n, r)| n == name && *r != w.rect))
            .count();
        println!("   {round}: the monitor at {:?}, {along} papers moved with it", outer());
        let stopped = host.map(|host| call("window_share_stop", json!({"session_id": host["id"]})));
        let began = Instant::now();
        let mut steps = vec![(0, outer())];
        while began.elapsed() < Duration::from_millis(3600) {
            let now = (began.elapsed().as_millis(), outer());
            if steps.last().is_none_or(|last| last.1 != now.1) {
                steps.push(now);
            }
            pause(20);
        }
        let there = papers();
        let astray: Vec<_> = wanted
            .iter()
            .filter_map(|(name, rect)| {
                let now = there.iter().find(|(n, _)| n == name).map(|(_, w)| w.rect);
                (now != Some(*rect)).then(|| format!("{name} {rect:?} now {now:?}"))
            })
            .collect();
        found(
            &format!("the letters go along with the monitor, {round}"),
            json!({
                "right": outer() == Some(stood) && astray.is_empty() && wanted.len() == 12,
                "letters": wanted.len(), "stopped": stopped.map(|s| s.is_ok()).unwrap_or(false), "astray": astray,
                "monitor": steps.iter().map(|step| format!("{step:?}")).collect::<Vec<_>>(),
            }),
        );
    }
    let _ = monitor.kill();
    let _ = monitor.wait();
    pause(1500);
}

/// As on the person's desk: the PC's screen fills the outer monitor, the PC itself stands to its
/// right, and a window of the inner screen is dragged across the picture to the PC.
async fn across(pc: &Arc<Pc>, a: &Dev, own: &str) {
    let Some(name) = arrive(pc, SECOND).await else {
        return;
    };
    let outer = displays().into_iter().find(|d| !d.is_primary).unwrap();
    let edge = outer.bounds;
    desk(&format!("place '{name}' {} {}", edge.x + 150., edge.y + 90.));
    pause(1500);
    let from = Instant::now();
    found(
        "its button for full screen, on the outer monitor",
        desk(&format!("button '{name}' 'Full screen'")),
    );
    let full = wait(6000, || covers(from, true));
    pause(2000);
    let height = beside(&outer, own, &a.node.id().to_hex());
    found(
        "the PC's screen fills the outer monitor",
        json!({
            "right": full.is_some(), "covers_after_ms": full, "monitor": outer.key, "height": height, "told": told(from),
            "now": desk("state"),
        }),
    );
    pictures("20-outer");

    // The person's first wish: from the picture straight on to the PC itself, and back.
    let mut hand = Hand::new();
    let middle = Point::new(edge.x + edge.w / 2., edge.y + edge.h / 2.);
    hand.go(CGEventType::MouseMoved, middle);
    pause(400);
    a.input.take_injected();
    let from = Instant::now();
    hand.go(CGEventType::MouseMoved, Point::new(edge.x + edge.w - 1., height));
    for _ in 0..45 {
        hand.mouse(CGEventType::MouseMoved, 8., 0.);
    }
    let over = wait(1500, || (!a.input.injected().is_empty()).then(Instant::now));
    let landed = a.input.cursor_position();
    for _ in 0..60 {
        hand.mouse(CGEventType::MouseMoved, -20., 0.);
    }
    pause(400);
    let back = Hand::here();
    found(
        "the pointer goes from the picture to the PC and back",
        json!({
            "right": over.is_some() && edge.contains(back), "over_ms": over.map(|at| since(from, at)),
            "landed": format!("{landed:?}"), "back_at": format!("{back:?}"), "told": told(from)["moves"],
        }),
    );

    let Some(window) = letter() else {
        found("no letter to drag", json!(format!("{:?}", capture::windows())));
        return;
    };
    let _ = capture::activate_window(&window);
    pause(900);
    let before = letter().map_or(window.rect, |w| w.rect);
    hand.at = Hand::here();
    a.input.take_injected();
    let from = Instant::now();
    let title = Point::new(before.x + before.width * 0.6, before.y + 14.);
    hand.go(CGEventType::MouseMoved, title);
    pause(150);
    hand.mouse(CGEventType::LeftMouseDown, 0., 0.);
    pause(90);
    hand.go(CGEventType::LeftMouseDragged, middle);
    pause(700);
    let place = || format!("{:?}", letter().map(|w| w.rect));
    let over_the_picture = place();
    pictures("21-over-the-picture");
    hand.go(CGEventType::LeftMouseDragged, Point::new(edge.x + edge.w - 1., height));
    let at_the_edge = place();
    for _ in 0..45 {
        hand.mouse(CGEventType::LeftMouseDragged, 8., 0.);
    }
    let on_the_way = told(from);
    let began = Instant::now();
    hand.command(true);
    // A pointer that arrives is put to its place together with the change of the mode.
    let crossed = wait(1500, || {
        matches!(a.input.mode(), Some(CaptureMode::Local)).then(Instant::now)
    });
    let offered = wait(8000, || offer(began));
    let held = TOLD.lock().unwrap().iter().find_map(|(at, action)| match action {
        Action::AppOffer { held, .. } if *at >= began => Some(*held),
        _ => None,
    });
    let count = Arc::new(AtomicU32::new(0));
    let receiver = match &offered {
        Some((_, id, geometry, Some(sdp))) => take_over(pc, id, *geometry, sdp, &count).await,
        _ => None,
    };
    // The person goes on moving over there.
    for _ in 0..70 {
        hand.mouse(CGEventType::LeftMouseDragged, 3., 2.);
        pause(20);
    }
    pictures("22-held");
    let let_go = Instant::now();
    hand.mouse(CGEventType::LeftMouseUp, 0., 0.);
    hand.command(false);
    let released = wait(3000, || {
        let told = TOLD.lock().unwrap();
        let mut later = told.iter().filter(|(at, _)| *at >= let_go);
        later
            .find(|(_, action)| matches!(action, Action::AppReleased { .. }))
            .map(|(at, _)| since(let_go, *at))
    });
    pause(3000);
    let survives = closed(from, SECOND).is_none() && covers(from, false).is_none();
    found(
        "a window is dragged across the PC's picture to the PC",
        json!({
            "right": crossed.is_some() && offered.is_some() && released.is_some() && survives && count.load(Ordering::Relaxed) > 0,
            "before": format!("{before:?}"), "over_the_picture": over_the_picture, "at_the_edge": at_the_edge,
            "on_the_way": on_the_way, "pointer_over_ms": crossed.map(|at| since(began, at)), "held": held,
            "offered_ms": offered.as_ref().map(|(at, ..)| since(began, *at)), "released_ms": released,
            "pictures": count.load(Ordering::Relaxed), "the_picture_survives": survives, "told": told(began),
            "window": place(), "screens": screens(), "now": desk("state"),
        }),
    );
    pictures("23-over-there");

    // The pointer comes back onto the outer monitor, and the PC's picture takes a click there.
    hand.at = Hand::here();
    println!(
        "   over there the pointer is at {:?}, mode {:?}",
        a.input.cursor_position(),
        a.input.mode()
    );
    for _ in 0..12 {
        hand.mouse(CGEventType::MouseMoved, 0., -20.);
    }
    println!("   higher up it is at {:?}", a.input.cursor_position());
    let mut steps = 0;
    while matches!(a.input.mode(), Some(CaptureMode::Local)) && steps < 120 {
        hand.mouse(CGEventType::MouseMoved, -20., 0.);
        steps += 1;
    }
    pause(600);
    println!(
        "   after {steps} steps to the left: {:?}, mode {:?}",
        a.input.cursor_position(),
        a.input.mode()
    );
    let back = Hand::here();
    let from = Instant::now();
    desk(&format!("click {} {}", middle.x, middle.y));
    pause(1500);
    found(
        "a click in the PC's picture afterwards",
        json!({"pointer_back_at": format!("{back:?}"), "told": told(from), "front": desk("state")["front"]}),
    );
    if let Some((_, id, ..)) = &offered {
        let from = Instant::now();
        pc.send(&Action::Close {
            id: id.clone(),
            reason: None,
        });
        // It returns up to one step of the hand beside its place.
        let home = wait(6000, || {
            let now = letter()?.rect;
            ((now.x - before.x).abs() < 30. && (now.y - before.y).abs() < 30.).then(|| since(from, Instant::now()))
        });
        pause(1500);
        let survives = closed(from, SECOND).is_none() && covers(from, false).is_none();
        found(
            "the window comes home",
            json!({
                "right": home.is_some() && survives, "home_after_ms": home, "window": place(), "the_picture_survives": survives,
                "told": told(from), "screens": screens(), "now": desk("state"),
            }),
        );
        pictures("24-home");
    }
    drop(receiver);
    pc.send(&Action::Close {
        id: SECOND.into(),
        reason: None,
    });
    pause(2000);
    found("its last button", desk(&format!("button '{name}' 'Close'")));
    let gone = wait(8000, || (!runs(&name)).then_some(()));
    found("the PC's screen is closed", json!({"right": gone.is_some()}));
}

/// A node that says it runs on Windows.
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
        displays: vec![super::display(name)],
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
#[ignore = "shows windows on this Mac"]
async fn windows_of_a_pc() {
    let a = stand_in("Office PC").await;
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
    picture("0-request");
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

    let mac = device.0;
    let links = a.node.links().unwrap();
    wait_for("the link to the Mac", 30., || {
        links
            .links()
            .by_peer(mac)
            .is_some_and(|l| l.state == oink_network::link::LinkState::Ready)
    })
    .await;
    pause(2000);
    let table = links.links();
    let link = table.by_peer(mac).unwrap().link;
    drop(table);
    let mut streams = WindowStreams::new(links, a.node.link_config().unwrap(), Os::Windows);
    streams.link_ready(link, mac);
    wait_for("a Mac that can show windows", 30., || streams.independent(mac, true)).await;
    let pc = Arc::new(Pc {
        streams: Mutex::new(streams),
        mac,
    });
    pause(1500);
    found("at rest", desk("state"));
    picture("0-rest");
    memory("at rest");

    let parts = std::env::var("TRIAL_PARTS").unwrap_or_default();
    if parts.contains("windows") {
        windows(&pc, &a.node.id().to_hex()).await;
    }
    if parts.contains("display") {
        display(&pc, &a.node.id().to_hex()).await;
    }
    if parts.contains("monitors") {
        monitors(&pc, &a, &mac.to_hex()).await;
    }
    if parts.contains("rounds") {
        rounds(&a.node.id().to_hex());
    }
    pause(1000);
    found("at the end", desk("state"));
    picture("14-end");
    memory("at the end");
    a.node.shutdown().await;
}
