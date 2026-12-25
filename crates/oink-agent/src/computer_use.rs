//! An AI program on one computer sees and operates the screen of another one. `request` asks,
//! `start` answers; one Low operation carries one action and the picture taken after it.

use std::sync::atomic::Ordering;
use std::time::Duration;

use base64::Engine;
use image::ImageEncoder;
use oink_foundation::display::DisplayInfo;
use oink_foundation::input::{InjectEvent, KeyCode, MouseButton, ScrollPhase, ScrollUnit};
use oink_foundation::transfer::LowOptions;
use oink_foundation::{Point, Rect};
use oink_input::computer_use as native;
use oink_network::link::{InboundLow, LinkState, LowError, ModuleEvent, ModulePort};
use oink_protocol::frame::{StreamCode, StreamKind};
use oink_protocol::v1::{Message, RawValue as V, dto, schema::WireDto};
use oink_routing::hotkey::single_key;
use serde::{Deserialize, Serialize};

use crate::api::{AgentApi, ApiError, ApiResult, DeviceKey, Os};
use crate::node::Node;

pub(crate) const CAPABILITY: &str = "meldow.computer-use/1";
/// Windows and pages need a moment to react before the picture shows the effect.
const SETTLE: Duration = Duration::from_millis(800);
/// Shorter than the 30 seconds a local caller waits.
const TIMEOUT: Duration = Duration::from_secs(25);
/// Typed in about 5 seconds. Turning the switch off or pausing takes effect only between actions.
const TEXT_MAX: usize = 250;
/// Below 4 MiB in total, an operation does not wait for running file transfers.
const OPTIONS: LowOptions = LowOptions {
    send_max: 128 * 1024,
    receive_max: 3584 * 1024,
    operation_max: 3712 * 1024,
};

/// `[x, y]` in pixels of the full picture of a screen.
type Position = [f64; 2];

/// One action, in the words of Claude's own computer use tool.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Operation {
    /// May be left out while only one Windows computer is reachable.
    pub device: Option<DeviceKey>,
    /// `DisplayInfo::key`; the primary screen when left out.
    pub screen: Option<String>,
    #[serde(flatten)]
    pub action: Action,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum Action {
    Screenshot,
    /// Left, top, right, bottom.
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

/// Sends one action to another computer. Returns the picture it answers with, as Base64 text.
pub(crate) async fn request(node: Node, operation: Operation) -> ApiResult<String> {
    let failed = |message: &str| ApiError::Unavailable {
        message: message.into(),
    };
    let members = node.group()?.members;
    let mut found = members.iter().filter(|m| {
        let chosen = operation.device.is_none_or(|device| device == m.device.id);
        chosen && !m.is_self && m.reachable && m.device.os == Os::Windows
    });
    let (Some(peer), None) = (found.next(), found.next()) else {
        return Err(failed(
            "`device` must name one reachable Windows computer from `devices`",
        ));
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
                // One at a time: the next action builds on the picture of this one.
                ModuleEvent::InboundLow(mut operation) => {
                    let reply = match answer(&node, &operation).await {
                        Ok(png) => (1, V::Bytes(png)),
                        Err(error) => (2, V::Text(error.chars().take(250).collect())),
                    };
                    if let Ok(reply) = dto::ComputerUseReply::from_raw([reply].into()) {
                        let _ = operation.stream.send(&Message::ComputerUseReply(reply)).await;
                        operation.stream.finish();
                        let _ = operation.stream.recv().await;
                    }
                }
                ModuleEvent::Inbound(stream) => stream.reject(StreamCode::Unsupported),
                _ => {}
            }
        }
    })
}

async fn answer(node: &Node, inbound: &InboundLow) -> Result<Vec<u8>, String> {
    let Message::ComputerUseRequest(request) = &inbound.first else {
        return Err("unexpected message".into());
    };
    if !node.inner.computer_use.load(Ordering::Relaxed) {
        return Err("the user has to turn on \"Let AI operate this computer\" in the settings of Meldow there".into());
    }
    if node.fully_paused() || !inbound.stream.effect_validity()() {
        return Err("sharing is paused there".into());
    }
    let action = request.action().map_err(|error| error.to_string())?;
    let operation: Operation = serde_json::from_slice(&action.0).map_err(|error| error.to_string())?;
    let displays = node.current_displays().map_err(|error| error.to_string())?;
    tokio::task::spawn_blocking(move || perform(&operation, &displays))
        .await
        .map_err(|error| error.to_string())?
}

fn perform(operation: &Operation, displays: &[DisplayInfo]) -> Result<Vec<u8>, String> {
    let screen = displays
        .iter()
        .find(|display| {
            operation
                .screen
                .as_ref()
                .map_or(display.is_primary, |key| *key == display.key)
        })
        .ok_or("`screen` must be a key from `devices`")?
        .bounds;
    let mut area = screen;
    match &operation.action {
        Action::Screenshot => {}
        Action::Zoom {
            region: [left, top, right, bottom],
        } => {
            let from = on_desktop(screen, [*left, *top]);
            let to = on_desktop(screen, [*right, *bottom]);
            area = Rect::new(from.x, from.y, to.x - from.x, to.y - from.y);
            if area.w < 1. || area.h < 1. {
                return Err("`region` must be [left, top, right, bottom]".into());
            }
        }
        Action::Type { text } if text.chars().count() > TEXT_MAX => {
            return Err(format!("type at most {TEXT_MAX} characters at a time"));
        }
        action => {
            match action {
                Action::Type { text } => native::type_text(text),
                _ => native::operate(&action.events(screen)?),
            }
            .map_err(|error| error.to_string())?;
            std::thread::sleep(SETTLE);
        }
    }
    let (width, height) = picture_size(area);
    let rgb = native::capture(area, width, height).map_err(|error| error.to_string())?;
    let mut png = Vec::new();
    image::codecs::png::PngEncoder::new(&mut png)
        .write_image(&rgb, width, height, image::ExtendedColorType::Rgb8)
        .map_err(|error| error.to_string())?;
    Ok(png)
}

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
                let amount = f64::from((*scroll_amount).min(100)); // Windows counts in 16 bits.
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
    let press = |pressed| move |&code: &KeyCode| InjectEvent::Key { code, pressed };
    let released = keys.iter().rev().map(press(false));
    Ok(keys.iter().map(press(true)).chain(events).chain(released).collect())
}

/// Meldow's own key names, also with a small first letter, and the ones Claude is used to.
fn key(name: &str) -> Result<KeyCode, String> {
    let mut letters = name.chars();
    let first = letters.next().into_iter().flat_map(char::to_uppercase);
    let name: String = first.chain(letters).collect();
    let own = match name.as_str() {
        "Control" => "Ctrl",
        "Super" | "Win" | "Cmd" => "Meta",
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
        let operation: Operation = serde_json::from_value(action).map_err(|error| error.to_string())?;
        operation.action.events(SCREEN)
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
        for name in ["Return", "super", "Page_Down", "Left", "f5", "a", "Delete", "space"] {
            assert!(key(name).is_ok(), "{name}");
        }
    }
}
