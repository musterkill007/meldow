//! An AI program on one computer sees and operates the screen of another one. `request` asks,
//! `start` answers; one Low operation carries the actions and the picture taken after the last one.

use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use base64::Engine;
use oink_foundation::display::DisplayInfo;
use oink_foundation::input::{InjectEvent, KeyCode, MouseButton, ScrollPhase, ScrollUnit};
use oink_foundation::transfer::LowOptions;
use oink_foundation::{Point, Rect};
use oink_input::{InputBackend, InputError, PermissionState, computer_use as native};
use oink_network::link::{InboundLow, LinkState, LowError, ModuleEvent, ModulePort};
use oink_protocol::frame::{StreamCode, StreamKind};
use oink_protocol::v1::{Message, RawValue as V, dto, schema::WireDto};
use oink_routing::hotkey::single_key;
use serde::{Deserialize, Serialize};

use crate::api::{AgentApi, ApiError, ApiEvent, ApiResult, DeviceKey};
use crate::node::Node;

pub(crate) const CAPABILITY: &str = "meldow.computer-use/1";
/// The screen has come to rest once it looks the same for this long,
const CALM: Duration = Duration::from_millis(300);
/// but a program may take this long to show anything at all,
const REACTION: Duration = Duration::from_millis(800);
/// and a video or a spinner never rests.
const RESTLESS: Duration = Duration::from_secs(2);
/// Some programs write a long text slowly.
const PER_CHARACTER: Duration = Duration::from_millis(10);
/// No further action begins after this time, so that the picture arrives within `TIMEOUT`.
const BUDGET: Duration = Duration::from_secs(15);
/// Shorter than the 30 seconds a local caller waits.
const TIMEOUT: Duration = Duration::from_secs(25);
/// Turning the switch off takes effect only between actions, so a text must not take long.
/// A Mac types it key by key, and a pause or a locked screen cuts it short.
const TEXT_MAX: usize = 500;
/// More keys than a keyboard reports at once are a mistake, and thousands would keep this computer busy.
const KEYS_MAX: usize = 6;
/// The keys that open something for typed text, and what `native::front` calls its kind once
/// it is there: the Start menu, its search and the Run dialog on Windows, Spotlight on a Mac.
const MENUS: &[(&str, &str)] = if cfg!(windows) {
    &[
        ("win", "Windows.UI.Core.CoreWindow"),
        ("win+s", "Windows.UI.Core.CoreWindow"),
        ("win+r", "#32770"),
    ]
} else {
    &[("cmd+space", "com.apple.Spotlight")]
};
/// Below 4 MiB in total, an operation does not wait for running file transfers.
const OPTIONS: LowOptions = LowOptions {
    send_max: 128 * 1024,
    receive_max: 3584 * 1024,
    operation_max: 3712 * 1024,
};

/// `[x, y]` in pixels of the full picture of a screen.
type Position = [f64; 2];

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Operation {
    /// May be left out while only one other computer is reachable.
    pub device: Option<DeviceKey>,
    /// `DisplayInfo::key`; the primary screen when left out.
    pub screen: Option<String>,
    /// Carried out one after the other.
    pub actions: Vec<Action>,
}

/// In the words of Claude's own computer use tool.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum Action {
    Screenshot,
    /// The part of the screen the picture shows, if this is the last action: left, top, right, bottom.
    Zoom {
        region: [f64; 4],
    },
    MouseMove {
        coordinate: Position,
    },
    LeftClick(Click),
    RightClick(Click),
    MiddleClick(Click),
    DoubleClick(Click),
    TripleClick(Click),
    LeftClickDrag {
        start_coordinate: Position,
        coordinate: Position,
    },
    Scroll {
        coordinate: Position,
        scroll_direction: Direction,
        scroll_amount: u32,
        #[serde(default)]
        text: String,
    },
    Type {
        text: String,
    },
    Key {
        text: String,
    },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Click {
    pub coordinate: Position,
    /// Keys held down meanwhile, such as `ctrl`.
    #[serde(default)]
    pub text: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Direction {
    Up,
    Down,
    Left,
    Right,
}

/// Sends the actions to another computer. Returns the picture it answers with, as Base64 text.
pub(crate) async fn request(node: Node, operation: Operation) -> ApiResult<String> {
    let failed = |message: &str| ApiError::Unavailable {
        message: message.into(),
    };
    let members = node.group()?.members;
    let mut found = members.iter().filter(|m| {
        let chosen = operation.device.is_none_or(|device| device == m.device.id);
        chosen && !m.is_self && m.reachable
    });
    let (Some(peer), None) = (found.next(), found.next()) else {
        return Err(failed("`device` must name one reachable computer from `devices`"));
    };
    send(&node, peer.device.id, &operation)
        .await
        .map_err(|error| failed(&error))
}

pub(crate) async fn send(node: &Node, peer: DeviceKey, operation: &Operation) -> Result<String, String> {
    if node.fully_paused() {
        return Err("sharing is paused on this computer".into());
    }
    let links = node.links().map_err(|error| error.to_string())?;
    let table = links.links();
    let entry = table
        .by_peer(peer.0)
        .filter(|entry| entry.state == LinkState::Ready && entry.agreement.contains(CAPABILITY))
        .ok_or("that computer is not connected or needs a newer Meldow")?;
    let action = serde_json::to_vec(operation).map_err(|error| error.to_string())?;
    let request =
        dto::ComputerUseRequest::from_raw([(1, V::Bytes(action))].into()).map_err(|_| "the text is too long")?;
    let exchange = async {
        let mut stream = links.open_low(entry.link, StreamKind::ComputerUse, OPTIONS).await?;
        stream.send(&Message::ComputerUseRequest(request)).await?;
        stream.finish();
        let reply = stream.recv().await?;
        let _ = stream.recv().await;
        Ok::<_, LowError>(reply)
    };
    match tokio::time::timeout(TIMEOUT, exchange).await {
        Ok(Ok(Some(Message::ComputerUseReply(reply)))) => match (reply.image(), reply.error()) {
            (Ok(Some(image)), _) => Ok(base64::engine::general_purpose::STANDARD.encode(image.0)),
            (_, Ok(Some(error))) => Err(error.0),
            _ => Err("that computer sent an unreadable answer".into()),
        },
        Ok(Err(error)) => Err(error.to_string()),
        _ => Err("that computer did not answer".into()),
    }
}

pub(crate) fn start(node: Node, mut port: ModulePort) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        while let Some(event) = port.next().await {
            match event {
                // One at a time: the next actions build on the picture of these.
                ModuleEvent::InboundLow(mut operation) => {
                    let reply = match answer(&node, &operation).await {
                        Ok(picture) => (1, V::Bytes(picture)),
                        Err(error) => (2, V::Text(error.chars().take(250).collect())),
                    };
                    if let Ok(reply) = dto::ComputerUseReply::from_raw([reply].into()) {
                        // Apart from this loop: a computer that is slow to take its answer must
                        // not keep the others waiting.
                        tokio::spawn(tokio::time::timeout(TIMEOUT, async move {
                            let _ = operation.stream.send(&Message::ComputerUseReply(reply)).await;
                            operation.stream.finish();
                            let _ = operation.stream.recv().await;
                        }));
                    }
                }
                ModuleEvent::Inbound(stream) => stream.reject(StreamCode::Unsupported),
                _ => {}
            }
        }
    })
}

impl Node {
    /// Whether the user lets AI programs on paired computers operate this one.
    pub(crate) fn computer_use(&self) -> bool {
        self.computer_use_turns() % 2 == 1
    }

    /// Odd while that switch is on. Goes up whenever it is turned, and whenever it is turned
    /// off while it is off, so that what was asked for or let in at one count ends at the next.
    pub(crate) fn computer_use_turns(&self) -> u64 {
        self.inner.computer_use.load(Ordering::Relaxed)
    }

    /// Turns the switch on unless it was turned off since `asked`, the count when the person
    /// asked for it: a locked screen or a later edit has the last word. Tells whether it is on.
    pub(crate) fn allow_computer_use(&self, asked: u64) -> bool {
        let (same, turns) = (Ordering::Relaxed, &self.inner.computer_use);
        let on = turns.compare_exchange(asked, asked | 1, same, same).is_ok();
        if on && asked.is_multiple_of(2) {
            self.emit(ApiEvent::InputSettings(crate::agent_api::input_settings(self)));
        }
        on
    }

    /// Turns the switch off, and tells the interface if it was on.
    pub(crate) fn forbid_computer_use(&self) {
        let (same, turns) = (Ordering::Relaxed, &self.inner.computer_use);
        if turns.update(same, same, |turns| (turns | 1) + 1) % 2 == 1 {
            self.emit(ApiEvent::InputSettings(crate::agent_api::input_settings(self)));
        }
    }
}

/// What the person at this computer allows from now on, to be asked again and again while
/// actions are carried out. They end once the switch was turned or sharing was paused, even if
/// it was put back at once: `sharing` tells whether the connection they came over still stands.
pub(crate) fn permission(
    node: &Node,
    sharing: impl Fn() -> bool + Send + 'static,
) -> impl Fn() -> Result<(), String> + Send + 'static {
    let (node, session) = (node.clone(), node.input_backend().clone());
    let turned = move || (node.computer_use_turns(), node.pause_revision(), node.fully_paused());
    let admitted = turned();
    move || {
        let (switch, pause, paused) = turned();
        if switch % 2 == 0 || switch != admitted.0 {
            Err("the user has to turn on \"Let AI operate this computer\" in the settings of Meldow there".to_string())
        } else if paused || pause != admitted.1 || !sharing() {
            Err("sharing is paused there".to_string())
        } else {
            // The switch goes off only a moment after the screen was locked.
            match session.session_locked_now() {
                Some(false) => Ok(()),
                Some(true) => Err("that computer is locked".to_string()),
                None => Err("Meldow there cannot tell whether that computer is locked".to_string()),
            }
        }
    }
}

async fn answer(node: &Node, inbound: &InboundLow) -> Result<Vec<u8>, String> {
    let Message::ComputerUseRequest(request) = &inbound.first else {
        return Err("unexpected message".into());
    };
    let (input, sharing) = (node.input_backend().clone(), inbound.stream.effect_validity());
    let allowed = permission(node, move || sharing());
    allowed()?;
    // A Mac drops the input of a program without this permission, and says nothing.
    let granted = input.permissions().accessibility;
    if !matches!(granted, PermissionState::Granted | PermissionState::NotApplicable) {
        return Err("the user has to give Meldow there the permission for keyboard and mouse control".into());
    }
    let action = request.action().map_err(|error| error.to_string())?;
    let operation: Operation = serde_json::from_slice(&action.0).map_err(|error| error.to_string())?;
    let displays = node.current_displays().map_err(|error| error.to_string())?;
    tokio::task::spawn_blocking(move || perform(&operation, &displays, &*input, &allowed))
        .await
        .map_err(|error| error.to_string())?
}

/// `allowed` is asked again before every action, and before and after the picture.
fn perform(
    Operation { screen, actions, .. }: &Operation,
    displays: &[DisplayInfo],
    input: &dyn InputBackend,
    allowed: &dyn Fn() -> Result<(), String>,
) -> Result<Vec<u8>, String> {
    let display = displays
        .iter()
        .find(|display| screen.as_ref().map_or(display.is_primary, |key| *key == display.key))
        .ok_or("`screen` must be a key from `devices`")?;
    let screen = display.bounds;
    // A zoom is made from the pixels of the screen, and a Mac has more of them than its desktop has units.
    let (area, sharper) = match actions.last() {
        Some(Action::Zoom {
            region: [left, top, right, bottom],
        }) => {
            let from = on_desktop(screen, [*left, *top]);
            let to = on_desktop(screen, [*right, *bottom]);
            let area = Rect::new(from.x, from.y, to.x - from.x, to.y - from.y);
            (area, display.pixels_per_unit())
        }
        _ => (screen, 1.),
    };
    if area.w < 1. || area.h < 1. {
        return Err("`region` must be [left, top, right, bottom]".into());
    }
    // A mistake in any action is found before the first one is carried out.
    let events: Vec<_> = actions
        .iter()
        .map(|action| action.events(screen))
        .collect::<Result<_, _>>()?;
    let started = Instant::now();
    // The menu for typed text that the keys before have asked for, and what had the keyboard
    // before them. The text must not go to another window when the menu is late, or when the
    // keys closed a menu that was open already.
    let mut asked = None;
    for (n, action) in actions.iter().enumerate() {
        let done = match allowed() {
            Ok(()) if started.elapsed() > BUDGET => Err("too much for one call".into()),
            Ok(()) if dragging(input, &events[n]) => {
                Err("someone holds a mouse button of that computer down, try again in a moment".into())
            }
            Ok(()) => {
                let before = asked.take();
                asked = opens_menu(&events[n]).map(|kind| (kind, native::front().1));
                let menu = if matches!(action, Action::Type { .. }) {
                    before
                } else {
                    asked
                };
                act(action, &events[n], screen, input, menu, allowed)
            }
            refused => refused,
        };
        // A pause or a locked screen can stop an action half way. The AI program is told
        // that, not what the system made of it.
        let done = done.map_err(|error| allowed().err().unwrap_or(error));
        done.map_err(|error| format!("stopped at action {} of {}: {error}", n + 1, actions.len()))?;
    }
    allowed()?;
    let (width, height) = picture_size(Rect::new(0., 0., area.w * sharper, area.h * sharper));
    let rgb = capture(area, width, height).map_err(|error| error.to_string())?;
    let mut picture = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut picture, 85)
        .encode(&rgb, width, height, image::ExtendedColorType::Rgb8)
        .map_err(|error| error.to_string())?;
    // A picture of a screen that was locked or closed to AI meanwhile is not handed out.
    allowed()?;
    Ok(picture)
}

/// Whether a mouse button is held down here, by a hand or for someone at another computer. On
/// a Mac that includes a drag with this computer's own mouse on another computer. A second
/// pointer would pull the drag along.
fn dragging(input: &dyn InputBackend, events: &[InjectEvent]) -> bool {
    let held = |button| input.system_button_state(button) == Some(true);
    events.iter().any(|event| !matches!(event, InjectEvent::Key { .. }))
        && [MouseButton::Left, MouseButton::Right, MouseButton::Middle]
            .into_iter()
            .any(held)
}

/// Carries out one action and waits until the screen has come to rest and the menu that its
/// keys ask for is in front, so that the next action or the picture meets its effect. For a
/// text, `menu` is the one it is meant for.
fn act(
    action: &Action,
    events: &[InjectEvent],
    screen: Rect,
    input: &dyn InputBackend,
    menu: Option<(&str, usize)>,
    allowed: &dyn Fn() -> Result<(), String>,
) -> Result<(), String> {
    if matches!(action, Action::Screenshot | Action::Zoom { .. }) {
        return Ok(());
    }
    let told = |error: InputError| error.to_string();
    let (width, height) = picture_size(screen);
    let look = || capture(screen, width, height).map_err(told);
    let mut last = look()?;
    // That picture can take a while, and the screen may have been locked meanwhile.
    allowed()?;
    let (mut rest, mut restless) = (REACTION, RESTLESS);
    let calm = match action {
        // A tooltip shows up half a second after the pointer has come to rest.
        Action::MouseMove { .. } => REACTION,
        _ => CALM,
    };
    let awaited = if let Action::Type { text } = action {
        // As late as possible: the menu may have gone while that picture was taken.
        if missing(menu) {
            return Err("the menu for this text did not come up, take a `screenshot` before you try again".into());
        }
        native::type_text(input, text).map_err(told)?;
        // Without the text in the picture, the AI program would type it again.
        restless += PER_CHARACTER * text.chars().count() as u32;
        rest = restless;
        // A line break in the text closes the menu.
        None
    } else {
        native::operate(input, events).map_err(told)?;
        menu
    };
    let acted = Instant::now();
    let mut changed = acted;
    while (changed.elapsed() < rest || missing(awaited)) && acted.elapsed() < restless {
        std::thread::sleep(Duration::from_millis(50));
        let now = look()?;
        let difference = last.iter().zip(&now).filter(|(a, b)| a != b).count();
        // More than a blinking caret, in bytes.
        if difference > 120 {
            (last, changed, rest) = (now, Instant::now(), calm);
        }
    }
    Ok(())
}

/// The part `area` of the desktop scaled to `width` × `height`: RGB, top row first.
#[cfg(target_os = "macos")]
fn capture(area: Rect, width: u32, height: u32) -> Result<Vec<u8>, InputError> {
    oink_video::capture::screenshot(area, width, height).map_err(|error| InputError::Platform(error.to_string()))
}
#[cfg(not(target_os = "macos"))]
use native::capture;

/// A larger picture would be scaled down on its way to the model, and its clicks would miss.
fn picture_size(area: Rect) -> (u32, u32) {
    let scale = (1568. / area.w.max(area.h))
        .min((1_050_000. / (area.w * area.h)).sqrt())
        .min(1.);
    ((area.w * scale) as u32, (area.h * scale) as u32)
}

fn on_desktop(screen: Rect, [x, y]: Position) -> Point {
    let (width, height) = picture_size(screen);
    screen.clamp(Point::new(
        screen.x + x * screen.w / f64::from(width),
        screen.y + y * screen.h / f64::from(height),
    ))
}

impl Action {
    fn events(&self, screen: Rect) -> Result<Vec<InjectEvent>, String> {
        let move_to = |position: &Position| InjectEvent::MoveTo {
            pos: on_desktop(screen, *position),
        };
        let button = |button, pressed| InjectEvent::Button { button, pressed };
        let click = |click: &Click, which, count| {
            let mut events = vec![move_to(&click.coordinate)];
            for _ in 0..count {
                events.extend([button(which, true), button(which, false)]);
            }
            holding(&click.text, events)
        };
        match self {
            Self::MouseMove { coordinate } => Ok(vec![move_to(coordinate)]),
            Self::LeftClick(at) => click(at, MouseButton::Left, 1),
            Self::RightClick(at) => click(at, MouseButton::Right, 1),
            Self::MiddleClick(at) => click(at, MouseButton::Middle, 1),
            Self::DoubleClick(at) => click(at, MouseButton::Left, 2),
            Self::TripleClick(at) => click(at, MouseButton::Left, 3),
            Self::LeftClickDrag {
                start_coordinate: [x, y],
                coordinate: end,
            } => Ok(vec![
                move_to(&[*x, *y]),
                button(MouseButton::Left, true),
                // Programs begin a drag only once the pointer moves with the button held.
                move_to(&[(x + end[0]) / 2., (y + end[1]) / 2.]),
                move_to(end),
                button(MouseButton::Left, false),
            ]),
            Self::Scroll {
                coordinate,
                scroll_direction,
                scroll_amount,
                text,
            } => {
                // Windows counts in 16 bits, and a step of its wheel moves three lines.
                let lines = if cfg!(target_os = "macos") { 3. } else { 1. };
                let amount = f64::from((*scroll_amount).min(100)) * lines;
                let (dx, dy) = match scroll_direction {
                    Direction::Up => (0., amount),
                    Direction::Down => (0., -amount),
                    Direction::Left => (amount, 0.),
                    Direction::Right => (-amount, 0.),
                };
                let scroll = InjectEvent::Scroll {
                    dx,
                    dy,
                    unit: ScrollUnit::Line,
                    phase: ScrollPhase::None,
                };
                holding(text, vec![move_to(coordinate), scroll])
            }
            Self::Key { text } => holding(text, Vec::new()),
            Self::Type { text } if text.chars().count() > TEXT_MAX => {
                Err(format!("type at most {TEXT_MAX} characters at a time"))
            }
            Self::Screenshot | Self::Zoom { .. } | Self::Type { .. } => Ok(Vec::new()),
        }
    }
}

/// `events` while the keys in `text`, such as `ctrl+shift`, are held down.
fn holding(text: &str, events: Vec<InjectEvent>) -> Result<Vec<InjectEvent>, String> {
    let keys = text
        .split('+')
        .filter(|_| !text.is_empty())
        .map(key)
        .collect::<Result<Vec<_>, _>>()?;
    if keys.len() > KEYS_MAX {
        return Err(format!("hold at most {KEYS_MAX} keys at a time"));
    }
    let press = |pressed| move |&code: &KeyCode| InjectEvent::Key { code, pressed };
    let released = keys.iter().rev().map(press(false));
    Ok(keys.iter().map(press(true)).chain(events).chain(released).collect())
}

/// What these keys open for typed text, as `native::front` calls it.
fn opens_menu(events: &[InjectEvent]) -> Option<&'static str> {
    let presses = |(keys, _): &&(&str, &str)| holding(keys, Vec::new()).is_ok_and(|keys| keys == events);
    MENUS.iter().find(presses).map(|(_, menu)| *menu)
}

/// Whether the menu that keys have asked for is not in front. It is of its kind and another
/// window than the one before the keys: on Windows a file dialog is of the kind of the Run
/// dialog, and would take the text when the keys did nothing.
fn missing(menu: Option<(&str, usize)>) -> bool {
    menu.is_some_and(|(kind, before)| {
        let (front, window) = native::front();
        front != kind || window == before
    })
}

/// Meldow's own key names, also with a small first letter, and the ones Claude is used to.
fn key(name: &str) -> Result<KeyCode, String> {
    let mut letters = name.chars();
    let first = letters.next().into_iter().flat_map(char::to_uppercase);
    let name: String = first.chain(letters).collect();
    let own = match name.as_str() {
        "Control" => "Ctrl",
        "Super" | "Win" | "Cmd" | "Command" => "Meta",
        "Option" => "Alt",
        "Return" => "Enter",
        "Esc" => "Escape",
        "BackSpace" => "Backspace",
        "Page_Up" => "PageUp",
        "Page_Down" => "PageDown",
        "Left" => "ArrowLeft",
        "Right" => "ArrowRight",
        "Up" => "ArrowUp",
        "Down" => "ArrowDown",
        other => other,
    };
    single_key(&[own]).map_err(|_| format!("unknown key `{name}`"))
}

#[cfg(test)]
mod tests {
    use super::*;

    const SCREEN: Rect = Rect::new(-3840., 0., 3840., 2160.);

    fn events(action: serde_json::Value) -> Result<Vec<InjectEvent>, String> {
        let action: Action = serde_json::from_value(action).map_err(|error| error.to_string())?;
        action.events(SCREEN)
    }

    #[test]
    fn picture_coordinates_become_input_on_the_chosen_screen() {
        assert_eq!(picture_size(SCREEN), (1366, 768));
        assert_eq!(picture_size(Rect::new(0., 0., 800., 600.)), (800, 600));
        let left = |pressed| InjectEvent::Button {
            button: MouseButton::Left,
            pressed,
        };
        let key = |code, pressed| InjectEvent::Key { code, pressed };
        let action = serde_json::json!({"action": "double_click", "coordinate": [683, 384], "text": "ctrl+shift"});
        assert_eq!(
            events(action).unwrap(),
            [
                key(KeyCode::LEFT_CTRL, true),
                key(KeyCode::LEFT_SHIFT, true),
                InjectEvent::MoveTo {
                    pos: Point::new(-1920., 1080.)
                },
                left(true),
                left(false),
                left(true),
                left(false),
                key(KeyCode::LEFT_SHIFT, false),
                key(KeyCode::LEFT_CTRL, false),
            ]
        );
    }

    #[test]
    fn mistakes_are_named_in_the_answer() {
        let error = |action| events(action).unwrap_err();
        assert!(error(serde_json::json!({"action": "left_click"})).contains("coordinate"));
        assert!(error(serde_json::json!({"action": "wait"})).contains("wait"));
        assert!(error(serde_json::json!({"action": "key", "text": "ctrl+你好"})).contains("你好"));
        assert!(error(serde_json::json!({"action": "key", "text": "ctrl++"})).contains("unknown key"));
        assert!(error(serde_json::json!({"action": "key", "text": "a+b+c+d+e+f+g"})).contains("at most 6 keys"));
        assert!(events(serde_json::json!({"action": "key", "text": "ctrl+alt+shift+win+a+b"})).is_ok());
        for name in [
            "Return",
            "super",
            "Page_Down",
            "Left",
            "f5",
            "a",
            "Delete",
            "space",
            "option",
        ] {
            assert!(key(name).is_ok(), "{name}");
        }
    }

    #[test]
    fn only_a_menu_that_takes_text_has_to_open_before_typing() {
        let opens = |keys| opens_menu(&holding(keys, Vec::new()).unwrap());
        let (menus, others) = if cfg!(windows) {
            let start = "Windows.UI.Core.CoreWindow";
            (
                [("win", start), ("Super+R", "#32770"), ("cmd+s", start)],
                ["", "win+Up", "ctrl+s"],
            )
        } else {
            let spotlight = "com.apple.Spotlight";
            (
                [
                    ("cmd+space", spotlight),
                    ("Command+Space", spotlight),
                    ("win+space", spotlight),
                ],
                ["", "cmd", "cmd+s"],
            )
        };
        for (keys, menu) in menus {
            assert_eq!(opens(keys), Some(menu), "{keys}");
        }
        assert!(!others.into_iter().any(|keys| opens(keys).is_some()));
    }
}
